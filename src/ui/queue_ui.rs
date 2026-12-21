//! Parking sessions, and the sidebar's Queue view.
//!
//! A parked session's agent stops, but its row stays, saved, until the user
//! resumes its conversation. The Queue view lists the sessions by what they
//! wait for: the ones waiting on the user come first, the longest waiting at
//! the top. Sessions whose pull request waits on reviewers have a group of
//! their own, and the parked ones are kept below.

use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Instant;

use super::*;
use crate::azure::PrAttention;
use crate::persist::{TurnMark, now_millis};
use crate::providers::AgentProvider;

pub(super) const QUEUE_VIEW_PREFERENCE: &str = "sidebarQueueView";
pub(super) const PARKED_EXPANDED_PREFERENCE: &str = "parkedSessionsExpanded";
pub(super) const AUTO_ADVANCE_PREFERENCE: &str = "autoAdvance";

/// Where a session falls in the Queue view, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QueueGroup {
    /// Agents that finished, ask something, or have not been given work yet.
    YourTurn,
    /// Agents at work.
    Working,
    /// Agents whose own pull request waits on its reviewers.
    WaitingOnOthers,
    /// Shells and other programs, which take no turns.
    Terminals,
    Parked,
}

impl QueueGroup {
    pub(super) const ALL: [Self; 5] = [
        Self::YourTurn,
        Self::Working,
        Self::WaitingOnOthers,
        Self::Terminals,
        Self::Parked,
    ];

    /// `pr` is what the session's own pull request says, when it has one.
    pub(super) fn of(record: &SessionRecord, pr: Option<PrTurn>) -> Self {
        if record.is_parked() {
            Self::Parked
        } else if !status_ui::is_agent(record.kind) {
            Self::Terminals
        } else if matches!(
            record.state,
            SessionState::Busy | SessionState::Running | SessionState::Reconnecting
        ) {
            Self::Working
        } else if let Some(mark) = record.turn_mark.filter(|mark| mark_holds(mark, pr)) {
            if mark.on_others {
                Self::WaitingOnOthers
            } else {
                Self::YourTurn
            }
        } else if record.state == SessionState::Idle && pr.is_some_and(|pr| pr.waits_on_others) {
            // Only once the agent's last turn was seen: a new one is the user's to read.
            Self::WaitingOnOthers
        } else {
            Self::YourTurn
        }
    }

    /// The two groups the user can drag a session between.
    pub(super) const fn takes_drops(self) -> bool {
        matches!(self, Self::YourTurn | Self::WaitingOnOthers)
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::YourTurn => "your-turn",
            Self::Working => "working",
            Self::WaitingOnOthers => "waiting-on-others",
            Self::Terminals => "terminals",
            Self::Parked => "parked",
        }
    }

    pub(super) fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }

    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::YourTurn => "Your Turn",
            Self::Working => "Working",
            Self::WaitingOnOthers => "Waiting on Others",
            Self::Terminals => "Terminals",
            Self::Parked => "Parked",
        }
    }

    /// Whether its rows show how long they have waited.
    const fn shows_age(self) -> bool {
        matches!(self, Self::YourTurn | Self::WaitingOnOthers | Self::Parked)
    }
}

/// What the pull request linked to a session says about whose move it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PrTurn {
    pub(super) id: u64,
    /// The user's own PR: open and published, not approved, with no vote
    /// that asks for changes and no review news the user has not seen. The
    /// reviewers have it. Someone else's PR never waits on others this way.
    pub(super) waits_on_others: bool,
    /// When the PR opened or last saw review activity, in Unix milliseconds.
    pub(super) activity_at: u64,
    pub(super) is_own: bool,
}

impl PrTurn {
    /// `has_unseen_review` is review activity the user has not acknowledged.
    pub(super) fn of(pull_request: &AzurePr, has_unseen_review: bool) -> Self {
        let waits_on_others = pull_request.is_own_author
            && pull_request.status == "active"
            && !pull_request.is_draft
            && !has_unseen_review
            && pull_request.approvals() == 0
            && !pull_request.reviewer_votes.iter().any(|vote| *vote < 0);
        Self {
            id: pull_request.id,
            waits_on_others,
            activity_at: pull_request.created_at.max(pull_request.latest_review_at),
            is_own: pull_request.is_own_author,
        }
    }

    /// The activity that counts for the user's wait: only on their own PR.
    fn own_activity_at(self) -> u64 {
        if self.is_own { self.activity_at } else { 0 }
    }
}

/// Whether the user's mark still says whose move it is: it ends once the PR
/// it was set with saw review activity after it, or left the session.
pub(super) fn mark_holds(mark: &TurnMark, pr: Option<PrTurn>) -> bool {
    match mark.pr_id {
        Some(id) => pr.is_some_and(|pr| pr.id == id && pr.activity_at <= mark.at),
        None => true,
    }
}

/// What the user's mark becomes as a session goes to `next`: work for the
/// agent, or a turn it ends, settles whose move it is again.
pub(super) fn turn_mark_after(next: SessionState, mark: Option<TurnMark>) -> Option<TurnMark> {
    match next {
        SessionState::Busy
        | SessionState::Running
        | SessionState::Ready
        | SessionState::Waiting => None,
        _ => mark,
    }
}

/// When the session began to wait on the user. Records from before agtk
/// tracked that fall back to their last state change.
pub(super) fn turn_waiting_since(record: &SessionRecord) -> u64 {
    record
        .waiting_since
        .unwrap_or_else(|| status_ui::state_since(record))
}

/// Since when the session waits where the queue lists it. Review news on
/// its PR starts the wait over, as a new turn does.
pub(super) fn queue_since(record: &SessionRecord, pr: Option<PrTurn>) -> u64 {
    match QueueGroup::of(record, pr) {
        QueueGroup::YourTurn | QueueGroup::WaitingOnOthers => {
            // A mark the user set starts the wait where they handed the move over.
            match record.turn_mark.filter(|mark| mark_holds(mark, pr)) {
                Some(mark) => mark.at,
                None => turn_waiting_since(record).max(pr.map_or(0, PrTurn::own_activity_at)),
            }
        }
        QueueGroup::Working => status_ui::state_since(record),
        QueueGroup::Terminals => 0,
        QueueGroup::Parked => record.parked_at.unwrap_or_default(),
    }
}

/// The Queue view's order: by group, then the longest waiting first.
pub(super) fn queue_rank(record: &SessionRecord, pr: Option<PrTurn>) -> (QueueGroup, u64, i64) {
    (
        QueueGroup::of(record, pr),
        queue_since(record, pr),
        record.position,
    )
}

/// What `waiting_since` becomes as a session goes from `previous` to `next`.
/// Work starts the wait over; the end of a turn starts it; looking at the
/// session, which turns Ready into Idle, leaves it alone.
pub(super) fn waiting_since_after(
    previous: SessionState,
    next: SessionState,
    current: Option<u64>,
    now: u64,
) -> Option<u64> {
    match next {
        SessionState::Busy | SessionState::Running => None,
        SessionState::Ready | SessionState::Waiting | SessionState::Idle
            if matches!(previous, SessionState::Busy | SessionState::Running) =>
        {
            Some(now)
        }
        _ => current,
    }
}

/// An agent can be parked once agtk knows its conversation, which it resumes from.
pub(super) const fn can_park(record: &SessionRecord) -> bool {
    matches!(record.kind, SessionKind::Claude | SessionKind::Codex)
        && record.conversation_id.is_some()
}

/// The row's title: the name, and why nothing runs in it.
pub(super) fn row_title(record: &SessionRecord) -> String {
    if record.is_parked() {
        format!("{} (parked)", record.name)
    } else if record.state == SessionState::Exited {
        format!("{} (exited)", record.name)
    } else {
        record.name.clone()
    }
}

/// The project in front of the caption in the Queue view, which has no
/// project headers. Left out when the caption already names it.
fn queue_project_prefix(record: &SessionRecord) -> Option<String> {
    let root = record.project_root.as_deref()?;
    let project = root.file_name()?.to_str()?.to_owned();
    let directory = record
        .worktree_path
        .as_deref()
        .or(record.cwd.as_deref())
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str());
    (directory != Some(project.as_str())).then(|| format!("{project} ·"))
}

/// One window's choice between the project list and the queue, and its controls.
#[derive(Clone)]
pub(super) struct QueueSidebar {
    pub(super) is_queue: Rc<Cell<bool>>,
    pub(super) parked_expanded: Rc<Cell<bool>>,
    pub(super) bar: gtk::Box,
    view: adw::ToggleGroup,
    next: gtk::Button,
}

impl QueueSidebar {
    pub(super) fn new() -> Self {
        let view = adw::ToggleGroup::new();
        view.add(
            adw::Toggle::builder()
                .name("projects")
                .label("Projects")
                .tooltip("Sessions by project")
                .build(),
        );
        view.add(
            adw::Toggle::builder()
                .name("queue")
                .label("Queue")
                .tooltip("Sessions by what they wait for, the longest waiting first")
                .build(),
        );
        view.set_active_name(Some("projects"));
        view.set_hexpand(true);
        let next = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("go-next-symbolic")
                    .label("Next")
                    .build(),
            )
            .tooltip_text("Go to the session that has waited on you longest")
            .build();
        next.add_css_class("flat");
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.add_css_class("queue-bar");
        bar.append(&view);
        bar.append(&next);
        Self {
            is_queue: Rc::default(),
            parked_expanded: Rc::default(),
            bar,
            view,
            next,
        }
    }
}

impl Workspace {
    pub(super) fn install_queue_sidebar(&self) {
        let workspace = self.clone();
        self.queue.view.connect_active_name_notify(move |view| {
            workspace.set_queue_view(view.active_name().as_deref() == Some("queue"));
        });
        let workspace = self.clone();
        self.queue
            .next
            .connect_clicked(move |_| workspace.select_next_waiting_session());
    }

    pub(super) fn load_queue_view(&self, is_queue: bool, parked_expanded: bool) {
        self.queue.parked_expanded.set(parked_expanded);
        self.queue.is_queue.set(is_queue);
        self.queue
            .view
            .set_active_name(Some(if is_queue { "queue" } else { "projects" }));
    }

    /// Starts a further window in the same view as `source`.
    pub(super) fn copy_queue_view_from(&self, source: &Workspace) {
        self.load_queue_view(
            source.queue.is_queue.get(),
            source.queue.parked_expanded.get(),
        );
    }

    fn set_queue_view(&self, is_queue: bool) {
        if self.queue.is_queue.replace(is_queue) == is_queue {
            return;
        }
        self.save_window_preference(QUEUE_VIEW_PREFERENCE, serde_json::json!(is_queue));
        self.window_rebuild_sidebar();
    }

    pub(super) fn set_parked_expanded(&self, expanded: bool) {
        self.queue.parked_expanded.set(expanded);
        self.save_window_preference(PARKED_EXPANDED_PREFERENCE, serde_json::json!(expanded));
        self.window_rebuild_sidebar();
    }

    /// Reorders the windows that show the queue, after a session changed place in it.
    pub(super) fn refresh_queue(&self) {
        for window in self.all_windows() {
            if window.queue.is_queue.get() {
                window.window_rebuild_sidebar();
            }
        }
    }

    /// The sessions this window lists, per queue group in queue order. Groups
    /// without sessions are left out.
    pub(super) fn queue_groups(&self) -> Vec<(QueueGroup, Vec<String>)> {
        let sessions = self.sessions.borrow();
        let mut ranked = sessions
            .values()
            .filter(|session| !self.focus_hides(&session.record.id))
            .map(|session| {
                let pr = self.session_pr_turn(&session.record);
                (queue_rank(&session.record, pr), session.record.id.clone())
            })
            .collect::<Vec<_>>();
        ranked.sort();
        QueueGroup::ALL
            .into_iter()
            .map(|group| {
                let ids = ranked
                    .iter()
                    .filter(|((member, ..), _)| *member == group)
                    .map(|(_, id)| id.clone())
                    .collect::<Vec<_>>();
                (group, ids)
            })
            // The two groups the user drags between stay, so either can take a drop.
            .filter(|(group, ids)| !ids.is_empty() || group.takes_drops())
            .collect()
    }

    /// Where the session stands in the queue now.
    pub(super) fn queue_group_of(&self, id: &str) -> Option<QueueGroup> {
        let record = self.sessions.borrow().get(id)?.record.clone();
        Some(QueueGroup::of(&record, self.session_pr_turn(&record)))
    }

    /// Whether the user can drag `dragged` into `group`: between Your Turn and
    /// Waiting on Others, and only to the other one.
    pub(super) fn can_move_to_queue_group(&self, dragged: &str, group: QueueGroup) -> bool {
        self.queue_group_of(dragged)
            .is_some_and(|from| from.takes_drops() && group.takes_drops() && from != group)
    }

    /// Puts the session in `group` by the user's own call, until something
    /// happens to it; see `TurnMark`.
    pub(super) fn move_to_queue_group(&self, id: &str, group: QueueGroup) {
        if !self.can_move_to_queue_group(id, group) {
            return;
        }
        let record = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return;
            };
            let pr_id = self
                .session_pr_cache
                .borrow()
                .get(id)
                .map(|pull_request| pull_request.id);
            session.record.turn_mark = Some(TurnMark {
                on_others: group == QueueGroup::WaitingOnOthers,
                at: now_millis(),
                pr_id,
            });
            session.record.clone()
        };
        self.persist_record(record);
        self.refresh_queue();
    }

    /// Lets a group header of the queue take a dragged session.
    fn enable_queue_group_drop(&self, row: &gtk::ListBoxRow, group: QueueGroup) {
        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        target.set_preload(true);
        let motion_workspace = self.clone();
        target.connect_motion(move |target, _, _| {
            let Some(row) = target.widget() else {
                return gtk::gdk::DragAction::empty();
            };
            let allowed = target
                .value()
                .and_then(|value| value.get::<String>().ok())
                .is_some_and(|dragged| motion_workspace.can_move_to_queue_group(&dragged, group));
            if !allowed {
                row.remove_css_class("drop-into");
                return gtk::gdk::DragAction::empty();
            }
            row.add_css_class("drop-into");
            gtk::gdk::DragAction::MOVE
        });
        target.connect_leave(|target| {
            if let Some(row) = target.widget() {
                row.remove_css_class("drop-into");
            }
        });
        let drop_workspace = self.clone();
        target.connect_drop(move |target, value, _, _| {
            if let Some(row) = target.widget() {
                row.remove_css_class("drop-into");
            }
            let Ok(dragged) = value.get::<String>() else {
                return false;
            };
            if !drop_workspace.can_move_to_queue_group(&dragged, group) {
                return false;
            }
            // The move rebuilds the sidebar, which can remove this row mid-drop.
            let workspace = drop_workspace.clone();
            glib::idle_add_local_once(move || workspace.move_to_queue_group(&dragged, group));
            true
        });
        row.add_controller(target);
    }

    /// Shows the queue's extra captions on this window's rows, or hides them
    /// for the project list.
    pub(super) fn show_queue_captions(&self) {
        let is_queue = self.queue.is_queue.get();
        for session in self.sessions.borrow().values() {
            let Some(row) = session.row(self.window_id) else {
                continue;
            };
            let prefix = is_queue
                .then(|| queue_project_prefix(&session.record))
                .flatten();
            row.project_label.set_text(prefix.as_deref().unwrap_or(""));
            row.project_label.set_visible(prefix.is_some());
            let pr = self.session_pr_turn(&session.record);
            let shows_age = is_queue && QueueGroup::of(&session.record, pr).shows_age();
            row.age_label.set_visible(shows_age);
            if shows_age {
                refresh_age_label(&row.age_label, &session.record, pr);
            }
        }
    }

    /// Keeps the shown waiting times current.
    pub(super) fn refresh_age_labels(&self) {
        for session in self.sessions.borrow().values() {
            let rows = session
                .all_rows()
                .filter(|row| row.age_label.is_visible())
                .collect::<Vec<_>>();
            if rows.is_empty() {
                continue;
            }
            let pr = self.session_pr_turn(&session.record);
            for row in rows {
                refresh_age_label(&row.age_label, &session.record, pr);
            }
        }
    }

    /// What the session's own pull request says about whose move it is, when
    /// agtk linked the session to one.
    pub(super) fn session_pr_turn(&self, record: &SessionRecord) -> Option<PrTurn> {
        let cache = self.session_pr_cache.borrow();
        let pull_request = cache.get(&record.id)?;
        let has_unseen_review = record
            .project_root
            .as_deref()
            .and_then(|root| self.pr_attention(root, pull_request.id))
            == Some(PrAttention::Review);
        Some(PrTurn::of(pull_request, has_unseen_review))
    }

    /// Heads one group of the Queue view; the parked group folds.
    pub(super) fn queue_group_header(
        &self,
        group: QueueGroup,
        count: usize,
        is_expanded: bool,
    ) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        row.add_css_class("queue-group");
        let contents = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        contents.add_css_class("dim-label");
        let label = gtk::Label::new(Some(group.title()));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.add_css_class("heading");
        let count_label = gtk::Label::new(Some(&count.to_string()));
        count_label.add_css_class("numeric");
        if group != QueueGroup::Parked {
            contents.append(&label);
            contents.append(&count_label);
            row.set_child(Some(&contents));
            if group.takes_drops() {
                row.set_tooltip_text(Some(if group == QueueGroup::YourTurn {
                    "Drag a session here when it is your move again"
                } else {
                    "Drag a session here while you wait on someone else"
                }));
                self.enable_queue_group_drop(&row, group);
            }
            return row;
        }
        let icon = gtk::Image::from_icon_name(if is_expanded {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        });
        icon.set_pixel_size(14);
        contents.append(&icon);
        contents.append(&label);
        contents.append(&count_label);
        let toggle = gtk::Button::builder()
            .child(&contents)
            .hexpand(true)
            .tooltip_text(if is_expanded {
                "Hide the parked sessions"
            } else {
                "Show the parked sessions"
            })
            .build();
        toggle.add_css_class("flat");
        toggle.update_state(&[gtk::accessible::State::Expanded(Some(is_expanded))]);
        let workspace = self.clone();
        toggle.connect_clicked(move |_| workspace.set_parked_expanded(!is_expanded));
        row.set_child(Some(&toggle));
        row
    }

    /// The sessions waiting on the user that this window lists, longest waiting
    /// first. The pinned session is always in view, so it only counts while
    /// its turn is new or it asks something.
    fn waiting_session_ids(&self) -> Vec<String> {
        let ids = self
            .queue_groups()
            .into_iter()
            .find(|(group, _)| *group == QueueGroup::YourTurn)
            .map(|(_, ids)| ids)
            .unwrap_or_default();
        let sessions = self.sessions.borrow();
        ids.into_iter()
            .filter(|id| {
                !self.is_pinned(id)
                    || sessions.get(id).is_some_and(|session| {
                        matches!(
                            session.record.state,
                            SessionState::Ready | SessionState::Waiting
                        )
                    })
            })
            .collect()
    }

    /// Goes to the session that has waited on the user longest. From one of
    /// those it goes on to the next, so pressing again walks the queue.
    pub(super) fn select_next_waiting_session(&self) {
        if !self.go_to_next_waiting_session() {
            self.show_error("No session is waiting on you");
        }
    }

    fn go_to_next_waiting_session(&self) -> bool {
        let waiting = self.waiting_session_ids();
        if waiting.is_empty() {
            return false;
        }
        let current = self.focused_session_id();
        let index = waiting
            .iter()
            .position(|id| current.as_deref() == Some(id.as_str()))
            .map_or(0, |index| (index + 1) % waiting.len());
        self.show_session(&waiting[index]);
        true
    }

    pub(super) fn load_auto_advance(&self, enabled: bool) {
        self.auto_advance.set(enabled);
        for window in self.all_windows() {
            window.preferences.show_auto_advance(enabled);
        }
    }

    pub(super) fn set_auto_advance(&self, enabled: bool) {
        if self.auto_advance.get() == enabled {
            return;
        }
        self.load_auto_advance(enabled);
        self.save_preference(AUTO_ADVANCE_PREFERENCE, serde_json::json!(enabled));
    }

    /// The user gave the agent in `id` work. With auto-advance on, the window
    /// they did that in goes on to the session that has waited longest.
    pub(super) fn advance_after_input(&self, id: &str) {
        if !self.auto_advance.get() {
            return;
        }
        let is_agent = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| status_ui::is_agent(session.record.kind));
        if !is_agent {
            return;
        }
        for window in self.all_windows() {
            if window.selected_session_id().as_deref() == Some(id)
                && !window.is_pinned(id)
                && window.window.is_active()
            {
                // Once the input has made the session busy, so it left the queue.
                glib::idle_add_local_once(move || {
                    window.go_to_next_waiting_session();
                });
            }
        }
    }

    /// Parks the session, or resumes it when it is parked.
    pub(super) fn toggle_park(&self, id: &str) {
        let parked = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| session.record.is_parked());
        if parked {
            self.resume_exited_session(id);
        } else if let Err(error) = self.park_session(id) {
            self.show_error(error);
        }
    }

    /// Answers `session.park` and `session.unpark`.
    pub(super) fn handle_park_control(&self, pending: PendingRequest) {
        let (session_id, park) = match &pending.request.command {
            ControlCommand::SessionPark(params) => (params.session_id.clone(), true),
            ControlCommand::SessionUnpark(params) => (params.session_id.clone(), false),
            _ => return,
        };
        let record = self
            .sessions
            .borrow()
            .get(&session_id)
            .map(|session| session.record.clone());
        let Some(record) = record else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        if !park {
            if !record.is_parked() {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not resume the session",
                    "the session is not parked".to_owned(),
                );
            } else if record.state != SessionState::Exited {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not resume the session",
                    "its agent is still stopping; try again in a moment".to_owned(),
                );
            } else {
                self.relaunch_agent(&session_id, record.conversation_id, Some(pending));
            }
            return;
        }
        if let Err(error) = self.park_session(&session_id) {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not park the session",
                error.to_owned(),
            );
            return;
        }
        // Queue behind the save, so the caller observes a durable park.
        self.run_io(
            || Ok(()),
            move |workspace, _| {
                let id = pending.request.id.clone();
                let response = workspace
                    .session_summary(&session_id)
                    .and_then(|summary| serde_json::to_value(summary).map_err(|e| e.to_string()));
                let _ = pending.respond(match response {
                    Ok(summary) => ControlResponse::success(id, summary),
                    Err(error) => ControlResponse::failure(
                        id,
                        ErrorCode::InternalError,
                        "Could not report the parked session",
                        Some(serde_json::json!({ "reason": error })),
                    ),
                });
            },
        );
    }

    /// Stops the session's agent and keeps its row to pick up later. The mark
    /// is saved before the agent stops, so after a crash in between agtk still
    /// finds the session parked. Parking a parked session changes nothing.
    pub(super) fn park_session(&self, id: &str) -> Result<(), &'static str> {
        let Some(record) = self.sessions.borrow().get(id).map(|s| s.record.clone()) else {
            return Err("the session is gone");
        };
        if record.is_parked() {
            return Ok(());
        }
        if !can_park(&record) {
            return Err(
                "only a Claude or Codex session whose conversation agtk knows can be parked, \
                 because it resumes from that conversation",
            );
        }
        let parked = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return Err("the session is gone");
            };
            session.record.parked_at = Some(now_millis());
            session.record.clone()
        };
        self.persist_record(parked.clone());
        for window in self.all_windows() {
            if window.is_pinned(id) {
                window.unpin_session(false);
            }
        }
        self.show_park_state(id);
        self.rebuild_sidebar();
        if parked.state != SessionState::Exited {
            self.stop_parked_host(id);
        }
        Ok(())
    }

    /// Stops the host of a parked session. Its row stays: the terminal's end
    /// marks it exited, as for any agent that stops.
    pub(super) fn stop_parked_host(&self, id: &str) {
        let target = self.sessions.borrow().get(id).map(|session| {
            (
                session.record.socket_path.clone(),
                session.control.as_ref().map(UnixStream::try_clone),
            )
        });
        let Some((socket, Some(control))) = target else {
            return;
        };
        self.run_io(
            move || {
                let mut control = control?;
                control.set_write_timeout(Some(Duration::from_secs(1)))?;
                control.write_all(b"K")?;
                let deadline = Instant::now() + Duration::from_secs(2);
                while socket.exists() {
                    if Instant::now() >= deadline {
                        return Err("its session host did not stop".into());
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(())
            },
            |workspace, result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not stop the parked session: {error}"));
                }
            },
        );
    }

    /// Shows on the session's rows whether it is parked or can be.
    pub(super) fn show_park_state(&self, id: &str) {
        let sessions = self.sessions.borrow();
        let Some(session) = sessions.get(id) else {
            return;
        };
        for row in session.all_rows() {
            show_park_controls(row, &session.record);
        }
    }

    /// Fills in when the agents that wait on the user began to, for sessions
    /// saved before agtk kept that: the time of their last answer in their log.
    pub(super) fn backfill_waiting_since(&self) {
        let conversations = self
            .sessions
            .borrow()
            .values()
            .filter(|session| {
                session.record.waiting_since.is_none()
                    && QueueGroup::of(&session.record, None) == QueueGroup::YourTurn
            })
            .filter_map(|session| {
                let provider = AgentProvider::from_kind(session.record.kind)?;
                let conversation = session.record.conversation_id.clone()?;
                Some((session.record.id.clone(), provider, conversation))
            })
            .collect::<Vec<_>>();
        if conversations.is_empty() {
            return;
        }
        let discovery = self.provider_discovery();
        self.run_slow(
            move || {
                let keys = conversations
                    .iter()
                    .map(|(_, provider, conversation)| (*provider, conversation.clone()))
                    .collect::<Vec<_>>();
                let messages = discovery.last_agent_messages(&keys, 1)?;
                Ok(conversations
                    .into_iter()
                    .filter_map(|(id, provider, conversation)| {
                        let at = messages.get(&(provider, conversation))?.timestamp?;
                        Some((id, at))
                    })
                    .collect::<Vec<_>>())
            },
            |workspace, result| {
                let Ok(found) = result else {
                    return;
                };
                let mut changed = Vec::new();
                {
                    let mut sessions = workspace.sessions.borrow_mut();
                    for (id, at) in found {
                        if let Some(session) = sessions.get_mut(&id)
                            && session.record.waiting_since.is_none()
                        {
                            session.record.waiting_since = Some(at);
                            changed.push(session.record.clone());
                        }
                    }
                }
                if changed.is_empty() {
                    return;
                }
                for record in changed {
                    workspace.persist_record(record);
                }
                workspace.refresh_queue();
            },
        );
    }
}

/// The park button and menu item of one row, and its dimmed look while parked.
pub(super) fn show_park_controls(row: &SessionRow, record: &SessionRecord) {
    let parked = record.is_parked();
    let (icon, tooltip, item) = if parked {
        (
            "media-playback-start-symbolic",
            "Resume the parked session",
            "Resume Parked Session",
        )
    } else {
        (
            "media-playback-pause-symbolic",
            "Park the session: stop its agent and keep it for later",
            "Park Session",
        )
    };
    row.park_button.set_visible(parked || can_park(record));
    if row.park_button.icon_name().as_deref() != Some(icon) {
        row.park_button.set_icon_name(icon);
        row.park_button.set_tooltip_text(Some(tooltip));
    }
    if parked {
        row.row.add_css_class("session-parked");
    } else {
        row.row.remove_css_class("session-parked");
    }
    let shown = (row.park_menu.n_items() > 0)
        .then(|| {
            row.park_menu
                .item_attribute_value(0, "label", Some(glib::VariantTy::STRING))
                .and_then(|label| label.get::<String>())
        })
        .flatten();
    let wanted = (parked || can_park(record)).then_some(item);
    if shown.as_deref() != wanted {
        row.park_menu.remove_all();
        if let Some(item) = wanted {
            row.park_menu
                .append_item(&menus::targeted_item(item, "win.session-park", &record.id));
        }
    }
    let title = row_title(record);
    if row.label.text() != title {
        row.label.set_text(&title);
    }
}

fn refresh_age_label(label: &gtk::Label, record: &SessionRecord, pr: Option<PrTurn>) {
    let text = status_ui::elapsed_since(queue_since(record, pr));
    if label.text() != text {
        label.set_text(&text);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PrTurn, QueueGroup, can_park, mark_holds, queue_rank, row_title, turn_mark_after,
        waiting_since_after,
    };
    use crate::azure::AzurePr;
    use crate::persist::{SessionRecord, TurnMark};
    use crate::session::{SessionKind, SessionState};
    use std::path::PathBuf;

    fn agent(id: &str, state: SessionState) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state,
            name: id.to_owned(),
            conversation_id: Some(format!("{id}-conversation")),
            ..SessionRecord::discovered(id, PathBuf::from("/unused"))
        }
    }

    #[test]
    fn sessions_fall_in_groups_by_what_they_wait_for() {
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Ready), None),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Idle), None),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Waiting), None),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Exited), None),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Busy), None),
            QueueGroup::Working
        );
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        assert_eq!(QueueGroup::of(&shell, None), QueueGroup::Terminals);
        let mut parked = agent("p", SessionState::Exited);
        parked.parked_at = Some(5);
        assert_eq!(QueueGroup::of(&parked, None), QueueGroup::Parked);
        for group in QueueGroup::ALL {
            assert_eq!(QueueGroup::parse(group.name()), Some(group));
        }
    }

    #[test]
    fn the_longest_waiting_session_comes_first() {
        let mut recent = agent("recent", SessionState::Ready);
        recent.waiting_since = Some(200);
        recent.position = 0;
        let mut old = agent("old", SessionState::Idle);
        old.waiting_since = Some(100);
        old.position = 1;
        let busy = agent("busy", SessionState::Busy);
        let mut ranks = [&recent, &busy, &old]
            .map(|record| (queue_rank(record, None), record.id.clone()))
            .to_vec();
        ranks.sort();
        let order = ranks.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        assert_eq!(order, ["old", "recent", "busy"]);
    }

    fn own_pr(votes: &[i64]) -> AzurePr {
        serde_json::from_value(serde_json::json!({
            "id": 7, "title": "Fix it", "author": "Me", "isOwnAuthor": true,
            "isDraft": false, "sourceBranch": "fix", "targetBranch": "main",
            "createdAt": 100, "updatedAt": 0, "latestReviewAt": 300,
            "mergeStatus": "succeeded", "reviewerVotes": votes, "unresolvedThreads": 0,
            "url": "https://dev.azure.com/org/project/_git/repo/pullrequest/7"
        }))
        .unwrap()
    }

    #[test]
    fn an_own_pr_out_for_review_waits_on_others_once_the_turn_was_seen() {
        let pr = Some(PrTurn::of(&own_pr(&[]), false));
        assert!(pr.is_some_and(|pr| pr.waits_on_others));
        let seen = agent("a", SessionState::Idle);
        assert_eq!(QueueGroup::of(&seen, pr), QueueGroup::WaitingOnOthers);
        // A new turn, or a question, is the user's to read first.
        let new_turn = agent("a", SessionState::Ready);
        assert_eq!(QueueGroup::of(&new_turn, pr), QueueGroup::YourTurn);
        let asks = agent("a", SessionState::Waiting);
        assert_eq!(QueueGroup::of(&asks, pr), QueueGroup::YourTurn);
        // It waits since the PR's last review activity, when that came later.
        let mut early = agent("a", SessionState::Idle);
        early.waiting_since = Some(200);
        assert_eq!(queue_rank(&early, pr).1, 300);
    }

    #[test]
    fn review_news_a_vote_or_a_closed_pr_hands_the_turn_back() {
        let unseen = PrTurn::of(&own_pr(&[]), true);
        let approved = PrTurn::of(&own_pr(&[10]), false);
        let wants_changes = PrTurn::of(&own_pr(&[-5]), false);
        let mut draft = own_pr(&[]);
        draft.is_draft = true;
        let mut merged = own_pr(&[]);
        merged.status = "completed".to_owned();
        let seen = agent("a", SessionState::Idle);
        for pr in [
            unseen,
            approved,
            wants_changes,
            PrTurn::of(&draft, false),
            PrTurn::of(&merged, false),
        ] {
            assert_eq!(QueueGroup::of(&seen, Some(pr)), QueueGroup::YourTurn);
        }
        // Someone else's PR is not the user's to wait on, nor does it set their wait.
        let mut theirs = own_pr(&[]);
        theirs.is_own_author = false;
        let theirs = Some(PrTurn::of(&theirs, false));
        assert_eq!(QueueGroup::of(&seen, theirs), QueueGroup::YourTurn);
        let mut early = agent("a", SessionState::Idle);
        early.waiting_since = Some(200);
        assert_eq!(queue_rank(&early, theirs).1, 200);
    }

    #[test]
    fn a_dragged_session_waits_until_its_pr_has_news_after_the_drag() {
        let mut review = own_pr(&[]);
        review.is_own_author = false;
        let quiet = Some(PrTurn::of(&review, false));
        let mut session = agent("a", SessionState::Idle);
        session.turn_mark = Some(TurnMark {
            on_others: true,
            at: 400,
            pr_id: Some(7),
        });
        assert_eq!(QueueGroup::of(&session, quiet), QueueGroup::WaitingOnOthers);
        assert_eq!(queue_rank(&session, quiet).1, 400);
        // The author answers after the drag: it is the user's move again.
        review.latest_review_at = 500;
        let answered = Some(PrTurn::of(&review, false));
        assert_eq!(QueueGroup::of(&session, answered), QueueGroup::YourTurn);
        // The PR closed and left the session.
        assert_eq!(QueueGroup::of(&session, None), QueueGroup::YourTurn);
        // Without a PR the mark lasts until the agent moves.
        let mut colleague = agent("b", SessionState::Idle);
        colleague.turn_mark = Some(TurnMark {
            on_others: true,
            at: 400,
            pr_id: None,
        });
        assert_eq!(
            QueueGroup::of(&colleague, None),
            QueueGroup::WaitingOnOthers
        );
        let mark = colleague.turn_mark.as_ref().unwrap();
        assert!(mark_holds(mark, answered));
    }

    #[test]
    fn taking_an_own_pr_back_keeps_it_in_your_turn() {
        let waiting = Some(PrTurn::of(&own_pr(&[]), false));
        let mut session = agent("a", SessionState::Idle);
        session.turn_mark = Some(TurnMark {
            on_others: false,
            at: 400,
            pr_id: Some(7),
        });
        assert_eq!(QueueGroup::of(&session, waiting), QueueGroup::YourTurn);
    }

    #[test]
    fn the_agent_moving_ends_the_users_mark() {
        let mark = Some(TurnMark {
            on_others: true,
            at: 1,
            pr_id: None,
        });
        for state in [
            SessionState::Busy,
            SessionState::Running,
            SessionState::Ready,
            SessionState::Waiting,
        ] {
            assert_eq!(turn_mark_after(state, mark), None);
        }
        // Looking at the session turns Ready into Idle: that is no move.
        assert_eq!(turn_mark_after(SessionState::Idle, mark), mark);
        assert_eq!(turn_mark_after(SessionState::Exited, mark), mark);
    }

    #[test]
    fn work_restarts_the_wait_and_looking_leaves_it() {
        let finished = waiting_since_after(SessionState::Busy, SessionState::Ready, None, 10);
        assert_eq!(finished, Some(10));
        let viewed = waiting_since_after(SessionState::Ready, SessionState::Idle, finished, 20);
        assert_eq!(viewed, Some(10));
        let asked = waiting_since_after(SessionState::Busy, SessionState::Waiting, None, 30);
        assert_eq!(asked, Some(30));
        assert_eq!(
            waiting_since_after(SessionState::Idle, SessionState::Busy, viewed, 40),
            None
        );
        assert_eq!(
            waiting_since_after(SessionState::Busy, SessionState::Exited, Some(7), 50),
            Some(7)
        );
        assert_eq!(
            waiting_since_after(SessionState::Reconnecting, SessionState::Idle, Some(7), 60),
            Some(7)
        );
    }

    #[test]
    fn only_an_agent_with_a_known_conversation_can_be_parked() {
        assert!(can_park(&agent("a", SessionState::Idle)));
        let mut unknown = agent("a", SessionState::Idle);
        unknown.conversation_id = None;
        assert!(!can_park(&unknown));
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        assert!(!can_park(&shell));
    }

    #[test]
    fn the_title_says_why_nothing_runs() {
        assert_eq!(row_title(&agent("a", SessionState::Idle)), "a");
        assert_eq!(row_title(&agent("a", SessionState::Exited)), "a (exited)");
        let mut parked = agent("a", SessionState::Exited);
        parked.parked_at = Some(1);
        assert_eq!(row_title(&parked), "a (parked)");
    }
}
