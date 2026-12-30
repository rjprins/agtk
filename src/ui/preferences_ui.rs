use super::*;
use crate::agent_models::{self, CLAUDE_EFFORTS, CLAUDE_OWN_DEFAULT};
use crate::appearance::{
    DEFAULT_UI_FONT_SIZE, DEFAULT_VIEWER_FONT_SIZE, MAX_READER_FONT_SIZE, MAX_UI_FONT_SIZE,
    MAX_VIEWER_FONT_SIZE, MIN_READER_FONT_SIZE, MIN_UI_FONT_SIZE, MIN_VIEWER_FONT_SIZE,
};
use crate::claude_defaults::ClaudeDefaults;
use crate::claude_presets::valid_model;

pub(super) const APPEARANCE_PAGE: &str = "appearance";
pub(super) const SHORTCUTS_PAGE: &str = "shortcuts";
const CLAUDE_PAGE: &str = "claude";

/// One libadwaita preferences dialog for appearance, shortcuts, Claude presets and
/// the phone.
#[derive(Clone)]
pub(super) struct PreferencesDialog {
    pub(super) modal: modal::Modal,
    pages: adw::ViewStack,
    theme: adw::ComboRow,
    follow_system: adw::SwitchRow,
    font: adw::EntryRow,
    text_size: adw::SpinRow,
    reader_text_size: adw::SpinRow,
    viewer_text_size: adw::SpinRow,
    suggest_replies: adw::SwitchRow,
    auto_advance: adw::SwitchRow,
    pub(super) shortcut_entries: Rc<Vec<(ShortcutAction, gtk::Entry)>>,
    shortcut_resets: Rc<Vec<(ShortcutAction, gtk::Button)>>,
    pub(super) claude_presets: adw::EntryRow,
    /// The model new Claude sessions start with.
    claude_default_model: adw::ComboRow,
    /// The model each row of `claude_default_model` names; none for the last
    /// row, which reveals `claude_default_model_id`.
    claude_default_models: Rc<RefCell<Vec<Option<String>>>>,
    claude_default_model_id: adw::EntryRow,
    claude_default_effort: adw::ComboRow,
    pub(super) phone: phone_ui::PhonePage,
    /// Set while code, not the user, changes a row.
    updating: Rc<Cell<bool>>,
}

impl PreferencesDialog {
    pub(super) fn build(parent: &adw::ApplicationWindow) -> Self {
        let pages = adw::ViewStack::new();

        let theme_names = ThemeKey::ALL.map(|key| theme(key).name);
        let theme_row = adw::ComboRow::builder()
            .title("Theme")
            .subtitle("Colors the window and the terminals. Neutral keeps the system's colors.")
            .model(&gtk::StringList::new(&theme_names))
            .build();
        let follow_system = adw::SwitchRow::builder()
            .title("Follow System Style")
            .subtitle("Use the light or dark partner of the theme")
            .build();
        let font = adw::EntryRow::builder()
            .title("Font")
            .show_apply_button(true)
            .build();
        font.set_tooltip_text(Some("A Pango font description, such as Monospace 11"));
        let colors = adw::PreferencesGroup::builder().title("Theme").build();
        colors.add(&theme_row);
        colors.add(&follow_system);
        let terminal = adw::PreferencesGroup::builder().title("Terminal").build();
        terminal.add(&font);
        let text_size = adw::SpinRow::builder()
            .title("Interface Text Size")
            .subtitle(format!(
                "{DEFAULT_UI_FONT_SIZE} matches the system. Ctrl+Scroll resizes the surface under the pointer."
            ))
            .adjustment(&gtk::Adjustment::new(
                f64::from(DEFAULT_UI_FONT_SIZE),
                f64::from(MIN_UI_FONT_SIZE),
                f64::from(MAX_UI_FONT_SIZE),
                1.0,
                1.0,
                0.0,
            ))
            .build();
        let interface = adw::PreferencesGroup::builder().title("Interface").build();
        interface.add(&text_size);
        let reader_text_size = adw::SpinRow::builder()
            .title("Reader Text Size")
            .subtitle("The reader view and the ask panel, independent of the interface")
            .adjustment(&gtk::Adjustment::new(
                f64::from(DEFAULT_UI_FONT_SIZE),
                f64::from(MIN_READER_FONT_SIZE),
                f64::from(MAX_READER_FONT_SIZE),
                1.0,
                1.0,
                0.0,
            ))
            .build();
        interface.add(&reader_text_size);
        let viewer_text_size = adw::SpinRow::builder()
            .title("File and Diff Text Size")
            .subtitle("Shared by file and diff tabs, independent of terminal text")
            .adjustment(&gtk::Adjustment::new(
                f64::from(DEFAULT_VIEWER_FONT_SIZE),
                f64::from(MIN_VIEWER_FONT_SIZE),
                f64::from(MAX_VIEWER_FONT_SIZE),
                1.0,
                1.0,
                0.0,
            ))
            .build();
        interface.add(&viewer_text_size);
        let suggest_replies = adw::SwitchRow::builder()
            .title("Suggest Replies")
            .subtitle(format!(
                "Offer two replies when Claude or Codex finishes. Needs Ollama with {} on this computer.",
                crate::reply_suggestions::MODEL
            ))
            .build();
        interface.add(&suggest_replies);
        let auto_advance = adw::SwitchRow::builder()
            .title("Go On After Sending")
            .subtitle(
                "After you send an agent a message, go to the session that has waited on you longest",
            )
            .build();
        interface.add(&auto_advance);
        let appearance = adw::PreferencesPage::builder()
            .name(APPEARANCE_PAGE)
            .title("Appearance")
            .icon_name("preferences-desktop-appearance-symbolic")
            .build();
        appearance.add(&colors);
        appearance.add(&terminal);
        appearance.add(&interface);
        pages.add_titled_with_icon(
            &appearance,
            Some(APPEARANCE_PAGE),
            &appearance.title(),
            "preferences-desktop-appearance-symbolic",
        );

        let shortcuts_group = adw::PreferencesGroup::builder()
            .title("Application Shortcuts")
            .description(
                "Select a shortcut and press a new one with Ctrl, Alt, or Meta. It is saved right away.",
            )
            .build();
        let mut shortcut_entries = Vec::new();
        let mut shortcut_resets = Vec::new();
        for action in ShortcutAction::ALL {
            let entry = gtk::Entry::builder()
                .text(shortcuts_ui::accelerator_label(
                    action.default_accelerator(),
                ))
                .editable(false)
                .width_chars(18)
                .valign(gtk::Align::Center)
                .build();
            entry.set_tooltip_text(Some(&format!(
                "Select, then press the new shortcut for {}",
                action.label()
            )));
            entry.update_property(&[gtk::accessible::Property::Label(action.label())]);
            let reset = gtk::Button::builder()
                .icon_name("edit-undo-symbolic")
                .valign(gtk::Align::Center)
                .tooltip_text(format!("Reset shortcut for {}", action.label()))
                .build();
            reset.add_css_class("flat");
            let row = adw::ActionRow::builder().title(action.label()).build();
            row.add_suffix(&entry);
            row.add_suffix(&reset);
            shortcuts_group.add(&row);
            shortcut_entries.push((action, entry));
            shortcut_resets.push((action, reset));
        }
        let shortcuts = adw::PreferencesPage::builder()
            .name(SHORTCUTS_PAGE)
            .title("Shortcuts")
            .icon_name("preferences-desktop-keyboard-shortcuts-symbolic")
            .build();
        shortcuts.add(&shortcuts_group);
        pages.add_titled_with_icon(
            &shortcuts,
            Some(SHORTCUTS_PAGE),
            &shortcuts.title(),
            "preferences-desktop-keyboard-shortcuts-symbolic",
        );

        let claude_presets = adw::EntryRow::builder()
            .title("Presets JSON")
            .show_apply_button(true)
            .build();
        let claude_group = adw::PreferencesGroup::builder()
            .title("Claude Model Presets")
            .description(
                "A JSON array of named model and effort presets. Ctrl+Shift+M cycles through them in a Claude session.",
            )
            .build();
        claude_group.add(&claude_presets);
        let claude_default_model = adw::ComboRow::builder().title("Model").build();
        let claude_default_model_id = adw::EntryRow::builder()
            .title("Model ID, such as claude-opus-5-6")
            .show_apply_button(true)
            .visible(false)
            .build();
        let mut effort_labels = vec![CLAUDE_OWN_DEFAULT];
        effort_labels.extend(CLAUDE_EFFORTS);
        let claude_default_effort = adw::ComboRow::builder()
            .title("Effort")
            .model(&gtk::StringList::new(&effort_labels))
            .build();
        let defaults_group = adw::PreferencesGroup::builder()
            .title("New Sessions")
            .description(
                "What agtk starts a Claude session with when its launch names no model or effort. Claude's own default leaves it to Claude Code's settings. The status bar's model and effort menus set these too.",
            )
            .build();
        defaults_group.add(&claude_default_model);
        defaults_group.add(&claude_default_model_id);
        defaults_group.add(&claude_default_effort);
        let claude = adw::PreferencesPage::builder()
            .name(CLAUDE_PAGE)
            .title("Claude")
            .icon_name("applications-science-symbolic")
            .build();
        claude.add(&defaults_group);
        claude.add(&claude_group);
        pages.add_titled_with_icon(
            &claude,
            Some(CLAUDE_PAGE),
            &claude.title(),
            "applications-science-symbolic",
        );

        let phone = phone_ui::PhonePage::new();
        pages.add_titled_with_icon(
            &phone.page,
            phone.page.name().as_deref(),
            &phone.page.title(),
            "phone-symbolic",
        );

        let modal = modal::Modal::new(parent, "Preferences", 640, 620, &pages);
        let switcher = adw::ViewSwitcher::builder()
            .stack(&pages)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .build();
        modal.header().set_title_widget(Some(&switcher));

        Self {
            modal,
            pages,
            theme: theme_row,
            follow_system,
            font,
            text_size,
            reader_text_size,
            viewer_text_size,
            suggest_replies,
            auto_advance,
            shortcut_entries: Rc::new(shortcut_entries),
            shortcut_resets: Rc::new(shortcut_resets),
            claude_presets,
            claude_default_model,
            claude_default_models: Rc::default(),
            claude_default_model_id,
            claude_default_effort,
            phone,
            updating: Rc::new(Cell::new(false)),
        }
    }

    pub(super) fn open(&self, page: &str) {
        self.pages.set_visible_child_name(page);
        self.modal.present();
    }

    pub(super) fn is_showing(&self, page: &str) -> bool {
        self.modal.is_visible() && self.pages.visible_child_name().as_deref() == Some(page)
    }

    /// Mirrors the saved choice without treating it as a user edit.
    pub(super) fn show_suggest_replies(&self, enabled: bool) {
        self.updating.set(true);
        self.suggest_replies.set_active(enabled);
        self.updating.set(false);
    }

    /// Mirrors the saved choice without treating it as a user edit.
    pub(super) fn show_auto_advance(&self, enabled: bool) {
        self.updating.set(true);
        self.auto_advance.set_active(enabled);
        self.updating.set(false);
    }

    /// Mirrors the saved Claude defaults without treating them as user edits.
    pub(super) fn show_claude_defaults(&self, defaults: &ClaudeDefaults) {
        self.updating.set(true);
        let mut models = agent_models::claude_default_models()
            .into_iter()
            .map(|option| (Some(option.value), option.label))
            .collect::<Vec<_>>();
        // A typed model ID gets a row of its own.
        if !models
            .iter()
            .any(|(value, _)| value.as_deref() == Some(defaults.model.as_str()))
        {
            models.insert(1, (Some(defaults.model.clone()), defaults.model.clone()));
        }
        models.push((None, "Other model ID…".to_owned()));
        let labels = models
            .iter()
            .map(|(_, label)| label.as_str())
            .collect::<Vec<_>>();
        self.claude_default_model
            .set_model(Some(&gtk::StringList::new(&labels)));
        let selected = models
            .iter()
            .position(|(value, _)| value.as_deref() == Some(defaults.model.as_str()))
            .unwrap_or(0);
        self.claude_default_model.set_selected(selected as u32);
        *self.claude_default_models.borrow_mut() =
            models.into_iter().map(|(value, _)| value).collect();
        self.claude_default_model_id.set_visible(false);
        let effort = CLAUDE_EFFORTS
            .iter()
            .position(|effort| *effort == defaults.effort)
            .map_or(0, |index| index + 1);
        self.claude_default_effort.set_selected(effort as u32);
        self.updating.set(false);
    }

    /// Mirrors saved appearance settings without treating them as user edits.
    pub(super) fn show_appearance(&self, preferences: &AppearancePreferences) {
        self.updating.set(true);
        if let Some(index) = ThemeKey::ALL
            .iter()
            .position(|key| *key == preferences.theme)
        {
            self.theme.set_selected(index as u32);
        }
        self.follow_system.set_active(preferences.follow_system);
        if self.font.text().as_str() != preferences.font {
            self.font.set_text(&preferences.font);
        }
        self.text_size
            .set_value(f64::from(preferences.ui_font_size));
        self.reader_text_size
            .set_value(f64::from(preferences.reader_size()));
        self.viewer_text_size
            .set_value(f64::from(preferences.viewer_font_size));
        self.updating.set(false);
    }
}

impl Workspace {
    pub(super) fn connect_preferences(&self) {
        let preferences = self.preferences.clone();
        self.connect_phone_page();

        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences.theme.connect_selected_notify(move |row| {
            let Some(key) = ThemeKey::ALL.get(row.selected() as usize) else {
                return;
            };
            if !updating.get() {
                workspace.set_appearance(
                    AppearanceSetParams {
                        theme: Some(*key),
                        ..Default::default()
                    },
                    None,
                );
            }
        });

        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences.follow_system.connect_active_notify(move |row| {
            if !updating.get() {
                workspace.set_appearance(
                    AppearanceSetParams {
                        follow_system: Some(row.is_active()),
                        ..Default::default()
                    },
                    None,
                );
            }
        });

        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences.text_size.connect_value_notify(move |row| {
            if updating.get() {
                return;
            }
            let size = row.value().round() as u8;
            if size != workspace.appearance.borrow().ui_font_size {
                workspace.set_appearance(
                    AppearanceSetParams {
                        ui_font_size: Some(size),
                        ..Default::default()
                    },
                    None,
                );
            }
        });

        let workspace = self.clone();
        preferences.font.connect_apply(move |row| {
            workspace.set_appearance(
                AppearanceSetParams {
                    font: Some(row.text().to_string()),
                    ..Default::default()
                },
                None,
            );
        });

        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences
            .reader_text_size
            .connect_value_notify(move |row| {
                if !updating.get() {
                    workspace.set_appearance(
                        AppearanceSetParams {
                            reader_font_size: Some(row.value().round() as u8),
                            ..Default::default()
                        },
                        None,
                    );
                }
            });

        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences
            .viewer_text_size
            .connect_value_notify(move |row| {
                if !updating.get() {
                    workspace.set_appearance(
                        AppearanceSetParams {
                            viewer_font_size: Some(row.value().round() as u8),
                            ..Default::default()
                        },
                        None,
                    );
                }
            });

        preferences.show_suggest_replies(self.suggestions.is_enabled());
        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences
            .suggest_replies
            .connect_active_notify(move |row| {
                if !updating.get() {
                    workspace.set_suggest_replies(row.is_active());
                }
            });

        preferences.show_auto_advance(self.auto_advance.get());
        let workspace = self.clone();
        let updating = preferences.updating.clone();
        preferences.auto_advance.connect_active_notify(move |row| {
            if !updating.get() {
                workspace.set_auto_advance(row.is_active());
            }
        });

        for (action, entry) in preferences.shortcut_entries.iter() {
            self.install_shortcut_capture(*action, entry);
        }
        for (action, reset) in preferences.shortcut_resets.iter() {
            let workspace = self.clone();
            let action = *action;
            reset.connect_clicked(move |_| {
                workspace.set_shortcut(
                    ShortcutSetParams {
                        action,
                        accelerator: None,
                        reset: true,
                    },
                    None,
                );
            });
        }

        let workspace = self.clone();
        preferences
            .claude_presets
            .connect_apply(move |_| workspace.apply_claude_presets_from_entry());

        let workspace = self.clone();
        preferences
            .claude_default_model
            .connect_selected_notify(move |row| {
                let preferences = &workspace.preferences;
                if preferences.updating.get() {
                    return;
                }
                let chosen = preferences
                    .claude_default_models
                    .borrow()
                    .get(row.selected() as usize)
                    .cloned();
                let id_row = &preferences.claude_default_model_id;
                match chosen {
                    Some(Some(model)) => {
                        id_row.set_visible(false);
                        let effort = workspace.claude_defaults.borrow().effort.clone();
                        workspace.choose_claude_defaults(ClaudeDefaults { model, effort });
                    }
                    Some(None) => {
                        id_row.set_visible(true);
                        id_row.grab_focus();
                    }
                    None => {}
                }
            });

        let workspace = self.clone();
        preferences
            .claude_default_model_id
            .connect_apply(move |row| {
                let model = row.text().trim().to_owned();
                if !valid_model(&model) {
                    workspace.show_error("A model ID is one word, such as claude-opus-5-6");
                    return;
                }
                row.set_text("");
                let effort = workspace.claude_defaults.borrow().effort.clone();
                workspace.choose_claude_defaults(ClaudeDefaults { model, effort });
            });

        let workspace = self.clone();
        preferences
            .claude_default_effort
            .connect_selected_notify(move |row| {
                if workspace.preferences.updating.get() {
                    return;
                }
                let effort = (row.selected() as usize)
                    .checked_sub(1)
                    .and_then(|index| CLAUDE_EFFORTS.get(index))
                    .map_or_else(String::new, |effort| (*effort).to_owned());
                let model = workspace.claude_defaults.borrow().model.clone();
                workspace.choose_claude_defaults(ClaudeDefaults { model, effort });
            });
    }
}
