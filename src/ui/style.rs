use crate::appearance::{ChromePalette, DEFAULT_UI_FONT_SIZE};

#[derive(Clone)]
pub(super) struct ChromeStyle {
    provider: gtk::CssProvider,
}

impl ChromeStyle {
    /// libadwaita owns the chrome; this adds UI scaling, the theme's colors and
    /// the session-state hints.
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
        style.apply(DEFAULT_UI_FONT_SIZE, DEFAULT_UI_FONT_SIZE, None);
        style
    }

    /// Ctrl+plus and Ctrl+minus scale the system font rather than replacing it.
    /// The reader view and the ask panel scale it too, by the reader's size: a rem is
    /// the system font's.
    pub(super) fn apply(&self, font_size: u8, reader_size: u8, palette: Option<ChromePalette>) {
        let percent = u32::from(font_size) * 100 / u32::from(DEFAULT_UI_FONT_SIZE);
        let reader = f64::from(reader_size) / f64::from(DEFAULT_UI_FONT_SIZE);
        let icon = 16 * percent / 100;
        let colors = palette
            .map(|palette| palette_css(&palette))
            .unwrap_or_default();
        self.provider.load_from_string(&format!(
            "window {{ font-size: {percent}%; }}\n.reader, .ask-panel {{ font-size: {reader:.3}rem; }}\n.provider-icon {{ -gtk-icon-size: {icon}px; }}\n{colors}{CHROME_CSS}"
        ));
    }
}

/// Gives libadwaita's color variables the theme's colors. Its standalone
/// accent, destructive and success colors derive from these.
/// https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/css-variables.html
fn palette_css(palette: &ChromePalette) -> String {
    let ChromePalette {
        background,
        panel,
        text,
        accent,
        danger,
        ready,
    } = *palette;
    let backdrop = format!("color-mix(in srgb, {panel} 50%, {background})");
    let on_accent = text_on(accent);
    let on_danger = text_on(danger);
    let on_ready = text_on(ready);
    format!(
        ":root {{
  --window-bg-color: {background};
  --window-fg-color: {text};
  --view-bg-color: {background};
  --view-fg-color: {text};
  --headerbar-bg-color: {panel};
  --headerbar-fg-color: {text};
  --headerbar-border-color: {text};
  --headerbar-backdrop-color: {background};
  --sidebar-bg-color: {panel};
  --sidebar-fg-color: {text};
  --sidebar-backdrop-color: {backdrop};
  --secondary-sidebar-bg-color: {panel};
  --secondary-sidebar-fg-color: {text};
  --secondary-sidebar-backdrop-color: {backdrop};
  --dialog-bg-color: {panel};
  --dialog-fg-color: {text};
  --popover-bg-color: {panel};
  --popover-fg-color: {text};
  --card-fg-color: {text};
  --thumbnail-fg-color: {text};
  --accent-bg-color: {accent};
  --accent-fg-color: {on_accent};
  --destructive-bg-color: {danger};
  --destructive-fg-color: {on_danger};
  --error-bg-color: {danger};
  --error-fg-color: {on_danger};
  --success-bg-color: {ready};
  --success-fg-color: {on_ready};
}}
"
    )
}

/// Black or white text, whichever reads better on a `#rrggbb` color.
fn text_on(color: &str) -> &'static str {
    let channel = |at: usize| {
        let value = color
            .get(at..at + 2)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .map_or(0.0, |value| f64::from(value) / 255.0);
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    // WCAG relative luminance; black wins once its contrast beats white's.
    let luminance = 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
    if (luminance + 0.05) / 0.05 > 1.05 / (luminance + 0.05) {
        "rgb(0 0 6 / 80%)"
    } else {
        "white"
    }
}

const CHROME_CSS: &str = r#"
.usage-status-bar {
  border-top: 1px solid var(--border-color);
  background: var(--headerbar-bg-color);
  font-size: 0.85em;
  padding: 0 6px;
}
/* The buttons fill the bar to the window's bottom edge, square, so a pointer
   pushed all the way down is on one. */
.usage-status-bar menubutton > button, .usage-status-bar button.toggle,
.usage-status-bar #share-clipboard {
  min-height: 28px;
  padding: 0 6px;
  border-radius: 0;
  font-variant-numeric: tabular-nums;
}
.usage-status-bar #reader-toggle { min-width: 60px; }
.usage-status-bar #share-clipboard { min-width: 36px; }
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
   enough left padding for its approved or merged mark. */
.session-row > button.session-pr { min-width: 0; min-height: 18px; padding: 2px 11px 2px 13px; }
/* The color says whose PR it is: yours is blue, in every theme and whatever the desktop's
   accent, and someone else's is gray. Green, amber and red are for what a session does. */
button.pr-own {
  --accent-bg-color: #1c71d8;
  --accent-fg-color: white;
  --accent-color: oklab(from #1c71d8 var(--standalone-color-oklab));
}
button.pr-of-others {
  --accent-bg-color: color-mix(in srgb, var(--window-fg-color) 16%, transparent);
  --accent-fg-color: var(--window-fg-color);
  --accent-color: color-mix(in srgb, var(--window-fg-color) 75%, transparent);
}
button.pr-own .attention-dot, button.pr-of-others .attention-dot { background: var(--accent-color); }
/* A PR that is out for review stands out; a draft or a merged one is plain text. */
button.pr-in-review { background: var(--accent-bg-color); color: var(--accent-fg-color); }
button.pr-in-review:hover { background: color-mix(in srgb, var(--accent-bg-color) 85%, var(--accent-fg-color)); }
button.pr-in-review:active { background: color-mix(in srgb, var(--accent-bg-color) 70%, var(--accent-fg-color)); }
button.pr-in-review .pr-approved { color: inherit; }
button.pr-in-review .attention-dot { background: currentColor; }
.session-row > menubutton.session-actions > button { min-width: 0; padding: 4px 2px; }
/* The close button keeps its room on every row, so nothing shifts, but only shows on the
   hovered or selected row. */
.session-row > button.session-close {
  min-width: 0;
  padding: 4px 2px;
  opacity: 0;
  transition: opacity 120ms;
}
.session-list row:hover .session-row > button.session-close,
.session-list row:selected .session-row > button.session-close,
.session-list row .session-row > button.session-close:focus-visible { opacity: 0.6; }
.session-list row .session-row > button.session-close:hover { opacity: 1; }
/* Parking sits next to closing and shows the same way. */
.session-row > button.session-park {
  min-width: 0;
  padding: 4px 2px;
  opacity: 0;
  transition: opacity 120ms;
}
.session-list row:hover .session-row > button.session-park,
.session-list row:selected .session-row > button.session-park,
.session-list row .session-row > button.session-park:focus-visible { opacity: 0.6; }
.session-list row .session-row > button.session-park:hover { opacity: 1; }
.session-list row.session-parked .session-title { opacity: 0.7; }
/* The view switch and the Start menu above the session list. */
.queue-bar { padding: 0 8px 6px 8px; }
/* The fold arrow lines up with the session icons, the count with the menus. */
.session-list row.queue-group > button { padding: 4px 6px 4px 0; }
/* Where a dragged session will land. */
.session-list row.drop-above { box-shadow: inset 0 3px var(--accent-bg-color); }
.session-list row.drop-below { box-shadow: inset 0 -3px var(--accent-bg-color); }
.navigation-sidebar row.drop-into {
  background: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
}
/* Project rows carry several icon buttons; keep them close so the name keeps its room.
   They are as narrow as the session row's, so the menu buttons line up. */
.project-actions > button:not(.project-name),
.project-actions > menubutton > button {
  min-width: 0;
  padding-left: 2px;
  padding-right: 2px;
}
/* With a board, the arrow and the name are two buttons that read as one. */
.project-actions > button.project-fold { min-width: 0; padding: 4px 2px; }
.navigation-sidebar row.board-open {
  background: color-mix(in srgb, var(--accent-bg-color) 35%, transparent);
  box-shadow: inset 4px 0 var(--accent-bg-color);
}
/* The board. The color says whose move a card is: green yours, blue free to start,
   amber at work, gray waiting. */
.board-yours { --board-color: var(--success-color); }
.board-can-start { --board-color: var(--accent-color); }
.board-working { --board-color: var(--warning-color); }
.board-waiting { --board-color: color-mix(in srgb, currentColor 65%, transparent); }
.board-system {
  padding: 2px 10px;
  border-radius: 12px;
  background: color-mix(in srgb, currentColor 10%, transparent);
  font-size: 0.85em;
}
.board-dot { min-width: 9px; min-height: 9px; border-radius: 50%; background: var(--board-color); }
button.board-filter { border-radius: 16px; padding: 2px 12px; font-weight: normal; }
.board-column {
  padding: 8px;
  border-radius: 10px;
  background: color-mix(in srgb, currentColor 5%, transparent);
}
/* As high with buttons as without, so the cards of all columns start level. */
.board-heading { min-height: 28px; }
.board-heading > button { min-width: 24px; min-height: 24px; padding: 2px; }
.board-column.board-folded { padding: 0; }
.board-folded > button { padding: 12px 8px; border-radius: 10px; }
button.board-card {
  padding: 8px 10px;
  font-weight: normal;
  background: color-mix(in srgb, currentColor 8%, transparent);
}
button.board-card:hover { background: color-mix(in srgb, currentColor 13%, transparent); }
button.board-card.board-yours, button.board-card.board-can-start, button.board-card.board-working {
  background: color-mix(in srgb, var(--board-color) 14%, transparent);
}
button.board-card.board-yours:hover, button.board-card.board-can-start:hover,
button.board-card.board-working:hover {
  background: color-mix(in srgb, var(--board-color) 22%, transparent);
}
button.board-card.board-linked { box-shadow: inset 0 0 0 2px currentColor; }
button.board-card.board-dimmed, button.board-pr.board-dimmed { opacity: 0.5; }
/* The padding of a card, for what lies over it. */
.board-pr-place { padding: 8px 10px; }
button.board-pr { min-width: 0; min-height: 18px; padding: 1px 8px; }
/* Plain text without a fill, so it starts where the text of the card does. */
button.board-pr:not(.pr-in-review) { padding-left: 0; padding-right: 0; }
/* Shows on the card under the pointer, as on a row of the session list. */
button.board-close {
  min-width: 20px;
  min-height: 20px;
  padding: 2px;
  margin: 5px;
  opacity: 0;
  transition: opacity 120ms;
}
.board-session:hover > button.board-close, button.board-close:focus-visible { opacity: 0.6; }
.board-session > button.board-close:hover { opacity: 1; }
.board-move { color: var(--board-color); }
.board-question {
  --board-color: var(--success-color);
  padding: 8px 12px;
  border-radius: 8px;
  background: color-mix(in srgb, var(--board-color) 14%, transparent);
}
.board-question.board-can-start { --board-color: var(--accent-color); }
.board-question.board-working { --board-color: var(--warning-color); }
.board-question.board-waiting { --board-color: color-mix(in srgb, currentColor 65%, transparent); }
button.board-link { padding: 4px 6px; font-weight: normal; }
/* What an agent asks, where the user types. Green says it is the user's turn, as on the board. */
.ask-panel {
  padding: 6px 8px;
  border-top: 1px solid var(--border-color);
  background: color-mix(in srgb, var(--success-color) 12%, transparent);
}
/* In the place of the message box, or right above it. */
.reader .ask-panel {
  margin: 8px 20px 14px 20px;
  border: 1px solid color-mix(in srgb, var(--success-color) 35%, transparent);
  border-radius: 12px;
}
.reader .ask-panel.folded { margin-bottom: 0; }
/* Over the padding, up to the edges. */
.ask-handle { margin: -6px -8px 0 -8px; min-height: 12px; }
.ask-grip {
  min-width: 36px;
  min-height: 4px;
  border-radius: 99px;
  background: color-mix(in srgb, currentColor 22%, transparent);
}
.ask-handle:hover > .ask-grip { background: color-mix(in srgb, currentColor 45%, transparent); }
/* As large as the reader's prose. */
.ask-title, .ask-context { font-size: 1.07em; line-height: 1.4; }
.ask-context { padding: 2px 12px 8px 40px; }
.ask-part { color: var(--success-color); }
.ask-answer { padding: 6px 12px 6px 40px; }
button.ask-suggested { padding: 4px 14px; }
/* A comment as it will be on the pull request. */
.review-comment { padding: 8px 12px; border-radius: 8px; background: var(--view-bg-color); }
.review-kind { padding: 1px 8px; border-radius: 99px; background: color-mix(in srgb, currentColor 12%, transparent); }
.review-kind.blocking { color: var(--error-color); }
button.review-approved { padding: 4px 8px; font-weight: normal; }
button.ask-link { padding: 2px 10px; font-weight: normal; background: color-mix(in srgb, currentColor 8%, transparent); }
.session-list row.ask-row .session-title { font-weight: normal; }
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
.session-state.state-ready, .session-state.state-done { color: var(--success-color); }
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
  margin-left: -11px;
  color: var(--success-color);
}
/* As far left as it is wide, and up to the middle of the capitals. */
.pr-merged-mark { margin-left: -12px; margin-bottom: 1px; }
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
.reader-nav { margin: 0 16px 12px 0; }
.reader-nav-button {
  /* Opaque, as the conversation runs underneath. */
  background: color-mix(in srgb, currentColor 12%, var(--view-bg-color));
  box-shadow: 0 1px 4px rgba(0, 0, 0, 0.3);
}
.reader-nav-button:hover { background: color-mix(in srgb, currentColor 20%, var(--view-bg-color)); }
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
/* Inside the clamp, as in the reader, so that both line up. */
.suggested-replies > box { padding: 4px 20px 6px 20px; }
/* Under a session whose agent reported its work done. */
.done-mark { color: var(--success-color); font-weight: bold; font-size: 0.92em; }
.done-mark.done-guess { color: inherit; opacity: 0.65; }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::{ThemeKey, theme};

    #[test]
    fn text_on_a_color_is_whichever_of_black_and_white_reads_better() {
        assert_eq!(text_on("#ffcc66"), "rgb(0 0 6 / 80%)");
        assert_eq!(text_on("#b58900"), "rgb(0 0 6 / 80%)");
        assert_eq!(text_on("#0366d6"), "white");
        assert_eq!(text_on("#dc322f"), "white");
    }

    #[test]
    fn every_themed_palette_sets_the_window_and_accent_colors() {
        for key in ThemeKey::ALL {
            let Some(palette) = theme(key).chrome else {
                continue;
            };
            let css = palette_css(&palette);
            assert!(css.contains(&format!("--window-bg-color: {};", palette.background)));
            assert!(css.contains(&format!("--accent-bg-color: {};", palette.accent)));
        }
    }
}
