//! Focus mode in the window: the dialog that picks the focus set, the banner
//! over the session list while focus mode is on, and its control requests.

use super::*;
use crate::control::FocusSummary;
use crate::focus::{self, FocusMode};

#[derive(Clone)]
pub(super) struct FocusDialog {
    pub modal: modal::Modal,
    page: adw::PreferencesPage,
    /// One group per project, rebuilt each time the dialog opens.
    groups: Rc<RefCell<Vec<adw::PreferencesGroup>>>,
    checks: Rc<RefCell<Vec<(String, gtk::CheckButton)>>>,
    /// The window's name, a good thing to set at the start of a focus block.
    name: adw::EntryRow,
    /// Starts the focus block in a new window instead of this one.
    new_window: adw::SwitchRow,
    start: gtk::Button,
    exit: gtk::Button,
}

impl FocusDialog {
    pub fn build(window: &adw::ApplicationWindow) -> Self {
        let page = adw::PreferencesPage::builder()
            .description(
                "Only the sessions you check show in the session list, until you exit focus \
                 mode. Sessions that start while it is on join them. The pinned session always \
                 shows. A session checked here leaves another window's focus, and other windows \
                 hide it while this one is in focus.",
            )
            .build();
        let name = adw::EntryRow::builder()
            .title("Window Name")
            .activates_default(true)
            .build();
        name.set_max_length(windows_ui::MAX_WINDOW_NAME as i32);
        let new_window = adw::SwitchRow::builder()
            .title("New Window")
            .subtitle("Start this focus in a new agtk window, which takes the name above")
            .build();
        let name_group = adw::PreferencesGroup::new();
        name_group.add(&name);
        name_group.add(&new_window);
        page.add(&name_group);
        let modal = modal::Modal::new(window, "Focus Mode", 520, 560, &page);
        let start = gtk::Button::with_label("Start Focus");
        start.add_css_class("suggested-action");
        let exit = gtk::Button::with_label("Exit Focus Mode");
        modal.header().pack_end(&start);
        modal.header().pack_start(&exit);
        modal.set_default_widget(&start);
        Self {
            modal,
            page,
            groups: Rc::default(),
            checks: Rc::default(),
            name,
            new_window,
            start,
            exit,
        }
    }

    fn chosen(&self) -> Vec<String> {
        self.checks
            .borrow()
            .iter()
            .filter(|(_, check)| check.is_active())
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn refresh_start(&self) {
        self.start.set_sensitive(!self.chosen().is_empty());
    }

    /// Whether every one of these sessions is checked.
    fn all_checked(&self, ids: &[String]) -> bool {
        self.checks
            .borrow()
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .all(|(_, check)| check.is_active())
    }

    fn set_checked(&self, ids: &[String], active: bool) {
        let checks = self
            .checks
            .borrow()
            .iter()
            .filter(|(id, _)| ids.contains(id))
            .map(|(_, check)| check.clone())
            .collect::<Vec<_>>();
        for check in checks {
            check.set_active(active);
        }
    }

    /// A project's header button checks all its sessions, or clears them
    /// once they all are.
    fn refresh_select(&self, select: &gtk::Button, ids: &[String]) {
        select.set_label(if self.all_checked(ids) {
            "Select None"
        } else {
            "Select All"
        });
    }

    /// Checks every session of a group, or clears them all. A whole project
    /// gets a window of its own, named after it.
    fn toggle_group(&self, ids: &[String], project: Option<&str>) {
        let select = !self.all_checked(ids);
        self.set_checked(ids, select);
        if select && let Some(project) = project {
            self.new_window.set_active(true);
            self.name.set_text(project);
        }
    }
}

/// The row menu's entry that takes a session out of focus. It hides while
/// the window is out of focus mode, when its action is disabled.
pub(super) fn unfocus_menu_item(id: &str) -> gio::MenuItem {
    let item = menus::targeted_item("Remove from Focus", "win.session-unfocus", id);
    item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    item
}

/// The banner's line: how many sessions show and how many focus mode hides.
pub(super) fn banner_title(shown: usize, hidden: usize) -> String {
    let sessions = |count: usize| {
        if count == 1 {
            "1 session".to_owned()
        } else {
            format!("{count} sessions")
        }
    };
    format!("Focus mode: {} shown, {hidden} hidden", sessions(shown))
}

/// The banner's line in a window out of focus mode while another window's
/// focus holds some sessions.
pub(super) fn elsewhere_banner_title(held_elsewhere: usize) -> String {
    if held_elsewhere == 1 {
        "1 session is in focus in another window".to_owned()
    } else {
        format!("{held_elsewhere} sessions are in focus in another window")
    }
}

impl Workspace {
    pub(super) fn install_focus_mode(&self) {
        self.add_action("focus-mode", false, |workspace| {
            workspace.open_focus_dialog();
        });
        self.add_action("focus-exit", false, |workspace| {
            workspace.exit_focus_mode();
        });
        self.add_target_action("session-unfocus", |workspace, id| {
            workspace.remove_from_focus(id);
        });
        self.refresh_focus_controls();
        let workspace = self.clone();
        self.focus_banner
            .connect_button_clicked(move |_| workspace.exit_focus_mode());
        let workspace = self.clone();
        self.focus_dialog.start.connect_clicked(move |_| {
            let chosen = workspace.focus_dialog.chosen();
            if chosen.is_empty() {
                return;
            }
            let dialog = &workspace.focus_dialog;
            dialog.modal.hide();
            let name = Some(dialog.name.text().to_string());
            if dialog.new_window.is_active() {
                let first = chosen.first().cloned();
                let window = workspace.open_new_window();
                window.set_window_name(name);
                window.enter_focus_mode(chosen);
                if let Some(id) = first {
                    window.activate_session(&id);
                }
            } else {
                workspace.set_window_name(name);
                workspace.enter_focus_mode(chosen);
            }
        });
        let workspace = self.clone();
        self.focus_dialog
            .new_window
            .connect_active_notify(move |_| workspace.refresh_focus_dialog_mode());
        let workspace = self.clone();
        self.focus_dialog.exit.connect_clicked(move |_| {
            workspace.focus_dialog.modal.hide();
            workspace.set_window_name(Some(workspace.focus_dialog.name.text().to_string()));
            workspace.exit_focus_mode();
        });
    }

    /// Takes the saved focus mode before the sessions attach, so hidden rows
    /// never show at startup.
    pub(super) fn load_focus_mode(&self, mode: FocusMode) {
        *self.focus.borrow_mut() = mode;
    }

    /// Drops sessions that closed while agtk was not running.
    pub(super) fn settle_focus_mode(&self) {
        let changed = {
            let sessions = self.sessions.borrow();
            self.focus
                .borrow_mut()
                .retain_live(|id| sessions.contains_key(id))
        };
        if changed {
            self.save_focus_mode();
        }
        self.window
            .lookup_action("focus-mode")
            .and_downcast::<gio::SimpleAction>()
            .inspect(|action| action.set_enabled(true));
        self.refresh_focus_controls();
        self.rebuild_sidebar();
    }

    /// Whether focus mode keeps this session out of the list: this window's
    /// focus, or out of focus mode another window's. The pinned session
    /// always shows: its panel is in view anyway.
    pub(super) fn focus_hides(&self, id: &str) -> bool {
        let held_elsewhere = !self.focus_is_active() && self.focus_holder(id).is_some();
        self.focus.borrow().hides(id, held_elsewhere) && !self.is_pinned(id)
    }

    pub(super) fn focus_is_active(&self) -> bool {
        self.focus.borrow().active
    }

    /// Whether focus mode may hide sessions in this window: its own, or
    /// another window's.
    pub(super) fn focus_filters(&self) -> bool {
        self.focus_is_active()
            || self
                .windows
                .borrow()
                .iter()
                .any(|window| window.window_id != self.window_id && window.focus.borrow().active)
    }

    /// The name of the other window whose focus holds this session.
    fn focus_holder(&self, id: &str) -> Option<String> {
        self.windows
            .borrow()
            .iter()
            .find(|window| window.window_id != self.window_id && window.focus.borrow().holds(id))
            .map(|window| window.window_label())
    }

    pub(super) fn focus_summary(&self) -> FocusSummary {
        let focus = self.focus.borrow();
        FocusSummary {
            active: focus.active,
            session_ids: focus.session_ids.iter().cloned().collect(),
            window_name: self.window_name.borrow().clone(),
        }
    }

    /// Turns focus mode on with exactly these sessions, taking them from
    /// any other window's focus set.
    pub(super) fn enter_focus_mode(&self, ids: Vec<String>) {
        let ids = ids.into_iter().collect::<BTreeSet<_>>();
        for window in self.all_windows() {
            if window.window_id != self.window_id && window.focus.borrow_mut().release(&ids) {
                window.save_focus_mode();
            }
        }
        self.focus.borrow_mut().enter(ids);
        self.save_focus_mode();
        self.refresh_focus_everywhere();
    }

    /// Shows every session again. The set stays for the next focus block.
    pub(super) fn exit_focus_mode(&self) {
        if self.focus.borrow_mut().exit() {
            self.save_focus_mode();
            self.refresh_focus_everywhere();
        }
    }

    /// Takes one session out of this window's focus, so it hides here.
    pub(super) fn remove_from_focus(&self, id: &str) {
        if self.focus.borrow_mut().remove(id) {
            self.save_focus_mode();
            self.refresh_focus_everywhere();
        }
    }

    /// A session that starts while focus mode is on shows in the list.
    pub(super) fn focus_join(&self, id: &str) {
        if self.focus.borrow_mut().join(id) {
            self.save_focus_mode();
        }
    }

    /// The window whose focus holds this project's sessions, for a session
    /// that no window started, such as an automatic PR review.
    pub(super) fn project_focus_window(&self, root: &Path) -> Option<Workspace> {
        let key = azure_ui::pr_cache_key(root);
        let windows = self.all_windows();
        let index = {
            let sessions = self.sessions.borrow();
            let focuses = windows
                .iter()
                .map(|window| window.focus.borrow())
                .collect::<Vec<_>>();
            focus::project_holder(focuses.iter().map(|focus| &**focus), |id| {
                sessions
                    .get(id)
                    .and_then(|session| session.record.project_root.as_deref())
                    .is_some_and(|root| azure_ui::pr_cache_key(root) == key)
            })?
        };
        windows.into_iter().nth(index)
    }

    /// A closed session leaves the focus set.
    pub(super) fn focus_forget(&self, id: &str) {
        if self.focus.borrow_mut().forget(id) {
            self.save_focus_mode();
        }
    }

    /// Scripts get the same answer for every request that would show a hidden session.
    pub(super) fn hidden_session_refusal(
        &self,
        request_id: String,
        session_id: &str,
    ) -> ControlResponse {
        ControlResponse::failure(
            request_id,
            ErrorCode::OperationRefused,
            if self.is_shelved(session_id) {
                "This session's project is shelved; bring the project back first"
            } else {
                "Focus mode hides this session in this window; exit focus mode, add it to the \
                 focus set, or use the agtk window whose focus holds it"
            },
            Some(serde_json::json!({ "sessionId": session_id })),
        )
    }

    /// Says why a jump to a hidden session does nothing. True when it is hidden.
    pub(super) fn refuse_hidden_session(&self, id: &str) -> bool {
        if !self.hides(id) {
            return false;
        }
        let record = self.sessions.borrow().get(id).map(|s| s.record.clone());
        let name = record
            .as_ref()
            .map_or_else(|| id.to_owned(), |record| record.name.clone());
        if let Some(root) = record
            .filter(|record| self.record_is_shelved(record))
            .and_then(|record| record.project_root)
        {
            let root = root.to_string_lossy();
            let project = projects_ui::project_name(&root);
            self.offer_to_bring_back(&format!("{name} is in {project}, which is shelved."), &root);
            return true;
        }
        let message = match self.focus_holder(id).filter(|_| !self.focus_is_active()) {
            Some(window) => format!("{name} is in focus in {window}."),
            None => format!("{name} is hidden by focus mode. Exit focus mode to see it."),
        };
        self.overlay.add_toast(plain_toast(&message));
        true
    }

    /// A focus set changed or a window closed: every window's list, tabs
    /// and selection follow, since one window's focus hides sessions in the
    /// others.
    pub(super) fn refresh_focus_everywhere(&self) {
        self.rebuild_sidebar();
        for window in self.all_windows() {
            window.refresh_focus_controls();
            window.render_workspace_tabs();
            if window
                .selected_session_id()
                .is_some_and(|id| window.hides(&id))
            {
                window.select_another_session(None);
            }
        }
    }

    fn save_focus_mode(&self) {
        let value = self.focus.borrow().to_value();
        self.save_window_preference(focus::PREFERENCE_KEY, value);
    }

    fn refresh_focus_controls(&self) {
        let active = self.focus_is_active();
        for name in ["focus-exit", "session-unfocus"] {
            if let Some(action) = self
                .window
                .lookup_action(name)
                .and_downcast::<gio::SimpleAction>()
            {
                action.set_enabled(active);
            }
        }
        self.refresh_focus_banner();
    }

    /// Keeps the banner's counts in step with the list; called on every rebuild.
    pub(super) fn refresh_focus_banner(&self) {
        let active = self.focus_is_active();
        let (hidden, shown) = {
            let sessions = self.sessions.borrow();
            // What is on the shelf is hidden either way.
            let (hidden, shown): (Vec<_>, Vec<_>) = sessions
                .values()
                .filter(|session| !self.record_is_shelved(&session.record))
                .partition(|session| self.focus_hides(&session.record.id));
            (hidden.len(), shown.len())
        };
        let banner = &self.focus_banner;
        if active {
            banner.set_title(&banner_title(shown, hidden));
            banner.set_button_label(Some("Exit"));
            banner.set_tooltip_text(Some(
                "Only the sessions in focus show. Exit to see every session again.",
            ));
        } else if hidden > 0 {
            banner.set_title(&elsewhere_banner_title(hidden));
            banner.set_button_label(None);
            banner.set_tooltip_text(Some(
                "They show in the window whose focus holds them, and come back here once it \
                 exits focus mode or closes.",
            ));
        }
        banner.set_revealed(active || hidden > 0);
    }

    /// Opens the dialog for `agtkctl ui show focus`, once the sessions have loaded.
    pub(super) fn show_focus_dialog(&self) -> bool {
        let loaded = self
            .window
            .lookup_action("focus-mode")
            .is_some_and(|action| action.is_enabled());
        if loaded {
            self.open_focus_dialog();
        }
        loaded
    }

    fn open_focus_dialog(&self) {
        let dialog = &self.focus_dialog;
        for group in dialog.groups.borrow_mut().drain(..) {
            dialog.page.remove(&group);
        }
        dialog.checks.borrow_mut().clear();
        dialog
            .name
            .set_text(self.window_name.borrow().as_deref().unwrap_or_default());

        let chosen = {
            let focus = self.focus.borrow();
            if focus.session_ids.is_empty() {
                self.selected_session_id().into_iter().collect()
            } else {
                focus.session_ids.clone()
            }
        };
        let projects = self
            .projects_off_shelf()
            .into_iter()
            .map(|project| (Some(project.root), project.name))
            .chain([(None, "Other".to_owned())]);
        let sessions = self.sessions.borrow();
        for (root, name) in projects {
            let mut members = sessions
                .values()
                .filter(|session| {
                    !self.is_pinned(&session.record.id)
                        && session.record.project_root.as_deref()
                            == root.as_deref().map(std::path::Path::new)
                })
                .collect::<Vec<_>>();
            if members.is_empty() {
                continue;
            }
            members.sort_by_key(|session| session.record.position);
            let group = adw::PreferencesGroup::builder().title(&name).build();
            let ids = Rc::new(
                members
                    .iter()
                    .map(|session| session.record.id.clone())
                    .collect::<Vec<_>>(),
            );
            let select = gtk::Button::builder()
                .valign(gtk::Align::Center)
                .tooltip_text(format!("Check every session in {name}"))
                .css_classes(["flat"])
                .build();
            let toggling = dialog.clone();
            let group_ids = ids.clone();
            let project = root.is_some().then(|| name.clone());
            select.connect_clicked(move |_| toggling.toggle_group(&group_ids, project.as_deref()));
            group.set_header_suffix(Some(&select));
            for session in members {
                let check = gtk::CheckButton::new();
                check.set_active(chosen.contains(&session.record.id));
                check.set_valign(gtk::Align::Center);
                let row = adw::ActionRow::builder()
                    .title(&session.record.name)
                    .use_markup(false)
                    .activatable_widget(&check)
                    .build();
                row.set_widget_name(&format!("focus-{}", session.record.id));
                let place = session
                    .record
                    .worktree_path
                    .as_ref()
                    .or(session.record.cwd.as_ref())
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned());
                let holder = self
                    .focus_holder(&session.record.id)
                    .map(|window| format!("in focus in {window}"));
                let caption = [place, holder].into_iter().flatten().collect::<Vec<_>>();
                if !caption.is_empty() {
                    row.set_subtitle(&caption.join(" · "));
                }
                row.add_prefix(&check);
                let refreshing = dialog.clone();
                let (select, ids) = (select.clone(), ids.clone());
                check.connect_toggled(move |_| {
                    refreshing.refresh_start();
                    refreshing.refresh_select(&select, &ids);
                });
                group.add(&row);
                dialog
                    .checks
                    .borrow_mut()
                    .push((session.record.id.clone(), check));
            }
            dialog.refresh_select(&select, &ids);
            dialog.page.add(&group);
            dialog.groups.borrow_mut().push(group);
        }
        drop(sessions);
        // A focus block starts in a new window, unless this window is in one
        // already: then the dialog is there to update or exit it.
        dialog.new_window.set_active(!self.focus_is_active());
        self.refresh_focus_dialog_mode();
        dialog.refresh_start();
        dialog.modal.present();
    }

    /// The name and buttons follow whether the focus starts in a new window:
    /// a new window starts unnamed and has no focus to update or exit.
    fn refresh_focus_dialog_mode(&self) {
        let dialog = &self.focus_dialog;
        let new_window = dialog.new_window.is_active();
        let current = self.window_name.borrow().clone().unwrap_or_default();
        let text = dialog.name.text();
        if new_window && text == current {
            dialog.name.set_text("");
        } else if !new_window && text.is_empty() {
            dialog.name.set_text(&current);
        }
        let update = self.focus_is_active() && !new_window;
        dialog.start.set_label(if update {
            "Update Focus"
        } else {
            "Start Focus"
        });
        dialog.exit.set_visible(update);
    }

    pub(super) fn handle_focus_control(&self, pending: PendingRequest) {
        match pending.request.command.clone() {
            ControlCommand::FocusEnter(params) => {
                let unknown = {
                    let sessions = self.sessions.borrow();
                    params
                        .session_ids
                        .iter()
                        .filter(|id| !sessions.contains_key(id.as_str()))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                if !unknown.is_empty() {
                    let id = pending.request.id.clone();
                    let _ = pending.respond(ControlResponse::failure(
                        id,
                        ErrorCode::SessionNotFound,
                        "No session exists with these IDs",
                        Some(serde_json::json!({ "sessionIds": unknown })),
                    ));
                    return;
                }
                if let Some(name) = params.window_name {
                    self.set_window_name(Some(name));
                }
                self.enter_focus_mode(params.session_ids);
            }
            ControlCommand::FocusExit => self.exit_focus_mode(),
            _ => return,
        }
        // Queue behind the preference save so the caller observes a durable change.
        self.run_io(
            || Ok(()),
            move |workspace, _| {
                let id = pending.request.id.clone();
                let _ = pending.respond(ControlResponse::success(
                    id,
                    serde_json::json!({ "focusMode": workspace.focus_summary() }),
                ));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{banner_title, elsewhere_banner_title};

    #[test]
    fn the_banner_counts_shown_and_hidden_sessions() {
        assert_eq!(banner_title(1, 4), "Focus mode: 1 session shown, 4 hidden");
        assert_eq!(banner_title(3, 0), "Focus mode: 3 sessions shown, 0 hidden");
        assert_eq!(
            elsewhere_banner_title(1),
            "1 session is in focus in another window"
        );
        assert_eq!(
            elsewhere_banner_title(2),
            "2 sessions are in focus in another window"
        );
    }
}
