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
    start: gtk::Button,
    exit: gtk::Button,
}

impl FocusDialog {
    pub fn build(window: &adw::ApplicationWindow) -> Self {
        let page = adw::PreferencesPage::builder()
            .description(
                "Only the sessions you check show in the session list, until you exit focus \
                 mode. Sessions that start while it is on join them. The pinned session always \
                 shows.",
            )
            .build();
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
}

/// Scripts get the same answer for every request that would show a hidden session.
pub(super) fn hidden_session_refusal(request_id: String, session_id: &str) -> ControlResponse {
    ControlResponse::failure(
        request_id,
        ErrorCode::OperationRefused,
        "Focus mode hides this session; exit focus mode or add it to the focus set first",
        Some(serde_json::json!({ "sessionId": session_id })),
    )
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

impl Workspace {
    pub(super) fn install_focus_mode(&self) {
        self.add_action("focus-mode", false, |workspace| {
            workspace.open_focus_dialog();
        });
        self.add_action("focus-exit", false, |workspace| {
            workspace.exit_focus_mode();
        });
        let workspace = self.clone();
        self.focus_banner
            .connect_button_clicked(move |_| workspace.exit_focus_mode());
        let workspace = self.clone();
        self.focus_dialog.start.connect_clicked(move |_| {
            let chosen = workspace.focus_dialog.chosen();
            if chosen.is_empty() {
                return;
            }
            workspace.focus_dialog.modal.hide();
            workspace.enter_focus_mode(chosen);
        });
        let workspace = self.clone();
        self.focus_dialog.exit.connect_clicked(move |_| {
            workspace.focus_dialog.modal.hide();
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

    /// Whether focus mode keeps this session out of the list. The pinned
    /// session always shows: its panel is in view anyway.
    pub(super) fn focus_hides(&self, id: &str) -> bool {
        self.focus.borrow().hides(id) && !self.is_pinned(id)
    }

    pub(super) fn focus_is_active(&self) -> bool {
        self.focus.borrow().active
    }

    pub(super) fn focus_summary(&self) -> FocusSummary {
        let focus = self.focus.borrow();
        FocusSummary {
            active: focus.active,
            session_ids: focus.session_ids.iter().cloned().collect(),
        }
    }

    /// Turns focus mode on with exactly these sessions.
    pub(super) fn enter_focus_mode(&self, ids: Vec<String>) {
        self.focus.borrow_mut().enter(ids);
        self.apply_focus_change();
    }

    /// Shows every session again. The set stays for the next focus block.
    pub(super) fn exit_focus_mode(&self) {
        if self.focus.borrow_mut().exit() {
            self.apply_focus_change();
        }
    }

    /// A session that starts while focus mode is on shows in the list.
    pub(super) fn focus_join(&self, id: &str) {
        if self.focus.borrow_mut().join(id) {
            self.save_focus_mode();
        }
    }

    /// A closed session leaves the focus set.
    pub(super) fn focus_forget(&self, id: &str) {
        if self.focus.borrow_mut().forget(id) {
            self.save_focus_mode();
        }
    }

    /// Says why a jump to a hidden session does nothing. True when it is hidden.
    pub(super) fn refuse_hidden_session(&self, id: &str) -> bool {
        if !self.focus_hides(id) {
            return false;
        }
        let name = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.name.clone())
            .unwrap_or_else(|| id.to_owned());
        self.overlay.add_toast(plain_toast(&format!(
            "{name} is hidden by focus mode. Exit focus mode to see it."
        )));
        true
    }

    fn apply_focus_change(&self) {
        self.save_focus_mode();
        self.refresh_focus_controls();
        self.rebuild_sidebar();
        self.render_workspace_tabs();
        if self
            .selected_session_id()
            .is_some_and(|id| self.focus_hides(&id))
        {
            self.select_another_session(None);
        }
    }

    fn save_focus_mode(&self) {
        let value = self.focus.borrow().to_value();
        self.save_window_preference(focus::PREFERENCE_KEY, value);
    }

    fn refresh_focus_controls(&self) {
        let active = self.focus_is_active();
        if let Some(action) = self
            .window
            .lookup_action("focus-exit")
            .and_downcast::<gio::SimpleAction>()
        {
            action.set_enabled(active);
        }
        self.focus_banner.set_revealed(active);
    }

    /// Keeps the banner's counts in step with the list; called on every rebuild.
    pub(super) fn refresh_focus_banner(&self) {
        if !self.focus_is_active() {
            return;
        }
        let (hidden, shown) = {
            let sessions = self.sessions.borrow();
            let hidden = sessions.keys().filter(|id| self.focus_hides(id)).count();
            (hidden, sessions.len() - hidden)
        };
        self.focus_banner.set_title(&banner_title(shown, hidden));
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

        let active = self.focus_is_active();
        let chosen = {
            let focus = self.focus.borrow();
            if focus.session_ids.is_empty() {
                self.selected_session_id().into_iter().collect()
            } else {
                focus.session_ids.clone()
            }
        };
        let projects = self
            .project_summaries()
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
                if let Some(caption) = session
                    .record
                    .worktree_path
                    .as_ref()
                    .or(session.record.cwd.as_ref())
                    .and_then(|path| path.file_name())
                {
                    row.set_subtitle(&caption.to_string_lossy());
                }
                row.add_prefix(&check);
                let refreshing = dialog.clone();
                check.connect_toggled(move |_| refreshing.refresh_start());
                group.add(&row);
                dialog
                    .checks
                    .borrow_mut()
                    .push((session.record.id.clone(), check));
            }
            dialog.page.add(&group);
            dialog.groups.borrow_mut().push(group);
        }
        drop(sessions);
        dialog.start.set_label(if active {
            "Update Focus"
        } else {
            "Start Focus"
        });
        dialog.exit.set_visible(active);
        dialog.refresh_start();
        dialog.modal.present();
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
    use super::banner_title;

    #[test]
    fn the_banner_counts_shown_and_hidden_sessions() {
        assert_eq!(banner_title(1, 4), "Focus mode: 1 session shown, 4 hidden");
        assert_eq!(banner_title(3, 0), "Focus mode: 3 sessions shown, 0 hidden");
    }
}
