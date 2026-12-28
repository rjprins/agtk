//! The shelf: projects the user does not work on now. Their sessions stop, and
//! nothing of them shows until they come back as they were. See
//! docs/decisions/0015-shelf.md.

use std::path::Path;
use std::time::Instant;

use super::*;
use crate::persist::{ShelvedSession, now_millis};
use crate::providers::AgentProvider;

/// How long to wait for sessions that still stop when their project comes back.
const STOPPING_TIMEOUT: Duration = Duration::from_secs(5);
const STOPPING_INTERVAL: Duration = Duration::from_millis(50);

/// Someone tried to start a session in a project on the shelf.
#[derive(Debug)]
pub(super) struct ShelvedProject(String);

impl ShelvedProject {
    pub(super) fn new(root: &Path) -> Self {
        Self(projects_ui::project_name(&root.to_string_lossy()))
    }
}

impl std::fmt::Display for ShelvedProject {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} is shelved; bring it back first", self.0)
    }
}

impl std::error::Error for ShelvedProject {}

/// What the user loses when a project goes on the shelf now, by session name.
#[derive(Debug, Default, PartialEq, Eq)]
struct Losses {
    /// Agents in the middle of a turn, or with work running in the background.
    at_work: Vec<String>,
    /// Sessions without a conversation to resume, such as shells.
    start_anew: Vec<String>,
}

impl Losses {
    fn is_empty(&self) -> bool {
        self.at_work.is_empty() && self.start_anew.is_empty()
    }

    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.at_work.is_empty() {
            let (agents, stop) = match self.at_work.len() {
                1 => (
                    "1 agent is".to_owned(),
                    "It stops, and keeps its conversation",
                ),
                count => (
                    format!("{count} agents are"),
                    "They stop, and keep their conversations",
                ),
            };
            parts.push(format!(
                "{agents} at work: {}. {stop}. Once the project is back, you say when to go on.",
                self.at_work.join(", ")
            ));
        }
        if !self.start_anew.is_empty() {
            let start = match self.start_anew.len() {
                1 => "1 session starts".to_owned(),
                count => format!("{count} sessions start"),
            };
            parts.push(format!(
                "{start} anew when the project comes back, without what runs or shows there now: {}.",
                self.start_anew.join(", ")
            ));
        }
        parts.join("\n\n")
    }
}

/// What a shelved project's row says: what came in since, and what it holds.
fn shelf_caption(updates: usize, due: usize, open: usize, parked: usize) -> String {
    let mut parts = Vec::new();
    match updates {
        0 => {}
        1 => parts.push("1 update on your PRs".to_owned()),
        count => parts.push(format!("{count} updates on your PRs")),
    }
    match due {
        0 => {}
        1 => parts.push("1 parked session is due".to_owned()),
        count => parts.push(format!("{count} parked sessions are due")),
    }
    if open > 0 {
        parts.push(format!("{open} open"));
    }
    if parked > 0 {
        parts.push(format!("{parked} parked"));
    }
    parts.join(" · ")
}

impl Workspace {
    pub(super) fn record_is_shelved(&self, record: &SessionRecord) -> bool {
        record
            .project_root
            .as_ref()
            .is_some_and(|root| self.projects.borrow().is_shelved(root))
    }

    /// Whether the session's project is on the shelf.
    pub(super) fn is_shelved(&self, id: &str) -> bool {
        self.sessions
            .borrow()
            .get(id)
            .is_some_and(|session| self.record_is_shelved(&session.record))
    }

    /// Whether this window keeps the session out of view: focus mode does, or
    /// its project is on the shelf.
    pub(super) fn hides(&self, id: &str) -> bool {
        self.is_shelved(id) || self.focus_hides(id)
    }

    /// Like `is_shelved` for a root as Azure DevOps projects have it, with
    /// links in the path resolved.
    pub(super) fn is_shelved_checkout(&self, root: &Path) -> bool {
        let shelved = self
            .projects
            .borrow()
            .projects
            .iter()
            .filter(|(_, settings)| settings.shelved_at.is_some())
            .map(|(root, _)| azure_ui::pr_cache_key(Path::new(root)))
            .collect::<Vec<_>>();
        !shelved.is_empty() && shelved.contains(&azure_ui::pr_cache_key(root))
    }

    /// The projects the user works on or may start on: all but the shelved ones.
    pub(super) fn projects_off_shelf(&self) -> Vec<crate::control::ProjectSummary> {
        let mut projects = self.project_summaries();
        projects.retain(|project| project.shelved_at.is_none());
        projects
    }

    /// The sessions of the project that `keep` holds for.
    fn project_session_ids(&self, root: &str, keep: impl Fn(&SessionView) -> bool) -> Vec<String> {
        self.sessions
            .borrow()
            .values()
            .filter(|session| {
                session.record.project_root.as_deref() == Some(Path::new(root)) && keep(session)
            })
            .map(|session| session.record.id.clone())
            .collect()
    }

    fn shelving_losses(&self, root: &str) -> Losses {
        let sessions = self.sessions.borrow();
        let mut members = sessions
            .values()
            .filter(|session| {
                session.record.project_root.as_deref() == Some(Path::new(root))
                    && session.record.state != SessionState::Exited
                    && !session.record.is_parked()
            })
            .collect::<Vec<_>>();
        members.sort_by_key(|session| session.record.position);
        let mut losses = Losses::default();
        for session in members {
            let record = &session.record;
            if status_ui::is_agent(record.kind) && !agents_ui::restart_loses_nothing(session) {
                losses.at_work.push(record.name.clone());
            }
            if AgentProvider::from_kind(record.kind).is_none() {
                losses.start_anew.push(record.name.clone());
            }
        }
        losses
    }

    /// Shelves the project, and asks first when that stops work or loses something.
    pub(super) fn ask_to_shelve_project(&self, root: &str) {
        let losses = self.shelving_losses(root);
        if losses.is_empty() {
            self.shelve_project(root, None);
            return;
        }
        let dialog = adw::AlertDialog::new(
            Some(&format!("Shelve {}?", projects_ui::project_name(root))),
            Some(&losses.describe()),
        );
        dialog.set_body_use_markup(false);
        dialog.add_responses(&[("cancel", "_Cancel"), ("shelve", "_Shelve")]);
        dialog.set_response_appearance("shelve", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let workspace = self.clone();
        let root = root.to_owned();
        dialog.connect_response(Some("shelve"), move |_, _| {
            workspace.shelve_project(&root, None);
        });
        dialog.present(Some(&self.window));
    }

    /// Answers `project.shelve` and `project.unshelve`.
    pub(super) fn handle_shelf_control(&self, pending: PendingRequest) {
        let (root, shelve, force) = match &pending.request.command {
            ControlCommand::ProjectShelve(params) => (params.root.clone(), true, params.force),
            ControlCommand::ProjectUnshelve(params) => (params.root.clone(), false, false),
            _ => return,
        };
        let root = root.to_string_lossy().into_owned();
        let project = self
            .project_summaries()
            .into_iter()
            .find(|project| project.root == root);
        let Some(project) = project else {
            self.report_failure(
                Some(pending),
                ErrorCode::InvalidParams,
                "No project is listed with that root",
                root,
            );
            return;
        };
        if !shelve {
            if project.shelved_at.is_none() {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not bring the project back",
                    "it is not shelved".to_owned(),
                );
                return;
            }
            self.bring_back_project(&root, Some(pending));
            return;
        }
        let losses = self.shelving_losses(&root);
        if !force && !losses.is_empty() {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Shelving the project now stops work or loses something; force does it anyway",
                losses.describe(),
            );
            return;
        }
        self.shelve_project(&root, Some(pending));
    }

    /// Stops the project's sessions and hides all of it. Each session that ran
    /// gets a mark, so that it starts again when the project comes back, and the
    /// parked and exited ones stay as they are. The marks and the project are
    /// saved before anything stops, so a crash in between loses nothing.
    fn shelve_project(&self, root: &str, pending: Option<PendingRequest>) {
        if self.store.borrow().is_none() {
            self.report_projects_loading(pending);
            return;
        }
        if self.projects.borrow().is_shelved(Path::new(root)) {
            self.save_projects(pending);
            return;
        }
        // One that still has its mark was about to start again.
        let ran = self.project_session_ids(root, |session| {
            let record = &session.record;
            !record.is_parked()
                && (record.state != SessionState::Exited || record.shelved.is_some())
        });
        self.projects
            .borrow_mut()
            .set_shelved(root, Some(now_millis()));
        self.mark_shelved(&ran);
        self.save_projects(pending);
        for window in self.all_windows() {
            if window
                .pinned_session_id()
                .is_some_and(|id| self.is_shelved(&id))
            {
                window.unpin_session(false);
            }
        }
        self.show_shelf_change(root);
        self.stop_hosts(&ran);
        self.offer_to_bring_back(
            &format!("Shelved {}", projects_ui::project_name(root)),
            root,
        );
    }

    fn mark_shelved(&self, ids: &[String]) {
        for id in ids {
            let record = {
                let mut sessions = self.sessions.borrow_mut();
                let Some(session) = sessions.get_mut(id) else {
                    continue;
                };
                let record = &mut session.record;
                let is_at_work = status_ui::is_agent(record.kind)
                    && matches!(record.state, SessionState::Busy | SessionState::Waiting);
                record.shelved.get_or_insert(if is_at_work {
                    ShelvedSession::AtWork
                } else {
                    ShelvedSession::AtRest
                });
                record.clone()
            };
            self.persist_record(record);
        }
    }

    /// Lists, tabs, boards, counts and the selection of every window follow a
    /// project that went on the shelf or came off it.
    fn show_shelf_change(&self, root: &str) {
        // Rebuilds the sidebars too.
        self.update_pr_indicator();
        for window in self.all_windows() {
            window.render_workspace_tabs();
            if window
                .selected_session_id()
                .is_some_and(|id| window.hides(&id))
            {
                window.select_another_session(None);
            }
            if self.projects.borrow().is_shelved(Path::new(root))
                && window.visible_board().as_deref() == Some(root)
            {
                window.leave_board();
            }
        }
        self.render_pr_updates();
    }

    /// Shows the project again, and starts the sessions that ran when it went
    /// on the shelf.
    pub(super) fn bring_back_project(&self, root: &str, pending: Option<PendingRequest>) {
        if self.store.borrow().is_none() {
            self.report_projects_loading(pending);
            return;
        }
        if !self.projects.borrow().is_shelved(Path::new(root)) {
            return;
        }
        self.projects.borrow_mut().set_shelved(root, None);
        self.save_projects(pending);
        self.show_shelf_change(root);
        let ran = self.project_session_ids(root, |session| session.record.shelved.is_some());
        let name = projects_ui::project_name(root);
        self.overlay.add_toast(plain_toast(&match ran.len() {
            0 => format!("{name} is back"),
            1 => format!("{name} is back. 1 session starts again"),
            count => format!("{name} is back. {count} sessions start again"),
        }));
        self.start_from_shelf(root.to_owned(), ran, Instant::now() + STOPPING_TIMEOUT);
    }

    /// Starts the sessions again once each has stopped: a project can come back
    /// while they still do.
    fn start_from_shelf(&self, root: String, ids: Vec<String>, deadline: Instant) {
        if self.projects.borrow().is_shelved(Path::new(&root)) {
            // Shelved again. The sessions kept their marks.
            return;
        }
        let is_stopping = {
            let sessions = self.sessions.borrow();
            ids.iter()
                .filter_map(|id| sessions.get(id))
                .any(|session| session.record.state != SessionState::Exited)
        };
        if is_stopping && Instant::now() < deadline {
            let workspace = self.clone();
            glib::timeout_add_local_once(STOPPING_INTERVAL, move || {
                workspace.start_from_shelf(root, ids, deadline);
            });
            return;
        }
        let now = now_millis();
        let mut stopped = Vec::new();
        let mut running = Vec::new();
        {
            let mut sessions = self.sessions.borrow_mut();
            for id in ids {
                let Some(session) = sessions.get_mut(&id) else {
                    continue;
                };
                if session.record.state == SessionState::Exited {
                    session.record.mark_cut_off_by_shelf(now);
                    stopped.push(id);
                } else {
                    // Its host never stopped, so it simply goes on.
                    session.record.shelved = None;
                    running.push(session.record.clone());
                }
            }
        }
        for record in running {
            self.persist_record(record);
        }
        self.start_stopped_sessions(stopped);
    }

    /// A session whose launch was under way when its project went on the shelf
    /// joins the others there.
    pub(super) fn shelve_late_session(&self, id: &str) {
        if self.is_shelved(id) {
            let ids = [id.to_owned()];
            self.mark_shelved(&ids);
            self.stop_hosts(&ids);
        }
    }

    /// Says something about a shelved project, with a button that brings it back.
    pub(super) fn offer_to_bring_back(&self, message: &str, root: &str) {
        let toast = plain_toast(message);
        toast.set_button_label(Some("Bring Back"));
        let workspace = self.clone();
        let root = root.to_owned();
        toast.connect_button_clicked(move |_| workspace.bring_back_project(&root, None));
        self.overlay.add_toast(toast);
    }

    /// The caption of the project's row under Shelved.
    pub(super) fn shelved_project_caption(&self, root: &str) -> String {
        let shelved_at = self
            .projects
            .borrow()
            .get(root)
            .shelved_at
            .unwrap_or_default();
        let now = now_millis();
        let updates = self
            .project_pr_updates(Path::new(root))
            .iter()
            .filter(|update| update.on_own_pr && update.at > shelved_at)
            .count();
        let is_due = |session: &SessionView| {
            session
                .record
                .parked_until
                .is_some_and(|until| until > shelved_at && until <= now)
        };
        shelf_caption(
            updates,
            self.project_session_ids(root, is_due).len(),
            self.project_session_ids(root, |session| session.record.shelved.is_some())
                .len(),
            self.project_session_ids(root, |session| session.record.is_parked())
                .len(),
        )
    }

    /// Heads the shelved projects. It starts folded each time agtk starts: the
    /// shelf is for what the user does not want to see.
    pub(super) fn shelved_projects_header(
        &self,
        count: usize,
        is_expanded: bool,
    ) -> gtk::ListBoxRow {
        let tooltip = if is_expanded {
            "Hide the projects you shelved"
        } else {
            "Show the projects you shelved"
        };
        let workspace = self.clone();
        projects_ui::folding_header("Shelved", count, is_expanded, tooltip, move || {
            workspace.shelved_projects_expanded.set(!is_expanded);
            workspace.window_rebuild_sidebar();
        })
    }

    pub(super) fn shelved_project_row(&self, root: &str, caption: &str) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.add_css_class("shelved-project");
        let icon = gtk::Image::from_icon_name("folder-symbolic");
        icon.add_css_class("dim-label");
        let texts = gtk::Box::new(gtk::Orientation::Vertical, 0);
        texts.set_hexpand(true);
        texts.set_valign(gtk::Align::Center);
        let line = |text: &str| {
            let label = gtk::Label::new(Some(text));
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label
        };
        texts.append(&line(&projects_ui::project_name(root)));
        if !caption.is_empty() {
            let caption = line(caption);
            caption.add_css_class("caption");
            caption.add_css_class("dim-label");
            texts.append(&caption);
        }
        texts.set_tooltip_text(Some(&format!("{root}\n{caption}")));
        content.append(&icon);
        content.append(&texts);
        content.append(&self.bring_back_button(root));
        row.set_child(Some(&content));
        row
    }

    /// In the Start menu, so a project can go on the shelf from the queue too.
    /// One without sessions shows nothing already, so its button only keeps the
    /// others in line.
    pub(super) fn shelve_button(&self, project: &crate::control::ProjectSummary) -> gtk::Button {
        let button = gtk::Button::builder()
            .icon_name("folder-download-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Shelve: stop its sessions and hide the project")
            .build();
        button.add_css_class("flat");
        if !project.is_active {
            button.set_opacity(0.0);
            button.set_sensitive(false);
        }
        let workspace = self.clone();
        let root = project.root.clone();
        button.connect_clicked(move |_| workspace.ask_to_shelve_project(&root));
        button
    }

    pub(super) fn bring_back_button(&self, root: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .label("Bring Back")
            .valign(gtk::Align::Center)
            .tooltip_text("Show the project again, and start the sessions that ran")
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = root.to_owned();
        button.connect_clicked(move |_| {
            // Leave the click first: the change replaces this row.
            let (workspace, root) = (workspace.clone(), root.clone());
            glib::idle_add_local_once(move || workspace.bring_back_project(&root, None));
        });
        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shelved_project_says_what_came_in_before_what_it_holds() {
        assert_eq!(shelf_caption(0, 0, 0, 0), "");
        assert_eq!(shelf_caption(0, 0, 4, 3), "4 open · 3 parked");
        assert_eq!(
            shelf_caption(2, 1, 0, 3),
            "2 updates on your PRs · 1 parked session is due · 3 parked"
        );
    }

    #[test]
    fn the_question_before_shelving_names_what_stops_and_what_starts_anew() {
        let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
        assert!(Losses::default().is_empty());
        let one = Losses {
            at_work: names(&["Fix the build"]),
            start_anew: Vec::new(),
        };
        assert_eq!(
            one.describe(),
            "1 agent is at work: Fix the build. It stops, and keeps its conversation. Once the \
             project is back, you say when to go on."
        );
        let more = Losses {
            at_work: names(&["a", "b"]),
            start_anew: names(&["Shell 1"]),
        };
        assert_eq!(
            more.describe(),
            "2 agents are at work: a, b. They stop, and keep their conversations. Once the \
             project is back, you say when to go on.\n\n1 session starts anew when the project \
             comes back, without what runs or shows there now: Shell 1."
        );
    }
}
