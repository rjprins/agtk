//! The prompts Claude Code offers on Up in its input, read from the history
//! file it keeps for every project.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// As many as Claude Code offers.
const MAX_PROMPTS: usize = 100;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    display: String,
    #[serde(default)]
    pasted_contents: HashMap<String, Pasted>,
    project: Option<String>,
    session_id: Option<String>,
}

/// Pasted text that Claude shows as a placeholder in the prompt. Large pastes
/// are kept in a cache file named by their hash.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pasted {
    #[serde(rename = "type")]
    kind: Option<String>,
    content: Option<String>,
    content_hash: Option<String>,
}

/// The prompts sent in the project Claude runs in at `projects` (one path,
/// or its forms), newest first. As in Claude, those of conversation
/// `conversation_id` come before the others, and Claude's placeholders for
/// pasted text are filled back in. A prompt shows once, where it is newest.
pub fn load(
    claude_config_dir: &Path,
    projects: &[PathBuf],
    conversation_id: Option<&str>,
) -> Vec<String> {
    let Ok(log) = fs::read_to_string(claude_config_dir.join("history.jsonl")) else {
        return Vec::new();
    };
    let in_project = |entry: &Entry| {
        entry
            .project
            .as_deref()
            .is_some_and(|project| projects.iter().any(|path| path.as_os_str() == project))
    };
    let mut current = Vec::new();
    let mut others = Vec::new();
    for line in log.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Entry>(line) else {
            continue;
        };
        if conversation_id.is_some() && entry.session_id.as_deref() == conversation_id {
            current.push(entry);
        } else if in_project(&entry) {
            others.push(entry);
        }
        if current.len() + others.len() >= MAX_PROMPTS {
            break;
        }
    }
    let mut prompts: Vec<String> = Vec::new();
    for entry in current.iter().chain(&others) {
        let prompt = expand(entry, claude_config_dir);
        if !prompt.trim().is_empty() && !prompts.contains(&prompt) {
            prompts.push(prompt);
        }
    }
    prompts
}

/// The prompt as it was sent: each `[Pasted text #1 +3 lines]` that Claude
/// shows for pasted text, or `[...Truncated text #2 +80 lines...]` for the
/// middle of a long prompt, replaced by that text.
fn expand(entry: &Entry, claude_config_dir: &Path) -> String {
    let mut prompt = String::with_capacity(entry.display.len());
    let mut rest = entry.display.as_str();
    while let Some(start) = rest.find('[') {
        prompt.push_str(&rest[..start]);
        rest = &rest[start..];
        let pasted = placeholder(rest).and_then(|(id, length)| {
            let text = pasted_text(entry.pasted_contents.get(id)?, claude_config_dir)?;
            Some((text, length))
        });
        match pasted {
            Some((text, length)) => {
                prompt.push_str(&text);
                rest = &rest[length..];
            }
            None => {
                prompt.push('[');
                rest = &rest[1..];
            }
        }
    }
    prompt.push_str(rest);
    prompt
}

/// The id of the paste that `text` starts with a placeholder for, and the
/// placeholder's length.
fn placeholder(text: &str) -> Option<(&str, usize)> {
    let rest = text
        .strip_prefix("[Pasted text #")
        .or_else(|| text.strip_prefix("[...Truncated text #"))?;
    let digits = rest.find(|c: char| !c.is_ascii_digit())?;
    let (id, mut after) = rest.split_at(digits);
    if id.is_empty() {
        return None;
    }
    if let Some(count) = after.strip_prefix(" +") {
        let digits = count.find(|c: char| !c.is_ascii_digit())?;
        let unit = count[digits..].strip_prefix(" line")?;
        after = unit.strip_prefix('s').unwrap_or(unit);
    }
    let after = after.trim_start_matches('.').strip_prefix(']')?;
    Some((id, text.len() - after.len()))
}

fn pasted_text(pasted: &Pasted, claude_config_dir: &Path) -> Option<String> {
    if pasted.kind.as_deref().is_some_and(|kind| kind != "text") {
        return None;
    }
    if let Some(content) = &pasted.content {
        return Some(content.clone());
    }
    let hash = pasted
        .content_hash
        .as_deref()
        .filter(|hash| !hash.is_empty() && hash.chars().all(|c| c.is_ascii_alphanumeric()))?;
    fs::read_to_string(
        claude_config_dir
            .join("paste-cache")
            .join(format!("{hash}.txt")),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_history(dir: &Path, entries: &[serde_json::Value]) {
        let lines = entries
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(dir.join("history.jsonl"), lines + "\n").unwrap();
    }

    #[test]
    fn the_conversation_comes_first_then_the_project_newest_first() {
        let config = tempfile::tempdir().unwrap();
        let entry = |display: &str, project: &str, session: &str| {
            serde_json::json!({
                "display": display,
                "pastedContents": {},
                "timestamp": 1,
                "project": project,
                "sessionId": session,
            })
        };
        write_history(
            config.path(),
            &[
                entry("first", "/w/agtk", "a"),
                entry("elsewhere", "/w/other", "c"),
                entry("second", "/w/agtk", "b"),
                entry("again", "/w/agtk", "a"),
                entry("third", "/w/agtk", "b"),
                entry("again", "/w/agtk", "b"),
            ],
        );
        let projects = [PathBuf::from("/w/agtk")];
        assert_eq!(
            load(config.path(), &projects, Some("a")),
            ["again", "first", "third", "second"]
        );
        assert_eq!(
            load(config.path(), &projects, None),
            ["again", "third", "second", "first"]
        );
        assert!(load(config.path(), &[PathBuf::from("/w/none")], None).is_empty());
        assert!(load(&config.path().join("missing"), &projects, None).is_empty());
    }

    #[test]
    fn pasted_text_is_filled_back_in() {
        let config = tempfile::tempdir().unwrap();
        fs::create_dir(config.path().join("paste-cache")).unwrap();
        fs::write(config.path().join("paste-cache/ab12.txt"), "big\npaste").unwrap();
        write_history(
            config.path(),
            &[serde_json::json!({
                "display": "see [Pasted text #1 +1 lines] and [Pasted text #2], [Image #3] [x] [...Truncated text #4 +9 lines...] [Pasted text #9]",
                "pastedContents": {
                    "1": {"id": 1, "type": "text", "content": "one\ntwo"},
                    "2": {"id": 2, "type": "text", "contentHash": "ab12"},
                    "3": {"id": 3, "type": "image", "content": "iVBOR"},
                    "4": {"id": 4, "type": "text", "content": "middle"},
                },
                "project": "/w/agtk",
                "sessionId": "a",
            })],
        );
        assert_eq!(
            load(config.path(), &[PathBuf::from("/w/agtk")], None),
            ["see one\ntwo and big\npaste, [Image #3] [x] middle [Pasted text #9]"]
        );
    }
}
