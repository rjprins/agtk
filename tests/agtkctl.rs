use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;

use agtk::appearance::ThemeKey;
use agtk::azure::PrAttention;
use agtk::claude_presets::{ClaudeEffort, ClaudeModelPreset};
use agtk::control::{
    AgentListParams, AgentPreviewParams, AgentRestoreParams, AgentSignalState, AppearanceSetParams,
    ClaudePresetApplyParams, ClaudePresetsSetParams, CloseSessionParams, ControlCommand,
    ControlResponse, ControlServer, CreateSessionParams, FocusEnterParams, GetTextParams,
    NudgePostParams, PrAcknowledgeParams, ProjectRemoveParams, ProjectSetParams,
    ProjectShelveParams, ProjectUnshelveParams, RenameSessionParams, SendInputParams,
    SessionAskUserParams, SessionCloseAsksParams, SessionIdParams, SessionKind,
    SessionMessageManagerParams, SessionNotifyWhenDoneParams, SessionParkParams,
    SessionReportTurnEndParams, SessionSetAlwaysOnParams, SessionSetStateParams,
    SessionSetWaitingOnOthersParams, SessionVisitsParams, SetSessionWorktreeParams,
    ShortcutSetParams, StateHookSetParams, TurnOutcome, UiShowParams, UiSurface,
    WorktreeCreateParams, WorktreeListParams, WorktreeReapParams,
};
use agtk::providers::AgentProvider;
use agtk::shortcuts::ShortcutAction;
use agtk::worktrees::DeleteBranch;
use serde_json::json;

#[test]
fn state_command_prints_the_application_result_as_json() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let socket = directory.path().join("agtk/test-cli/control.sock");
    let (_server, requests) = ControlServer::bind(&socket).expect("bind control server");
    let worker = thread::spawn(move || {
        let pending = requests.recv().expect("receive state request");
        assert_eq!(pending.request.command, ControlCommand::AppGetState);
        let request_id = pending.request.id.clone();
        pending
            .respond(ControlResponse::success(
                request_id,
                json!({ "instance": "test-cli", "sessions": [] }),
            ))
            .expect("respond to state request");
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args(["--instance", "test-cli", "state"])
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert!(
        output.status.success(),
        "agtkctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("JSON stdout"),
        json!({ "instance": "test-cli", "sessions": [] })
    );
    assert!(output.stderr.is_empty());
    worker.join().expect("request worker");
}

#[test]
fn ui_inspect_command_requests_the_logical_widget_tree() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let socket = directory.path().join("agtk/test-cli/control.sock");
    let (_server, requests) = ControlServer::bind(&socket).expect("bind control server");
    let worker = thread::spawn(move || {
        let pending = requests.recv().expect("receive UI inspection request");
        assert_eq!(pending.request.command, ControlCommand::UiInspect);
        let request_id = pending.request.id.clone();
        pending
            .respond(ControlResponse::success(
                request_id,
                json!({ "root": { "id": "main-window" }, "isTruncated": false }),
            ))
            .expect("respond to UI inspection request");
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args(["--instance", "test-cli", "ui", "inspect"])
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert!(
        output.status.success(),
        "agtkctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("JSON stdout"),
        json!({ "root": { "id": "main-window" }, "isTruncated": false })
    );
    assert!(output.stderr.is_empty());
    worker.join().expect("request worker");
}

#[test]
fn ui_capture_command_requests_an_app_only_png() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let socket = directory.path().join("agtk/test-cli/control.sock");
    let (_server, requests) = ControlServer::bind(&socket).expect("bind control server");
    let worker = thread::spawn(move || {
        let pending = requests.recv().expect("receive UI capture request");
        assert_eq!(pending.request.command, ControlCommand::UiCapture);
        let request_id = pending.request.id.clone();
        pending
            .respond(ControlResponse::success(
                request_id,
                json!({ "path": "/tmp/capture.png", "width": 1200, "height": 800 }),
            ))
            .expect("respond to UI capture request");
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args(["--instance", "test-cli", "ui", "capture"])
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert!(
        output.status.success(),
        "agtkctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    worker.join().expect("request worker");
}

#[test]
fn ui_show_command_opens_a_named_transient_surface() {
    assert_fixture_command(
        &["ui", "show", "launch"],
        ControlCommand::UiShow(UiShowParams {
            surface: UiSurface::Launch,
        }),
    );
}

#[test]
fn pr_acknowledge_command_preserves_the_exact_attention_marker() {
    assert_fixture_command(
        &["pr", "acknowledge", "/work/agtk", "42", "review"],
        ControlCommand::PrAcknowledge(PrAcknowledgeParams {
            project_root: "/work/agtk".into(),
            pull_request_id: 42,
            marker: PrAttention::Review,
        }),
    );
}

#[test]
fn brief_commands_have_a_typed_protocol_mapping() {
    assert_fixture_command(&["brief"], ControlCommand::BriefGet);
    assert_fixture_command(
        &[
            "brief",
            "post",
            "--json",
            r#"{"items":[{"id":"todoist:7","section":"Tasks","text":"Renew passport"}],"replaceSections":["Tasks"]}"#,
        ],
        ControlCommand::BriefPost(agtk::brief::BriefPostParams {
            items: vec![agtk::brief::BriefItemInput {
                id: "todoist:7".to_owned(),
                section: "Tasks".to_owned(),
                text: "Renew passport".to_owned(),
                link: None,
                session: None,
                timestamp: None,
            }],
            replace_sections: vec!["Tasks".to_owned()],
            retire_ids: Vec::new(),
            unhide_ids: Vec::new(),
            clear_comments: Vec::new(),
            links: None,
        }),
    );
}

#[test]
fn claude_presets_command_has_a_typed_protocol_mapping() {
    assert_fixture_command(&["claude", "presets"], ControlCommand::ClaudePresetsGet);
    assert_fixture_command(
        &[
            "claude",
            "presets",
            "--json",
            r#"[{"id":"focused","name":"Focused","model":"opus","effort":"high"}]"#,
        ],
        ControlCommand::ClaudePresetsSet(ClaudePresetsSetParams {
            presets: vec![ClaudeModelPreset {
                id: "focused".to_owned(),
                name: "Focused".to_owned(),
                model: "opus".to_owned(),
                effort: ClaudeEffort::High,
            }],
        }),
    );
    assert_fixture_command(
        &["claude", "apply", "claude-1", "focused"],
        ControlCommand::ClaudePresetApply(ClaudePresetApplyParams {
            session_id: "claude-1".to_owned(),
            preset_id: "focused".to_owned(),
        }),
    );
}

#[test]
fn session_text_command_requests_a_bounded_snapshot() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let socket = directory.path().join("agtk/test-cli/control.sock");
    let (_server, requests) = ControlServer::bind(&socket).expect("bind control server");
    let worker = thread::spawn(move || {
        let pending = requests.recv().expect("receive terminal text request");
        assert_eq!(
            pending.request.command,
            ControlCommand::SessionGetText(GetTextParams {
                session_id: "shell-42".to_owned(),
                lines: 75,
            })
        );
        let request_id = pending.request.id.clone();
        pending
            .respond(ControlResponse::success(
                request_id,
                json!({
                    "sessionId": "shell-42",
                    "text": "ready",
                    "lines": 1,
                    "isTruncated": false
                }),
            ))
            .expect("respond to terminal text request");
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args([
            "--instance",
            "test-cli",
            "session",
            "text",
            "shell-42",
            "--lines",
            "75",
        ])
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert!(
        output.status.success(),
        "agtkctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("JSON stdout"),
        json!({
            "sessionId": "shell-42",
            "text": "ready",
            "lines": 1,
            "isTruncated": false
        })
    );
    assert!(output.stderr.is_empty());
    worker.join().expect("request worker");
}

#[test]
fn connection_failure_uses_the_documented_exit_code() {
    let directory = tempfile::tempdir().expect("create temporary directory");

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args(["--instance", "missing", "state"])
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}

#[test]
fn session_mutation_commands_have_typed_protocol_mappings() {
    assert_fixture_command(
        &[
            "session",
            "create",
            "--kind",
            "custom",
            "--command",
            "/bin/printf",
            "--arg",
            "ready\\n",
            "--cwd",
            "/tmp",
            "--name",
            "Probe",
            "--independent",
            "--initial-input",
            "hello",
        ],
        ControlCommand::SessionCreate(CreateSessionParams {
            kind: SessionKind::Custom,
            command: Some("/bin/printf".to_owned()),
            args: vec!["ready\\n".to_owned()],
            cwd: Some(PathBuf::from("/tmp")),
            name: Some("Probe".to_owned()),
            project_root: None,
            worktree_path: None,
            initial_input: Some("hello".to_owned()),
            independent: true,
        }),
    );
    assert_fixture_command(
        &["session", "select", "shell-42"],
        ControlCommand::SessionSelect(SessionIdParams {
            session_id: "shell-42".to_owned(),
        }),
    );
    assert_fixture_command(
        &["session", "pin", "claude-7"],
        ControlCommand::SessionPin(SessionIdParams {
            session_id: "claude-7".to_owned(),
        }),
    );
    assert_fixture_command(&["session", "unpin"], ControlCommand::SessionUnpin);
    assert_fixture_command(
        &["session", "park", "claude-7"],
        ControlCommand::SessionPark(SessionParkParams {
            until: None,
            session_id: "claude-7".to_owned(),
        }),
    );
    assert_fixture_command(
        &["session", "unpark", "claude-7"],
        ControlCommand::SessionUnpark(SessionIdParams {
            session_id: "claude-7".to_owned(),
        }),
    );
    for (arguments, always_on) in [
        (&["claude-7"][..], true),
        (&["claude-7", "--off"][..], false),
    ] {
        assert_fixture_command(
            &[&["session", "always-on"], arguments].concat(),
            ControlCommand::SessionSetAlwaysOn(SessionSetAlwaysOnParams {
                session_id: "claude-7".to_owned(),
                always_on,
            }),
        );
    }
    for (arguments, waiting, reason) in [
        (&["claude-7"][..], true, None),
        (
            &["claude-7", "--reason", "review of PR 7"][..],
            true,
            Some("review of PR 7".to_owned()),
        ),
        (&["claude-7", "--clear"][..], false, None),
    ] {
        assert_fixture_command(
            &[&["session", "waiting-on-others"], arguments].concat(),
            ControlCommand::SessionSetWaitingOnOthers(SessionSetWaitingOnOthersParams {
                session_id: "claude-7".to_owned(),
                waiting,
                reason,
                until: None,
                awaited_session_id: None,
            }),
        );
    }
    for (arguments, outcome, question) in [
        (
            &["claude-7", "question", "Merge it?"][..],
            TurnOutcome::Question,
            Some("Merge it?".to_owned()),
        ),
        (&["claude-7", "done"][..], TurnOutcome::Done, None),
        (&["claude-7", "none"][..], TurnOutcome::None, None),
    ] {
        assert_fixture_command(
            &[&["session", "report-turn"], arguments].concat(),
            ControlCommand::SessionReportTurnEnd(SessionReportTurnEndParams {
                session_id: "claude-7".to_owned(),
                outcome,
                question,
            }),
        );
    }
    for (arguments, notify) in [
        (&["claude-7"][..], true),
        (&["claude-7", "--off"][..], false),
    ] {
        assert_fixture_command(
            &[&["session", "notify-when-done"], arguments].concat(),
            ControlCommand::SessionNotifyWhenDone(SessionNotifyWhenDoneParams {
                session_id: "claude-7".to_owned(),
                notify,
            }),
        );
    }
    assert_fixture_command(
        &["session", "message-manager", "PR 7 is up"],
        ControlCommand::SessionMessageManager(SessionMessageManagerParams {
            text: "PR 7 is up".to_owned(),
        }),
    );
    assert_fixture_command(
        &["nudge", "Back to the review"],
        ControlCommand::NudgePost(NudgePostParams {
            text: "Back to the review".to_owned(),
        }),
    );
    assert_fixture_command(&["nudge", "--clear"], ControlCommand::NudgeClear);
    assert_fixture_command(
        &["focus", "enter", "claude-7", "shell-42"],
        ControlCommand::FocusEnter(FocusEnterParams {
            session_ids: vec!["claude-7".to_owned(), "shell-42".to_owned()],
            window_name: None,
        }),
    );
    assert_fixture_command(
        &["focus", "enter", "--name", "Billing", "claude-7"],
        ControlCommand::FocusEnter(FocusEnterParams {
            session_ids: vec!["claude-7".to_owned()],
            window_name: Some("Billing".to_owned()),
        }),
    );
    assert_fixture_command(&["focus", "exit"], ControlCommand::FocusExit);
    assert_fixture_command(
        &["session", "visits"],
        ControlCommand::SessionVisits(SessionVisitsParams {
            since_ms: 0,
            limit: 200,
        }),
    );
    assert_fixture_command(
        &[
            "session",
            "visits",
            "--limit",
            "20",
            "--since",
            "1795712000000",
        ],
        ControlCommand::SessionVisits(SessionVisitsParams {
            since_ms: 1_795_712_000_000,
            limit: 20,
        }),
    );
    assert_fixture_command(
        &[
            "session",
            "input",
            "shell-42",
            "--text",
            "status",
            "--no-enter",
        ],
        ControlCommand::SessionSendInput(SendInputParams {
            session_id: "shell-42".to_owned(),
            text: "status".to_owned(),
            append_enter: false,
        }),
    );
    assert_fixture_command(
        &["session", "rename", "shell-42", "--name", "Build"],
        ControlCommand::SessionRename(RenameSessionParams {
            session_id: "shell-42".to_owned(),
            name: "Build".to_owned(),
            user_asked: false,
        }),
    );
    assert_fixture_command(
        &[
            "session",
            "rename",
            "claude-7",
            "--name",
            "Build",
            "--user-asked",
        ],
        ControlCommand::SessionRename(RenameSessionParams {
            session_id: "claude-7".to_owned(),
            name: "Build".to_owned(),
            user_asked: true,
        }),
    );
    assert_fixture_command(
        &[
            "session",
            "worktree",
            "shell-42",
            "--path",
            "/work/agtk-fix",
        ],
        ControlCommand::SessionSetWorktree(SetSessionWorktreeParams {
            session_id: "shell-42".to_owned(),
            worktree_path: "/work/agtk-fix".into(),
        }),
    );
    assert_fixture_command(
        &["session", "close", "shell-42", "--allow-missing"],
        ControlCommand::SessionClose(CloseSessionParams {
            session_id: "shell-42".to_owned(),
            allow_missing: true,
        }),
    );
    assert_fixture_command(
        &["session", "fork", "claude-42"],
        ControlCommand::SessionFork(SessionIdParams {
            session_id: "claude-42".to_owned(),
        }),
    );
    assert_fixture_command(
        &["session", "magit", "shell-42"],
        ControlCommand::SessionOpenMagit(SessionIdParams {
            session_id: "shell-42".to_owned(),
        }),
    );
    assert_fixture_command(
        &["session", "review", "shell-42"],
        ControlCommand::SessionOpenBranchReview(SessionIdParams {
            session_id: "shell-42".to_owned(),
        }),
    );
}

#[test]
fn appearance_set_command_has_a_typed_protocol_mapping() {
    assert_fixture_command(
        &[
            "appearance",
            "set",
            "--theme",
            "solarized-dark",
            "--follow-system",
            "true",
            "--font",
            "Iosevka 12",
            "--ui-font-size",
            "15",
            "--reader-font-size",
            "17",
            "--viewer-font-size",
            "16",
            "--pinned-font-size",
            "9",
        ],
        ControlCommand::AppearanceSet(AppearanceSetParams {
            theme: Some(ThemeKey::SolarizedDark),
            follow_system: Some(true),
            font: Some("Iosevka 12".to_owned()),
            ui_font_size: Some(15),
            reader_font_size: Some(17),
            viewer_font_size: Some(16),
            pinned_font_size: Some(9),
        }),
    );
}

#[test]
fn shortcut_commands_have_typed_protocol_mappings() {
    assert_fixture_command(
        &[
            "shortcut",
            "set",
            "--action",
            "toggle-sidebar",
            "--accelerator",
            "<Alt>b",
        ],
        ControlCommand::ShortcutSet(ShortcutSetParams {
            action: ShortcutAction::ToggleSidebar,
            accelerator: Some("<Alt>b".to_owned()),
            reset: false,
        }),
    );
    assert_fixture_command(
        &["shortcut", "reset", "--action", "toggle-sidebar"],
        ControlCommand::ShortcutSet(ShortcutSetParams {
            action: ShortcutAction::ToggleSidebar,
            accelerator: None,
            reset: true,
        }),
    );
}

#[test]
fn hook_commands_have_typed_protocol_mappings() {
    assert_fixture_command(&["hook", "show"], ControlCommand::StateHookGet);
    assert_fixture_command(
        &[
            "hook",
            "set",
            "--command",
            "notify-send \"$AGTK_SESSION_NAME\"",
        ],
        ControlCommand::StateHookSet(StateHookSetParams {
            command: Some("notify-send \"$AGTK_SESSION_NAME\"".to_owned()),
            states: vec![AgentSignalState::Ready, AgentSignalState::Waiting],
        }),
    );
    assert_fixture_command(
        &[
            "hook",
            "set",
            "--states",
            "waiting,idle",
            "--command",
            "true",
        ],
        ControlCommand::StateHookSet(StateHookSetParams {
            command: Some("true".to_owned()),
            states: vec![AgentSignalState::Waiting, AgentSignalState::Idle],
        }),
    );
    assert_fixture_command(
        &["hook", "clear"],
        ControlCommand::StateHookSet(StateHookSetParams {
            command: None,
            states: vec![AgentSignalState::Ready, AgentSignalState::Waiting],
        }),
    );
}

#[test]
fn project_set_command_has_a_typed_protocol_mapping() {
    assert_fixture_command(
        &[
            "project",
            "set",
            "/work/agtk",
            "--pinned",
            "true",
            "--collapsed",
            "false",
        ],
        ControlCommand::ProjectSet(ProjectSetParams {
            root: "/work/agtk".into(),
            is_pinned: Some(true),
            is_collapsed: Some(false),
        }),
    );
    assert_fixture_command(
        &["project", "remove", "/work/agtk"],
        ControlCommand::ProjectRemove(ProjectRemoveParams {
            root: "/work/agtk".into(),
        }),
    );
    for (arguments, force) in [
        (&["project", "shelve", "/work/agtk"][..], false),
        (&["project", "shelve", "/work/agtk", "--force"][..], true),
    ] {
        assert_fixture_command(
            arguments,
            ControlCommand::ProjectShelve(ProjectShelveParams {
                root: "/work/agtk".into(),
                force,
            }),
        );
    }
    assert_fixture_command(
        &["project", "unshelve", "/work/agtk"],
        ControlCommand::ProjectUnshelve(ProjectUnshelveParams {
            root: "/work/agtk".into(),
        }),
    );
}

#[test]
fn worktree_commands_have_typed_protocol_mappings() {
    assert_fixture_command(
        &["worktree", "list", "/work/agtk"],
        ControlCommand::WorktreeList(WorktreeListParams {
            project_root: "/work/agtk".into(),
        }),
    );
    assert_fixture_command(
        &[
            "worktree",
            "create",
            "/work/agtk",
            "--branch",
            "native-ui",
            "--base",
            "main",
            "--purpose",
            "Build native UI",
        ],
        ControlCommand::WorktreeCreate(WorktreeCreateParams {
            project_root: "/work/agtk".into(),
            branch: "native-ui".to_owned(),
            base_branch: Some("main".to_owned()),
            purpose: "Build native UI".to_owned(),
        }),
    );
    assert_fixture_command(
        &[
            "worktree",
            "reap",
            "/work/agtk-ui",
            "--expected-head",
            "0123456789abcdef",
            "--expected-status-hash",
            "abcdef",
            "--delete-branch",
            "force",
        ],
        ControlCommand::WorktreeReap(WorktreeReapParams {
            path: "/work/agtk-ui".into(),
            expected_head: "0123456789abcdef".to_owned(),
            expected_status_hash: "abcdef".to_owned(),
            delete_branch: DeleteBranch::Force,
        }),
    );
}

#[test]
fn agent_and_readiness_commands_have_typed_protocol_mappings() {
    assert_fixture_command(
        &["agent", "list", "--limit", "25", "--max-age-days", "30"],
        ControlCommand::AgentList(AgentListParams {
            limit: 25,
            max_age_days: 30,
        }),
    );
    assert_fixture_command(
        &[
            "agent",
            "preview",
            "codex",
            "codex-1",
            "--max-messages",
            "20",
        ],
        ControlCommand::AgentPreview(AgentPreviewParams {
            provider: AgentProvider::Codex,
            provider_session_id: "codex-1".to_owned(),
            max_messages: 20,
        }),
    );
    assert_fixture_command(
        &[
            "agent",
            "restore",
            "claude",
            "claude-1",
            "--cwd",
            "/work/agtk",
            "--project-root",
            "/work/agtk",
            "--name",
            "Recovered",
        ],
        ControlCommand::AgentRestore(AgentRestoreParams {
            provider: AgentProvider::Claude,
            provider_session_id: "claude-1".to_owned(),
            cwd: Some("/work/agtk".into()),
            project_root: Some("/work/agtk".into()),
            worktree_path: None,
            name: Some("Recovered".to_owned()),
        }),
    );
    assert_fixture_command(
        &["session", "state", "claude-1", "ready"],
        ControlCommand::SessionSetState(SessionSetStateParams {
            session_id: "claude-1".to_owned(),
            state: AgentSignalState::Ready,
            conversation_id: None,
            prompt: None,
            prompt_id: None,
            last_message: None,
            has_background_work: false,
            takes_note: false,
        }),
    );
    assert_fixture_command(
        &["session", "close-asks", "claude-1", "ask-7", "ask-8"],
        ControlCommand::SessionCloseAsks(SessionCloseAsksParams {
            session_id: "claude-1".to_owned(),
            ask_ids: vec!["ask-7".to_owned(), "ask-8".to_owned()],
        }),
    );
    assert_fixture_command(
        &[
            "session",
            "ask",
            "claude-1",
            "--json",
            r#"{"title":"Merge it?","about":"PR 7"}"#,
        ],
        ControlCommand::SessionAskUser(SessionAskUserParams {
            session_id: "claude-1".to_owned(),
            title: Some("Merge it?".to_owned()),
            about: Some("PR 7".to_owned()),
            ..SessionAskUserParams::default()
        }),
    );
}

fn assert_fixture_command(arguments: &[&str], expected: ControlCommand) -> Output {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let socket = directory.path().join("agtk/test-cli/control.sock");
    let (_server, requests) = ControlServer::bind(&socket).expect("bind control server");
    let worker = thread::spawn(move || {
        let pending = requests.recv().expect("receive CLI request");
        assert_eq!(pending.request.command, expected);
        let request_id = pending.request.id.clone();
        pending
            .respond(ControlResponse::success(request_id, json!({ "ok": true })))
            .expect("respond to CLI request");
    });

    let output = Command::new(env!("CARGO_BIN_EXE_agtkctl"))
        .args(["--instance", "test-cli"])
        .args(arguments)
        .env("AGTK_RUNTIME_ROOT", directory.path())
        .output()
        .expect("run agtkctl");

    assert!(
        output.status.success(),
        "agtkctl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("JSON stdout"),
        json!({ "ok": true })
    );
    worker.join().expect("request worker");
    output
}
