//! A reader view of a Claude Code conversation, built from its transcript.

pub mod markdown;
pub mod prompt_history;
pub mod rewind;
pub mod transcript;

use std::fs;
use std::path::{Path, PathBuf};

/// The transcript Claude Code writes for a conversation, found under any project.
pub fn find_claude_transcript(claude_config_dir: &Path, conversation_id: &str) -> Option<PathBuf> {
    if conversation_id.is_empty()
        || !conversation_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return None;
    }
    let file_name = format!("{conversation_id}.jsonl");
    fs::read_dir(claude_config_dir.join("projects"))
        .ok()?
        .filter_map(Result::ok)
        .map(|project| project.path().join(&file_name))
        .find(|path| path.is_file())
}
