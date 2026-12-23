//! Works Claude's `/rewind` menu in a session's terminal, to send an edited
//! prompt in place of the original.

use std::time::{Duration, Instant};

use adw::prelude::*;
use vte::prelude::*;

use super::turn_end_ui::PromptSender;
use super::{Workspace, status_ui};
use crate::reader::rewind::{Screen, Target, read_screen};
use crate::reader::transcript::Image;

const NOT_CLEARED: &str = "Claude went back, but the original is still in its terminal";
const COMMAND: &str = "/rewind";
const UP: &[u8] = b"\x1b[A";
const DOWN: &[u8] = b"\x1b[B";
const ESCAPE: &[u8] = b"\x1b";
const POLL: Duration = Duration::from_millis(40);
/// How long Claude gets to answer a key.
const KEY_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long Claude gets to open the menu, go back, or read an image.
const STEP_TIMEOUT: Duration = Duration::from_secs(8);
/// Claude takes two Escapes sent together for Alt+Escape.
const BETWEEN_ESCAPES: Duration = Duration::from_millis(150);

/// An edited prompt and the one it replaces.
pub(super) struct Edited {
    pub text: String,
    pub images: Vec<Image>,
    pub original: Target,
}

pub(super) struct ResendError {
    pub message: String,
    /// Claude's conversation already ends before the original prompt.
    pub went_back: bool,
}

impl Workspace {
    /// Takes Claude back to before a prompt and sends the edited one. Claude's
    /// files stay as they are.
    pub(super) async fn resend_edited(&self, id: &str, edited: Edited) -> Result<(), ResendError> {
        let failed = |went_back, message: &str| ResendError {
            message: message.to_owned(),
            went_back,
        };
        let terminal = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.terminal.clone())
            .ok_or_else(|| failed(false, "The session is not running"))?;
        if let Err(message) = rewind(&terminal, &edited.original).await {
            close_menu(&terminal).await;
            return Err(failed(message == NOT_CLEARED, message));
        }
        paste_images(&terminal, &edited.images)
            .await
            .map_err(|message| failed(true, message))?;
        self.send_session_input(id, &edited.text, true, PromptSender::User)
            .map(|_| ())
            .ok_or_else(|| failed(true, "The session is not running"))
    }
}

/// Waits until the screen is what `wanted` looks for.
async fn wait_for<T>(
    terminal: &vte::Terminal,
    timeout: Duration,
    wanted: impl Fn(Screen) -> Option<T>,
) -> Option<T> {
    let started = Instant::now();
    loop {
        if let Some(found) = wanted(read_screen(&status_ui::screen_text(terminal))) {
            return Some(found);
        }
        if started.elapsed() > timeout {
            return None;
        }
        glib::timeout_future(POLL).await;
    }
}

async fn rewind(terminal: &vte::Terminal, original: &Target) -> Result<(), &'static str> {
    const GONE: &str = "Claude cannot go back to that message";
    // Typing replaces the suggestion Claude may show, so what is in the input
    // afterwards tells whether it was empty.
    terminal.feed_child(COMMAND.as_bytes());
    let typed = wait_for(terminal, STEP_TIMEOUT, |screen| match screen {
        Screen::Input(text) if text.ends_with(COMMAND) => Some(text),
        _ => None,
    })
    .await;
    if typed.as_deref() != Some(COMMAND) {
        terminal.feed_child(&[0x7f; COMMAND.len()]);
        return Err(match typed {
            Some(_) => "Claude's terminal has unsent text. Send or clear it there first",
            None => "Claude's terminal is not ready for a message",
        });
    }
    terminal.feed_child(b"\r");
    wait_for(terminal, STEP_TIMEOUT, |screen| match screen {
        Screen::Prompts { .. } => Some(()),
        _ => None,
    })
    .await
    .ok_or("Claude's rewind menu did not open")?;

    // Up from the end of the list, past later prompts that look the same.
    let mut same_seen = 0;
    loop {
        let before = status_ui::screen_text(terminal);
        terminal.feed_child(UP);
        let moved = wait_for(terminal, KEY_TIMEOUT, |screen| match screen {
            Screen::Prompts { cursor } if status_ui::screen_text(terminal) != before => {
                Some(cursor)
            }
            _ => None,
        })
        .await;
        // The first prompt is as far as it goes.
        let cursor = moved.filter(|moved| !moved.is_empty()).ok_or(GONE)?;
        if let Some(same_after) = original.same_after(&cursor) {
            if same_seen == same_after {
                break;
            }
            same_seen += 1;
        }
    }

    terminal.feed_child(b"\r");
    let mut action = wait_for(terminal, STEP_TIMEOUT, action_at_cursor)
        .await
        .ok_or(GONE)?;
    // The first choice may be to restore the files too.
    while !action.ends_with(". Restore conversation") {
        let before = action.clone();
        terminal.feed_child(DOWN);
        action = wait_for(terminal, KEY_TIMEOUT, |screen| {
            action_at_cursor(screen).filter(|action| *action != before)
        })
        .await
        .filter(|action| !action.contains("Never mind"))
        .ok_or(GONE)?;
    }
    terminal.feed_child(b"\r");

    // Claude puts the original in the input.
    let draft = wait_for(terminal, STEP_TIMEOUT, |screen| match screen {
        Screen::Input(text) if !text.is_empty() => Some(text),
        _ => None,
    })
    .await
    .ok_or("Claude did not go back to that message")?;
    terminal.feed_child(ESCAPE);
    glib::timeout_future(BETWEEN_ESCAPES).await;
    terminal.feed_child(ESCAPE);
    wait_for(terminal, STEP_TIMEOUT, |screen| match screen {
        Screen::Input(text) if text != draft => Some(()),
        _ => None,
    })
    .await
    .ok_or(NOT_CLEARED)
}

fn action_at_cursor(screen: Screen) -> Option<String> {
    match screen {
        Screen::Actions { cursor } => Some(cursor),
        _ => None,
    }
}

/// Leaves the menu without choosing anything. Escape goes back one screen.
async fn close_menu(terminal: &vte::Terminal) {
    for _ in 0..3 {
        if !matches!(
            read_screen(&status_ui::screen_text(terminal)),
            Screen::Prompts { .. } | Screen::Actions { .. }
        ) {
            return;
        }
        terminal.feed_child(ESCAPE);
        glib::timeout_future(KEY_TIMEOUT / 3).await;
    }
}

/// Attaches images by pasting the paths of files with them, which Claude reads.
async fn paste_images(terminal: &vte::Terminal, images: &[Image]) -> Result<(), &'static str> {
    const FAILED: &str = "Claude went back, but the images could not be attached";
    let images = images.iter().filter(|image| !image.is_empty());
    for (index, image) in images.enumerate() {
        let extension = if image.starts_with(b"\xff\xd8") {
            "jpg"
        } else if image.starts_with(b"GIF8") {
            "gif"
        } else if image.starts_with(b"RIFF") {
            "webp"
        } else {
            "png"
        };
        let name = format!("agtk-image-XXXXXX.{extension}");
        let (file, _) = gio::File::new_tmp(Some(name)).map_err(|_| FAILED)?;
        let path = file.path().ok_or(FAILED)?;
        let written = std::fs::write(&path, image);
        if written.is_ok() {
            terminal.paste_text(&path.to_string_lossy());
        }
        let attached = wait_for(terminal, STEP_TIMEOUT, |screen| match screen {
            Screen::Input(text) if text.matches("[Image #").count() > index => Some(()),
            _ => None,
        })
        .await;
        let _ = std::fs::remove_file(&path);
        attached.ok_or(FAILED)?;
    }
    Ok(())
}
