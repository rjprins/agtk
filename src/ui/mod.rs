#![allow(deprecated)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::pango::FontDescription;
use vte::prelude::*;

use crate::appearance::{AppearancePreferences, ThemeKey, theme};
use crate::azure::{AzurePr, PrContext, PrPreferences};
use crate::changes::{ChangedFile, DiffDocumentResult, WorktreeContext};
use crate::claude_presets::ClaudePresetPreferences;
use crate::control::{
    AppState, AppearanceSetParams, AppearanceSummary, AttentionSummary, Bounds, ControlCommand,
    ControlResponse, ControlServer, CreateSessionParams, ErrorCode, PROTOCOL_VERSION,
    PendingRequest, SessionKind, SessionState, SessionSummary, ShortcutSetParams, ShortcutSummary,
    TextSnapshot, UiInspection, UiNode, UiSurface, WindowState,
};
use crate::history::InputTracker;
use crate::instance::InstancePaths;
use crate::io_worker::IoWorker;
use crate::launch_preferences::QuickLaunchPreferences;
use crate::persist::{PersistResult, SessionRecord, Store};
use crate::projects::ProjectPreferences;
use crate::session::{
    SessionHostLaunchPlan, SessionLaunchPlan, receive_attachment, warm_shell_path,
};
use crate::shortcuts::{ShortcutAction, ShortcutPreferences};
use crate::state_hook::StateHookPreferences;
use crate::terminal_text::{bounded_terminal_text, copyable_selection};

mod agent_news_ui;
mod agents_ui;
mod appearance_ui;
mod asks_ui;
mod azure_ui;
mod board_ui;
mod brief_ui;
mod capture;
mod changes_ui;
mod claude_ui;
mod close_session_ui;
mod code_comments_ui;
mod code_navigation_ui;
mod code_viewer;
mod controls;
mod emacs_keys;
mod emacs_ui;
mod end_row_layout;
mod explorer_ui;
mod file_tabs_ui;
mod focus_ui;
mod header_layout;
mod inspection;
mod last_prompt_ui;
mod launch_ui;
mod menus;
mod merged_reviews_ui;
mod modal;
mod model_picker;
mod park_ui;
mod phone_ui;
mod pinned_ui;
mod pr_news_ui;
mod preferences_ui;
mod project_menu;
mod projects_ui;
mod prompt_log_ui;
mod provider_icons;
mod queue_place;
mod queue_ui;
mod quota_chart;
mod reader_ui;
mod rebuild_ui;
mod resume_ui;
mod review_ui;
mod rewind_ui;
mod updates_ui;
pub use rebuild_ui::take_restart_executable;
mod search_ui;
mod session_name_ui;
mod session_worktree_ui;
mod sessions;
mod shelf_ui;
mod shortcuts_ui;
mod sidebar;
mod started_ui;
mod state_hook_ui;
mod status_bar;
mod status_bar_layout;
mod status_ui;
mod style;
mod suggestions_ui;
mod terminal_comments_ui;
mod terminal_link_clicks;
mod turn_end_ui;
mod visits_ui;
mod wait_over;
mod window_size;
mod windows_ui;
mod workspace_tabs_ui;
mod worktrees_ui;

const EMPTY_PAGE: &str = "empty";
const MAX_INSPECTED_SESSIONS: usize = 500;
const DIALOG_SIZES_PREFERENCE: &str = "dialogSizes";
const PCRE2_UTF: u32 = 0x0008_0000;
const PCRE2_MULTILINE: u32 = 0x0000_0400;

#[derive(Clone)]
struct Workspace {
    status_bar: status_bar::StatusBar,
    application: adw::Application,
    window: adw::ApplicationWindow,
    list: gtk::ListBox,
    /// One key per sidebar row; the list is bound to it so updates only touch changed rows.
    sidebar_model: gio::ListStore,
    inactive_list: gtk::ListBox,
    inactive_sidebar_model: gio::ListStore,
    stack: gtk::Stack,
    /// The tasks of one project, in the stack next to the sessions.
    board: board_ui::BoardPage,
    read_boards: board_ui::ReadBoards,
    center_tabs: gtk::Box,
    workspace_tabs: Rc<RefCell<crate::workspace_tabs::WorkspaceTabs>>,
    diff_page: gtk::Box,
    diff_viewer_host: gtk::Box,
    diff_placeholder: gtk::Label,
    diff_heading: gtk::Label,
    /// Previous and next change buttons; hidden while a whole file shows.
    diff_navigation: gtk::Box,
    /// Source or Preview, shown for Markdown files.
    markdown_presentation: adw::ToggleGroup,
    markdown_preview: Rc<Cell<file_tabs_ui::MarkdownPreview>>,
    open_in_emacs_button: gtk::Button,
    diff_stale_banner: gtk::Box,
    diff_stale_label: gtk::Label,
    diff_reload_button: gtk::Button,
    auto_reload: gtk::CheckButton,
    code_viewer: Rc<RefCell<Option<Rc<code_viewer::CodeViewer>>>>,
    code_navigation: code_navigation_ui::CodeNavigation,
    diff_tab_data:
        Rc<RefCell<HashMap<crate::workspace_tabs::DiffTabKey, (ChangedFile, WorktreeContext)>>>,
    diff_document_signatures: Rc<RefCell<HashMap<crate::workspace_tabs::DiffTabKey, String>>>,
    stale_diff_tabs: Rc<RefCell<HashSet<crate::workspace_tabs::DiffTabKey>>>,
    diff_view_states: Rc<RefCell<HashMap<String, serde_json::Value>>>,
    diff_request_sequence: Rc<Cell<u64>>,
    diff_current_request: Rc<RefCell<Option<String>>>,
    diff_rendered: Rc<RefCell<Option<(String, usize, usize)>>>,
    file_rendered: Rc<RefCell<Option<(String, usize)>>>,
    image_rendered: Rc<RefCell<Option<(String, u32, u32)>>>,
    diff_error: Rc<RefCell<Option<(String, String)>>>,
    review_shown: Rc<RefCell<Option<review_ui::ReviewShown>>>,
    file_tabs: Rc<RefCell<HashMap<crate::workspace_tabs::FileTabKey, file_tabs_ui::FileTabState>>>,
    changes: changes_ui::ChangesSidebar,
    changes_io: IoWorker,
    overlay: adw::ToastOverlay,
    new_shell_button: gtk::Button,
    content_title: adw::WindowTitle,
    menus: menus::Menus,
    claude_model_window: modal::Modal,
    claude_model_chooser: claude_ui::ClaudeModelChooser,
    selected_claude_preset: Rc<Cell<i32>>,
    prs: azure_ui::PrDialog,
    launch_button: gtk::Button,
    launch: launch_ui::LaunchDialog,
    worktrees: worktrees_ui::WorktreeDialog,
    agents: agents_ui::AgentDialog,
    search_button: gtk::Button,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    preferences: preferences_ui::PreferencesDialog,
    session_context_bar: gtk::Box,
    context_input: gtk::Box,
    context_last_input: gtk::Label,
    context_pr: gtk::Box,
    context_pr_number: gtk::Button,
    context_pr_pbis: gtk::Box,
    context_pr_title: gtk::Label,
    context_pr_author: gtk::Label,
    context_pr_threads: gtk::Label,
    context_pr_comments_button: gtk::MenuButton,
    context_pr_comments: gtk::Box,
    context_pr_comments_scroll: gtk::ScrolledWindow,
    sidebar_panel: gtk::Box,
    sidebar_split: gtk::Paned,
    sidebar_header: gtk::Box,
    sidebar_controls: gtk::Box,
    sidebar_toggle: gtk::Button,
    /// Set while the toggle follows the selection, so that is no click.
    reader_toggle_syncing: Rc<Cell<bool>>,
    surface_anchors: gtk::Box,
    paths: InstancePaths,
    host_binary: PathBuf,
    sessions: Rc<RefCell<HashMap<String, SessionView>>>,
    closing_sessions: Rc<RefCell<HashSet<String>>>,
    /// The startup offer to resume sessions that lost their host, while it is open.
    resume_prompt: Rc<RefCell<Option<resume_ui::ResumePrompt>>>,
    /// The offer to remove a worktree with its last session, while it is open.
    close_prompt: Rc<RefCell<Option<close_session_ui::ClosePrompt>>>,
    selected_session: Rc<RefCell<Option<String>>>,
    /// The session shown in the right sidebar's panel instead of the main area.
    pinned_session: Rc<RefCell<Option<String>>>,
    /// The session shown in that panel, without a pin, since it got a comment.
    side_session: Rc<RefCell<Option<String>>>,
    /// The sessions the list shows while focus mode is on.
    focus: Rc<RefCell<crate::focus::FocusMode>>,
    /// Over the session list while focus mode is on, with its way out.
    focus_banner: adw::Banner,
    focus_dialog: focus_ui::FocusDialog,
    /// The name the user gave this window, shown in its title and sidebar header.
    window_name: Rc<RefCell<Option<String>>>,
    sidebar_heading: gtk::Label,
    suppress_session_activation: Rc<Cell<bool>>,
    /// The session tab clicked last and when, so a second click soon after renames it.
    last_tab_click: Rc<RefCell<Option<(String, std::time::Instant)>>>,
    sequence: Rc<Cell<u64>>,
    control_server: Rc<RefCell<Option<ControlServer>>>,
    phone: Rc<phone_ui::Phone>,
    io: IoWorker,
    // Git and log scans take seconds; kept off `io` so closes and hooks stay prompt.
    slow_io: IoWorker,
    // Azure DevOps calls wait seconds on the network; kept off `slow_io` so
    // worktree requests answer before their control deadline.
    azure_io: IoWorker,
    // The board reads its ticket system every minute, and nothing waits for that.
    board_io: IoWorker,
    // Background PR polls get their own queue so they never delay the selected session.
    pr_poll_io: IoWorker,
    /// Poll steps still running; a new poll waits until this is zero.
    pr_polls: Rc<Cell<usize>>,
    pr_polled_at: Rc<Cell<Option<std::time::Instant>>>,
    /// Sidebar project roots that were checked, with the PR state key of the Azure DevOps ones.
    azure_projects: Rc<RefCell<HashMap<String, Option<String>>>>,
    // Bumped on each session selection so queued PR lookups for older selections skip.
    pr_context_generation: Arc<AtomicU64>,
    store: Rc<RefCell<Option<Store>>>,
    appearance: Rc<RefCell<AppearancePreferences>>,
    chrome_style: style::ChromeStyle,
    style_manager: adw::StyleManager,
    shortcuts: Rc<RefCell<ShortcutPreferences>>,
    state_hook: Rc<RefCell<StateHookPreferences>>,
    projects: Rc<RefCell<ProjectPreferences>>,
    /// Whether the sidebar lists the projects under Inactive Projects, per window.
    inactive_projects_expanded: Rc<Cell<bool>>,
    shelved_projects_expanded: Rc<Cell<bool>>,
    /// The sidebar's choice between projects and the queue, per window.
    queue: queue_ui::QueueSidebar,
    /// Claude Code has agtk's MCP server; None until that was looked up.
    claude_has_agtk_tools: Rc<std::cell::OnceCell<bool>>,
    /// The rows and the panel of what agents ask, per window.
    asks: asks_ui::AskViews,
    /// Sending an agent work goes on to the session that has waited longest.
    auto_advance: Rc<Cell<bool>>,
    /// A further window's own collapsed projects; the main window keeps them
    /// in the saved project settings.
    collapsed_projects: Rc<RefCell<Option<BTreeSet<String>>>>,
    quick_launch: Rc<RefCell<QuickLaunchPreferences>>,
    pr_preferences: Rc<RefCell<PrPreferences>>,
    pr_context_cache: Rc<RefCell<HashMap<String, PrContext>>>,
    /// Review PRs, by project root, already looked up after they left the active list.
    settled_reviews: Rc<RefCell<HashSet<(String, u64)>>>,
    session_pr_cache: Rc<RefCell<HashMap<String, AzurePr>>>,
    /// The new id of each session relaunched in this run of agtk, by its old one.
    relaunched_sessions: Rc<RefCell<HashMap<String, String>>>,
    /// PR comments sent to an agent, as (PR, thread, comment) ids.
    sent_pr_comments: Rc<RefCell<BTreeSet<(u64, u64, u64)>>>,
    /// News on the user's own PRs for the agents that work on them.
    pr_news: Rc<RefCell<crate::azure::PrNewsTracker>>,
    /// What agents hear about the ones they follow or started.
    agent_news: Rc<RefCell<crate::agent_news::AgentNews>>,
    /// Prompts waiting for their agent to rest, by session.
    /// When each agent was last restarted for a CLI update, so the poll asks once
    /// and only tries again if that restart was skipped.
    update_restarts: Rc<RefCell<HashMap<String, u64>>>,
    claude_presets: Rc<RefCell<ClaudePresetPreferences>>,
    /// The model and effort new Claude sessions start with when their launch names none.
    claude_defaults: Rc<RefCell<crate::claude_defaults::ClaudeDefaults>>,
    brief: Rc<RefCell<crate::brief::Brief>>,
    /// Whether the Brief page lists its hidden items.
    brief_hidden_expanded: Rc<Cell<bool>>,
    /// Claude sessions show their reader rather than their terminal.
    reader_view: Rc<Cell<bool>>,
    /// The most that the context of an ask takes, as the user dragged it.
    ask_height: Rc<Cell<i32>>,
    suggestions: Rc<suggestions_ui::SuggestionState>,
    /// The Brief sections the user collapsed, by name.
    brief_collapsed_sections: Rc<RefCell<BTreeSet<String>>>,
    /// The open comment boxes, by item id.
    brief_comment_drafts: Rc<RefCell<BTreeMap<String, brief_ui::CommentDraft>>>,
    /// While the Updates page is in view: the seen mark from when it came into view.
    pr_updates_seen_before: Rc<Cell<Option<u64>>>,
    /// The comment box last opened or typed in.
    brief_comment_focus: Rc<RefCell<Option<String>>>,
    /// What had the focus before a comment box took it.
    brief_comment_return_focus: glib::WeakRef<gtk::Widget>,
    selected_pr: Rc<RefCell<Option<SelectedPrContext>>>,
    /// The session in front of the user and since when; see `acknowledge_session`.
    viewing: Rc<RefCell<Option<Viewing>>>,
    /// Every open window, the main one first; each is a view on the same sessions.
    windows: Rc<RefCell<Vec<Workspace>>>,
    /// Keys this window's rows in `SessionView::rows`.
    window_id: u64,
    /// Shown in the title when more windows are open; the lowest number free when it opened.
    window_number: usize,
    /// The window used last, which control requests act on.
    last_active_window: Rc<Cell<u64>>,
}

/// What every window shares: the sessions, their hosts and what is kept about them.
struct SharedState {
    application: adw::Application,
    paths: InstancePaths,
    host_binary: PathBuf,
    sessions: Rc<RefCell<HashMap<String, SessionView>>>,
    closing_sessions: Rc<RefCell<HashSet<String>>>,
    resume_prompt: Rc<RefCell<Option<resume_ui::ResumePrompt>>>,
    close_prompt: Rc<RefCell<Option<close_session_ui::ClosePrompt>>>,
    sequence: Rc<Cell<u64>>,
    control_server: Rc<RefCell<Option<ControlServer>>>,
    phone: Rc<phone_ui::Phone>,
    io: IoWorker,
    slow_io: IoWorker,
    azure_io: IoWorker,
    board_io: IoWorker,
    read_boards: board_ui::ReadBoards,
    pr_poll_io: IoWorker,
    pr_polls: Rc<Cell<usize>>,
    pr_polled_at: Rc<Cell<Option<std::time::Instant>>>,
    azure_projects: Rc<RefCell<HashMap<String, Option<String>>>>,
    store: Rc<RefCell<Option<Store>>>,
    appearance: Rc<RefCell<AppearancePreferences>>,
    chrome_style: style::ChromeStyle,
    style_manager: adw::StyleManager,
    shortcuts: Rc<RefCell<ShortcutPreferences>>,
    state_hook: Rc<RefCell<StateHookPreferences>>,
    projects: Rc<RefCell<ProjectPreferences>>,
    quick_launch: Rc<RefCell<QuickLaunchPreferences>>,
    pr_preferences: Rc<RefCell<PrPreferences>>,
    pr_context_cache: Rc<RefCell<HashMap<String, PrContext>>>,
    settled_reviews: Rc<RefCell<HashSet<(String, u64)>>>,
    session_pr_cache: Rc<RefCell<HashMap<String, AzurePr>>>,
    /// The new id of each session relaunched in this run of agtk, by its old one.
    relaunched_sessions: Rc<RefCell<HashMap<String, String>>>,
    sent_pr_comments: Rc<RefCell<BTreeSet<(u64, u64, u64)>>>,
    pr_news: Rc<RefCell<crate::azure::PrNewsTracker>>,
    agent_news: Rc<RefCell<crate::agent_news::AgentNews>>,
    update_restarts: Rc<RefCell<HashMap<String, u64>>>,
    claude_presets: Rc<RefCell<ClaudePresetPreferences>>,
    claude_defaults: Rc<RefCell<crate::claude_defaults::ClaudeDefaults>>,
    brief: Rc<RefCell<crate::brief::Brief>>,
    brief_hidden_expanded: Rc<Cell<bool>>,
    reader_view: Rc<Cell<bool>>,
    ask_height: Rc<Cell<i32>>,
    auto_advance: Rc<Cell<bool>>,
    suggestions: Rc<suggestions_ui::SuggestionState>,
    brief_collapsed_sections: Rc<RefCell<BTreeSet<String>>>,
    windows: Rc<RefCell<Vec<Workspace>>>,
    last_active_window: Rc<Cell<u64>>,
}

impl SharedState {
    fn new(
        application: &adw::Application,
        paths: InstancePaths,
        chrome_style: style::ChromeStyle,
        style_manager: adw::StyleManager,
    ) -> Self {
        Self {
            application: application.clone(),
            paths,
            host_binary: sibling_binary("agtk-session"),
            sessions: Rc::default(),
            closing_sessions: Rc::default(),
            resume_prompt: Rc::default(),
            close_prompt: Rc::default(),
            sequence: Rc::default(),
            control_server: Rc::default(),
            phone: Rc::default(),
            io: IoWorker::default(),
            slow_io: IoWorker::default(),
            azure_io: IoWorker::default(),
            board_io: IoWorker::default(),
            read_boards: Rc::default(),
            pr_poll_io: IoWorker::default(),
            pr_polls: Rc::default(),
            pr_polled_at: Rc::default(),
            azure_projects: Rc::default(),
            store: Rc::default(),
            appearance: Rc::default(),
            chrome_style,
            style_manager,
            shortcuts: Rc::default(),
            state_hook: Rc::default(),
            projects: Rc::default(),
            quick_launch: Rc::default(),
            pr_preferences: Rc::default(),
            pr_context_cache: Rc::default(),
            settled_reviews: Rc::default(),
            session_pr_cache: Rc::default(),
            relaunched_sessions: Rc::default(),
            sent_pr_comments: Rc::default(),
            pr_news: Rc::default(),
            agent_news: Rc::default(),
            update_restarts: Rc::default(),
            claude_presets: Rc::default(),
            claude_defaults: Rc::default(),
            brief: Rc::default(),
            brief_hidden_expanded: Rc::default(),
            reader_view: Rc::default(),
            ask_height: Rc::new(Cell::new(asks_ui::DEFAULT_CONTEXT_HEIGHT)),
            auto_advance: Rc::default(),
            suggestions: Rc::default(),
            brief_collapsed_sections: Rc::default(),
            windows: Rc::default(),
            last_active_window: Rc::default(),
        }
    }

    /// The state `workspace` shares, for another window over the same sessions.
    fn of(workspace: &Workspace) -> Self {
        Self {
            application: workspace.application.clone(),
            paths: workspace.paths.clone(),
            host_binary: workspace.host_binary.clone(),
            sessions: workspace.sessions.clone(),
            closing_sessions: workspace.closing_sessions.clone(),
            resume_prompt: workspace.resume_prompt.clone(),
            close_prompt: workspace.close_prompt.clone(),
            sequence: workspace.sequence.clone(),
            control_server: workspace.control_server.clone(),
            phone: workspace.phone.clone(),
            io: workspace.io.clone(),
            slow_io: workspace.slow_io.clone(),
            azure_io: workspace.azure_io.clone(),
            board_io: workspace.board_io.clone(),
            read_boards: workspace.read_boards.clone(),
            pr_poll_io: workspace.pr_poll_io.clone(),
            pr_polls: workspace.pr_polls.clone(),
            pr_polled_at: workspace.pr_polled_at.clone(),
            azure_projects: workspace.azure_projects.clone(),
            store: workspace.store.clone(),
            appearance: workspace.appearance.clone(),
            chrome_style: workspace.chrome_style.clone(),
            style_manager: workspace.style_manager.clone(),
            shortcuts: workspace.shortcuts.clone(),
            state_hook: workspace.state_hook.clone(),
            projects: workspace.projects.clone(),
            quick_launch: workspace.quick_launch.clone(),
            pr_preferences: workspace.pr_preferences.clone(),
            pr_context_cache: workspace.pr_context_cache.clone(),
            settled_reviews: workspace.settled_reviews.clone(),
            session_pr_cache: workspace.session_pr_cache.clone(),
            relaunched_sessions: workspace.relaunched_sessions.clone(),
            sent_pr_comments: workspace.sent_pr_comments.clone(),
            pr_news: workspace.pr_news.clone(),
            agent_news: workspace.agent_news.clone(),
            update_restarts: workspace.update_restarts.clone(),
            claude_presets: workspace.claude_presets.clone(),
            claude_defaults: workspace.claude_defaults.clone(),
            brief: workspace.brief.clone(),
            brief_hidden_expanded: workspace.brief_hidden_expanded.clone(),
            reader_view: workspace.reader_view.clone(),
            ask_height: workspace.ask_height.clone(),
            auto_advance: workspace.auto_advance.clone(),
            suggestions: workspace.suggestions.clone(),
            brief_collapsed_sections: workspace.brief_collapsed_sections.clone(),
            windows: workspace.windows.clone(),
            last_active_window: workspace.last_active_window.clone(),
        }
    }
}

/// A selected session in a focused window. Only a stay this long counts as viewed.
#[derive(Clone)]
struct Viewing {
    session_id: String,
    since: std::time::Instant,
    generation: u64,
}

#[derive(Clone)]
struct SelectedPrContext {
    session_id: String,
    pull_request: AzurePr,
}

/// A session's row in one window's sidebar. Every window lists every session.
#[derive(Clone)]
struct SessionRow {
    row: gtk::ListBoxRow,
    label: gtk::Label,
    /// Shown while the session is pinned to the right sidebar's panel.
    pin_mark: gtk::Image,
    /// The row menu's section that pins the session or unpins it.
    pin_menu: gio::Menu,
    /// The worktree caption under the title; hidden when the session has no directory.
    worktree_label: gtk::Label,
    /// The manager or project before the caption, in the Queue view only.
    project_label: gtk::Label,
    /// The line with the two captions above.
    caption_line: gtk::Box,
    /// Where the sessions it started stand, in place of the captions; only for
    /// an always-on session in the Queue view.
    started_label: gtk::Label,
    /// How long the session has waited, in the Queue view only.
    age_label: gtk::Label,
    /// What the agent says it waits for, under the caption, in the Queue view only.
    wait_label: gtk::Label,
    state_label: gtk::Label,
    /// Parks the session, or resumes it once parked; hidden for sessions that cannot be.
    park_button: gtk::Button,
    /// The row menu's section that parks the session or resumes it, and marks it always on.
    park_menu: gio::Menu,
    /// Opens the session's pull request; hidden until one is linked.
    pr_button: gtk::Button,
    pr_attention_dot: gtk::Box,
    pr_approved_mark: gtk::Image,
    /// Takes the approved mark's place once the PR is merged.
    pr_merged_mark: gtk::DrawingArea,
}

struct SessionView {
    record: SessionRecord,
    terminal: vte::Terminal,
    page: gtk::Widget,
    /// The box over the terminal for comments and a shared clipboard.
    comment_box: terminal_comments_ui::TerminalComment,
    /// The session's row in each window, by window id.
    rows: HashMap<u64, SessionRow>,
    /// The newest prompt sent to it, shown under its name in the header.
    last_prompt: Option<String>,
    input_tracker: Rc<RefCell<InputTracker>>,
    /// Follows the Codex rollout for submitted prompts; None until it is found.
    prompt_log: prompt_log_ui::PromptLogFollower,
    /// Last state an agent hook reported; None until the agent sends one.
    hook_signal: Option<crate::agent_status::Signal>,
    tracker: crate::agent_status::ScreenTracker,
    /// Where the queue lists the session; None until agtk is connected to it.
    queue_place: Cell<Option<queue_place::QueuePlace>>,
    /// Prompts that may or may not answer the agent's open question.
    prompt_watch: turn_end_ui::PromptWatch,
    /// The agent reported its work done, and nothing speaks against it.
    is_done: Cell<bool>,
    /// A sidebar rename still to be typed into the agent as `/rename`.
    pending_agent_name: Option<String>,
    /// The name its agent gave the session, for Claude to take over with the
    /// next prompt.
    title_for_prompt: Option<String>,
    _pty: Option<vte::Pty>,
    control: Option<UnixStream>,
    /// A Claude session's reader view; None for other kinds.
    reader: Option<reader_ui::Reader>,
    /// Suggested replies under the page; None for kinds without a conversation log.
    suggestions: Option<suggestions_ui::Suggestions>,
    /// Under the terminal, for the panel of an ask.
    ask_slot: gtk::Box,
}

impl SessionView {
    /// The session's row in the window with this id.
    fn row(&self, window_id: u64) -> Option<&SessionRow> {
        self.rows.get(&window_id)
    }

    /// The session's rows in every window, for changes all of them show.
    fn all_rows(&self) -> impl Iterator<Item = &SessionRow> {
        self.rows.values()
    }
}

/// Gives each window an id that its session rows are kept under.
fn next_window_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn build(app: &adw::Application, paths: InstancePaths) {
    warm_shell_path();
    let display = gtk::gdk::Display::default().expect("GTK application has no display");
    let style_manager = adw::StyleManager::for_display(&display);
    let chrome_style = style::ChromeStyle::install(&display);
    let shared = SharedState::new(app, paths, chrome_style, style_manager);
    let workspace = build_window(shared);
    workspace.install_status_timers();
    workspace.install_font_scroll();
    workspace.discover_sessions();
    workspace.window.present();
}

/// Builds one window over the shared sessions and wires its own widgets.
fn build_window(shared: SharedState) -> Workspace {
    let app = shared.application.clone();
    let app = &app;
    let style_manager = shared.style_manager.clone();

    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.set_focus_on_click(false);
    list.add_css_class("navigation-sidebar");
    list.add_css_class("session-list");

    let inactive_list = gtk::ListBox::new();
    inactive_list.set_selection_mode(gtk::SelectionMode::None);
    inactive_list.add_css_class("navigation-sidebar");
    let sidebar_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_content.set_vexpand(true);
    sidebar_content.append(&list);
    let sidebar_spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_spacer.set_vexpand(true);
    sidebar_content.append(&sidebar_spacer);
    sidebar_content.append(&inactive_list);

    let sidebar = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&sidebar_content)
        .build();
    let sidebar_brand_icon = provider_icons::brand_icon();
    let sidebar_heading = gtk::Label::new(Some("agtk"));
    sidebar_heading.add_css_class("title");
    sidebar_heading.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let sidebar_header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    sidebar_header.append(&sidebar_brand_icon);
    sidebar_header.append(&sidebar_heading);
    let sidebar_bar = adw::HeaderBar::new();
    sidebar_bar.set_title_widget(Some(&sidebar_header));
    let sidebar_view = adw::ToolbarView::new();
    sidebar_view.add_top_bar(&sidebar_bar);
    let queue = queue_ui::QueueSidebar::new();
    sidebar_view.add_top_bar(&queue.bar);
    let focus_banner = adw::Banner::builder()
        .button_label("Exit")
        .use_markup(false)
        .tooltip_text("Only the sessions in focus show. Exit to see every session again.")
        .build();
    focus_banner.add_css_class("focus-banner");
    sidebar_view.add_top_bar(&focus_banner);
    sidebar_view.set_content(Some(&sidebar));
    let sidebar_panel = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_panel.append(&sidebar_view);
    let sidebar_controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);

    let stack = gtk::Stack::builder()
        .hexpand(true)
        .vexpand(true)
        .transition_type(gtk::StackTransitionType::None)
        .build();
    let empty = adw::StatusPage::builder()
        .icon_name("utilities-terminal-symbolic")
        .title("No Active Session")
        .description("Press Ctrl+Shift+` for a new shell")
        .build();
    stack.add_named(&empty, Some(EMPTY_PAGE));

    let diff_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let diff_toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    diff_toolbar.set_margin_start(8);
    diff_toolbar.set_margin_end(8);
    diff_toolbar.set_margin_top(4);
    diff_toolbar.set_margin_bottom(4);
    let diff_previous = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text("Previous change")
        .build();
    diff_previous.add_css_class("flat");
    let diff_next = gtk::Button::builder()
        .icon_name("go-down-symbolic")
        .tooltip_text("Next change")
        .build();
    diff_next.add_css_class("flat");
    let diff_navigation = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    diff_navigation.append(&diff_previous);
    diff_navigation.append(&diff_next);
    let diff_heading = gtk::Label::new(Some("Select a changed file"));
    diff_heading.set_xalign(0.0);
    diff_heading.set_hexpand(true);
    diff_heading.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    let open_in_emacs_button = gtk::Button::builder()
        .icon_name(menus::emacs_icon_name())
        .tooltip_text("Open this file in Emacs")
        .build();
    open_in_emacs_button.add_css_class("flat");
    let markdown_presentation = adw::ToggleGroup::new();
    markdown_presentation.add_css_class("flat");
    markdown_presentation.set_tooltip_text(Some("Show the Markdown source or rendered"));
    for (name, label) in [("source", "Source"), ("preview", "Preview")] {
        markdown_presentation.add(adw::Toggle::builder().name(name).label(label).build());
    }
    markdown_presentation.set_visible(false);
    diff_toolbar.append(&diff_navigation);
    diff_toolbar.append(&diff_heading);
    diff_toolbar.append(&markdown_presentation);
    diff_toolbar.append(&open_in_emacs_button);
    diff_page.append(&diff_toolbar);
    let diff_stale_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    diff_stale_banner.set_margin_start(8);
    diff_stale_banner.set_margin_end(8);
    diff_stale_banner.set_margin_top(4);
    diff_stale_banner.set_margin_bottom(4);
    let diff_stale_label = gtk::Label::new(Some("This file changed while you were reading it."));
    diff_stale_label.set_xalign(0.0);
    diff_stale_label.set_hexpand(true);
    let diff_reload_button = gtk::Button::with_label("Reload diff");
    diff_stale_banner.append(&diff_stale_label);
    diff_stale_banner.append(&diff_reload_button);
    let auto_reload = gtk::CheckButton::with_label("Auto reload");
    auto_reload.set_active(true);
    auto_reload.set_tooltip_text(Some(
        "Automatically reload changed files and diffs in all worktrees",
    ));
    diff_stale_banner.append(&auto_reload);
    diff_stale_banner.set_visible(false);
    diff_page.append(&diff_stale_banner);
    let diff_placeholder = gtk::Label::new(Some("Select a changed file to inspect its diff."));
    diff_placeholder.set_wrap(true);
    diff_placeholder.set_vexpand(true);
    diff_page.append(&diff_placeholder);
    let diff_viewer_host = gtk::Box::new(gtk::Orientation::Vertical, 0);
    diff_viewer_host.set_hexpand(true);
    diff_viewer_host.set_vexpand(true);
    diff_viewer_host.set_visible(false);
    diff_page.append(&diff_viewer_host);
    stack.add_named(&diff_page, Some("changes-diff"));
    let board = board_ui::BoardPage::new();
    let asks = asks_ui::AskViews::new();
    stack.add_named(&board.page, Some(board_ui::BOARD_PAGE));

    let center_tabs = gtk::Box::new(gtk::Orientation::Horizontal, 2);
    center_tabs.set_margin_start(8);
    center_tabs.set_margin_end(8);
    let tabs_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Never)
        .child(&center_tabs)
        .build();
    tabs_scroll.set_propagate_natural_height(true);
    tabs_scroll.set_propagate_natural_width(true);
    tabs_scroll.set_size_request(-1, 42);
    tabs_scroll.set_hexpand(true);
    let tabs_bar = adw::HeaderBar::new();
    tabs_bar.set_show_start_title_buttons(false);

    let content_title = adw::WindowTitle::new("agtk", "");
    // Keep long session names and prompts ellipsized rather than forcing a wrap.
    // https://gnome.pages.gitlab.gnome.org/libadwaita/doc/1-latest/class.Clamp.html
    let compact_title = adw::Clamp::builder()
        .maximum_size(240)
        .tightening_threshold(240)
        .child(&content_title)
        .build();
    let session_details = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    session_details.set_valign(gtk::Align::Center);
    session_details.append(&compact_title);
    let session_context_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    session_context_bar.set_visible(false);
    let context_last_input = gtk::Label::new(Some("(none yet)"));
    context_last_input.set_visible(false);
    let context_input = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    context_input.append(&context_last_input);
    session_context_bar.append(&context_input);
    // The last submitted prompt doubles as the subtitle under the session name.
    context_last_input
        .bind_property("label", &content_title, "subtitle")
        .transform_to(|_, text: String| {
            Some(if text == "(none yet)" {
                String::new()
            } else {
                text
            })
        })
        .sync_create()
        .build();
    session_details.append(&session_context_bar);
    // Centre the title in the row until the tabs push it aside, then wrap it.
    let header_contents = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    header_contents.set_layout_manager(Some(header_layout::HeaderLayout::new()));
    header_contents.set_hexpand(true);
    header_contents.append(&tabs_scroll);
    header_contents.append(&session_details);
    tabs_bar.set_title_widget(Some(&header_contents));

    let context_pr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    context_pr.add_css_class("toolbar");
    context_pr.set_visible(false);
    let context_pr_number = gtk::Button::with_label("PR #0");
    context_pr_number.add_css_class("flat");
    context_pr_number.add_css_class("accent");
    context_pr_number.set_tooltip_text(Some("Open this pull request in Azure DevOps"));
    let context_pr_pbis = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    context_pr_pbis.set_visible(false);
    let context_pr_title = gtk::Label::new(None);
    context_pr_title.set_xalign(0.0);
    context_pr_title.set_hexpand(true);
    context_pr_title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    let context_pr_author = gtk::Label::new(None);
    context_pr_author.add_css_class("dim-label");
    let context_pr_threads = gtk::Label::new(None);
    context_pr_threads.add_css_class("warning");
    context_pr.append(&context_pr_number);
    context_pr.append(&context_pr_pbis);
    context_pr.append(&context_pr_title);
    context_pr.append(&context_pr_author);
    // The thread count opens the PR's comments, each with a button to send it to the agent.
    let context_pr_comments = gtk::Box::new(gtk::Orientation::Vertical, 12);
    context_pr_comments.set_margin_top(6);
    context_pr_comments.set_margin_bottom(6);
    context_pr_comments.set_margin_start(6);
    context_pr_comments.set_margin_end(6);
    let comments_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&context_pr_comments)
        .build();
    let comments_popover = gtk::Popover::builder().child(&comments_scroll).build();
    let context_pr_comments_button = gtk::MenuButton::builder()
        .child(&context_pr_threads)
        .popover(&comments_popover)
        .tooltip_text("Show the PR's comments")
        .build();
    context_pr_comments_button.add_css_class("flat");
    context_pr.append(&context_pr_comments_button);

    let main_pane = adw::ToolbarView::new();
    main_pane.add_top_bar(&tabs_bar);
    main_pane.add_top_bar(board.ticket_bar());
    main_pane.add_top_bar(&context_pr);
    let center_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    center_content.append(&stack);
    main_pane.set_content(Some(&center_content));

    let changes = changes_ui::ChangesSidebar::new(&main_pane, &board.detail);
    tabs_bar.pack_end(&changes.toggle);

    // A plain paned keeps the sidebar drag-resizable; .sidebar-pane gives it the libadwaita look.
    sidebar_panel.add_css_class("sidebar-pane");
    sidebar_panel.set_size_request(sidebar::MIN_SIDEBAR_WIDTH, -1);
    sidebar_bar.set_show_end_title_buttons(false);
    let split = gtk::Paned::new(gtk::Orientation::Horizontal);
    split.set_start_child(Some(&sidebar_panel));
    split.set_end_child(Some(&changes.split));
    split.set_resize_start_child(false);
    split.set_shrink_start_child(false);
    split.set_shrink_end_child(false);
    split.set_position(sidebar::DEFAULT_SIDEBAR_WIDTH);

    let new_shell = gtk::Button::builder()
        .icon_name("utilities-terminal-symbolic")
        .build();
    new_shell.add_css_class("flat");
    new_shell.set_tooltip_text(Some("Start a shell session"));
    let menus = menus::Menus::build();
    let claude_model_chooser = claude_ui::ClaudeModelChooser::build();

    let launch_button = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .sensitive(false)
        .build();
    launch_button.set_tooltip_text(Some("Launch an agent or shell session"));

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Find in terminal")
        .width_chars(32)
        .build();
    let search_previous = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text("Previous match (Shift+Ctrl+G)")
        .build();
    let search_next = gtk::Button::builder()
        .icon_name("go-down-symbolic")
        .tooltip_text("Next match (Ctrl+G)")
        .build();
    let search_controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    search_controls.add_css_class("linked");
    search_controls.append(&search_entry);
    search_controls.append(&search_previous);
    search_controls.append(&search_next);
    // An inline bar like GNOME Console's, so the terminal stays visible while searching.
    let search_bar = gtk::SearchBar::builder()
        .child(&search_controls)
        .show_close_button(true)
        .build();
    search_bar.connect_entry(&search_entry);
    main_pane.add_top_bar(&search_bar);
    let search_button = gtk::Button::builder()
        .icon_name("edit-find-symbolic")
        .sensitive(false)
        .build();
    search_button.set_tooltip_text(Some("Search selected terminal scrollback"));

    new_shell.set_visible(false);
    sidebar_controls.append(&menus.main_button);
    sidebar_bar.pack_start(&launch_button);
    sidebar_bar.pack_end(&sidebar_controls);

    session_context_bar.append(&search_button);
    // Header bars only flatten their direct children, and this sits in a box.
    search_button.add_css_class("flat");
    // Kept for the inspection tree; nothing needs an off-screen anchor any more.
    let surface_anchors = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    surface_anchors.set_visible(false);
    sidebar_panel.append(&surface_anchors);

    let sidebar_toggle = gtk::Button::builder()
        .icon_name("sidebar-show-symbolic")
        .tooltip_text("Toggle sidebar")
        .build();
    tabs_bar.pack_start(&sidebar_toggle);
    tabs_bar.pack_start(&board.toggle);
    let toggled_sidebar = sidebar_panel.clone();
    sidebar_toggle.connect_clicked(move |_| {
        toggled_sidebar.set_visible(!toggled_sidebar.is_visible());
    });

    let overlay = adw::ToastOverlay::new();
    let status_bar = status_bar::StatusBar::new(&stack);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    split.set_vexpand(true);
    body.append(&split);
    body.append(&status_bar.root);
    overlay.set_child(Some(&body));
    // Read synchronously so the window opens at its remembered size instead of jumping to it.
    let stored_size = Store::open(&shared.paths.database())
        .and_then(|store| store.preference(window_size::WINDOW_SIZE_PREFERENCE))
        .ok()
        .flatten();
    let size = window_size::WindowSize::from_preference(stored_size.as_ref());
    let is_main = shared.windows.borrow().is_empty();
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("agtk")
        .default_width(size.width)
        .default_height(size.height)
        // Another window is for beside the main one, often on another monitor.
        .maximized(size.maximized && is_main)
        .content(&overlay)
        .build();
    // A half-screen tile gives the terminal the room; the toggle still shows the sidebar.
    let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        960.0,
        adw::LengthUnit::Sp,
    ));
    narrow.add_setter(&sidebar_panel, "visible", Some(&false.to_value()));
    window.add_breakpoint(narrow);
    let changes_narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        1100.0,
        adw::LengthUnit::Sp,
    ));
    changes_narrow.add_setter(&changes.split, "collapsed", Some(&true.to_value()));
    window.add_breakpoint(changes_narrow);

    let claude_model_window = modal::Modal::new(
        &window,
        "Claude Model",
        520,
        600,
        &claude_model_chooser.page,
    );
    let launch = launch_ui::LaunchDialog::build(&window);
    let worktrees = worktrees_ui::WorktreeDialog::build(&window);
    let preferences = preferences_ui::PreferencesDialog::build(&window);
    let prs = azure_ui::PrDialog::build(&window);
    let agents = agents_ui::AgentDialog::build(&window);
    let focus_dialog = focus_ui::FocusDialog::build(&window);
    let window_number = {
        let taken = shared
            .windows
            .borrow()
            .iter()
            .map(|window| window.window_number)
            .collect::<Vec<_>>();
        (1..).find(|number| !taken.contains(number)).unwrap_or(1)
    };
    let workspace = Workspace {
        status_bar,
        application: shared.application,
        paths: shared.paths,
        host_binary: shared.host_binary,
        sessions: shared.sessions,
        closing_sessions: shared.closing_sessions,
        resume_prompt: shared.resume_prompt,
        close_prompt: shared.close_prompt,
        pinned_session: Rc::default(),
        side_session: Rc::default(),
        sequence: shared.sequence,
        control_server: shared.control_server,
        phone: shared.phone,
        io: shared.io,
        slow_io: shared.slow_io,
        azure_io: shared.azure_io,
        board_io: shared.board_io,
        read_boards: shared.read_boards,
        pr_poll_io: shared.pr_poll_io,
        pr_polls: shared.pr_polls,
        pr_polled_at: shared.pr_polled_at,
        azure_projects: shared.azure_projects,
        store: shared.store,
        appearance: shared.appearance,
        chrome_style: shared.chrome_style,
        style_manager: shared.style_manager,
        shortcuts: shared.shortcuts,
        state_hook: shared.state_hook,
        projects: shared.projects,
        inactive_projects_expanded: Rc::default(),
        shelved_projects_expanded: Rc::default(),
        queue: queue.clone(),
        claude_has_agtk_tools: Rc::default(),
        asks,
        auto_advance: shared.auto_advance,
        collapsed_projects: Rc::default(),
        quick_launch: shared.quick_launch,
        pr_preferences: shared.pr_preferences,
        pr_context_cache: shared.pr_context_cache,
        settled_reviews: shared.settled_reviews,
        session_pr_cache: shared.session_pr_cache,
        relaunched_sessions: shared.relaunched_sessions,
        sent_pr_comments: shared.sent_pr_comments,
        pr_news: shared.pr_news,
        agent_news: shared.agent_news,
        update_restarts: shared.update_restarts,
        claude_presets: shared.claude_presets,
        claude_defaults: shared.claude_defaults,
        brief: shared.brief,
        brief_hidden_expanded: shared.brief_hidden_expanded,
        reader_view: shared.reader_view,
        ask_height: shared.ask_height,
        suggestions: shared.suggestions,
        brief_collapsed_sections: shared.brief_collapsed_sections,
        windows: shared.windows,
        window_id: next_window_id(),
        window_number,
        last_active_window: shared.last_active_window,
        window: window.clone(),
        list: list.clone(),
        sidebar_model: gio::ListStore::new::<gtk::StringObject>(),
        inactive_list: inactive_list.clone(),
        inactive_sidebar_model: gio::ListStore::new::<gtk::StringObject>(),
        stack: stack.clone(),
        board,
        center_tabs: center_tabs.clone(),
        workspace_tabs: Rc::new(RefCell::new(crate::workspace_tabs::WorkspaceTabs::default())),
        diff_page: diff_page.clone(),
        diff_viewer_host: diff_viewer_host.clone(),
        diff_placeholder: diff_placeholder.clone(),
        diff_heading: diff_heading.clone(),
        diff_navigation: diff_navigation.clone(),
        markdown_presentation: markdown_presentation.clone(),
        markdown_preview: Rc::new(Cell::new(file_tabs_ui::MarkdownPreview::default())),
        open_in_emacs_button: open_in_emacs_button.clone(),
        diff_stale_banner: diff_stale_banner.clone(),
        diff_stale_label: diff_stale_label.clone(),
        diff_reload_button: diff_reload_button.clone(),
        auto_reload: auto_reload.clone(),
        code_viewer: Rc::new(RefCell::new(None)),
        code_navigation: code_navigation_ui::CodeNavigation::default(),
        diff_tab_data: Rc::new(RefCell::new(HashMap::new())),
        diff_document_signatures: Rc::new(RefCell::new(HashMap::new())),
        stale_diff_tabs: Rc::new(RefCell::new(HashSet::new())),
        diff_view_states: Rc::new(RefCell::new(HashMap::new())),
        diff_request_sequence: Rc::new(Cell::new(0)),
        review_shown: Rc::new(RefCell::new(None)),
        diff_current_request: Rc::new(RefCell::new(None)),
        diff_rendered: Rc::new(RefCell::new(None)),
        file_rendered: Rc::new(RefCell::new(None)),
        image_rendered: Rc::new(RefCell::new(None)),
        diff_error: Rc::new(RefCell::new(None)),
        file_tabs: Rc::new(RefCell::new(HashMap::new())),
        changes: changes.clone(),
        changes_io: IoWorker::default(),
        overlay,
        new_shell_button: new_shell.clone(),
        content_title: content_title.clone(),
        menus,
        claude_model_window,
        claude_model_chooser,
        selected_claude_preset: Rc::new(Cell::new(0)),
        prs,
        launch_button,
        launch,
        worktrees,
        agents,
        search_button,
        search_bar: search_bar.clone(),
        search_entry: search_entry.clone(),
        preferences,
        session_context_bar: session_context_bar.clone(),
        context_input: context_input.clone(),
        context_last_input: context_last_input.clone(),
        context_pr,
        context_pr_number,
        context_pr_pbis,
        context_pr_title,
        context_pr_author,
        context_pr_threads,
        context_pr_comments_button,
        context_pr_comments,
        context_pr_comments_scroll: comments_scroll,
        sidebar_panel: sidebar_panel.clone(),
        sidebar_split: split.clone(),
        sidebar_header: sidebar_header.clone(),
        sidebar_controls: sidebar_controls.clone(),
        sidebar_toggle: sidebar_toggle.clone(),
        reader_toggle_syncing: Rc::default(),
        surface_anchors: surface_anchors.clone(),
        selected_session: Rc::new(RefCell::new(None)),
        focus: Rc::default(),
        focus_banner,
        focus_dialog,
        window_name: Rc::default(),
        sidebar_heading: sidebar_heading.clone(),
        suppress_session_activation: Rc::new(Cell::new(false)),
        last_tab_click: Rc::new(RefCell::new(None)),
        pr_context_generation: Arc::new(AtomicU64::new(0)),
        brief_comment_drafts: Rc::default(),
        pr_updates_seen_before: Rc::default(),
        brief_comment_focus: Rc::default(),
        brief_comment_return_focus: glib::WeakRef::new(),
        selected_pr: Rc::new(RefCell::new(None)),
        viewing: Rc::new(RefCell::new(None)),
    };

    workspace.install_claude_menus();
    workspace.install_queue_sidebar();
    workspace.install_asks();
    let dialog_workspace = workspace.clone();
    workspace
        .status_bar
        .compact_button
        .connect_clicked(move |_| dialog_workspace.compact_selected_session());
    let dialog_workspace = workspace.clone();
    workspace
        .claude_model_chooser
        .apply
        .connect_activated(move |_| dialog_workspace.apply_chosen_claude_model());
    let dialog_workspace = workspace.clone();
    workspace.launch_button.connect_clicked(move |_| {
        dialog_workspace.prepare_launch_panel();
        dialog_workspace.launch.modal.present();
    });
    let dialog_workspace = workspace.clone();
    workspace.search_button.connect_clicked(move |_| {
        let open = !dialog_workspace.search_bar.is_search_mode();
        dialog_workspace.search_bar.set_search_mode(open);
        if open {
            dialog_workspace.search_entry.grab_focus();
        }
    });

    let sidebar_width_workspace = workspace.clone();
    let handle_dragged = watch_handle_drags(&split);
    split.connect_position_notify(move |split| {
        let position = split.position();
        // A narrow window also moves the handle; only a drag changes what the user wants.
        if handle_dragged.get() && position >= sidebar::MIN_SIDEBAR_WIDTH {
            sidebar_width_workspace.save_preference(
                sidebar::SIDEBAR_WIDTH_PREFERENCE,
                serde_json::json!(position),
            );
        }
    });
    let size_workspace = workspace.clone();
    let size_save_pending = Rc::new(Cell::new(false));
    let remember_window_size = move |_: &adw::ApplicationWindow| {
        // Interactive resizes notify every frame; one write after they settle is enough.
        if size_save_pending.replace(true) {
            return;
        }
        let workspace = size_workspace.clone();
        let pending = size_save_pending.clone();
        glib::timeout_add_local_once(Duration::from_millis(500), move || {
            pending.set(false);
            workspace.save_window_size(false);
        });
    };
    window.connect_default_width_notify(remember_window_size.clone());
    window.connect_default_height_notify(remember_window_size.clone());
    window.connect_maximized_notify(remember_window_size);
    let closing_workspace = workspace.clone();
    window.connect_close_request(move |_| {
        if !is_main {
            closing_workspace.close_window_view();
            return glib::Propagation::Proceed;
        }
        // Quitting stops the I/O worker before a queued write lands, so write now.
        closing_workspace.save_window_size(true);
        let application = closing_workspace.application.clone();
        quit_on_main_window_close(|| application.quit())
    });
    let changes_width_workspace = workspace.clone();
    changes
        .split
        .connect_max_sidebar_width_notify(move |split| {
            changes_width_workspace.save_preference(
                sidebar::CHANGES_WIDTH_PREFERENCE,
                serde_json::json!(split.max_sidebar_width() as i32),
            );
        });
    let comments_workspace = workspace.clone();
    workspace
        .context_pr_comments_button
        .popover()
        .expect("the comments button has a popover")
        .connect_show(move |_| {
            comments_workspace.size_pr_comments();
            comments_workspace.load_selected_pr_comments(false);
        });
    let pr_context_workspace = workspace.clone();
    workspace.context_pr_number.connect_clicked(move |_| {
        pr_context_workspace.open_selected_pr_context();
    });

    let selected_workspace = workspace.clone();
    list.connect_row_selected(move |_, row| {
        let Some(row) = row else { return };
        if !selected_workspace.suppress_session_activation.get() {
            selected_workspace.activate_sidebar_row(&row.widget_name());
        }
    });
    let activated_workspace = workspace.clone();
    list.connect_row_activated(move |_, row| {
        activated_workspace.activate_sidebar_row(&row.widget_name());
    });
    let changes_workspace = workspace.clone();
    changes
        .refresh
        .connect_clicked(move |_| changes_workspace.refresh_changes());
    let review_workspace = workspace.clone();
    *changes.on_review.borrow_mut() = Some(Rc::new(move |scope| {
        let workspace = review_workspace.clone();
        // Leave the sidebar's click before its rows are rebuilt.
        glib::idle_add_local_once(move || workspace.open_review(scope));
    }));
    let reload_workspace = workspace.clone();
    diff_reload_button.connect_clicked(move |_| reload_workspace.reload_active_document());
    let reload_workspace = workspace.clone();
    auto_reload.connect_toggled(move |checkbox| {
        reload_workspace.save_preference(
            file_tabs_ui::AUTO_RELOAD_PREFERENCE,
            serde_json::json!(checkbox.is_active()),
        );
        reload_workspace.auto_reload_stale_document();
    });
    let emacs_workspace = workspace.clone();
    open_in_emacs_button.connect_clicked(move |_| emacs_workspace.open_visible_document_in_emacs());
    workspace.connect_explorer();
    workspace.connect_reader_toggle();
    let changes_workspace = workspace.clone();
    changes.toggle.connect_toggled(move |toggle| {
        if !changes_workspace.is_sidebar_open_for_task() {
            changes_workspace.save_preference(
                changes_ui::SIDEBAR_OPEN_PREFERENCE,
                serde_json::json!(toggle.is_active()),
            );
        }
        if toggle.is_active() {
            changes_workspace.refresh_changes();
        }
    });
    let base_workspace = workspace.clone();
    changes
        .base
        .connect_selected_notify(move |_| base_workspace.select_changes_base());
    let base_workspace = workspace.clone();
    changes
        .commits_ago
        .connect_value_changed(move |_| base_workspace.select_changes_base());
    let diff_workspace = workspace.clone();
    diff_previous.connect_clicked(move |_| {
        if let Some(viewer) = diff_workspace.code_viewer.borrow().as_ref() {
            viewer.move_to_change(false);
        }
    });
    let presentation_workspace = workspace.clone();
    markdown_presentation.connect_active_name_notify(move |group| {
        presentation_workspace
            .set_markdown_preview(group.active_name().as_deref() == Some("preview"));
    });
    let diff_workspace = workspace.clone();
    diff_next.connect_clicked(move |_| {
        if let Some(viewer) = diff_workspace.code_viewer.borrow().as_ref() {
            viewer.move_to_change(true);
        }
    });

    workspace.connect_launch_path_controls();
    let launch_agent_workspace = workspace.clone();
    workspace
        .launch
        .agent_dropdown
        .connect_selected_notify(move |dropdown| {
            let kind = match dropdown
                .selected_item()
                .and_then(|item| item.downcast::<gtk::StringObject>().ok())
                .map(|item| item.string().to_string())
                .as_deref()
            {
                Some(name) => name.parse().unwrap_or(SessionKind::Shell),
                None => SessionKind::Shell,
            };
            launch_agent_workspace
                .launch
                .agent_options
                .set_visible_child_name(kind.as_str());
        });
    let launch_submit_workspace = workspace.clone();
    workspace.launch.submit.connect_clicked(move |_| {
        launch_submit_workspace.launch_from_form(launch_submit_workspace.selected_launch_agent());
    });
    let launch_review_workspace = workspace.clone();
    workspace.launch.review.connect_clicked(move |_| {
        launch_review_workspace.launch_review_from_form();
    });
    let launch_close_workspace = workspace.clone();
    workspace
        .launch
        .modal
        .window()
        .connect_visible_notify(move |window| {
            if !window.is_visible() {
                launch_close_workspace.clear_launch_pr_context();
            }
        });
    let launch_cancel_workspace = workspace.clone();
    workspace
        .launch
        .cancel
        .connect_clicked(move |_| launch_cancel_workspace.launch.modal.hide());
    for (kind, button) in workspace.launch.agent_buttons.iter() {
        let launch_agent_workspace = workspace.clone();
        let kind = *kind;
        button.connect_clicked(move |_| launch_agent_workspace.set_launch_agent(kind));
    }
    let launch_workspace = workspace.clone();
    workspace.launch.modal.connect_show(move || {
        launch_workspace.prepare_launch_panel();
        launch_workspace.launch.project.grab_focus();
    });

    let launch_workspace = workspace.clone();
    new_shell.connect_clicked(move |_| launch_workspace.launch_shell());

    workspace.connect_worktrees();
    workspace.connect_prs();
    workspace.connect_agents();

    let search_workspace = workspace.clone();
    search_next.connect_clicked(move |_| search_workspace.search_selected(true));
    let search_workspace = workspace.clone();
    search_previous.connect_clicked(move |_| search_workspace.search_selected(false));
    let search_workspace = workspace.clone();
    search_entry.connect_activate(move |_| search_workspace.search_selected(true));
    let search_workspace = workspace.clone();
    search_entry.connect_next_match(move |_| search_workspace.search_selected(true));
    let search_workspace = workspace.clone();
    search_entry.connect_previous_match(move |_| search_workspace.search_selected(false));
    let search_workspace = workspace.clone();
    search_entry.connect_stop_search(move |_| search_workspace.close_search());

    let system_style_workspace = workspace.clone();
    style_manager.connect_dark_notify(move |_| system_style_workspace.apply_appearance());

    workspace.connect_preferences();
    workspace.install_window_status();
    workspace.install_usage_timer();
    let changes_refresh_workspace = workspace.clone();
    glib::timeout_add_local(Duration::from_secs(2), move || {
        let visible = changes_refresh_workspace.changes.split.shows_sidebar()
            || changes_refresh_workspace
                .stack
                .visible_child_name()
                .as_deref()
                == Some("changes-diff");
        if !changes_refresh_workspace.is_open() {
            return glib::ControlFlow::Break;
        }
        if visible && changes_refresh_workspace.window.is_active() {
            changes_refresh_workspace.refresh_changes();
        }
        glib::ControlFlow::Continue
    });
    workspace.bind_sidebar_model();
    workspace.install_menu_actions();
    workspace.install_brief_actions();
    workspace.install_pinned_panel();
    workspace.install_board();
    workspace.install_focus_mode();
    workspace.install_pr_updates();
    workspace.install_shortcut_actions();
    workspace.install_window_actions();
    workspace.stack.add_named(
        &workspace.elsewhere_page(),
        Some(windows_ui::ELSEWHERE_PAGE),
    );
    workspace.windows.borrow_mut().push(workspace.clone());
    workspace.refresh_window_titles();
    workspace
}

impl Workspace {
    /// This window's row for a session.
    fn session_row(&self, id: &str) -> Option<SessionRow> {
        self.sessions
            .borrow()
            .get(id)
            .and_then(|session| session.row(self.window_id))
            .cloned()
    }

    /// The window opened at startup: it quits agtk on close and keeps the saved layout.
    fn is_main_window(&self) -> bool {
        self.windows.borrow().first().map(|window| window.window_id) == Some(self.window_id)
    }

    /// Every open window, this one included. A copy, so callers may open or close windows.
    fn all_windows(&self) -> Vec<Workspace> {
        self.windows.borrow().clone()
    }

    fn remove_session_view(&self, id: &str) {
        let holder = self.window_holding(id);
        let windows = self
            .all_windows()
            .into_iter()
            .map(|window| {
                let was_selected = window.selected_session_id().as_deref() == Some(id);
                (window, was_selected)
            })
            .collect::<Vec<_>>();
        let Some(session) = self.sessions.borrow_mut().remove(id) else {
            return;
        };
        if self.session_pr_cache.borrow_mut().remove(id).is_some() {
            self.save_session_pr_cache();
        }
        let fallbacks = windows
            .into_iter()
            .map(|(window, was_selected)| {
                let fallback = window.detach_workspace_session(id);
                window.focus_forget(id);
                (window, was_selected, fallback)
            })
            .collect::<Vec<_>>();
        if let Some(holder) = holder {
            if holder.is_pinned(id) {
                holder.forget_pinned_session();
            } else if holder.in_panel(id) {
                holder.forget_side_session();
            } else {
                holder.stack.remove(&session.page);
            }
        }
        self.rebuild_sidebar();
        for (window, was_selected, fallback) in fallbacks {
            let board = window.visible_board();
            if was_selected {
                // The user looks at the board, not at the session that closed.
                window.select_another_session(fallback);
                if let Some(root) = board {
                    window.open_board(&root);
                }
            } else if let Some(root) = board {
                window.update_board_after_close(&root);
            }
            window.render_workspace_tabs();
        }
    }

    /// Takes a session out of the main area's tabs, and drops the diffs and
    /// files of a worktree that this leaves without sessions.
    fn detach_workspace_session(&self, id: &str) -> Option<String> {
        let context_key = self
            .workspace_tabs
            .borrow()
            .session_context(id)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("session:{id}"));
        let fallback = self.workspace_tabs.borrow_mut().remove_session(id);
        if self
            .workspace_tabs
            .borrow()
            .context_tabs(&context_key)
            .is_empty()
        {
            self.discard_diff_context(&context_key);
        }
        fallback
    }

    /// The selected session left the main area: selects the first one still
    /// there, or shows the empty page.
    fn select_another_session(&self, fallback: Option<String>) {
        let row = self
            .sessions
            .borrow()
            .values()
            // The pinned session's row leads to its panel, not to the main area.
            .filter(|session| {
                session
                    .row(self.window_id)
                    .is_some_and(|row| row.row.is_selectable())
                    && !self.hides(&session.record.id)
            })
            // Taking a session another window shows would leave that one empty.
            .min_by_key(|session| {
                (
                    self.shown_in_other_window(&session.record.id),
                    session.record.position,
                )
            })
            .and_then(|session| session.row(self.window_id))
            .map(|row| row.row.clone());
        if let Some(row) = row {
            self.list.select_row(Some(&row));
        } else if let Some(fallback_id) = fallback.filter(|id| !self.hides(id)) {
            // Release the borrow first: selecting a row re-enters the sessions map.
            let row = self.session_row(&fallback_id).map(|row| row.row);
            if let Some(row) = row {
                self.list.select_row(Some(&row));
            }
        } else {
            if let Some(viewer) = self.code_viewer.borrow().as_ref() {
                viewer.clear();
            }
            self.stack.set_visible_child_name(EMPTY_PAGE);
            self.session_context_bar.set_visible(false);
            self.selected_session.borrow_mut().take();
            self.refresh_content_title();
            self.render_last_prompt(None);
            self.clear_selected_pr_context();
            self.search_button.set_sensitive(false);
            self.search_bar.set_search_mode(false);
            self.changes
                .set_error("Select an agent to inspect its worktree");
            self.invalidate_changes("empty", "Select an agent to inspect its worktree");
            self.sync_share_clipboard_button();
            self.update_claude_actions();
            self.save_window_preference("selectedSessionId", serde_json::Value::Null);
        }
    }

    fn discard_diff_context(&self, context: &str) {
        let keys = self
            .diff_tab_data
            .borrow()
            .keys()
            .filter(|key| key.worktree_root == context)
            .cloned()
            .collect::<Vec<_>>();
        for key in keys {
            let tab_id = crate::workspace_tabs::WorkspaceTabs::diff_tab_id(&key);
            self.diff_tab_data.borrow_mut().remove(&key);
            self.diff_document_signatures.borrow_mut().remove(&key);
            self.stale_diff_tabs.borrow_mut().remove(&key);
            self.diff_view_states.borrow_mut().remove(&tab_id);
        }
        let files = self
            .file_tabs
            .borrow()
            .keys()
            .filter(|key| key.worktree_root == context)
            .cloned()
            .collect::<Vec<_>>();
        for key in files {
            self.file_tabs.borrow_mut().remove(&key);
            self.diff_view_states
                .borrow_mut()
                .remove(&crate::workspace_tabs::WorkspaceTabs::file_tab_id(&key));
        }
    }

    /// The content header names the selected session, or the app when nothing is selected.
    pub(super) fn refresh_content_title(&self) {
        if self.stack.visible_child_name().as_deref() == Some("changes-diff")
            || self.board_is_visible()
        {
            return;
        }
        let name = self.selected_session_id().and_then(|id| {
            self.sessions
                .borrow()
                .get(&id)
                .map(|session| session.record.name.clone())
        });
        self.content_title
            .set_title(name.as_deref().unwrap_or("agtk"));
    }

    fn run_io<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> PersistResult<T> + Send + 'static,
        done: impl FnOnce(&Self, PersistResult<T>) + 'static,
    ) {
        self.run_on(&self.io, work, done);
    }

    /// Like `run_io`, but for slow external work that must not delay durable writes.
    fn run_slow<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> PersistResult<T> + Send + 'static,
        done: impl FnOnce(&Self, PersistResult<T>) + 'static,
    ) {
        self.run_on(&self.slow_io, work, done);
    }

    /// Like `run_slow`, for work that waits on Azure DevOps.
    fn run_azure<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> PersistResult<T> + Send + 'static,
        done: impl FnOnce(&Self, PersistResult<T>) + 'static,
    ) {
        self.run_on(&self.azure_io, work, done);
    }

    fn run_on<T: Send + 'static>(
        &self,
        worker: &IoWorker,
        work: impl FnOnce() -> PersistResult<T> + Send + 'static,
        done: impl FnOnce(&Self, PersistResult<T>) + 'static,
    ) {
        let result = worker.submit(work);
        let workspace = self.clone();
        glib::spawn_future_local(async move {
            let result = result
                .await
                .unwrap_or_else(|_| Err("I/O worker stopped".into()));
            done(&workspace, result);
        });
    }

    fn save_preference(&self, key: &'static str, value: serde_json::Value) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        self.run_io(
            move || store.set_preference(key, &value),
            |workspace, result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not save preference: {error}"));
                }
            },
        );
    }

    fn modals(&self) -> [&modal::Modal; 7] {
        [
            &self.focus_dialog.modal,
            &self.launch.modal,
            &self.worktrees.modal,
            &self.agents.modal,
            &self.prs.modal,
            &self.preferences.modal,
            &self.claude_model_window,
        ]
    }

    /// Restores dialog sizes the user chose and saves new ones as they change.
    fn load_dialog_sizes(&self) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        self.run_io(
            move || store.preference(DIALOG_SIZES_PREFERENCE),
            |workspace, result| {
                let sizes = result
                    .ok()
                    .flatten()
                    .and_then(|value| {
                        serde_json::from_value::<HashMap<String, (i32, i32)>>(value).ok()
                    })
                    .unwrap_or_default();
                let sizes = Rc::new(RefCell::new(sizes));
                for modal in workspace.modals() {
                    let title = modal.title();
                    modal.set_saved_size(sizes.borrow().get(&title).copied());
                    let sizes = sizes.clone();
                    let saving = workspace.clone();
                    modal.connect_resized(move |width, height| {
                        sizes.borrow_mut().insert(title.clone(), (width, height));
                        saving.save_preference(
                            DIALOG_SIZES_PREFERENCE,
                            serde_json::json!(*sizes.borrow()),
                        );
                    });
                }
            },
        );
    }

    fn save_window_size(&self, immediately: bool) {
        if !self.is_main_window() {
            return;
        }
        let (width, height) = self.window.default_size();
        let size = window_size::WindowSize {
            width,
            height,
            maximized: self.window.is_maximized(),
        };
        if size.width <= 0 || size.height <= 0 {
            return;
        }
        if immediately {
            if let Some(store) = self.store.borrow().as_ref() {
                let _ = store
                    .set_preference(window_size::WINDOW_SIZE_PREFERENCE, &size.to_preference());
            }
            return;
        }
        self.save_preference(window_size::WINDOW_SIZE_PREFERENCE, size.to_preference());
    }

    fn persist_record(&self, record: SessionRecord) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        self.run_io(
            move || store.save_session(&record),
            |workspace, result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not save session: {error}"));
                }
            },
        );
    }

    fn selected_session_id(&self) -> Option<String> {
        self.selected_session.borrow().clone()
    }

    fn next_session_id(&self, kind: SessionKind) -> String {
        let sequence = self.sequence.get();
        self.sequence.set(sequence + 1);
        format!(
            "{}-{}-{sequence}",
            kind.as_str(),
            crate::persist::now_millis()
        )
    }

    fn report_failure(
        &self,
        pending: Option<PendingRequest>,
        code: ErrorCode,
        message: &'static str,
        reason: String,
    ) {
        if let Some(pending) = pending {
            respond_failure(
                pending,
                code,
                message,
                Some(serde_json::json!({ "reason": reason })),
            );
        } else {
            self.show_error(&format!("{message}: {reason}"));
        }
    }

    fn report_launch_failure(
        &self,
        pending: Option<PendingRequest>,
        message: &'static str,
        reason: String,
    ) {
        self.report_failure(pending, ErrorCode::InternalError, message, reason);
    }

    fn show_error(&self, message: &str) {
        self.overlay.add_toast(plain_toast(message));
    }
}

/// Toasts parse markup by default. Messages carry paths, branch names and
/// terminal output, which must show as written.
pub(super) fn plain_toast(text: &str) -> adw::Toast {
    adw::Toast::builder().title(text).use_markup(false).build()
}

fn widget_bounds(widget: &impl IsA<gtk::Widget>, window: &impl IsA<gtk::Widget>) -> Bounds {
    let Some(bounds) = widget.compute_bounds(window) else {
        return Bounds::default();
    };
    Bounds {
        x: bounds.x(),
        y: bounds.y(),
        width: bounds.width(),
        height: bounds.height(),
    }
}

fn respond_failure(
    pending: PendingRequest,
    code: ErrorCode,
    message: &'static str,
    details: Option<serde_json::Value>,
) {
    let request_id = pending.request.id.clone();
    let _ = pending.respond(ControlResponse::failure(request_id, code, message, details));
}

fn session_not_found(request_id: String, session_id: &str) -> ControlResponse {
    ControlResponse::failure(
        request_id,
        ErrorCode::SessionNotFound,
        "No session exists with that ID",
        Some(serde_json::json!({ "sessionId": session_id })),
    )
}

fn socket_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_socket()))
        .map(|entry| entry.path())
        .collect()
}

fn sibling_binary(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// True while the pointer holds the paned's handle.
fn watch_handle_drags(split: &gtk::Paned) -> Rc<Cell<bool>> {
    let dragging = Rc::new(Cell::new(false));
    let events = gtk::EventControllerLegacy::new();
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    let state = dragging.clone();
    events.connect_event(move |controller, event| {
        use gtk::gdk::EventType;
        match event.event_type() {
            EventType::ButtonPress | EventType::TouchBegin => {
                let on_handle = controller
                    .widget()
                    .and_downcast::<gtk::Paned>()
                    .is_some_and(|split| handle_at(&split, event));
                if on_handle {
                    state.set(true);
                }
            }
            EventType::ButtonRelease | EventType::TouchEnd | EventType::TouchCancel => {
                state.set(false);
            }
            _ => {}
        }
        glib::Propagation::Proceed
    });
    split.add_controller(events);
    dragging
}

/// Whether the event lands on the paned's own handle rather than on either child.
fn handle_at(split: &gtk::Paned, event: &gtk::gdk::Event) -> bool {
    let Some((x, y)) = sessions::widget_position(split, event) else {
        return false;
    };
    split
        .pick(x, y, gtk::PickFlags::DEFAULT)
        .is_some_and(|widget| {
            widget.parent().as_ref() == Some(split.upcast_ref())
                && split.start_child().as_ref() != Some(&widget)
                && split.end_child().as_ref() != Some(&widget)
        })
}

fn quit_on_main_window_close(quit: impl FnOnce()) -> glib::Propagation {
    quit();
    glib::Propagation::Proceed
}

fn boxed_list() -> gtk::ListBox {
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    list.set_selection_mode(gtk::SelectionMode::None);
    list
}

/// A scrolling libadwaita page with one described group around `list`.
fn dialog_page(list: &gtk::ListBox, description: &str) -> adw::PreferencesPage {
    let group = adw::PreferencesGroup::builder()
        .description(description)
        .build();
    group.add(list);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    page
}

fn display_name(id: &str) -> String {
    id.strip_prefix("shell-")
        .map(|suffix| format!("Shell {}", suffix.rsplit('-').next().unwrap_or(suffix)))
        .unwrap_or_else(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::quit_on_main_window_close;

    #[test]
    fn closing_the_main_window_requests_application_quit() {
        let mut quit_requested = false;

        let propagation = quit_on_main_window_close(|| quit_requested = true);

        assert!(quit_requested);
        assert_eq!(propagation, glib::Propagation::Proceed);
    }
}
