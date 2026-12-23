use std::time::{Duration, Instant};

use agtk::agent_status::{ScreenTracker, Signal, apply_hook, resolve, rules_for};
use agtk::control::{SessionKind, SessionState};

// Screens below are real captures from agent-manager's status tests
// (internal/status/status_test.go), which these rules are ported from.

fn assert_classified(kind: SessionKind, cases: &[(&str, &str, Option<Signal>)]) {
    let rules = rules_for(kind);
    for (name, screen, expected) in cases {
        assert_eq!(rules.classify(screen), *expected, "{name}");
    }
}

#[test]
fn claude_screens_classify_like_agent_manager() {
    use Signal::*;
    assert_classified(
        SessionKind::Claude,
        &[
            (
                "active turn",
                "✳ Drizzling… (6s · thinking with medium effort)\n❯ ",
                Some(Working),
            ),
            (
                "long turn",
                "✶ Cooking… (2m14s · esc to interrupt)\n❯ ",
                Some(Working),
            ),
            (
                "done at prompt",
                "✻ Cogitated for 13s\n────\n❯ \n────\n  ⏵⏵ bypass permissions on",
                Some(Finished),
            ),
            (
                "done, blank before separator",
                "✻ Cooked for 10s\n\n────\n❯ \n────\n  ▎ ○ Haiku 4.5",
                Some(Finished),
            ),
            (
                "trust dialog",
                " ❯ 1. Yes, I trust this folder\n   2. No, exit\n Enter to confirm · Esc to cancel",
                Some(Waiting),
            ),
            (
                "permission ask",
                "Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently",
                Some(Waiting),
            ),
            (
                "mixed approval",
                "✶ Cooking… (2m 14s · esc to interrupt)\nDo you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again\n   3. No, and tell Claude what to do differently",
                Some(Waiting),
            ),
            (
                "numbered draft is not a dialog",
                "✳ Drizzling… (6s · esc to interrupt)\n❯ 1. refactor the parser",
                Some(Working),
            ),
            (
                "plain-text question",
                "⏺ What color now, what color want?\n✻ Crunched for 9s\n────\n❯ \n────\n  ▎ ✧ /plan  enter plan mode",
                Some(Finished),
            ),
            (
                "question, recap and a local command",
                "  Can I fast-forward main with all four commits? I won't push.\n\n✻ Cooked for 12m 48s · done 1:56 PM\n\n※ recap: We're fixing the bugs. Next, I need your OK to fast-forward\n  local main. (disable recaps in /config)\n\n❯ /remote-control\n\n  /remote-control is active · Continue here, on your phone, or at\n  https://claude.ai/code/session_x\n\n────\n❯\n────\n\n  ⏵⏵ auto mode on (shift+tab to cycle)",
                Some(Finished),
            ),
            (
                "old question, newer turn",
                "⏺ What color now?\n✻ Crunched for 9s\n  DONE\n✻ Worked for 10s\n────\n❯ \n────",
                Some(Finished),
            ),
            (
                "interrupted turn",
                "  221\n⎿  Interrupted · What should Claude do instead?\n────\n❯ \n────\n  ⏵⏵ bypass permissions on",
                Some(Finished),
            ),
            (
                "background agents",
                "⏺ Security agent done. 2 left (logic, backend/API).\n✻ Waiting for 2 background agents to finish\n────\n❯ \n────\n  ⏵⏵ bypass permissions on",
                Some(Working),
            ),
            (
                "background agents superseded",
                "✻ Waiting for 2 background agents to finish\n⏺ all agents reported\n✻ Worked for 5s\n────\n❯ \n────",
                Some(Finished),
            ),
            (
                "background shell",
                "⏺ ok\n✻ Worked for 3s · 1 shell still running\n────\n❯ \n────\n  ⏵⏵ bypass permissions on · 1 shell",
                Some(Finished),
            ),
            (
                "usage limit",
                "  ⎿  You've hit your weekly limit · resets 1am (Asia/Jerusalem)\n     /usage-credits to finish what you’re working on.\n\n✻ Churned for 2h 0m 54s\n────\n❯ \n────",
                Some(Waiting),
            ),
            (
                "old limit, newer turn",
                "  ⎿  You've hit your weekly limit · resets 1am (Asia/Jerusalem)\n✻ Churned for 2h 0m 54s\n  All done now.\n✻ Worked for 5s\n────\n❯ \n────",
                Some(Finished),
            ),
            (
                "streaming without spinner",
                "  183\n  184\n────\n❯ \n────\n  ▎ ● Fable 5 ✦ medium",
                None,
            ),
            (
                "fresh start with draft",
                "Try \"fix the build\"\n❯ count from 1 to 300",
                None,
            ),
            (
                "question dialog",
                "✻ Churned for 38s\n\n❯ use the AskUserQuestion tool to ask me tabs vs spaces\n\n⏺ Tabs or spaces for indentation?\n────\n ☐ Indent\n\nTabs or spaces for indentation?\n\n❯ 1. Spaces\n     Fixed-width indent. Renders identical everywhere.\n  2. Tabs\n     One tab per level.\n  3. Type something.\n────\n  4. Chat about this\n\nEnter to select · ↑/↓ to navigate · Esc to cancel\n",
                Some(Waiting),
            ),
            (
                "sent numbered message is not a dialog",
                "⏺ Say go on 1 and 2 and I will build the project.\n✻ Brewed for 6m 49s · 9 messages hidden (/focus to show)\n\n❯ 1. I think we should make a space for marketing & sales right? 2. lets\n  create a local git? the other pane showed:\n\n   ❯ 1. Yes\n     2. No\n   Enter to confirm · Esc to cancel\n\n⏺ User message cut off mid-sentence; awaiting clarification\n  ⎿  $ source ~/.profile 2>/dev/null\n\n· Razzle-dazzling… (12m 25s · ↓ 30.1k tokens)\n\n────\n❯ \n────\n  ⏵⏵ auto mode on (shift+tab to cycle)",
                Some(Working),
            ),
        ],
    );
}

#[test]
fn codex_screens_classify_like_agent_manager() {
    use Signal::*;
    assert_classified(
        SessionKind::Codex,
        &[
            (
                "idle at prompt",
                "› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                None,
            ),
            (
                "active turn",
                "• Working (0s • esc to interrupt)\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Working),
            ),
            (
                "animations disabled",
                "Working (12s • esc to interrupt)\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Working),
            ),
            (
                "reconnecting with details",
                "• Reconnecting... 3/5 (1m 04s • esc to interrupt)\n  └ Stream disconnected before completion\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Working),
            ),
            (
                "numbered draft is not a dialog",
                "• Working (0s • esc to interrupt)\n\n› 1. keep this as ordinary input\n  gpt-5.6-terra medium · /home/dev",
                Some(Working),
            ),
            (
                "finished turn",
                "• Ran echo preparing\n  └ preparing\n\n────────────────────────────────\n\n• Final response.\n\n─ Worked for 2m 05s ─────────────\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Finished),
            ),
            (
                "finished on a question",
                "• Which file should I edit, A or B?\n\n─ Worked for 3s ─────────────────\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Finished),
            ),
            (
                "recovered after an error",
                "─ Worked for 1s ─────────────\n\n■ unexpected status 404 Not Found: Unknown error\n\n› fix it?\n\n• Fixed. PR #298792 is ready.\n\n────────────────────────────────\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev",
                Some(Finished),
            ),
            (
                "approval modal",
                "  $ echo hello world\n\n› 1. Yes, proceed (y)\n  2. Yes, and don't ask again for commands that start with `echo hello world` (p)\n  3. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel",
                Some(Waiting),
            ),
            (
                "approval over stale working",
                "• Working (0s • esc to interrupt)\n\n  $ echo hello world\n\n› 1. Yes, proceed (y)\n  2. No, and tell Codex what to do differently (esc)\n\n  Press enter to confirm or esc to cancel",
                Some(Waiting),
            ),
            (
                "trust dialog",
                "Do you trust the contents of this directory? Working with untrusted contents comes with higher risk of prompt injection.\n\n› 1. Yes, continue\n  2. No, quit\n\n  Press enter to continue",
                Some(Waiting),
            ),
            (
                "user input selection",
                "  Choose an option.\n\n  › 1. Option 1  First choice.\n    2. Option 2  Second choice.\n\n  tab to add notes | enter to submit answer | esc to interrupt",
                Some(Waiting),
            ),
            (
                "usage limit",
                "■ You've hit your usage limit. Upgrade to Plus to continue using Codex, or try again at Jul 22nd, 2026 10:42 AM.\n\n› Ask Codex to do anything",
                Some(Waiting),
            ),
            (
                "sent numbered message is not a dialog",
                "  This deserves a dedicated CV, not the generic version.\n\n─ Worked for 2m 39s ──────────────────────────────────────────\n\n› 1. should I use my regular cv or 2. match it to them?\n  keep the tone hands-on rather than managerial\n\n• Working (12s • esc to interrupt)\n\n› Ask Codex to do anything\n",
                Some(Working),
            ),
        ],
    );
}

#[test]
fn gemini_screens_classify_like_agent_manager() {
    use Signal::*;
    assert_classified(
        SessionKind::Gemini,
        &[
            (
                "idle at prompt",
                " Gemini CLI v0.53.0\nTips for getting started:\n1. Create GEMINI.md files to customize your interactions\n──────────────────────────────\n Shift+Tab to accept edits\n▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄\n >   Type your message or @path/to/file\n▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀\n workspace (/directory)   branch   sandbox   /model",
                None,
            ),
            (
                "active turn",
                " Press Ctrl+O to show more lines of the last response\n ⠧ Thinking... (esc to cancel, 4s)                        ? for shortcuts\n──────────────────────────────\n Shift+Tab to accept edits\n▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄\n >   Type your message or @path/to/file\n▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀",
                Some(Working),
            ),
            (
                "tool confirmation",
                "╭──────────────────────────────────────╮\n│ Edit example.txt                     │\n│ Apply this change?                   │\n│ ● 1. Allow once                      │\n│   2. Allow always                    │\n│   3. No, suggest changes (esc)       │\n╰──────────────────────────────────────╯\n⡏ Waiting for user confirmation...",
                Some(Waiting),
            ),
            (
                "usage limit",
                "╭──────────────────────────────────────╮\n│ Usage limit reached for gemini-3.5-flash.  │\n│ ● 1. Keep trying                     │\n│   2. Stop                            │\n╰──────────────────────────────────────╯",
                Some(Waiting),
            ),
        ],
    );
}

const CODEX_IDLE: &str = "› Ask Codex to do anything\n  gpt-5.6-terra medium · /home/dev";
const CODEX_WORKING: &str =
    "• Working (0s • esc to interrupt)\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium";
const CODEX_FINISHED: &str = "• Final response.\n\n─ Worked for 2m 05s ─────────────\n\n› Ask Codex to do anything\n  gpt-5.6-terra medium";

#[test]
fn startup_screen_is_a_baseline_not_a_turn() {
    let rules = rules_for(SessionKind::Codex);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    assert_eq!(
        tracker.derive(rules, "loading", SessionState::Idle, None, start),
        None
    );
    assert_eq!(
        tracker.derive(rules, CODEX_IDLE, SessionState::Idle, None, start),
        None
    );
    assert_eq!(
        tracker.derive(rules, CODEX_IDLE, SessionState::Idle, None, start),
        Some(SessionState::Idle)
    );
}

#[test]
fn a_turn_runs_busy_then_rests_ready_until_viewed() {
    let rules = rules_for(SessionKind::Codex);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    tracker.derive(rules, CODEX_IDLE, SessionState::Idle, None, start);

    let busy = tracker.derive(rules, CODEX_WORKING, SessionState::Idle, None, start);
    assert_eq!(busy, Some(SessionState::Busy));
    let ready = tracker.derive(rules, CODEX_FINISHED, SessionState::Busy, None, start);
    assert_eq!(ready, Some(SessionState::Ready));
    // Once viewed, the same finished screen keeps the session idle.
    let viewed = tracker.derive(rules, CODEX_FINISHED, SessionState::Idle, None, start);
    assert_eq!(viewed, Some(SessionState::Idle));
}

#[test]
fn quiet_screen_ends_a_turn_after_the_grace_period() {
    let rules = rules_for(SessionKind::Custom);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    tracker.derive(rules, "$ run\n", SessionState::Busy, None, start);
    tracker.derive(rules, "$ run\n", SessionState::Busy, None, start);

    let changed = tracker.derive(rules, "$ run\nstep 1\n", SessionState::Busy, None, start);
    assert_eq!(changed, Some(SessionState::Busy));
    let pause = start + Duration::from_millis(500);
    let quiet = tracker.derive(rules, "$ run\nstep 1\n", SessionState::Busy, None, pause);
    assert_eq!(quiet, Some(SessionState::Busy));
    let later = pause + Duration::from_millis(1_100);
    let ended = tracker.derive(rules, "$ run\nstep 1\n", SessionState::Busy, None, later);
    assert_eq!(ended, Some(SessionState::Ready));
}

#[test]
fn quiet_screen_ending_on_a_question_is_a_finished_turn() {
    let rules = rules_for(SessionKind::Custom);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    tracker.derive(rules, "$ run\n", SessionState::Busy, None, start);
    tracker.derive(rules, "Continue?\n", SessionState::Busy, None, start);
    tracker.derive(rules, "Continue?\n", SessionState::Busy, None, start);

    let later = start + Duration::from_secs(2);
    let ended = tracker.derive(rules, "Continue?\n", SessionState::Busy, None, later);
    assert_eq!(ended, Some(SessionState::Ready));
}

// Real captures. Neither has a turn-end marker the screen can settle on: one has a
// notice below it, the other is scrolled up in Claude's fullscreen view.
const COMPACTED: &str = "✻ Crunched for 5m 44s · done 12:34 PM\n  ⎿  Read REVIEW.md (204 lines)\n\n● Compacted while idle, before the prompt cache expired · turn off with\n  \"idleCompaction\": false in settings.json\n\n────\n❯\n────\n\n  ⏵⏵ auto mode on";
const SCROLLED: &str = "  What would change my answer:\n  Homepool is more useful as a test c Jump to bottom (ctrl+End) ↓ doption.\n\n────\n❯\n────\n\n  ⏵⏵ auto mode on";

fn repaint(current: SessionState) -> Option<SessionState> {
    let rules = rules_for(SessionKind::Claude);
    assert_eq!(rules.classify(COMPACTED), None);
    assert_eq!(rules.classify(SCROLLED), None);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    tracker.derive(rules, COMPACTED, current, None, start);
    tracker.derive(rules, COMPACTED, current, None, start);
    tracker.derive(rules, SCROLLED, current, None, start)
}

#[test]
fn a_repaint_between_turns_does_not_start_a_turn() {
    assert_eq!(repaint(SessionState::Idle), Some(SessionState::Idle));
    assert_eq!(repaint(SessionState::Ready), Some(SessionState::Ready));
}

#[test]
fn screen_changes_keep_a_turn_under_way_busy() {
    assert_eq!(repaint(SessionState::Busy), Some(SessionState::Busy));
    // Answering a dialog resumes the turn it interrupted.
    assert_eq!(repaint(SessionState::Waiting), Some(SessionState::Busy));
}

#[test]
fn hooks_win_except_where_the_screen_sees_more() {
    let rules = rules_for(SessionKind::Claude);
    let dialog =
        "Do you want to proceed?\n ❯ 1. Yes\n   2. No, and tell Claude what to do differently";
    let finished = "✻ Cogitated for 13s\n────\n❯ \n────";
    let streaming = "  183\n  184\n────\n❯ \n────";

    assert_eq!(apply_hook(rules, dialog, Signal::Finished), Signal::Waiting);
    // Esc fires no Stop, so a turn the screen shows as ended is over.
    assert_eq!(
        apply_hook(rules, finished, Signal::Working),
        Signal::Finished
    );
    assert_eq!(
        apply_hook(rules, streaming, Signal::Working),
        Signal::Working
    );
    assert_eq!(
        apply_hook(rules, streaming, Signal::Finished),
        Signal::Finished
    );

    let mut tracker = ScreenTracker::new(Instant::now());
    let state = tracker.derive(
        rules,
        streaming,
        SessionState::Idle,
        Some(Signal::Idle),
        Instant::now(),
    );
    assert_eq!(state, Some(SessionState::Idle));
}

#[test]
fn the_end_of_the_last_turn_says_nothing_about_a_prompt_just_sent() {
    let rules = rules_for(SessionKind::Claude);
    let old = "⏺ ok\n✻ Worked for 13s · done 6:57 PM\n────\n❯ Go on\n────";
    let working = "⏺ ok\n✻ Worked for 13s · done 6:57 PM\n❯ Go on\n✽ Onioning…\n────\n❯ \n────";
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut tracker = ScreenTracker::new(start);
    let derive = |tracker: &mut ScreenTracker, screen, hook, seconds| {
        tracker
            .derive(rules, screen, SessionState::Busy, Some(hook), at(seconds))
            .unwrap()
    };
    tracker.start_turn(rules, old, at(0));
    assert_eq!(
        derive(&mut tracker, old, Signal::Working, 8),
        SessionState::Busy
    );
    // An agent that never draws a turn started none.
    let mut idle = tracker.clone();
    assert_eq!(
        derive(&mut idle, old, Signal::Working, 30),
        SessionState::Ready
    );
    // Once it drew the turn, the same line can end this one: Esc fires no Stop.
    assert_eq!(
        derive(&mut tracker, working, Signal::Working, 9),
        SessionState::Busy
    );
    assert_eq!(
        derive(&mut tracker, old, Signal::Working, 10),
        SessionState::Ready
    );
}

#[test]
fn a_saved_state_counts_once_the_agent_had_time_to_show_another() {
    let start = Instant::now();
    let tracker = ScreenTracker::new(start);
    assert!(!tracker.is_settled(None, start + Duration::from_secs(29)));
    assert!(tracker.is_settled(None, start + Duration::from_secs(30)));
    assert!(tracker.is_settled(Some(Signal::Finished), start));
}

/// A real capture: the turn is over and a shell it started still runs.
const SHELL_RUNNING: &str = "  once #250576 says DEV is free.\n\n✻ Worked for 28s · done 12:14 PM · 1 shell still running\n\n※ recap: the switch is merged, but not yet live in DEV. (turn off recaps in\n  /config)\n\n────\n❯ \n────\n  ⏵⏵ auto mode on · 1 shell · ↓ to manage";

/// Polls an unchanged `screen` every second and returns each state it passed through.
fn states_over(seconds: u64, screen: &str, mut state: SessionState) -> Vec<SessionState> {
    let rules = rules_for(SessionKind::Claude);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    let mut states = vec![state];
    for second in 0..seconds {
        let now = start + Duration::from_secs(second);
        if let Some(next) = tracker.derive(rules, screen, state, None, now)
            && next != state
        {
            state = next;
            states.push(state);
        }
    }
    states
}

#[test]
fn background_agents_keep_a_still_screen_busy_and_a_shell_does_not() {
    let agents = "✻ Waiting for 2 background agents to finish\n────\n❯ \n────";
    assert_eq!(
        states_over(60, agents, SessionState::Busy),
        [SessionState::Busy]
    );
    assert_eq!(
        states_over(60, SHELL_RUNNING, SessionState::Busy),
        [SessionState::Busy, SessionState::Ready]
    );
}

#[test]
fn the_footer_shows_work_that_a_restart_would_stop() {
    let claude = rules_for(SessionKind::Claude);
    assert!(claude.has_background_work(SHELL_RUNNING));
    let footer = |text: &str| SHELL_RUNNING.replace("1 shell · ↓ to manage", text);
    assert!(claude.has_background_work(&footer("2 shells")));
    assert!(claude.has_background_work(&footer("1 monitor · ↓ to manage")));
    // The turn's own line stays on screen after the shell has ended.
    assert!(!claude.has_background_work(&footer("(shift+tab to cycle)")));
    assert!(!rules_for(SessionKind::Codex).has_background_work(SHELL_RUNNING));
}

#[test]
fn a_spinner_that_stopped_ends_its_turn_once() {
    let spinner = "⏺ ok\n✻ Brewing… (12s · ↓ 1k tokens)\n────\n❯ \n────";
    assert_eq!(
        states_over(60, spinner, SessionState::Busy),
        [SessionState::Busy, SessionState::Ready]
    );

    // Also once viewed, and while the user types; a moving spinner is work again.
    let rules = rules_for(SessionKind::Claude);
    let start = Instant::now();
    let mut tracker = ScreenTracker::new(start);
    for second in 0..20 {
        let now = start + Duration::from_secs(second);
        tracker.derive(rules, spinner, SessionState::Busy, None, now);
    }
    let later = start + Duration::from_secs(20);
    let mut poll = |screen: &str| tracker.derive(rules, screen, SessionState::Idle, None, later);
    assert_eq!(poll(spinner), Some(SessionState::Idle));
    assert_eq!(
        poll(&spinner.replace("❯ ", "❯ hello")),
        Some(SessionState::Idle)
    );
    assert_eq!(
        poll(&spinner.replace("12s", "13s")),
        Some(SessionState::Busy)
    );
}

#[test]
fn unviewed_ready_survives_an_idle_reading() {
    assert_eq!(
        resolve(SessionState::Ready, Signal::Idle),
        SessionState::Ready
    );
    assert_eq!(
        resolve(SessionState::Busy, Signal::Idle),
        SessionState::Idle
    );
    assert_eq!(
        resolve(SessionState::Idle, Signal::Finished),
        SessionState::Idle
    );
    assert_eq!(
        resolve(SessionState::Waiting, Signal::Finished),
        SessionState::Ready
    );
}

#[test]
fn the_input_box_shows_text_only_after_its_marker() {
    let border = "─".repeat(40);
    let claude = rules_for(SessionKind::Claude);
    let screen = |row: &str| format!("● Done\n\n{border}\n{row}\n{border}\n  ⏵⏵ auto mode on\n");
    assert!(!claude.composer_has_text(&screen("❯")));
    assert!(!claude.composer_has_text(&screen("❯\u{a0}")));
    assert!(claude.composer_has_text(&screen("❯\u{a0}my draft words")));
    assert!(claude.composer_has_text(&screen("❯\u{a0}Try \"fix lint errors\"")));
    // Only the live input box counts, not a prompt further up the screen.
    assert!(!claude.composer_has_text(&format!("❯ earlier prompt\n{}", screen("❯\u{a0}"))));

    let codex = rules_for(SessionKind::Codex);
    assert!(!codex.composer_has_text("• Done\n\n› \n"));
    assert!(codex.composer_has_text("• Done\n\n› draft\n"));

    assert!(!rules_for(SessionKind::Shell).composer_has_text("$ ls\n"));
}

#[test]
fn text_for_an_agent_waits_while_a_dialog_covers_its_input_box() {
    let claude = rules_for(SessionKind::Claude);
    assert!(claude.shows_input("● Done\n\n────\n❯\u{a0}\n────\n"));
    assert!(!claude.shows_input("Settings\n\n ❯ 1. Theme\n   2. Model\n\nEsc to close\n"));
    assert!(!claude.shows_input(""));
    // agtk does not know where the others keep theirs.
    assert!(rules_for(SessionKind::Shell).shows_input("$ ls\n"));
}

#[test]
fn an_installed_update_shows_in_the_footer_above_the_input_box() {
    let border = "─".repeat(40);
    let claude = rules_for(SessionKind::Claude);
    let screen = |notice: &str| {
        format!(
            "● Done\n\n{notice}\n{border}\n❯\u{a0}\n{border}\n\n  ⏵⏵ auto mode on (shift+tab to cycle)\n"
        )
    };
    let new_footer = "                     ✔ Update installed · /restart to apply";
    let old_footer = "                     ✔ Update installed · Restart to update";
    assert!(claude.update_pending(&screen(new_footer)));
    assert!(claude.update_pending(&screen(old_footer)));
    assert!(!claude.update_pending(&screen("")));
    // A mention far up in the conversation is not the footer.
    let earlier = format!("{old_footer}\n{}{}", "text\n".repeat(20), screen(""));
    assert!(!claude.update_pending(&earlier));
    // The footer is chrome: it does not change how the turn reads.
    assert_eq!(
        claude.classify(&screen(new_footer)),
        claude.classify(&screen(""))
    );

    assert!(!rules_for(SessionKind::Codex).update_pending(&screen(new_footer)));
}
