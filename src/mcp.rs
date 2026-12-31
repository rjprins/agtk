use std::fs;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::control::SessionKind;
use crate::control::{
    CloseSessionParams, ControlClient, ControlCommand, ControlRequest, CreateSessionParams,
    ResponseBody, SessionIdParams, UiOpenDiffParams, UiOpenFileParams, WorktreeCreateParams,
    WorktreeListParams,
};
use crate::providers::{AgentProvider, ProviderDiscovery};

pub const MODERN_MCP_VERSION: &str = "2026-07-28";
pub const LEGACY_MCP_VERSION: &str = "2025-11-25";
const SERVER_NAME: &str = "agtk";
const MAX_MCP_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_CAPTURE_BYTES: u64 = 32 * 1024 * 1024;
const LAST_AGENT_MESSAGE_CHARS: usize = 500;
const SUPPORTED_VERSIONS: [&str; 5] = [
    MODERN_MCP_VERSION,
    LEGACY_MCP_VERSION,
    "2025-06-18",
    "2025-03-26",
    "2024-11-05",
];

pub trait ControlBackend {
    fn call(&self, command: ControlCommand) -> Result<Value, String>;
}

#[derive(Debug)]
pub struct SocketControlBackend {
    client: ControlClient,
    sequence: AtomicU64,
}

impl SocketControlBackend {
    pub fn new(client: ControlClient) -> Self {
        Self {
            client,
            sequence: AtomicU64::new(0),
        }
    }
}

impl ControlBackend for SocketControlBackend {
    fn call(&self, command: ControlCommand) -> Result<Value, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed);
        let response = self
            .client
            .send(&ControlRequest::new(
                format!("mcp-{}-{sequence}", std::process::id()),
                command,
            ))
            .map_err(|error| error.to_string())?;
        match response.body {
            ResponseBody::Success(value) => Ok(value),
            ResponseBody::Failure(error) => {
                let mut message = format!("{}: {}", error_code_name(error.code), error.message);
                if let Some(details) = error.details {
                    message.push_str(": ");
                    message.push_str(&details.to_string());
                }
                Err(message)
            }
        }
    }
}

pub struct McpServer<B> {
    backend: B,
    discovery: ProviderDiscovery,
}

impl<B: ControlBackend> McpServer<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            discovery: ProviderDiscovery::from_environment(),
        }
    }

    /// Reads agent logs from these roots instead of the environment's.
    pub fn with_discovery(mut self, discovery: ProviderDiscovery) -> Self {
        self.discovery = discovery;
        self
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    pub fn handle(&mut self, message: Value) -> Option<Value> {
        let Some(object) = message.as_object() else {
            return Some(rpc_error(Value::Null, -32600, "Invalid Request", None));
        };
        let id = object.get("id").cloned();
        let is_notification = id.is_none();
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || object.get("method").and_then(Value::as_str).is_none()
            || id
                .as_ref()
                .is_some_and(|id| !id.is_string() && !id.is_i64() && !id.is_u64())
        {
            return (!is_notification)
                .then(|| rpc_error(id.unwrap_or(Value::Null), -32600, "Invalid Request", None));
        }
        let method = object["method"].as_str().expect("checked above");
        let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
        if is_notification {
            return None;
        }
        let id = id.expect("request ID checked above");
        Some(match method {
            "initialize" => self.initialize(id, &params),
            "server/discover" => self.discover(id),
            "ping" => rpc_success(id, json!({})),
            "tools/list" => {
                let modern = request_is_modern(&params);
                if modern && let Err(error) = validate_modern_meta(&params) {
                    rpc_error(id, -32602, "Invalid params", Some(json!({"reason":error})))
                } else {
                    let mut result = json!({"tools":tool_definitions()});
                    add_modern_result_fields(&mut result, modern);
                    // Modern clients reject a tool list without cache hints.
                    if modern && let Some(object) = result.as_object_mut() {
                        object.insert("ttlMs".to_owned(), json!(300_000));
                        object.insert("cacheScope".to_owned(), json!("public"));
                    }
                    rpc_success(id, result)
                }
            }
            "tools/call" => self.call_tool(id, params),
            _ => rpc_error(id, -32601, "Method not found", None),
        })
    }

    fn initialize(&self, id: Value, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(LEGACY_MCP_VERSION);
        let selected = SUPPORTED_VERSIONS
            .iter()
            .copied()
            .find(|version| *version == requested && *version != MODERN_MCP_VERSION)
            .unwrap_or(LEGACY_MCP_VERSION);
        rpc_success(
            id,
            json!({
                "protocolVersion": selected,
                "capabilities":{"tools":{}},
                "serverInfo":server_info(),
                "instructions":server_instructions()
            }),
        )
    }

    fn discover(&self, id: Value) -> Value {
        rpc_success(
            id,
            json!({
                "resultType":"complete",
                "supportedVersions":SUPPORTED_VERSIONS,
                "capabilities":{"tools":{}},
                "instructions":server_instructions(),
                "ttlMs":300_000,
                "cacheScope":"public",
                "_meta":{"io.modelcontextprotocol/serverInfo":server_info()}
            }),
        )
    }

    fn call_tool(&self, id: Value, params: Value) -> Value {
        let modern = request_is_modern(&params);
        if modern && let Err(error) = validate_modern_meta(&params) {
            return rpc_error(id, -32602, "Invalid params", Some(json!({"reason":error})));
        }
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return rpc_error(
                id,
                -32602,
                "Invalid params",
                Some(json!({"reason":"tool name is required"})),
            );
        };
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return rpc_error(
                id,
                -32602,
                "Invalid params",
                Some(json!({"reason":"tool arguments must be an object"})),
            );
        }

        let result = self.execute_tool(name, arguments);
        let result = match result {
            Ok(ToolOutput::Json(value)) => tool_result(value, false, modern, None),
            Ok(ToolOutput::Capture { value, data }) => {
                tool_result(value, false, modern, Some(data))
            }
            Err(message) => tool_result(json!({"error":message}), true, modern, None),
        };
        rpc_success(id, result)
    }

    fn execute_tool(&self, name: &str, arguments: Value) -> Result<ToolOutput, String> {
        let command = match name {
            "list_sessions" => ControlCommand::AppGetState,
            "send_input" => ControlCommand::SessionSendInput(parse_args(arguments)?),
            "snapshot" => ControlCommand::SessionGetText(parse_args(arguments)?),
            "spawn_shell" => {
                let params: SpawnShellArgs = parse_args(arguments)?;
                ControlCommand::SessionCreate(CreateSessionParams {
                    kind: crate::control::SessionKind::Shell,
                    command: None,
                    args: Vec::new(),
                    cwd: params.cwd,
                    name: params.name,
                    project_root: params.project_root,
                    worktree_path: params.worktree_path,
                    initial_input: params.initial_command,
                    independent: false,
                })
            }
            "launch_agent" => {
                let params: LaunchAgentArgs = parse_args(arguments)?;
                if !matches!(
                    params.provider,
                    SessionKind::Codex | SessionKind::Claude | SessionKind::Antigravity
                ) {
                    return Err("provider must be codex, claude or antigravity".to_owned());
                }
                if params.branch.is_some() {
                    return self.launch_agent_in_new_worktree(params);
                }
                ControlCommand::SessionCreate(CreateSessionParams {
                    kind: params.provider,
                    command: None,
                    args: params.agent_args(),
                    cwd: params.cwd,
                    name: params.name,
                    project_root: params.project_root,
                    worktree_path: params.worktree_path,
                    initial_input: params.initial_input,
                    independent: params.independent,
                })
            }
            "fork_session" => ControlCommand::SessionFork(parse_args(arguments)?),
            "park_session" => ControlCommand::SessionPark(parse_args(arguments)?),
            "unpark_session" => ControlCommand::SessionUnpark(parse_args(arguments)?),
            "set_always_on" => {
                ControlCommand::SessionSetAlwaysOn(parse_args(for_own_session(arguments))?)
            }
            "select_session" => ControlCommand::SessionSelect(parse_args(arguments)?),
            "pin_session" => ControlCommand::SessionPin(parse_args(arguments)?),
            "unpin_session" => {
                require_empty(arguments)?;
                ControlCommand::SessionUnpin
            }
            "enter_focus_mode" => ControlCommand::FocusEnter(parse_args(arguments)?),
            "exit_focus_mode" => {
                require_empty(arguments)?;
                ControlCommand::FocusExit
            }
            "list_session_visits" => ControlCommand::SessionVisits(parse_args(arguments)?),
            "post_nudge" => ControlCommand::NudgePost(parse_args(arguments)?),
            "clear_nudge" => {
                require_empty(arguments)?;
                ControlCommand::NudgeClear
            }
            "open_diff" => ControlCommand::UiOpenDiff(parse_args::<UiOpenDiffParams>(arguments)?),
            "open_file" => ControlCommand::UiOpenFile(parse_args::<UiOpenFileParams>(arguments)?),
            "open_board" => ControlCommand::UiOpenBoard(parse_args(arguments)?),
            "kill_session" => {
                let params: SessionIdParams = parse_args(arguments)?;
                ControlCommand::SessionClose(CloseSessionParams {
                    session_id: params.session_id,
                    allow_missing: false,
                })
            }
            "rename_session" => ControlCommand::SessionRename(parse_args(arguments)?),
            "set_session_worktree" => ControlCommand::SessionSetWorktree(parse_args(arguments)?),
            "open_magit" => ControlCommand::SessionOpenMagit(parse_args(arguments)?),
            "open_branch_review" => ControlCommand::SessionOpenBranchReview(parse_args(arguments)?),
            "list_agent_sessions" => ControlCommand::AgentList(parse_args(arguments)?),
            "preview_agent_session" => ControlCommand::AgentPreview(parse_args(arguments)?),
            "restore_agent_session" => ControlCommand::AgentRestore(parse_args(arguments)?),
            "worktree_list" => ControlCommand::WorktreeList(parse_args(arguments)?),
            "worktree_create" => ControlCommand::WorktreeCreate(parse_args(arguments)?),
            "worktree_reap" => ControlCommand::WorktreeReap(parse_args(arguments)?),
            "worktree_context" => return self.worktree_context(arguments),
            "list_pull_requests" => ControlCommand::PrList(parse_args(arguments)?),
            "acknowledge_pull_request" => ControlCommand::PrAcknowledge(parse_args(arguments)?),
            "set_auto_review" => ControlCommand::PrSetAutoReview(parse_args(arguments)?),
            "launch_pr_review" => ControlCommand::PrLaunchReview(parse_args(arguments)?),
            "set_claude_presets" => ControlCommand::ClaudePresetsSet(parse_args(arguments)?),
            "list_claude_presets" => {
                require_empty(arguments)?;
                ControlCommand::ClaudePresetsGet
            }
            "apply_claude_preset" => ControlCommand::ClaudePresetApply(parse_args(arguments)?),
            "post_brief" => ControlCommand::BriefPost(parse_args(arguments)?),
            "get_brief" => {
                require_empty(arguments)?;
                ControlCommand::BriefGet
            }
            "inspect_ui" => ControlCommand::UiInspect,
            "capture_ui" => {
                require_empty(arguments)?;
                let value = self.backend.call(ControlCommand::UiCapture)?;
                let data = capture_data(&value)?;
                return Ok(ToolOutput::Capture { value, data });
            }
            "set_session_state" => ControlCommand::SessionSetState(parse_args(arguments)?),
            "set_waiting_on_others" => {
                ControlCommand::SessionSetWaitingOnOthers(parse_args(for_own_session(arguments))?)
            }
            "report_turn_end" => {
                ControlCommand::SessionReportTurnEnd(parse_args(for_own_session(arguments))?)
            }
            "ask_user" => ControlCommand::SessionAskUser(parse_args(for_own_session(arguments))?),
            "close_asks" => {
                ControlCommand::SessionCloseAsks(parse_args(for_own_session(arguments))?)
            }
            "notify_when_done" => ControlCommand::SessionNotifyWhenDone(parse_args(arguments)?),
            "message_manager" => ControlCommand::SessionMessageManager(parse_args(arguments)?),
            _ => return Err(format!("unknown agtk tool: {name}")),
        };
        let value = self.backend.call(command)?;
        let value = match name {
            "list_sessions" => json!({
                "sessions":self.with_last_agent_messages(value.get("sessions").cloned().unwrap_or(Value::Array(Vec::new()))),
                "selectedSessionId":value.get("selectedSessionId").cloned().unwrap_or(Value::Null),
                "pinnedSessionId":value.get("pinnedSessionId").cloned().unwrap_or(Value::Null),
                "nudge":value.get("nudge").cloned().unwrap_or(Value::Null),
                "focusMode":value.get("focusMode").cloned().unwrap_or(Value::Null),
                "attention":value.get("attention").cloned().unwrap_or_else(|| json!({"count":0}))
            }),
            _ => value,
        };
        Ok(ToolOutput::Json(value))
    }

    /// Adds what each Claude or Codex agent last said, read from its log, so
    /// callers need not parse the screen. Null when there is no log or answer yet.
    fn with_last_agent_messages(&self, mut sessions: Value) -> Value {
        let Some(sessions_list) = sessions.as_array_mut() else {
            return sessions;
        };
        let conversation = |session: &Value| {
            let provider = session
                .get("kind")
                .and_then(Value::as_str)?
                .parse::<SessionKind>()
                .ok()
                .and_then(AgentProvider::from_kind)?;
            let id = session.get("conversationId")?.as_str()?;
            Some((provider, id.to_owned()))
        };
        let conversations = sessions_list
            .iter()
            .filter_map(conversation)
            .collect::<Vec<_>>();
        let messages = if conversations.is_empty() {
            Default::default()
        } else {
            self.discovery
                .last_agent_messages(&conversations, LAST_AGENT_MESSAGE_CHARS)
                .unwrap_or_default()
        };
        for session in sessions_list {
            let message = conversation(session).and_then(|key| messages.get(&key).cloned());
            if let Some(session) = session.as_object_mut() {
                session.insert(
                    "lastAgentMessage".to_owned(),
                    message
                        .as_ref()
                        .map_or(Value::Null, |message| json!(message.text)),
                );
                session.insert(
                    "lastAgentMessageAt".to_owned(),
                    json!(message.and_then(|message| message.timestamp)),
                );
            }
        }
        sessions
    }

    /// Creates the worktree first, so the agent starts inside it and the
    /// session is grouped under it from the first prompt.
    fn launch_agent_in_new_worktree(&self, params: LaunchAgentArgs) -> Result<ToolOutput, String> {
        let args = params.agent_args();
        let branch = params.branch.ok_or("branch is required")?;
        let project_root = params
            .project_root
            .ok_or("projectRoot is required to create a worktree for branch")?;
        let purpose = params
            .purpose
            .ok_or("purpose is required to create a worktree for branch")?;
        if params.worktree_path.is_some() || params.cwd.is_some() {
            return Err(
                "branch creates the worktree, so worktreePath and cwd must be absent".into(),
            );
        }
        let created = self
            .backend
            .call(ControlCommand::WorktreeCreate(WorktreeCreateParams {
                project_root: project_root.clone(),
                branch,
                base_branch: params.base_branch,
                purpose,
            }))?;
        let path = created
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .ok_or("worktree creation returned no path")?;
        let repo_root = created
            .get("repoRoot")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or(project_root);
        let session = self
            .backend
            .call(ControlCommand::SessionCreate(CreateSessionParams {
                kind: params.provider,
                command: None,
                args,
                cwd: Some(path.clone()),
                name: params.name,
                project_root: Some(repo_root),
                worktree_path: Some(path),
                initial_input: params.initial_input,
                independent: params.independent,
            }))?;
        Ok(ToolOutput::Json(
            json!({"session":session,"worktree":created}),
        ))
    }

    fn worktree_context(&self, arguments: Value) -> Result<ToolOutput, String> {
        let params: WorktreeContextArgs = parse_args(arguments)?;
        let state = self.backend.call(ControlCommand::AppGetState)?;
        let project_root_filter = params
            .project_root
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let matches_root = |value: &Value| {
            project_root_filter.as_deref().is_none_or(|root| {
                value.get("root").and_then(Value::as_str) == Some(root)
                    || value.get("projectRoot").and_then(Value::as_str) == Some(root)
            })
        };
        let filter = |key: &str| {
            state
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|value| matches_root(value))
                .cloned()
                .collect::<Vec<_>>()
        };
        let inventory = if let Some(project_root) = params.project_root {
            self.backend
                .call(ControlCommand::WorktreeList(WorktreeListParams {
                    project_root,
                }))?
        } else {
            Value::Null
        };
        Ok(ToolOutput::Json(json!({
            "projects":filter("projects"),
            "worktreeGroups":filter("worktreeGroups"),
            "sessions":filter("sessions"),
            "inventory":inventory
        })))
    }
}

fn skip_rest_of_line<R: BufRead>(input: &mut R) -> io::Result<()> {
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            return Ok(());
        }
        if let Some(end) = memchr::memchr(b'\n', buffer) {
            input.consume(end + 1);
            return Ok(());
        }
        let length = buffer.len();
        input.consume(length);
    }
}

impl<B: ControlBackend> McpServer<B> {
    pub fn serve<R: BufRead, W: Write>(&mut self, mut input: R, mut output: W) -> io::Result<()> {
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            // Bounded, so a line without an end cannot grow without limit.
            let read = io::Read::take(&mut input, MAX_MCP_MESSAGE_BYTES as u64 + 1)
                .read_until(b'\n', &mut bytes)?;
            if read == 0 {
                return Ok(());
            }
            if bytes.len() > MAX_MCP_MESSAGE_BYTES {
                if !bytes.ends_with(b"\n") {
                    skip_rest_of_line(&mut input)?;
                }
                write_message(
                    &mut output,
                    &rpc_error(
                        Value::Null,
                        -32600,
                        "Invalid Request",
                        Some(json!({"reason":"message exceeds 1 MiB"})),
                    ),
                )?;
                continue;
            }
            let message = match serde_json::from_slice(&bytes) {
                Ok(message) => message,
                Err(error) => {
                    write_message(
                        &mut output,
                        &rpc_error(
                            Value::Null,
                            -32700,
                            "Parse error",
                            Some(json!({"reason":error.to_string()})),
                        ),
                    )?;
                    continue;
                }
            };
            if let Some(response) = self.handle(message) {
                write_message(&mut output, &response)?;
            }
        }
    }
}

fn write_message(output: &mut impl Write, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *output, value).map_err(io::Error::other)?;
    output.write_all(b"\n")?;
    output.flush()
}

fn rpc_success(id: Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn rpc_error(id: Value, code: i32, message: &str, data: Option<Value>) -> Value {
    let mut error = Map::new();
    error.insert("code".to_owned(), json!(code));
    error.insert("message".to_owned(), json!(message));
    if let Some(data) = data {
        error.insert("data".to_owned(), data);
    }
    json!({"jsonrpc":"2.0","id":id,"error":error})
}

fn tool_result(value: Value, is_error: bool, modern: bool, image: Option<String>) -> Value {
    let structured = if value.is_object() {
        value.clone()
    } else {
        json!({"result":value})
    };
    let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string());
    let mut content = vec![json!({"type":"text","text":text})];
    if let Some(data) = image {
        content.push(json!({"type":"image","data":data,"mimeType":"image/png"}));
    }
    let mut result = json!({
        "content":content,
        "structuredContent":structured,
        "isError":is_error
    });
    add_modern_result_fields(&mut result, modern);
    result
}

fn add_modern_result_fields(result: &mut Value, modern: bool) {
    if modern && let Some(object) = result.as_object_mut() {
        object.insert("resultType".to_owned(), json!("complete"));
        object.insert(
            "_meta".to_owned(),
            json!({"io.modelcontextprotocol/serverInfo":server_info()}),
        );
    }
}

fn request_is_modern(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(|meta| meta.get("io.modelcontextprotocol/protocolVersion"))
        .and_then(Value::as_str)
        == Some(MODERN_MCP_VERSION)
}

fn validate_modern_meta(params: &Value) -> Result<(), String> {
    let meta = params
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or("modern request requires _meta")?;
    if meta
        .get("io.modelcontextprotocol/protocolVersion")
        .and_then(Value::as_str)
        != Some(MODERN_MCP_VERSION)
    {
        return Err("unsupported or missing MCP protocol version".to_owned());
    }
    if !meta
        .get("io.modelcontextprotocol/clientCapabilities")
        .is_some_and(Value::is_object)
    {
        return Err("modern request requires client capabilities".to_owned());
    }
    Ok(())
}

fn parse_args<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|error| format!("invalid tool arguments: {error}"))
}

/// An agent reports on its own session, so it need not look up the ID.
fn for_own_session(mut arguments: Value) -> Value {
    if let Some(fields) = arguments.as_object_mut()
        && !fields.contains_key("sessionId")
        && let Ok(id) = std::env::var("AGTK_SESSION_ID")
        && !id.is_empty()
    {
        fields.insert("sessionId".to_owned(), id.into());
    }
    arguments
}

fn require_empty(arguments: Value) -> Result<(), String> {
    if arguments.as_object().is_some_and(Map::is_empty) {
        Ok(())
    } else {
        Err("this tool accepts no arguments".to_owned())
    }
}

fn capture_data(value: &Value) -> Result<String, String> {
    let path = value
        .get("path")
        .and_then(Value::as_str)
        .ok_or("capture response has no path")?;
    let metadata =
        fs::metadata(path).map_err(|error| format!("could not inspect capture: {error}"))?;
    if metadata.len() > MAX_CAPTURE_BYTES {
        return Err("capture exceeds 32 MiB".to_owned());
    }
    let bytes = fs::read(path).map_err(|error| format!("could not read capture: {error}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn server_info() -> Value {
    json!({"name":SERVER_NAME,"title":"agtk","version":env!("CARGO_PKG_VERSION")})
}

fn server_instructions() -> &'static str {
    "Controls one named local agtk instance. Use exact session IDs, inspect before mutation, and only close disposable or explicitly targeted sessions. When you end your turn in an agtk session ($AGTK_SESSION_ID is set) and the next step is not the user's, such as a deploy or pipeline that has to finish, reviewers, another team or another session, call set_waiting_on_others as the last thing in that turn. A shell or monitor you left running to watch it does not tell the user that. When the work waits for the user, call ask_user, with the context they need to decide without reading back. When the turn ends with finished work, an answer or an offer, call report_turn_end. To hear when an agent you started is done, call notify_when_done with its session ID instead of polling it. When another agent started your session, message_manager sends that agent a result or a question."
}

fn error_code_name(code: crate::control::ErrorCode) -> &'static str {
    use crate::control::ErrorCode;
    match code {
        ErrorCode::InvalidRequest => "INVALID_REQUEST",
        ErrorCode::UnsupportedVersion => "UNSUPPORTED_VERSION",
        ErrorCode::MethodNotFound => "METHOD_NOT_FOUND",
        ErrorCode::NotImplemented => "NOT_IMPLEMENTED",
        ErrorCode::InvalidParams => "INVALID_PARAMS",
        ErrorCode::RequestTooLarge => "REQUEST_TOO_LARGE",
        ErrorCode::SessionNotFound => "SESSION_NOT_FOUND",
        ErrorCode::OperationRefused => "OPERATION_REFUSED",
        ErrorCode::InternalError => "INTERNAL_ERROR",
    }
}

enum ToolOutput {
    Json(Value),
    Capture { value: Value, data: String },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpawnShellArgs {
    cwd: Option<PathBuf>,
    name: Option<String>,
    project_root: Option<PathBuf>,
    worktree_path: Option<PathBuf>,
    initial_command: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LaunchAgentArgs {
    provider: SessionKind,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
    project_root: Option<PathBuf>,
    worktree_path: Option<PathBuf>,
    initial_input: Option<String>,
    branch: Option<String>,
    base_branch: Option<String>,
    purpose: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    #[serde(default)]
    independent: bool,
}

impl LaunchAgentArgs {
    /// The given arguments plus the provider's own flags for model and effort.
    fn agent_args(&self) -> Vec<String> {
        let flags = [("--model", &self.model), ("--effort", &self.effort)]
            .into_iter()
            .filter_map(|(flag, value)| Some((flag.to_owned(), json!(value.as_ref()?))))
            .collect();
        let mut args = self.args.clone();
        args.extend(crate::launch_model::provider_args(self.provider, &flags));
        args
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorktreeContextArgs {
    project_root: Option<PathBuf>,
}

fn tool_definitions() -> Vec<Value> {
    vec![
        tool(
            "list_sessions",
            "List sessions",
            "List live native terminal sessions, the selected and pinned session IDs, focus mode, and attention state. focusMode gives active and sessionIds, the focus set; while active is true the session list shows only those sessions and the pinned session. Claude and Codex sessions include lastAgentMessage, the agent's last message from its log truncated to 500 characters, and lastAgentMessageAt in Unix milliseconds; both are null until the agent answers.",
            empty_schema(),
        ),
        tool(
            "send_input",
            "Send input",
            "Write bounded UTF-8 input to one exact session ID.",
            schema(
                &[
                    ("sessionId", string()),
                    ("text", string()),
                    ("appendEnter", boolean()),
                ],
                &["sessionId", "text"],
            ),
        ),
        tool(
            "snapshot",
            "Read terminal text",
            "Read a bounded observational terminal-text snapshot.",
            schema(
                &[("sessionId", string()), ("lines", integer(1, 20_000))],
                &["sessionId"],
            ),
        ),
        tool(
            "spawn_shell",
            "Spawn shell",
            "Launch a native shell session in an optional project or worktree. Missing projectRoot and worktreePath are inferred from the Git checkout containing cwd; explicit associations take precedence. Give initialCommand to run it in the shell once it starts; read its output with snapshot. The session opens in the background and does not take the selection.",
            launch_schema(false),
        ),
        tool(
            "launch_agent",
            "Launch agent",
            "Launch Codex, Claude or Antigravity directly with optional arguments and initial input. Missing projectRoot and worktreePath are inferred from the Git checkout containing cwd; explicit associations take precedence. The session opens in the background and does not take the selection. Give branch, purpose and projectRoot to create a new worktree first and start the agent inside it; the result then holds both the session and the worktree. model picks the model the agent starts with. effort sets the reasoning effort: low, medium, high, xhigh or max for Claude and Antigravity; minimal, low, medium, high, xhigh, max or ultra for Codex. Available efforts depend on the model. Leave either out for the agent's default; for Claude that is the model and effort the user chose for new sessions in agtk. Codex starts with --approve-for-me, automatic review of its approval requests in the workspace-write sandbox, unless args choose a mode, such as --dangerously-bypass-approvals-and-sandbox, --ask-for-approval, --sandbox or --profile. You are the manager of the agent you start: what it asks comes to you, message_manager reaches you, and your session waits while it works. Give independent true when the user wants a separate session that works for them and not for you, such as when they ask to hand work off. agtk then does not link the two: what it asks goes to the user, and it cannot message you. Say in its initialInput that it works for the user and does not report to you, and do not call notify_when_done for it.",
            launch_schema(true),
        ),
        tool(
            "fork_session",
            "Fork session",
            "Start a copy of one Claude or Codex session's conversation in a new session in the same worktree. The original keeps running, and both agents edit the same files. The fork opens in the background and does not take the selection.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "select_session",
            "Select session",
            "Show and focus one exact session.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "pin_session",
            "Pin session to the side panel",
            "Show one exact session in a panel of the right sidebar, under the Changes, Files, Brief and Updates pages, so it stays in view next to whichever session is selected. One session is pinned at a time: pinning another replaces it. The pinned session leaves the main area and its row focuses the panel; the pin is saved and follows a restart of agtk or of the agent. Pinning opens the right sidebar. list_sessions reports the pinned session as pinnedSessionId.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "park_session",
            "Park session",
            "Park one exact Claude or Codex session to pick up later: its agent stops, and its row stays in the sidebar, marked parked, until the user or unpark_session resumes its conversation. A parked session is saved and stays parked across a restart or crash of agtk, and it keeps its worktree in use. Only an agent whose conversation agtk knows can be parked, since it resumes from that conversation. until gives the day it comes back to the user in Your Turn, such as 2027-01-04; its agent stays stopped until the user resumes it. Parking a parked session only changes that day. When you, an agent, park a session with an open question for the user, it stays in Your Turn, as only the user can put a question away. list_sessions reports when a session was parked as parkedAt, and that day as parkedUntil.",
            schema(
                &[("sessionId", string()), ("until", string())],
                &["sessionId"],
            ),
        ),
        tool(
            "unpark_session",
            "Resume a parked session",
            "Resume a parked session's conversation in a new agent in its row. The session then has a new ID, which the result gives. Refused when another session already runs that conversation; the error names it.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "set_always_on",
            "Keep a session in Always On",
            "Keep a session in the Always On group of the user's queue, for one that is never finished, such as an assistant or a manager of other agents. Only the user decides what goes there: call it when they asked for it, or said yes when you offered it, and never on your own. Leave sessionId out for your own session. The group has a fixed place, and its row shows how the agents the session started stand. The session no longer moves to Working, Waiting on Others or Nothing to Do; what it asks the user still shows in Your Turn. report_turn_end refuses done in it. The mark stays when the session restarts. Give alwaysOn false to take it off. list_sessions gives isAlwaysOn.",
            schema(
                &[
                    ("sessionId", string()),
                    ("alwaysOn", json!({"type":"boolean","default":true})),
                ],
                &[],
            ),
        ),
        tool(
            "unpin_session",
            "Unpin the side panel session",
            "Move the pinned session back to the main area and close the side panel. Does nothing when no session is pinned.",
            empty_schema(),
        ),
        tool(
            "enter_focus_mode",
            "Enter focus mode",
            "Show only these sessions in agtk's session list, for a focus block. Every other session keeps running but is hidden: it leaves the list, the main area's tabs and session navigation, and select_session, open_diff and open_file refuse it. The pinned session always shows. Sessions started while focus mode is on, by the user or over MCP, join the set; a closed session leaves it. Calling this again replaces the set. It acts on the agtk window whose focus holds the session this MCP server runs in, or else the window used last: a session is in at most one window's focus set, so these sessions leave any other window's set (a window whose set empties exits focus mode), and windows out of focus mode hide them while this focus is on. Focus mode stays on, also across a restart of agtk, until exit_focus_mode or the user exits it. Every ID must be a live session from list_sessions. windowName names that window too, as the user can in the Focus Mode dialog: the name shows in its title and sidebar header and lasts beyond focus mode; an empty string clears it, and leaving it out keeps the current name. Returns focusMode, with the window's name as windowName.",
            schema(
                &[
                    (
                        "sessionIds",
                        json!({"type":"array","items":{"type":"string"},"minItems":1,"maxItems":200}),
                    ),
                    ("windowName", json!({"type":"string","maxLength":80})),
                ],
                &["sessionIds"],
            ),
        ),
        tool(
            "exit_focus_mode",
            "Exit focus mode",
            "Show every session in agtk's session list again. agtk keeps the focus set, which list_sessions still reports. Does nothing when focus mode is off. Returns focusMode.",
            empty_schema(),
        ),
        tool(
            "list_session_visits",
            "List session visits",
            "Read the log of which session was selected in the main area and when, oldest first. Each visit has at (milliseconds since the Unix epoch), sessionId and the session's name at that time. A visit lasts until the next one. The result also gives now, the current time: pass it as sinceMs the next time to read only what is new. limit keeps the latest visits, 200 by default. agtk keeps visits for 30 days. The pinned session and the time the user spends in other windows are not in the log.",
            schema(
                &[
                    ("sinceMs", json!({"type":"integer","minimum":0})),
                    ("limit", integer(1, 1_000)),
                ],
                &[],
            ),
        ),
        tool(
            "post_nudge",
            "Post a nudge",
            "Show one short message to the user in a colored bar above the pinned session's panel, and open the right sidebar. Use it to interrupt: too many sessions open, a session that waits for them, the end of a focus block. At most 300 characters. A new nudge replaces the one before. It stays until the user dismisses it or clear_nudge removes it; list_sessions gives the nudge that still shows as nudge, or null. Refused when no session is pinned.",
            schema(&[("text", string())], &["text"]),
        ),
        tool(
            "clear_nudge",
            "Clear the nudge",
            "Remove the nudge above the pinned session's panel. Does nothing when none shows.",
            empty_schema(),
        ),
        tool(
            "open_diff",
            "Open file diff",
            "Open a read-only diff from the selected agent worktree in agtk.",
            schema(
                &[
                    ("sessionId", string()),
                    (
                        "scope",
                        enum_values(&[
                            "all",
                            "staged",
                            "unstaged",
                            "untracked",
                            "committed",
                            "commit",
                        ]),
                    ),
                    ("path", string()),
                    ("commitId", string()),
                ],
                &["sessionId", "scope", "path"],
            ),
        ),
        tool(
            "open_file",
            "Open file",
            "Show a worktree file read-only in agtk, at an optional line and column. A PDF opens in the desktop's default app instead.",
            schema(
                &[
                    ("sessionId", string()),
                    ("path", string()),
                    ("line", integer(1, 10_000_000)),
                    ("column", integer(1, 100_000)),
                ],
                &["sessionId", "path"],
            ),
        ),
        tool(
            "open_board",
            "Open board",
            "Show the tasks of a project as a board in agtk's main area: a column per state, with whose move each task is and how many open tasks come after it. taskId opens one task next to the board. The tasks come from beads or Azure DevOps, and are only read. In a project without either, its agent sessions are the tasks and taskId is a session ID. projectRoot is the absolute path of the project, as list_sessions gives it.",
            schema(
                &[("projectRoot", string()), ("taskId", string())],
                &["projectRoot"],
            ),
        ),
        tool(
            "kill_session",
            "Close session",
            "Explicitly terminate one exact session and its child process group.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "rename_session",
            "Rename session",
            "Change one session's display name. Name your own session once, when agtk tells you that it made up the name. After that the name stays, so that the user can find the session by it, and agtk refuses another one from you. Set userAsked only when the user asked for this name.",
            schema(
                &[
                    ("sessionId", string()),
                    ("name", string()),
                    ("userAsked", json!({"type":"boolean","default":false})),
                ],
                &["sessionId", "name"],
            ),
        ),
        tool(
            "set_session_worktree",
            "Set session worktree",
            "Associate one session with a Git worktree: sidebar grouping, changes and Emacs follow it. The process keeps its own working directory. Call it with $AGTK_SESSION_ID after moving into a new worktree.",
            schema(
                &[("sessionId", string()), ("worktreePath", string())],
                &["sessionId", "worktreePath"],
            ),
        ),
        tool(
            "open_magit",
            "Open Magit",
            "Open one session's worktree in an existing or new graphical Emacs frame.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "open_branch_review",
            "Open branch review",
            "Open Emacs branch-review for one session's worktree and resolved base branch.",
            schema(&[("sessionId", string())], &["sessionId"]),
        ),
        tool(
            "list_agent_sessions",
            "List recent agent sessions",
            "Discover bounded recent Codex and Claude conversations that are not live.",
            schema(
                &[("limit", integer(1, 500)), ("maxAgeDays", integer(1, 3650))],
                &[],
            ),
        ),
        tool(
            "preview_agent_session",
            "Preview agent session",
            "Read bounded conversation context before restoring it.",
            provider_session_schema(true, false),
        ),
        tool(
            "restore_agent_session",
            "Restore agent session",
            "Resume one exact provider conversation in a chosen directory or worktree. agtk runs a conversation in one session only: when a parked or exited session has it, that one starts again in its row, and when a running session has it, this is refused and the error names that session, which send_input reaches.",
            provider_session_schema(false, true),
        ),
        tool(
            "worktree_list",
            "List worktrees",
            "Inspect deterministic worktree lifecycle and exact reap guards.",
            schema(&[("projectRoot", string())], &["projectRoot"]),
        ),
        tool(
            "worktree_create",
            "Create worktree",
            "Create a purpose-labelled worktree using the repository path convention.",
            schema(
                &[
                    ("projectRoot", string()),
                    ("branch", string()),
                    ("baseBranch", string()),
                    ("purpose", string()),
                ],
                &["projectRoot", "branch", "purpose"],
            ),
        ),
        tool(
            "worktree_reap",
            "Safely reap worktree",
            "Reap using exact HEAD and content-aware status tokens returned by worktree_list.",
            schema(
                &[
                    ("path", string()),
                    ("expectedHead", string()),
                    ("expectedStatusHash", string()),
                    ("deleteBranch", enum_values(&["auto", "never", "force"])),
                ],
                &["path", "expectedHead", "expectedStatusHash", "deleteBranch"],
            ),
        ),
        tool(
            "worktree_context",
            "Inspect worktree context",
            "Return project, grouped session, and optional lifecycle inventory context.",
            schema(&[("projectRoot", string())], &[]),
        ),
        tool(
            "list_pull_requests",
            "List pull requests",
            "List active Azure DevOps pull requests, local worktree matches, and persisted attention.",
            schema(&[("projectRoot", string())], &["projectRoot"]),
        ),
        tool(
            "acknowledge_pull_request",
            "Acknowledge PR attention",
            "Clear one exact current PR attention marker without changing Azure DevOps state.",
            schema(
                &[
                    ("projectRoot", string()),
                    ("pullRequestId", integer(1, u32::MAX)),
                    ("marker", enum_values(&["new", "published", "review"])),
                ],
                &["projectRoot", "pullRequestId", "marker"],
            ),
        ),
        tool(
            "set_auto_review",
            "Set automatic PR review",
            "Opt one project in or out of Codex launches for later PR attention changes.",
            schema(
                &[("projectRoot", string()), ("enabled", boolean())],
                &["projectRoot", "enabled"],
            ),
        ),
        tool(
            "launch_pr_review",
            "Launch PR review",
            "Launch a review of one active PR in its own detached pr-<id> checkout next to the project, with the agent, model and prompt from the PR review settings.",
            schema(
                &[
                    ("projectRoot", string()),
                    ("pullRequestId", integer(1, u32::MAX)),
                ],
                &["projectRoot", "pullRequestId"],
            ),
        ),
        tool(
            "list_claude_presets",
            "List Claude presets",
            "List the validated named Claude model and effort presets.",
            empty_schema(),
        ),
        tool(
            "set_claude_presets",
            "Set Claude presets",
            "Replace the bounded persisted list of named Claude model and effort presets.",
            schema(
                &[(
                    "presets",
                    json!({
                        "type":"array",
                        "maxItems":50,
                        "items":{
                            "type":"object",
                            "properties":{
                                "id":string(),
                                "name":string(),
                                "model":string(),
                                "effort":enum_values(&["auto","low","medium","high","xhigh","max","ultracode"])
                            },
                            "required":["id","name","model","effort"],
                            "additionalProperties":false
                        }
                    }),
                )],
                &["presets"],
            ),
        ),
        tool(
            "apply_claude_preset",
            "Apply Claude preset",
            "Send exact /model and /effort commands to one live Claude session.",
            schema(
                &[("sessionId", string()), ("presetId", string())],
                &["sessionId", "presetId"],
            ),
        ),
        tool(
            "post_brief",
            "Post to the daily brief",
            "Add or update items in the daily brief panel. Each item has a stable id (such as ado-pr:105687 or gmail:<threadId>), a section (such as Next action, Today or Waiting on you), text, an optional http(s) link, an optional timestamp, and an optional session for items about an agent session: its agtk session id, and its provider and conversationId from list_sessions. In the panel the session button selects that session; when it is closed, agtk finds a session on the same conversation or offers to restore it, which needs provider and conversationId. timestamp is when the thing the item is about happened or is due, such as when the mail came in or when the meeting starts. It is an ISO 8601 date or date and time, such as 2026-12-14, 2026-12-14T14:30 in local time, or 2026-12-14T13:30:00Z. The panel shows it small and gray after the text, so do not repeat it in text; leave it out when no time is useful. A post of an existing id without timestamp removes it. Posting an existing id updates it in place and keeps its read, hidden and done marks and its comment; a new id starts unread. replaceSections lists sections whose current items are replaced by the posted ones, in posted order; post no items for a section to empty it, and an empty section leaves the brief. retireIds takes items out. unhideIds shows hidden items again, for example when they need attention again; it does not change read or done. agtk remembers the marks of retired items for 30 days, so posting the same id again restores them. Every post, also one that changes nothing, resets the time since the last post in the panel's tab title, so the user can see the brief is being kept up. The user can comment on an item in the panel; only the panel can write a comment. Read it with get_brief, act on it, then clear it by passing its id and the commentedAt you read in clearComments, in the same post or a later one. That also works for a retired item. A comment whose commentedAt no longer matches was edited after you read it, so it stays: read it again. Clear a comment only once you have handled it, because the panel shows it as waiting until then. Hiding an item in the panel only moves it to the Hidden section. links sets the fixed links at the top of the panel, such as Google Calendar and Todoist, each with a label of up to 30 characters and an http(s) url; they stay until a post with links replaces them, and an empty list removes them. Returns the brief and the added, updated, retired, unhidden and commentsCleared ids.",
            schema(
                &[
                    (
                        "items",
                        json!({
                            "type":"array",
                            "maxItems":200,
                            "items":{
                                "type":"object",
                                "properties":{
                                    "id":string(),
                                    "section":string(),
                                    "text":string(),
                                    "link":string(),
                                    "timestamp":string(),
                                    "session":{
                                        "type":"object",
                                        "properties":{
                                            "id":string(),
                                            "provider":enum_values(&["codex", "claude"]),
                                            "conversationId":string()
                                        },
                                        "additionalProperties":false
                                    }
                                },
                                "required":["id","section","text"],
                                "additionalProperties":false
                            }
                        }),
                    ),
                    (
                        "replaceSections",
                        json!({"type":"array","items":{"type":"string"}}),
                    ),
                    (
                        "retireIds",
                        json!({"type":"array","items":{"type":"string"}}),
                    ),
                    (
                        "unhideIds",
                        json!({"type":"array","items":{"type":"string"}}),
                    ),
                    (
                        "clearComments",
                        json!({
                            "type":"array",
                            "items":{
                                "type":"object",
                                "properties":{
                                    "id":string(),
                                    "commentedAt":{"type":"integer","minimum":0}
                                },
                                "required":["id","commentedAt"],
                                "additionalProperties":false
                            }
                        }),
                    ),
                    (
                        "links",
                        json!({
                            "type":"array",
                            "maxItems":8,
                            "items":{
                                "type":"object",
                                "properties":{"label":string(),"url":string()},
                                "required":["label","url"],
                                "additionalProperties":false
                            }
                        }),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "get_brief",
            "Read the daily brief",
            "Return the daily brief: items in panel order with their read, hidden and done marks and comment, the order of the sections that hold items, the fixed links at the top of the panel, lastPostedAt, when an assistant last posted in Unix milliseconds, and retired, the marks and comments agtk still remembers for items no longer in the brief. comment is what the user wrote on an item in the panel, usually as they marked it done, such as \"replied by phone\" or \"won't do\", at commentedAt in Unix milliseconds; both are null without one. Read it as an instruction about that item from the user and act on it, then clear it with clearComments in post_brief. A comment stays pending until you clear it, also on a retired item, where it never expires, and on an item that is read, hidden or done, so always check all of items and retired for comments. read only says the user opened the item's link or session, or marked it done; the panel does not show it. done means the user marked the item done in the panel, at doneAt in Unix milliseconds, which also hides it; agtk changes nothing else, so complete the underlying task yourself. Apart from comments, skip or leave out items that are read, hidden or done.",
            empty_schema(),
        ),
        tool(
            "inspect_ui",
            "Inspect UI",
            "Return the bounded logical agtk widget tree without terminal or clipboard contents.",
            empty_schema(),
        ),
        tool(
            "capture_ui",
            "Capture UI",
            "Return an app-only PNG of the workspace or open transient surface.",
            empty_schema(),
        ),
        tool(
            "set_session_state",
            "Set readiness",
            "Mark an exact agent session busy, ready, waiting, or idle through the trusted local callback. waiting means waiting for the user; when others have the next step, use set_waiting_on_others.",
            schema(
                &[
                    ("sessionId", string()),
                    ("state", enum_values(&["busy", "ready", "waiting", "idle"])),
                ],
                &["sessionId", "state"],
            ),
        ),
        tool(
            "set_waiting_on_others",
            "Report that a session waits on others",
            "Report that the next step in your session is not the user's: a deploy or pipeline that has to finish, reviewers, another team, another session. A shell or monitor you left running to watch it does not count as work, so without this report nobody sees that you wait. Call it as the last thing in your turn. It is about your own session, so leave sessionId out. When the turn ends, the session goes to Waiting on Others in the user's queue right away instead of to Nothing to Do. An ask of yours stays in Your Turn next to it, so use both when both hold. reason says in a few words what you wait for, at most 120 characters, such as \"review of PR 1234\" or \"deploy to DEV\"; the session's row shows it. Also say what ends the wait when you know it, so that it cannot be forgotten: until, a time such as 2026-12-24T11:05 (local time unless it has an offset), for a timer, a check or a deploy that should be over by then; awaitedSessionId, the agtk session you wait for. When that time has passed without a new turn, or that session is closed, parked or exited, your session comes to Your Turn. So does one that gave neither, once nothing has happened for three days and it has no open pull request or agent at work. The report lasts until the session gets new work, or its pull request has a new comment, approval or vote against it or closes, or an agent it started finishes; report again after a new turn when you still wait, also when that turn only answered news from agtk that needed no work. The user can drag the session back. Give waiting false to take the report back. list_sessions gives a report that stands as waitingOnOthers, with since, reason, until and awaitedSessionId.",
            schema(
                &[
                    ("sessionId", string()),
                    ("waiting", json!({"type":"boolean","default":true})),
                    ("reason", json!({"type":"string","maxLength":120})),
                    ("until", string()),
                    ("awaitedSessionId", string()),
                ],
                &[],
            ),
        ),
        tool(
            "ask_user",
            "Ask the user something",
            "Ask the user for one thing the work in your session waits for: a decision, an approval, or something only they can do, such as sending a mail or logging in. The user has many sessions and sees the ask in their list, apart from your conversation, so it has to say enough to decide without reading back. Make one ask for each thing that can be answered apart. title is the question in one line of at most 200 characters, such as \"May the five Databricks PRs open, without auto-complete?\". about says what it is about: what each thing is, in words the user knows, what was checked, and what is not sure yet. advice is what you would do, and why. suggestedAnswers are the clear ways to settle it, which the user picks with one click. links are what to look at first, such as the PR, document or page, each with a label and an http(s) address or absolute path. tickets are the IDs of the tickets it is about, so that their cards on the board show it too. The texts are Markdown; write them in the language you use with the user. Also ask it in your message. An ask stays until it is settled, whatever you or a timer do in between, so never repeat one. The user answers in your session: that closes your only open ask, and with more of them you close the ones the answer settled with close_asks. A message that starts with an ask's title as a quote is the answer to that one, which is closed already. To change an ask, or open one again that was closed by a message that did not answer it, give its askId and only what changes. Do not use it for an offer, such as something you could also do next: put that in your message and end with report_turn_end and outcome read. When another agent started your session, that agent gets the ask instead, unless the user gave you this work themselves; it answers as a prompt. The result gives askId, and asks, your open ones with since, isForManager and putOffUntil.",
            schema(
                &[
                    ("sessionId", string()),
                    ("askId", string()),
                    ("title", json!({"type":"string","maxLength":200})),
                    ("about", json!({"type":"string","maxLength":4000})),
                    ("advice", json!({"type":"string","maxLength":2000})),
                    (
                        "suggestedAnswers",
                        json!({
                            "type":"array",
                            "maxItems":4,
                            "description":"Up to four answers, shown as buttons. A click sends the answer to you and closes the ask, with what the user typed next to it as a remark. text is a short answer in the user's words that settles the ask by itself, such as \"Yes\", \"Only the CO PR\", or \"Done\" for something only the user can do. result says what happens then, when that is not obvious. Set isAdvised on the one you advise. Give them also for a question with yes or no. Name each real choice, so no \"No\" that only leads to another question. Leave them out when the answer is open: the user can always type one. Put no facts in an answer that the user did not tell you.",
                            "items":{
                                "type":"object",
                                "properties":{
                                    "text":{"type":"string","maxLength":80},
                                    "result":{"type":"string","maxLength":600},
                                    "isAdvised":{"type":"boolean"}
                                },
                                "required":["text"],
                                "additionalProperties":false
                            }
                        }),
                    ),
                    (
                        "links",
                        json!({
                            "type":"array",
                            "maxItems":8,
                            "items":{
                                "type":"object",
                                "properties":{
                                    "label":{"type":"string","maxLength":80},
                                    "url":{"type":"string"}
                                },
                                "required":["label","url"],
                                "additionalProperties":false
                            }
                        }),
                    ),
                    (
                        "tickets",
                        json!({"type":"array","maxItems":20,"items":{"type":"string"}}),
                    ),
                ],
                &[],
            ),
        ),
        tool(
            "close_asks",
            "Close settled asks",
            "Close asks that are settled, because the user answered them or they no longer matter. askIds are the ones ask_user gave; list_sessions lists the open ones as asks. The user can close an ask too, and a message from the user closes it when it is your only one. The result gives asks, the ones that are still open.",
            schema(
                &[
                    ("sessionId", string()),
                    (
                        "askIds",
                        json!({"type":"array","minItems":1,"maxItems":50,"items":{"type":"string"}}),
                    ),
                ],
                &["askIds"],
            ),
        ),
        tool(
            "report_turn_end",
            "Report how your turn ended",
            "Report how your turn ended, so the user can see from the list whether you need them. Call it as the last thing in your turn. It is about your own session, so leave sessionId out. outcome done: the work the user gave you is finished and nothing is open, so the user can close the session. A half-finished task is not done. Refused while one of your asks is open, while the session's own pull request is open, or while an agent it started still works. done lasts until the session gets new work. outcome read: there is something to read and nothing waits for the user, such as an answer, a status or an offer of what you could do next. outcome none takes back what you reported. When the work waits for the user, use ask_user instead, and when others have the next step, set_waiting_on_others. An open ask or a wait is a report by itself, so then you need not call this. An agent that ends its turn without any of these is asked once how it ended. list_sessions gives doneAt.",
            schema(
                &[
                    ("sessionId", string()),
                    ("outcome", enum_values(&["done", "read", "none"])),
                ],
                &["outcome"],
            ),
        ),
        tool(
            "notify_when_done",
            "Hear when an agent is done",
            "Ask to hear each time the agent in another session stops, such as one you started with launch_agent, so you do not have to poll it. Call it from your own agtk session, for each session you want to follow, and end your turn when you have nothing else to do. agtk then sends you a prompt that starts with \"agtk has news from other agents\" once you rest at your input box: the agent ended its turn, asks something, waits on others, exited, or its session was closed. An agent that still waits for agents it started itself is not done yet. A stop that asks nothing of you comes along with the next news, or after 30 minutes: work the user gave that agent in its own session, a wait for something else such as a deploy or reviewers, or the same wait as before; after 10 minutes when it left work running in the background. It stays on for later turns of that agent, also when either session restarts; give notify false to turn it off. The result describes the session as it is now: when its state is already ready, idle or waiting, that stop is not sent to you, only the next one. notifiesWhenDone in list_sessions gives the sessions that hear about each one. Refused when that session already hears about yours.",
            schema(
                &[
                    ("sessionId", string()),
                    ("notify", json!({"type":"boolean","default":true})),
                ],
                &["sessionId"],
            ),
        ),
        tool(
            "message_manager",
            "Message the agent that started you",
            "Send a message to the agent that started your session through agtk, such as a result it needs or a question only it can answer. At most 4000 characters. agtk keeps it until that agent rests at its input box, so it never interrupts a turn or mixes with what the user types there; it can take a while when that agent is busy. When you cannot go on without the answer, end your turn after it and report set_waiting_on_others; the answer comes in as a prompt. Refused when no agent started your session, when it was started as independent, or when that agent's session is closed: then tell the user instead. The result gives the managerId, managerName and managerState.",
            schema(
                &[(
                    "text",
                    json!({"type":"string","minLength":1,"maxLength":4000}),
                )],
                &["text"],
            ),
        ),
    ]
}

fn tool(name: &str, title: &str, description: &str, input_schema: Value) -> Value {
    json!({"name":name,"title":title,"description":description,"inputSchema":input_schema})
}

fn empty_schema() -> Value {
    json!({"type":"object","properties":{},"additionalProperties":false})
}

fn schema(properties: &[(&str, Value)], required: &[&str]) -> Value {
    let properties = properties
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect::<Map<_, _>>();
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn launch_schema(agent: bool) -> Value {
    let mut properties = vec![
        ("cwd", string()),
        ("name", string()),
        ("projectRoot", string()),
        ("worktreePath", string()),
    ];
    let mut required = Vec::new();
    if agent {
        properties.insert(
            0,
            ("provider", enum_values(&["codex", "claude", "antigravity"])),
        );
        properties.push(("args", json!({"type":"array","items":{"type":"string"}})));
        properties.push(("initialInput", string()));
        properties.push(("model", string()));
        properties.push(("effort", string()));
        properties.push(("branch", string()));
        properties.push(("baseBranch", string()));
        properties.push(("purpose", string()));
        properties.push(("independent", json!({"type":"boolean","default":false})));
        required.push("provider");
    } else {
        properties.push(("initialCommand", string()));
    }
    schema(&properties, &required)
}

fn provider_session_schema(preview: bool, restore: bool) -> Value {
    let mut properties = vec![
        ("provider", enum_values(&["codex", "claude"])),
        ("providerSessionId", string()),
    ];
    if preview {
        properties.push(("maxMessages", integer(1, 100)));
    }
    if restore {
        properties.extend([
            ("cwd", string()),
            ("projectRoot", string()),
            ("worktreePath", string()),
            ("name", string()),
        ]);
    }
    schema(&properties, &["provider", "providerSessionId"])
}

fn string() -> Value {
    json!({"type":"string"})
}

fn boolean() -> Value {
    json!({"type":"boolean"})
}

fn integer(minimum: u32, maximum: u32) -> Value {
    json!({"type":"integer","minimum":minimum,"maximum":maximum})
}

fn enum_values(values: &[&str]) -> Value {
    json!({"type":"string","enum":values})
}
