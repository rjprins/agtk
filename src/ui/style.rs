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
  border-top: 1px solid var(--border-color);
  background: var(--headerbar-bg-color);
  font-size: 0.85em;
  padding: 2px 6px;
}
.usage-status-bar > box > button.model-chooser,
.usage-status-bar menubutton > button {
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
/* Narrow trailing controls, so the session title gets the room. The PR button keeps
   enough left padding for its approved mark. */
.session-row > button.session-pr { min-width: 0; padding: 2px 4px 2px 12px; }
.session-row > menubutton.session-actions > button { min-width: 0; padding: 4px 2px; }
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
/* A session tab's close button: narrow, and tinted like the tab it closes. */
button.workspace-tab-close { min-width: 0; padding-left: 4px; padding-right: 6px; }
button.workspace-tab-close > image { opacity: 0.6; }
button.workspace-tab-close:hover > image { opacity: 1; }
.workspace-tab-agent.workspace-tab-close.active {
  background: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
  box-shadow: inset 0 -2px var(--accent-bg-color);
}
.workspace-tab-shell.workspace-tab-close.active {
  background: color-mix(in srgb, var(--success-color) 24%, transparent);
  box-shadow: inset 0 -2px var(--success-color);
}
/* A session tab while its name is edited in place. */
editablelabel.workspace-tab-rename {
  padding: 0 10px;
  border-radius: 6px;
  box-shadow: inset 0 0 0 2px var(--accent-bg-color);
}
.workspace-tab-agent.workspace-tab-close:hover {
  background: color-mix(in srgb, var(--accent-bg-color) 34%, transparent);
}
.workspace-tab-shell.workspace-tab-close:hover {
  background: color-mix(in srgb, var(--success-color) 34%, transparent);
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
/* The reader view of a Claude session: prose in the UI font, your prompts
   as tinted bubbles, tool work folded into quiet lines. */
.reader { background: var(--view-bg-color); }
.reader-column { padding: 24px 20px 32px 20px; }
.reader-prose { font-size: 1.07em; line-height: 1.4; }
.reader-prompt {
  padding: 10px 14px;
  border-radius: 14px;
  background: color-mix(in srgb, var(--accent-bg-color) 22%, transparent);
  border: 1px solid color-mix(in srgb, var(--accent-bg-color) 45%, transparent);
  font-size: 1.07em;
  line-height: 1.45;
}
.reader-command {
  font-family: monospace;
  padding: 3px 10px;
  border-radius: 999px;
  background: color-mix(in srgb, currentColor 8%, transparent);
}
.reader-code {
  font-family: monospace;
  font-size: 0.92em;
  line-height: 1.3;
  padding: 8px 10px;
  border-radius: 8px;
  background: color-mix(in srgb, currentColor 6%, transparent);
}
.reader-copy, .reader-run {
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  margin: 4px;
  border-radius: 6px;
  /* Opaque, as a long first line runs underneath. */
  background: color-mix(in srgb, currentColor 14%, var(--view-bg-color));
}
.reader-copy { opacity: 0; transition: opacity 120ms; }
/* The run button always shows, so the code and the copy button make room for it. */
.reader-run { color: var(--accent-color); }
.reader-runnable .reader-code { padding-right: 36px; }
.reader-runnable .reader-copy { margin-right: 32px; }
.reader-copy:hover, .reader-run:hover { background: color-mix(in srgb, currentColor 22%, var(--view-bg-color)); }
.reader-code-block:hover .reader-copy, .reader-copy:focus-visible { opacity: 1; }
.reader-quote {
  padding-left: 12px;
  border-left: 3px solid color-mix(in srgb, currentColor 25%, transparent);
  opacity: 0.85;
}
.reader-table { padding: 4px 2px; }
.reader-activity > box > title { opacity: 0.6; font-size: 0.92em; }
.reader-activity > box > title:hover { opacity: 0.9; }
.reader-steps { margin: 4px 0 0 18px; }
.reader-step > box > title { font-size: 0.92em; }
.reader-step-name { font-weight: bold; }
.reader-tool-body { margin: 4px 0 8px 18px; }
.reader-thinking { font-style: italic; opacity: 0.75; margin: 4px 0 8px 18px; }
.reader-notice { font-style: italic; opacity: 0.6; font-size: 0.92em; }
.reader-turn-end { font-size: 0.85em; opacity: 0.7; margin-bottom: 8px; }
.reader-to-bottom {
  /* Opaque, as the conversation runs underneath. */
  background: color-mix(in srgb, currentColor 12%, var(--view-bg-color));
  box-shadow: 0 1px 4px rgba(0, 0, 0, 0.3);
}
.reader-to-bottom:hover { background: color-mix(in srgb, currentColor 20%, var(--view-bg-color)); }
.reader-status { padding: 6px 20px; font-size: 0.92em; }
.reader-status.needs-you { background: color-mix(in srgb, var(--accent-bg-color) 14%, transparent); }
.reader-input-row { padding: 8px 20px 14px 20px; }
.reader-composer-frame {
  border-radius: 12px;
  background: var(--card-bg-color);
  border: 1px solid var(--border-color);
}
.reader-edit { opacity: 0; }
.reader-prompt-row:hover .reader-edit, .reader-edit:focus-visible { opacity: 0.8; }
.reader-edit-banner { padding: 6px 6px 0 12px; font-size: 0.92em; }
.reader-edit-banner label { opacity: 0.75; }
.suggested-replies.under-reader { background: var(--view-bg-color); }
.suggested-replies { padding: 4px 20px 6px 20px; }
.suggested-reply { padding: 2px 10px; min-height: 22px; border-radius: 99px; font-weight: normal; font-size: 0.92em; }
.reader-queue { padding: 8px 20px 0 20px; }
.reader-queue-title { font-size: 0.85em; opacity: 0.6; }
.reader-queued {
  padding: 6px 12px;
  border-radius: 12px;
  border: 1px dashed color-mix(in srgb, var(--accent-bg-color) 60%, transparent);
  opacity: 0.8;
}
.reader-attachments { padding: 10px 12px 0 12px; }
.reader-image { border-radius: 8px; outline: 1px solid var(--border-color); outline-offset: -1px; }
.reader-composer { background: transparent; font-size: 1.05em; }
"#;
