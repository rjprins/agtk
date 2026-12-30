//! The comments an agent wants to post on a pull request it reviewed, and what
//! the user decided about each. The agent writes them to a file in the review
//! checkout. agtk shows them in one ask and posts what the user approved. See
//! docs/decisions/0016-review-comments.md.

use std::collections::HashMap;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Component, Path};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::azure::{AzureClient, AzureResult, PrThread};
use crate::git;
use crate::session::SessionKind;

/// The file in the review checkout that the agent writes.
pub const FILE: &str = "REVIEW.json";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MAX_COMMENTS: usize = 100;
/// Lines of code that show above and below the one a comment is about.
const CODE_AROUND: usize = 3;
const MAX_CODE_LINE_CHARS: usize = 200;

/// What agtk adds to the prompt of a review.
pub const INSTRUCTIONS: &str = r#"agtk shows the user your review comments one at a time, to approve, change or reject, and then posts the approved ones itself. For that, also write each comment that you would post to REVIEW.json in the top folder of this checkout, next to anything else you write:

{"comments": [{"id": 1, "kind": "suggestion", "file": "src/app.py", "line": 12, "comment": "The text to post.", "reason": "Why it matters."}]}

- kind is blocking, suggestion, question or nit.
- file is the path from the top folder, and line is a line in the new version of that file. Leave both out for a comment on the pull request as a whole.
- comment is the text exactly as it should be posted, in Markdown.
- reason is for the user only and is not posted: why it matters, and how sure you are.
- When there is nothing to post, comments is an empty list.
- When a comment has to change later, change it in this file and keep its id. Give a new comment a new id.
- Do not post the comments yourself, unless the user asks you to, and do not commit this file."#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Blocking,
    Question,
    Suggestion,
    Nit,
}

impl Kind {
    /// The agent's word for it. One that agtk does not know changes nothing about
    /// the comment, so it is no reason to refuse the review.
    fn from_word(word: &str) -> Self {
        match word.trim().to_ascii_lowercase().as_str() {
            "blocking" | "blocker" => Self::Blocking,
            "question" => Self::Question,
            "nit" => Self::Nit,
            _ => Self::Suggestion,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Blocking => "Blocking",
            Self::Question => "Question",
            Self::Suggestion => "Suggestion",
            Self::Nit => "Nit",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    #[default]
    Open,
    Approved,
    Rejected,
    /// On the pull request, in this thread.
    Posted(u64),
}

/// Code around the line of a comment, as the agent saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Code {
    pub first_line: usize,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    /// The agent's own name for it, which stays when it changes the text.
    pub id: String,
    pub kind: Kind,
    /// From the top of the checkout. None for the pull request as a whole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// What the agent wrote.
    pub written: String,
    /// What the user made of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<Code>,
    #[serde(default)]
    pub decision: Decision,
    /// What the user wrote to the agent about it, until the agent changes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remark: Option<String>,
}

impl Comment {
    /// The text to post.
    pub fn text(&self) -> &str {
        self.edited.as_deref().unwrap_or(&self.written)
    }

    /// Where it goes, such as `src/app.py:12`.
    pub fn place(&self) -> String {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => format!("{file}:{line}"),
            (Some(file), None) => file.clone(),
            (None, _) => "The pull request as a whole".to_owned(),
        }
    }

    /// The first line of its text, to name it in a list.
    pub fn summary(&self) -> String {
        let line = self.text().lines().find(|line| !line.trim().is_empty());
        crate::text::truncate_chars(line.unwrap_or_default().trim(), 120)
    }

    /// The prompt with what the user says about this comment.
    pub fn discuss_prompt(&self, text: &str) -> String {
        format!(
            "> Review comment {} in {FILE}, {}: {}\n\n{text}",
            self.id,
            self.place(),
            self.summary()
        )
    }

    /// The thread that has this comment already: the agent or an earlier try
    /// posted it.
    pub fn thread_in(&self, threads: &[PrThread]) -> Option<u64> {
        let words = |text: &str| {
            text.split_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let own = words(self.text());
        threads
            .iter()
            .find(|thread| {
                let file = thread.file_path.as_deref();
                file.map(|file| file.trim_start_matches('/')) == self.file.as_deref()
                    && thread
                        .comments
                        .first()
                        .is_some_and(|first| words(&first.content) == own)
            })
            .map(|thread| thread.id)
    }
}

/// The comments of one review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Review {
    pub pull_request: u64,
    /// The commit that the agent reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Tells whether the agent changed its file since.
    pub source: String,
    /// Those that keep the pull request from merging first.
    pub comments: Vec<Comment>,
}

impl Review {
    fn count(&self, is_counted: impl Fn(Decision) -> bool) -> usize {
        self.comments
            .iter()
            .filter(|comment| is_counted(comment.decision))
            .count()
    }

    pub fn open(&self) -> usize {
        self.count(|decision| decision == Decision::Open)
    }

    pub fn approved(&self) -> usize {
        self.count(|decision| decision == Decision::Approved)
    }

    /// Nothing is left to decide or to post.
    pub fn is_settled(&self) -> bool {
        self.open() + self.approved() == 0
    }

    /// The prompt with what the user says about the review as a whole.
    pub fn discuss_prompt(&self, text: &str) -> String {
        let id = self.pull_request;
        format!("> The review comments on PR #{id}, in {FILE}\n\n{text}")
    }

    pub fn comment_mut(&mut self, id: &str) -> Option<&mut Comment> {
        self.comments.iter_mut().find(|comment| comment.id == id)
    }

    /// The comment to decide after the one at `index`. After the last it starts
    /// over.
    pub fn next_open(&self, index: usize) -> Option<usize> {
        let count = self.comments.len();
        (1..=count)
            .map(|step| (index + step) % count)
            .find(|index| self.comments[*index].decision == Decision::Open)
    }

    /// What is left to do, as the title of the ask.
    pub fn title(&self) -> String {
        let id = self.pull_request;
        let comments = |count: usize| {
            if count == 1 {
                "review comment"
            } else {
                "review comments"
            }
        };
        let (open, all) = (self.open(), self.comments.len());
        if open == all {
            format!("PR #{id}: {all} {} to decide", comments(all))
        } else if open > 0 {
            format!("PR #{id}: {open} of {all} {} to decide", comments(all))
        } else if self.approved() > 0 {
            let approved = self.approved();
            format!("PR #{id}: {approved} {} to post", comments(approved))
        } else {
            format!("PR #{id}: no review comments left to post")
        }
    }

    /// The comments in a few lines, for where they do not show one by one.
    pub fn about(&self) -> String {
        self.comments
            .iter()
            .map(|comment| {
                format!(
                    "- **{}**, `{}`: {}",
                    comment.kind.label(),
                    comment.place(),
                    comment.summary()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Takes over what the user decided in `before`, for the comments whose text
    /// is still the same. One that the agent changed has to be decided again.
    #[must_use]
    pub fn with_decisions_of(mut self, before: &Self) -> Self {
        for comment in &mut self.comments {
            let same = before.comments.iter().find(|old| {
                (&old.id, &old.written, &old.file) == (&comment.id, &comment.written, &comment.file)
            });
            if let Some(old) = same {
                comment.edited.clone_from(&old.edited);
                comment.decision = old.decision;
                comment.remark.clone_from(&old.remark);
            }
        }
        self
    }
}

/// Tells the agent of a review how to hand over its comments. Claude keeps it in
/// its system prompt, so that it is still there after a restart.
pub fn add_instructions(kind: SessionKind, args: &mut Vec<String>, prompt: &mut Option<String>) {
    const FLAG: &str = "--append-system-prompt";
    if kind == SessionKind::Claude && !args.iter().any(|arg| arg.starts_with(FLAG)) {
        args.extend([FLAG.to_owned(), INSTRUCTIONS.to_owned()]);
    } else if let Some(prompt) = prompt {
        prompt.push_str("\n\n");
        prompt.push_str(INSTRUCTIONS);
    }
}

/// Why agtk cannot show the comments that an agent wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The content that is not right.
    pub source: String,
    /// For the agent to act on.
    pub reason: String,
}

/// Reads the comments that the agent wrote in the checkout of its review.
/// `known` is the content that the user has already. Without it, a file from
/// before `since`, in Unix milliseconds, is from an earlier review.
pub fn read(
    checkout: &Path,
    pull_request: u64,
    since: u64,
    known: Option<&str>,
) -> Result<Option<Review>, Refusal> {
    let path = checkout.join(FILE);
    // The author of the pull request controls the rest of the checkout: a link
    // could lead anywhere.
    let Some(metadata) = fs::symlink_metadata(&path)
        .ok()
        .filter(fs::Metadata::is_file)
    else {
        return Ok(None);
    };
    let written_at = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_millis());
    if known.is_none() && written_at < u128::from(since) {
        return Ok(None);
    }
    let refuse = |source: String, reason: String| Err(Refusal { source, reason });
    if metadata.len() > MAX_FILE_BYTES {
        let reason = format!("it is larger than {} kB", MAX_FILE_BYTES / 1024);
        return refuse(metadata.len().to_string(), reason);
    }
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) => return refuse(written_at.to_string(), error.to_string()),
    };
    let source = source_of(&content);
    let in_commit = |file: &str| {
        let output = git::run(checkout, ["show", &format!("HEAD:./{file}")]).ok()?;
        output.status.success().then_some(output.stdout)
    };
    // One that came with the pull request is its author's.
    if known == Some(source.as_str())
        || in_commit(FILE).is_some_and(|own| own == content.as_bytes())
    {
        return Ok(None);
    }
    let revision = git::optional(checkout, ["rev-parse", "HEAD"]);
    let mut review = match parse(&content, pull_request, revision) {
        Ok(review) => review,
        Err(reason) => return refuse(source, reason),
    };
    let mut files = HashMap::<String, Option<String>>::new();
    for comment in &mut review.comments {
        let Some((file, line)) = comment.file.as_ref().zip(comment.line) else {
            continue;
        };
        let text = files.entry(file.clone()).or_insert_with(|| {
            in_commit(file).map(|text| String::from_utf8_lossy(&text).into_owned())
        });
        comment.code = text.as_deref().and_then(|text| code_around(text, line));
        if comment.code.is_none() {
            let id = &comment.id;
            return refuse(
                source,
                format!("comment {id} is on line {line} of {file}, which has no such line"),
            );
        }
    }
    Ok(Some(review))
}

/// What came of posting comments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Posting {
    /// Nothing went out: the user has to know this first.
    Held(String),
    /// By comment, its thread or why it could not be posted. Those after a
    /// failed one were not tried.
    Tried(Vec<(String, Result<u64, String>)>),
}

/// Posts the approved comments of a review. It first looks whether the pull
/// request is still what the agent reviewed, unless the user knows it is not.
pub fn post(
    client: &AzureClient,
    project_root: &Path,
    checkout: &Path,
    review: &Review,
    anyway: bool,
) -> AzureResult<Posting> {
    let id = review.pull_request;
    if !anyway {
        let (status, head) = client.status_and_head(project_root, id)?;
        if status != "active" {
            return Ok(Posting::Held(format!("PR #{id} is already {status}.")));
        }
        let has_seen = |head: &str, revision: &str| {
            let is_commit = head.bytes().all(|byte| byte.is_ascii_hexdigit());
            is_commit && git::succeeds(checkout, ["merge-base", "--is-ancestor", head, revision])
        };
        if let Some((head, revision)) = head.zip(review.revision.as_ref())
            && !has_seen(&head, revision)
        {
            return Ok(Posting::Held(format!(
                "PR #{id} has commits that came after this review. A comment can be out of date, \
                 or end up on the wrong line."
            )));
        }
    }
    let threads = client.threads(project_root, id)?;
    let mut tried = Vec::new();
    let approved = |comment: &&Comment| comment.decision == Decision::Approved;
    for comment in review.comments.iter().filter(approved) {
        let result = match comment.thread_in(&threads) {
            Some(thread) => Ok(thread),
            None => {
                let place = comment.file.as_deref().map(|file| (file, comment.line));
                let posted = client.comment(project_root, id, place, comment.text());
                posted.map_err(|error| error.to_string())
            }
        };
        let has_failed = result.is_err();
        tried.push((comment.id.clone(), result));
        if has_failed {
            break;
        }
    }
    Ok(Posting::Tried(tried))
}

/// Names the content of the agent's file.
fn source_of(content: &str) -> String {
    let mut hasher = DefaultHasher::new();
    content.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Reads the comments the agent wrote for `pull_request`. The error is for the
/// agent to act on.
pub fn parse(content: &str, pull_request: u64, revision: Option<String>) -> Result<Review, String> {
    #[derive(Deserialize)]
    struct File {
        comments: Vec<Written>,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Number(u64),
        Text(String),
    }
    #[derive(Deserialize)]
    struct Written {
        id: Id,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        line: Option<u32>,
        comment: String,
        #[serde(default)]
        reason: Option<String>,
    }

    let file: File = serde_json::from_str(content).map_err(|error| error.to_string())?;
    if file.comments.len() > MAX_COMMENTS {
        return Err(format!("it has more than {MAX_COMMENTS} comments"));
    }
    let mut comments: Vec<Comment> = Vec::new();
    for written in file.comments {
        let id = match written.id {
            Id::Number(number) => number.to_string(),
            Id::Text(text) => text.trim().to_owned(),
        };
        if comments.iter().any(|comment| comment.id == id) {
            return Err(format!("two comments have the id {id}"));
        }
        let text = written.comment.trim();
        if text.is_empty() {
            return Err(format!("comment {id} has no text"));
        }
        let file = written
            .file
            .map(|file| {
                let file = file.trim();
                let file = file.strip_prefix("./").unwrap_or(file);
                file.trim_start_matches('/').to_owned()
            })
            .filter(|file| !file.is_empty());
        if file.as_deref().is_some_and(|file| !is_inside(file)) {
            return Err(format!("the file of comment {id} is not in the checkout"));
        }
        comments.push(Comment {
            id,
            kind: Kind::from_word(&written.kind),
            line: written.line.filter(|line| *line > 0 && file.is_some()),
            file,
            written: text.to_owned(),
            edited: None,
            reason: written
                .reason
                .map(|reason| reason.trim().to_owned())
                .filter(|reason| !reason.is_empty()),
            code: None,
            decision: Decision::Open,
            remark: None,
        });
    }
    comments.sort_by_key(|comment| comment.kind);
    Ok(Review {
        pull_request,
        revision,
        source: source_of(content),
        comments,
    })
}

/// Whether a path from the top of the checkout stays in there.
fn is_inside(file: &str) -> bool {
    Path::new(file)
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

/// The code around `line` in the text of a file.
pub fn code_around(text: &str, line: u32) -> Option<Code> {
    let line = usize::try_from(line).ok()?.checked_sub(1)?;
    let first = line.saturating_sub(CODE_AROUND);
    let lines = text
        .lines()
        .skip(first)
        .take(line - first + CODE_AROUND + 1)
        .map(|line| crate::text::truncate_chars(line, MAX_CODE_LINE_CHARS))
        .collect::<Vec<_>>();
    // The file can have changed since, or the agent miscounted.
    (first + lines.len() > line).then_some(Code {
        first_line: first + 1,
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::azure::PrThreadComment;

    const TWO: &str = r#"{"comments":[
        {"id":1,"kind":"nit","file":"./src/a.rs","line":3,"comment":" Rename it. "},
        {"id":"two","kind":"BLOCKING","file":"/src/b.rs","line":9,"comment":"It crashes.","reason":"I ran it."}
    ]}"#;

    fn read(content: &str) -> Review {
        parse(content, 7, Some("abc".to_owned())).unwrap()
    }

    #[test]
    fn the_example_in_the_instructions_is_what_agtk_reads() {
        let example = INSTRUCTIONS
            .lines()
            .find(|line| line.starts_with('{'))
            .unwrap();
        let review = read(example);
        assert_eq!(review.comments.len(), 1);
        assert_eq!(review.comments[0].place(), "src/app.py:12");
        assert_eq!(review.comments[0].kind, Kind::Suggestion);
    }

    #[test]
    fn comments_come_with_the_blocking_ones_first_and_paths_from_the_top() {
        let review = read(TWO);
        let places = review.comments.iter().map(Comment::place);
        assert_eq!(places.collect::<Vec<_>>(), ["src/b.rs:9", "src/a.rs:3"]);
        assert_eq!(review.comments[1].text(), "Rename it.");
        assert_eq!(review.title(), "PR #7: 2 review comments to decide");
        assert!(read(r#"{"comments":[]}"#).is_settled());
        // Without a file there is no line.
        let whole = read(r#"{"comments":[{"id":1,"line":4,"comment":"Nice."}]}"#);
        assert_eq!(
            (&whole.comments[0].file, whole.comments[0].line),
            (&None, None)
        );
    }

    #[test]
    fn a_file_that_cannot_be_right_is_refused_with_the_reason() {
        let error = |content: &str| parse(content, 7, None).unwrap_err();
        assert!(error("{").contains("EOF"));
        assert!(error(r#"{"comments":[{"id":1}]}"#).contains("comment"));
        assert!(error(r#"{"comments":[{"id":1,"comment":" "}]}"#).contains("no text"));
        let twice = r#"{"comments":[{"id":1,"comment":"a"},{"id":"1","comment":"b"}]}"#;
        assert!(error(twice).contains("two comments"));
        let outside = r#"{"comments":[{"id":1,"file":"../../.ssh/id","line":1,"comment":"a"}]}"#;
        assert!(error(outside).contains("not in the checkout"));
    }

    #[test]
    fn a_decision_stands_until_the_agent_changes_the_text() {
        let mut before = read(TWO);
        before.comment_mut("1").unwrap().decision = Decision::Posted(31);
        let blocking = before.comment_mut("two").unwrap();
        blocking.decision = Decision::Approved;
        blocking.edited = Some("It crashes on Mondays.".to_owned());

        // It only moved, as the code above it grew.
        let moved = read(&TWO.replace("\"line\":9", "\"line\":12")).with_decisions_of(&before);
        assert_eq!(moved.comments[0].decision, Decision::Approved);
        assert_eq!(moved.comments[0].text(), "It crashes on Mondays.");
        assert_eq!(moved.comments[1].decision, Decision::Posted(31));

        // A next review that starts at 1 again has nothing to do with that one.
        let next = TWO
            .replace("Rename it.", "Drop it.")
            .replace("It crashes.", "It hangs.");
        let next = read(&next).with_decisions_of(&before);
        assert_eq!(next.open(), 2);
        assert_eq!(next.comments[0].text(), "It hangs.");
    }

    #[test]
    fn the_title_says_what_is_left() {
        let mut review = read(TWO);
        review.comments[0].decision = Decision::Approved;
        assert_eq!(review.title(), "PR #7: 1 of 2 review comments to decide");
        assert_eq!(review.next_open(0), Some(1));
        assert_eq!(review.next_open(1), Some(1));
        review.comments[1].decision = Decision::Rejected;
        assert_eq!(review.title(), "PR #7: 1 review comment to post");
        assert_eq!(review.next_open(0), None);
        assert!(!review.is_settled());
        review.comments[0].decision = Decision::Posted(4);
        assert!(review.is_settled());
        assert_eq!(review.title(), "PR #7: no review comments left to post");
    }

    #[test]
    fn a_comment_that_is_on_the_pull_request_already_is_found() {
        let thread = |file: Option<&str>, content: &str| PrThread {
            id: 40,
            status: "active".to_owned(),
            file_path: file.map(str::to_owned),
            line: Some(9),
            comments: vec![PrThreadComment {
                id: 1,
                author: "Me".to_owned(),
                author_unique_name: None,
                content: content.to_owned(),
                updated_at: 0,
            }],
        };
        let review = read(TWO);
        let comment = &review.comments[0];
        let found = |file, content| comment.thread_in(&[thread(file, content)]);
        assert_eq!(found(Some("/src/b.rs"), "It  crashes.\r\n"), Some(40));
        assert_eq!(found(Some("/src/a.rs"), "It crashes."), None);
        assert_eq!(found(None, "It crashes."), None);
        assert_eq!(found(Some("/src/b.rs"), "It crashes a lot."), None);
    }

    #[test]
    fn the_instructions_go_where_the_agent_keeps_them() {
        let start = |kind, args: &[&str]| {
            let mut args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
            let mut prompt = Some("/review-pr 7".to_owned());
            add_instructions(kind, &mut args, &mut prompt);
            (args, prompt.unwrap())
        };
        let (args, prompt) = start(SessionKind::Claude, &["--model", "opus"]);
        assert_eq!(args[2..], ["--append-system-prompt", INSTRUCTIONS]);
        assert_eq!(prompt, "/review-pr 7");
        // Claude reads only one of these.
        let (args, prompt) = start(SessionKind::Claude, &["--append-system-prompt=Be kind."]);
        assert_eq!(args.len(), 1);
        assert!(prompt.starts_with("/review-pr 7\n\nagtk shows"));
        let (args, prompt) = start(SessionKind::Codex, &[]);
        assert!(args.is_empty() && prompt.ends_with(INSTRUCTIONS));
    }

    #[test]
    fn code_shows_around_the_line_also_at_the_edges_of_the_file() {
        let text = (1..=9).map(|n| format!("line {n}\n")).collect::<String>();
        let code = code_around(&text, 5).unwrap();
        assert_eq!((code.first_line, code.lines.len()), (2, 7));
        assert_eq!(code.lines[3], "line 5");
        let top = code_around(&text, 1).unwrap();
        assert_eq!((top.first_line, top.lines.len()), (1, 4));
        let end = code_around(&text, 9).unwrap();
        assert_eq!((end.first_line, end.lines.len()), (6, 4));
        assert_eq!(code_around(&text, 10), None);
        assert_eq!(code_around(&text, 0), None);
    }

    #[test]
    fn a_remark_names_the_comment_it_is_about() {
        let review = read(TWO);
        assert_eq!(
            review.comments[0].discuss_prompt("Are you sure?"),
            "> Review comment two in REVIEW.json, src/b.rs:9: It crashes.\n\nAre you sure?"
        );
    }
}
