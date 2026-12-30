use std::time::Instant;

use super::*;
use crate::agent_status::{self, Signal};
use crate::control::{AgentSignalState, SessionSetStateParams};
use crate::persist::now_millis;
use crate::state_hook::StateChange;

/// How long a ready session must stay in front of the user before it counts as viewed.
pub(super) const VIEWED_AFTER: Duration = Duration::from_secs(7);

const SPINNER_FRAMES: [&str; 4] = ["◐", "◓", "◑", "◒"];
const PARKED_INDICATOR: &str = "‖";
const DONE_INDICATOR: &str = "✓";
pub(super) const STATE_CLASSES: [&str; 8] = [
    "state-done",
    "state-running",
    "state-busy",
    "state-ready",
    "state-waiting",
    "state-idle",
    "state-exited",
    "state-reconnecting",
];

impl Workspace {
    /// Polls agent screens and keeps the sidebar timers current.
    pub(super) fn install_status_timers(&self) {
        let workspace = self.clone();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            workspace.refresh_agent_states();
            workspace.deliver_pr_news();
            workspace.deliver_agent_news();
            workspace.deliver_answers();
            workspace.restart_updated_agents();
            workspace.follow_prompt_logs();
            workspace.look_up_prompt_senders();
            workspace.settle_queue();
            workspace.refresh_state_labels();
            workspace.refresh_suggestions();
            glib::ControlFlow::Continue
        });
        let workspace = self.clone();
        let frame = Cell::new(0_usize);
        glib::timeout_add_local(Duration::from_millis(200), move || {
            frame.set((frame.get() + 1) % SPINNER_FRAMES.len());
            for session in workspace.sessions.borrow().values() {
                if session.record.state == SessionState::Busy {
                    for row in session.all_rows() {
                        row.state_label.set_text(SPINNER_FRAMES[frame.get()]);
                    }
                }
            }
            glib::ControlFlow::Continue
        });
    }

    /// Wires one window's own status handling.
    pub(super) fn install_window_status(&self) {
        let workspace = self.clone();
        self.window.connect_is_active_notify(move |window| {
            if window.is_active() {
                workspace.last_active_window.set(workspace.window_id);
            }
            if window.is_active()
                && let Some(id) = workspace.selected_session_id()
                && workspace.stack.visible_child_name().as_deref() == Some(id.as_str())
            {
                workspace.acknowledge_session(&id);
            }
        });
    }

    pub(super) fn set_session_state(&self, params: SessionSetStateParams, pending: PendingRequest) {
        let note = self.hook_note(&params);
        let title = self.title_for_prompt(&params);
        if let Some(note) = &note
            && params.state == AgentSignalState::Ready
        {
            // The turn goes on, so the session stays at work until it ends again.
            let id = pending.request.id.clone();
            let _ = pending.respond(ControlResponse::success(
                id,
                serde_json::json!({ "note": note }),
            ));
            return;
        }
        let signal = match params.state {
            AgentSignalState::Busy => Signal::Working,
            AgentSignalState::Ready => Signal::Finished,
            AgentSignalState::Waiting => Signal::Waiting,
            AgentSignalState::Idle => Signal::Idle,
        };
        let mut changed_record = None;
        let state = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(&params.session_id) else {
                drop(sessions);
                let id = pending.request.id.clone();
                let _ = pending.respond(session_not_found(id, &params.session_id));
                return;
            };
            if session.record.state != SessionState::Exited {
                session.hook_signal = Some(signal);
            }
            // After /clear or /resume the agent is on another conversation.
            if let Some(conversation_id) = params.conversation_id.clone()
                && session.record.conversation_id.as_ref() != Some(&conversation_id)
            {
                // What the agent reported belongs to the conversation it was in.
                if session.record.conversation_id.is_some() {
                    // The comments of a review are in its checkout.
                    let asks = &mut session.record.asks;
                    asks.retain(|ask| ask.review.is_some());
                    session.record.done_at = None;
                    session.record.read_at = None;
                }
                session.record.conversation_id = Some(conversation_id);
                changed_record = Some(session.record.clone());
            }
            session.record.state
        };
        if let Some(record) = changed_record {
            self.persist_record(record);
        }
        if let Some(prompt) = params.prompt {
            self.note_hook_prompt(&params.session_id, &prompt, params.prompt_id);
            self.record_submitted_prompt(&params.session_id, prompt);
            self.end_wait_report(&params.session_id);
        }
        if state == SessionState::Exited {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not update agent state",
                "session has exited".to_owned(),
            );
            return;
        }
        self.refresh_agent_state(&params.session_id);
        let session_id = params.session_id;
        // Queue behind the state save so the caller observes a durable state.
        self.run_io(
            || Ok(()),
            move |workspace, _| {
                let response = workspace
                    .session_summary(&session_id)
                    .and_then(|summary| serde_json::to_value(summary).map_err(|e| e.to_string()));
                match response {
                    Ok(mut response) => {
                        if let Some(note) = note {
                            response["note"] = note.into();
                        }
                        if let Some(title) = title {
                            response["title"] = title.into();
                        }
                        let id = pending.request.id.clone();
                        let _ = pending.respond(ControlResponse::success(id, response));
                    }
                    Err(error) => workspace.report_launch_failure(
                        Some(pending),
                        "Could not describe agent state",
                        error,
                    ),
                }
            },
        );
    }

    /// Submitted input starts a turn.
    pub(super) fn mark_agent_busy(&self, session_id: &str) {
        {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(session_id) else {
                return;
            };
            if !is_agent(session.record.kind) {
                return;
            }
            // Keep a hook-driven session from falling back to the stale hook state.
            if session.hook_signal.is_some() {
                session.hook_signal = Some(Signal::Working);
            }
            let screen = screen_text(&session.terminal);
            let rules = agent_status::rules_for(session.record.kind);
            session.tracker.start_turn(rules, &screen, Instant::now());
        }
        self.transition_session(session_id, SessionState::Busy);
    }

    fn refresh_agent_states(&self) {
        let ids = self.sessions.borrow().keys().cloned().collect::<Vec<_>>();
        for id in ids {
            self.refresh_agent_state(&id);
        }
    }

    fn refresh_agent_state(&self, id: &str) {
        let next = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return;
            };
            if matches!(
                session.record.state,
                SessionState::Exited | SessionState::Reconnecting
            ) || !(is_agent(session.record.kind) || session.hook_signal.is_some())
            {
                return;
            }
            let screen = screen_text(&session.terminal);
            session.tracker.derive(
                agent_status::rules_for(session.record.kind),
                &screen,
                session.record.state,
                session.hook_signal,
                Instant::now(),
            )
        };
        if let Some(next) = next {
            self.transition_session(id, next);
        }
    }

    /// The user is looking at the session. A finished turn stops needing
    /// attention once they have stayed on it for `VIEWED_AFTER`, so a quick
    /// pass through the list leaves the ready mark alone.
    pub(super) fn acknowledge_session(&self, id: &str) {
        if self.stack.visible_child_name().as_deref() != Some(id) {
            return;
        }
        let generation = {
            let mut viewing = self.viewing.borrow_mut();
            let generation = viewing.as_ref().map_or(0, |view| view.generation) + 1;
            *viewing = Some(Viewing {
                session_id: id.to_owned(),
                since: Instant::now(),
                generation,
            });
            generation
        };
        let workspace = self.clone();
        let id = id.to_owned();
        glib::timeout_add_local_once(VIEWED_AFTER, move || {
            let current = workspace
                .viewing
                .borrow()
                .as_ref()
                .map(|view| view.generation);
            if current == Some(generation) && workspace.has_viewed(&id) {
                workspace.mark_viewed(&id);
            }
        });
    }

    /// The user went into the pinned session's panel, which is always in view,
    /// so only that tells its finished turn was seen.
    pub(super) fn acknowledge_pinned_session(&self) {
        if let Some(id) = self.panel_session_id() {
            self.mark_viewed(&id);
        }
    }

    /// Whether the user has the session in front of them in one of the windows.
    pub(super) fn is_watched(&self, id: &str) -> bool {
        self.all_windows()
            .iter()
            .any(|window| window.has_viewed(id))
    }

    /// Whether the user has stayed on this session long enough for it to count as viewed.
    fn has_viewed(&self, id: &str) -> bool {
        if self.in_panel(id) {
            return self.pinned_has_focus();
        }
        let dwelt = self
            .viewing
            .borrow()
            .as_ref()
            .is_some_and(|view| view.session_id == id && view.since.elapsed() >= VIEWED_AFTER);
        dwelt
            && self.selected_session_id().as_deref() == Some(id)
            && self.stack.visible_child_name().as_deref() == Some(id)
            && self.window.is_active()
    }

    pub(super) fn mark_viewed(&self, id: &str) {
        let is_ready = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| session.record.state == SessionState::Ready);
        if is_ready {
            self.transition_session(id, SessionState::Idle);
        }
    }

    fn transition_session(&self, id: &str, next: SessionState) {
        // A turn that finishes in front of a settled user is already viewed.
        let next = if next == SessionState::Ready && self.has_viewed(id) {
            SessionState::Idle
        } else {
            next
        };
        let (record, previous) = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return;
            };
            let previous = session.record.state;
            if previous == next || previous == SessionState::Exited {
                return;
            }
            let now = now_millis();
            session.record.waiting_since =
                queue_ui::waiting_since_after(previous, next, session.record.waiting_since, now);
            session.record.turn_mark =
                queue_ui::turn_mark_after(previous, next, session.record.turn_mark.take());
            for report in [&mut session.record.done_at, &mut session.record.read_at] {
                *report = turn_end_ui::done_after(previous, next, *report);
            }
            session.record.state = next;
            session.record.state_changed_at = now;
            if turn_end_ui::ends_turn(previous, next) {
                session.prompt_watch.note_turn_end(now);
                // What the agent did not close is still open.
                crate::ask::end_reply(&mut session.record.asks);
            }
            (session.record.clone(), previous)
        };
        if next == SessionState::Busy {
            self.note_agent_work(id);
        }
        if turn_end_ui::ends_turn(previous, next) {
            self.look_for_review(id);
        }
        self.apply_session_state(id);
        self.refresh_queue();
        self.run_state_hook(StateChange {
            session_id: record.id.clone(),
            name: record.name.clone(),
            kind: record.kind,
            cwd: record.cwd.clone(),
            conversation_id: record.conversation_id.clone(),
            old_state: previous,
            new_state: next,
        });
        self.persist_record(record);
        self.send_pending_agent_name(id);
    }

    pub(super) fn apply_session_state(&self, id: &str) {
        let sessions = self.sessions.borrow();
        let Some(session) = sessions.get(id) else {
            return;
        };
        let state = session.record.state;
        if !matches!(state, SessionState::Ready | SessionState::Idle) {
            session.is_done.set(false);
        }
        for row in session.all_rows() {
            queue_ui::show_park_controls(row, &session.record);
            show_state_mark(&row.state_label, &session.record, session.is_done.get());
            for (class, active) in [
                ("session-ready", state == SessionState::Ready),
                ("session-waiting", state == SessionState::Waiting),
            ] {
                if active {
                    row.row.add_css_class(class);
                } else {
                    row.row.remove_css_class(class);
                }
            }
        }
        for window in self.all_windows() {
            window.sync_pinned_state(id, state);
        }
        if let Some(reader) = &session.reader {
            reader.set_state(state);
        }
        if let Some(suggestions) = &session.suggestions {
            suggestions.set_state(state);
        }
        refresh_state_label(session);
    }

    fn refresh_state_labels(&self) {
        for session in self.sessions.borrow().values() {
            refresh_state_label(session);
        }
        self.refresh_age_labels();
    }
}

/// Shows what the session does, or that its work is done.
pub(super) fn show_state_mark(label: &gtk::Label, record: &SessionRecord, is_done: bool) {
    // Parked is a choice, not a failure: it does not take the exited color.
    let (text, class) = if record.is_parked() {
        (
            PARKED_INDICATOR,
            session_state_css_class(SessionState::Idle),
        )
    } else if is_done {
        (DONE_INDICATOR, "state-done")
    } else {
        (
            session_state_indicator(record.state),
            session_state_css_class(record.state),
        )
    };
    label.set_text(text);
    for other in STATE_CLASSES {
        label.remove_css_class(other);
    }
    label.add_css_class(class);
}

/// How long the session has been in its state shows on hovering its row.
fn refresh_state_label(session: &SessionView) {
    let since = state_since(&session.record);
    let tooltip = match (session.record.state, session.record.parked_at) {
        (_, Some(parked_at)) => format!("Parked for {}", elapsed_long(parked_at)),
        _ if session.is_done.get() => format!(
            "Done for {}, says its agent",
            elapsed_long(session.record.done_at.unwrap_or(since))
        ),
        (SessionState::Reconnecting, None) => session_state_name(session.record.state).to_owned(),
        (state, None) => format!("{} for {}", session_state_name(state), elapsed_long(since)),
    };
    for row in session.all_rows() {
        if row.row.tooltip_text().as_deref() != Some(tooltip.as_str()) {
            row.row.set_tooltip_text(Some(&tooltip));
        }
    }
}

pub(super) fn state_since(record: &SessionRecord) -> u64 {
    if record.state_changed_at == 0 {
        record.created_at
    } else {
        record.state_changed_at
    }
}

pub(super) const fn is_agent(kind: SessionKind) -> bool {
    matches!(
        kind,
        SessionKind::Codex | SessionKind::Claude | SessionKind::Gemini | SessionKind::Antigravity
    )
}

/// The agent's live screen, not the scrolled view, so scrolling back does not
/// change the reading. It reads the same whether or not its page is showing.
///
/// The scroll adjustment does not tell where the screen is: it counts from the
/// oldest row kept, while VTE numbers rows from the first one ever, and it stands
/// still on a hidden page. The cursor is always on screen, so the screen lies
/// within a screenful of it, ending at the last row in use.
pub(super) fn screen_text(terminal: &vte::Terminal) -> String {
    let rows = terminal.row_count();
    let (_, cursor_row) = terminal.cursor_position();
    let text = text_of_rows(terminal, (cursor_row - rows + 1).max(0), cursor_row + rows);
    let lines = text.trim_end_matches('\n').split('\n').collect::<Vec<_>>();
    lines[lines.len().saturating_sub(rows as usize)..].join("\n")
}

fn text_of_rows(terminal: &vte::Terminal, start: libc::c_long, end: libc::c_long) -> String {
    terminal
        .text_range_format(
            vte::Format::Text,
            start,
            0,
            end - 1,
            terminal.column_count(),
        )
        .0
        .map(|text| text.to_string())
        .unwrap_or_default()
}

pub(super) const fn session_state_indicator(state: SessionState) -> &'static str {
    match state {
        SessionState::Running => "○",
        SessionState::Busy => SPINNER_FRAMES[0],
        SessionState::Ready => "●",
        SessionState::Waiting => "◆",
        SessionState::Idle => "○",
        SessionState::Exited => "✕",
        SessionState::Reconnecting => "◌",
    }
}

pub(super) const fn session_state_css_class(state: SessionState) -> &'static str {
    match state {
        SessionState::Running => "state-running",
        SessionState::Busy => "state-busy",
        SessionState::Ready => "state-ready",
        SessionState::Waiting => "state-waiting",
        SessionState::Idle => "state-idle",
        SessionState::Exited => "state-exited",
        SessionState::Reconnecting => "state-reconnecting",
    }
}

pub(super) const fn session_state_name(state: SessionState) -> &'static str {
    match state {
        SessionState::Running => "Running",
        SessionState::Busy => "Busy",
        SessionState::Ready => "Ready",
        SessionState::Waiting => "Waiting for input",
        SessionState::Idle => "Idle",
        SessionState::Exited => "Exited",
        SessionState::Reconnecting => "Reconnecting",
    }
}

pub(super) fn elapsed_since(since: u64) -> String {
    let elapsed = now_millis().saturating_sub(since) / 1_000;
    if elapsed < 5 {
        "now".to_owned()
    } else if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3_600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3_600)
    } else {
        format!("{}d", elapsed / 86_400)
    }
}

fn elapsed_long(since: u64) -> String {
    let elapsed = now_millis().saturating_sub(since) / 1_000;
    if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3_600 {
        format!("{}m {}s", elapsed / 60, elapsed % 60)
    } else {
        format!("{}h {}m", elapsed / 3_600, elapsed % 3_600 / 60)
    }
}
