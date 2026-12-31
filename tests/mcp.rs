use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;

use agtk::ask::{AskLink, SuggestedAnswer};
use agtk::brief::{BriefCommentClear, BriefItemInput, BriefLink, BriefPostParams, BriefSession};
use agtk::control::{
    ClaudePresetApplyParams, ControlCommand, CreateSessionParams, FocusEnterParams,
    NudgePostParams, PrListParams, SendInputParams, SessionAskUserParams, SessionCloseAsksParams,
    SessionIdParams, SessionKind, SessionMessageManagerParams, SessionNotifyWhenDoneParams,
    SessionParkParams, SessionReportTurnEndParams, SessionSetAlwaysOnParams,
    SessionSetWaitingOnOthersParams, SessionVisitsParams, SetSessionWorktreeParams, TurnOutcome,
    WorktreeCreateParams,
};
use agtk::mcp::{ControlBackend, McpServer};
use agtk::providers::{AgentProvider, DiscoveryRoots, ProviderDiscovery};
use serde_json::{Value, json};

#[derive(Default)]
struct MockBackend {
    calls: RefCell<Vec<ControlCommand>>,
    results: RefCell<VecDeque<Result<Value, String>>>,
}

impl ControlBackend for MockBackend {
    fn call(&self, command: ControlCommand) -> Result<Value, String> {
        self.calls.borrow_mut().push(command);
        self.results
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Ok(json!({"ok":true})))
    }
}

fn request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

#[test]
fn legacy_initialize_and_tool_listing_are_compatible_and_deterministic() {
    let mut server = McpServer::new(MockBackend::default());
    let initialized = server
        .handle(request(
            1,
            "initialize",
            json!({
                "protocolVersion":"2025-11-25",
                "capabilities":{},
                "clientInfo":{"name":"test","version":"1"}
            }),
        ))
        .unwrap();
    assert_eq!(initialized["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(initialized["result"]["capabilities"]["tools"], json!({}));

    let listed = server.handle(request(2, "tools/list", json!({}))).unwrap();
    let names = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "list_sessions",
            "send_input",
            "snapshot",
            "spawn_shell",
            "launch_agent",
            "fork_session",
            "select_session",
            "pin_session",
            "park_session",
            "unpark_session",
            "set_always_on",
            "unpin_session",
            "enter_focus_mode",
            "exit_focus_mode",
            "list_session_visits",
            "post_nudge",
            "clear_nudge",
            "open_diff",
            "open_file",
            "open_board",
            "kill_session",
            "rename_session",
            "set_session_worktree",
            "open_magit",
            "open_branch_review",
            "list_agent_sessions",
            "preview_agent_session",
            "restore_agent_session",
            "worktree_list",
            "worktree_create",
            "worktree_reap",
            "worktree_context",
            "list_pull_requests",
            "acknowledge_pull_request",
            "set_auto_review",
            "launch_pr_review",
            "list_claude_presets",
            "set_claude_presets",
            "apply_claude_preset",
            "post_brief",
            "get_brief",
            "inspect_ui",
            "capture_ui",
            "set_session_state",
            "set_waiting_on_others",
            "ask_user",
            "close_asks",
            "report_turn_end",
            "notify_when_done",
            "message_manager",
        ]
    );
}

#[test]
fn modern_discovery_and_tool_results_include_required_result_shape() {
    let mut server = McpServer::new(MockBackend::default());
    let meta = json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}
        }
    });
    let discovered = server
        .handle(request(1, "server/discover", meta.clone()))
        .unwrap();
    assert_eq!(discovered["result"]["resultType"], "complete");
    assert!(
        discovered["result"]["supportedVersions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|version| version == "2026-07-28")
    );

    let listed = server.handle(request(2, "tools/list", meta)).unwrap();
    assert_eq!(listed["result"]["resultType"], "complete");
    assert_eq!(listed["result"]["ttlMs"], 300_000);
    assert_eq!(listed["result"]["cacheScope"], "public");
}

#[test]
fn listed_sessions_carry_the_last_agent_message_from_the_log() {
    let fixture = tempfile::tempdir().unwrap();
    let claude = fixture.path().join("claude");
    fs::create_dir_all(claude.join("projects/demo")).unwrap();
    fs::write(
        claude.join("projects/demo/conversation-1.jsonl"),
        format!(
            "{}\n",
            json!({"type":"assistant","timestamp":"2026-10-20T12:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"All tests pass."}]}})
        ),
    )
    .unwrap();
    let backend = MockBackend::default();
    backend.results.borrow_mut().push_back(Ok(json!({
        "sessions":[
            {"id":"claude-1","kind":"claude","state":"ready","conversationId":"conversation-1"},
            {"id":"claude-2","kind":"claude","state":"busy","conversationId":"conversation-2"},
            {"id":"shell-1","kind":"shell","state":"running","conversationId":null}
        ],
        "selectedSessionId":null,
        "attention":{"count":1}
    })));
    let discovery = ProviderDiscovery::new(
        DiscoveryRoots {
            claude_config_dir: claude,
            codex_home_dir: fixture.path().join("codex"),
        },
        50,
        90 * 24 * 60 * 60 * 1_000,
    );
    let mut server = McpServer::new(backend).with_discovery(discovery);
    let response = server
        .handle(request(
            7,
            "tools/call",
            json!({"name":"list_sessions","arguments":{}}),
        ))
        .unwrap();
    let sessions = &response["result"]["structuredContent"]["sessions"];
    assert_eq!(sessions[0]["lastAgentMessage"], "All tests pass.");
    assert_eq!(sessions[0]["lastAgentMessageAt"], 1_792_497_600_000_u64);
    for session in [&sessions[1], &sessions[2]] {
        assert_eq!(session["lastAgentMessage"], Value::Null);
        assert_eq!(session["lastAgentMessageAt"], Value::Null);
    }
}

#[test]
fn send_input_maps_to_the_typed_local_control_protocol() {
    let backend = MockBackend::default();
    backend
        .results
        .borrow_mut()
        .push_back(Ok(json!({"bytesWritten":6})));
    let mut server = McpServer::new(backend);
    let response = server
        .handle(request(
            7,
            "tools/call",
            json!({
                "name":"send_input",
                "arguments":{"sessionId":"session-1","text":"hello","appendEnter":true}
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(response["result"]["structuredContent"]["bytesWritten"], 6);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [ControlCommand::SessionSendInput(SendInputParams {
            session_id: "session-1".to_owned(),
            text: "hello".to_owned(),
            append_enter: true,
        })]
    );
}

#[test]
fn spawning_a_shell_passes_its_initial_command_as_input() {
    let mut server = McpServer::new(MockBackend::default());
    let response = server
        .handle(request(
            8,
            "tools/call",
            json!({
                "name":"spawn_shell",
                "arguments":{"cwd":"/work/agtk","initialCommand":"cargo test"}
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [ControlCommand::SessionCreate(CreateSessionParams {
            kind: SessionKind::Shell,
            command: None,
            args: Vec::new(),
            cwd: Some("/work/agtk".into()),
            name: None,
            project_root: None,
            worktree_path: None,
            initial_input: Some("cargo test".to_owned()),
            independent: false,
        })]
    );
}

#[test]
fn forking_a_session_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    let response = server
        .handle(request(
            8,
            "tools/call",
            json!({"name":"fork_session","arguments":{"sessionId":"claude-1"}}),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [ControlCommand::SessionFork(SessionIdParams {
            session_id: "claude-1".to_owned(),
        })]
    );
}

#[test]
fn pinning_and_unpinning_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name, arguments) in [
        (8, "pin_session", json!({"sessionId":"claude-1"})),
        (9, "unpin_session", json!({})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::SessionPin(SessionIdParams {
                session_id: "claude-1".to_owned(),
            }),
            ControlCommand::SessionUnpin,
        ]
    );
}

#[test]
fn keeping_a_session_always_on_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, arguments) in [
        (8, json!({"sessionId":"claude-1"})),
        (9, json!({"sessionId":"claude-1","alwaysOn":false})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":"set_always_on","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let set = |always_on| {
        ControlCommand::SessionSetAlwaysOn(SessionSetAlwaysOnParams {
            session_id: "claude-1".to_owned(),
            always_on,
        })
    };
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [set(true), set(false)]
    );
}

#[test]
fn parking_and_unparking_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name) in [(8, "park_session"), (9, "unpark_session")] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":{"sessionId":"claude-1"}}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let session = || SessionIdParams {
        session_id: "claude-1".to_owned(),
    };
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::SessionPark(SessionParkParams {
                session_id: "claude-1".to_owned(),
                until: None
            }),
            ControlCommand::SessionUnpark(session()),
        ]
    );
}

#[test]
fn reporting_how_a_turn_ended_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, arguments) in [
        (
            8,
            json!({"sessionId":"claude-1","outcome":"question","question":"Merge it?"}),
        ),
        (9, json!({"sessionId":"claude-1","outcome":"done"})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":"report_turn_end","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let report = |outcome, question: Option<&str>| {
        ControlCommand::SessionReportTurnEnd(SessionReportTurnEndParams {
            session_id: "claude-1".to_owned(),
            outcome,
            question: question.map(str::to_owned),
        })
    };
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            report(TurnOutcome::Question, Some("Merge it?")),
            report(TurnOutcome::Done, None),
        ]
    );
}

#[test]
fn asks_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name, arguments) in [
        (
            10,
            "ask_user",
            json!({
                "sessionId":"claude-1","title":"Merge it?","about":"PR 7",
                "suggestedAnswers":[{"text":"Yes","result":"It merges","isAdvised":true},{"text":"Not yet"}],
                "links":[{"label":"PR 7","url":"https://example.org/7"}],"tickets":["12"]
            }),
        ),
        (
            11,
            "close_asks",
            json!({"sessionId":"claude-1","askIds":["ask-7"]}),
        ),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::SessionAskUser(SessionAskUserParams {
                session_id: "claude-1".to_owned(),
                title: Some("Merge it?".to_owned()),
                about: Some("PR 7".to_owned()),
                suggested_answers: Some(vec![
                    SuggestedAnswer {
                        text: "Yes".to_owned(),
                        result: Some("It merges".to_owned()),
                        is_advised: true,
                    },
                    SuggestedAnswer {
                        text: "Not yet".to_owned(),
                        result: None,
                        is_advised: false,
                    },
                ]),
                links: Some(vec![AskLink {
                    label: "PR 7".to_owned(),
                    url: "https://example.org/7".to_owned(),
                }]),
                tickets: Some(vec!["12".to_owned()]),
                ..SessionAskUserParams::default()
            }),
            ControlCommand::SessionCloseAsks(SessionCloseAsksParams {
                session_id: "claude-1".to_owned(),
                ask_ids: vec!["ask-7".to_owned()],
            }),
        ]
    );
}

#[test]
fn reporting_a_wait_on_others_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, arguments) in [
        (8, json!({"sessionId":"claude-1"})),
        (9, json!({"sessionId":"claude-1","reason":"review of PR 7"})),
        (10, json!({"sessionId":"claude-1","waiting":false})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":"set_waiting_on_others","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let report = |waiting, reason: Option<&str>| {
        ControlCommand::SessionSetWaitingOnOthers(SessionSetWaitingOnOthersParams {
            session_id: "claude-1".to_owned(),
            waiting,
            reason: reason.map(str::to_owned),
            until: None,
            awaited_session_id: None,
        })
    };
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            report(true, None),
            report(true, Some("review of PR 7")),
            report(false, None),
        ]
    );
}

#[test]
fn following_an_agent_and_messaging_a_manager_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name, arguments) in [
        (8, "notify_when_done", json!({"sessionId":"claude-1"})),
        (
            9,
            "notify_when_done",
            json!({"sessionId":"claude-1","notify":false}),
        ),
        (10, "message_manager", json!({"text":"PR 7 is up"})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let follow = |notify| {
        ControlCommand::SessionNotifyWhenDone(SessionNotifyWhenDoneParams {
            session_id: "claude-1".to_owned(),
            notify,
        })
    };
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            follow(true),
            follow(false),
            ControlCommand::SessionMessageManager(SessionMessageManagerParams {
                text: "PR 7 is up".to_owned(),
            }),
        ]
    );
}

#[test]
fn entering_and_exiting_focus_mode_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name, arguments) in [
        (
            8,
            "enter_focus_mode",
            json!({"sessionIds":["claude-1","shell-2"],"windowName":"Billing"}),
        ),
        (9, "exit_focus_mode", json!({})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::FocusEnter(FocusEnterParams {
                session_ids: vec!["claude-1".to_owned(), "shell-2".to_owned()],
                window_name: Some("Billing".to_owned()),
            }),
            ControlCommand::FocusExit,
        ]
    );
}

#[test]
fn listing_session_visits_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, arguments) in [
        (8, json!({})),
        (9, json!({"sinceMs":1_795_712_000_000_u64,"limit":20})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":"list_session_visits","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::SessionVisits(SessionVisitsParams {
                since_ms: 0,
                limit: 200,
            }),
            ControlCommand::SessionVisits(SessionVisitsParams {
                since_ms: 1_795_712_000_000,
                limit: 20,
            }),
        ]
    );
}

#[test]
fn posting_and_clearing_a_nudge_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    for (id, name, arguments) in [
        (8, "post_nudge", json!({"text":"Back to the review"})),
        (9, "clear_nudge", json!({})),
    ] {
        let response = server
            .handle(request(
                id,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::NudgePost(NudgePostParams {
                text: "Back to the review".to_owned(),
            }),
            ControlCommand::NudgeClear,
        ]
    );
}

#[test]
fn setting_a_session_worktree_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    let response = server
        .handle(request(
            8,
            "tools/call",
            json!({
                "name":"set_session_worktree",
                "arguments":{"sessionId":"session-1","worktreePath":"/work/agtk-fix"}
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [ControlCommand::SessionSetWorktree(
            SetSessionWorktreeParams {
                session_id: "session-1".to_owned(),
                worktree_path: "/work/agtk-fix".into(),
            }
        )]
    );
}

#[test]
fn launching_antigravity_over_mcp_passes_its_native_flags() {
    let mut server = McpServer::new(MockBackend::default());
    let response = server
        .handle(request(
            9,
            "tools/call",
            json!({
                "name":"launch_agent",
                "arguments":{
                    "provider":"antigravity",
                    "cwd":"/work/agtk",
                    "args":["--mode","plan"],
                    "model":"gemini-3.8-flash",
                    "effort":"high",
                    "initialInput":"Read the README"
                }
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    let calls = server.backend().calls.borrow();
    let [ControlCommand::SessionCreate(params)] = calls.as_slice() else {
        panic!("expected one session launch");
    };
    assert_eq!(params.kind, SessionKind::Antigravity);
    assert_eq!(
        params.args,
        [
            "--mode",
            "plan",
            "--model",
            "gemini-3.8-flash",
            "--effort",
            "high"
        ]
    );
    assert_eq!(params.initial_input.as_deref(), Some("Read the README"));
}

#[test]
fn an_agent_can_start_a_session_that_is_independent_of_it() {
    let backend = MockBackend::default();
    for result in [
        json!({"id":"claude-1"}),
        json!({"id":"claude-2"}),
        json!({"path":"/work/agtk-fix-login"}),
        json!({"id":"claude-3"}),
    ] {
        backend.results.borrow_mut().push_back(Ok(result));
    }
    let mut server = McpServer::new(backend);
    for arguments in [
        json!({"provider":"claude","cwd":"/work/agtk"}),
        json!({"provider":"claude","cwd":"/work/agtk","independent":true}),
        json!({"provider":"claude","projectRoot":"/work/agtk","branch":"fix-login","purpose":"x","independent":true}),
    ] {
        let response = server
            .handle(request(
                9,
                "tools/call",
                json!({"name":"launch_agent","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], false);
    }
    let calls = server.backend().calls.borrow();
    let independent = calls
        .iter()
        .filter_map(|call| match call {
            ControlCommand::SessionCreate(params) => Some(params.independent),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(independent, [false, true, true]);
}

#[test]
fn launching_an_agent_with_a_branch_creates_the_worktree_first() {
    let backend = MockBackend::default();
    backend.results.borrow_mut().push_back(Ok(json!({
        "repoRoot":"/work/agtk",
        "path":"/work/agtk-fix-login",
        "branch":"fix-login",
        "purpose":"Fix the login redirect"
    })));
    backend
        .results
        .borrow_mut()
        .push_back(Ok(json!({"id":"claude-1","isSelected":false})));
    let mut server = McpServer::new(backend);
    let response = server
        .handle(request(
            9,
            "tools/call",
            json!({
                "name":"launch_agent",
                "arguments":{
                    "provider":"claude",
                    "projectRoot":"/work/agtk",
                    "branch":"fix-login",
                    "purpose":"Fix the login redirect",
                    "initialInput":"Fix the login redirect"
                }
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    let text: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["session"]["id"], "claude-1");
    assert_eq!(text["worktree"]["path"], "/work/agtk-fix-login");
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        [
            ControlCommand::WorktreeCreate(WorktreeCreateParams {
                project_root: "/work/agtk".into(),
                branch: "fix-login".to_owned(),
                base_branch: None,
                purpose: "Fix the login redirect".to_owned(),
            }),
            ControlCommand::SessionCreate(CreateSessionParams {
                kind: SessionKind::Claude,
                command: None,
                args: Vec::new(),
                cwd: Some("/work/agtk-fix-login".into()),
                name: None,
                project_root: Some("/work/agtk".into()),
                worktree_path: Some("/work/agtk-fix-login".into()),
                initial_input: Some("Fix the login redirect".to_owned()),
                independent: false,
            }),
        ]
    );

    // A branch without a purpose, or next to an explicit worktree, is refused before any call.
    for arguments in [
        json!({"provider":"claude","projectRoot":"/work/agtk","branch":"fix-login"}),
        json!({"provider":"claude","projectRoot":"/work/agtk","branch":"fix-login","purpose":"x","worktreePath":"/elsewhere"}),
    ] {
        let calls_before = server.backend().calls.borrow().len();
        let response = server
            .handle(request(
                10,
                "tools/call",
                json!({"name":"launch_agent","arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert_eq!(server.backend().calls.borrow().len(), calls_before);
    }
}

#[test]
fn pull_request_listing_maps_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    let response = server
        .handle(request(
            12,
            "tools/call",
            json!({
                "name":"list_pull_requests",
                "arguments":{"projectRoot":"/work/agtk"}
            }),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        &[ControlCommand::PrList(PrListParams {
            project_root: "/work/agtk".into(),
        })]
    );
}

#[test]
fn claude_preset_tools_map_to_the_typed_local_control_protocol() {
    let mut server = McpServer::new(MockBackend::default());
    let listed = server
        .handle(request(
            13,
            "tools/call",
            json!({"name":"list_claude_presets","arguments":{}}),
        ))
        .unwrap();
    assert_eq!(listed["result"]["isError"], false);

    let applied = server
        .handle(request(
            14,
            "tools/call",
            json!({
                "name":"apply_claude_preset",
                "arguments":{"sessionId":"claude-1","presetId":"opus-high"}
            }),
        ))
        .unwrap();
    assert_eq!(applied["result"]["isError"], false);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        &[
            ControlCommand::ClaudePresetsGet,
            ControlCommand::ClaudePresetApply(ClaudePresetApplyParams {
                session_id: "claude-1".to_owned(),
                preset_id: "opus-high".to_owned(),
            }),
        ]
    );
}

#[test]
fn brief_tools_map_to_the_typed_local_control_protocol() {
    let backend = MockBackend::default();
    backend
        .results
        .borrow_mut()
        .push_back(Ok(json!({"items":[],"unreadCount":0})));
    backend
        .results
        .borrow_mut()
        .push_back(Ok(json!({"items":[],"unreadCount":0})));
    let mut server = McpServer::new(backend);
    let posted = server
        .handle(request(
            15,
            "tools/call",
            json!({
                "name":"post_brief",
                "arguments":{
                    "items":[{
                        "id":"ado-pr:105687",
                        "section":"Waiting on you",
                        "text":"Review PR 105687",
                        "link":"https://dev.azure.com/org/project/_git/repo/pullrequest/105687",
                        "session":{"id":"claude-1","provider":"claude","conversationId":"conv-a"},
                        "timestamp":"2026-12-14T14:30"
                    }],
                    "replaceSections":["Waiting on you"],
                    "retireIds":["ado-pr:105600"],
                    "unhideIds":["gmail:abc"],
                    "clearComments":[{"id":"todoist:7","commentedAt":5000}],
                    "links":[{"label":"Todoist","url":"https://app.todoist.com/app/today"}]
                }
            }),
        ))
        .unwrap();
    assert_eq!(posted["result"]["isError"], false);
    let read = server
        .handle(request(
            16,
            "tools/call",
            json!({"name":"get_brief","arguments":{}}),
        ))
        .unwrap();
    assert_eq!(read["result"]["structuredContent"]["unreadCount"], 0);
    assert_eq!(
        server.backend().calls.borrow().as_slice(),
        &[
            ControlCommand::BriefPost(BriefPostParams {
                items: vec![BriefItemInput {
                    id: "ado-pr:105687".to_owned(),
                    section: "Waiting on you".to_owned(),
                    text: "Review PR 105687".to_owned(),
                    link: Some(
                        "https://dev.azure.com/org/project/_git/repo/pullrequest/105687".to_owned()
                    ),
                    session: Some(BriefSession {
                        id: Some("claude-1".to_owned()),
                        provider: Some(AgentProvider::Claude),
                        conversation_id: Some("conv-a".to_owned()),
                    }),
                    timestamp: Some("2026-12-14T14:30".to_owned()),
                }],
                replace_sections: vec!["Waiting on you".to_owned()],
                retire_ids: vec!["ado-pr:105600".to_owned()],
                unhide_ids: vec!["gmail:abc".to_owned()],
                clear_comments: vec![BriefCommentClear {
                    id: "todoist:7".to_owned(),
                    commented_at: 5_000,
                }],
                links: Some(vec![BriefLink {
                    label: "Todoist".to_owned(),
                    url: "https://app.todoist.com/app/today".to_owned(),
                }]),
            }),
            ControlCommand::BriefGet,
        ]
    );

    // The tool descriptions are how assistants learn about comments.
    let listed = McpServer::new(MockBackend::default())
        .handle(request(2, "tools/list", json!({})))
        .unwrap();
    let tools = listed["result"]["tools"].as_array().unwrap();
    for (name, words) in [
        (
            "post_brief",
            ["clearComments", "only the panel", "commentedAt"],
        ),
        ("get_brief", ["comment", "commentedAt", "retired"]),
    ] {
        let description = tools.iter().find(|tool| tool["name"] == name).unwrap()["description"]
            .as_str()
            .unwrap();
        for word in words {
            assert!(description.contains(word), "{name}: {word}");
        }
    }

    for (name, arguments) in [
        ("get_brief", json!({"all":true})),
        (
            "post_brief",
            json!({"items":[{"id":"a","text":"no section"}]}),
        ),
        ("post_brief", json!({"entries":[]})),
    ] {
        let response = server
            .handle(request(
                17,
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            ))
            .unwrap();
        assert_eq!(response["result"]["isError"], true, "{name} {arguments}");
    }
    assert_eq!(server.backend().calls.borrow().len(), 2);
}

#[test]
fn capture_tool_returns_app_png_as_image_content() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("capture.png");
    fs::write(&path, b"\x89PNG\r\n\x1a\nprivate-app-capture").unwrap();
    let backend = MockBackend::default();
    backend.results.borrow_mut().push_back(Ok(json!({
        "path":path,
        "width":1200,
        "height":800,
        "sha256":"digest"
    })));
    let mut server = McpServer::new(backend);
    let response = server
        .handle(request(
            9,
            "tools/call",
            json!({"name":"capture_ui","arguments":{}}),
        ))
        .unwrap();
    assert_eq!(response["result"]["content"][1]["type"], "image");
    assert_eq!(response["result"]["content"][1]["mimeType"], "image/png");
    assert!(
        response["result"]["content"][1]["data"]
            .as_str()
            .unwrap()
            .starts_with("iVBOR")
    );
}

#[test]
fn backend_failures_are_reported_as_tool_errors_not_json_rpc_failures() {
    let backend = MockBackend::default();
    backend
        .results
        .borrow_mut()
        .push_back(Err("native control socket is unavailable".to_owned()));
    let mut server = McpServer::new(backend);
    let response = server
        .handle(request(
            11,
            "tools/call",
            json!({"name":"list_sessions","arguments":{}}),
        ))
        .unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unavailable")
    );
}

#[test]
fn an_oversized_line_is_rejected_and_the_next_message_still_served() {
    let mut input = vec![b'x'; 3 * 1024 * 1024];
    input.push(b'\n');
    input.extend(request(2, "tools/list", json!({})).to_string().bytes());
    input.push(b'\n');
    let mut output = Vec::new();
    McpServer::new(MockBackend::default())
        .serve(std::io::BufReader::new(input.as_slice()), &mut output)
        .unwrap();

    let replies = String::from_utf8(output).unwrap();
    let replies = replies
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["error"]["code"], -32600);
    assert_eq!(replies[1]["id"], 2);
}
