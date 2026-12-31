//! Turns log entries into the messages and changed files a preview shows.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::{
    ConversationMessage, ConversationRole, LOG_PREVIEW_BYTES, MAX_MESSAGE_CHARS, PromptOrigin, Turn,
};
use crate::persist::PersistResult;
use crate::text::{truncate_chars, unwrap_pasted_content};
use crate::timestamps::parse_utc_millis;

const LAST_MESSAGE_TAIL_BYTES: u64 = 256 * 1024;

pub fn recent_mutated_paths(path: &Path, limit: usize) -> PersistResult<Vec<PathBuf>> {
    let content = read_tail(path, LOG_PREVIEW_BYTES)?;
    let entries = content
        .text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect::<Vec<_>>();
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in entries.iter().rev() {
        let Some(entry) = entry.as_object() else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(blocks) = entry
            .get("message")
            .and_then(Value::as_object)
            .and_then(|message| message.get("content"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for block in blocks {
            let Some(block) = block.as_object() else {
                continue;
            };
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let name = block
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                "edit" | "write" | "multiedit" | "notebookedit"
            ) {
                continue;
            }
            let Some(input) = block.get("input").and_then(Value::as_object) else {
                continue;
            };
            let Some(path) = input
                .get("file_path")
                .or_else(|| input.get("notebook_path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            if seen.insert(path.to_owned()) {
                paths.push(PathBuf::from(path));
                if paths.len() >= limit.max(1) {
                    return Ok(paths);
                }
            }
        }
    }
    Ok(paths)
}

pub(super) fn conversation_messages(content: &str) -> Vec<ConversationMessage> {
    jsonl_entries(content)
        .into_iter()
        .filter_map(|entry| {
            let (role, text) = message(&entry)?;
            let text = text.trim();
            if text.is_empty() || (role == ConversationRole::User && skip_user_text(text)) {
                return None;
            }
            Some(ConversationMessage {
                role,
                text: truncate_chars(text, MAX_MESSAGE_CHARS),
                timestamp: entry
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(|stamp| parse_utc_millis(stamp.as_bytes())),
            })
        })
        .collect()
}

/// Whether agtk asked here how the turn ended. What the agent says after it is
/// no part of its message, which came before.
fn is_report_request(entry: &Map<String, Value>) -> bool {
    entry.get("isMeta").and_then(Value::as_bool) == Some(true)
        && message(entry).is_some_and(|(_, text)| crate::agent_hooks::is_report_request(&text))
}

/// The last thing the agent said, read from the end of the log. A short tail
/// usually holds it; a long run of tool output after it needs the longer one.
pub(super) fn last_agent_message(
    path: &Path,
    max_chars: usize,
) -> PersistResult<Option<ConversationMessage>> {
    for limit in [LAST_MESSAGE_TAIL_BYTES, LOG_PREVIEW_BYTES] {
        let content = read_tail(path, limit)?;
        let mut found = None;
        for line in content.text.lines().rev() {
            let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            // Older Claude logs keep subagent turns in the main log.
            if entry.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if is_report_request(&entry) {
                found = None;
                continue;
            }
            let Some((role, text)) = message(&entry) else {
                continue;
            };
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            let is_prompt = role == ConversationRole::User
                && entry.get("isMeta").and_then(Value::as_bool) != Some(true)
                && !skip_user_text(text);
            if is_prompt && found.is_some() {
                // The turn starts here, and agtk asked nothing in it.
                break;
            }
            if role == ConversationRole::Assistant && found.is_none() {
                found = Some(ConversationMessage {
                    role,
                    text: truncate_chars(text, max_chars),
                    timestamp: entry
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(|stamp| parse_utc_millis(stamp.as_bytes())),
                });
            }
        }
        if found.is_some() || !content.is_truncated {
            return Ok(found);
        }
    }
    Ok(None)
}

/// The agent's closing message with the prompt before it. None while the agent
/// has yet to answer, and when an error ended the turn.
pub(super) fn last_turn(path: &Path) -> PersistResult<Option<Turn>> {
    let content = read_tail(path, LAST_MESSAGE_TAIL_BYTES)?;
    let flagged = |entry: &Map<String, Value>, flag: &str| {
        entry.get(flag).and_then(Value::as_bool) == Some(true)
    };
    let mut answer = None;
    for line in content.text.lines().rev() {
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if is_report_request(&entry) {
            answer = None;
            continue;
        }
        if ["isSidechain", "isMeta", "isCompactSummary"]
            .iter()
            .any(|flag| flagged(&entry, flag))
        {
            continue;
        }
        let Some((role, text)) = message(&entry) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() || (role == ConversationRole::User && skip_user_text(text)) {
            continue;
        }
        match (role, answer.take()) {
            (ConversationRole::Assistant, None) if flagged(&entry, "isApiErrorMessage") => {
                return Ok(None);
            }
            (ConversationRole::Assistant, None) => answer = Some(text.to_owned()),
            // What the agent said earlier in the turn.
            (ConversationRole::Assistant, found) => answer = found,
            (ConversationRole::User, None) => return Ok(None),
            (ConversationRole::User, Some(answer)) => {
                return Ok(Some(Turn {
                    prompt: Some(text.to_owned()),
                    answer,
                }));
            }
        }
    }
    // The prompt is further back than the tail of the log.
    Ok(answer.map(|answer| Turn {
        prompt: None,
        answer,
    }))
}

/// The message in which the agent asked `question` around `at`, without its bold
/// and code marks: the one that has it, or else the last one of that turn, as an
/// agent words the question apart when it reports one.
pub(super) fn message_that_asked(
    path: &Path,
    question: &str,
    at: u64,
) -> PersistResult<Option<String>> {
    let content = read_tail(path, u64::MAX)?;
    // agtk cuts a long one off.
    let question = question.trim_end_matches('…').trim_end();
    let mut last_of_turn = None;
    for line in content.text.lines().rev() {
        let Ok(Value::Object(entry)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if is_report_request(&entry) {
            last_of_turn = None;
            continue;
        }
        if ["isSidechain", "isMeta", "isCompactSummary"]
            .iter()
            .any(|flag| entry.get(*flag).and_then(Value::as_bool) == Some(true))
        {
            continue;
        }
        let Some((role, text)) = message(&entry) else {
            continue;
        };
        let text = text.trim();
        if text.is_empty() || (role == ConversationRole::User && skip_user_text(text)) {
            continue;
        }
        if role == ConversationRole::Assistant {
            if text.replace("**", "").replace('`', "").contains(question) {
                return Ok(Some(text.to_owned()));
            }
            last_of_turn.get_or_insert_with(|| text.to_owned());
            continue;
        }
        let sent_at = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|stamp| parse_utc_millis(stamp.as_bytes()));
        if sent_at.is_some_and(|sent_at| sent_at <= at) {
            return Ok(last_of_turn);
        }
        last_of_turn = None;
    }
    Ok(None)
}

/// Who sent the prompt with this id, or `None` while the log does not have it.
pub(super) fn prompt_origin(path: &Path, prompt_id: &str) -> PersistResult<Option<PromptOrigin>> {
    let content = read_tail(path, LAST_MESSAGE_TAIL_BYTES)?;
    // A skill the prompt runs is logged under the same id, so the first one counts.
    Ok(content.text.lines().find_map(|line| {
        if !line.contains(prompt_id) {
            return None;
        }
        let entry = serde_json::from_str::<Value>(line).ok()?;
        let field = |name: &str| entry.get(name).and_then(Value::as_str);
        if field("type") != Some("user") || field("promptId") != Some(prompt_id) {
            return None;
        }
        let is_user = match field("turnOrigin") {
            Some(origin) => origin == "human",
            // Older versions only mark what the user did not write.
            None => entry.get("isMeta").and_then(Value::as_bool) != Some(true),
        };
        Some(if is_user {
            PromptOrigin::User
        } else {
            PromptOrigin::Automatic
        })
    }))
}

/// Whether the text in an entry's thinking blocks is what Claude said, from the
/// entry's `thinkingDisplay`. What Claude writes right before a tool call can come
/// back as a summary in such a block; its reasoning is then an empty one.
pub(crate) fn thinking_is_said(display: Option<&Value>) -> bool {
    display.and_then(Value::as_str) == Some("updates")
}

pub(super) fn message(entry: &Map<String, Value>) -> Option<(ConversationRole, String)> {
    match entry.get("type").and_then(Value::as_str) {
        Some("user" | "assistant") => {
            let role = if entry.get("type").and_then(Value::as_str) == Some("user") {
                ConversationRole::User
            } else {
                ConversationRole::Assistant
            };
            let content = entry.get("message")?.as_object()?.get("content")?;
            let text = extract_text(content, "text").or_else(|| {
                thinking_is_said(entry.get("thinkingDisplay"))
                    .then(|| extract_text(content, "thinking"))?
            })?;
            Some(match role {
                ConversationRole::User => (role, unwrap_pasted_content(&text)),
                ConversationRole::Assistant => (role, text),
            })
        }
        Some("response_item") => {
            let payload = entry.get("payload")?.as_object()?;
            let role = match payload.get("role").and_then(Value::as_str) {
                Some("user") => ConversationRole::User,
                Some("assistant") => ConversationRole::Assistant,
                _ => return None,
            };
            extract_text(payload.get("content")?, "text").map(|text| (role, text))
        }
        _ => None,
    }
}

/// The content itself, or what its first block with `field` has there.
fn extract_text(content: &Value, field: &str) -> Option<String> {
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    content
        .as_array()?
        .iter()
        .find_map(|block| block.as_object()?.get(field)?.as_str().map(str::to_owned))
}

pub(super) fn jsonl_entries(content: &str) -> Vec<Map<String, Value>> {
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter_map(|value| value.as_object().cloned())
        .collect()
}

pub(super) fn string_field(object: &Map<String, Value>, fields: &[&str]) -> Option<String> {
    fields.iter().find_map(|field| {
        object
            .get(*field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

pub(super) fn skip_user_text(text: &str) -> bool {
    text.starts_with("# AGENTS.md")
        || text.starts_with("# INSTRUCTIONS")
        || text.starts_with('<')
        || text.contains("<environment_context>")
}

pub(super) fn first_line(text: &str, max_chars: usize) -> String {
    let line = text.lines().next().unwrap_or(text).trim();
    let line = line
        .strip_prefix("Please ")
        .or_else(|| line.strip_prefix("please "))
        .unwrap_or(line);
    truncate_chars(line, max_chars)
}

pub(super) fn validate_provider_session_id(value: &str) -> PersistResult<()> {
    // Claude and Codex use UUIDs. The ID goes into argv after --resume, so a
    // leading '-' would read as a flag.
    if !(1..=240).contains(&value.len())
        || value.starts_with(['-', '.'])
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("provider session ID is invalid".into());
    }
    Ok(())
}

pub(super) struct TailContent {
    pub(super) text: String,
    pub(super) is_truncated: bool,
}

pub(super) fn read_tail(path: &Path, limit: u64) -> PersistResult<TailContent> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let start = size.saturating_sub(limit);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0
        && let Some(newline) = text.find('\n')
    {
        text.drain(..=newline);
    }
    Ok(TailContent {
        text,
        is_truncated: start > 0,
    })
}
