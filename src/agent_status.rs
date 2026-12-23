//! Derives an agent session's state from its visible terminal screen, combined with
//! explicit hook signals when the agent reports them.
//!
//! Ported from agent-manager's status engine (internal/status/status.go) and poller
//! (internal/ui/poller.go): https://github.com/YoanWai/agent-manager

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;

use crate::session::{SessionKind, SessionState};

/// What a hook or the screen says about the current turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Working,
    Waiting,
    Finished,
    Idle,
}

/// How long a working region must stay unchanged before the turn counts as ended.
/// Agents pause between tools, so one quiet poll is not enough.
const QUIET_END_GRACE: Duration = Duration::from_secs(1);
/// A spinner row that sits unchanged this long belongs to a turn that died.
const STUCK_END_GRACE: Duration = Duration::from_secs(15);
/// Caps how long a session may stay in its launch phase.
const STARTING_GRACE: Duration = Duration::from_secs(30);

struct Rule {
    signal: Signal,
    re: Regex,
}

pub struct ToolRules {
    /// The tool's input box; everything above its last match is the activity region.
    activity_cutoff: Option<Regex>,
    /// Without a cutoff, treat the whole screen as the activity region.
    whole_screen_region: bool,
    turn_end: Option<Regex>,
    chrome_line: Option<Regex>,
    /// A last line that ends the turn without a turn-end marker.
    interrupted_line: Option<Regex>,
    trailing_note: Option<Regex>,
    busy_line: Option<Regex>,
    limit_line: Option<Regex>,
    dialog_footer: Option<Regex>,
    /// The footer that says a newer CLI is installed and this one is out of date.
    update_notice: Option<Regex>,
    /// The footer that counts the shells and other work the agent left running.
    background_work: Option<Regex>,
    rules: Vec<Rule>,
}

/// Claude's footer once an update is installed. Older versions said "Restart to
/// update", newer ones "/restart to apply".
const CLAUDE_UPDATE_NOTICE: &str = r"✔ Update installed · (?:Restart to update|/restart to apply)";

/// How far above the screen's bottom a footer may sit: the update notice is drawn
/// just above the input box, which takes a few rows with the status line below it.
const FOOTER_ROWS: usize = 12;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("built-in status pattern is valid")
}

fn rule(signal: Signal, pattern: &str) -> Rule {
    Rule {
        signal,
        re: re(pattern),
    }
}

static CLAUDE: LazyLock<ToolRules> = LazyLock::new(|| ToolRules {
    activity_cutoff: Some(re(r"(?m)^❯")),
    whole_screen_region: false,
    turn_end: Some(re(r"^[✻✳✶✽✢·✦✧+*] \S+ for \d.*$")),
    chrome_line: Some(re(&format!(
        r"^\s*[─q]{{4,}}.*$|^[\s─q]*$|^\s*(?:{CLAUDE_UPDATE_NOTICE})\s*$|^\s*new task\? /clear to save .*$",
    ))),
    interrupted_line: Some(re("Interrupted ·")),
    trailing_note: Some(re("^※")),
    busy_line: Some(re(
        r"^[✻✳✶✽✢·✦✧+*] Waiting for \d+ background agents? to finish",
    )),
    limit_line: Some(re(r"(?m)You've hit your .+limit")),
    dialog_footer: Some(re(r"(?m)^\s*Enter to select\b")),
    update_notice: Some(re(CLAUDE_UPDATE_NOTICE)),
    // Not the turn's own "1 shell still running", which stays once the shell ended.
    background_work: Some(re(
        r"· \d+ (?:shells?|monitors?|background [a-z ]+?)(?: ·|,|\s*$)|· ↓ to manage",
    )),
    rules: vec![
        rule(Signal::Waiting, "Enter to confirm"),
        rule(Signal::Waiting, r"(?m)^[ \x{A0}]*❯[ \x{A0}]+\d+\."),
        rule(Signal::Working, r"(?m)^[✻✳✶✽✢·✦✧+*] \S+… \("),
        rule(Signal::Working, "esc to interrupt"),
    ],
});

static CODEX: LazyLock<ToolRules> = LazyLock::new(|| ToolRules {
    activity_cutoff: Some(re(r"(?m)^›")),
    whole_screen_region: false,
    turn_end: Some(re(r"(?m)^(?:─+ Worked for [\dhms. ]+─+|─+)$")),
    chrome_line: Some(re(r"^\s*─*\s*$")),
    interrupted_line: None,
    trailing_note: None,
    busy_line: None,
    limit_line: Some(re(r"(?m)You've hit your usage limit")),
    dialog_footer: None,
    update_notice: None,
    background_work: None,
    rules: vec![
        rule(Signal::Waiting, r"(?m)^\s*›\s+\d+\."),
        rule(Signal::Waiting, r"(?m)Press enter to (confirm|continue)\b"),
        rule(Signal::Waiting, r"(?m)enter to submit answer\b"),
        // The status row sits right above the input box; anchoring its full shape
        // keeps an answer that quotes "esc to interrupt" from looking active.
        rule(
            Signal::Working,
            r"(?m)^[ \t]*(?:• )?[^\n]*\([\dhms. ]+ [•·] esc to interrupt\)(?: · [^\n]*)?[ \t]*\n(?:[ \t]+└[^\n]*\n(?:[ \t]{4}[^\n]*\n)*)?[ \t\n]*\z",
        ),
    ],
});

static GEMINI: LazyLock<ToolRules> = LazyLock::new(|| ToolRules {
    // The composer: "> " normally, "! " in shell mode, "* " in yolo mode.
    activity_cutoff: Some(re(r"(?m)^\s*[>!*] ")),
    whole_screen_region: false,
    turn_end: None,
    // The "? for shortcuts" hint must not read as a question.
    chrome_line: Some(re(
        r"^\s*[╭╮╰╯│─▄▀█]*\s*$|^\s*\? for shortcuts\s*$|^\s*press tab twice for more\s*$|^\s*Press Ctrl\+O to show more lines.*$|(?i)^\s*(auto-accept edits |plan |yolo )?\S*tab\S* to (accept edits|manual|plan|auto-accept edits)\b.*$",
    )),
    interrupted_line: None,
    trailing_note: None,
    busy_line: None,
    limit_line: Some(re("Usage limit reached")),
    dialog_footer: None,
    update_notice: None,
    background_work: None,
    rules: vec![
        rule(Signal::Waiting, r"(?m)^[\s│]*●\s*\d+\."),
        rule(Signal::Waiting, "Waiting for user confirmation"),
        rule(Signal::Working, "esc to cancel"),
    ],
});

static ANTIGRAVITY: LazyLock<ToolRules> = LazyLock::new(|| ToolRules {
    rules: vec![
        rule(
            Signal::Waiting,
            r"(?m)^[ \t│]*(?:Trust this folder\?|Run this command\?)[ \t│]*$",
        ),
        rule(
            Signal::Working,
            r"(?im)^[ \t]*Press esc to interrupt generation\.?[ \t]*$",
        ),
    ],
    ..tool_defaults()
});

/// Tools without rules still get quiet detection over the whole screen.
static GENERIC: LazyLock<ToolRules> = LazyLock::new(tool_defaults);

fn tool_defaults() -> ToolRules {
    ToolRules {
        activity_cutoff: None,
        whole_screen_region: true,
        turn_end: None,
        chrome_line: None,
        interrupted_line: None,
        trailing_note: None,
        busy_line: None,
        limit_line: None,
        dialog_footer: None,
        update_notice: None,
        background_work: None,
        rules: Vec::new(),
    }
}

pub fn rules_for(kind: SessionKind) -> &'static ToolRules {
    match kind {
        SessionKind::Claude => &CLAUDE,
        SessionKind::Codex => &CODEX,
        SessionKind::Gemini => &GEMINI,
        SessionKind::Antigravity => &ANTIGRAVITY,
        SessionKind::Shell | SessionKind::Custom => &GENERIC,
    }
}

fn trim_row(line: &str) -> &str {
    line.trim_end_matches([' ', '\t'])
}

impl ToolRules {
    /// The screen's status, or None when no signal matched.
    pub fn classify(&self, screen: &str) -> Option<Signal> {
        // A usage limit blocks the turn on the user.
        if self.is_limit(screen) {
            return Some(Signal::Waiting);
        }
        if let Some(signal) = self.match_rules(&self.match_scope(screen)) {
            return Some(signal);
        }
        if self.is_busy(screen) {
            return Some(Signal::Working);
        }
        self.turn_state(screen)
    }

    /// The screen above the tool's input box.
    pub fn activity_region<'a>(&self, screen: &'a str) -> Option<&'a str> {
        let Some(cutoff) = &self.activity_cutoff else {
            return self.whole_screen_region.then_some(screen);
        };
        cutoff
            .find_iter(screen)
            .last()
            .map(|found| &screen[..found.start()])
    }

    /// Whether the input box is on screen, so that text sent to the agent does
    /// not land in a dialog. Tools whose box agtk does not know pass.
    pub fn shows_input(&self, screen: &str) -> bool {
        self.activity_cutoff
            .as_ref()
            .is_none_or(|cutoff| cutoff.is_match(screen))
    }

    /// Whether the agent says a newer version is installed than the one running.
    pub fn update_pending(&self, screen: &str) -> bool {
        footer_shows(self.update_notice.as_ref(), screen)
    }

    /// Whether the agent left a shell or other work running, which goes on
    /// between turns and stops with the agent.
    pub fn has_background_work(&self, screen: &str) -> bool {
        footer_shows(self.background_work.as_ref(), screen)
    }

    /// Whether the input box shows text. A suggested prompt counts: on screen it
    /// reads the same as a draft.
    pub fn composer_has_text(&self, screen: &str) -> bool {
        let Some(cutoff) = &self.activity_cutoff else {
            return false;
        };
        cutoff.find_iter(screen).last().is_some_and(|found| {
            let row = screen[found.end()..].lines().next().unwrap_or_default();
            !row.trim().is_empty()
        })
    }

    fn match_rules(&self, scope: &str) -> Option<Signal> {
        for (index, rule) in self.rules.iter().enumerate() {
            if !rule.re.is_match(scope) {
                continue;
            }
            // A later waiting rule wins over working, so rule order cannot mask a prompt.
            if rule.signal == Signal::Working
                && self.rules[index + 1..]
                    .iter()
                    .any(|later| later.signal == Signal::Waiting && later.re.is_match(scope))
            {
                return Some(Signal::Waiting);
            }
            return Some(rule.signal);
        }
        None
    }

    /// Whether the current turn shows a spinner, as opposed to a line about work
    /// that goes on in the background.
    fn spins(&self, screen: &str) -> bool {
        self.match_rules(&self.match_scope(screen)) == Some(Signal::Working)
    }

    fn is_limit(&self, screen: &str) -> bool {
        let Some(limit) = &self.limit_line else {
            return false;
        };
        let Some(region) = self.activity_region(screen) else {
            return limit.is_match(screen);
        };
        let lines = region.split('\n').collect::<Vec<_>>();
        for index in (0..lines.len()).rev() {
            if !limit.is_match(trim_row(lines[index])) {
                continue;
            }
            let mut end = index + 1;
            while end < lines.len() {
                let line = lines[end];
                if line.trim().is_empty() || !(line.starts_with(' ') || line.starts_with('\t')) {
                    break;
                }
                end += 1;
            }
            return self.settled_below(&lines[end..], true);
        }
        false
    }

    /// Background agents outlive the turn that started them and are still work on
    /// it. A shell left running is not: it may be a server that never ends.
    fn is_busy(&self, screen: &str) -> bool {
        let Some(busy) = &self.busy_line else {
            return false;
        };
        let Some(region) = self.activity_region(screen) else {
            return false;
        };
        let lines = region.split('\n').collect::<Vec<_>>();
        for index in (0..lines.len()).rev() {
            if busy.is_match(trim_row(lines[index])) {
                return self
                    .last_turn_end_index(&lines)
                    .is_none_or(|end| end <= index);
            }
        }
        false
    }

    /// Limits rule matching to the current turn, so older turns that quote
    /// spinner or dialog text cannot read as live signals.
    fn match_scope(&self, screen: &str) -> String {
        if self.turn_end.is_none() {
            return screen.to_owned();
        }
        let Some(region) = self.activity_region(screen) else {
            return screen.to_owned();
        };
        let cutoff_tail = &screen[region.len()..];
        let has_waiting_footer = self.has_waiting_footer(cutoff_tail);
        let lines = region.split('\n').collect::<Vec<_>>();
        if let Some(last_end) = self.last_turn_end_index(&lines) {
            let scope = self.without_input_rows(&lines[last_end + 1..]);
            return if has_waiting_footer {
                scope + cutoff_tail
            } else {
                scope
            };
        }
        if has_waiting_footer {
            return screen.to_owned();
        }
        self.without_input_rows(&lines)
    }

    /// Drops prompts the user already sent, which the tool replays behind its
    /// input marker and could otherwise look like a dialog option.
    fn without_input_rows(&self, lines: &[&str]) -> String {
        let mut kept = Vec::with_capacity(lines.len());
        let mut sent = false;
        for line in lines {
            if self.input_row(line) {
                sent = true;
                continue;
            }
            if sent && wraps_above(line) {
                continue;
            }
            sent = false;
            kept.push(*line);
        }
        kept.join("\n")
    }

    fn has_waiting_footer(&self, cutoff_tail: &str) -> bool {
        let Some(line_end) = cutoff_tail.find('\n') else {
            return false;
        };
        let footer = &cutoff_tail[line_end + 1..];
        if self
            .dialog_footer
            .as_ref()
            .is_some_and(|dialog| dialog.is_match(footer))
        {
            return true;
        }
        self.rules
            .iter()
            .any(|rule| rule.signal == Signal::Waiting && rule.re.is_match(footer))
    }

    fn last_turn_end_index(&self, lines: &[&str]) -> Option<usize> {
        let turn_end = self.turn_end.as_ref()?;
        (0..lines.len())
            .rev()
            .find(|&index| turn_end.is_match(trim_row(lines[index])))
    }

    fn input_row(&self, row: &str) -> bool {
        self.activity_cutoff
            .as_ref()
            .and_then(|cutoff| cutoff.find(row))
            .is_some_and(|found| found.start() == 0 && !found.is_empty())
    }

    /// Reads the newest turn: finished when it was interrupted, or when only chrome
    /// sits below the last turn-end marker.
    fn turn_state(&self, screen: &str) -> Option<Signal> {
        self.turn_end.as_ref()?;
        let region = self.activity_region(screen)?;
        let lines = region.split('\n').collect::<Vec<_>>();
        let last = last_content_line(&lines, self.chrome_line.as_ref())?;
        if self
            .interrupted_line
            .as_ref()
            .is_some_and(|interrupted| interrupted.is_match(last))
        {
            return Some(Signal::Finished);
        }
        let last_end = self.last_turn_end_index(&lines)?;
        self.settled_below(&lines[last_end + 1..], false)
            .then_some(Signal::Finished)
    }

    /// The line that ended the newest turn, while nothing has come after it. An
    /// interrupted turn has none.
    fn resting_turn_end<'a>(&self, screen: &'a str) -> Option<&'a str> {
        let lines = self
            .activity_region(screen)?
            .split('\n')
            .collect::<Vec<_>>();
        let last_end = self.last_turn_end_index(&lines)?;
        self.settled_below(&lines[last_end + 1..], false)
            .then(|| trim_row(lines[last_end]))
    }

    /// Whether only blanks, chrome and trailing notes follow a marker.
    fn settled_below(&self, after: &[&str], mut skip_turn_end: bool) -> bool {
        let mut in_note = false;
        for line in after {
            let trimmed = trim_row(line);
            if trimmed.trim().is_empty() {
                continue;
            }
            if self
                .chrome_line
                .as_ref()
                .is_some_and(|chrome| chrome.is_match(trimmed))
            {
                continue;
            }
            if skip_turn_end
                && self
                    .turn_end
                    .as_ref()
                    .is_some_and(|turn_end| turn_end.is_match(trimmed))
            {
                skip_turn_end = false;
                continue;
            }
            if self
                .trailing_note
                .as_ref()
                .is_some_and(|note| note.is_match(trimmed.trim_start_matches([' ', '\t'])))
            {
                in_note = true;
                continue;
            }
            if in_note {
                continue;
            }
            return false;
        }
        true
    }
}

/// Whether `pattern` is on one of the screen's last rows.
fn footer_shows(pattern: Option<&Regex>, screen: &str) -> bool {
    let Some(pattern) = pattern else {
        return false;
    };
    let lines = screen.trim_end().lines().collect::<Vec<_>>();
    lines[lines.len().saturating_sub(FOOTER_ROWS)..]
        .iter()
        .any(|line| pattern.is_match(line))
}

/// Tools indent what wraps and leave blank rows between blocks empty.
fn wraps_above(row: &str) -> bool {
    let body = row.trim_start();
    body.is_empty() || body.len() < row.len()
}

fn last_content_line<'a>(lines: &[&'a str], chrome: Option<&Regex>) -> Option<&'a str> {
    lines.iter().rev().copied().find(|line| {
        !line.trim().is_empty() && !chrome.is_some_and(|chrome| chrome.is_match(trim_row(line)))
    })
}

fn hash_text(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// A turn is running or resting unacknowledged; only then can a quiet screen end it.
fn in_flight(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Busy | SessionState::Ready | SessionState::Waiting
    )
}

/// Maps a signal onto session state. A finished turn the user already viewed
/// stays idle, and an unviewed one stays ready until it is viewed.
pub fn resolve(current: SessionState, signal: Signal) -> SessionState {
    match signal {
        Signal::Working => SessionState::Busy,
        Signal::Waiting => SessionState::Waiting,
        Signal::Finished if current == SessionState::Idle => SessionState::Idle,
        Signal::Finished => SessionState::Ready,
        Signal::Idle if current == SessionState::Ready => SessionState::Ready,
        Signal::Idle => SessionState::Idle,
    }
}

/// Hooks cannot see everything, so the screen may override them: a dialog or
/// error after Stop, or a turn that ended without Stop (Esc, background agents).
pub fn apply_hook(rules: &ToolRules, screen: &str, hook: Signal) -> Signal {
    let screen_signal = rules.classify(screen);
    match (hook, screen_signal) {
        (Signal::Finished, Some(signal @ (Signal::Waiting | Signal::Working))) => signal,
        (Signal::Working, Some(signal @ (Signal::Waiting | Signal::Finished))) => signal,
        _ => hook,
    }
}

#[derive(Debug, Clone, Copy)]
struct QuietTimer {
    since: Instant,
    stuck: bool,
    screen_hash: u64,
    /// It ran out. A dead spinner stays on screen, so its timer is kept: only
    /// the spinner moving is work again, not what changes around it.
    ended: bool,
}

/// The end of the turn before, which a prompt just sent leaves on screen until
/// the agent draws again.
#[derive(Debug, Clone)]
struct OldTurnEnd {
    line: String,
    since: Instant,
}

/// How long an agent can take to draw a turn it started. One with a long
/// conversation takes seconds.
const TURN_DRAW_GRACE: Duration = Duration::from_secs(30);
/// How long after agtk connects a session's saved state can be out of date: an
/// agent at work shows it by then with a hook or a spinner.
const CONNECT_GRACE: Duration = Duration::from_secs(30);

/// Per-session memory between polls.
#[derive(Debug, Clone)]
pub struct ScreenTracker {
    started: Instant,
    booted: bool,
    region_hash: Option<u64>,
    quiet: Option<QuietTimer>,
    old_end: Option<OldTurnEnd>,
}

impl ScreenTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            booted: false,
            region_hash: None,
            quiet: None,
            old_end: None,
        }
    }

    /// A prompt was sent. The end of the last turn that still shows says nothing
    /// about the one that starts now.
    pub fn start_turn(&mut self, rules: &ToolRules, screen: &str, now: Instant) {
        self.old_end = rules.resting_turn_end(screen).map(|line| OldTurnEnd {
            line: line.to_owned(),
            since: now,
        });
    }

    /// Whether the session's state is known, and not only what was saved before
    /// agtk connected to it. `hook` is what the agent reported since.
    pub fn is_settled(&self, hook: Option<Signal>, now: Instant) -> bool {
        hook.is_some() || now.duration_since(self.started) >= CONNECT_GRACE
    }

    /// Whether the screen still shows the turn before the one that started.
    fn shows_old_turn(&mut self, rules: &ToolRules, screen: &str, now: Instant) -> bool {
        let is_old = self.old_end.as_ref().is_some_and(|old| {
            now.duration_since(old.since) < TURN_DRAW_GRACE
                && rules.resting_turn_end(screen) == Some(old.line.as_str())
        });
        if !is_old {
            self.old_end = None;
        }
        is_old
    }

    /// The session's next state, or None while the agent is still starting.
    pub fn derive(
        &mut self,
        rules: &ToolRules,
        screen: &str,
        current: SessionState,
        hook: Option<Signal>,
        now: Instant,
    ) -> Option<SessionState> {
        if let Some(hook) = hook {
            self.booted = true;
            if hook == Signal::Working && self.shows_old_turn(rules, screen, now) {
                return Some(SessionState::Busy);
            }
            return Some(resolve(current, apply_hook(rules, screen, hook)));
        }
        let region = rules.activity_region(screen);
        let region_hash = region.map(hash_text);
        if !self.booted {
            // Startup painting is not a turn. Wait for the input box, or any output
            // for tools without one, and take that screen as the baseline.
            let painted = region
                .is_some_and(|region| rules.activity_cutoff.is_some() || !region.trim().is_empty());
            if painted || now.duration_since(self.started) >= STARTING_GRACE {
                self.booted = true;
                self.region_hash = region_hash;
            }
            return None;
        }

        let classified = rules.classify(screen);
        let matched = classified.is_some();
        let mut signal = classified.unwrap_or(Signal::Idle);
        // Work in the background shows as a line that stands still, so only a
        // spinner can tell that its turn died.
        let stuck = classified == Some(Signal::Working) && rules.spins(screen);
        let previous = self.region_hash;
        self.region_hash = region_hash;
        match region_hash {
            Some(hash) if !matched || stuck => match previous {
                Some(previous) if previous != hash => {
                    // Agents repaint between turns: on a resize, a focus change, a scroll
                    // or a notice. A new turn shows as a prompt, a hook or a spinner.
                    let between_turns = matches!(current, SessionState::Idle | SessionState::Ready);
                    if !matched && !between_turns {
                        signal = Signal::Working;
                    }
                    self.quiet = None;
                }
                Some(_) if stuck || in_flight(current) => {
                    if !stuck && current != SessionState::Busy {
                        // Already resting: the turn is over, so end it without delay.
                        signal = Signal::Finished;
                    } else {
                        let (grace, screen_hash) = if stuck {
                            (STUCK_END_GRACE, hash_text(screen))
                        } else {
                            (QUIET_END_GRACE, 0)
                        };
                        let mut timer = match self.quiet {
                            Some(timer)
                                if timer.stuck == stuck
                                    && (timer.ended || timer.screen_hash == screen_hash) =>
                            {
                                timer
                            }
                            _ => QuietTimer {
                                since: now,
                                stuck,
                                screen_hash,
                                ended: false,
                            },
                        };
                        timer.ended |= now.duration_since(timer.since) >= grace;
                        signal = if timer.ended {
                            Signal::Finished
                        } else {
                            Signal::Working
                        };
                        self.quiet = (stuck || !timer.ended).then_some(timer);
                    }
                }
                Some(_) => {}
                None if in_flight(current) && !stuck => return Some(current),
                None => {}
            },
            _ => self.quiet = None,
        }
        Some(resolve(current, signal))
    }
}
