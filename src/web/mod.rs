//! The page for the user's phone: the queue, a session's conversation and what
//! it asks. `tailscale serve` passes the phone's requests to a private socket.
//! See docs/decisions/0017-phone.md.

mod owner;
mod render;
mod server;

use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

use serde::Serialize;

use crate::ask::Ask;

pub use owner::{Tailscale, owner_login, tailscale};
pub use server::WebServer;

/// What the page wants from the window, which has the sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebCommand {
    Queue,
    Session(String),
    /// The user has the end of the session's last turn on screen.
    MarkRead(String),
    Message {
        session: String,
        text: String,
        /// Names this message, so that one the phone sends again after a lost
        /// connection reaches the agent once.
        key: String,
    },
    Answer {
        session: String,
        ask: String,
        /// The suggested answer the user tapped. Then the text is a remark.
        picked: Option<String>,
        text: String,
    },
}

#[derive(Debug)]
pub enum WebReply {
    Queue(WebQueue),
    Session(Box<WebSession>),
    Answered(Answered),
    Done,
}

/// Why something did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// There is no such session.
    Gone,
    /// In words for the user.
    Because(String),
    /// The window does not answer.
    Busy,
}

pub struct WebRequest {
    pub command: WebCommand,
    reply: SyncSender<Result<WebReply, Refusal>>,
}

impl WebRequest {
    pub fn reply(self, reply: Result<WebReply, Refusal>) {
        // The server stopped waiting for it.
        let _ = self.reply.send(reply);
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebQueue {
    /// The time here, as the phone's clock can differ.
    pub now: u64,
    pub groups: Vec<WebGroup>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebGroup {
    pub name: &'static str,
    pub title: &'static str,
    pub shows_count: bool,
    pub items: Vec<WebItem>,
}

/// A row: a session, or one of its asks.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebItem {
    pub session: String,
    pub ask: Option<String>,
    pub title: String,
    pub caption: String,
    /// What the user has to do, or what the session waits for.
    pub reason: Option<String>,
    pub state: &'static str,
    pub since: Option<u64>,
    pub is_unread: bool,
}

/// A session as the window knows it. The server adds the conversation.
#[derive(Debug)]
pub struct WebSession {
    pub id: String,
    pub name: String,
    pub caption: String,
    pub state: &'static str,
    /// What the session does, or why it takes no message.
    pub status: Option<String>,
    pub takes_message: bool,
    pub asks: Vec<Ask>,
    /// The Claude conversation to read, when it is one.
    pub conversation: Option<String>,
    pub base_dir: Option<PathBuf>,
    /// The screen of the terminal, when there is no conversation to read or when
    /// it shows something that the conversation does not have.
    pub screen: Option<String>,
}

/// How an answer went to its agent.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Answered {
    /// What to tell the user when the agent does not have it yet.
    pub note: Option<String>,
    /// The ask to go on to.
    pub next: Option<AskPlace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskPlace {
    pub session: String,
    pub ask: String,
}
