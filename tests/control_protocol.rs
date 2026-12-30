use agtk::appearance::ThemeKey;
use agtk::control::{
    AgentListParams, AgentPreviewParams, AgentRestoreParams, AgentSignalState, AppearanceSetParams,
    ControlCommand, ControlResponse, ErrorCode, PROTOCOL_VERSION, PrListParams,
    ProjectRemoveParams, ProjectSetParams, ResponseBody, SessionIdParams, SessionKind,
    SessionReportTurnEndParams, SessionSetStateParams, SessionSetWaitingOnOthersParams,
    SessionVisitsParams, ShortcutSetParams, StateHookSetParams, TurnOutcome, WorktreeCreateParams,
    WorktreeListParams, WorktreeReapParams, control_timeout, decode_request, decode_response,
    encode_request, encode_response,
};
use agtk::providers::AgentProvider;
use agtk::shortcuts::ShortcutAction;
use agtk::worktrees::DeleteBranch;
use serde_json::json;
use std::time::Duration;

#[test]
fn request_round_trips_with_the_documented_envelope() {
    let request = decode_request(
        br#"{"version":1,"id":"req-42","method":"session.select","params":{"sessionId":"shell-1"}}"#,
    )
    .expect("decode request");

    assert_eq!(request.version, PROTOCOL_VERSION);
    assert_eq!(request.id, "req-42");
    assert_eq!(
        request.command,
        ControlCommand::SessionSelect(SessionIdParams {
            session_id: "shell-1".to_owned(),
        })
    );
    assert_eq!(
        encode_request(&request).expect("encode request"),
        r#"{"version":1,"id":"req-42","method":"session.select","params":{"sessionId":"shell-1"}}
"#
    );
}

#[test]
fn a_request_names_the_session_it_comes_from() {
    let wire = r#"{"version":1,"id":"req-7","method":"app.get_state","params":{},"originSessionId":"claude-3"}
"#;
    let request = decode_request(wire.trim_end().as_bytes()).expect("decode request");
    assert_eq!(request.origin_session_id.as_deref(), Some("claude-3"));
    assert_eq!(encode_request(&request).expect("encode request"), wire);
    let error = decode_request(
        br#"{"version":1,"id":"req-7","method":"app.get_state","params":{},"originSessionId":""}"#,
    )
    .expect_err("an empty origin is invalid");
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn request_defaults_are_applied_at_the_protocol_boundary() {
    let request = decode_request(
        br#"{"version":1,"id":"input-1","method":"session.send_input","params":{"sessionId":"shell-1","text":"status"}}"#,
    )
    .expect("decode request");

    let ControlCommand::SessionSendInput(params) = request.command else {
        panic!("expected session.send_input");
    };
    assert!(params.append_enter);
}

#[test]
fn pull_request_commands_get_a_longer_control_deadline() {
    let pull_requests = ControlCommand::PrList(PrListParams {
        project_root: "/work/agtk".into(),
    });

    assert_eq!(control_timeout(&pull_requests), Duration::from_secs(30));
    assert_eq!(
        control_timeout(&ControlCommand::AppGetState),
        Duration::from_secs(5)
    );
}

#[test]
fn unsupported_versions_have_a_stable_error_code() {
    let error =
        decode_request(br#"{"version":2,"id":"req-1","method":"app.get_state","params":{}}"#)
            .expect_err("reject unsupported version");

    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
}

#[test]
fn unknown_methods_have_a_stable_error_code() {
    let error =
        decode_request(br#"{"version":1,"id":"req-1","method":"terminal.do_magic","params":{}}"#)
            .expect_err("reject unknown method");

    assert_eq!(error.code, ErrorCode::MethodNotFound);
}

#[test]
fn invalid_parameters_have_a_stable_error_code() {
    let error = decode_request(
        br#"{"version":1,"id":"req-1","method":"session.get_text","params":{"sessionId":"shell-1","lines":20001}}"#,
    )
    .expect_err("reject line count over limit");

    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn input_is_bounded_at_sixty_four_kibibytes() {
    let text = "x".repeat(64 * 1024 + 1);
    let wire = format!(
        r#"{{"version":1,"id":"req-1","method":"session.send_input","params":{{"sessionId":"shell-1","text":{text:?}}}}}"#
    );

    let error = decode_request(wire.as_bytes()).expect_err("reject oversized terminal input");

    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn every_core_method_decodes_to_a_typed_command() {
    let cases = [
        ("app.get_state", "{}", "AppGetState"),
        ("ui.inspect", "{}", "UiInspect"),
        ("ui.capture", "{}", "UiCapture"),
        ("ui.show", r#"{"surface":"launch"}"#, "UiShow"),
        (
            "appearance.set",
            r#"{"theme":"neutral-light"}"#,
            "AppearanceSet",
        ),
        (
            "shortcut.set",
            r#"{"action":"launch-in-project","accelerator":"<Control><Shift>n"}"#,
            "ShortcutSet",
        ),
        (
            "project.set",
            r#"{"root":"/work/agtk","isPinned":true}"#,
            "ProjectSet",
        ),
        (
            "project.remove",
            r#"{"root":"/work/agtk"}"#,
            "ProjectRemove",
        ),
        (
            "project.shelve",
            r#"{"root":"/work/agtk","force":true}"#,
            "ProjectShelve",
        ),
        (
            "project.unshelve",
            r#"{"root":"/work/agtk"}"#,
            "ProjectUnshelve",
        ),
        (
            "worktree.list",
            r#"{"projectRoot":"/work/agtk"}"#,
            "WorktreeList",
        ),
        (
            "worktree.create",
            r#"{"projectRoot":"/work/agtk","branch":"native-ui","purpose":"Build native UI"}"#,
            "WorktreeCreate",
        ),
        (
            "worktree.reap",
            r#"{"path":"/work/agtk-ui","expectedHead":"0123456789abcdef","expectedStatusHash":"abcdef","deleteBranch":"auto"}"#,
            "WorktreeReap",
        ),
        ("pr.list", r#"{"projectRoot":"/work/agtk"}"#, "PrList"),
        (
            "pr.acknowledge",
            r#"{"projectRoot":"/work/agtk","pullRequestId":42,"marker":"review"}"#,
            "PrAcknowledge",
        ),
        (
            "pr.set_auto_review",
            r#"{"projectRoot":"/work/agtk","enabled":true}"#,
            "PrSetAutoReview",
        ),
        (
            "pr.launch_review",
            r#"{"projectRoot":"/work/agtk","pullRequestId":42}"#,
            "PrLaunchReview",
        ),
        (
            "claude.presets_set",
            r#"{"presets":[{"id":"opus-high","name":"Opus / high","model":"opus","effort":"high"}]}"#,
            "ClaudePresetsSet",
        ),
        ("claude.presets_get", r#"{}"#, "ClaudePresetsGet"),
        (
            "claude.preset_apply",
            r#"{"sessionId":"claude-1","presetId":"opus-high"}"#,
            "ClaudePresetApply",
        ),
        (
            "brief.post",
            r#"{"items":[{"id":"ado-pr:1","section":"Waiting on you","text":"Review PR 1"}],"replaceSections":["Waiting on you"]}"#,
            "BriefPost",
        ),
        ("brief.get", "{}", "BriefGet"),
        ("agent.list", "{}", "AgentList"),
        (
            "agent.preview",
            r#"{"provider":"codex","providerSessionId":"codex-1","maxMessages":20}"#,
            "AgentPreview",
        ),
        (
            "agent.restore",
            r#"{"provider":"claude","providerSessionId":"claude-1","cwd":"/work/agtk"}"#,
            "AgentRestore",
        ),
        (
            "session.set_state",
            r#"{"sessionId":"claude-1","state":"ready"}"#,
            "SessionSetState",
        ),
        (
            "session.set_waiting_on_others",
            r#"{"sessionId":"claude-1","reason":"review of PR 7"}"#,
            "SessionSetWaitingOnOthers",
        ),
        (
            "session.report_turn_end",
            r#"{"sessionId":"claude-1","outcome":"question","question":"Merge it?"}"#,
            "SessionReportTurnEnd",
        ),
        (
            "session.ask_user",
            r#"{"sessionId":"claude-1","title":"Merge it?","about":"PR 7"}"#,
            "SessionAskUser",
        ),
        (
            "session.close_asks",
            r#"{"sessionId":"claude-1","askIds":["ask-7"]}"#,
            "SessionCloseAsks",
        ),
        (
            "session.notify_when_done",
            r#"{"sessionId":"claude-1","notify":false}"#,
            "SessionNotifyWhenDone",
        ),
        (
            "session.message_manager",
            r#"{"text":"PR 7 is up"}"#,
            "SessionMessageManager",
        ),
        (
            "session.create",
            r#"{"kind":"custom","command":"printf","args":["hello"],"cwd":"/tmp","name":"Probe"}"#,
            "SessionCreate",
        ),
        (
            "session.select",
            r#"{"sessionId":"shell-1"}"#,
            "SessionSelect",
        ),
        ("session.pin", r#"{"sessionId":"claude-1"}"#, "SessionPin"),
        ("session.unpin", "{}", "SessionUnpin"),
        (
            "session.park",
            r#"{"sessionId":"claude-1","until":"2027-01-04"}"#,
            "SessionPark",
        ),
        (
            "session.unpark",
            r#"{"sessionId":"claude-1"}"#,
            "SessionUnpark",
        ),
        (
            "session.set_always_on",
            r#"{"sessionId":"claude-1","alwaysOn":false}"#,
            "SessionSetAlwaysOn",
        ),
        (
            "nudge.post",
            r#"{"text":"Back to the review"}"#,
            "NudgePost",
        ),
        ("nudge.clear", "{}", "NudgeClear"),
        (
            "focus.enter",
            r#"{"sessionIds":["claude-1","shell-2"]}"#,
            "FocusEnter",
        ),
        ("focus.exit", "{}", "FocusExit"),
        (
            "session.visits",
            r#"{"sinceMs":1795712000000,"limit":50}"#,
            "SessionVisits",
        ),
        (
            "session.send_input",
            r#"{"sessionId":"shell-1","text":"status","appendEnter":false}"#,
            "SessionSendInput",
        ),
        (
            "session.get_text",
            r#"{"sessionId":"shell-1","lines":100}"#,
            "SessionGetText",
        ),
        (
            "session.rename",
            r#"{"sessionId":"shell-1","name":"Build"}"#,
            "SessionRename",
        ),
        (
            "session.set_worktree",
            r#"{"sessionId":"shell-1","worktreePath":"/work/agtk-fix"}"#,
            "SessionSetWorktree",
        ),
        (
            "session.close",
            r#"{"sessionId":"shell-1","allowMissing":true}"#,
            "SessionClose",
        ),
        (
            "session.restart",
            r#"{"sessionId":"claude-1"}"#,
            "SessionRestart",
        ),
        ("session.fork", r#"{"sessionId":"claude-1"}"#, "SessionFork"),
        (
            "session.open_magit",
            r#"{"sessionId":"shell-1"}"#,
            "SessionOpenMagit",
        ),
        (
            "session.open_branch_review",
            r#"{"sessionId":"shell-1"}"#,
            "SessionOpenBranchReview",
        ),
    ];

    for (method, params, expected_variant) in cases {
        let wire = format!(r#"{{"version":1,"id":"req","method":"{method}","params":{params}}}"#);
        let request = decode_request(wire.as_bytes()).expect(method);
        assert_eq!(request.command.method(), method, "{expected_variant}");
    }
}

#[test]
fn provider_commands_are_bounded_and_typed() {
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"agent.list","params":{}}"#)
            .unwrap()
            .command,
        ControlCommand::AgentList(AgentListParams {
            limit: 100,
            max_age_days: 90,
        })
    );
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"agent.preview","params":{"provider":"codex","providerSessionId":"codex-1"}}"#)
            .unwrap()
            .command,
        ControlCommand::AgentPreview(AgentPreviewParams {
            provider: AgentProvider::Codex,
            provider_session_id: "codex-1".to_owned(),
            max_messages: 40,
        })
    );
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"agent.restore","params":{"provider":"claude","providerSessionId":"claude-1","cwd":"/work/agtk","name":"Recovered"}}"#)
            .unwrap()
            .command,
        ControlCommand::AgentRestore(AgentRestoreParams {
            provider: AgentProvider::Claude,
            provider_session_id: "claude-1".to_owned(),
            cwd: Some("/work/agtk".into()),
            project_root: None,
            worktree_path: None,
            name: Some("Recovered".to_owned()),
        })
    );
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"session.set_state","params":{"sessionId":"claude-1","state":"waiting"}}"#)
            .unwrap()
            .command,
        ControlCommand::SessionSetState(SessionSetStateParams {
            session_id: "claude-1".to_owned(),
            state: AgentSignalState::Waiting,
            conversation_id: None,
            prompt: None,
            prompt_id: None,
            last_message: None,
            has_background_work: false,
            takes_note: false,
        })
    );
    // A hook-reported prompt is kept as sent, minus surrounding whitespace.
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"session.set_state","params":{"sessionId":"claude-1","state":"busy","conversationId":"a3030a89","prompt":" fix the build\nthen test "}}"#)
            .unwrap()
            .command,
        ControlCommand::SessionSetState(SessionSetStateParams {
            session_id: "claude-1".to_owned(),
            state: AgentSignalState::Busy,
            conversation_id: Some("a3030a89".to_owned()),
            prompt: Some("fix the build\nthen test".to_owned()),
            prompt_id: None,
            last_message: None,
            has_background_work: false,
            takes_note: false,
        })
    );
    assert_eq!(
        decode_request(br#"{"version":1,"id":"agent","method":"session.set_state","params":{"sessionId":"claude-1","state":"busy","prompt":"  "}}"#)
            .unwrap()
            .command,
        ControlCommand::SessionSetState(SessionSetStateParams {
            session_id: "claude-1".to_owned(),
            state: AgentSignalState::Busy,
            conversation_id: None,
            prompt: None,
            prompt_id: None,
            last_message: None,
            has_background_work: false,
            takes_note: false,
        })
    );

    for invalid in [
        br#"{"version":1,"id":"agent","method":"agent.list","params":{"limit":0}}"#.as_slice(),
        br#"{"version":1,"id":"agent","method":"agent.preview","params":{"provider":"codex","providerSessionId":"bad id"}}"#.as_slice(),
        br#"{"version":1,"id":"agent","method":"agent.preview","params":{"provider":"codex","providerSessionId":"ok","maxMessages":101}}"#.as_slice(),
        br#"{"version":1,"id":"agent","method":"agent.restore","params":{"provider":"claude","providerSessionId":"ok","cwd":"relative"}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn worktree_operations_have_typed_guarded_parameters() {
    let list = decode_request(br#"{"version":1,"id":"wt","method":"worktree.list","params":{"projectRoot":"/work/agtk"}}"#)
        .expect("decode list");
    assert_eq!(
        list.command,
        ControlCommand::WorktreeList(WorktreeListParams {
            project_root: "/work/agtk".into(),
        })
    );

    let create = decode_request(br#"{"version":1,"id":"wt","method":"worktree.create","params":{"projectRoot":"/work/agtk","branch":"native-ui","baseBranch":"main","purpose":"Build native UI"}}"#)
        .expect("decode create");
    assert_eq!(
        create.command,
        ControlCommand::WorktreeCreate(WorktreeCreateParams {
            project_root: "/work/agtk".into(),
            branch: "native-ui".to_owned(),
            base_branch: Some("main".to_owned()),
            purpose: "Build native UI".to_owned(),
        })
    );

    let reap = decode_request(br#"{"version":1,"id":"wt","method":"worktree.reap","params":{"path":"/work/agtk-ui","expectedHead":"0123456789abcdef","expectedStatusHash":"abcdef","deleteBranch":"force"}}"#)
        .expect("decode reap");
    assert_eq!(
        reap.command,
        ControlCommand::WorktreeReap(WorktreeReapParams {
            path: "/work/agtk-ui".into(),
            expected_head: "0123456789abcdef".to_owned(),
            expected_status_hash: "abcdef".to_owned(),
            delete_branch: DeleteBranch::Force,
        })
    );

    for invalid in [
        br#"{"version":1,"id":"wt","method":"worktree.list","params":{"projectRoot":"relative"}}"#.as_slice(),
        br#"{"version":1,"id":"wt","method":"worktree.create","params":{"projectRoot":"/work/agtk","branch":"Bad_Branch","purpose":"work"}}"#.as_slice(),
        br#"{"version":1,"id":"wt","method":"worktree.create","params":{"projectRoot":"/work/agtk","branch":"good-branch","purpose":""}}"#.as_slice(),
        br#"{"version":1,"id":"wt","method":"worktree.reap","params":{"path":"relative","expectedHead":"abc","expectedStatusHash":"def","deleteBranch":"auto"}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn project_updates_require_an_absolute_root_and_one_change() {
    let request = decode_request(br#"{"version":1,"id":"project","method":"project.set","params":{"root":"/work/agtk","isPinned":true,"isCollapsed":false}}"#)
        .expect("decode project update");
    assert_eq!(
        request.command,
        ControlCommand::ProjectSet(ProjectSetParams {
            root: "/work/agtk".into(),
            is_pinned: Some(true),
            is_collapsed: Some(false),
        })
    );

    for invalid in [
        br#"{"version":1,"id":"project","method":"project.set","params":{"root":"relative","isPinned":true}}"#.as_slice(),
        br#"{"version":1,"id":"project","method":"project.set","params":{"root":"/work/agtk"}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn project_removal_requires_an_absolute_root() {
    let request = decode_request(
        br#"{"version":1,"id":"project","method":"project.remove","params":{"root":"/work/agtk"}}"#,
    )
    .expect("decode project removal");
    assert_eq!(
        request.command,
        ControlCommand::ProjectRemove(ProjectRemoveParams {
            root: "/work/agtk".into(),
        })
    );

    for invalid in [
        br#"{"version":1,"id":"project","method":"project.remove","params":{"root":"relative"}}"#
            .as_slice(),
        br#"{"version":1,"id":"project","method":"project.remove","params":{}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn shortcut_updates_decode_to_typed_commands() {
    let request = decode_request(br#"{"version":1,"id":"key","method":"shortcut.set","params":{"action":"toggle-sidebar","accelerator":"<Alt>b"}}"#)
        .expect("decode shortcut update");
    assert_eq!(
        request.command,
        ControlCommand::ShortcutSet(ShortcutSetParams {
            action: ShortcutAction::ToggleSidebar,
            accelerator: Some("<Alt>b".to_owned()),
            reset: false,
        })
    );
    let reset = decode_request(br#"{"version":1,"id":"key","method":"shortcut.set","params":{"action":"toggle-sidebar","reset":true}}"#)
        .expect("decode shortcut reset");
    assert_eq!(
        reset.command,
        ControlCommand::ShortcutSet(ShortcutSetParams {
            action: ShortcutAction::ToggleSidebar,
            accelerator: None,
            reset: true,
        })
    );

    for invalid in [
        br#"{"version":1,"id":"key","method":"shortcut.set","params":{"action":"toggle-sidebar"}}"#.as_slice(),
        br#"{"version":1,"id":"key","method":"shortcut.set","params":{"action":"toggle-sidebar","accelerator":"x","reset":true}}"#.as_slice(),
        br#"{"version":1,"id":"key","method":"shortcut.set","params":{"action":"missing","reset":true}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn state_hook_updates_default_to_the_states_that_need_someone() {
    let request = decode_request(br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":"notify-send done"}}"#)
        .expect("decode state hook update");
    assert_eq!(
        request.command,
        ControlCommand::StateHookSet(StateHookSetParams {
            command: Some("notify-send done".to_owned()),
            states: vec![AgentSignalState::Ready, AgentSignalState::Waiting],
        })
    );
    let clear = decode_request(
        br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":null}}"#,
    )
    .expect("decode state hook removal");
    assert!(matches!(
        clear.command,
        ControlCommand::StateHookSet(StateHookSetParams { command: None, .. })
    ));
    assert_eq!(
        decode_request(br#"{"version":1,"id":"hook","method":"state_hook.get","params":{}}"#)
            .expect("decode state hook read")
            .command,
        ControlCommand::StateHookGet
    );

    for invalid in [
        br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":"  "}}"#.as_slice(),
        br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":"x","states":[]}}"#.as_slice(),
        br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":"x","states":["ready","ready"]}}"#.as_slice(),
        br#"{"version":1,"id":"hook","method":"state_hook.set","params":{"command":"x","states":["exited"]}}"#.as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn appearance_updates_decode_to_a_typed_additive_command() {
    let request = decode_request(br#"{"version":1,"id":"theme","method":"appearance.set","params":{"theme":"tokyo-night","followSystem":true,"font":"Iosevka 12","uiFontSize":15}}"#)
        .expect("decode appearance update");
    assert_eq!(
        request.command,
        ControlCommand::AppearanceSet(AppearanceSetParams {
            theme: Some(ThemeKey::TokyoNight),
            follow_system: Some(true),
            font: Some("Iosevka 12".to_owned()),
            ui_font_size: Some(15),
            reader_font_size: None,
            viewer_font_size: None,
            pinned_font_size: None,
        })
    );
    assert_eq!(
        decode_request(br#"{"version":1,"id":"theme","method":"appearance.set","params":{"pinnedFontSize":9}}"#)
            .expect("decode the pinned font size")
            .command,
        ControlCommand::AppearanceSet(AppearanceSetParams {
            pinned_font_size: Some(9),
            ..AppearanceSetParams::default()
        })
    );

    for invalid in [
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{}}"#.as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"theme":"missing"}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"font":""}}"#.as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"uiFontSize":25}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"readerFontSize":8}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"readerFontSize":33}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"viewerFontSize":7}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"viewerFontSize":49}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"pinnedFontSize":5}}"#
            .as_slice(),
        br#"{"version":1,"id":"theme","method":"appearance.set","params":{"pinnedFontSize":33}}"#
            .as_slice(),
    ] {
        assert_eq!(
            decode_request(invalid).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}

#[test]
fn requests_over_one_mibibyte_are_rejected_before_json_parsing() {
    let bytes = vec![b'x'; 1024 * 1024 + 1];

    let error = decode_request(&bytes).expect_err("reject oversized request");

    assert_eq!(error.code, ErrorCode::RequestTooLarge);
}

#[test]
fn custom_sessions_require_an_explicit_command() {
    let error = decode_request(
        br#"{"version":1,"id":"req","method":"session.create","params":{"kind":"custom"}}"#,
    )
    .expect_err("reject custom session without a command");

    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn create_session_preserves_typed_provider_kind() {
    let request = decode_request(
        br#"{"version":1,"id":"req","method":"session.create","params":{"kind":"codex","cwd":"/tmp"}}"#,
    )
    .expect("decode Codex session");

    let ControlCommand::SessionCreate(params) = request.command else {
        panic!("expected session.create");
    };
    assert_eq!(params.kind, SessionKind::Codex);
}

#[test]
fn response_envelopes_are_stable_and_exclusive() {
    let success = ControlResponse::success("req-1", json!({ "selectedSessionId": "shell-1" }));
    assert_eq!(
        encode_response(&success).expect("encode success"),
        r#"{"version":1,"id":"req-1","result":{"selectedSessionId":"shell-1"}}
"#
    );

    let failure = ControlResponse::failure(
        "req-2",
        ErrorCode::SessionNotFound,
        "No session exists with that ID",
        Some(json!({ "sessionId": "missing" })),
    );
    assert_eq!(
        encode_response(&failure).expect("encode failure"),
        r#"{"version":1,"id":"req-2","error":{"code":"SESSION_NOT_FOUND","message":"No session exists with that ID","details":{"sessionId":"missing"}}}
"#
    );

    assert_eq!(
        decode_response(
            br#"{"version":1,"id":"req-2","error":{"code":"SESSION_NOT_FOUND","message":"No session exists with that ID","details":{"sessionId":"missing"}}}"#
        )
        .expect("decode failure response"),
        failure
    );
}

#[test]
fn response_rejects_result_and_error_in_the_same_envelope() {
    let error = decode_response(
        br#"{"version":1,"id":"req","result":{},"error":{"code":"INTERNAL_ERROR","message":"broken"}}"#,
    )
    .expect_err("reject ambiguous response");

    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[test]
fn response_body_is_available_without_reparsing_json() {
    let response = decode_response(br#"{"version":1,"id":"req","result":{"ok":true}}"#)
        .expect("decode success response");

    assert_eq!(response.body, ResponseBody::Success(json!({ "ok": true })));
}

#[test]
fn provider_session_ids_cannot_pass_as_agent_flags() {
    for id in [
        "--dangerously-skip-permissions",
        "-c",
        "../log",
        "a b",
        "a;b",
    ] {
        let request = json!({
            "version": 1,
            "id": "agent",
            "method": "agent.restore",
            "params": {"provider": "claude", "providerSessionId": id},
        });
        let error = decode_request(request.to_string().as_bytes()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams, "{id}");
    }
    let uuid = "0199a2b3-c4d5-7e6f-8091-a2b3c4d5e6f7";
    let request = json!({
        "version": 1,
        "id": "agent",
        "method": "agent.restore",
        "params": {"provider": "codex", "providerSessionId": uuid},
    });
    assert!(decode_request(request.to_string().as_bytes()).is_ok());
}

#[test]
fn brief_posts_are_validated_and_round_trip() {
    let request = encode_request(&agtk::control::ControlRequest {
        version: PROTOCOL_VERSION,
        origin_session_id: None,
        id: "req".to_owned(),
        command: ControlCommand::BriefPost(agtk::brief::BriefPostParams {
            items: vec![agtk::brief::BriefItemInput {
                id: "gmail:abc".to_owned(),
                section: "Mail".to_owned(),
                text: "Invoice".to_owned(),
                link: Some("https://mail.google.com/mail/u/0/#inbox/abc".to_owned()),
                session: None,
                timestamp: Some("2026-12-14T14:30".to_owned()),
            }],
            replace_sections: vec!["Mail".to_owned()],
            retire_ids: vec!["gmail:old".to_owned()],
            unhide_ids: vec!["gmail:hidden".to_owned()],
            clear_comments: vec![agtk::brief::BriefCommentClear {
                id: "gmail:commented".to_owned(),
                commented_at: 5_000,
            }],
            links: Some(vec![agtk::brief::BriefLink {
                label: "Calendar".to_owned(),
                url: "https://calendar.google.com/".to_owned(),
            }]),
        }),
    })
    .unwrap();
    let decoded = decode_request(request.as_bytes()).unwrap();
    let ControlCommand::BriefPost(params) = decoded.command else {
        panic!("not a brief post: {decoded:?}");
    };
    assert_eq!(
        params.items[0].timestamp.as_deref(),
        Some("2026-12-14T14:30")
    );
    assert_eq!(params.retire_ids, ["gmail:old"]);
    assert_eq!(params.unhide_ids, ["gmail:hidden"]);
    assert_eq!(params.clear_comments[0].commented_at, 5_000);

    for params in [
        r#"{"items":[{"id":"a","section":"Today","text":"A"},{"id":"a","section":"Today","text":"B"}]}"#,
        r#"{"items":[{"id":"a","section":"Today","text":"A","link":"javascript:alert(1)"}]}"#,
        r#"{"items":[{"id":"a","section":"Today","text":"A","extra":true}]}"#,
        r#"{"replaceSections":[""]}"#,
        // Only the panel writes comments, and a clear must name the one it read.
        r#"{"items":[{"id":"a","section":"Today","text":"A","comment":"mine"}]}"#,
        r#"{"clearComments":["a"]}"#,
        r#"{"clearComments":[{"id":"a"}]}"#,
        r#"{"clearComments":[{"id":"","commentedAt":1}]}"#,
        r#"{"links":[{"label":"Mail","url":"mailto:me@example.com"}]}"#,
        r#"{"links":[{"label":"","url":"https://calendar.google.com/"}]}"#,
    ] {
        let wire = format!(r#"{{"version":1,"id":"req","method":"brief.post","params":{params}}}"#);
        let error = decode_request(wire.as_bytes()).expect_err(params);
        assert_eq!(error.code, ErrorCode::InvalidParams, "{params}");
    }
    let error =
        decode_request(br#"{"version":1,"id":"req","method":"brief.get","params":{"all":true}}"#)
            .expect_err("brief.get takes no parameters");
    assert_eq!(error.code, ErrorCode::InvalidParams);
}

#[test]
fn session_visits_default_to_the_latest_200_and_bound_the_limit() {
    let decode = |params: &str| {
        decode_request(
            format!(r#"{{"version":1,"id":"visits","method":"session.visits","params":{params}}}"#)
                .as_bytes(),
        )
    };
    assert_eq!(
        decode("{}").unwrap().command,
        ControlCommand::SessionVisits(SessionVisitsParams {
            since_ms: 0,
            limit: 200,
        })
    );
    assert_eq!(
        decode(r#"{"sinceMs":7,"limit":1000}"#).unwrap().command,
        ControlCommand::SessionVisits(SessionVisitsParams {
            since_ms: 7,
            limit: 1000,
        })
    );
    for invalid in [
        r#"{"limit":0}"#,
        r#"{"limit":1001}"#,
        r#"{"sinceMs":-1}"#,
        r#"{"since":7}"#,
    ] {
        assert_eq!(
            decode(invalid).unwrap_err().code,
            ErrorCode::InvalidParams,
            "{invalid}"
        );
    }
}

#[test]
fn focus_mode_needs_one_to_two_hundred_valid_session_ids() {
    let decode = |params: serde_json::Value| {
        decode_request(
            json!({"version":1,"id":"focus","method":"focus.enter","params":params})
                .to_string()
                .as_bytes(),
        )
    };
    let many = (0..200).map(|n| format!("shell-{n}")).collect::<Vec<_>>();
    assert!(decode(json!({ "sessionIds": many })).is_ok());
    assert!(decode(json!({"sessionIds":["shell-1"],"windowName":"Billing"})).is_ok());
    let too_many = (0..201).map(|n| format!("shell-{n}")).collect::<Vec<_>>();
    for invalid in [
        json!({}),
        json!({"sessionIds":[]}),
        json!({"sessionIds":[""]}),
        json!({ "sessionIds": too_many }),
        json!({"sessionIds":["shell-1"],"active":true}),
    ] {
        assert_eq!(
            decode(invalid.clone()).unwrap_err().code,
            ErrorCode::InvalidParams,
            "{invalid}"
        );
    }
}

#[test]
fn a_nudge_needs_a_short_text() {
    let decode = |params: serde_json::Value| {
        decode_request(
            json!({"version":1,"id":"nudge","method":"nudge.post","params":params})
                .to_string()
                .as_bytes(),
        )
    };
    assert!(decode(json!({"text":"é".repeat(300)})).is_ok());
    for invalid in [
        json!({}),
        json!({"text":""}),
        json!({"text":"  \n "}),
        json!({"text":"x".repeat(301)}),
        json!({"text":"hi","urgent":true}),
    ] {
        assert_eq!(
            decode(invalid.clone()).unwrap_err().code,
            ErrorCode::InvalidParams,
            "{invalid}"
        );
    }
}

#[test]
fn a_message_to_a_manager_has_text_and_a_limit() {
    let decode = |text: &str| {
        let request = serde_json::json!({
            "version": 1,
            "id": "agent",
            "method": "session.message_manager",
            "params": {"text": text},
        });
        decode_request(request.to_string().as_bytes())
    };
    assert!(decode(&"é".repeat(4_000)).is_ok());
    for refused in ["", " \n ", &"x".repeat(4_001)] {
        assert_eq!(decode(refused).unwrap_err().code, ErrorCode::InvalidParams);
    }
}

#[test]
fn a_wait_and_a_park_take_a_time_that_can_be_read() {
    let decode = |method: &str, params: serde_json::Value| {
        let request = serde_json::json!({
            "version": 1, "id": "agent", "method": method, "params": params,
        });
        decode_request(request.to_string().as_bytes()).map(|request| request.command)
    };
    for method in ["session.set_waiting_on_others", "session.park"] {
        for until in [
            "2027-01-04",
            "2027-01-04T09:30",
            "2027-01-04T09:30:00+01:00",
        ] {
            let params = serde_json::json!({"sessionId":"claude-1","until":until});
            assert!(decode(method, params).is_ok(), "{method} {until}");
        }
        for until in ["", "tomorrow", "09:30"] {
            let params = serde_json::json!({"sessionId":"claude-1","until":until});
            let error = decode(method, params).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidParams, "{method} {until}");
        }
    }
    for refused in [
        serde_json::json!({"sessionId":"claude-1","awaitedSessionId":"claude-1"}),
        serde_json::json!({"sessionId":"claude-1","waiting":false,"until":"2027-01-04"}),
    ] {
        let error = decode("session.set_waiting_on_others", refused).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams);
    }
}

#[test]
fn an_ask_needs_enough_to_decide_on() {
    let decode = |method: &str, params: serde_json::Value| {
        let request = serde_json::json!({
            "version": 1, "id": "agent", "method": method, "params": params,
        });
        decode_request(request.to_string().as_bytes()).map(|request| request.command)
    };
    let ask = |params: serde_json::Value| decode("session.ask_user", params);
    let full = serde_json::json!({
        "sessionId":"claude-1", "title":" May the PRs\n open? ", "about":" Two PRs.\n\n- One ",
        "advice":"Yes", "ifYes":"They open", "ifNo":"  ",
        "links":[{"label":"PR 7","url":"https://example.org/7"},{"label":"Notes","url":"/tmp/n.md"}],
        "tickets":["250582"],
        "suggestedAnswers":[
            {"text":" Yes,\n both ","result":" They open. ","isAdvised":true},
            {"text":"Only the first","result":" "}
        ]
    });
    let ControlCommand::SessionAskUser(params) = ask(full.clone()).unwrap() else {
        panic!("not an ask");
    };
    assert_eq!(params.title.as_deref(), Some("May the PRs open?"));
    assert_eq!(params.about.as_deref(), Some("Two PRs.\n\n- One"));
    // An agent from before there were suggested answers still gives these.
    assert_eq!(params.if_yes.as_deref(), Some("They open"));
    assert_eq!(params.if_no, None);
    let answers = params.suggested_answers.unwrap();
    assert_eq!(answers[0].text, "Yes, both");
    assert_eq!(answers[0].result.as_deref(), Some("They open."));
    assert!(answers[0].is_advised);
    assert_eq!(answers[1].result, None);

    // Without context the user would have to read the conversation back.
    let refused = ask(serde_json::json!({"sessionId":"claude-1","title":"Merge it?"}));
    let error = refused.unwrap_err();
    assert!(error.message.contains("needs about"), "{}", error.message);
    // One that is known already keeps what it had.
    let again = serde_json::json!({"sessionId":"claude-1","askId":"ask-7"});
    assert!(ask(again).is_ok());

    for (field, value) in [
        ("title", serde_json::json!("x".repeat(201))),
        ("about", serde_json::json!("x".repeat(4_001))),
        (
            "links",
            serde_json::json!([{"label":"PR","url":"javascript:1"}]),
        ),
        (
            "links",
            serde_json::json!([{"label":"","url":"https://example.org"}]),
        ),
        ("tickets", serde_json::json!(["two words"])),
        ("suggestedAnswers", serde_json::json!([{"text":" "}])),
        (
            "suggestedAnswers",
            serde_json::json!([{"text":"x".repeat(81)}]),
        ),
        (
            "suggestedAnswers",
            serde_json::json!([{"text":"Yes","result":"x".repeat(601)}]),
        ),
        (
            "suggestedAnswers",
            serde_json::json!([{"text":"Yes"},{"text":" Yes"}]),
        ),
        (
            "suggestedAnswers",
            serde_json::json!([{"text":"A","isAdvised":true},{"text":"B","isAdvised":true}]),
        ),
        (
            "suggestedAnswers",
            serde_json::json!([{"text":"1"},{"text":"2"},{"text":"3"},{"text":"4"},{"text":"5"}]),
        ),
        ("askId", serde_json::json!("not an id")),
    ] {
        let mut params = full.clone();
        params[field] = value;
        let error = ask(params).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidParams, "{field}");
    }
    let none = serde_json::json!({"sessionId":"claude-1","askIds":[]});
    assert!(decode("session.close_asks", none).is_err());
}

#[test]
fn a_turn_report_has_a_question_only_when_it_asks_one() {
    let decode = |params: serde_json::Value| {
        let request = serde_json::json!({
            "version": 1,
            "id": "agent",
            "method": "session.report_turn_end",
            "params": params,
        });
        decode_request(request.to_string().as_bytes()).map(|request| request.command)
    };
    let report = |outcome: TurnOutcome, question: Option<&str>| {
        ControlCommand::SessionReportTurnEnd(SessionReportTurnEndParams {
            session_id: "claude-1".to_owned(),
            outcome,
            question: question.map(str::to_owned),
        })
    };
    for (outcome, question, expected) in [
        (
            "question",
            Some(" Merge PR 7\n now? "),
            report(TurnOutcome::Question, Some("Merge PR 7 now?")),
        ),
        ("done", None, report(TurnOutcome::Done, None)),
        ("read", None, report(TurnOutcome::Read, None)),
        ("none", None, report(TurnOutcome::None, None)),
    ] {
        let mut params = serde_json::json!({"sessionId":"claude-1","outcome":outcome});
        if let Some(question) = question {
            params["question"] = question.into();
        }
        assert_eq!(decode(params).unwrap(), expected);
    }
    for refused in [
        serde_json::json!({"sessionId":"claude-1","outcome":"question"}),
        serde_json::json!({"sessionId":"claude-1","outcome":"question","question":"  "}),
        serde_json::json!({"sessionId":"claude-1","outcome":"question","question":"x".repeat(201)}),
        serde_json::json!({"sessionId":"claude-1","outcome":"done","question":"Merge it?"}),
    ] {
        assert_eq!(decode(refused).unwrap_err().code, ErrorCode::InvalidParams);
    }
    assert!(decode(serde_json::json!({"sessionId":"claude-1","outcome":"waiting"})).is_err());
}

#[test]
fn a_waiting_on_others_report_is_one_short_line_and_can_be_taken_back() {
    let decode = |params: serde_json::Value| {
        let request = serde_json::json!({
            "version": 1,
            "id": "agent",
            "method": "session.set_waiting_on_others",
            "params": params,
        });
        decode_request(request.to_string().as_bytes()).map(|request| request.command)
    };
    let report = |waiting: bool, reason: Option<&str>| {
        ControlCommand::SessionSetWaitingOnOthers(SessionSetWaitingOnOthersParams {
            session_id: "claude-1".to_owned(),
            waiting,
            reason: reason.map(str::to_owned),
            until: None,
            awaited_session_id: None,
        })
    };
    let cases = [
        (
            serde_json::json!({"sessionId":"claude-1"}),
            report(true, None),
        ),
        (
            serde_json::json!({"sessionId":"claude-1","reason":" review of\n PR 7 "}),
            report(true, Some("review of PR 7")),
        ),
        (
            serde_json::json!({"sessionId":"claude-1","reason":" "}),
            report(true, None),
        ),
        (
            serde_json::json!({"sessionId":"claude-1","waiting":false}),
            report(false, None),
        ),
    ];
    for (params, expected) in cases {
        assert_eq!(decode(params).unwrap(), expected);
    }
    for refused in [
        serde_json::json!({"sessionId":"claude-1","reason":"x".repeat(121)}),
        serde_json::json!({"sessionId":"claude-1","waiting":false,"reason":"review"}),
        serde_json::json!({"reason":"review"}),
    ] {
        assert!(decode(refused).is_err());
    }
}
