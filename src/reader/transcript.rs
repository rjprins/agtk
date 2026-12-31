//! Turns a Claude Code transcript (its JSONL log) into the blocks the reader
//! view shows: your prompts, Claude's prose, and the tool work in between.
//!
//! A transcript is a tree: rewinding or editing a prompt starts a branch from an
//! earlier entry. Each entry names its parent, so the conversation on screen is
//! the chain from the newest entry back to the root.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine;
use serde_json::Value;

use crate::agent_hooks::is_report_request;
use crate::providers::thinking_is_said;
use crate::text::{strip_escape_sequences, truncate_chars, unescape_xml, unwrap_pasted_content};

const MAX_NOTICE_CHARS: usize = 200;

/// The file bytes of an image in a prompt; empty when the log has none that can
/// be read.
pub type Image = Arc<[u8]>;

/// One thing the reader shows. Consecutive tool calls and thinking fold into
/// one `Activity`, so prose and prompts stay next to each other.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Prompt {
        /// The log entry it came from.
        id: String,
        text: String,
        images: Vec<Image>,
    },
    Command {
        name: String,
        args: String,
        output: String,
    },
    Prose {
        markdown: String,
        /// The log has only a summary of what Claude wrote here.
        is_summary: bool,
    },
    Activity {
        steps: Vec<Step>,
    },
    Notice {
        text: String,
    },
    TurnEnd {
        duration_ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Thinking(String),
    Tool(ToolCall),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
    pub result: Option<ToolResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

/// What one log entry contributes, in order.
#[derive(Debug, Clone)]
enum Part {
    Prompt {
        /// The log entry it came from.
        id: String,
        text: String,
        images: Vec<Image>,
    },
    Command {
        name: String,
        args: String,
    },
    CommandOutput(String),
    Text(String),
    /// A summary of what Claude wrote before a tool call.
    Summary(String),
    Thinking(String),
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        result: ToolResult,
    },
    Notice(String),
    TurnEnd(u64),
    /// agtk asked how the turn ended. The rest of the turn only answers that.
    ReportRequest,
    /// A turn that nobody typed a prompt for starts, such as a timer's.
    NewTurn,
}

#[derive(Debug)]
struct Entry {
    parent: Option<String>,
    parts: Vec<Part>,
}

/// A message waiting until Claude can take it.
#[derive(Debug)]
struct Queued {
    text: String,
    /// Sent by a background task or another agent, not typed.
    automatic: bool,
}

/// A transcript read so far. Feed it the file's bytes as they arrive.
#[derive(Debug, Default)]
pub struct Transcript {
    entries: HashMap<String, Entry>,
    /// The newest entry of the main conversation: the end of the chain on screen.
    tip: Option<String>,
    queue: Vec<Queued>,
    newest_prompt: Option<String>,
    /// Claude Code logged its starting context again after the newest prompt.
    context_is_new: bool,
    /// The end of a line still being written.
    partial: Vec<u8>,
}

impl Transcript {
    /// Adds bytes appended to the log. Returns whether anything shown changed.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> bool {
        let mut changed = false;
        let mut start = 0;
        // A log can be hundreds of megabytes, and this crate is not optimized in
        // a debug build, so nothing here goes over it byte by byte.
        for end in memchr::memchr_iter(b'\n', bytes) {
            let line = &bytes[start..end];
            start = end + 1;
            if self.partial.is_empty() {
                changed |= self.push_line(line);
            } else {
                self.partial.extend_from_slice(line);
                let line = std::mem::take(&mut self.partial);
                changed |= self.push_line(&line);
            }
        }
        self.partial.extend_from_slice(&bytes[start..]);
        changed
    }

    fn push_line(&mut self, line: &[u8]) -> bool {
        // Much of a log is Claude Code's own bookkeeping, which has none of these.
        if !["\"uuid\"", "queue-operation", "last-prompt"]
            .iter()
            .any(|mark| memchr::memmem::find(line, mark.as_bytes()).is_some())
        {
            return false;
        }
        // Unlike `from_slice`, `parse` is compiled in serde_json, so optimized.
        std::str::from_utf8(line)
            .ok()
            .and_then(|line| line.parse::<Value>().ok())
            .is_some_and(|value| self.push_entry(&value))
    }

    fn push_entry(&mut self, value: &Value) -> bool {
        if value.get("type").and_then(Value::as_str) == Some("queue-operation") {
            return self.push_queue_operation(value);
        }
        if value.get("type").and_then(Value::as_str) == Some("last-prompt") {
            return self.push_last_prompt(value);
        }
        let Some(uuid) = value.get("uuid").and_then(Value::as_str) else {
            return false;
        };
        if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        // A compacted conversation restarts the chain; its logical parent keeps
        // the history before the summary on screen.
        let parent = value
            .get("parentUuid")
            .and_then(Value::as_str)
            .or_else(|| value.get("logicalParentUuid").and_then(Value::as_str))
            .map(str::to_owned);
        // Claude takes a message directly only when none of yours is waiting, so
        // anything left here was lost, such as when Claude was restarted.
        if value.get("promptSource").and_then(Value::as_str) == Some("typed") {
            self.queue.retain(|queued| queued.automatic);
        }
        let mut parts = entry_parts(value);
        for part in &mut parts {
            if let Part::Prompt { id, .. } = part {
                uuid.clone_into(id);
                self.newest_prompt = Some(uuid.to_owned());
                self.context_is_new = false;
            }
        }
        if value.pointer("/attachment/type").and_then(Value::as_str) == Some("environment") {
            self.context_is_new = true;
        }
        self.entries
            .insert(uuid.to_owned(), Entry { parent, parts });
        self.tip = Some(uuid.to_owned());
        true
    }

    /// Going back normally logs the new prompt as a branch. Going back to the
    /// very first one does not: the prompt seems to continue the conversation it
    /// replaced, and only an empty leaf and a new starting context tell.
    fn push_last_prompt(&mut self, value: &Value) -> bool {
        let is_empty = value
            .get("leafUuid")
            .and_then(Value::as_str)
            .is_some_and(|leaf| leaf.bytes().all(|byte| matches!(byte, b'0' | b'-')));
        if !is_empty || !self.context_is_new {
            return false;
        }
        self.newest_prompt
            .as_ref()
            .and_then(|uuid| self.entries.get_mut(uuid))
            .is_some_and(|entry| entry.parent.take().is_some())
    }

    /// Follows Claude Code's queue of messages sent while it was busy. Taking one
    /// out does not say which: yours go before automatic ones, oldest first.
    fn push_queue_operation(&mut self, value: &Value) -> bool {
        let text = string(value, "content");
        match value.get("operation").and_then(Value::as_str) {
            Some("enqueue") => {
                let automatic = [
                    "<task-notification>",
                    "<agent-message",
                    "<cross-session-message",
                ]
                .iter()
                .any(|tag| text.starts_with(tag));
                self.queue.push(Queued { text, automatic });
            }
            Some("dequeue") => {
                let yours = self.queue.iter().position(|queued| !queued.automatic);
                if !self.queue.is_empty() {
                    self.queue.remove(yours.unwrap_or(0));
                }
            }
            Some("remove") => {
                if let Some(index) = self.queue.iter().position(|queued| queued.text == text) {
                    self.queue.remove(index);
                }
            }
            // You took them back into the terminal's input.
            Some("popAll") => self.queue.clear(),
            _ => return false,
        }
        true
    }

    /// Your messages that Claude has not taken yet, oldest first.
    pub fn queued(&self) -> Vec<String> {
        self.queue
            .iter()
            .filter(|queued| !queued.automatic)
            .map(|queued| unwrap_pasted_content(&queued.text).trim().to_owned())
            .filter(|text| !text.is_empty())
            .collect()
    }

    /// The conversation's blocks, oldest first.
    pub fn blocks(&self) -> Vec<Block> {
        let mut chain = Vec::new();
        let mut next = self.tip.as_deref();
        while let Some(uuid) = next {
            let Some(entry) = self.entries.get(uuid) else {
                break;
            };
            chain.push(entry);
            next = entry.parent.as_deref();
            if chain.len() > self.entries.len() {
                break; // A cycle; never expected, but never loop forever.
            }
        }
        let parts = chain.iter().rev().flat_map(|entry| entry.parts.iter());
        assemble(parts)
    }
}

/// The block with the message in which the agent asked this: what it wrote after
/// it reported the ask, or before that when nothing came after it.
pub fn block_of_ask(blocks: &[Block], title: &str) -> Option<usize> {
    let asks_it = |step: &Step| {
        let Step::Tool(call) = step else {
            return false;
        };
        let field = |name: &str| call.input.get(name).and_then(Value::as_str);
        call.name.ends_with("ask_user") && field("title") == Some(title)
            || call.name.ends_with("report_turn_end") && field("question") == Some(title)
    };
    let is_prose = |block: &Block| matches!(block, Block::Prose { .. });
    let reported = blocks
        .iter()
        .rposition(|block| matches!(block, Block::Activity { steps } if steps.iter().any(asks_it)));
    if let Some(reported) = reported {
        let turn = blocks[reported + 1..]
            .iter()
            .take_while(|block| !matches!(block, Block::Prompt { .. } | Block::TurnEnd { .. }));
        let after = turn.clone().position(is_prose);
        return Some(after.map_or_else(
            || {
                blocks[..reported]
                    .iter()
                    .rposition(is_prose)
                    .unwrap_or(reported)
            },
            |after| reported + 1 + after,
        ));
    }
    // agtk found it in the message, and left out the marks.
    let plain = |markdown: &str| markdown.replace("**", "").replace('`', "");
    blocks.iter().rposition(
        |block| matches!(block, Block::Prose { markdown, .. } if plain(markdown).contains(title)),
    )
}

fn assemble<'a>(parts: impl Iterator<Item = &'a Part>) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut tool_slots: HashMap<String, (usize, usize)> = HashMap::new();
    let mut answers_agtk = false;
    for part in parts {
        match part {
            Part::ReportRequest => answers_agtk = true,
            Part::Text(_)
            | Part::Summary(_)
            | Part::Thinking(_)
            | Part::ToolUse { .. }
            | Part::ToolResult { .. } => {}
            _ => answers_agtk = false,
        }
        if answers_agtk {
            continue;
        }
        match part {
            Part::ReportRequest | Part::NewTurn => {}
            Part::Prompt { id, text, images } => blocks.push(Block::Prompt {
                id: id.clone(),
                text: text.clone(),
                images: images.clone(),
            }),
            Part::Command { name, args } => blocks.push(Block::Command {
                name: name.clone(),
                args: args.clone(),
                output: String::new(),
            }),
            Part::CommandOutput(text) => {
                if let Some(Block::Command { output, .. }) = blocks.last_mut() {
                    if !output.is_empty() {
                        output.push('\n');
                    }
                    output.push_str(text);
                } else {
                    blocks.push(Block::Notice { text: text.clone() });
                }
            }
            Part::Text(text) => {
                if let Some(Block::Prose {
                    markdown,
                    is_summary: false,
                }) = blocks.last_mut()
                {
                    markdown.push_str("\n\n");
                    markdown.push_str(text);
                } else {
                    blocks.push(Block::Prose {
                        markdown: text.clone(),
                        is_summary: false,
                    });
                }
            }
            Part::Summary(text) => blocks.push(Block::Prose {
                markdown: text.clone(),
                is_summary: true,
            }),
            Part::Thinking(text) => push_step(&mut blocks, Step::Thinking(text.clone())),
            Part::ToolUse { id, name, input } => {
                push_step(
                    &mut blocks,
                    Step::Tool(ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                        result: None,
                    }),
                );
                if let Some(Block::Activity { steps }) = blocks.last() {
                    tool_slots.insert(id.clone(), (blocks.len() - 1, steps.len() - 1));
                }
            }
            Part::ToolResult { id, result } => {
                if let Some((block, step)) = tool_slots.get(id)
                    && let Some(Block::Activity { steps }) = blocks.get_mut(*block)
                    && let Some(Step::Tool(call)) = steps.get_mut(*step)
                {
                    call.result = Some(result.clone());
                }
            }
            Part::Notice(text) => blocks.push(Block::Notice { text: text.clone() }),
            Part::TurnEnd(duration_ms) => blocks.push(Block::TurnEnd {
                duration_ms: *duration_ms,
            }),
        }
    }
    blocks
}

fn push_step(blocks: &mut Vec<Block>, step: Step) {
    if let Some(Block::Activity { steps }) = blocks.last_mut() {
        steps.push(step);
    } else {
        blocks.push(Block::Activity { steps: vec![step] });
    }
}

fn entry_parts(value: &Value) -> Vec<Part> {
    match value.get("type").and_then(Value::as_str) {
        Some("user") => user_parts(value),
        Some("assistant") => assistant_parts(value),
        Some("system") => system_parts(value),
        Some("attachment") => attachment_parts(value),
        _ => Vec::new(),
    }
}

fn user_parts(value: &Value) -> Vec<Part> {
    let is_meta = value.get("isMeta").and_then(Value::as_bool) == Some(true);
    if value.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
        return vec![Part::Notice("Conversation compacted".to_owned())];
    }
    if let Some(notice) = peer_message(value) {
        return vec![Part::Notice(notice)];
    }
    let Some(content) = value
        .get("message")
        .and_then(|message| message.get("content"))
    else {
        return Vec::new();
    };
    if let Some(text) = content.as_str() {
        return if is_meta && is_report_request(text) {
            vec![Part::ReportRequest]
        } else if is_meta && value.get("turnOrigin").is_some_and(Value::is_string) {
            vec![Part::NewTurn]
        } else if is_meta {
            Vec::new()
        } else {
            prompt_parts(text, Vec::new())
        };
    }
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    let mut prompt = String::new();
    let mut images = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_result") => {
                let id = string(block, "tool_use_id");
                let result = ToolResult {
                    text: strip_escape_sequences(&result_text(block.get("content"))),
                    is_error: block.get("is_error").and_then(Value::as_bool) == Some(true),
                };
                parts.push(Part::ToolResult { id, result });
            }
            Some("text") if !is_meta => {
                let text = string(block, "text");
                if let Some(notice) = interruption(&text) {
                    parts.push(Part::Notice(notice));
                } else {
                    if !prompt.is_empty() {
                        prompt.push('\n');
                    }
                    prompt.push_str(&text);
                }
            }
            Some("image") if !is_meta => images.push(image(block)),
            _ => {}
        }
    }
    if !prompt.is_empty() || !images.is_empty() {
        parts.extend(prompt_parts(&prompt, images));
    }
    parts
}

/// A typed prompt, or the slash command and its output that Claude Code logs
/// as user messages.
fn prompt_parts(text: &str, images: Vec<Image>) -> Vec<Part> {
    if let Some(name) = tag(text, "command-name") {
        let args = tag(text, "command-args").unwrap_or_default();
        return vec![Part::Command {
            name: name.trim().to_owned(),
            args: args.trim().to_owned(),
        }];
    }
    if let Some(output) =
        tag(text, "local-command-stdout").or_else(|| tag(text, "local-command-stderr"))
    {
        let output = strip_escape_sequences(output);
        let output = output.trim();
        return if output.is_empty() {
            Vec::new()
        } else {
            vec![Part::CommandOutput(output.to_owned())]
        };
    }
    if text.trim_start().starts_with("<local-command-caveat>") {
        return Vec::new();
    }
    if let Some(notice) = interruption(text).or_else(|| task_notification(text)) {
        return vec![Part::Notice(notice)];
    }
    let text = unwrap_pasted_content(&strip_tag_sections(text, "system-reminder"));
    let mut text = text.trim();
    if !images.is_empty() {
        text = strip_image_markers(text);
    }
    if text.is_empty() && images.is_empty() {
        return Vec::new();
    }
    vec![Part::Prompt {
        id: String::new(), // Filled in for the whole entry.
        text: text.to_owned(),
        images,
    }]
}

/// Removes the `[Image #1]` markers a prompt starts with, as the images
/// themselves show. Later ones stay: the sentence around them needs them.
pub(super) fn strip_image_markers(text: &str) -> &str {
    let mut rest = text;
    while let Some((number, after)) = rest
        .strip_prefix("[Image #")
        .and_then(|marker| marker.split_once(']'))
        && number.bytes().all(|byte| byte.is_ascii_digit())
    {
        rest = after.trim_start();
    }
    rest
}

fn image(block: &Value) -> Image {
    block
        .get("source")
        .and_then(|source| source.get("data"))
        .and_then(Value::as_str)
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .unwrap_or_default()
        .into()
}

fn interruption(text: &str) -> Option<String> {
    let text = text.trim();
    text.starts_with("[Request interrupted by user")
        .then(|| "Interrupted".to_owned())
}

/// What a background task or agent reported, such as "Agent "x" finished".
/// Claude Code logs these reports as if you had sent them.
fn task_notification(text: &str) -> Option<String> {
    let text = text.trim_start();
    if !text.starts_with("<task-notification>") {
        return None;
    }
    let summary = unescape_xml(tag(text, "summary").unwrap_or_default());
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(if summary.is_empty() {
        "Background task update".to_owned()
    } else {
        truncate_chars(&summary, MAX_NOTICE_CHARS)
    })
}

/// A message from a subagent or from another Claude session. `value` is the
/// entry or attachment that names where the message came from.
fn peer_message(value: &Value) -> Option<String> {
    let origin = value.get("origin")?;
    if origin.get("kind").and_then(Value::as_str) != Some("peer") {
        return None;
    }
    Some(if origin.get("senderTaskId").is_some() {
        "A subagent reported back".to_owned()
    } else {
        "Message from another Claude session".to_owned()
    })
}

fn assistant_parts(value: &Value) -> Vec<Part> {
    let Some(blocks) = value
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let thinking_is_said = thinking_is_said(value.get("thinkingDisplay"));
    blocks
        .iter()
        .filter_map(|block| match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = string(block, "text");
                (!text.trim().is_empty()).then_some(Part::Text(text))
            }
            Some("thinking") => {
                let text = string(block, "thinking");
                let part = if thinking_is_said {
                    Part::Summary
                } else {
                    Part::Thinking
                };
                (!text.trim().is_empty()).then(|| part(text))
            }
            Some("tool_use") => Some(Part::ToolUse {
                id: string(block, "id"),
                name: string(block, "name"),
                input: block.get("input").cloned().unwrap_or(Value::Null),
            }),
            _ => None,
        })
        .collect()
}

fn system_parts(value: &Value) -> Vec<Part> {
    match value.get("subtype").and_then(Value::as_str) {
        Some("turn_duration") => value
            .get("durationMs")
            .and_then(Value::as_u64)
            .map(|duration| vec![Part::TurnEnd(duration)])
            .unwrap_or_default(),
        Some("local_command") => {
            let content = string(value, "content");
            prompt_parts(&content, Vec::new())
        }
        Some("compact_boundary") => vec![Part::Notice("Conversation compacted".to_owned())],
        _ => Vec::new(),
    }
}

/// A message sent while Claude was busy is logged as an attachment.
fn attachment_parts(value: &Value) -> Vec<Part> {
    let Some(attachment) = value.get("attachment") else {
        return Vec::new();
    };
    if attachment.get("type").and_then(Value::as_str) != Some("queued_command") {
        return Vec::new();
    }
    if let Some(notice) = peer_message(attachment) {
        return vec![Part::Notice(notice)];
    }
    match attachment.get("prompt") {
        Some(Value::String(text)) => prompt_parts(text, Vec::new()),
        Some(Value::Array(blocks)) => {
            let text = blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            let images = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("image"))
                .map(image)
                .collect();
            prompt_parts(&text, images)
        }
        _ => Vec::new(),
    }
}

fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| match block.get("type").and_then(Value::as_str) {
                Some("text") => string(block, "text"),
                Some("image") => "[image]".to_owned(),
                _ => String::new(),
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The text inside the first `<name>…</name>`.
fn tag<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some(&text[start..end])
}

fn strip_tag_sections(text: &str, name: &str) -> String {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let mut rest = text;
    let mut kept = String::new();
    while let Some(start) = rest.find(&open) {
        kept.push_str(&rest[..start]);
        match rest[start..].find(&close) {
            Some(end) => rest = &rest[start + end + close.len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    kept.push_str(rest);
    kept
}

/// A short, readable label for a tool and what it worked on.
pub fn tool_title(name: &str, input: &Value) -> (String, String) {
    let field = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default();
    let first_line = |text: &str| text.lines().next().unwrap_or_default().trim().to_owned();
    match name {
        "Bash" => {
            let description = field("description");
            let detail = if description.is_empty() {
                first_line(field("command"))
            } else {
                description.to_owned()
            };
            ("Bash".to_owned(), detail)
        }
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            let path = [field("file_path"), field("notebook_path")]
                .into_iter()
                .find(|path| !path.is_empty())
                .unwrap_or_default();
            (name.to_owned(), path.to_owned())
        }
        "Grep" | "Glob" => (name.to_owned(), field("pattern").to_owned()),
        "WebFetch" => ("Fetch".to_owned(), field("url").to_owned()),
        "WebSearch" => ("Search".to_owned(), field("query").to_owned()),
        "Agent" | "Task" => ("Agent".to_owned(), field("description").to_owned()),
        "Skill" => ("Skill".to_owned(), field("skill").to_owned()),
        "TodoWrite" => {
            let count = input
                .get("todos")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            ("Todos".to_owned(), format!("{count} items"))
        }
        _ => {
            let label = match name.strip_prefix("mcp__") {
                Some(rest) => match rest.split_once("__") {
                    Some((server, tool)) => format!("{server}: {tool}"),
                    None => rest.to_owned(),
                },
                None => name.to_owned(),
            };
            let detail = input
                .as_object()
                .and_then(|fields| fields.values().find_map(Value::as_str))
                .map(first_line)
                .unwrap_or_default();
            (label, detail)
        }
    }
}

/// One line for a folded run of steps, such as "Ran 3 commands · Read 2 files".
pub fn activity_summary(steps: &[Step]) -> String {
    let mut thought = false;
    let mut counts: Vec<(&'static str, &'static str, usize)> = Vec::new();
    let mut failed = 0;
    for step in steps {
        let call = match step {
            Step::Thinking(_) => {
                thought = true;
                continue;
            }
            Step::Tool(call) => call,
        };
        if call.result.as_ref().is_some_and(|result| result.is_error) {
            failed += 1;
        }
        let (one, many) = match call.name.as_str() {
            "Bash" => ("Ran 1 command", "commands"),
            "Read" => ("Read 1 file", "files read"),
            "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ("Edited 1 file", "edits"),
            "Grep" | "Glob" => ("Searched once", "searches"),
            "WebFetch" | "WebSearch" => ("Looked up 1 page", "web lookups"),
            "Agent" | "Task" => ("Ran 1 agent", "agents"),
            _ => ("Used 1 tool", "tool calls"),
        };
        match counts.iter_mut().find(|(label, _, _)| *label == one) {
            Some((_, _, count)) => *count += 1,
            None => counts.push((one, many, 1)),
        }
    }
    let mut pieces: Vec<String> = counts
        .into_iter()
        .map(|(one, many, count)| {
            if count == 1 {
                one.to_owned()
            } else {
                format!("{count} {many}")
            }
        })
        .collect();
    if thought && pieces.is_empty() {
        pieces.push("Thought".to_owned());
    }
    if failed > 0 {
        pieces.push(format!("{failed} failed"));
    }
    pieces.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn log(entries: &[Value]) -> Transcript {
        let mut transcript = Transcript::default();
        let mut bytes = Vec::new();
        for entry in entries {
            bytes.extend(serde_json::to_vec(entry).unwrap());
            bytes.push(b'\n');
        }
        transcript.push_bytes(&bytes);
        transcript
    }

    fn user(uuid: &str, parent: Option<&str>, content: Value) -> Value {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "message": {"role": "user", "content": content}})
    }

    fn assistant(uuid: &str, parent: &str, block: Value) -> Value {
        json!({"type": "assistant", "uuid": uuid, "parentUuid": parent, "message": {"role": "assistant", "content": [block]}})
    }

    #[test]
    fn prompts_prose_and_tools_become_blocks() {
        let transcript = log(&[
            user("1", None, json!("Fix the bug")),
            assistant("2", "1", json!({"type": "thinking", "thinking": "hmm"})),
            assistant(
                "3",
                "2",
                json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls", "description": "List files"}}),
            ),
            user(
                "4",
                Some("3"),
                json!([{"type": "tool_result", "tool_use_id": "t1", "content": "a\n\u{1b}[31mb\u{1b}[0m"}]),
            ),
            assistant("5", "4", json!({"type": "text", "text": "Done."})),
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 1200, "uuid": "6", "parentUuid": "5"}),
        ]);
        let blocks = transcript.blocks();
        assert_eq!(blocks.len(), 4);
        assert_eq!(
            blocks[0],
            Block::Prompt {
                id: "1".to_owned(),
                text: "Fix the bug".to_owned(),
                images: Vec::new()
            }
        );
        let Block::Activity { steps } = &blocks[1] else {
            panic!("expected activity, got {:?}", blocks[1]);
        };
        assert_eq!(steps.len(), 2);
        let Step::Tool(call) = &steps[1] else {
            panic!("expected a tool step");
        };
        assert_eq!(call.result.as_ref().unwrap().text, "a\nb");
        assert_eq!(activity_summary(steps), "Ran 1 command");
        assert_eq!(
            blocks[2],
            Block::Prose {
                markdown: "Done.".to_owned(),
                is_summary: false
            }
        );
        assert_eq!(blocks[3], Block::TurnEnd { duration_ms: 1200 });
    }

    #[test]
    fn a_rewound_prompt_drops_its_abandoned_branch() {
        let transcript = log(&[
            user("1", None, json!("first")),
            assistant("2", "1", json!({"type": "text", "text": "reply"})),
            user("3", Some("2"), json!("typo prompt")),
            user("4", Some("2"), json!("fixed prompt")),
        ]);
        let prompts: Vec<_> = transcript
            .blocks()
            .into_iter()
            .filter_map(|block| match block {
                Block::Prompt { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(prompts, ["first", "fixed prompt"]);
    }

    #[test]
    fn going_back_to_the_first_prompt_drops_the_old_conversation() {
        let environment = |uuid: &str, parent: &str| json!({"type": "attachment", "uuid": uuid, "parentUuid": parent, "attachment": {"type": "environment"}});
        let leaf = |uuid: &str| json!({"type": "last-prompt", "leafUuid": uuid});
        let empty = "00000000-0000-0000-0000-000000000000";
        let mut entries = vec![
            user("1", None, json!("first")),
            environment("2", "1"),
            leaf("2"),
            user("3", Some("2"), json!("second")),
            // Going back to a later prompt logs an empty leaf as well.
            leaf(empty),
        ];
        let prompts = |entries: &[Value]| {
            log(entries)
                .blocks()
                .into_iter()
                .filter_map(|block| match block {
                    Block::Prompt { text, .. } => Some(text),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(prompts(&entries), ["first", "second"]);
        entries.extend([
            user("4", Some("3"), json!("first, edited")),
            environment("5", "4"),
            leaf(empty),
        ]);
        assert_eq!(prompts(&entries), ["first, edited"]);
    }

    #[test]
    fn slash_commands_meta_and_reminders_are_cleaned_up() {
        let transcript = log(&[
            json!({"type": "user", "uuid": "0", "parentUuid": null, "isMeta": true, "message": {"content": "<local-command-caveat>x</local-command-caveat>"}}),
            user(
                "1",
                Some("0"),
                json!(
                    "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>"
                ),
            ),
            user(
                "2",
                Some("1"),
                json!(
                    "<local-command-stdout>\u{1b}[2mSet model to opus\u{1b}[22m</local-command-stdout>"
                ),
            ),
            user(
                "3",
                Some("2"),
                json!("hello <system-reminder>secret</system-reminder> there"),
            ),
            user(
                "4",
                Some("3"),
                json!([{"type": "text", "text": "[Request interrupted by user]"}]),
            ),
            json!({"type": "attachment", "uuid": "5", "parentUuid": "4", "attachment": {"type": "queued_command", "prompt": "\n\n<pasted_content id=\"1f74\">\nalso this\n</pasted_content id=\"1f74\">\n"}}),
        ]);
        assert_eq!(
            transcript.blocks(),
            vec![
                Block::Command {
                    name: "/model".to_owned(),
                    args: "opus".to_owned(),
                    output: "Set model to opus".to_owned()
                },
                Block::Prompt {
                    id: "3".to_owned(),
                    text: "hello  there".to_owned(),
                    images: Vec::new()
                },
                Block::Notice {
                    text: "Interrupted".to_owned()
                },
                Block::Prompt {
                    id: "5".to_owned(),
                    text: "also this".to_owned(),
                    images: Vec::new()
                },
            ]
        );
    }

    #[test]
    fn automatic_messages_are_notices_not_prompts() {
        let notification = "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"Fix a &amp;\n b\" finished</summary>\n<result>Done. <summary>no</summary></result>\n</task-notification>";
        let transcript = log(&[
            user("1", None, json!(notification)),
            json!({"type": "attachment", "uuid": "2", "parentUuid": "1", "attachment": {"type": "queued_command", "prompt": notification}}),
            json!({"type": "attachment", "uuid": "3", "parentUuid": "2", "attachment": {"type": "queued_command", "prompt": "<agent-message from=\"a1\">\nreport</agent-message>", "origin": {"kind": "peer", "senderTaskId": "a1"}}}),
            json!({"type": "user", "uuid": "4", "parentUuid": "3", "isMeta": true, "origin": {"kind": "peer"}, "message": {"content": "Another Claude session sent a message:"}}),
            user("5", Some("4"), json!("what is a <task-notification>?")),
        ]);
        let notice = |text: &str| Block::Notice {
            text: text.to_owned(),
        };
        assert_eq!(
            transcript.blocks(),
            vec![
                notice("Agent \"Fix a & b\" finished"),
                notice("Agent \"Fix a & b\" finished"),
                notice("A subagent reported back"),
                notice("Message from another Claude session"),
                Block::Prompt {
                    id: "5".to_owned(),
                    text: "what is a <task-notification>?".to_owned(),
                    images: Vec::new()
                },
            ]
        );
    }

    #[test]
    fn prompts_keep_their_images() {
        let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "cG5n"}});
        let unreadable = json!({"type": "image", "source": {"type": "url", "url": "https://x.y"}});
        let transcript = log(&[
            user(
                "1",
                None,
                json!([{"type": "text", "text": "[Image #1] [Image #2] is [Image #1] right?"}, image, unreadable]),
            ),
            json!({"type": "attachment", "uuid": "2", "parentUuid": "1", "attachment": {"type": "queued_command", "prompt": [{"type": "text", "text": "[Image #3]"}, image]}}),
            user("3", Some("2"), json!("[Image #4] typed")),
        ]);
        let png = || Image::from(&b"png"[..]);
        let prompt = |id: &str, text: &str, images| Block::Prompt {
            id: id.to_owned(),
            text: text.to_owned(),
            images,
        };
        assert_eq!(
            transcript.blocks(),
            vec![
                prompt("1", "is [Image #1] right?", vec![png(), Image::default()]),
                prompt("2", "", vec![png()]),
                prompt("3", "[Image #4] typed", Vec::new()),
            ]
        );
    }

    #[test]
    fn queued_messages_wait_until_claude_takes_them() {
        let queue = |operation: &str, content: Option<&str>| {
            let mut value = json!({"type": "queue-operation", "operation": operation});
            if let Some(content) = content {
                value["content"] = json!(content);
            }
            value
        };
        let notification = "<task-notification>\n</task-notification>";
        let mut entries = vec![
            queue("enqueue", Some(notification)),
            queue(
                "enqueue",
                Some("<pasted_content id=\"1f74\">\nfirst\n</pasted_content id=\"1f74\">"),
            ),
            queue("enqueue", Some("second")),
            queue("enqueue", Some("third")),
        ];
        assert_eq!(log(&entries).queued(), ["first", "second", "third"]);
        // Yours go before the notification that came in earlier.
        entries.push(queue("dequeue", None));
        assert_eq!(log(&entries).queued(), ["second", "third"]);
        entries.push(queue("remove", Some("third")));
        assert_eq!(log(&entries).queued(), ["second"]);
        entries.push(queue("popAll", None));
        assert!(log(&entries).queued().is_empty());
        entries.push(queue("enqueue", Some("lost in a restart")));
        entries.push(json!({"type": "user", "uuid": "1", "promptSource": "typed", "message": {"content": "hi"}}));
        assert!(log(&entries).queued().is_empty());
    }

    #[test]
    fn several_lines_and_the_start_of_the_next_can_come_in_one_read() {
        let lines = [
            user("a", None, json!("Hi")),
            json!({"type":"api-request","request":"nothing to show"}),
            assistant("b", "a", json!({"type":"text","text":"Hello"})),
            assistant("c", "b", json!({"type":"text","text":"Bye"})),
        ]
        .map(|line| format!("{line}\n"))
        .concat();
        let mut whole = Transcript::default();
        assert!(whole.push_bytes(lines.as_bytes()));
        assert_eq!(whole.blocks().len(), 2);
        for cut in 0..lines.len() {
            let mut parts = Transcript::default();
            parts.push_bytes(&lines.as_bytes()[..cut]);
            parts.push_bytes(&lines.as_bytes()[cut..]);
            assert_eq!(parts.blocks(), whole.blocks(), "cut at {cut}");
        }
    }

    #[test]
    fn a_line_split_across_reads_is_parsed_once_complete() {
        let mut transcript = Transcript::default();
        let line = serde_json::to_vec(&user("1", None, json!("hi"))).unwrap();
        let (head, tail) = line.split_at(10);
        assert!(!transcript.push_bytes(head));
        let mut rest = tail.to_vec();
        rest.push(b'\n');
        assert!(transcript.push_bytes(&rest));
        assert_eq!(transcript.blocks().len(), 1);
    }

    #[test]
    fn sidechains_are_ignored() {
        let transcript = log(&[
            user("1", None, json!("main")),
            json!({"type": "user", "uuid": "2", "parentUuid": "1", "isSidechain": true, "message": {"content": "side"}}),
        ]);
        assert_eq!(transcript.blocks().len(), 1);
    }

    #[test]
    fn tool_titles_are_short_and_mcp_names_are_readable() {
        assert_eq!(
            tool_title("Read", &json!({"file_path": "/a/b.rs"})),
            ("Read".to_owned(), "/a/b.rs".to_owned())
        );
        assert_eq!(
            tool_title("Bash", &json!({"command": "ls\n-la"})),
            ("Bash".to_owned(), "ls".to_owned())
        );
        assert_eq!(
            tool_title("mcp__agtk__list_sessions", &json!({"filter": "x"})),
            ("agtk: list_sessions".to_owned(), "x".to_owned())
        );
    }

    fn read(entries: &[Value]) -> Vec<Block> {
        let mut transcript = Transcript::default();
        let mut parent = Value::Null;
        for (index, entry) in entries.iter().enumerate() {
            let mut entry = entry.clone();
            let uuid = format!("entry-{index}");
            entry["uuid"] = uuid.as_str().into();
            entry["parentUuid"] = parent;
            parent = uuid.into();
            transcript.push_bytes(format!("{entry}\n").as_bytes());
        }
        transcript.blocks()
    }

    fn says(text: &str) -> Value {
        json!({"type":"assistant","message":{"content":[{"type":"text","text":text}]}})
    }

    fn uses(name: &str, input: Value) -> Value {
        json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":name,"name":name,"input":input}
        ]}})
    }

    #[test]
    fn what_the_agent_answers_agtk_stays_out_of_the_conversation() {
        let request = format!(
            "Stop hook feedback:\n{}",
            crate::agent_hooks::REPORT_REQUEST
        );
        let timer = json!({
            "type":"user","isMeta":true,"turnOrigin":"scheduled","message":{"content":"Check it"}
        });
        let blocks = read(&[
            json!({"type":"user","message":{"content":"Fix it"}}),
            says("It is fixed."),
            json!({"type":"user","isMeta":true,"message":{"content":request}}),
            uses("mcp__agtk__report_turn_end", json!({"outcome":"done"})),
            says("Reported."),
            // Nobody typed this one, so nothing on screen starts its turn.
            timer,
            says("Nothing changed."),
        ]);
        let shown = blocks.iter().map(|block| match block {
            Block::Prompt { text, .. } => text.as_str(),
            Block::Prose { markdown, .. } => markdown.as_str(),
            _ => "other",
        });
        assert_eq!(
            shown.collect::<Vec<_>>(),
            ["Fix it", "It is fixed.\n\nNothing changed."]
        );
    }

    #[test]
    fn a_summary_of_what_claude_wrote_shows_as_prose() {
        let thinks = |text: &str, display: &str| {
            json!({"type":"assistant","thinkingDisplay":display,"message":{"content":[
                {"type":"thinking","thinking":text}
            ]}})
        };
        let blocks = read(&[
            json!({"type":"user","message":{"content":"Why?"}}),
            thinks("", "updates"),
            thinks("Because of **rounding**.\n\n", "updates"),
            uses("mcp__agtk__ask_user", json!({"title":"Fix it?"})),
            thinks("Let me see.", "summarized"),
        ]);
        assert_eq!(
            blocks[1],
            Block::Prose {
                markdown: "Because of **rounding**.\n\n".to_owned(),
                is_summary: true
            }
        );
        let Block::Activity { steps } = &blocks[2] else {
            panic!("expected activity, got {:?}", blocks[2]);
        };
        assert_eq!(steps[1], Step::Thinking("Let me see.".to_owned()));
        assert_eq!(block_of_ask(&blocks, "Fix it?"), Some(1));

        // Text after it is whole, so the two stay apart.
        let blocks = read(&[thinks("Short.", "updates"), says("All of it.")]);
        assert_eq!(blocks.len(), 2);
    }

    #[test]
    fn an_ask_leads_to_the_message_it_was_asked_in() {
        let prompt = |text: &str| json!({"type":"user","message":{"content":text}});
        let blocks = read(&[
            prompt("Go"),
            says("Working on it."),
            uses("mcp__agtk__ask_user", json!({"title":"Merge it?"})),
            says("Shall I merge it?"),
            prompt("Later"),
            says("Fine. Is **red** or `blue` better?"),
        ]);
        let text_at = |index: Option<usize>| match &blocks[index.unwrap()] {
            Block::Prose { markdown, .. } => markdown.clone(),
            block => panic!("{block:?}"),
        };
        assert_eq!(
            text_at(block_of_ask(&blocks, "Merge it?")),
            "Shall I merge it?"
        );
        // One that agtk found in the message has no marks.
        assert_eq!(
            text_at(block_of_ask(&blocks, "Is red or blue better?")),
            "Fine. Is **red** or `blue` better?"
        );
        assert_eq!(block_of_ask(&blocks, "Something else?"), None);
    }

    #[test]
    fn activity_summary_counts_by_kind() {
        let call = |name: &str, is_error: bool| {
            Step::Tool(ToolCall {
                id: String::new(),
                name: name.to_owned(),
                input: Value::Null,
                result: Some(ToolResult {
                    text: String::new(),
                    is_error,
                }),
            })
        };
        let steps = [
            Step::Thinking("x".to_owned()),
            call("Bash", false),
            call("Bash", true),
            call("Read", false),
            call("Edit", false),
        ];
        assert_eq!(
            activity_summary(&steps),
            "2 commands · Read 1 file · Edited 1 file · 1 failed"
        );
        assert_eq!(
            activity_summary(&[Step::Thinking("x".to_owned())]),
            "Thought"
        );
    }
}
