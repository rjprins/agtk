use super::sidebar::{
    CHANGES_WIDTH_PREFERENCE, SIDEBAR_WIDTH_PREFERENCE, changes_width, sidebar_width,
};
use super::turn_end_ui::PromptSender;
use super::*;
use crate::persist::{ShelvedSession, now_millis};
use crate::providers::DiscoveryRoots;
use crate::session::Attachment;
use std::ffi::OsString;
use std::process::Command;
use std::time::Instant;

use crate::agent_hooks::{ensure_claude_hook_settings, has_own_status_line};
use crate::agent_status::ScreenTracker;
use crate::emacs::EmacsIntegration;
use crate::instance::ensure_private_dir;
use crate::session_names::{NameOrigin, next_worktree_session_name};

// Temper agent TUIs' own wheel acceleration when translating touchpad movement.
const TOUCHPAD_LINE_HEIGHTS_PER_EVENT: f64 = 2.0;

/// Who gives a session another name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Renamer {
    /// The user, or another agent.
    Other,
    /// The agent in the session, in the middle of a turn.
    OwnAgent,
}

impl Workspace {
    pub(super) fn rename_session(
        &self,
        id: &str,
        name: String,
        renamer: Renamer,
        pending: Option<PendingRequest>,
    ) -> bool {
        let record = self.sessions.borrow().get(id).map(|s| s.record.clone());
        let Some(mut record) = record else {
            return false;
        };
        if name.trim() != name || !(1..=80).contains(&name.chars().count()) {
            if let Some(session) = self.sessions.borrow().get(id) {
                for row in session.all_rows() {
                    row.label.set_text(&queue_ui::row_title(&session.record));
                }
            }
            self.report_failure(
                pending,
                ErrorCode::InvalidParams,
                "Session name is invalid",
                "use a trimmed name between 1 and 80 characters".to_owned(),
            );
            return true;
        }
        record.name = name;
        record.renamed = true;
        record.has_made_up_name = false;
        let updated = record.clone();
        let Some(store) = self.store.borrow().clone() else {
            self.report_launch_failure(
                pending,
                "Could not rename session",
                "workspace is loading".to_owned(),
            );
            return true;
        };
        self.run_io(
            move || store.save_session(&record),
            move |workspace, result| match result {
                Ok(()) => {
                    if let Some(session) = workspace.sessions.borrow_mut().get_mut(&updated.id) {
                        session.record.name = updated.name.clone();
                        session.record.renamed = true;
                        session.record.has_made_up_name = false;
                        for row in session.all_rows() {
                            row.label.set_text(&queue_ui::row_title(&session.record));
                        }
                        // A typed command counts as new work: right after the turn it
                        // would undo what the agent reported about how that ended.
                        let name = Some(updated.name.clone());
                        (session.pending_agent_name, session.title_for_prompt) =
                            match (session.record.kind, renamer) {
                                (SessionKind::Claude, Renamer::OwnAgent) => (None, name),
                                (SessionKind::Claude | SessionKind::Codex, Renamer::Other) => {
                                    (name, None)
                                }
                                _ => (None, None),
                            };
                    }
                    workspace.send_pending_agent_name(&updated.id);
                    for window in workspace.all_windows() {
                        window.render_workspace_tabs();
                    }
                    workspace.refresh_content_title();
                    workspace.refresh_comment_sessions();
                    // The queue names a manager on the rows of its sessions.
                    workspace.refresh_queue();
                    if let Some(pending) = pending {
                        match workspace.session_summary(&updated.id).and_then(|summary| {
                            serde_json::to_value(summary).map_err(|error| error.to_string())
                        }) {
                            Ok(summary) => {
                                let id = pending.request.id.clone();
                                let _ = pending.respond(ControlResponse::success(id, summary));
                            }
                            Err(error) => workspace.report_launch_failure(
                                Some(pending),
                                "Could not describe session",
                                error,
                            ),
                        }
                    }
                }
                Err(error) => workspace.report_launch_failure(
                    pending,
                    "Could not rename session",
                    error.to_string(),
                ),
            },
        );
        true
    }

    /// Waits for a finished turn so `/rename` never lands in a running turn or a prompt.
    /// Swaps the row title for an inline editor; finishing the edit renames the session.
    pub(super) fn start_session_rename(&self, id: &str) {
        let Some(label) = self.session_row(id).map(|row| row.label) else {
            return;
        };
        let Some(details) = label.parent().and_downcast::<gtk::Box>() else {
            return;
        };
        let editor = gtk::EditableLabel::builder()
            .editable(true)
            .focus_on_click(true)
            .build();
        // The name alone: the title can carry an exited or parked mark.
        let name = self
            .sessions
            .borrow()
            .get(id)
            .map_or_else(|| label.text().to_string(), |s| s.record.name.clone());
        editor.set_text(&name);
        details.remove(&label);
        details.prepend(&editor);
        let workspace = self.clone();
        let id = id.to_owned();
        editor.connect_editing_notify(move |editor| {
            if editor.is_editing() {
                return;
            }
            let name = editor.text().trim().to_owned();
            details.remove(editor);
            details.prepend(&label);
            workspace.finish_session_rename(&id, name);
        });
        editor.start_editing();
    }

    /// Ends an inline rename: an unchanged name (or Escape) leaves the session as it
    /// was, and the keyboard goes back to the visible session either way.
    pub(super) fn finish_session_rename(&self, id: &str, name: String) {
        let current = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.name.clone());
        if current.is_some_and(|current| current != name) {
            self.rename_session(id, name, Renamer::Other, None);
        }
        self.render_workspace_tabs();
        let terminal = self.selected_session_id().and_then(|selected| {
            self.sessions
                .borrow()
                .get(&selected)
                .map(|session| session.terminal.clone())
        });
        if let Some(terminal) = terminal {
            super::reader_ui::focus_session_input(&terminal);
        }
    }

    pub(super) fn send_pending_agent_name(&self, id: &str) {
        let pending = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return;
            };
            if !matches!(
                session.record.state,
                SessionState::Ready | SessionState::Idle
            ) {
                return;
            }
            session
                .pending_agent_name
                .take()
                .map(|name| (name, session.terminal.clone()))
        };
        // Released first: feeding the terminal re-enters handlers that borrow the sessions.
        if let Some((name, terminal)) = pending {
            let name = name.replace(char::is_control, " ");
            terminal.feed_child(format!("/rename {name}\r").as_bytes());
        }
    }

    pub(super) fn discover_sessions(&self) {
        self.new_shell_button.set_sensitive(false);
        let paths = self.paths.clone();
        self.run_io(
            move || {
                let store = Store::open(&paths.database())?;
                let selected = store
                    .preference("selectedSessionId")?
                    .and_then(|v| v.as_str().map(str::to_owned));
                let appearance =
                    store.preference_or_default::<AppearancePreferences>("appearance")?;
                let loaded_sidebar_width =
                    sidebar_width(store.preference(SIDEBAR_WIDTH_PREFERENCE)?.as_ref());
                let loaded_changes_width =
                    changes_width(store.preference(CHANGES_WIDTH_PREFERENCE)?.as_ref());
                let shortcuts = store.preference_or_default::<ShortcutPreferences>("shortcuts")?;
                let state_hook = store.preference_or_default::<StateHookPreferences>(
                    crate::state_hook::PREFERENCE_KEY,
                )?;
                let projects = store.preference_or_default::<ProjectPreferences>("projects")?;
                let inactive_projects_expanded = store
                    .preference(projects_ui::INACTIVE_PROJECTS_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let quick_launch =
                    store.preference_or_default::<QuickLaunchPreferences>("quickLaunch")?;
                let pr_preferences =
                    store.preference_or_default::<crate::azure::PrPreferences>("pullRequests")?;
                let mut session_pr_cache = store
                    .preference("sessionPullRequests")?
                    .and_then(|value| {
                        serde_json::from_value::<HashMap<String, crate::azure::AzurePr>>(value).ok()
                    })
                    .unwrap_or_default();
                let sent_pr_comments = store.preference_or_default::<BTreeSet<(u64, u64, u64)>>(
                    azure_ui::SENT_PR_COMMENTS_PREFERENCE,
                )?;
                let pr_news = store.preference_or_default(pr_news_ui::PR_NEWS_PREFERENCE)?;
                let agent_news =
                    store.preference_or_default(agent_news_ui::AGENT_NEWS_PREFERENCE)?;
                let claude_presets = store
                    .preference("claudeModelPresets")?
                    .map(crate::claude_presets::ClaudePresetPreferences::from_value_lossy)
                    .unwrap_or_default();
                let claude_defaults = store
                    .preference(crate::claude_defaults::PREFERENCE_KEY)?
                    .map(|value| crate::claude_defaults::ClaudeDefaults::from_value_lossy(&value))
                    .unwrap_or_default();
                let brief = store
                    .preference(crate::brief::PREFERENCE_KEY)?
                    .map(crate::brief::Brief::from_value_lossy)
                    .unwrap_or_default();
                let brief_hidden_expanded = store
                    .preference(brief_ui::HIDDEN_EXPANDED_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let reader_view = store
                    .preference(reader_ui::READER_VIEW_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let ask_height = store
                    .preference(asks_ui::CONTEXT_HEIGHT_PREFERENCE)?
                    .and_then(|value| i32::try_from(value.as_i64()?).ok())
                    .unwrap_or(asks_ui::DEFAULT_CONTEXT_HEIGHT);
                let suggest_replies = store
                    .preference(suggestions_ui::SUGGEST_REPLIES_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let saved_flag = |key: &str| -> PersistResult<bool> {
                    Ok(store
                        .preference(key)?
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false))
                };
                let queue_view = (
                    saved_flag(queue_ui::QUEUE_VIEW_PREFERENCE)?,
                    queue_ui::collapsed_groups(
                        store
                            .preference(queue_ui::COLLAPSED_GROUPS_PREFERENCE)?
                            .as_ref(),
                        saved_flag(queue_ui::PARKED_EXPANDED_PREFERENCE)?,
                    ),
                    saved_flag(queue_ui::AUTO_ADVANCE_PREFERENCE)?,
                );
                let phone_access = saved_flag(phone_ui::PHONE_PREFERENCE)?;
                let brief_collapsed_sections = store.preference_or_default::<BTreeSet<String>>(
                    brief_ui::COLLAPSED_SECTIONS_PREFERENCE,
                )?;
                let changes_sidebar_open = store
                    .preference(changes_ui::SIDEBAR_OPEN_PREFERENCE)?
                    .and_then(|value| value.as_bool());
                let focus_mode = store
                    .preference(crate::focus::PREFERENCE_KEY)?
                    .map(crate::focus::FocusMode::from_value_lossy)
                    .unwrap_or_default();
                let window_name = store
                    .preference(windows_ui::WINDOW_NAME_PREFERENCE)?
                    .and_then(|value| value.as_str().map(str::to_owned));
                let pinned_session = store
                    .preference(pinned_ui::PINNED_SESSION_PREFERENCE)?
                    .and_then(|value| value.as_str().map(str::to_owned));
                let pinned_share = pinned_ui::pinned_share(
                    store
                        .preference(pinned_ui::PINNED_SHARE_PREFERENCE)?
                        .as_ref(),
                );
                let changes_sidebar_page = store
                    .preference(explorer_ui::SIDEBAR_PAGE_PREFERENCE)?
                    .and_then(|value| value.as_str().map(str::to_owned));
                let changes_base_refs = store
                    .preference_or_default::<std::collections::HashMap<String, String>>(
                        "changesBaseRefs",
                    )?;
                let changes_sidebar_pages = store
                    .preference_or_default::<std::collections::HashMap<String, String>>(
                        explorer_ui::SIDEBAR_PAGES_PREFERENCE,
                    )?;
                let files_recent_first = store
                    .preference(explorer_ui::RECENT_FIRST_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                let auto_reload = store
                    .preference(file_tabs_ui::AUTO_RELOAD_PREFERENCE)?
                    .and_then(|value| value.as_bool())
                    .unwrap_or(true);
                let markdown_preview = store
                    .preference(file_tabs_ui::MARKDOWN_PREVIEW_PREFERENCE)?
                    .and_then(|value| serde_json::from_value(value).ok())
                    .unwrap_or_default();
                let changes_commits_ago = store
                    .preference("changesCommitsAgo")?
                    .and_then(|value| value.as_i64())
                    .filter(|count| (1..=i64::from(i32::MAX)).contains(count))
                    .unwrap_or(1);
                let mut records = store.sessions()?;
                session_pr_cache.retain(|id, _| records.iter().any(|record| &record.id == id));
                let mut sockets = socket_files(&paths.sessions_dir());
                if paths.name().as_str() == "default"
                    && let Some(legacy) = paths.runtime_dir().parent()
                {
                    sockets.extend(socket_files(legacy));
                }
                sockets.sort();
                for socket in sockets {
                    let Some(id) = socket.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if id == "control" || records.iter().any(|r| r.id == id) {
                        continue;
                    }
                    let mut record = SessionRecord::discovered(id, socket.clone());
                    record.name = display_name(id);
                    record.position = records.len() as i64;
                    records.push(record);
                }
                let mut recovered = Vec::new();
                let mut lost = Vec::new();
                let known_project_roots = projects
                    .projects
                    .keys()
                    .map(PathBuf::from)
                    .collect::<Vec<_>>();
                let manager = crate::worktrees::WorktreeManager::new(paths.attic_dir());
                for mut record in records {
                    backfill_restored_session_context(&mut record, &known_project_roots, &manager);
                    let connected = connect_session(&record.socket_path).ok();
                    let is_shelved = record
                        .project_root
                        .as_deref()
                        .is_some_and(|root| projects.is_shelved(root));
                    let lost_its_host = resume_ui::lost_its_host(record.state, connected.is_some());
                    // A parked session stays stopped until the user resumes it, and
                    // one on the shelf until its project comes back.
                    if is_shelved {
                        // It ran, so it starts again with the project.
                        if record.state != SessionState::Exited && !record.is_parked() {
                            record.shelved.get_or_insert(ShelvedSession::AtRest);
                        }
                    } else if record.shelved.is_some() {
                        // agtk stopped while the project came off the shelf.
                        if connected.is_none() {
                            record.mark_cut_off_by_shelf(now_millis());
                            lost.push(record.id.clone());
                        }
                        record.shelved = None;
                    } else if lost_its_host && !record.is_parked() {
                        lost.push(record.id.clone());
                    }
                    record.state = if connected.is_some() {
                        if matches!(
                            record.state,
                            SessionState::Busy
                                | SessionState::Ready
                                | SessionState::Waiting
                                | SessionState::Idle
                        ) {
                            record.state
                        } else {
                            SessionState::Running
                        }
                    } else {
                        SessionState::Exited
                    };
                    store.save_session(&record)?;
                    recovered.push((record, connected));
                }
                Ok((
                    store,
                    selected,
                    appearance,
                    loaded_sidebar_width,
                    loaded_changes_width,
                    shortcuts,
                    state_hook,
                    projects,
                    inactive_projects_expanded,
                    quick_launch,
                    pr_preferences,
                    session_pr_cache,
                    (sent_pr_comments, pr_news, agent_news),
                    (claude_presets, claude_defaults),
                    brief,
                    brief_hidden_expanded,
                    reader_view,
                    ask_height,
                    suggest_replies,
                    phone_access,
                    queue_view,
                    brief_collapsed_sections,
                    changes_sidebar_open,
                    focus_mode,
                    window_name,
                    pinned_session,
                    pinned_share,
                    changes_sidebar_page,
                    changes_base_refs,
                    changes_sidebar_pages,
                    files_recent_first,
                    changes_commits_ago,
                    markdown_preview,
                    auto_reload,
                    recovered,
                    lost,
                ))
            },
            |workspace, result| match result {
                Ok((
                    store,
                    selected,
                    appearance,
                    sidebar_width,
                    changes_width,
                    shortcuts,
                    state_hook,
                    projects,
                    inactive_projects_expanded,
                    quick_launch,
                    pr_preferences,
                    session_pr_cache,
                    (sent_pr_comments, pr_news, agent_news),
                    (claude_presets, claude_defaults),
                    brief,
                    brief_hidden_expanded,
                    reader_view,
                    ask_height,
                    suggest_replies,
                    phone_access,
                    queue_view,
                    brief_collapsed_sections,
                    changes_sidebar_open,
                    focus_mode,
                    window_name,
                    pinned_session,
                    pinned_share,
                    changes_sidebar_page,
                    changes_base_refs,
                    changes_sidebar_pages,
                    files_recent_first,
                    changes_commits_ago,
                    markdown_preview,
                    auto_reload,
                    recovered,
                    lost,
                )) => {
                    *workspace.store.borrow_mut() = Some(store);
                    workspace.load_dialog_sizes();
                    workspace.load_board_preferences();
                    *workspace.state_hook.borrow_mut() = state_hook;
                    workspace.sidebar_split.set_position(sidebar_width);
                    workspace
                        .changes
                        .split
                        .set_max_sidebar_width(f64::from(changes_width));
                    workspace.load_appearance(appearance);
                    workspace.load_shortcuts(shortcuts);
                    workspace
                        .inactive_projects_expanded
                        .set(inactive_projects_expanded);
                    workspace.load_projects(projects);
                    workspace.load_quick_launch(quick_launch);
                    *workspace.pr_preferences.borrow_mut() = pr_preferences;
                    *workspace.session_pr_cache.borrow_mut() = session_pr_cache;
                    *workspace.sent_pr_comments.borrow_mut() = sent_pr_comments;
                    *workspace.pr_news.borrow_mut() = pr_news;
                    *workspace.agent_news.borrow_mut() = agent_news;
                    workspace.update_pr_indicator();
                    workspace.load_claude_presets(claude_presets);
                    workspace.load_claude_defaults(claude_defaults);
                    workspace.brief_hidden_expanded.set(brief_hidden_expanded);
                    workspace.reader_view.set(reader_view);
                    workspace.ask_height.set(ask_height);
                    workspace.load_suggest_replies(suggest_replies);
                    let (queue_view, collapsed_groups, auto_advance) = queue_view;
                    workspace.load_queue_view(queue_view, collapsed_groups);
                    workspace.load_auto_advance(auto_advance);
                    *workspace.brief_collapsed_sections.borrow_mut() = brief_collapsed_sections;
                    workspace.load_brief(brief);
                    {
                        let mut state = workspace.changes.state.borrow_mut();
                        state.base_ref_by_context = changes_base_refs;
                        state.page_by_context = changes_sidebar_pages;
                    }
                    workspace.changes.updating_base.set(true);
                    workspace
                        .changes
                        .commits_ago
                        .set_value(changes_commits_ago as f64);
                    workspace.changes.updating_base.set(false);
                    workspace.markdown_preview.set(markdown_preview);
                    workspace.auto_reload.set_active(auto_reload);
                    workspace
                        .changes
                        .explorer
                        .set_recent_first(files_recent_first);
                    workspace
                        .changes
                        .explorer
                        .recent_first
                        .set_active(files_recent_first);
                    if let Some(
                        page @ (explorer_ui::FILES_PAGE
                        | brief_ui::BRIEF_PAGE
                        | updates_ui::UPDATES_PAGE),
                    ) = changes_sidebar_page.as_deref()
                    {
                        workspace.changes.pages.set_visible_child_name(page);
                    }
                    if let Some(open) = changes_sidebar_open {
                        workspace.changes.split.set_show_sidebar(open);
                        workspace.changes.toggle.set_active(open);
                    }
                    workspace.changes.pinned.set_share(pinned_share);
                    // Before the sessions attach, so hidden rows never show.
                    workspace.load_focus_mode(focus_mode);
                    workspace.load_window_name(window_name);
                    let mut last = None;
                    let mut stopped_but_running = Vec::new();
                    for (record, connected) in recovered {
                        let (control, attachment) =
                            connected.map_or((None, None), |(c, a)| (Some(c), Some(a)));
                        let id = record.id.clone();
                        // agtk stopped between parking or shelving it and stopping it.
                        if (record.is_parked() || workspace.record_is_shelved(&record))
                            && control.is_some()
                        {
                            stopped_but_running.push(id.clone());
                        }
                        // Its redraw waits in the PTY until the terminal reads past the replay.
                        resume_claude(&record, attachment.as_ref());
                        // Selecting marks a finished turn as seen, so select only once below.
                        match workspace.attach(record, control, attachment, false) {
                            Ok(()) => last = Some(id),
                            Err(error) => workspace
                                .show_error(&format!("Could not restore terminal: {error}")),
                        }
                    }
                    // Before the selection, so the main area starts on another session.
                    // The sidebar stays as it was left: open or closed.
                    if let Some(id) = pinned_session {
                        workspace.pin_session(&id, false);
                    }
                    workspace.settle_focus_mode();
                    let row = {
                        let sessions = workspace.sessions.borrow();
                        let shows = |s: &&SessionView| {
                            s.row(workspace.window_id)
                                .is_some_and(|row| row.row.is_selectable())
                                && !workspace.hides(&s.record.id)
                        };
                        let in_main_area =
                            |id: Option<String>| id.and_then(|id| sessions.get(&id)).filter(shows);
                        in_main_area(selected)
                            .or_else(|| in_main_area(last))
                            .or_else(|| {
                                sessions
                                    .values()
                                    .filter(shows)
                                    .min_by_key(|s| s.record.position)
                            })
                            .and_then(|s| s.row(workspace.window_id))
                            .map(|row| row.row.clone())
                    };
                    if let Some(row) = row {
                        workspace.list.select_row(Some(&row));
                    }
                    workspace.new_shell_button.set_sensitive(true);
                    workspace.menus.enable_surfaces();
                    workspace.launch_button.set_sensitive(true);
                    workspace.start_control_server();
                    workspace.load_phone_access(phone_access);
                    if workspace.sessions.borrow().is_empty()
                        && workspace.paths.name().as_str() == "default"
                    {
                        workspace.launch_welcome_session();
                    }
                    workspace.offer_to_resume_lost_sessions(&lost);
                    workspace.restore_restart_windows();
                    workspace.stop_hosts(&stopped_but_running);
                    workspace.backfill_waiting_since();
                    workspace.backfill_parked_questions();
                    workspace.backfill_ask_context();
                }
                Err(error) => workspace.show_error(&format!("Could not load workspace: {error}")),
            },
        );
    }

    /// Opens an agent in agtk's own source, or a shell without an agent or source.
    fn launch_welcome_session(&self) {
        self.run_slow(
            || {
                Ok(crate::welcome::source_dir().and_then(|source| {
                    crate::welcome::session_params(&source, crate::session::is_installed)
                }))
            },
            |workspace, params| {
                // The user may have opened a session while the agents were looked up.
                if !workspace.sessions.borrow().is_empty() {
                    return;
                }
                match params {
                    Ok(Some(params)) => workspace.launch_controlled(params, None),
                    _ => workspace.launch_shell(),
                }
            },
        );
    }

    pub(super) fn launch_shell(&self) {
        self.launch_controlled(
            CreateSessionParams {
                kind: SessionKind::Shell,
                command: None,
                args: Vec::new(),
                cwd: None,
                name: None,
                project_root: None,
                worktree_path: None,
                initial_input: None,
                independent: false,
            },
            None,
        );
    }

    /// A session created over the control socket. A script or agent asks for it
    /// while the user may be typing elsewhere, so it never takes the selection.
    pub(super) fn launch_controlled_session(
        &self,
        mut params: CreateSessionParams,
        pending: PendingRequest,
    ) {
        // A program of its own may not take the agent's flags.
        if params.command.is_none() {
            params.args = crate::launch_model::controlled_agent_args(params.kind, params.args);
        }
        self.launch_session(
            params,
            None,
            Some(Placement::in_background()),
            Some(pending),
        );
    }

    pub(super) fn launch_controlled(
        &self,
        params: CreateSessionParams,
        pending: Option<PendingRequest>,
    ) {
        self.launch_session(params, None, None, pending);
    }

    /// Launches a session, in the place of a row it replaces when `placement` is given.
    pub(super) fn launch_session(
        &self,
        params: CreateSessionParams,
        conversation_id: Option<String>,
        placement: Option<Placement>,
        pending: Option<PendingRequest>,
    ) {
        // Claude's own program, started without a model or effort, gets agtk's defaults.
        let mut params = params;
        if params.kind == SessionKind::Claude && params.command.is_none() {
            params.args = self.claude_defaults.borrow().launch_args(params.args);
        }
        let Some(store) = self.store.borrow().clone() else {
            self.report_launch_failure(
                pending,
                "Workspace is loading",
                "Try again once recovery finishes".into(),
            );
            return;
        };
        let id = self.next_session_id(params.kind);
        let position = placement
            .as_ref()
            .and_then(|p| p.position)
            .unwrap_or_else(|| {
                self.sessions
                    .borrow()
                    .values()
                    .map(|s| s.record.position)
                    .max()
                    .unwrap_or(-1)
                    + 1
            });
        // A relaunched pinned session goes back to its panel, not to the main area.
        let pin = placement.as_ref().is_some_and(|p| p.pin);
        let focus_pinned = pin && placement.as_ref().is_some_and(|p| p.select);
        // In focus mode a new session shows; one that replaces a hidden one stays hidden.
        let join_focus = !placement.as_ref().is_some_and(|p| p.hidden);
        // A background launch still fills an empty view, so the first row shows.
        let select = !pin
            && (placement.as_ref().is_none_or(|p| p.select)
                || self.selected_session_id().is_none());
        let unattended = placement.as_ref().is_some_and(|p| p.unattended);
        // A relaunch keeps who started the row; a new session asked for from
        // another one records that one, unless it is to be independent of it.
        let started_by = placement
            .as_ref()
            .and_then(|p| p.started_by.clone())
            .or_else(|| {
                pending
                    .as_ref()
                    .filter(|pending| match &pending.request.command {
                        ControlCommand::SessionCreate(params) => !params.independent,
                        ControlCommand::SessionFork(_)
                        | ControlCommand::AgentRestore(_)
                        | ControlCommand::PrLaunchReview(_) => true,
                        _ => false,
                    })
                    .and_then(|pending| pending.request.origin_session_id.clone())
                    .filter(|origin| self.sessions.borrow().contains_key(origin))
            });
        let replaces = placement.as_ref().and_then(|p| p.replaces.clone());
        let is_new = replaces.is_none();
        let always_on = placement.as_ref().is_some_and(|p| p.always_on);
        let name_origin = placement
            .as_ref()
            .map_or(NameOrigin::GIVEN, |p| p.name_origin);
        let turn = placement.map_or(turn_end_ui::KeptTurn::NONE, |p| p.turn);
        let socket = self.paths.sessions_dir().join(format!("{id}.sock"));
        let paths = self.paths.clone();
        let host_binary = self.host_binary.clone();
        let agtkctl = sibling_binary("agtkctl");
        let projects = self.projects.borrow().clone();
        self.run_io(
            move || {
                let plan = SessionLaunchPlan::new(params)?;
                // A new session would run out of sight. One that takes the place
                // of a row belongs to a project that was off the shelf just now.
                if let Some(root) = plan.project_root.as_deref()
                    && is_new
                    && projects.is_shelved(root)
                {
                    return Err(shelf_ui::ShelvedProject::new(root).into());
                }
                ensure_private_dir(socket.parent().ok_or("invalid socket path")?)?;
                let mut record = SessionRecord::discovered(&id, socket.clone());
                name_origin.apply(&mut record);
                record.name = match plan.name {
                    Some(name) => name,
                    None => {
                        NameOrigin::MADE_UP.apply(&mut record);
                        next_worktree_session_name(
                            &display_name(&id),
                            plan.worktree_path.as_deref().or(plan.cwd.as_deref()),
                            &store.sessions()?,
                        )
                    }
                };
                record.kind = plan.kind;
                record.program = plan.program;
                record.args = plan.args;
                let session_path = plan.path;
                record.cwd = plan.cwd;
                record.project_root = plan.project_root;
                record.worktree_path = plan.worktree_path;
                record.conversation_id = conversation_id;
                record.position = position;
                record.started_by = started_by;
                record.always_on = always_on;
                turn.apply(&mut record);
                record.state = SessionState::Reconnecting;
                store.save_session(&record)?;
                let mut hook_args: Vec<OsString> = if record.kind == SessionKind::Claude {
                    // agtk's status line would hide the user's own.
                    let claude_config_dir = DiscoveryRoots::from_environment().claude_config_dir;
                    let sessions_dir = paths.sessions_dir();
                    let report_context = (!has_own_status_line(
                        &claude_config_dir,
                        record.cwd.as_deref(),
                    ))
                    .then_some(sessions_dir.as_path());
                    let settings =
                        ensure_claude_hook_settings(paths.runtime_dir(), &agtkctl, report_context)?;
                    vec!["--settings".into(), settings.into_os_string()]
                } else {
                    Vec::new()
                };
                // Not in the record, so the project's current choice applies on every relaunch.
                if record.kind == SessionKind::Claude
                    && record.project_root.as_ref().is_some_and(|root| {
                        projects.get(&root.to_string_lossy()).remote_control
                    })
                    && !record.args.iter().any(|arg| arg.starts_with("--remote-control"))
                {
                    hook_args.push("--remote-control".into());
                }
                // Bypass mode is one Shift+Tab away in every Claude session,
                // however it started, without being on by default. Not in the
                // record, so every relaunch gets it too.
                if record.kind == SessionKind::Claude
                    && !record
                        .args
                        .iter()
                        .any(|arg| arg.ends_with("dangerously-skip-permissions"))
                {
                    hook_args.push("--allow-dangerously-skip-permissions".into());
                }
                // The prompt goes last, and not in the record, so a relaunch does not repeat it.
                hook_args.extend(plan.prompt_args.iter().map(OsString::from));
                let host_plan = SessionHostLaunchPlan::detected(
                    host_binary,
                    paths.name().as_str(),
                    &id,
                    socket.clone(),
                    record.program.clone(),
                    record.args.clone(),
                );
                let spawn_host = |mut command: Command| {
                    command
                        .args(&hook_args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .env("AGTK_INSTANCE", paths.name().as_str())
                        .env("AGTK_SESSION_ID", &id)
                        .env("AGTK_CONTROL_SOCKET", paths.control_socket());
                    command.env("PATH", &session_path);
                    if let Some(cwd) = &record.cwd {
                        command.current_dir(cwd);
                    }
                    command.spawn()
                };
                let mut fallback = host_plan.fallback_command();
                let mut child = match spawn_host(host_plan.command()) {
                    Ok(child) => child,
                    Err(scoped_error) => match fallback.take() {
                        Some(command) => {
                            warn_unscoped_session(&id, &scoped_error);
                            match spawn_host(command) {
                                Ok(child) => child,
                                Err(direct_error) => {
                                    store.remove_session(&id)?;
                                    return Err(io::Error::other(format!(
                                        "isolated session launch failed: {scoped_error}. Direct launch failed: {direct_error}"
                                    ))
                                    .into());
                                }
                            }
                        }
                        None => {
                            store.remove_session(&id)?;
                            return Err(scoped_error.into());
                        }
                    }
                };
                let mut deadline = Instant::now() + Duration::from_secs(2);
                let connected = loop {
                    match connect_session(&socket) {
                        Ok(connected) => break Ok(connected),
                        Err(error) => {
                            if let Some(status) = child.try_wait()? {
                                if !status.success()
                                    && let Some(command) = fallback.take()
                                {
                                    warn_unscoped_session(&id, &status);
                                    child = spawn_host(command)?;
                                    deadline = Instant::now() + Duration::from_secs(2);
                                    continue;
                                }
                                break Err(io::Error::other("session host exited during launch"));
                            }
                            if Instant::now() >= deadline {
                                break Err(error);
                            }
                            thread::sleep(Duration::from_millis(20));
                        }
                    }
                };
                // On UI loss the host must remain independent. Reap only, never tie its lifetime to GTK.
                thread::spawn(move || {
                    let _ = child.wait();
                });
                let (control, attachment) = connected?;
                // Agents start idle; hooks or the screen report the first turn.
                record.state = if status_ui::is_agent(record.kind) {
                    SessionState::Idle
                } else {
                    SessionState::Running
                };
                record.state_changed_at = now_millis();
                // A new agent waits on the user for its first prompt.
                record.waiting_since = status_ui::is_agent(record.kind).then_some(record.state_changed_at);
                store.save_session(&record)?;
                Ok((record, control, attachment, plan.initial_input))
            },
            move |workspace, result| match result {
                Ok((mut record, control, attachment, initial_input)) => {
                    let id = record.id.clone();
                    workspace.follow_relaunch(&mut record, replaces.as_deref());
                    // A session no window started shows where its project is in
                    // focus, not in whichever window happened to start it.
                    let (workspace, select) = match record
                        .project_root
                        .as_deref()
                        .filter(|_| unattended)
                        .and_then(|root| workspace.project_focus_window(root))
                    {
                        Some(window) => {
                            let select = window.selected_session_id().is_none();
                            (window, select)
                        }
                        None => (workspace.clone(), select),
                    };
                    if join_focus {
                        workspace.focus_join(&id);
                    }
                    match workspace.attach(record, Some(control), Some(attachment), select) {
                        Ok(()) => {
                            if pin {
                                workspace.pin_session(&id, false);
                            }
                            if focus_pinned {
                                workspace.focus_pinned_session();
                            }
                            workspace.shelve_late_session(&id);
                            let terminal = workspace
                                .sessions
                                .borrow()
                                .get(&id)
                                .map(|s| s.terminal.clone());
                            if let (Some(input), Some(terminal)) = (initial_input, terminal) {
                                let sender = match &pending {
                                    Some(_) => PromptSender::Control,
                                    None => PromptSender::User,
                                };
                                workspace.send_as(&id, sender, || {
                                    terminal.feed_child(input.as_bytes());
                                    terminal.feed_child(b"\r");
                                });
                            }
                            // Queue behind selection persistence before acknowledging durable creation.
                            let summary = workspace
                                .session_summary(&id)
                                .and_then(|s| serde_json::to_value(s).map_err(|e| e.to_string()));
                            workspace.run_io(
                                || Ok(()),
                                move |_, _| {
                                    if let Some(pending) = pending {
                                        match summary {
                                            Ok(summary) => {
                                                let request_id = pending.request.id.clone();
                                                let _ = pending.respond(ControlResponse::success(
                                                    request_id, summary,
                                                ));
                                            }
                                            Err(error) => respond_failure(
                                                pending,
                                                ErrorCode::InternalError,
                                                "Could not describe session",
                                                Some(serde_json::json!({"reason":error})),
                                            ),
                                        }
                                    }
                                },
                            );
                        }
                        Err(error) => workspace.report_launch_failure(
                            pending,
                            "Could not attach session",
                            error.to_string(),
                        ),
                    }
                }
                Err(error) => {
                    let code = if error
                        .downcast_ref::<crate::session::LaunchPlanError>()
                        .is_some()
                    {
                        ErrorCode::InvalidParams
                    } else if error.is::<shelf_ui::ShelvedProject>() {
                        ErrorCode::OperationRefused
                    } else {
                        ErrorCode::InternalError
                    };
                    workspace.report_failure(
                        pending,
                        code,
                        "Could not launch session",
                        error.to_string(),
                    );
                }
            },
        );
    }

    pub(super) fn stop_session(&self, id: &str, pending: Option<PendingRequest>) {
        let closed_id = id.to_owned();
        let record = self.sessions.borrow().get(id).map(|s| s.record.clone());
        let copy = record.and_then(|record| {
            let conversation = record.conversation_id.as_deref()?;
            self.session_with_conversation(record.kind, conversation, Some(id))
        });
        self.stop_session_then(id, pending, move |workspace, pending| {
            if let Some(copy) = copy {
                workspace.hand_over_links(&closed_id, &copy.id);
            }
            if let Some(pending) = pending {
                let request_id = pending.request.id.clone();
                let _ = pending.respond(ControlResponse::success(
                    request_id,
                    serde_json::json!({"closedSessionId":closed_id}),
                ));
            }
        });
    }

    /// Stops a session, then hands the request on. A failed stop answers it and keeps the row.
    pub(super) fn stop_session_then(
        &self,
        id: &str,
        pending: Option<PendingRequest>,
        stopped: impl FnOnce(&Self, Option<PendingRequest>) + 'static,
    ) {
        let record_and_control = self.sessions.borrow().get(id).map(|s| {
            (
                s.record.clone(),
                s.control.as_ref().map(UnixStream::try_clone).transpose(),
            )
        });
        let Some((record, control)) = record_and_control else {
            return;
        };
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let id = id.to_owned();
        self.closing_sessions.borrow_mut().insert(id.clone());
        let closed = record.clone();
        self.run_io(
            move || {
                if let Some(mut control) = control? {
                    control.set_write_timeout(Some(Duration::from_secs(1)))?;
                    match control.write_all(b"K") {
                        Ok(()) => {}
                        Err(error)
                            if record.state == SessionState::Exited
                                || !record.socket_path.exists() =>
                        {
                            let _ = error;
                        }
                        Err(error) => return Err(error.into()),
                    }
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while record.socket_path.exists() {
                        if Instant::now() >= deadline {
                            return Err("session host did not stop, row retained".into());
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                store.remove_session(&record.id)
            },
            move |workspace, result| match result {
                Ok(()) => {
                    workspace.remember_agent_name(&closed);
                    workspace.remove_session_view(&id);
                    workspace.closing_sessions.borrow_mut().remove(&id);
                    stopped(workspace, pending);
                }
                Err(error) => {
                    workspace.closing_sessions.borrow_mut().remove(&id);
                    workspace.report_launch_failure(
                        pending,
                        "Could not stop session",
                        error.to_string(),
                    );
                }
            },
        );
    }

    fn enable_terminal_links(&self, terminal: &vte::Terminal) {
        terminal.set_allow_hyperlink(true);
        // A hyperlink's text can say anything, so its real target shows on hover.
        terminal.connect_hyperlink_hover_uri_notify(|terminal| {
            terminal.set_tooltip_text(terminal.hyperlink_hover_uri().as_deref());
        });
        let add_pattern =
            |pattern: &str| match vte::Regex::for_match(pattern, PCRE2_UTF | PCRE2_MULTILINE) {
                Ok(regex) => {
                    let tag = terminal.match_add_regex(&regex, 0);
                    terminal.match_set_cursor_name(tag, "pointer");
                    tag
                }
                Err(error) => {
                    eprintln!("agtk: invalid link pattern: {error}");
                    -1
                }
            };
        let url_tag = add_pattern(crate::file_links::URL_PATTERN);
        let file_tag = add_pattern(crate::file_links::TERMINAL_PATTERN);

        // Ctrl+click opens right away, files in Emacs, and keeps the click from the terminal.
        let click = gtk::GestureClick::new();
        click.set_button(gtk::gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        click.connect_pressed(move |gesture, _, x, y| {
            if !gesture
                .current_event_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
            {
                return;
            }
            let Some(terminal) = gesture.widget().and_downcast::<vte::Terminal>() else {
                return;
            };
            if let Some((text, tag)) = link_at(&terminal, x, y, url_tag, file_tag) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                workspace.terminal_window(&terminal).open_link(
                    &terminal,
                    &text,
                    tag == file_tag,
                    true,
                );
            }
        });
        terminal.add_controller(click);
        // A plain click opens once the double-click time has passed, so drags
        // and double-clicks still select, and the terminal never sees it.
        let workspace = self.clone();
        terminal_link_clicks::open_links_on_click(
            terminal,
            move |terminal, x, y| link_at(terminal, x, y, url_tag, file_tag),
            move |terminal, (text, tag)| {
                workspace.terminal_window(terminal).open_link(
                    terminal,
                    &text,
                    tag == file_tag,
                    false,
                );
            },
        );
        // A right-click on a link offers to copy it. The terminal never sees that
        // click, as a program that takes the mouse would act on it too.
        let menu_click = gtk::GestureClick::new();
        menu_click.set_button(gtk::gdk::BUTTON_SECONDARY);
        menu_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        menu_click.connect_pressed(move |gesture, _, x, y| {
            let Some(terminal) = gesture.widget().and_downcast::<vte::Terminal>() else {
                return;
            };
            if let Some((text, tag)) = link_at(&terminal, x, y, url_tag, file_tag) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                workspace.terminal_window(&terminal).show_link_menu(
                    &terminal,
                    text,
                    tag == file_tag,
                    (x, y),
                );
            }
        });
        terminal.add_controller(menu_click);
    }

    /// The menu of a link in terminal output.
    fn show_link_menu(
        &self,
        terminal: &vte::Terminal,
        text: String,
        is_file_path: bool,
        (x, y): (f64, f64),
    ) {
        let path = linked_path(&text, is_file_path);
        // The same words as the menu GTK gives the links in the reader.
        let (open_label, copy_label) = match path {
            Some(_) => ("Open File", "Copy Path"),
            None => ("Open Link", "Copy Link Address"),
        };
        let menu = gio::Menu::new();
        menu.append(Some(open_label), Some("link.open"));
        menu.append_item(&menus::targeted_item(
            copy_label,
            "win.copy-text",
            path.as_deref().unwrap_or(&text),
        ));
        let popover = menus::context_menu(terminal, &menu, x, y);
        let open = gio::SimpleAction::new("open", None);
        let workspace = self.clone();
        let link_terminal = terminal.clone();
        open.connect_activate(move |_, _| {
            workspace.open_link(&link_terminal, &text, is_file_path, false);
        });
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&open);
        popover.insert_action_group("link", Some(&actions));
        popover.popup();
    }

    /// Opens a link from terminal output; files go to Emacs when `in_emacs` is set,
    /// otherwise to the file viewer.
    fn open_link(&self, terminal: &vte::Terminal, text: &str, is_file_path: bool, in_emacs: bool) {
        if is_file_path {
            self.open_terminal_file(terminal, text, in_emacs);
        } else if let Some(path) = text
            .starts_with("file://")
            .then(|| gio::File::for_uri(text).path())
            .flatten()
        {
            let session_id = self.session_id_for_terminal(terminal);
            if path.is_file() && in_emacs {
                self.open_file_in_emacs(path, None, None);
            } else if path.is_file() {
                self.open_file_from_session(session_id, path, None, None);
            } else {
                self.show_error(&format!("{} is not a file", path.display()));
            }
        } else if !is_web_link(text) {
            // Hyperlinks from terminal output can name any scheme, and a custom
            // scheme handler would start another program.
            self.show_error("Only http, https, and file links open from the terminal");
        } else {
            let workspace = self.clone();
            gtk::UriLauncher::new(text).launch(
                Some(&self.window),
                None::<&gio::Cancellable>,
                move |result| {
                    if let Err(error) = result {
                        workspace.show_error(&format!("Could not open link: {error}"));
                    }
                },
            );
        }
    }

    /// The window that shows the terminal's session.
    fn terminal_window(&self, terminal: &vte::Terminal) -> Workspace {
        self.session_id_for_terminal(terminal)
            .map_or_else(|| self.clone(), |id| self.session_window(&id))
    }

    fn session_id_for_terminal(&self, terminal: &vte::Terminal) -> Option<String> {
        self.sessions
            .borrow()
            .values()
            .find(|session| &session.terminal == terminal)
            .map(|session| session.record.id.clone())
    }

    /// Opens a path printed in the terminal in the file viewer or Emacs, resolved
    /// against the session's associated worktree before its terminal directories.
    fn open_terminal_file(&self, terminal: &vte::Terminal, text: &str, in_emacs: bool) {
        let Some(link) = crate::file_links::parse_link(text) else {
            return;
        };
        let session_id = self.session_id_for_terminal(terminal);
        let current_directory = terminal
            .current_directory_uri()
            .and_then(|uri| gio::File::for_uri(&uri).path());
        let mut bases = terminal_file_bases(
            current_directory,
            self.sessions
                .borrow()
                .values()
                .find(|session| &session.terminal == terminal)
                .map(|session| &session.record),
        );
        let home = glib::home_dir();
        self.run_slow(
            move || {
                // Agents usually print paths from the repository root.
                for base in bases.clone() {
                    if let Ok(root) = crate::emacs::resolve_worktree_root(&base)
                        && !bases.contains(&root)
                    {
                        bases.push(root);
                    }
                }
                let path = crate::file_links::resolve(&link.path, &bases, &home).ok_or_else(
                    || match bases.first() {
                        Some(base) => format!("{} is not in {}", link.path, base.display()),
                        None => format!("{} does not exist", link.path),
                    },
                )?;
                Ok((path, link.line, link.column))
            },
            move |workspace, result| match result {
                Ok((path, line, column)) if in_emacs => {
                    workspace.open_file_in_emacs(path, line, column);
                }
                Ok((path, line, column)) => {
                    workspace.open_file_from_session(session_id, path, line, column);
                }
                Err(error) => workspace.show_error(&format!("Could not open file: {error}")),
            },
        );
    }

    pub(super) fn open_file_in_emacs(&self, path: PathBuf, line: Option<u32>, column: Option<u32>) {
        self.run_slow(
            move || EmacsIntegration::from_environment().open_file(&path, line, column),
            |workspace, result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not open file: {error}"));
                }
            },
        );
    }

    /// Builds this window's row for a session.
    pub(super) fn build_session_row(
        &self,
        record: &SessionRecord,
        terminal: &vte::Terminal,
    ) -> SessionRow {
        let id = record.id.clone();
        let name = queue_ui::row_title(record);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&id);
        row.set_focus_on_click(false);
        focus_terminal_on_row_activation(&row, terminal);
        let repeat_click = gtk::GestureClick::new();
        repeat_click.set_button(1);
        let repeat_workspace = self.clone();
        let repeat_id = id.clone();
        repeat_click.connect_pressed(move |_, _, _, _| {
            if repeat_workspace.selected_session_id().as_deref() == Some(repeat_id.as_str())
                && repeat_workspace.stack.visible_child_name().as_deref() == Some("changes-diff")
            {
                repeat_workspace.activate_session(&repeat_id);
            }
        });
        row.add_controller(repeat_click);
        let rename_click = gtk::GestureClick::new();
        rename_click.set_button(gtk::gdk::BUTTON_PRIMARY);
        let rename_workspace = self.clone();
        let rename_id = id.clone();
        rename_click.connect_released(move |_, n_press, _, _| {
            if n_press != 2 {
                return;
            }
            // After the list's own handling of this release, which focuses the terminal.
            let workspace = rename_workspace.clone();
            let id = rename_id.clone();
            glib::idle_add_local_once(move || workspace.start_session_rename(&id));
        });
        row.add_controller(rename_click);
        // Tight spacing, so the trailing PR button, state dot and menu leave the title room.
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("session-row");
        let kind = provider_icons::session_icon(record.kind, &record.program);
        kind.set_valign(gtk::Align::Center);
        kind.set_margin_end(8);
        content.append(&kind);
        let mainline = gtk::Box::new(gtk::Orientation::Vertical, 2);
        mainline.set_hexpand(true);
        mainline.set_valign(gtk::Align::Center);
        let primary = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let label = gtk::Label::new(Some(&name));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.add_css_class("session-title");
        primary.append(&label);
        let pin_mark = gtk::Image::from_icon_name("view-pin-symbolic");
        pin_mark.set_pixel_size(12);
        pin_mark.set_margin_start(6);
        pin_mark.add_css_class("dim-label");
        pin_mark.set_tooltip_text(Some("Pinned to the side panel"));
        pin_mark.set_visible(false);
        primary.append(&pin_mark);
        // Keeps its width while the title gives way.
        let age_label = gtk::Label::new(None);
        age_label.set_hexpand(true);
        age_label.set_xalign(1.0);
        age_label.set_margin_start(6);
        age_label.add_css_class("caption");
        age_label.add_css_class("dim-label");
        age_label.add_css_class("numeric");
        age_label.set_tooltip_text(Some("How long it has waited"));
        age_label.set_visible(false);
        primary.append(&age_label);
        mainline.append(&primary);
        let caption_line = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let project_label = gtk::Label::new(None);
        project_label.add_css_class("caption");
        project_label.add_css_class("dim-label");
        project_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        project_label.set_visible(false);
        caption_line.append(&project_label);
        let worktree_label = gtk::Label::new(None);
        worktree_label.set_xalign(0.0);
        worktree_label.add_css_class("caption");
        worktree_label.add_css_class("dim-label");
        show_worktree_caption(&worktree_label, record);
        caption_line.append(&worktree_label);
        mainline.append(&caption_line);
        let started_label = gtk::Label::new(None);
        started_label.set_xalign(0.0);
        started_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        started_label.add_css_class("caption");
        started_label.add_css_class("dim-label");
        started_label.set_visible(false);
        mainline.append(&started_label);
        let wait_label = gtk::Label::new(None);
        wait_label.set_xalign(0.0);
        wait_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        wait_label.add_css_class("caption");
        wait_label.add_css_class("dim-label");
        wait_label.set_visible(false);
        mainline.append(&wait_label);
        content.append(&mainline);
        // The caption carries the PR's author and subject; the number is in the tooltip.
        let pr_label = gtk::Label::new(Some("PR"));
        let pr_contents = gtk::Overlay::new();
        pr_contents.set_child(Some(&pr_label));
        let pr_attention_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        pr_attention_dot.add_css_class("attention-dot");
        pr_attention_dot.set_halign(gtk::Align::End);
        pr_attention_dot.set_valign(gtk::Align::Start);
        pr_attention_dot.set_visible(false);
        pr_contents.add_overlay(&pr_attention_dot);
        // An overlay, so that the button and its letters stay put when it appears.
        let pr_approved_mark = gtk::Image::from_icon_name("object-select-symbolic");
        pr_approved_mark.set_pixel_size(10);
        pr_approved_mark.add_css_class("pr-approved");
        pr_approved_mark.set_halign(gtk::Align::Start);
        pr_approved_mark.set_valign(gtk::Align::Center);
        pr_approved_mark.set_visible(false);
        pr_contents.add_overlay(&pr_approved_mark);
        let pr_merged_mark = provider_icons::pr_merged_mark();
        pr_merged_mark.add_css_class("pr-merged-mark");
        pr_merged_mark.set_halign(gtk::Align::Start);
        pr_merged_mark.set_valign(gtk::Align::Center);
        pr_merged_mark.set_visible(false);
        pr_contents.add_overlay(&pr_merged_mark);
        let pr_button = gtk::Button::builder().child(&pr_contents).build();
        pr_button.add_css_class("flat");
        pr_button.add_css_class("accent");
        pr_button.add_css_class("caption");
        pr_button.add_css_class("session-pr");
        pr_button.set_valign(gtk::Align::Center);
        pr_button.set_visible(false);
        let pr_workspace = self.clone();
        let pr_id = id.clone();
        pr_button.connect_clicked(move |_| pr_workspace.open_session_pr(&pr_id));
        content.append(&pr_button);
        // Shows on the hovered or selected row, like the close button next to it.
        let park_button = gtk::Button::builder().valign(gtk::Align::Center).build();
        park_button.add_css_class("flat");
        park_button.add_css_class("session-park");
        let park_workspace = self.clone();
        let park_id = id.clone();
        park_button.connect_clicked(move |_| park_workspace.toggle_park(&park_id));
        content.append(&park_button);
        // Closes like the menu item; the style shows it on the hovered or selected row.
        // Before the state, so no gap opens next to the state while it is hidden.
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Close session")
            .build();
        close.add_css_class("flat");
        close.add_css_class("session-close");
        let close_workspace = self.clone();
        let close_id = id.clone();
        close.connect_clicked(move |_| close_workspace.close_session(&close_id));
        content.append(&close);
        let state_label = gtk::Label::new(None);
        state_label.add_css_class("session-state");
        state_label.set_valign(gtk::Align::Center);
        content.append(&state_label);

        // Rename, launch-here and close live in one menu, from the overflow button or a right-click.
        let menu = gio::Menu::new();
        let edit_section = gio::Menu::new();
        edit_section.append_item(&menus::targeted_item("Rename…", "win.session-rename", &id));
        if record.worktree_path.is_some() || record.cwd.is_some() {
            edit_section.append_item(&menus::targeted_item(
                "Change Worktree…",
                "win.session-worktree",
                &id,
            ));
        }
        if matches!(record.kind, SessionKind::Claude | SessionKind::Codex) {
            edit_section.append_item(&menus::targeted_item(
                "Resume Conversation",
                "win.session-resume",
                &id,
            ));
            edit_section.append_item(&menus::targeted_item(
                "Fork Conversation",
                "win.session-fork",
                &id,
            ));
            edit_section.append_item(&menus::targeted_item(
                "Restart Agent",
                "win.session-restart",
                &id,
            ));
        }
        if record.project_root.is_some() {
            edit_section.append_item(&menus::targeted_item(
                "Launch in This Worktree…",
                "win.session-launch-here",
                &id,
            ));
            edit_section.append_item(&menus::targeted_item(
                "Open Pull Request",
                "win.session-open-pr",
                &id,
            ));
        }
        if status_ui::is_agent(record.kind) {
            edit_section.append_item(&menus::targeted_item(
                "Share Clipboard as File…",
                "win.session-share-clipboard",
                &id,
            ));
        }
        menu.append_section(None, &edit_section);
        let pin_menu = gio::Menu::new();
        pin_menu.append_item(&pinned_ui::pin_menu_item(&id, false));
        menu.append_section(None, &pin_menu);
        let park_menu = gio::Menu::new();
        menu.append_section(None, &park_menu);
        let focus_section = gio::Menu::new();
        focus_section.append_item(&focus_ui::unfocus_menu_item(&id));
        menu.append_section(None, &focus_section);
        let close_section = gio::Menu::new();
        close_section.append_item(&menus::targeted_item(
            "Close Session",
            "win.session-close",
            &id,
        ));
        menu.append_section(None, &close_section);
        let actions = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text("Session actions")
            .build();
        actions.add_css_class("flat");
        actions.add_css_class("session-actions");
        content.append(&actions);
        row.set_child(Some(&content));
        menus::open_menu_on_right_click(&row, &actions);
        self.enable_session_drag(&row, &id);
        let session_row = SessionRow {
            row,
            label,
            pin_mark,
            pin_menu,
            worktree_label,
            project_label,
            caption_line,
            started_label,
            age_label,
            wait_label,
            state_label,
            park_button,
            park_menu,
            pr_button,
            pr_attention_dot,
            pr_approved_mark,
            pr_merged_mark,
        };
        queue_ui::show_park_controls(&session_row, record);
        session_row
    }

    /// Rows drag their session id; dropping on another row moves the session
    /// there, into that row's project if it can join it.
    pub(super) fn enable_session_drag(&self, row: &gtk::ListBoxRow, id: &str) {
        let source = gtk::DragSource::new();
        source.set_actions(gtk::gdk::DragAction::MOVE);
        let drag_id = id.to_owned();
        source.connect_prepare(move |_, _, _| {
            Some(gtk::gdk::ContentProvider::for_value(&drag_id.to_value()))
        });
        let icon_row = row.clone();
        source.connect_drag_begin(move |source, _| {
            let icon = gtk::WidgetPaintable::new(Some(&icon_row));
            source.set_icon(Some(&icon), 0, 0);
        });
        row.add_controller(source);

        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        // Read the id on enter so motion can already refuse rows it cannot land on.
        target.set_preload(true);
        let motion_workspace = self.clone();
        let motion_id = id.to_owned();
        target.connect_motion(move |target, _, y| {
            let Some(row) = target.widget().and_downcast::<gtk::ListBoxRow>() else {
                return gtk::gdk::DragAction::empty();
            };
            let dragged = target.value().and_then(|value| value.get::<String>().ok());
            // The queue keeps its own order: a drop there moves the session into this row's group.
            if motion_workspace.queue.is_queue.get() {
                let allowed = dragged.is_some_and(|dragged| {
                    motion_workspace
                        .queue_group_of(&motion_id)
                        .is_some_and(|group| {
                            motion_workspace.can_move_to_queue_group(&dragged, group)
                        })
                });
                clear_drop_marks(&row);
                if !allowed {
                    return gtk::gdk::DragAction::empty();
                }
                row.add_css_class("drop-into");
                return gtk::gdk::DragAction::MOVE;
            }
            let allowed = dragged
                .is_some_and(|dragged| motion_workspace.can_move_session(&dragged, &motion_id));
            if !allowed {
                clear_drop_marks(&row);
                return gtk::gdk::DragAction::empty();
            }
            let before = drop_before(&row, y);
            row.remove_css_class(if before { "drop-below" } else { "drop-above" });
            row.add_css_class(if before { "drop-above" } else { "drop-below" });
            gtk::gdk::DragAction::MOVE
        });
        target.connect_leave(|target| {
            if let Some(row) = target.widget().and_downcast::<gtk::ListBoxRow>() {
                clear_drop_marks(&row);
            }
        });
        let drop_workspace = self.clone();
        let drop_id = id.to_owned();
        target.connect_drop(move |target, value, x, y| {
            let Some(row) = target.widget().and_downcast::<gtk::ListBoxRow>() else {
                return false;
            };
            clear_drop_marks(&row);
            let Ok(dragged) = value.get::<String>() else {
                return false;
            };
            if drop_workspace.queue.is_queue.get() {
                let Some(group) = drop_workspace
                    .queue_group_of(&drop_id)
                    .filter(|group| drop_workspace.can_move_to_queue_group(&dragged, *group))
                else {
                    return false;
                };
                drop_workspace.drop_in_queue_group(dragged, group, &row, (x, y));
                return true;
            }
            drop_workspace.move_session(&dragged, &drop_id, drop_before(&row, y))
        });
        row.add_controller(target);
    }

    pub(super) fn attach(
        &self,
        record: SessionRecord,
        control: Option<UnixStream>,
        attachment: Option<Attachment>,
        select: bool,
    ) -> Result<(), Box<dyn Error>> {
        let id = record.id.clone();
        if self.sessions.borrow().contains_key(&id) {
            return Ok(());
        }
        let project_root = record.project_root.clone();
        let terminal = vte::Terminal::new();
        terminal.set_hexpand(true);
        terminal.set_vexpand(true);
        terminal.set_scrollback_lines(50_000);
        terminal.set_scroll_on_keystroke(true);
        self.apply_current_terminal_appearance(&terminal);
        self.enable_terminal_links(&terminal);
        configure_terminal_scroll(&terminal, &record);
        self.install_terminal_shortcuts(&terminal);
        // Capture, because VTE takes keys itself even without a child.
        let resume_keys = gtk::EventControllerKey::new();
        resume_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let resume_workspace = self.clone();
        let resume_id = id.clone();
        resume_keys.connect_key_pressed(move |_, key, _, modifiers| {
            let resumable = resume_workspace
                .sessions
                .borrow()
                .get(&resume_id)
                .is_some_and(|session| is_resumable(&session.record));
            if resumable
                && matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter)
                && !modifiers.intersects(gtk::accelerator_get_default_mod_mask())
            {
                resume_workspace
                    .session_window(&resume_id)
                    .resume_exited_session(&resume_id);
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        terminal.add_controller(resume_keys);
        let pty = if let Some(attachment) = attachment {
            terminal.feed(&attachment.replay);
            let pty = vte::Pty::foreign_sync(attachment.pty, None::<&gio::Cancellable>)?;
            terminal.set_pty(Some(&pty));
            Some(pty)
        } else {
            terminal.feed(exited_message(&record).as_bytes());
            None
        };
        let eof_workspace = self.clone();
        let eof_id = id.clone();
        terminal.connect_eof(move |_| {
            let record = {
                let mut sessions = eof_workspace.sessions.borrow_mut();
                sessions.get_mut(&eof_id).map(|session| {
                    session.record.state = SessionState::Exited;
                    session.record.state_changed_at = now_millis();
                    for row in session.all_rows() {
                        row.label.set_text(&queue_ui::row_title(&session.record));
                    }
                    session.control.take();
                    session.record.clone()
                })
            };
            eof_workspace.apply_session_state(&eof_id);
            eof_workspace.refresh_comment_sessions();
            eof_workspace.refresh_queue();
            if let Some(record) = record
                && !eof_workspace.closing_sessions.borrow().contains(&eof_id)
            {
                if is_resumable(&record)
                    && let Some(session) = eof_workspace.sessions.borrow().get(&eof_id)
                {
                    session
                        .terminal
                        .feed(format!("\r\n{}", exited_message(&record)).as_bytes());
                }
                eof_workspace.persist_record(record);
            }
        });
        let input_tracker = Rc::new(RefCell::new(InputTracker::default()));
        let tracker = input_tracker.clone();
        let input_workspace = self.clone();
        let input_id = id.clone();
        terminal.connect_commit(move |_, text, _| {
            let submitted = tracker.borrow_mut().push(text);
            if let Some(input) = submitted {
                let sender = input_workspace
                    .sessions
                    .borrow()
                    .get(&input_id)
                    .map_or(PromptSender::User, |session| session.prompt_watch.sender());
                input_workspace.record_typed_input(&input_id, input, sender);
                input_workspace.advance_after_input(&input_id);
            }
        });

        let terminal_page = terminal_page(&terminal);
        let reader = (record.kind == SessionKind::Claude).then(|| {
            let base_dir = record.worktree_path.clone().or_else(|| record.cwd.clone());
            self.build_reader(&id, &terminal, &terminal_page, base_dir)
        });
        let content = reader
            .as_ref()
            .map_or(terminal_page, |reader| reader.page().clone().upcast());
        let (page, comment_box) =
            self.page_with_comments(&content, &terminal, reader.as_ref(), &id);
        page.set_vexpand(true);
        let ask_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let with_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        with_slot.append(&page);
        with_slot.append(&ask_slot);
        let page = with_slot.upcast::<gtk::Widget>();
        let (page, suggestions) =
            if crate::providers::AgentProvider::from_kind(record.kind).is_some() {
                let (page, suggestions) = self.page_with_suggestions(&page, reader.as_ref(), &id);
                (page, Some(suggestions))
            } else {
                (page, None)
            };
        if let Some(suggestions) = suggestions.clone() {
            let tracker = input_tracker.clone();
            // After the handler above, which has the tracker read the text.
            terminal.connect_commit(move |_, text, _| {
                // Focus changes, mouse reports and answers to queries also pass here.
                let typed = !text.starts_with('\u{1b}') || text.starts_with("\u{1b}[200~");
                if typed {
                    suggestions.set_typed_in_terminal(tracker.borrow().has_draft());
                }
            });
        }
        self.stack.add_named(&page, Some(&id));

        let rows = self
            .windows
            .borrow()
            .iter()
            .map(|window| {
                (
                    window.window_id,
                    window.build_session_row(&record, &terminal),
                )
            })
            .collect();

        self.sessions.borrow_mut().insert(
            id.clone(),
            SessionView {
                record,
                terminal,
                page,
                comment_box,
                rows,
                last_prompt: None,
                input_tracker,
                prompt_log: prompt_log_ui::PromptLogFollower::default(),
                hook_signal: None,
                tracker: ScreenTracker::new(Instant::now()),
                queue_place: Cell::default(),
                prompt_watch: turn_end_ui::PromptWatch::default(),
                is_done: Cell::default(),
                pending_agent_name: None,
                title_for_prompt: None,
                _pty: pty,
                control,
                reader,
                suggestions,
                ask_slot,
            },
        );
        self.attach_workspace_session(&id);
        self.apply_session_state(&id);
        self.refresh_session_pr_button(&id);
        self.remember_project(project_root.as_deref());
        self.rebuild_sidebar();
        if select && let Some(row) = self.session_row(&id) {
            self.list.select_row(Some(&row.row));
        }
        Ok(())
    }
}

/// Shows the worktree name, or the cwd name for sessions outside a checkout.
pub(super) fn show_worktree_caption(label: &gtk::Label, record: &SessionRecord) {
    let Some(worktree) = record.worktree_path.as_ref().or(record.cwd.as_ref()) else {
        label.set_visible(false);
        return;
    };
    let name = worktree
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| worktree.to_string_lossy().into_owned());
    label.set_text(&name);
    label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    label.set_tooltip_text(Some(&worktree.to_string_lossy()));
    label.set_visible(true);
}

pub(super) fn is_web_link(uri: &str) -> bool {
    glib::Uri::peek_scheme(uri).is_some_and(|scheme| scheme == "http" || scheme == "https")
}

pub(super) fn terminal_file_bases(
    current_directory: Option<PathBuf>,
    record: Option<&SessionRecord>,
) -> Vec<PathBuf> {
    // Re-associating a session changes its worktree without changing the running
    // program's directory, so that worktree must take precedence over OSC 7/cwd.
    let mut bases = Vec::new();
    for base in [
        record.and_then(|record| record.worktree_path.clone()),
        current_directory,
        record.and_then(|record| record.cwd.clone()),
    ]
    .into_iter()
    .flatten()
    {
        if !bases.contains(&base) {
            bases.push(base);
        }
    }
    bases
}

/// The path that a link to a file names, with its line and column when it has
/// them. None for a link to anything else.
fn linked_path(text: &str, is_file_path: bool) -> Option<String> {
    if is_file_path {
        let link = crate::file_links::parse_link(text)?;
        return Some(reader_ui::path_href(&link.path, link.line, link.column));
    }
    let path = text
        .starts_with("file://")
        .then(|| gio::File::for_uri(text).path())??;
    Some(path.to_string_lossy().into_owned())
}

/// The hyperlink or matched link text under a point, with the tag of the pattern that matched.
fn link_at(
    terminal: &vte::Terminal,
    x: f64,
    y: f64,
    url_tag: i32,
    file_tag: i32,
) -> Option<(String, i32)> {
    if let Some(uri) = terminal.check_hyperlink_at(x, y) {
        return Some((uri.to_string(), url_tag));
    }
    match terminal.check_match_at(x, y) {
        (Some(text), tag) if tag == url_tag || tag == file_tag => Some((text.to_string(), tag)),
        _ => None,
    }
}

/// Raw events carry surface coordinates; this gives them in the widget's own.
pub(super) fn widget_position(
    widget: &impl IsA<gtk::Widget>,
    event: &gtk::gdk::Event,
) -> Option<(f64, f64)> {
    let (x, y) = event.position()?;
    let native = widget.native()?;
    let (offset_x, offset_y) = native.surface_transform();
    let point = native.upcast_ref::<gtk::Widget>().compute_point(
        widget,
        &gtk::graphene::Point::new((x - offset_x) as f32, (y - offset_y) as f32),
    )?;
    Some((f64::from(point.x()), f64::from(point.y())))
}

/// Pointer travel beyond this turns a click into a selection drag.
const CLICK_SLOP: f64 = 4.0;

pub(super) fn is_click(press: (f64, f64), release: (f64, f64)) -> bool {
    (press.0 - release.0).hypot(press.1 - release.1) <= CLICK_SLOP
}

fn terminal_page(terminal: &vte::Terminal) -> gtk::Widget {
    // VTE and GtkScrolledWindow have incompatible scrolling. Let VTE own its
    // buffer and share its adjustment with a sibling scrollbar instead.
    let page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    let adjustment = terminal.vadjustment().expect("terminal adjustment");
    let scrollbar = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&adjustment));
    scrollbar.set_visible(adjustment.upper() - adjustment.lower() > adjustment.page_size());
    let weak_scrollbar = scrollbar.downgrade();
    adjustment.connect_changed(move |adjustment| {
        if let Some(scrollbar) = weak_scrollbar.upgrade() {
            scrollbar.set_visible(adjustment.upper() - adjustment.lower() > adjustment.page_size());
        }
    });
    page.append(terminal);
    page.append(&scrollbar);
    page.upcast()
}

fn configure_terminal_scroll(terminal: &vte::Terminal, record: &SessionRecord) {
    // VTE's GTK 4 controller treats surface pixels as wheel clicks. Normalize
    // its fallback path too, for shells and TUIs other than Claude and Codex.
    let controllers = terminal.observe_controllers();
    for index in 0..controllers.n_items() {
        if let Some(scroll) = controllers
            .item(index)
            .and_downcast::<gtk::EventControllerScroll>()
        {
            scroll.set_flags(scroll.flags() | gtk::EventControllerScrollFlags::DISCRETE);
        }
    }
    route_wheel_to_fullscreen_app(terminal, runs_sgr_tui(record));
}

fn runs_sgr_tui(record: &SessionRecord) -> bool {
    matches!(record.kind, SessionKind::Claude | SessionKind::Codex)
        || record
            .program
            .file_name()
            .is_some_and(|name| name == "claude" || name == "codex")
}

/// A reattached terminal starts without the alternate screen and mouse reporting
/// a fullscreen Claude set up. Its frames then scroll into VTE's scrollback, and
/// the wheel scrolls those stale frames instead of Claude. Claude re-sends that
/// setup and redraws when it resumes, so ask it to.
fn resume_claude(record: &SessionRecord, attachment: Option<&Attachment>) {
    let runs_claude = record.kind == SessionKind::Claude
        || record
            .program
            .file_name()
            .is_some_and(|name| name == "claude");
    let Some(attachment) = attachment.filter(|_| runs_claude) else {
        return;
    };
    // forkpty makes the agent its session's leader, so it leads the foreground group.
    if let Ok(agent) = nix::unistd::tcgetpgrp(&attachment.pty) {
        let _ = nix::sys::signal::kill(agent, nix::sys::signal::Signal::SIGCONT);
    }
}

/// Send normalized SGR wheel events to agent TUIs even after reattachment loses
/// their mouse-reporting setup. Ordinary scrollback follows touchpad pixels.
fn route_wheel_to_fullscreen_app(terminal: &vte::Terminal, sgr_tui: bool) {
    // Wayland scroll events have no position; retain terminal-relative motion
    // coordinates so Codex can target the transcript beneath the pointer.
    let position = Rc::new(Cell::new((0.0_f64, 0.0_f64)));
    let motion = gtk::EventControllerMotion::new();
    let enter_position = position.clone();
    motion.connect_enter(move |_, x, y| enter_position.set((x, y)));
    let motion_position = position.clone();
    motion.connect_motion(move |_, x, y| motion_position.set((x, y)));
    terminal.add_controller(motion);
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    let pending = Rc::new(Cell::new(0.0_f64));
    let begin_pending = pending.clone();
    scroll.connect_scroll_begin(move |_| begin_pending.set(0.0));
    let end_pending = pending.clone();
    scroll.connect_scroll_end(move |_| end_pending.set(0.0));
    scroll.connect_scroll(move |controller, _, dy| {
        let Some(terminal) = controller.widget().and_downcast::<vte::Terminal>() else {
            return glib::Propagation::Proceed;
        };
        let zooming = controller
            .current_event_state()
            .contains(gtk::gdk::ModifierType::CONTROL_MASK);
        if zooming {
            pending.set(0.0);
            return glib::Propagation::Proceed;
        }
        if has_scrollback(&terminal) {
            pending.set(0.0);
            if controller.unit() == gtk::gdk::ScrollUnit::Surface {
                let adjustment = terminal.vadjustment().expect("terminal adjustment");
                let next = adjustment.value() + dy / terminal.char_height().max(1) as f64;
                adjustment.set_value(next.clamp(
                    adjustment.lower(),
                    (adjustment.upper() - adjustment.page_size()).max(adjustment.lower()),
                ));
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if !sgr_tui {
            pending.set(0.0);
            return glib::Propagation::Proceed;
        }
        let events = wheel_events(&pending, dy, controller.unit(), terminal.char_height());
        let count = events.abs() as usize;
        if count > 0 {
            let (x, y) = position.get();
            let column = ((x / terminal.char_width().max(1) as f64) as libc::c_long + 1)
                .clamp(1, terminal.column_count().max(1));
            let row = ((y / terminal.char_height().max(1) as f64) as libc::c_long + 1)
                .clamp(1, terminal.row_count().max(1));
            let modifiers = controller.current_event_state();
            let button = if events < 0.0 { 64 } else { 65 }
                + if modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK) {
                    4
                } else {
                    0
                }
                + if modifiers.contains(gtk::gdk::ModifierType::ALT_MASK) {
                    8
                } else {
                    0
                };
            let sequence = format!("\x1b[<{button};{column};{row}M");
            terminal.feed_child(sequence.repeat(count).as_bytes());
        }
        glib::Propagation::Stop
    });
    terminal.add_controller(scroll);
}

fn wheel_events(
    pending: &Cell<f64>,
    dy: f64,
    unit: gtk::gdk::ScrollUnit,
    line_height: libc::c_long,
) -> f64 {
    // Wheel deltas count clicks; touchpad deltas count logical pixels.
    // Agent TUIs apply their own scroll step to each event, so send each only once.
    let delta = match unit {
        gtk::gdk::ScrollUnit::Surface => {
            dy / (line_height.max(1) as f64 * TOUCHPAD_LINE_HEIGHTS_PER_EVENT)
        }
        _ => dy,
    };
    // Preserve sub-line movement instead of dropping small touchpad deltas.
    let total = pending.get() + delta;
    let events = total.trunc();
    pending.set(total - events);
    events
}

/// Where a new session goes and whether it takes the selection. A relaunch
/// keeps the row it replaces; a review stays out of the way.
#[derive(Debug, Clone)]
pub(super) struct Placement {
    /// `None` appends the row after the last one.
    pub(super) position: Option<i64>,
    /// Takes the selection and the keyboard, in its panel when it is pinned.
    pub(super) select: bool,
    /// Takes over the right sidebar's panel from the pinned session it replaces.
    pub(super) pin: bool,
    /// Replaces a session that focus mode hides, so it stays out of the focus set.
    pub(super) hidden: bool,
    /// No window started it, so it shows in the window whose focus holds its
    /// project, when one does.
    pub(super) unattended: bool,
    /// The session that started the one this replaces, which a relaunch keeps.
    pub(super) started_by: Option<String>,
    /// The session this one replaces, whose id the sessions it started still name.
    pub(super) replaces: Option<String>,
    /// The one it replaces was marked always on.
    pub(super) always_on: bool,
    /// Who named the one it replaces, or that agtk made up the name it gets.
    pub(super) name_origin: NameOrigin,
    /// Whose move the one this replaces was: a relaunch in itself changes nothing there.
    pub(super) turn: turn_end_ui::KeptTurn,
}

impl Placement {
    /// A new last row that leaves the selected session alone, unless nothing is selected.
    pub(super) const fn in_background() -> Self {
        Self {
            position: None,
            select: false,
            pin: false,
            hidden: false,
            unattended: false,
            started_by: None,
            replaces: None,
            always_on: false,
            name_origin: NameOrigin::GIVEN,
            turn: turn_end_ui::KeptTurn::NONE,
        }
    }

    /// A background launch that agtk starts on its own, such as an automatic PR review.
    pub(super) const fn unattended() -> Self {
        Self {
            position: None,
            select: false,
            pin: false,
            hidden: false,
            unattended: true,
            started_by: None,
            replaces: None,
            always_on: false,
            name_origin: NameOrigin::GIVEN,
            turn: turn_end_ui::KeptTurn::NONE,
        }
    }
}

/// An exited agent whose conversation agtk knows can start again in its row.
pub(super) fn is_resumable(record: &SessionRecord) -> bool {
    record.state == SessionState::Exited
        && matches!(record.kind, SessionKind::Claude | SessionKind::Codex)
        && record.conversation_id.is_some()
}

fn exited_message(record: &SessionRecord) -> String {
    let resumable = SessionRecord {
        state: SessionState::Exited,
        ..record.clone()
    };
    if record.is_parked() {
        "This session is parked. Press Enter to resume the conversation, or close the row to dismiss it.\r\n".to_owned()
    } else if is_resumable(&resumable) {
        "This session has exited. Press Enter to resume the conversation, or close the row to dismiss it.\r\n".to_owned()
    } else {
        "This session has exited. Close its row to dismiss it.\r\n".to_owned()
    }
}

// Unscoped hosts share the app's cgroup, so its memory figures include the agents.
fn warn_unscoped_session(id: &str, reason: &dyn std::fmt::Display) {
    eprintln!(
        "agtk: systemd-run failed for session {id} ({reason}); launching it inside the app's cgroup"
    );
}

/// A fullscreen redraw has no scrollback, including after reattachment loses
/// the original alternate-screen setup.
fn has_scrollback(terminal: &vte::Terminal) -> bool {
    terminal.vadjustment().is_some_and(|adjustment| {
        (adjustment.upper() - adjustment.lower()) as libc::c_long > terminal.row_count()
    })
}

fn connect_session(socket: &Path) -> io::Result<(UnixStream, Attachment)> {
    let control = UnixStream::connect(socket)?;
    control.set_read_timeout(Some(Duration::from_millis(300)))?;
    control.set_write_timeout(Some(Duration::from_millis(300)))?;
    let attachment = receive_attachment(&control)?;
    Ok((control, attachment))
}

fn backfill_restored_session_context(
    record: &mut SessionRecord,
    known_project_roots: &[PathBuf],
    manager: &crate::worktrees::WorktreeManager,
) {
    if record.conversation_id.is_none()
        || !matches!(record.kind, SessionKind::Codex | SessionKind::Claude)
        || (record.project_root.is_some() && record.worktree_path.is_some())
    {
        return;
    }
    let Some(cwd) = record.cwd.as_deref() else {
        return;
    };
    let location = manager.resolve_session_location(cwd, known_project_roots);
    record.cwd = Some(location.cwd);
    if record.project_root.is_none() {
        record.project_root = Some(location.project_root);
    }
    if record.worktree_path.is_none() {
        record.worktree_path = location.worktree_path;
    }
}

/// The top half of a row drops before it, the bottom half after it.
fn drop_before(row: &gtk::ListBoxRow, y: f64) -> bool {
    y < f64::from(row.height()) / 2.0
}

fn clear_drop_marks(row: &gtk::ListBoxRow) {
    row.remove_css_class("drop-above");
    row.remove_css_class("drop-below");
    row.remove_css_class("drop-into");
}

fn focus_terminal_on_row_activation(row: &gtk::ListBoxRow, terminal: &vte::Terminal) {
    let terminal = terminal.clone();
    row.connect_activate(move |_| {
        super::reader_ui::focus_session_input(&terminal);
    });
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
    fn real_touchpad_input_scrolls_history_and_reattached_agent_tuis() {
        use glib::variant::ToVariant;
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
        use std::io::{ErrorKind, Read};
        use vte::prelude::*;

        let display = std::env::var("AGTK_TEST_DISPLAY").expect("private display required");
        let test_bus = std::env::var("AGTK_TEST_BUS").expect("private session bus required");
        assert!(display.contains("agtk-scroll-"));
        assert_eq!(std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(), test_bus);
        // SAFETY: run this GTK test alone with --test-threads=1.
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", display);
            std::env::set_var("GDK_BACKEND", "wayland");
        }
        gtk::init().unwrap();
        let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
        let destination = "org.gnome.Mutter.RemoteDesktop";
        let session = bus
            .call_sync(
                Some(destination),
                "/org/gnome/Mutter/RemoteDesktop",
                destination,
                "CreateSession",
                None,
                None,
                gio::DBusCallFlags::NONE,
                5000,
                None::<&gio::Cancellable>,
            )
            .unwrap();
        let session_path = session.child_value(0).str().unwrap().to_owned();
        let call = |method: &str, parameters: Option<glib::Variant>| {
            bus.call_sync(
                Some(destination),
                &session_path,
                "org.gnome.Mutter.RemoteDesktop.Session",
                method,
                parameters.as_ref(),
                None,
                gio::DBusCallFlags::NONE,
                5000,
                None::<&gio::Cancellable>,
            )
            .unwrap();
        };
        call("Start", None);
        let pump = |milliseconds| {
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(milliseconds);
            while std::time::Instant::now() < deadline {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let scroll = |dy| {
            call("NotifyPointerAxis", Some((0.0_f64, dy, 4_u32).to_variant()));
            pump(100);
            call(
                "NotifyPointerAxis",
                Some((0.0_f64, 0.0_f64, 5_u32).to_variant()),
            );
            pump(100);
        };
        let window = gtk::Window::new();
        window.set_decorated(false);
        window.set_default_size(1000, 700);
        window.present();
        pump(300);
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        pump(100);
        call(
            "NotifyPointerMotionRelative",
            Some((300.0_f64, 200.0_f64).to_variant()),
        );
        pump(100);

        for kind in [SessionKind::Codex, SessionKind::Claude] {
            let terminal = vte::Terminal::new();
            terminal.set_hexpand(true);
            terminal.set_vexpand(true);
            terminal.set_scrollback_lines(50_000);
            let record = SessionRecord {
                kind,
                ..SessionRecord::discovered("scroll-test", "/unused".into())
            };
            super::configure_terminal_scroll(&terminal, &record);
            let descriptors = nix::pty::openpty(None, None).unwrap();
            let mut termios = tcgetattr(&descriptors.slave).unwrap();
            cfmakeraw(&mut termios);
            tcsetattr(&descriptors.slave, SetArg::TCSANOW, &termios).unwrap();
            fcntl(&descriptors.slave, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
            let mut slave = std::fs::File::from(descriptors.slave);
            let pty =
                vte::Pty::foreign_sync(descriptors.master, None::<&gio::Cancellable>).unwrap();
            terminal.set_pty(Some(&pty));
            let read_input = |slave: &mut std::fs::File| {
                let mut input = Vec::new();
                let mut buffer = [0_u8; 4096];
                loop {
                    match slave.read(&mut buffer) {
                        Ok(0) => panic!("PTY closed before the test finished"),
                        Ok(count) => input.extend_from_slice(&buffer[..count]),
                        Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                        result => panic!("unexpected PTY result: {result:?}"),
                    }
                }
                String::from_utf8(input).unwrap()
            };
            window.set_child(Some(&super::terminal_page(&terminal)));
            terminal.feed("line\r\n".repeat(150).as_bytes());
            pump(200);
            let adjustment = terminal.vadjustment().unwrap();
            let before = adjustment.value();
            let height = terminal.char_height() as f64;
            scroll(-height);
            assert!(read_input(&mut slave).is_empty());
            assert!(
                (before - adjustment.value() - 1.0).abs() < 0.01,
                "{kind:?}: one line of pixels must scroll one line, got {}",
                before - adjustment.value()
            );

            // A reattached TUI redraws without re-sending mouse or alternate-screen setup.
            terminal.reset(true, true);
            terminal.feed(b"\x1b[2J\x1b[Hreattached agent");
            pump(100);
            assert!(!super::has_scrollback(&terminal));
            read_input(&mut slave);
            scroll(-height * 2.0);
            let input = read_input(&mut slave);
            assert_eq!(
                input.matches("\x1b[<64;").count(),
                1,
                "{kind:?}: one normalized wheel event must reach a reattached TUI: {input:?}"
            );
            assert!(
                !input.contains("\x1b[<64;1;1M"),
                "wheel events must retain pointer coordinates"
            );

            // A fresh TUI enables these modes, but must receive the same normalized input.
            terminal.feed(b"\x1b[?1049h\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[?1007l");
            pump(100);
            call(
                "NotifyPointerMotionRelative",
                Some((100.0_f64, 100.0_f64).to_variant()),
            );
            pump(100);
            read_input(&mut slave);
            scroll(-height * 2.0);
            let input = read_input(&mut slave);
            assert_eq!(
                input.matches("\x1b[<64;").count(),
                1,
                "{kind:?}: fresh TUI must not amplify touchpad pixels: {input:?}"
            );
            let wheel_position = |input: &str| {
                input
                    .split("\x1b[<64;")
                    .nth(1)
                    .unwrap()
                    .split('M')
                    .next()
                    .unwrap()
                    .to_owned()
            };
            let before_motion = wheel_position(&input);
            call(
                "NotifyPointerMotionRelative",
                Some((100.0_f64, 100.0_f64).to_variant()),
            );
            pump(100);
            read_input(&mut slave);
            scroll(-height * 2.0);
            let input = read_input(&mut slave);
            assert_ne!(
                wheel_position(&input),
                before_motion,
                "{kind:?}: fullscreen wheel events must follow pointer motion: {input:?}"
            );
            window.set_child(None::<&gtk::Widget>);
        }
        call("Stop", None);
        window.close();
    }

    #[test]
    #[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
    fn fullscreen_wheel_input_is_forwarded_once() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};
        use vte::prelude::*;

        let display = std::env::var("AGTK_TEST_DISPLAY").expect("private display required");
        assert!(std::path::Path::new(&display).is_absolute());
        // SAFETY: run this GTK test by itself with --test-threads=1.
        unsafe {
            std::env::set_var("WAYLAND_DISPLAY", display);
            std::env::set_var("GDK_BACKEND", "wayland");
        }
        gtk::init().unwrap();
        let terminal = vte::Terminal::new();
        let window = gtk::Window::new();
        window.set_default_size(800, 480);
        window.set_child(Some(&terminal));
        window.present();
        let pump_until = |condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !condition() {
                assert!(Instant::now() < deadline, "timed out waiting for VTE");
                glib::MainContext::default().iteration(false);
            }
        };
        terminal.feed("line\r\n".repeat(100).as_bytes());
        pump_until(&|| super::has_scrollback(&terminal));
        super::route_wheel_to_fullscreen_app(&terminal, true);
        let controllers = terminal.observe_controllers();
        let controller = (0..controllers.n_items())
            .filter_map(|index| controllers.item(index))
            .filter_map(|object| object.downcast::<gtk::EventControllerScroll>().ok())
            .find(|controller| controller.propagation_phase() == gtk::PropagationPhase::Capture)
            .expect("Claude scroll controller");
        let input = Rc::new(RefCell::new(String::new()));
        let sent = input.clone();
        terminal.connect_commit(move |_, text, _| sent.borrow_mut().push_str(text));
        let emit = |dy: f64| controller.emit_by_name::<bool>("scroll", &[&0.0_f64, &dy]);

        assert!(!emit(1.0), "normal scrollback belongs to VTE");
        assert!(input.borrow().is_empty());
        terminal.feed(b"\x1b[?1049h");
        pump_until(&|| !super::has_scrollback(&terminal));

        assert!(emit(1.0));
        assert_eq!(&*input.borrow(), "\x1b[<65;1;1M");
        input.borrow_mut().clear();
        assert!(emit(-2.0));
        assert_eq!(&*input.borrow(), &"\x1b[<64;1;1M".repeat(2));
        input.borrow_mut().clear();

        assert!(emit(0.5));
        assert!(input.borrow().is_empty());
        controller.emit_by_name::<()>("scroll-end", &[]);
        assert!(emit(0.5));
        assert!(
            input.borrow().is_empty(),
            "a finished gesture leaves no remainder"
        );
        controller.emit_by_name::<()>("scroll-begin", &[]);
        assert!(emit(0.5));
        assert!(input.borrow().is_empty(), "a new gesture starts from zero");
        assert!(emit(0.5));
        assert_eq!(&*input.borrow(), "\x1b[<65;1;1M");
        window.close();
    }

    #[test]
    fn restoring_claude_resumes_the_agent_on_its_terminal() {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        use std::time::{Duration, Instant};

        let descriptors = nix::pty::openpty(None, None).unwrap();
        let slave = descriptors.slave;
        let mut command = std::process::Command::new("sh");
        command
            .args([
                "-c",
                "trap 'echo resumed; exit' CONT; echo ready; while :; do sleep 0.05; done",
            ])
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: setsid and ioctl are async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()?;
                if libc::ioctl(0, libc::TIOCSCTTY, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut agent = command.spawn().unwrap();
        fcntl(&descriptors.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
        let mut master = std::fs::File::from(descriptors.master);
        let mut output = String::new();
        let mut wait_for = |text: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut buffer = [0_u8; 256];
            while !output.contains(text) {
                assert!(Instant::now() < deadline, "no {text:?} in {output:?}");
                match master.read(&mut buffer) {
                    Ok(count) => output.push_str(&String::from_utf8_lossy(&buffer[..count])),
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
            master.try_clone().unwrap()
        };
        let pty = wait_for("ready");

        let record = SessionRecord {
            kind: SessionKind::Claude,
            ..SessionRecord::discovered("restore-test", "/unused".into())
        };
        let attachment = super::Attachment {
            replay: Vec::new(),
            pty: pty.into(),
        };
        super::resume_claude(&record, Some(&attachment));
        wait_for("resumed");
        agent.wait().unwrap();
    }

    #[test]
    fn a_wheel_click_sends_one_event_to_claude() {
        let pending = std::cell::Cell::new(0.0);
        for dy in [1.0, -1.0, 2.0, -2.0] {
            assert_eq!(
                super::wheel_events(&pending, dy, gtk::gdk::ScrollUnit::Wheel, 24),
                dy
            );
        }
    }

    #[test]
    fn two_line_heights_of_touchpad_movement_send_one_event() {
        let pending = std::cell::Cell::new(0.0);
        for expected in [0.0, 1.0] {
            assert_eq!(
                super::wheel_events(&pending, 24.0, gtk::gdk::ScrollUnit::Surface, 24),
                expected
            );
        }
        assert_eq!(
            super::wheel_events(&pending, -192.0, gtk::gdk::ScrollUnit::Surface, 24),
            -4.0
        );
        // Doubling the font height doubles the movement needed for an event.
        for expected in [0.0, 1.0] {
            assert_eq!(
                super::wheel_events(&pending, 48.0, gtk::gdk::ScrollUnit::Surface, 48),
                expected
            );
        }
    }

    #[test]
    fn fractional_wheel_clicks_are_preserved() {
        let pending = std::cell::Cell::new(0.0);
        for expected in [0.0, 0.0, 0.0, -1.0] {
            assert_eq!(
                super::wheel_events(&pending, -0.25, gtk::gdk::ScrollUnit::Wheel, 24),
                expected
            );
        }
    }

    #[test]
    fn only_a_nearly_still_press_counts_as_a_link_click() {
        assert!(super::is_click((10.0, 10.0), (10.0, 10.0)));
        assert!(super::is_click((10.0, 10.0), (12.0, 13.0)));
        assert!(!super::is_click((10.0, 10.0), (30.0, 10.0)));
    }

    #[test]
    fn copying_a_file_link_gives_its_path_and_a_web_link_stays_whole() {
        let path = |text, is_file_path| super::linked_path(text, is_file_path);

        assert_eq!(path("src/a.rs:3:7", true).unwrap(), "src/a.rs:3:7");
        assert_eq!(path("a.py\", line 12", true).unwrap(), "a.py:12");
        assert_eq!(path("file:///r/a%20b.rs", false).unwrap(), "/r/a b.rs");
        assert_eq!(path("https://x.y/a?b=1", false), None);
    }

    #[test]
    fn only_web_links_go_to_the_uri_launcher() {
        assert!(super::is_web_link("https://github.com/rjprins/agtk"));
        assert!(super::is_web_link("HTTP://example.org"));
        assert!(!super::is_web_link("smb://attacker/share"));
        assert!(!super::is_web_link("x-custom-handler:run"));
        assert!(!super::is_web_link("not a uri"));
    }

    /// Wraps every match of a terminal link pattern in brackets, using VTE's own PCRE2.
    fn bracket_matches(pattern: &str, text: &str) -> String {
        const PCRE2_SUBSTITUTE_GLOBAL: u32 = 0x0000_0100;
        vte::Regex::for_match(pattern, super::PCRE2_UTF | super::PCRE2_MULTILINE)
            .expect("link pattern compiles in PCRE2")
            .substitute(text, "[$0]", PCRE2_SUBSTITUTE_GLOBAL)
            .unwrap()
            .to_string()
    }

    fn bracket_file_links(text: &str) -> String {
        bracket_matches(crate::file_links::TERMINAL_PATTERN, text)
    }

    #[test]
    fn terminal_url_pattern_stops_before_punctuation_and_escapes() {
        assert_eq!(
            bracket_matches(
                crate::file_links::URL_PATTERN,
                r#"see (https://x.y/a?b=1). Or "http://localhost:80/\n""#
            ),
            r#"see ([https://x.y/a?b=1]). Or "[http://localhost:80/]\n""#
        );
    }

    #[test]
    fn terminal_file_pattern_finds_paths_but_not_words_or_urls() {
        assert_eq!(
            bracket_file_links("edited src/ui/mod.rs:42:7 and README.md."),
            "edited [src/ui/mod.rs:42:7] and [README.md]."
        );
        assert_eq!(
            bracket_file_links("  File \"/app/x.py\", line 9, in main"),
            "  File \"[/app/x.py\", line 9], in main"
        );
        assert_eq!(
            bracket_file_links("see ./run.sh and ~/notes"),
            "see [./run.sh] and [~/notes]"
        );
        assert_eq!(
            bracket_file_links("plain words, version 1.2.3"),
            "plain words, version 1.2.3"
        );
        assert_eq!(
            bracket_file_links("https://example.org/a/b"),
            "https://example.org/a/b"
        );
    }

    use super::{backfill_restored_session_context, focus_terminal_on_row_activation};
    use crate::persist::SessionRecord;
    use crate::session::SessionKind;
    use crate::worktrees::WorktreeManager;
    use gtk::prelude::*;
    use std::fs;
    use std::process::Command;

    #[test]
    fn terminal_file_links_follow_the_associated_worktree() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path().join("project");
        let worktree = fixture.path().join("worktree");
        for directory in [&project, &worktree] {
            fs::create_dir_all(directory.join("src")).unwrap();
            fs::write(directory.join("src/main.rs"), "").unwrap();
        }
        fs::write(worktree.join("worktree-only.rs"), "").unwrap();
        let mut record = SessionRecord::discovered("session", fixture.path().join("a.sock"));
        record.project_root = Some(project.clone());
        record.cwd = Some(project.clone());
        record.worktree_path = Some(worktree.clone());

        // Changing the associated worktree leaves both the launch directory and
        // the terminal's OSC 7 directory pointing at the original checkout.
        for current_directory in [Some(project.clone()), None] {
            let bases = super::terminal_file_bases(current_directory, Some(&record));
            for path in ["src/main.rs", "worktree-only.rs"] {
                assert_eq!(
                    crate::file_links::resolve(path, &bases, fixture.path()),
                    Some(worktree.join(path)),
                );
            }
            let absolute = project.join("src/main.rs");
            assert_eq!(
                crate::file_links::resolve(absolute.to_str().unwrap(), &bases, fixture.path()),
                Some(absolute),
            );
        }
    }

    #[test]
    fn terminal_file_links_fall_back_to_current_and_launch_directories() {
        let fixture = tempfile::tempdir().unwrap();
        let launch = fixture.path().join("launch");
        let current = fixture.path().join("current");
        let worktree = fixture.path().join("worktree");
        for directory in [&launch, &current, &worktree] {
            fs::create_dir(directory).unwrap();
        }
        fs::write(launch.join("local.rs"), "").unwrap();
        fs::write(current.join("local.rs"), "").unwrap();
        fs::write(launch.join("launch.rs"), "").unwrap();
        let mut record = SessionRecord::discovered("session", fixture.path().join("a.sock"));
        record.cwd = Some(launch.clone());
        for associated_worktree in [None, Some(worktree)] {
            record.worktree_path = associated_worktree;
            let bases = super::terminal_file_bases(Some(current.clone()), Some(&record));
            assert_eq!(
                crate::file_links::resolve("local.rs", &bases, fixture.path()),
                Some(current.join("local.rs")),
            );
            assert_eq!(
                crate::file_links::resolve("launch.rs", &bases, fixture.path()),
                Some(launch.join("launch.rs")),
            );
        }
    }

    #[test]
    #[ignore = "requires a private display"]
    fn activating_a_session_row_focuses_its_terminal() {
        gtk::init().unwrap();
        let window = gtk::Window::new();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let list = gtk::ListBox::new();
        let row = gtk::ListBoxRow::new();
        let terminal = vte::Terminal::new();
        list.append(&row);
        content.append(&list);
        content.append(&terminal);
        window.set_child(Some(&content));
        focus_terminal_on_row_activation(&row, &terminal);
        window.present();
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
        gtk::prelude::GtkWindowExt::set_focus(&window, Some(&row));
        assert!(row.is_focus());
        assert!(!terminal.is_focus());

        row.emit_activate();

        assert!(terminal.is_focus());
        window.close();
    }

    #[test]
    fn recovery_backfills_only_restored_agent_session_context() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        let nested = root.join("src/deep");
        fs::create_dir_all(&nested).unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-b", "main"])
                .current_dir(&root)
                .status()
                .unwrap()
                .success()
        );
        let manager = WorktreeManager::new(fixture.path().join("attic"));

        let mut restored = SessionRecord::discovered("restored", fixture.path().join("a.sock"));
        restored.kind = SessionKind::Codex;
        restored.cwd = Some(nested.clone());
        restored.conversation_id = Some("conversation".to_owned());
        backfill_restored_session_context(&mut restored, &[], &manager);

        assert_eq!(restored.cwd, Some(nested.clone()));
        assert_eq!(restored.project_root, Some(root.clone()));
        assert_eq!(restored.worktree_path, Some(root));

        let mut ordinary = SessionRecord::discovered("ordinary", fixture.path().join("b.sock"));
        ordinary.kind = SessionKind::Codex;
        ordinary.cwd = Some(nested);
        backfill_restored_session_context(&mut ordinary, &[], &manager);

        assert_eq!(ordinary.project_root, None);
        assert_eq!(ordinary.worktree_path, None);
    }
}
