use super::turn_end_ui::PromptSender;
use super::*;
use crate::agent_models::{self, CLAUDE_OWN_DEFAULT};
use crate::claude_defaults::{self, ClaudeDefaults};
use crate::claude_presets::{
    ClaudeEffort, ClaudeModelPreset, ClaudePresetPreferences, valid_model,
};
use crate::control::{ClaudePresetApplyParams, ClaudePresetsSetParams};
use crate::providers::DiscoveryRoots;

/// The model row's choice that leaves the model as it is.
const KEEP: &str = "";
/// The model row's choice that reveals an entry for any model ID.
const OTHER: &str = "other";

/// The Claude Model dialog: presets, then any model and effort.
#[derive(Clone)]
pub(super) struct ClaudeModelChooser {
    pub page: adw::PreferencesPage,
    pub presets: gtk::ListBox,
    model: adw::ComboRow,
    /// What `/model` gets for each row of `model`.
    models: Rc<Vec<String>>,
    custom_model: adw::EntryRow,
    effort: adw::ComboRow,
    pub apply: adw::ButtonRow,
}

impl ClaudeModelChooser {
    pub fn build() -> Self {
        let presets = boxed_list();
        let page = dialog_page(
            &presets,
            "Ctrl+Shift+M moves to the next preset and Enter applies it.",
        );
        let mut models = vec![KEEP.to_owned(), "default".to_owned()];
        let mut labels = vec![
            "Keep current model".to_owned(),
            CLAUDE_OWN_DEFAULT.to_owned(),
        ];
        // The codex home only matters to Codex's own list.
        for option in agent_models::model_options(
            SessionKind::Claude,
            &DiscoveryRoots::from_environment().codex_home_dir,
        )
        .into_iter()
        .filter(|option| !option.value.is_empty())
        {
            labels.push(format!("{} ({})", option.label, option.value));
            models.push(option.value);
        }
        models.push(OTHER.to_owned());
        labels.push("Other model ID…".to_owned());
        let model = adw::ComboRow::builder()
            .title("Model")
            .model(&gtk::StringList::new(
                &labels.iter().map(String::as_str).collect::<Vec<_>>(),
            ))
            .build();
        let custom_model = adw::EntryRow::builder()
            .title("Model ID, such as claude-opus-5-5")
            .visible(false)
            .build();
        let mut efforts = vec!["Keep current effort"];
        efforts.extend(ClaudeEffort::ALL.map(ClaudeEffort::as_str));
        let effort = adw::ComboRow::builder()
            .title("Effort")
            .model(&gtk::StringList::new(&efforts))
            .build();
        let apply = adw::ButtonRow::builder()
            .title("Apply to this session")
            .sensitive(false)
            .build();
        apply.add_css_class("suggested-action");
        let group = adw::PreferencesGroup::builder()
            .title("Any model and effort")
            .description("Sends /model and /effort to the selected Claude session.")
            .build();
        group.add(&model);
        group.add(&custom_model);
        group.add(&effort);
        group.add(&apply);
        page.add(&group);
        let chooser = Self {
            page,
            presets,
            model,
            models: Rc::new(models),
            custom_model,
            effort,
            apply,
        };
        let update = {
            let chooser = chooser.clone();
            move || {
                chooser
                    .custom_model
                    .set_visible(chooser.selected_model() == OTHER);
                chooser.apply.set_sensitive(chooser.commands().is_some());
            }
        };
        let on_model = update.clone();
        chooser.model.connect_selected_notify(move |_| on_model());
        let on_effort = update.clone();
        chooser.effort.connect_selected_notify(move |_| on_effort());
        chooser.custom_model.connect_changed(move |_| update());
        chooser
    }

    fn selected_model(&self) -> &str {
        self.models
            .get(self.model.selected() as usize)
            .map_or(KEEP, String::as_str)
    }

    /// The commands the choice sends, or none when it changes nothing or the
    /// typed model ID is not one argument.
    fn commands(&self) -> Option<Vec<String>> {
        let mut commands = Vec::new();
        let model = match self.selected_model() {
            OTHER => {
                let typed = self.custom_model.text();
                let typed = typed.trim();
                if !valid_model(typed) {
                    return None;
                }
                Some(typed.to_owned())
            }
            KEEP => None,
            model => Some(model.to_owned()),
        };
        if let Some(model) = model {
            commands.push(format!("/model {model}\r"));
        }
        if let Some(effort) = (self.effort.selected() as usize)
            .checked_sub(1)
            .and_then(|index| ClaudeEffort::ALL.get(index))
        {
            commands.push(format!("/effort {}\r", effort.as_str()));
        }
        (!commands.is_empty()).then_some(commands)
    }
}

impl Workspace {
    pub(super) fn handle_claude_control(&self, pending: PendingRequest) {
        match pending.request.command.clone() {
            ControlCommand::ClaudePresetsSet(params) => {
                self.set_claude_presets(params, Some(pending));
            }
            ControlCommand::ClaudePresetApply(params) => {
                self.apply_claude_preset(params, Some(pending));
            }
            _ => unreachable!("caller filters Claude commands"),
        }
    }

    pub(super) fn load_claude_presets(&self, preferences: ClaudePresetPreferences) {
        *self.claude_presets.borrow_mut() = preferences;
        self.selected_claude_preset.set(0);
        let presets = &self.claude_presets.borrow().presets;
        self.preferences
            .claude_presets
            .set_text(&serde_json::to_string(presets).unwrap_or_else(|_| "[]".to_owned()));
        self.render_claude_preset_menu();
        self.update_claude_actions();
    }

    pub(super) fn set_claude_presets(
        &self,
        params: ClaudePresetsSetParams,
        pending: Option<PendingRequest>,
    ) {
        let preferences = match ClaudePresetPreferences::new(params.presets) {
            Ok(preferences) => preferences,
            Err(error) => {
                self.report_failure(
                    pending,
                    ErrorCode::InvalidParams,
                    "Claude presets are invalid",
                    error.to_string(),
                );
                return;
            }
        };
        let Some(store) = self.store.borrow().clone() else {
            self.report_failure(
                pending,
                ErrorCode::InternalError,
                "Workspace is loading",
                "Claude preset settings are not available yet".to_owned(),
            );
            return;
        };
        let value = match serde_json::to_value(&preferences.presets) {
            Ok(value) => value,
            Err(error) => {
                self.report_launch_failure(
                    pending,
                    "Could not encode Claude presets",
                    error.to_string(),
                );
                return;
            }
        };
        self.run_io(
            move || store.set_preference("claudeModelPresets", &value),
            move |workspace, result| match result {
                Ok(()) => {
                    workspace.load_claude_presets(preferences);
                    if let Some(pending) = pending {
                        let id = pending.request.id.clone();
                        match serde_json::to_value(&workspace.claude_presets.borrow().presets) {
                            Ok(presets) => {
                                let _ = pending.respond(ControlResponse::success(
                                    id,
                                    serde_json::json!({ "presets": presets }),
                                ));
                            }
                            Err(error) => workspace.report_launch_failure(
                                Some(pending),
                                "Could not describe Claude presets",
                                error.to_string(),
                            ),
                        }
                    }
                }
                Err(error) => workspace.report_launch_failure(
                    pending,
                    "Could not save Claude presets",
                    error.to_string(),
                ),
            },
        );
    }

    pub(super) fn apply_claude_preset(
        &self,
        params: ClaudePresetApplyParams,
        pending: Option<PendingRequest>,
    ) {
        let preset = self
            .claude_presets
            .borrow()
            .preset(&params.preset_id)
            .cloned();
        let Some(preset) = preset else {
            self.report_failure(
                pending,
                ErrorCode::OperationRefused,
                "Claude preset was not found",
                params.preset_id,
            );
            return;
        };
        if !self.send_claude_commands(&params.session_id, &preset.commands()) {
            self.report_failure(
                pending,
                ErrorCode::OperationRefused,
                "Preset requires a live Claude session",
                params.session_id,
            );
            return;
        }
        if let Some(pending) = pending {
            let id = pending.request.id.clone();
            let _ = pending.respond(ControlResponse::success(
                id,
                serde_json::json!({
                    "sessionId": params.session_id,
                    "preset": preset,
                    "commandsSent": 2
                }),
            ));
        }
    }

    /// Types `commands` into a live Claude session; false when there is none.
    fn send_claude_commands(&self, session_id: &str, commands: &[String]) -> bool {
        let terminal = self
            .sessions
            .borrow()
            .get(session_id)
            .filter(|session| {
                session.record.kind == SessionKind::Claude
                    && session.record.state != SessionState::Exited
            })
            .map(|session| session.terminal.clone());
        let Some(terminal) = terminal else {
            return false;
        };
        for command in commands {
            terminal.feed_child(command.as_bytes());
        }
        // A command is no work that anyone else waits for.
        self.note_prompt_sender(session_id, PromptSender::User);
        self.mark_agent_busy(session_id);
        true
    }

    /// The selected session's terminal, when it is a live agent that knows `/compact`.
    fn compactable_terminal(&self) -> Option<(String, vte::Terminal)> {
        let id = self.selected_session_id()?;
        let terminal = self
            .sessions
            .borrow()
            .get(&id)
            .filter(|session| {
                matches!(
                    session.record.kind,
                    SessionKind::Claude | SessionKind::Codex
                ) && session.record.state != SessionState::Exited
            })
            .map(|session| session.terminal.clone())?;
        Some((id, terminal))
    }

    /// Submits `/compact` to the selected agent session.
    pub(super) fn compact_selected_session(&self) {
        self.status_bar.session.button.popdown();
        let Some((id, terminal)) = self.compactable_terminal() else {
            self.show_error("Compacting applies only to live Claude and Codex sessions");
            return;
        };
        terminal.feed_child(b"/compact\r");
        self.note_prompt_sender(&id, PromptSender::User);
        self.mark_agent_busy(&id);
    }

    /// Sends the dialog's own model and effort to the selected session.
    pub(super) fn apply_chosen_claude_model(&self) {
        let Some(commands) = self.claude_model_chooser.commands() else {
            return;
        };
        self.claude_model_window.hide();
        self.send_to_selected_claude(&commands);
    }

    /// Sends what the status bar's model and effort menus pick to the selected session.
    pub(super) fn install_claude_menus(&self) {
        let workspace = self.clone();
        self.status_bar
            .model_action
            .connect_activate(move |_, target| {
                if let Some(model) = target
                    .and_then(|target| target.get::<String>())
                    .filter(|model| valid_model(model))
                {
                    workspace.send_to_selected_claude(&[format!("/model {model}\r")]);
                }
            });
        let workspace = self.clone();
        self.status_bar
            .effort_action
            .connect_activate(move |_, target| {
                let target = target.and_then(|target| target.get::<String>());
                if let Some(effort) = ClaudeEffort::ALL
                    .into_iter()
                    .find(|effort| target.as_deref() == Some(effort.as_str()))
                {
                    workspace.send_to_selected_claude(&[format!("/effort {}\r", effort.as_str())]);
                }
            });
        let workspace = self.clone();
        self.status_bar
            .default_model_action
            .connect_activate(move |_, target| {
                if let Some(model) = target.and_then(|target| target.get::<String>()) {
                    let effort = workspace.claude_defaults.borrow().effort.clone();
                    workspace.choose_claude_defaults(ClaudeDefaults { model, effort });
                    workspace.focus_selected_terminal_after_menu();
                }
            });
        let workspace = self.clone();
        self.status_bar
            .default_effort_action
            .connect_activate(move |_, target| {
                if let Some(effort) = target.and_then(|target| target.get::<String>()) {
                    let model = workspace.claude_defaults.borrow().model.clone();
                    workspace.choose_claude_defaults(ClaudeDefaults { model, effort });
                    workspace.focus_selected_terminal_after_menu();
                }
            });
    }

    /// Saves the model and effort new Claude sessions start with, and shows
    /// them in every window.
    pub(super) fn choose_claude_defaults(&self, defaults: ClaudeDefaults) {
        let defaults = defaults.valid();
        if *self.claude_defaults.borrow() == defaults {
            return;
        }
        if let Ok(value) = serde_json::to_value(&defaults) {
            self.save_preference(claude_defaults::PREFERENCE_KEY, value);
        }
        self.load_claude_defaults(defaults);
    }

    pub(super) fn load_claude_defaults(&self, defaults: ClaudeDefaults) {
        *self.claude_defaults.borrow_mut() = defaults;
        for window in self.all_windows() {
            window.window_show_claude_defaults();
        }
    }

    /// This window's part of `load_claude_defaults`.
    pub(super) fn window_show_claude_defaults(&self) {
        let defaults = self.claude_defaults.borrow().clone();
        self.status_bar.set_claude_defaults(&defaults);
        self.preferences.show_claude_defaults(&defaults);
        self.refresh_launch_models();
    }

    /// Types `commands` into the selected Claude session, then gives it the
    /// keyboard back from the menu or dialog they came from.
    fn send_to_selected_claude(&self, commands: &[String]) {
        let Some(session_id) = self.selected_session_id() else {
            return;
        };
        if !self.send_claude_commands(&session_id, commands) {
            self.show_error("Model changes apply only to live Claude sessions");
            return;
        }
        self.focus_selected_terminal_after_menu();
    }

    /// Gives the selected terminal the keyboard back from a menu or dialog.
    fn focus_selected_terminal_after_menu(&self) {
        if let Some(terminal) = self.selected_terminal() {
            // After the menu closes and hands focus back to its button.
            glib::idle_add_local_once(move || {
                terminal.grab_focus();
            });
        }
    }

    pub(super) fn apply_claude_presets_from_entry(&self) {
        let presets = match serde_json::from_str::<Vec<ClaudeModelPreset>>(
            self.preferences.claude_presets.text().as_str(),
        ) {
            Ok(presets) => presets,
            Err(error) => {
                self.show_error(&format!("Invalid Claude preset JSON: {error}"));
                return;
            }
        };
        self.set_claude_presets(ClaudePresetsSetParams { presets }, None);
    }

    pub(super) fn open_or_cycle_claude_presets(&self) {
        let Some(session_id) = self.selected_session_id() else {
            self.show_error("Select a Claude session first");
            return;
        };
        let is_claude = self
            .sessions
            .borrow()
            .get(&session_id)
            .is_some_and(|session| {
                session.record.kind == SessionKind::Claude
                    && session.record.state != SessionState::Exited
            });
        if !is_claude {
            self.show_error("Model presets apply only to Claude sessions");
            return;
        }
        let count = self.claude_presets.borrow().presets.len();
        if count == 0 {
            self.claude_model_window.present();
            return;
        }
        let was_visible = self.claude_model_window.is_visible();
        let index = if was_visible {
            (self.selected_claude_preset.get() + 1).rem_euclid(count as i32)
        } else {
            self.claude_model_window.present();
            0
        };
        self.selected_claude_preset.set(index);
        if was_visible {
            self.focus_selected_claude_preset();
        } else {
            let workspace = self.clone();
            glib::idle_add_local_once(move || workspace.focus_selected_claude_preset());
        }
    }

    pub(super) fn selected_is_live_claude(&self) -> bool {
        self.selected_session_id().is_some_and(|id| {
            self.sessions.borrow().get(&id).is_some_and(|session| {
                session.record.kind == SessionKind::Claude
                    && session.record.state != SessionState::Exited
            })
        })
    }

    pub(super) fn update_claude_actions(&self) {
        let selected_is_claude = self.selected_is_live_claude();
        self.status_bar.set_model_choosable(selected_is_claude);
        self.status_bar
            .set_compactable(self.compactable_terminal().is_some());
        self.sync_reader_toggle();
        if !selected_is_claude {
            self.claude_model_window.hide();
        }
    }

    fn render_claude_preset_menu(&self) {
        for window in self.all_windows() {
            window.window_render_claude_preset_menu();
        }
    }

    /// This window's part of `render_claude_preset_menu`.
    pub(super) fn window_render_claude_preset_menu(&self) {
        while let Some(child) = self.claude_model_chooser.presets.first_child() {
            self.claude_model_chooser.presets.remove(&child);
        }
        for preset in self.claude_presets.borrow().presets.clone() {
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&preset.name))
                .subtitle(format!(
                    "{} · {} effort",
                    preset.model,
                    preset.effort.as_str()
                ))
                .activatable(true)
                .build();
            let workspace = self.clone();
            let preset_id = preset.id;
            row.connect_activated(move |_| {
                let Some(session_id) = workspace.selected_session_id() else {
                    return;
                };
                workspace.claude_model_window.hide();
                workspace.apply_claude_preset(
                    ClaudePresetApplyParams {
                        session_id,
                        preset_id: preset_id.clone(),
                    },
                    None,
                );
            });
            self.claude_model_chooser.presets.append(&row);
        }
    }

    fn focus_selected_claude_preset(&self) {
        if !self.claude_model_window.is_visible() {
            return;
        }
        let index = self.selected_claude_preset.get().max(0);
        if let Some(row) = self.claude_model_chooser.presets.row_at_index(index) {
            row.grab_focus();
        }
    }
}
