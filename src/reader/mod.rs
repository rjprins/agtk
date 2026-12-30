//! A reader view of a Claude Code conversation, built from its transcript.

pub mod markdown;
pub mod prompt_history;
pub mod rewind;
pub mod transcript;

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use transcript::Transcript;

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

/// Reads the log from `offset` on. Returns the new offset and whether the
/// transcript changed.
pub fn read_from(path: &Path, offset: u64, transcript: &mut Transcript) -> (u64, bool) {
    let Ok(mut file) = File::open(path) else {
        return (offset, false);
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return (offset, false);
    }
    let mut bytes = Vec::new();
    let Ok(read) = file.read_to_end(&mut bytes) else {
        return (offset, false);
    };
    let changed = transcript.push_bytes(&bytes);
    (offset + read as u64, changed)
}

/// A path as it reads from the session's directory; other text stays as it is.
pub fn relative(path: &str, base_dir: Option<&Path>) -> String {
    base_dir
        .and_then(|base| Path::new(path).strip_prefix(base).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map_or_else(
            || path.to_owned(),
            |relative| relative.display().to_string(),
        )
}

/// How long a turn took.
pub fn format_duration(duration_ms: u64) -> String {
    let seconds = duration_ms / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(999), "0s");
        assert_eq!(format_duration(15_599), "15s");
        assert_eq!(format_duration(125_000), "2m 5s");
        assert_eq!(format_duration(3_725_000), "1h 2m");
    }

    #[test]
    fn paths_inside_the_session_directory_are_shown_relative() {
        let base = Path::new("/w/agtk");
        assert_eq!(relative("/w/agtk/src/a.rs", Some(base)), "src/a.rs");
        assert_eq!(relative("/elsewhere/a.rs", Some(base)), "/elsewhere/a.rs");
        assert_eq!(relative("List files", Some(base)), "List files");
    }
}
