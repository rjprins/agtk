use serde::Serialize;
use std::path::PathBuf;

use crate::appearance::ThemeKey;
use crate::ask::AskContext;
use crate::session::{SessionKind, SessionState};
use crate::shortcuts::ShortcutAction;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppState {
    pub instance: String,
    pub protocol_version: u16,
    pub selected_session_id: Option<String>,
    /// The session shown in the right sidebar's panel, if one is pinned there.
    pub pinned_session_id: Option<String>,
    /// The message shown above the pinned session's panel, until it is dismissed.
    pub nudge: Option<String>,
    pub focus_mode: FocusSummary,
    pub appearance: AppearanceSummary,
    pub shortcuts: Vec<ShortcutSummary>,
    pub window: WindowState,
    pub projects: Vec<ProjectSummary>,
    pub worktree_groups: Vec<WorktreeGroupSummary>,
    pub sessions: Vec<SessionSummary>,
    pub attention: AttentionSummary,
}

/// Whether focus mode is on, and the sessions it shows. The set stays when
/// focus mode is off, as the start of the next focus block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusSummary {
    pub active: bool,
    pub session_ids: Vec<String>,
    /// The name the user gave the window, if any.
    pub window_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutSummary {
    pub action: ShortcutAction,
    pub label: String,
    pub accelerator: String,
    pub default_accelerator: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSummary {
    pub theme: ThemeKey,
    pub effective_theme: ThemeKey,
    pub follow_system: bool,
    pub font: String,
    pub ui_font_size: u8,
    pub reader_font_size: u8,
    pub viewer_font_size: u8,
    /// Null while the pinned session's panel uses the size in `font`.
    pub pinned_font_size: Option<u8>,
    pub available_themes: Vec<ThemeKey>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowState {
    pub width: i32,
    pub height: i32,
    /// Whether one of agtk's windows, this one or another, has keyboard focus
    /// on the desktop. A dictation script reads it to press Enter only in agtk.
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub root: String,
    pub name: String,
    pub is_pinned: bool,
    pub is_collapsed: bool,
    /// Pinned or with sessions, and not shelved. Other projects wait under
    /// Inactive Projects.
    pub is_active: bool,
    /// When the user shelved the project. Its sessions are stopped, and hidden
    /// until it comes back.
    pub shelved_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeGroupSummary {
    pub project_root: String,
    pub path: String,
    pub branch: String,
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: String,
    pub name: String,
    pub kind: SessionKind,
    pub state: SessionState,
    pub is_selected: bool,
    /// Shown in the right sidebar's panel instead of the main area.
    pub is_pinned: bool,
    pub cwd: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub worktree_path: Option<PathBuf>,
    /// The provider conversation an agent is on, once agtk knows it.
    pub conversation_id: Option<String>,
    pub created_at: u64,
    pub state_changed_at: u64,
    pub position: i64,
    /// When the user parked the session; it then has no process until resumed.
    pub parked_at: Option<u64>,
    /// When a parked session comes back to the user.
    pub parked_until: Option<u64>,
    /// The user keeps the session going, so it is never finished.
    pub is_always_on: bool,
    /// Its project is on the shelf, so the user does not see the session.
    pub is_shelved: bool,
    /// When the agent's last turn ended; looking at the session leaves it alone.
    pub waiting_since: Option<u64>,
    /// The session whose agent started this one through agtk.
    pub started_by: Option<String>,
    /// The agent's own report that it waits on others, until it gets new work
    /// or its pull request has news.
    pub waiting_on_others: Option<WaitingOnOthersSummary>,
    /// What the agent needs from the user or from its manager, until each is
    /// settled.
    pub asks: Vec<AskSummary>,
    /// When the agent reported its work done, while nothing speaks against it.
    pub done_at: Option<u64>,
    /// The sessions whose agents hear when this one's agent stops.
    pub notifies_when_done: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingOnOthersSummary {
    pub since: u64,
    /// What it waits for, when the agent said so.
    pub reason: Option<String>,
    /// When the wait should be over.
    pub until: Option<u64>,
    pub awaited_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskSummary {
    pub id: String,
    pub title: String,
    pub since: u64,
    /// The agent that started the session has to answer it, not the user.
    pub is_for_manager: bool,
    /// When the user wants to see it again.
    pub put_off_until: Option<u64>,
    #[serde(flatten)]
    pub context: AskContext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttentionSummary {
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiInspection {
    pub root: UiNode,
    pub is_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiNode {
    pub id: String,
    pub role: String,
    pub label: Option<String>,
    pub is_visible: bool,
    pub is_enabled: bool,
    pub is_selected: bool,
    pub bounds: Bounds,
    pub children: Vec<UiNode>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSnapshot {
    pub session_id: String,
    pub text: String,
    pub lines: usize,
    pub is_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResult {
    pub path: PathBuf,
    pub width: i32,
    pub height: i32,
    pub sha256: String,
}
