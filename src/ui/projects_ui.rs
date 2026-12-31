use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::*;
use crate::projects::ProjectSettings;
use queue_ui::{QueueGroup, QueueItem};

pub(super) const INACTIVE_PROJECTS_PREFERENCE: &str = "inactiveProjectsExpanded";

impl Workspace {
    pub(super) fn load_projects(&self, preferences: ProjectPreferences) {
        *self.projects.borrow_mut() = preferences;
        self.rebuild_sidebar();
    }

    pub(super) fn set_project_preferences(
        &self,
        root: String,
        is_pinned: Option<bool>,
        is_collapsed: Option<bool>,
        pending: Option<PendingRequest>,
    ) {
        // A change before the workspace loads would be replaced by the saved settings.
        if self.store.borrow().is_none() {
            self.report_projects_loading(pending);
            return;
        }
        self.projects
            .borrow_mut()
            .set(&root, is_pinned, is_collapsed);
        self.rebuild_sidebar();
        self.save_projects(pending);
    }

    pub(super) fn toggle_project_remote_control(&self, root: &str) {
        if self.store.borrow().is_none() {
            self.report_projects_loading(None);
            return;
        }
        let enabled = !self.projects.borrow().get(root).remote_control;
        self.projects.borrow_mut().set_remote_control(root, enabled);
        self.rebuild_sidebar();
        self.save_projects(None);
    }

    /// Lists the project a session runs in, so it stays listed once its sessions close.
    pub(super) fn remember_project(&self, root: Option<&Path>) {
        let Some(root) = root else {
            return;
        };
        if self
            .projects
            .borrow_mut()
            .remember(root.to_string_lossy().as_ref())
        {
            self.save_projects(None);
        }
    }

    /// Forgets a project without sessions, so Inactive Projects no longer lists it.
    pub(super) fn remove_project(&self, root: &str, pending: Option<PendingRequest>) {
        if self.store.borrow().is_none() {
            self.report_projects_loading(pending);
            return;
        }
        let has_sessions = self.sessions.borrow().values().any(|session| {
            session
                .record
                .project_root
                .as_ref()
                .is_some_and(|project| project.to_string_lossy() == root)
        });
        if has_sessions {
            self.report_failure(
                pending,
                ErrorCode::OperationRefused,
                "Could not remove project",
                format!("{root} still has sessions; close them first"),
            );
            return;
        }
        if !self.projects.borrow_mut().remove(root) {
            self.report_failure(
                pending,
                ErrorCode::InvalidParams,
                "No project is listed with that root",
                root.to_owned(),
            );
            return;
        }
        self.rebuild_sidebar();
        self.save_projects(pending);
    }

    fn set_inactive_projects_expanded(&self, expanded: bool) {
        self.inactive_projects_expanded.set(expanded);
        self.save_window_preference(INACTIVE_PROJECTS_PREFERENCE, serde_json::json!(expanded));
        self.window_rebuild_sidebar();
    }

    /// Whether this window shows the project collapsed. A further window keeps
    /// its own set; the main window uses the saved project setting.
    fn project_collapsed(&self, root: &str, saved: bool) -> bool {
        match self.collapsed_projects.borrow().as_ref() {
            Some(collapsed) => collapsed.contains(root),
            None => saved,
        }
    }

    fn set_project_collapsed(&self, root: String, collapsed: bool) {
        if let Some(own) = self.collapsed_projects.borrow_mut().as_mut() {
            if collapsed {
                own.insert(root);
            } else {
                own.remove(&root);
            }
        } else {
            self.set_project_preferences(root, None, Some(collapsed), None);
            return;
        }
        self.window_rebuild_sidebar();
    }

    /// Starts a further window with the projects collapsed as in `source`.
    pub(super) fn copy_project_collapse_from(&self, source: &Workspace) {
        let collapsed = source
            .project_summaries()
            .into_iter()
            .filter(|project| source.project_collapsed(&project.root, project.is_collapsed))
            .map(|project| project.root)
            .collect();
        *self.collapsed_projects.borrow_mut() = Some(collapsed);
        self.inactive_projects_expanded
            .set(source.inactive_projects_expanded.get());
    }

    pub(super) fn report_projects_loading(&self, pending: Option<PendingRequest>) {
        self.report_failure(
            pending,
            ErrorCode::InternalError,
            "Workspace is loading",
            "project settings are not available yet".to_owned(),
        );
    }

    /// Saves the projects as they are now, then answers `pending` with all of them.
    pub(super) fn save_projects(&self, pending: Option<PendingRequest>) {
        let Some(store) = self.store.borrow().clone() else {
            self.report_projects_loading(pending);
            return;
        };
        let value = match serde_json::to_value(&*self.projects.borrow()) {
            Ok(value) => value,
            Err(error) => {
                self.report_launch_failure(
                    pending,
                    "Could not encode project settings",
                    error.to_string(),
                );
                return;
            }
        };
        self.run_io(
            move || store.set_preference("projects", &value),
            move |workspace, result| match result {
                Ok(()) => {
                    if let Some(pending) = pending {
                        let id = pending.request.id.clone();
                        match serde_json::to_value(workspace.project_summaries()) {
                            Ok(projects) => {
                                let _ = pending.respond(ControlResponse::success(
                                    id,
                                    serde_json::json!({ "projects": projects }),
                                ));
                            }
                            Err(error) => respond_failure(
                                pending,
                                ErrorCode::InternalError,
                                "Could not describe projects",
                                Some(serde_json::json!({ "reason": error.to_string() })),
                            ),
                        }
                    }
                }
                Err(error) => workspace.report_launch_failure(
                    pending,
                    "Could not save project settings",
                    error.to_string(),
                ),
            },
        );
    }

    /// Every listed project and every project with sessions, the active ones first.
    pub(super) fn project_summaries(&self) -> Vec<crate::control::ProjectSummary> {
        let preferences = self.projects.borrow();
        let with_sessions = self
            .sessions
            .borrow()
            .values()
            .filter_map(|session| session.record.project_root.as_ref())
            .map(|root| root.to_string_lossy().to_string())
            .collect::<BTreeSet<_>>();
        let roots = preferences
            .projects
            .keys()
            .chain(&with_sessions)
            .collect::<BTreeSet<_>>();
        let mut projects = roots
            .into_iter()
            .map(|root| {
                let settings = preferences.get(root);
                crate::control::ProjectSummary {
                    name: project_name(root),
                    root: root.clone(),
                    is_pinned: settings.is_pinned,
                    is_collapsed: settings.is_collapsed,
                    is_active: settings.shelved_at.is_none()
                        && (settings.is_pinned || with_sessions.contains(root)),
                    shelved_at: settings.shelved_at,
                }
            })
            .collect::<Vec<_>>();
        projects.sort_by(project_order);
        projects
    }

    pub(super) fn worktree_group_summaries(&self) -> Vec<crate::control::WorktreeGroupSummary> {
        let mut groups = BTreeMap::<(String, String), Vec<String>>::new();
        for (id, session) in self.sessions.borrow().iter() {
            let (Some(project), Some(worktree)) = (
                session.record.project_root.as_ref(),
                session.record.worktree_path.as_ref(),
            ) else {
                continue;
            };
            groups
                .entry((
                    project.to_string_lossy().to_string(),
                    worktree.to_string_lossy().to_string(),
                ))
                .or_default()
                .push(id.clone());
        }
        groups
            .into_iter()
            .map(|((project_root, path), mut session_ids)| {
                session_ids.sort();
                crate::control::WorktreeGroupSummary {
                    project_root,
                    branch: project_name(&path),
                    path,
                    session_ids,
                }
            })
            .collect()
    }

    pub(super) fn bind_sidebar_model(&self) {
        let workspace = self.clone();
        self.list
            .bind_model(Some(&self.sidebar_model), move |item| {
                let key = item
                    .downcast_ref::<gtk::StringObject>()
                    .map(|key| key.string().to_string())
                    .unwrap_or_default();
                workspace.sidebar_row(&key).upcast()
            });
        let workspace = self.clone();
        self.inactive_list
            .bind_model(Some(&self.inactive_sidebar_model), move |item| {
                let key = item
                    .downcast_ref::<gtk::StringObject>()
                    .map(|key| key.string().to_string())
                    .unwrap_or_default();
                workspace.sidebar_row(&key).upcast()
            });
    }

    /// Builds the row for a key; session rows are the long-lived rows the sessions own.
    fn sidebar_row(&self, key: &str) -> gtk::ListBoxRow {
        match SidebarKey::parse(key) {
            Some(SidebarKey::Session(id)) => {
                self.session_row(id).map(|row| row.row).unwrap_or_default()
            }
            Some(SidebarKey::Ask { session, ask }) => self.ask_row(session, ask),
            Some(SidebarKey::Project {
                root,
                name,
                settings,
                pr_attention,
                has_open_board,
            }) => self.project_header(root, name, settings, pr_attention, has_open_board),
            Some(SidebarKey::Inactive { count, is_expanded }) => {
                self.inactive_projects_header(count, is_expanded)
            }
            Some(SidebarKey::InactiveProject(root)) => self.inactive_project_row(root),
            Some(SidebarKey::Shelved { count, is_expanded }) => {
                self.shelved_projects_header(count, is_expanded)
            }
            Some(SidebarKey::ShelvedProject { root, caption }) => {
                self.shelved_project_row(root, caption)
            }
            Some(SidebarKey::QueueGroup {
                group,
                count,
                is_expanded,
            }) => self.queue_group_header(group, count, is_expanded),
            Some(SidebarKey::Other) | None => group_label("Other"),
        }
    }

    pub(super) fn rebuild_sidebar(&self) {
        for window in self.all_windows() {
            window.window_rebuild_sidebar();
        }
    }

    /// This window's part of `rebuild_sidebar`.
    pub(super) fn window_rebuild_sidebar(&self) {
        let projects = self.project_summaries();
        self.menus.worktrees.set_enabled(!projects.is_empty());
        let (shelved, projects): (Vec<_>, Vec<_>) = projects
            .into_iter()
            .partition(|project| project.shelved_at.is_some());
        let (projects, inactive): (Vec<_>, Vec<_>) =
            projects.into_iter().partition(|project| project.is_active);
        let roots = projects
            .iter()
            .map(|project| project.root.clone())
            .collect::<Vec<_>>();
        let mut keys = Vec::new();
        let focus_active = self.focus_is_active();
        let is_queue = self.queue.is_queue.get();
        let visible_board = self.visible_board();
        // Focus mode and the shelf leave rows out, and with them their is_visible.
        for session in self.sessions.borrow().values() {
            if self.hides(&session.record.id)
                && let Some(row) = session.row(self.window_id)
            {
                row.row.set_visible(false);
            }
        }
        if is_queue {
            keys = self.queue_sidebar_keys();
        } else {
            let sessions = self.sessions.borrow();
            let shows = |session: &&SessionView| !self.hides(&session.record.id);
            for project in projects {
                let members = sessions
                    .values()
                    .filter(|session| {
                        session.record.project_root.as_ref().is_some_and(|root| {
                            root.to_string_lossy().as_ref() == project.root.as_str()
                        })
                    })
                    .collect::<Vec<_>>();
                let had_members = !members.is_empty();
                let mut project_sessions = members.into_iter().filter(shows).collect::<Vec<_>>();
                // In focus mode a project shows only for the sessions in focus,
                // and it leaves a window once another window's focus holds them all.
                if project_sessions.is_empty() && (focus_active || had_members) {
                    continue;
                }
                let is_collapsed = self.project_collapsed(&project.root, project.is_collapsed);
                let settings = ProjectSettings {
                    is_pinned: project.is_pinned,
                    is_collapsed,
                    ..self.projects.borrow().get(&project.root)
                };
                keys.push(SidebarKey::project_key(
                    &project.root,
                    &project.name,
                    settings,
                    self.project_pr_attention(&project.root),
                    visible_board.as_deref() == Some(&*project.root),
                ));
                project_sessions.sort_by_key(|session| session.record.position);
                for session in project_sessions {
                    if let Some(row) = session.row(self.window_id) {
                        row.row.set_visible(!is_collapsed);
                    }
                    keys.push(SidebarKey::session_key(&session.record.id));
                }
            }
            let mut ungrouped = sessions
                .values()
                .filter(|session| session.record.project_root.is_none())
                .filter(shows)
                .collect::<Vec<_>>();
            if !ungrouped.is_empty() {
                keys.push(SidebarKey::OTHER.to_owned());
                ungrouped.sort_by_key(|session| session.record.position);
                for session in ungrouped {
                    if let Some(row) = session.row(self.window_id) {
                        row.row.set_visible(true);
                    }
                    keys.push(SidebarKey::session_key(&session.record.id));
                }
            }
        }
        self.show_queue_captions();
        let mut inactive_keys = Vec::new();
        if !shelved.is_empty() && !focus_active && !is_queue {
            let is_expanded = self.shelved_projects_expanded.get();
            inactive_keys.push(SidebarKey::shelved_key(shelved.len(), is_expanded));
            if is_expanded {
                inactive_keys.extend(shelved.iter().map(|project| {
                    let caption = self.shelved_project_caption(&project.root);
                    SidebarKey::shelved_project_key(&project.root, &caption)
                }));
            }
        }
        if !inactive.is_empty() && !focus_active && !is_queue {
            let is_expanded = self.inactive_projects_expanded.get();
            inactive_keys.push(SidebarKey::inactive_key(inactive.len(), is_expanded));
            if is_expanded {
                inactive_keys.extend(
                    inactive
                        .iter()
                        .map(|project| SidebarKey::inactive_project_key(&project.root)),
                );
            }
        }
        self.splice_sidebar(&keys);
        self.splice_inactive_sidebar(&inactive_keys);
        self.drop_ask_rows();

        self.refresh_focus_banner();
        self.highlight_selected_session();
        self.refresh_launch_project_choices();
        self.refresh_board_controls();
        self.refresh_ask_panel();
        if self.has_unchecked_projects(&roots) {
            self.poll_pull_requests();
        }
    }

    /// Selects the row that stands for the session in view.
    pub(super) fn highlight_selected_session(&self) {
        let selected = self
            .selected_session_id()
            .filter(|id| self.visible_board().is_none() && !self.hides(id))
            .and_then(|id| self.listed_row_of(&id));
        if let Some(row) = selected
            && self.list.selected_row().as_ref() != Some(&row)
        {
            // Only the highlight comes back: the session is already the selected one.
            self.suppress_session_activation.set(true);
            self.list.select_row(Some(&row));
            self.suppress_session_activation.set(false);
        }
    }

    /// Whether a dragged session may land on `target`: anywhere in its own
    /// group, or in another project it can join.
    pub(super) fn can_move_session(&self, dragged: &str, target: &str) -> bool {
        // The queue keeps its own order.
        if self.queue.is_queue.get() {
            return false;
        }
        let sessions = self.sessions.borrow();
        let (Some(dragged), Some(target)) = (sessions.get(dragged), sessions.get(target)) else {
            return false;
        };
        dragged.record.project_root == target.record.project_root
            || target
                .record
                .project_root
                .as_deref()
                .is_some_and(|root| can_join_project(&dragged.record, root))
    }

    /// Whether dropping `dragged` on the row of the project at `root` moves it there.
    pub(super) fn can_move_session_to_project(&self, dragged: &str, root: &Path) -> bool {
        self.sessions
            .borrow()
            .get(dragged)
            .is_some_and(|session| can_join_project(&session.record, root))
    }

    /// Moves `dragged` before or after `target`, into `target`'s project if it
    /// was in another, and saves the result.
    pub(super) fn move_session(&self, dragged: &str, target: &str, before: bool) -> bool {
        if !self.can_move_session(dragged, target) {
            return false;
        }
        let (joined, changed) = {
            let mut sessions = self.sessions.borrow_mut();
            let root = sessions[target].record.project_root.clone();
            let Some(session) = sessions.get_mut(dragged) else {
                return false;
            };
            let joined = session.record.project_root != root;
            session.record.project_root = root.clone();
            let mut group = sessions
                .values()
                .filter(|session| session.record.project_root == root)
                .map(|session| (session.record.id.clone(), session.record.position))
                .collect::<Vec<_>>();
            group.sort_by(|left, right| (left.1, &left.0).cmp(&(right.1, &right.0)));
            let changed = super::sidebar::reordered_positions(&group, dragged, target, before);
            (joined, changed)
        };
        if changed.is_empty() && !joined {
            return true;
        }
        self.save_moved_sessions(changed, joined.then_some(dragged));
        true
    }

    /// Moves `dragged` to the end of the project at `root` and saves it.
    pub(super) fn move_session_to_project(&self, dragged: &str, root: &Path) -> bool {
        if !self.can_move_session_to_project(dragged, root) {
            return false;
        }
        {
            let mut sessions = self.sessions.borrow_mut();
            let last = sessions
                .values()
                .filter(|session| session.record.project_root.as_deref() == Some(root))
                .map(|session| session.record.position)
                .max();
            let Some(session) = sessions.get_mut(dragged) else {
                return false;
            };
            session.record.project_root = Some(root.to_owned());
            if let Some(last) = last {
                session.record.position = session.record.position.max(last + 1);
            }
        }
        self.save_moved_sessions(Vec::new(), Some(dragged));
        true
    }

    /// Saves the new positions, and the session that `joined` another project.
    fn save_moved_sessions(&self, changed: Vec<(String, i64)>, joined: Option<&str>) {
        let mut records = Vec::new();
        {
            let mut sessions = self.sessions.borrow_mut();
            for (id, position) in changed {
                if let Some(session) = sessions.get_mut(&id) {
                    session.record.position = position;
                    records.push(session.record.clone());
                }
            }
            if let Some(id) = joined
                && !records.iter().any(|record| record.id == id)
                && let Some(session) = sessions.get(id)
            {
                records.push(session.record.clone());
            }
        }
        if let Some(id) = joined {
            let root = records
                .iter()
                .find(|record| record.id == id)
                .and_then(|record| record.project_root.clone());
            self.remember_project(root.as_deref());
            self.refresh_session_pr_button(id);
        }
        for record in records {
            self.persist_record(record);
        }
        self.rebuild_sidebar();
    }

    /// Moves every row after `id` down one and returns the position straight
    /// below it, or `None` once `id` is gone.
    pub(super) fn make_room_below(&self, id: &str) -> Option<i64> {
        let (position, moved) = {
            let mut sessions = self.sessions.borrow_mut();
            let position = sessions.get(id)?.record.position;
            let moved = sessions
                .values_mut()
                .filter(|session| session.record.position > position)
                .map(|session| {
                    session.record.position += 1;
                    session.record.clone()
                })
                .collect::<Vec<_>>();
            (position, moved)
        };
        for record in moved {
            self.persist_record(record);
        }
        Some(position + 1)
    }

    /// The Queue view's rows: each group's header, then what is in it in queue order.
    fn queue_sidebar_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (group, items) in self.queue_groups() {
            let is_expanded = self.is_queue_group_expanded(group);
            keys.push(SidebarKey::queue_group_key(group, items.len(), is_expanded));
            if !is_expanded {
                continue;
            }
            for item in items {
                match item {
                    QueueItem::Session(id) => {
                        if let Some(row) = self.session_row(&id) {
                            row.row.set_visible(true);
                        }
                        keys.push(SidebarKey::session_key(&id));
                    }
                    QueueItem::Ask(session, ask) => {
                        let digest = self.ask_row_digest(&session, &ask);
                        keys.push(SidebarKey::ask_key(&session, &ask, digest));
                    }
                }
            }
        }
        keys
    }

    /// Replaces only the changed middle of the key list, so untouched rows keep focus.
    fn splice_sidebar(&self, keys: &[String]) {
        Self::splice_model(&self.sidebar_model, keys);
    }

    fn splice_inactive_sidebar(&self, keys: &[String]) {
        Self::splice_model(&self.inactive_sidebar_model, keys);
    }

    fn splice_model(model: &gio::ListStore, keys: &[String]) {
        let current = (0..model.n_items())
            .filter_map(|index| model.item(index).and_downcast::<gtk::StringObject>())
            .map(|key| key.string().to_string())
            .collect::<Vec<_>>();
        let (position, removed, added) = changed_range(&current, keys);
        if removed == 0 && added.is_empty() {
            return;
        }
        let added = added
            .iter()
            .map(|key| gtk::StringObject::new(key))
            .collect::<Vec<_>>();
        model.splice(position as u32, removed as u32, &added);
    }

    fn project_header(
        &self,
        root: &str,
        name: &str,
        settings: ProjectSettings,
        pr_attention: Option<usize>,
        has_open_board: bool,
    ) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        // The session rows' spacing, so the trailing buttons line up with theirs.
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("project-actions");
        // GtkButton's `icon_name` child replaces its label child. Build the
        // compact project control explicitly so the chevron and project name
        // remain visible together.
        let collapse = gtk::Button::new();
        let collapse_contents = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        collapse_contents.set_hexpand(true);
        let collapse_icon = gtk::Image::from_icon_name(if settings.is_collapsed {
            "pan-end-symbolic"
        } else {
            "pan-down-symbolic"
        });
        collapse_icon.set_pixel_size(14);
        let collapse_label = gtk::Label::new(Some(name));
        collapse_label.set_xalign(0.0);
        collapse_label.set_hexpand(true);
        collapse_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        collapse_label.add_css_class("heading");
        // The name opens the board, so only the arrow folds.
        let fold = gtk::Button::builder()
            .child(&collapse_icon)
            .tooltip_text(if settings.is_collapsed {
                "Show the sessions"
            } else {
                "Hide the sessions"
            })
            .build();
        fold.add_css_class("flat");
        fold.add_css_class("project-fold");
        collapse_contents.append(&collapse_label);
        if settings.is_pinned {
            let pinned = gtk::Image::from_icon_name("starred-symbolic");
            pinned.add_css_class("dim-label");
            pinned.set_tooltip_text(Some("Pinned project"));
            collapse_contents.append(&pinned);
        }
        collapse.set_child(Some(&collapse_contents));
        collapse.add_css_class("flat");
        collapse.add_css_class("project-name");
        collapse.set_hexpand(true);
        collapse.set_halign(gtk::Align::Fill);
        let collapse_workspace = self.clone();
        let collapse_root = root.to_owned();
        fold.connect_clicked(move |_| {
            collapse_workspace.set_project_collapsed(collapse_root.clone(), !settings.is_collapsed);
        });
        content.append(&fold);
        collapse.set_tooltip_text(Some(&format!("Open the board\n{root}")));
        let board_workspace = self.clone();
        let board_root = root.to_owned();
        collapse.connect_clicked(move |_| {
            // Leave the click first: opening the board replaces this row.
            let (workspace, root) = (board_workspace.clone(), board_root.clone());
            glib::idle_add_local_once(move || workspace.open_board(&root));
        });
        if has_open_board {
            row.add_css_class("board-open");
        }
        content.append(&collapse);
        let menu = gio::Menu::new();
        let surfaces = gio::Menu::new();
        surfaces.append_item(&menus::targeted_item("Board", "win.project-board", root));
        surfaces.append_item(&menus::targeted_item(
            "Resume Recent Session…",
            "win.project-resume",
            root,
        ));
        surfaces.append_item(&menus::targeted_item(
            "Worktrees",
            "win.project-worktrees",
            root,
        ));
        surfaces.append_item(&menus::targeted_item(
            "Pull Requests",
            "win.project-pull-requests",
            root,
        ));
        menu.append_section(None, &surfaces);
        let pin = gio::Menu::new();
        pin.append_item(&menus::targeted_item(
            if settings.is_pinned {
                "Unpin Project"
            } else {
                "Pin Project"
            },
            "win.project-pin",
            root,
        ));
        pin.append_item(&menus::targeted_item(
            if settings.remote_control {
                "Stop Starting Claude with Remote Control"
            } else {
                "Start Claude with Remote Control"
            },
            "win.project-remote-control",
            root,
        ));
        menu.append_section(None, &pin);
        let shelve = gio::Menu::new();
        shelve.append_item(&menus::targeted_item(
            "Shelve Project",
            "win.project-shelve",
            root,
        ));
        menu.append_section(None, &shelve);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text("Project actions")
            .build();
        more.add_css_class("flat");
        if let Some(attention) = pr_attention {
            content.append(&self.project_pr_button(root, attention));
        }
        content.append(&self.project_repository_link(root));
        content.append(&self.quick_claude_button(root));
        content.append(&self.launch_button(root));
        content.append(&more);
        menus::open_menu_on_right_click(&collapse, &more);
        row.set_child(Some(&content));
        self.enable_project_drop(&row, root);
        row
    }

    /// Dropping a session on a project's row moves it to the end of that project.
    fn enable_project_drop(&self, row: &gtk::ListBoxRow, root: &str) {
        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        // Read the id on enter so motion can already refuse sessions that cannot move.
        target.set_preload(true);
        let motion_workspace = self.clone();
        let motion_root = PathBuf::from(root);
        target.connect_motion(move |target, _, _| {
            let Some(row) = target.widget() else {
                return gtk::gdk::DragAction::empty();
            };
            let allowed = target
                .value()
                .and_then(|value| value.get::<String>().ok())
                .is_some_and(|dragged| {
                    motion_workspace.can_move_session_to_project(&dragged, &motion_root)
                });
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
        let drop_root = PathBuf::from(root);
        target.connect_drop(move |target, value, _, _| {
            if let Some(row) = target.widget() {
                row.remove_css_class("drop-into");
            }
            let Ok(dragged) = value.get::<String>() else {
                return false;
            };
            if !drop_workspace.can_move_session_to_project(&dragged, &drop_root) {
                return false;
            }
            // The move rebuilds the sidebar, which can remove this row mid-drop.
            let workspace = drop_workspace.clone();
            let root = drop_root.clone();
            glib::idle_add_local_once(move || {
                workspace.move_session_to_project(&dragged, &root);
            });
            true
        });
        row.add_controller(target);
    }

    /// Heads the projects without sessions; the list under it starts collapsed.
    fn inactive_projects_header(&self, count: usize, is_expanded: bool) -> gtk::ListBoxRow {
        let tooltip = if is_expanded {
            "Hide projects without sessions"
        } else {
            "Show projects without sessions"
        };
        let workspace = self.clone();
        folding_header(
            "Inactive Projects",
            count,
            is_expanded,
            tooltip,
            move || {
                workspace.set_inactive_projects_expanded(!is_expanded);
            },
        )
    }

    /// Opening an inactive project launches in it, and its clock button resumes a session there.
    /// Pinning keeps it among the active ones.
    fn inactive_project_row(&self, root: &str) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        // The session rows' spacing, so the trailing buttons line up with theirs.
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("project-actions");
        let open_contents = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon = gtk::Image::from_icon_name("folder-symbolic");
        icon.add_css_class("dim-label");
        let label = gtk::Label::new(Some(&project_name(root)));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        // Button labels are bold, which would make the project read as a header.
        label.add_css_class("body");
        open_contents.append(&icon);
        open_contents.append(&label);
        let open = gtk::Button::builder()
            .child(&open_contents)
            .hexpand(true)
            .tooltip_text(format!("Launch in {root}"))
            .build();
        open.add_css_class("flat");
        open.add_css_class("project-name");
        let workspace = self.clone();
        let open_root = root.to_owned();
        open.connect_clicked(move |_| workspace.open_launch_for_project(&open_root));
        let pin = gtk::Button::builder()
            .icon_name("non-starred-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Pin project")
            .build();
        pin.add_css_class("flat");
        let workspace = self.clone();
        let pin_root = root.to_owned();
        pin.connect_clicked(move |_| {
            workspace.set_project_preferences(pin_root.clone(), Some(true), None, None);
        });
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Remove from list")
            .build();
        remove.add_css_class("flat");
        let workspace = self.clone();
        let remove_root = root.to_owned();
        remove.connect_clicked(move |_| workspace.remove_project(&remove_root, None));
        content.append(&open);
        content.append(&self.project_repository_link(root));
        content.append(&self.quick_claude_button(root));
        content.append(&self.resume_button(root));
        content.append(&pin);
        content.append(&remove);
        row.set_child(Some(&content));
        self.enable_project_drop(&row, root);
        row
    }

    /// Opens the project's board.
    pub(super) fn board_button(&self, root: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .icon_name("view-dual-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Open the board")
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = root.to_owned();
        button.connect_clicked(move |_| workspace.open_board(&root));
        button
    }

    /// Opens the launch dialog on the project.
    pub(super) fn launch_button(&self, root: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Launch in this project")
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = root.to_owned();
        button.connect_clicked(move |_| workspace.open_launch_for_project(&root));
        button
    }

    /// Opens the resume dialog on the project's recent sessions.
    pub(super) fn resume_button(&self, root: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .icon_name("document-open-recent-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Resume recent session")
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = root.to_owned();
        button.connect_clicked(move |_| workspace.open_agent_for_project(&root));
        button
    }

    /// Starts Claude in the project root with no extra flags, skipping the launch dialog.
    pub(super) fn quick_claude_button(&self, root: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .child(&provider_icons::session_icon(
                SessionKind::Claude,
                Path::new("claude"),
            ))
            .valign(gtk::Align::Center)
            .tooltip_text("Start Claude here with default settings")
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = PathBuf::from(root);
        button.connect_clicked(move |_| workspace.quick_launch_claude(&root));
        button
    }

    fn quick_launch_claude(&self, root: &Path) {
        self.launch_controlled(
            CreateSessionParams {
                kind: SessionKind::Claude,
                command: None,
                args: Vec::new(),
                cwd: Some(root.to_owned()),
                name: None,
                project_root: Some(root.to_owned()),
                worktree_path: Some(root.to_owned()),
                initial_input: None,
                independent: false,
            },
            None,
        );
    }

    fn project_repository_link(&self, root: &str) -> gtk::LinkButton {
        let link = gtk::LinkButton::builder()
            .icon_name("web-browser-symbolic")
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        link.add_css_class("flat");
        link.update_property(&[gtk::accessible::Property::Label(
            "Open repository in browser",
        )]);
        let workspace = self.clone();
        link.connect_activate_link(move |link| {
            let workspace = workspace.clone();
            gtk::UriLauncher::new(&link.uri()).launch(
                Some(&workspace.window.clone()),
                None::<&gio::Cancellable>,
                move |result| {
                    if let Err(error) = result {
                        workspace.show_error(&format!("Could not open repository: {error}"));
                    }
                },
            );
            glib::Propagation::Stop
        });
        let root = root.to_owned();
        let weak_link = link.downgrade();
        self.run_io(
            move || Ok(crate::projects::repository_url(Path::new(&root))),
            move |_, result| {
                if let Some(link) = weak_link.upgrade()
                    && let Ok(Some(url)) = result
                {
                    link.set_uri(&url);
                    link.set_tooltip_text(Some(&format!("Open repository in browser\n{url}")));
                    link.set_visible(true);
                }
            },
        );
        link
    }
}

impl Workspace {
    /// Only Azure DevOps projects get this; the dot marks activity not yet viewed.
    fn project_pr_button(&self, root: &str, attention: usize) -> gtk::Button {
        let label = gtk::Label::new(Some("PR"));
        label.add_css_class("caption-heading");
        let contents = gtk::Overlay::new();
        contents.set_child(Some(&label));
        if attention > 0 {
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("attention-dot");
            dot.set_halign(gtk::Align::End);
            dot.set_valign(gtk::Align::Start);
            contents.add_overlay(&dot);
        }
        let button = gtk::Button::builder()
            .child(&contents)
            .valign(gtk::Align::Center)
            .tooltip_text(match attention {
                0 => "Pull requests".to_owned(),
                count => format!("Pull requests, {count} with new activity"),
            })
            .build();
        button.add_css_class("flat");
        let workspace = self.clone();
        let root = root.to_owned();
        button.connect_clicked(move |_| workspace.open_pr_for_project(&root));
        button
    }
}

/// A session in a Git worktree stays in that repository's project: closing it
/// elsewhere would offer to remove a checkout the other project does not own.
/// Other is not a target either, as a restart files the session back by its directory.
fn can_join_project(record: &SessionRecord, root: &Path) -> bool {
    record.worktree_path.is_none() && record.project_root.as_deref() != Some(root)
}

/// Heads a group of projects under the list, which folds with a click.
pub(super) fn folding_header(
    title: &str,
    count: usize,
    is_expanded: bool,
    tooltip: &str,
    on_toggle: impl Fn() + 'static,
) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    let contents = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    contents.add_css_class("dim-label");
    let icon = gtk::Image::from_icon_name(if is_expanded {
        "pan-down-symbolic"
    } else {
        "pan-end-symbolic"
    });
    icon.set_pixel_size(14);
    let label = gtk::Label::new(Some(title));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.add_css_class("heading");
    let count_label = gtk::Label::new(Some(&count.to_string()));
    count_label.add_css_class("numeric");
    contents.append(&icon);
    contents.append(&label);
    contents.append(&count_label);
    let toggle = gtk::Button::builder()
        .child(&contents)
        .hexpand(true)
        .tooltip_text(tooltip)
        .build();
    toggle.add_css_class("flat");
    toggle.update_state(&[gtk::accessible::State::Expanded(Some(is_expanded))]);
    toggle.connect_clicked(move |_| on_toggle());
    row.set_child(Some(&toggle));
    row
}

fn group_label(text: &str) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.add_css_class("heading");
    label.add_css_class("dim-label");
    row.set_child(Some(&label));
    row
}

/// Pinned projects, then the others with sessions, then the inactive ones, each by
/// name without regard to case. The shelved ones come last.
fn project_order(
    left: &crate::control::ProjectSummary,
    right: &crate::control::ProjectSummary,
) -> std::cmp::Ordering {
    let is_shelved = |project: &crate::control::ProjectSummary| project.shelved_at.is_some();
    is_shelved(left)
        .cmp(&is_shelved(right))
        .then_with(|| right.is_active.cmp(&left.is_active))
        .then_with(|| right.is_pinned.cmp(&left.is_pinned))
        .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        .then_with(|| left.root.cmp(&right.root))
}

pub(super) fn project_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
        .to_owned()
}

/// What one sidebar row shows, encoded as a string for the list model.
enum SidebarKey<'a> {
    Project {
        root: &'a str,
        name: &'a str,
        settings: ProjectSettings,
        /// `None` hides the PR button.
        pr_attention: Option<usize>,
        /// The main area shows its board.
        has_open_board: bool,
    },
    Session(&'a str),
    /// One ask of a session in the Queue view.
    Ask {
        session: &'a str,
        ask: &'a str,
    },
    Other,
    /// The header above the projects without sessions.
    Inactive {
        count: usize,
        is_expanded: bool,
    },
    InactiveProject(&'a str),
    /// The header above the shelved projects.
    Shelved {
        count: usize,
        is_expanded: bool,
    },
    ShelvedProject {
        root: &'a str,
        caption: &'a str,
    },
    /// The header of one group of the Queue view.
    QueueGroup {
        group: QueueGroup,
        count: usize,
        is_expanded: bool,
    },
}

const KEY_SEPARATOR: char = '\u{1f}';

impl<'a> SidebarKey<'a> {
    const OTHER: &'static str = "other";

    /// Pin, collapse, Remote Control and PR state are part of the key, so changing them rebuilds the header.
    fn project_key(
        root: &str,
        name: &str,
        settings: ProjectSettings,
        pr_attention: Option<usize>,
        has_open_board: bool,
    ) -> String {
        format!(
            "project{KEY_SEPARATOR}{}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{root}{KEY_SEPARATOR}{name}",
            u8::from(settings.is_pinned),
            u8::from(settings.is_collapsed),
            u8::from(settings.remote_control),
            pr_attention.map_or_else(|| "-".to_owned(), |count| count.to_string()),
            u8::from(has_open_board),
        )
    }

    fn session_key(id: &str) -> String {
        format!("session{KEY_SEPARATOR}{id}")
    }

    /// `digest` stands for what the row shows, so changing that rebuilds it.
    fn ask_key(session: &str, ask: &str, digest: u64) -> String {
        format!("ask{KEY_SEPARATOR}{session}{KEY_SEPARATOR}{ask}{KEY_SEPARATOR}{digest:x}")
    }

    /// The count and expansion are part of the key, so changing them rebuilds the header.
    fn inactive_key(count: usize, is_expanded: bool) -> String {
        format!(
            "inactive{KEY_SEPARATOR}{}{KEY_SEPARATOR}{count}",
            u8::from(is_expanded)
        )
    }

    fn inactive_project_key(root: &str) -> String {
        format!("inactive-project{KEY_SEPARATOR}{root}")
    }

    fn shelved_key(count: usize, is_expanded: bool) -> String {
        format!(
            "shelved{KEY_SEPARATOR}{}{KEY_SEPARATOR}{count}",
            u8::from(is_expanded)
        )
    }

    /// The caption is part of the key, so changing it rebuilds the row.
    fn shelved_project_key(root: &str, caption: &str) -> String {
        format!("shelved-project{KEY_SEPARATOR}{root}{KEY_SEPARATOR}{caption}")
    }

    /// The count and expansion are part of the key, so changing them rebuilds the header.
    fn queue_group_key(group: QueueGroup, count: usize, is_expanded: bool) -> String {
        format!(
            "queue-group{KEY_SEPARATOR}{}{KEY_SEPARATOR}{}{KEY_SEPARATOR}{count}",
            group.name(),
            u8::from(is_expanded)
        )
    }

    fn parse(key: &'a str) -> Option<Self> {
        if key == Self::OTHER {
            return Some(Self::Other);
        }
        let mut parts = key.splitn(8, KEY_SEPARATOR);
        match parts.next()? {
            "session" => Some(Self::Session(parts.next()?)),
            "ask" => Some(Self::Ask {
                session: parts.next()?,
                ask: parts.next()?,
            }),
            "inactive" => {
                let is_expanded = parts.next()? == "1";
                Some(Self::Inactive {
                    is_expanded,
                    count: parts.next()?.parse().ok()?,
                })
            }
            "inactive-project" => Some(Self::InactiveProject(parts.next()?)),
            "shelved" => {
                let is_expanded = parts.next()? == "1";
                Some(Self::Shelved {
                    is_expanded,
                    count: parts.next()?.parse().ok()?,
                })
            }
            "shelved-project" => Some(Self::ShelvedProject {
                root: parts.next()?,
                caption: parts.next()?,
            }),
            "queue-group" => {
                let group = QueueGroup::parse(parts.next()?)?;
                let is_expanded = parts.next()? == "1";
                Some(Self::QueueGroup {
                    group,
                    is_expanded,
                    count: parts.next()?.parse().ok()?,
                })
            }
            "project" => {
                let is_pinned = parts.next()? == "1";
                let is_collapsed = parts.next()? == "1";
                let remote_control = parts.next()? == "1";
                let pr_attention = parts.next()?.parse().ok();
                let has_open_board = parts.next()? == "1";
                Some(Self::Project {
                    root: parts.next()?,
                    name: parts.next()?,
                    settings: ProjectSettings {
                        is_pinned,
                        is_collapsed,
                        remote_control,
                        shelved_at: None,
                    },
                    pr_attention,
                    has_open_board,
                })
            }
            _ => None,
        }
    }
}

/// The start, removed count and new items that turn `current` into `wanted`.
fn changed_range<'a>(current: &[String], wanted: &'a [String]) -> (usize, usize, &'a [String]) {
    let prefix = current
        .iter()
        .zip(wanted)
        .take_while(|(left, right)| left == right)
        .count();
    let suffix = current[prefix..]
        .iter()
        .rev()
        .zip(wanted[prefix..].iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    (
        prefix,
        current.len() - prefix - suffix,
        &wanted[prefix..wanted.len() - suffix],
    )
}

#[cfg(test)]
mod sidebar_tests {
    use super::{
        ProjectSettings, QueueGroup, SessionRecord, SidebarKey, can_join_project, changed_range,
    };
    use std::path::{Path, PathBuf};

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn projects_sort_by_group_and_then_by_name_in_any_case() {
        let project = |name: &str, is_pinned, is_active| crate::control::ProjectSummary {
            root: format!("/work/{name}"),
            name: name.to_owned(),
            is_pinned,
            is_collapsed: false,
            is_active,
            shelved_at: None,
        };
        let mut projects = [
            project("Archive", false, false),
            project("RP Expertise", false, true),
            project("Zoo", true, true),
            project("agtk", false, true),
            project("learn-app", false, true),
            project("flex", true, true),
        ];
        projects.sort_by(super::project_order);
        assert_eq!(
            projects.map(|project| project.name),
            [
                "flex",
                "Zoo",
                "agtk",
                "learn-app",
                "RP Expertise",
                "Archive"
            ]
        );
    }

    #[test]
    fn unchanged_keys_need_no_splice() {
        let current = keys(&["a", "b", "c"]);
        assert_eq!(changed_range(&current, &current), (3, 0, &[][..]));
    }

    #[test]
    fn an_added_session_only_inserts_its_row() {
        let current = keys(&["project", "one", "two"]);
        let wanted = keys(&["project", "one", "new", "two"]);
        assert_eq!(changed_range(&current, &wanted), (2, 0, &wanted[2..3]));
    }

    #[test]
    fn a_removed_session_only_removes_its_row() {
        let current = keys(&["project", "one", "gone", "two"]);
        let wanted = keys(&["project", "one", "two"]);
        assert_eq!(changed_range(&current, &wanted), (2, 1, &[][..]));
    }

    #[test]
    fn project_keys_round_trip() {
        let key = SidebarKey::project_key(
            "/work/agtk",
            "agtk",
            ProjectSettings {
                is_pinned: true,
                is_collapsed: false,
                remote_control: true,
                shelved_at: None,
            },
            Some(2),
            true,
        );
        let Some(SidebarKey::Project {
            root,
            name,
            settings,
            pr_attention,
            has_open_board,
        }) = SidebarKey::parse(&key)
        else {
            panic!("project key did not parse");
        };
        assert_eq!((root, name), ("/work/agtk", "agtk"));
        assert!(settings.is_pinned && !settings.is_collapsed && settings.remote_control);
        assert_eq!(pr_attention, Some(2));
        assert!(has_open_board);
    }

    #[test]
    fn inactive_project_keys_round_trip() {
        let header = SidebarKey::inactive_key(3, true);
        let Some(SidebarKey::Inactive { count, is_expanded }) = SidebarKey::parse(&header) else {
            panic!("inactive header key did not parse");
        };
        assert_eq!((count, is_expanded), (3, true));
        assert_ne!(header, SidebarKey::inactive_key(3, false));
        assert_ne!(header, SidebarKey::inactive_key(4, true));

        let row = SidebarKey::inactive_project_key("/work/old project");
        let Some(SidebarKey::InactiveProject(root)) = SidebarKey::parse(&row) else {
            panic!("inactive project key did not parse");
        };
        assert_eq!(root, "/work/old project");
    }

    #[test]
    fn shelved_project_keys_round_trip() {
        let header = SidebarKey::shelved_key(2, false);
        let Some(SidebarKey::Shelved { count, is_expanded }) = SidebarKey::parse(&header) else {
            panic!("shelved header key did not parse");
        };
        assert_eq!((count, is_expanded), (2, false));

        for caption in ["", "4 open · 3 parked"] {
            let row = SidebarKey::shelved_project_key("/work/learn app", caption);
            let Some(SidebarKey::ShelvedProject {
                root,
                caption: shown,
            }) = SidebarKey::parse(&row)
            else {
                panic!("shelved project key did not parse");
            };
            assert_eq!((root, shown), ("/work/learn app", caption));
        }
    }

    #[test]
    fn queue_group_keys_round_trip() {
        let header = SidebarKey::queue_group_key(QueueGroup::Parked, 4, false);
        let Some(SidebarKey::QueueGroup {
            group,
            count,
            is_expanded,
        }) = SidebarKey::parse(&header)
        else {
            panic!("queue group key did not parse");
        };
        assert_eq!((group, count, is_expanded), (QueueGroup::Parked, 4, false));
        assert_ne!(
            header,
            SidebarKey::queue_group_key(QueueGroup::Parked, 4, true)
        );
    }

    #[test]
    fn only_sessions_outside_a_worktree_join_another_project() {
        let mut record = SessionRecord::discovered("s", PathBuf::from("/run/s.sock"));
        record.cwd = Some(PathBuf::from("/home/me/notes"));
        assert!(can_join_project(&record, Path::new("/home/me/notes")));

        record.project_root = Some(PathBuf::from("/home/me/notes"));
        assert!(!can_join_project(&record, Path::new("/home/me/notes")));
        assert!(can_join_project(&record, Path::new("/home/me/house")));

        record.worktree_path = Some(PathBuf::from("/home/me/notes"));
        assert!(!can_join_project(&record, Path::new("/home/me/house")));
    }
}
