//! More windows over the same sessions. Every window lists every session,
//! and a session's terminal shows in one window at a time: selecting it in
//! another window moves it there.

use super::*;

/// What a window shows while its selected session is open in another window.
pub(super) const ELSEWHERE_PAGE: &str = "elsewhere";

/// The further windows open when agtk rebuilt itself, reopened once it is back.
const RESTART_WINDOWS_PREFERENCE: &str = "restartWindows";

/// The main window's name. A further window keeps its name across a restart
/// in its snapshot.
pub(super) const WINDOW_NAME_PREFERENCE: &str = "windowName";

/// The longest window name, in characters.
pub(super) const MAX_WINDOW_NAME: usize = 80;

/// A window name as typed: trimmed and cut to length; none when blank.
pub(super) fn tidy_window_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()).then(|| name.chars().take(MAX_WINDOW_NAME).collect())
}

/// The window title: its name, else its number while more windows are open.
fn window_title(name: Option<&str>, number: usize, numbered: bool) -> String {
    match name {
        Some(name) => format!("{name} — agtk"),
        None if numbered => format!("agtk {number}"),
        None => "agtk".to_owned(),
    }
}

/// A further window as it was when agtk restarted. The main window keeps its
/// layout in its own preferences.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowSnapshot {
    focus: crate::focus::FocusMode,
    #[serde(default)]
    name: Option<String>,
    selected: Option<String>,
    pinned: Option<String>,
    collapsed_projects: BTreeSet<String>,
    inactive_projects_expanded: bool,
    size: window_size::WindowSize,
    /// The window used last, which gets the focus back.
    active: bool,
}

impl Workspace {
    pub(super) fn install_window_actions(&self) {
        self.add_action("new-window", true, |workspace| {
            workspace.open_new_window();
        });
        self.application
            .set_accels_for_action("win.new-window", &["<Control><Shift>n"]);
        self.add_action("rename-window", true, |workspace| {
            workspace.open_rename_window_dialog()
        });
    }

    /// What other windows call this one: its name, else "agtk" and its number.
    pub(super) fn window_label(&self) -> String {
        self.window_name
            .borrow()
            .clone()
            .unwrap_or_else(|| format!("agtk {}", self.window_number))
    }

    /// Takes the saved name before the window shows.
    pub(super) fn load_window_name(&self, name: Option<String>) {
        *self.window_name.borrow_mut() = name.as_deref().and_then(tidy_window_name);
        self.refresh_window_titles();
    }

    /// Names the window, or clears its name with none.
    pub(super) fn set_window_name(&self, name: Option<String>) {
        let name = name.as_deref().and_then(tidy_window_name);
        if *self.window_name.borrow() == name {
            return;
        }
        self.save_window_preference(
            WINDOW_NAME_PREFERENCE,
            name.clone().map_or(serde_json::Value::Null, Into::into),
        );
        *self.window_name.borrow_mut() = name;
        self.refresh_window_titles();
    }

    fn open_rename_window_dialog(&self) {
        let entry = gtk::Entry::builder()
            .text(self.window_name.borrow().as_deref().unwrap_or_default())
            .placeholder_text(format!("agtk {}", self.window_number))
            .max_length(MAX_WINDOW_NAME as i32)
            .activates_default(true)
            .build();
        let dialog = adw::AlertDialog::new(
            Some("Rename Window"),
            Some("The name shows in the window title and the sidebar. Leave it empty to clear it."),
        );
        dialog.set_extra_child(Some(&entry));
        dialog.add_responses(&[("cancel", "_Cancel"), ("rename", "_Rename")]);
        dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("rename"));
        dialog.set_close_response("cancel");
        dialog.set_focus(Some(&entry));
        let workspace = self.clone();
        dialog.connect_response(Some("rename"), move |_, _| {
            workspace.set_window_name(Some(entry.text().to_string()));
        });
        dialog.present(Some(&self.window));
    }

    /// The page with a button that brings the selected session back here.
    pub(super) fn elsewhere_page(&self) -> adw::StatusPage {
        let bring_back = gtk::Button::builder()
            .label("Show Here")
            .halign(gtk::Align::Center)
            .build();
        bring_back.add_css_class("pill");
        bring_back.add_css_class("suggested-action");
        let workspace = self.clone();
        bring_back.connect_clicked(move |_| {
            if let Some(id) = workspace.selected_session_id() {
                workspace.activate_session(&id);
            }
        });
        adw::StatusPage::builder()
            .icon_name("window-new-symbolic")
            .title("Open in Another Window")
            .description("This session shows in another agtk window.")
            .child(&bring_back)
            .build()
    }

    /// Opens another window over the same sessions, with nothing selected yet.
    pub(super) fn open_new_window(&self) -> Workspace {
        self.open_window(None)
    }

    /// Opens another window, as `snapshot` describes or else like this one.
    fn open_window(&self, snapshot: Option<&WindowSnapshot>) -> Workspace {
        let window = build_window(SharedState::of(self));
        window.copy_layout_from(self);
        window.copy_project_collapse_from(self);
        window.copy_queue_view_from(self);
        if let Some(snapshot) = snapshot {
            *window.collapsed_projects.borrow_mut() = Some(snapshot.collapsed_projects.clone());
            window
                .inactive_projects_expanded
                .set(snapshot.inactive_projects_expanded);
            window.load_focus_mode(snapshot.focus.clone());
            window.load_window_name(snapshot.name.clone());
            window
                .window
                .set_default_size(snapshot.size.width, snapshot.size.height);
            if snapshot.size.maximized {
                window.window.maximize();
            }
        }
        let sessions = self
            .sessions
            .borrow()
            .values()
            .map(|session| (session.record.clone(), session.terminal.clone()))
            .collect::<Vec<_>>();
        for (record, terminal) in sessions {
            let row = window.build_session_row(&record, &terminal);
            if let Some(session) = self.sessions.borrow_mut().get_mut(&record.id) {
                session.rows.insert(window.window_id, row);
            }
            window.apply_session_state(&record.id);
            window.refresh_session_pr_button(&record.id);
        }
        window.update_pr_indicator();
        window.window_render_brief();
        window.window_render_pr_updates();
        window.window_render_claude_preset_menu();
        window.window_show_claude_defaults();
        window.new_shell_button.set_sensitive(true);
        window.menus.enable_surfaces();
        window.launch_button.set_sensitive(true);
        // The main window enables focus mode once the sessions load; they already have.
        window.settle_focus_mode();
        if let Some(snapshot) = snapshot {
            if let Some(id) = &snapshot.pinned {
                window.pin_session(id, false);
            }
            if let Some(id) = &snapshot.selected
                && !window.focus_hides(id)
            {
                window.activate_session(id);
            }
        }
        // A new window takes the focus, so control requests go to it.
        window.last_active_window.set(window.window_id);
        window.window.present();
        window
    }

    /// Keeps the further windows for the restarted agtk to reopen.
    pub(super) fn save_restart_windows(&self) {
        let last = self.last_active_window.get();
        let snapshots = self
            .all_windows()
            .into_iter()
            .skip(1)
            .map(|window| {
                let (width, height) = window.window.default_size();
                WindowSnapshot {
                    focus: window.focus.borrow().clone(),
                    name: window.window_name.borrow().clone(),
                    selected: window.selected_session_id(),
                    pinned: window.pinned_session.borrow().clone(),
                    collapsed_projects: window
                        .collapsed_projects
                        .borrow()
                        .clone()
                        .unwrap_or_default(),
                    inactive_projects_expanded: window.inactive_projects_expanded.get(),
                    size: window_size::WindowSize {
                        width,
                        height,
                        maximized: window.window.is_maximized(),
                    },
                    active: window.window_id == last,
                }
            })
            .collect::<Vec<_>>();
        if let Some(store) = self.store.borrow().as_ref() {
            let value = serde_json::to_value(snapshots).unwrap_or(serde_json::Value::Null);
            let _ = store.set_preference(RESTART_WINDOWS_PREFERENCE, &value);
        }
    }

    /// Reopens the further windows open before agtk rebuilt itself, once.
    pub(super) fn restore_restart_windows(&self) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let Ok(Some(value)) = store.preference(RESTART_WINDOWS_PREFERENCE) else {
            return;
        };
        let _ = store.set_preference(RESTART_WINDOWS_PREFERENCE, &serde_json::Value::Null);
        let snapshots: Vec<WindowSnapshot> = serde_json::from_value(value).unwrap_or_default();
        if snapshots.is_empty() {
            return;
        }
        let mut active = self.clone();
        for snapshot in &snapshots {
            let window = self.open_window(Some(snapshot));
            if snapshot.active {
                active = window;
            }
        }
        active.last_active_window.set(active.window_id);
        active.window.present();
    }

    /// Starts a new window laid out like this one.
    fn copy_layout_from(&self, source: &Workspace) {
        self.load_dialog_sizes();
        self.load_board_preferences();
        self.apply_appearance();
        self.sidebar_split
            .set_position(source.sidebar_split.position());
        self.changes
            .split
            .set_max_sidebar_width(source.changes.split.max_sidebar_width());
        {
            let source_state = source.changes.state.borrow();
            let mut state = self.changes.state.borrow_mut();
            state.base_ref_by_context = source_state.base_ref_by_context.clone();
            state.page_by_context = source_state.page_by_context.clone();
        }
        self.changes.updating_base.set(true);
        self.changes
            .commits_ago
            .set_value(source.changes.commits_ago.value());
        self.changes.updating_base.set(false);
        self.markdown_preview.set(source.markdown_preview.get());
        self.auto_reload.set_active(source.auto_reload.is_active());
        let recent_first = source.changes.explorer.recent_first.is_active();
        self.changes.explorer.set_recent_first(recent_first);
        self.changes.explorer.recent_first.set_active(recent_first);
        if let Some(page) = source.changes.pages.visible_child_name() {
            self.changes.pages.set_visible_child_name(&page);
        }
    }

    /// The window the session's terminal is in, in its main area or its panel.
    pub(super) fn window_holding(&self, id: &str) -> Option<Workspace> {
        let page = self.sessions.borrow().get(id)?.page.clone();
        self.all_windows().into_iter().find(|window| {
            window.in_panel(id)
                || window
                    .stack
                    .child_by_name(id)
                    .is_some_and(|child| child == page)
        })
    }

    /// The window that shows the session, or this one when none does. A
    /// session's handlers belong to the window that attached it, but focus
    /// can move it to another, and what they open belongs where the user is.
    pub(super) fn session_window(&self, id: &str) -> Workspace {
        self.window_holding(id).unwrap_or_else(|| self.clone())
    }

    /// Moves the session's terminal into this window's main area, from
    /// wherever it is. Returns false when it already was here.
    pub(super) fn claim_session_page(&self, id: &str) -> bool {
        let Some(page) = self.sessions.borrow().get(id).map(|s| s.page.clone()) else {
            return false;
        };
        if self
            .stack
            .child_by_name(id)
            .is_some_and(|child| child == page)
        {
            return false;
        }
        self.take_session_page(id);
        self.stack.add_named(&page, Some(id));
        self.apply_session_font(id);
        true
    }

    /// Whether another window has the session's terminal in front.
    pub(super) fn shown_in_other_window(&self, id: &str) -> bool {
        self.window_holding(id).is_some_and(|holder| {
            holder.window_id != self.window_id
                && (holder.in_panel(id) || holder.stack.visible_child_name().as_deref() == Some(id))
        })
    }

    /// Whether some window has the session in its panel.
    pub(super) fn in_any_panel(&self, id: &str) -> bool {
        self.all_windows().iter().any(|window| window.in_panel(id))
    }

    /// Takes the session's terminal out of whichever window holds it.
    pub(super) fn take_session_page(&self, id: &str) {
        if let Some(holder) = self.window_holding(id) {
            holder.release_session_page(id, holder.window_id != self.window_id);
        }
    }

    /// Gives up the session's terminal, keeping the row. When it `moved` to
    /// another window, a window that was showing it says where it went.
    fn release_session_page(&self, id: &str, moved: bool) {
        if self.side_session.borrow().as_deref() == Some(id) {
            self.side_session.borrow_mut().take();
            self.changes.pinned.clear();
            return;
        }
        if self.is_pinned(id) {
            self.pinned_session.borrow_mut().take();
            self.changes.pinned.clear();
            self.save_window_preference(
                pinned_ui::PINNED_SESSION_PREFERENCE,
                serde_json::Value::Null,
            );
            if let Some(row) = self.session_row(id) {
                row.row.set_selectable(true);
            }
            self.mark_pinned_row(id, false);
            if self.focus_filters() {
                self.window_rebuild_sidebar();
            }
            return;
        }
        let showing = self.stack.visible_child_name().as_deref() == Some(id);
        let page = self.sessions.borrow().get(id).map(|s| s.page.clone());
        if let Some(page) = page {
            self.stack.remove(&page);
        }
        if showing && moved {
            self.stack.set_visible_child_name(ELSEWHERE_PAGE);
        }
    }

    /// A window other than the main one closed: hands its terminals to the
    /// main window and forgets its rows.
    pub(super) fn close_window_view(&self) {
        let Some(main) = self.all_windows().into_iter().next() else {
            return;
        };
        self.windows
            .borrow_mut()
            .retain(|window| window.window_id != self.window_id);
        main.refresh_window_titles();
        let ids = self.sessions.borrow().keys().cloned().collect::<Vec<_>>();
        for id in &ids {
            let held_here = self.in_panel(id)
                || self.sessions.borrow().get(id).is_some_and(|session| {
                    self.stack
                        .child_by_name(id)
                        .is_some_and(|child| child == session.page)
                });
            if held_here {
                self.release_session_page(id, true);
                let page = self.sessions.borrow().get(id).map(|s| s.page.clone());
                if let Some(page) = page {
                    main.stack.add_named(&page, Some(id));
                }
            }
        }
        for session in self.sessions.borrow_mut().values_mut() {
            session.rows.remove(&self.window_id);
        }
        // Sessions this window's focus held show in the others again.
        if self.focus_is_active() {
            main.refresh_focus_everywhere();
        }
        // The main window may have been showing where its session went.
        if main.stack.visible_child_name().as_deref() == Some(ELSEWHERE_PAGE)
            && let Some(id) = main.selected_session_id()
        {
            main.activate_session(&id);
        }
    }

    /// Numbers the window titles while more than one is open, so the
    /// application switcher tells them apart.
    pub(super) fn refresh_window_titles(&self) {
        let windows = self.all_windows();
        let numbered = windows.len() > 1;
        for window in windows {
            let name = window.window_name.borrow().clone();
            let title = window_title(name.as_deref(), window.window_number, numbered);
            window.window.set_title(Some(&title));
            window
                .sidebar_heading
                .set_label(name.as_deref().unwrap_or("agtk"));
            window.sidebar_heading.set_tooltip_text(name.as_deref());
        }
    }

    /// Whether this window is still open; timers of a closed one stop.
    pub(super) fn is_open(&self) -> bool {
        self.windows
            .borrow()
            .iter()
            .any(|window| window.window_id == self.window_id)
    }

    /// The window control requests act on: the one used last.
    pub(super) fn control_window(&self) -> Workspace {
        let windows = self.all_windows();
        let last = self.last_active_window.get();
        windows
            .iter()
            .find(|window| window.window_id == last)
            .or_else(|| windows.first())
            .cloned()
            .unwrap_or_else(|| self.clone())
    }

    /// The window a request from this session acts on: the one whose focus
    /// holds it, so what an agent starts joins its focus and shows next to
    /// it. Otherwise the one used last.
    pub(super) fn control_window_for(&self, origin_session_id: Option<&str>) -> Workspace {
        origin_session_id
            .and_then(|id| {
                self.all_windows()
                    .into_iter()
                    .find(|window| window.focus.borrow().holds(id))
            })
            .unwrap_or_else(|| self.control_window())
    }

    /// Saves a preference that only the main window's layout restores.
    pub(super) fn save_window_preference(&self, key: &'static str, value: serde_json::Value) {
        if self.is_main_window() {
            self.save_preference(key, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_WINDOW_NAME, tidy_window_name, window_title};

    #[test]
    fn a_blank_name_clears_and_a_long_one_is_cut() {
        assert_eq!(tidy_window_name("  Billing  ").as_deref(), Some("Billing"));
        assert_eq!(tidy_window_name("   "), None);
        let long = "é".repeat(MAX_WINDOW_NAME + 5);
        assert_eq!(
            tidy_window_name(&long).map(|name| name.chars().count()),
            Some(MAX_WINDOW_NAME)
        );
    }

    #[test]
    fn the_title_prefers_the_name_over_the_number() {
        assert_eq!(window_title(Some("Billing"), 2, true), "Billing — agtk");
        assert_eq!(window_title(None, 2, true), "agtk 2");
        assert_eq!(window_title(None, 1, false), "agtk");
    }
}
