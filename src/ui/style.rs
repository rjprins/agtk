use crate::appearance::DEFAULT_UI_FONT_SIZE;

#[derive(Clone)]
pub(super) struct ChromeStyle {
    provider: gtk::CssProvider,
}

impl ChromeStyle {
    /// libadwaita owns the chrome; this only adds UI scaling and the session-state hints.
    pub(super) fn install(display: &gtk::gdk::Display) -> Self {
        let provider = gtk::CssProvider::new();
        provider.connect_parsing_error(|_, section, error| {
            eprintln!("agtk CSS error at {section:?}: {error}");
        });
        gtk::style_context_add_provider_for_display(
            display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let style = Self { provider };
        style.apply(DEFAULT_UI_FONT_SIZE);
        style
    }

    /// Ctrl+plus and Ctrl+minus scale the system font rather than replacing it.
    pub(super) fn apply(&self, font_size: u8) {
        let percent = u32::from(font_size) * 100 / u32::from(DEFAULT_UI_FONT_SIZE);
        let icon = 16 * percent / 100;
        self.provider.load_from_string(&format!(
            "window {{ font-size: {percent}%; }}\n.provider-icon {{ -gtk-icon-size: {icon}px; }}\n{CHROME_CSS}"
        ));
    }
}

const CHROME_CSS: &str = r#"
.usage-status-bar {
  border-top: 1px solid var(--borders);
  background: var(--headerbar-bg-color);
  font-size: 0.85em;
  padding: 2px 6px;
}
.usage-status-bar > menubutton > button {
  min-height: 24px;
  padding: 0 6px;
  font-variant-numeric: tabular-nums;
}
.usage-status-bar image { -gtk-icon-size: 14px; }
.context-meter.warning { color: var(--warning-color); }
quota-chart { color: var(--accent-color); }
quota-chart.warning { color: var(--warning-color); }
.navigation-sidebar row.session-ready:not(:selected) {
  background: color-mix(in srgb, var(--success-color) 12%, transparent);
}
.navigation-sidebar row.session-waiting:not(:selected) {
  background: color-mix(in srgb, var(--warning-color) 14%, transparent);
}
/* The stock selection is a faint gray; use the accent so the active session stands out. */
.session-list row:selected {
  background: color-mix(in srgb, var(--accent-bg-color) 35%, transparent);
  box-shadow: inset 4px 0 var(--accent-bg-color);
}
.session-list row:selected:hover {
  background: color-mix(in srgb, var(--accent-bg-color) 42%, transparent);
}
.session-list row:selected .session-title { font-weight: bold; }
/* Where a dragged session will land. */
.session-list row.drop-above { box-shadow: inset 0 3px var(--accent-bg-color); }
.session-list row.drop-below { box-shadow: inset 0 -3px var(--accent-bg-color); }
.navigation-sidebar row.drop-into {
  background: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
}
/* Project rows carry several icon buttons; keep them close so the name keeps its room. */
.project-actions > button:not(.project-name),
.project-actions > menubutton > button {
  min-width: 24px;
  padding-left: 3px;
  padding-right: 3px;
}
.workspace-tab-agent:not(:checked) {
  color: var(--accent-color);
  background: color-mix(in srgb, var(--accent-bg-color) 10%, transparent);
}
.workspace-tab-agent:checked {
  background: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
  box-shadow: inset 0 -2px var(--accent-bg-color);
}
.workspace-tab-shell:not(:checked) {
  color: var(--success-color);
  background: color-mix(in srgb, var(--success-color) 10%, transparent);
}
.workspace-tab-shell:checked {
  background: color-mix(in srgb, var(--success-color) 24%, transparent);
  box-shadow: inset 0 -2px var(--success-color);
}
.session-state { min-width: 12px; font-weight: bold; }
vte-terminal { padding: 6px 10px; }
.session-state.state-busy { color: var(--warning-color); }
.session-state.state-ready { color: var(--success-color); }
.session-state.state-waiting { color: var(--warning-color); }
.session-state.state-exited { color: var(--error-color); }
.session-state.state-running { color: var(--accent-color); }
/* PR comments: new ones stand out, ones sent to the agent wait, resolved ones rest. */
.pr-comment {
  padding: 6px 8px;
  border-radius: 8px;
}
.pr-comment-new { background: color-mix(in srgb, var(--warning-color) 14%, transparent); }
.pr-comment-sent { background: color-mix(in srgb, var(--accent-bg-color) 18%, transparent); }
.pr-comment-resolved { background: color-mix(in srgb, var(--success-color) 10%, transparent); }
.brief-comment-dot {
  min-width: 8px;
  min-height: 8px;
  border-radius: 50%;
  background: var(--accent-bg-color);
}
.brief-entry {
  padding: 8px 6px;
}
.brief-entry + .brief-entry {
  border-top: 1px solid alpha(currentColor, 0.12);
}
.brief-entry:hover {
  background: alpha(currentColor, 0.04);
}
button.brief-action.image-button {
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  opacity: 0.6;
}
button.brief-action.image-button:hover,
button.brief-action.image-button:focus-visible,
button.brief-action.image-button.success {
  opacity: 1;
}
.brief-comment {
  padding: 2px 0 2px 8px;
  border-left: 2px solid var(--accent-bg-color);
  font-size: 0.9em;
}
.terminal-comment {
  padding: 8px;
  border-radius: 6px;
  background-color: var(--popover-bg-color);
  color: var(--popover-fg-color);
  box-shadow: 0 0 0 1px var(--border-color), 0 2px 8px alpha(black, 0.25);
}
.terminal-comment-field {
  border: 1px solid alpha(currentColor, 0.2);
  border-radius: 4px;
}
.terminal-comment-field textview,
.terminal-comment-field text {
  background: transparent;
}
.brief-comment-box {
  border: 1px solid alpha(currentColor, 0.2);
  border-radius: 6px;
  overflow: hidden;
}
.pr-approved {
  margin-left: -13px;
  color: var(--success-color);
}
.pr-update-open {
  padding: 6px;
}
.pr-update-dot {
  min-width: 8px;
  min-height: 8px;
  border-radius: 50%;
  background: var(--accent-bg-color);
}
/* The pinned session's terminal has the color of the terminal in the main
   area, so a line keeps the two apart. */
.pinned-panel { border-left: 1px solid var(--border-color); }
/* The strip above the pinned session's terminal. The divider above it
   already draws a line. */
.pinned-header { padding: 2px 6px 2px 12px; }
.pinned-header button { min-height: 24px; min-width: 24px; padding: 0; }
.pinned-nudge { padding: 6px 6px 6px 12px; background-color: var(--accent-bg-color); color: var(--accent-fg-color); }
.pinned-nudge button { min-height: 24px; min-width: 24px; padding: 0; color: inherit; }
.attention-dot {
  min-width: 6px;
  min-height: 6px;
  margin: -3px -5px 0 0;
  border-radius: 50%;
  background: var(--accent-bg-color);
}
"#;
