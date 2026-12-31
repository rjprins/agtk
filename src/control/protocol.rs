use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use crate::appearance::ThemeKey;
use crate::ask::{self, AskLink, SuggestedAnswer};
use crate::azure::PrAttention;
use crate::brief::BriefPostParams;
use crate::claude_presets::{ClaudeModelPreset, ClaudePresetPreferences};
use crate::history::submitted_prompt;
use crate::providers::AgentProvider;
use crate::session::SessionKind;
use crate::shortcuts::ShortcutAction;
use crate::worktrees::{DeleteBranch, is_valid_branch_name};

pub const PROTOCOL_VERSION: u16 = 1;
pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);
const PR_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const DIFF_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
/// Listing inspects every worktree, and a repository can have dozens.
const WORKTREE_CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REQUEST_ID_CHARS: usize = 128;
const MAX_SESSION_ID_CHARS: usize = 128;
const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_TEXT_LINES: u32 = 20_000;
const MAX_VISITS: u32 = 1_000;
/// A nudge is one glance, not a message to read.
const MAX_NUDGE_CHARS: usize = 300;
/// What a session waits for is one line on its row.
pub const MAX_WAIT_REASON_CHARS: usize = 120;
/// A longer question belongs in the agent's message; the row shows one line.
pub const MAX_QUESTION_CHARS: usize = 200;
/// A message to a manager is a report or a question, not a document.
const MAX_MANAGER_MESSAGE_CHARS: usize = 4_000;
/// More sessions than anyone works on at once, and fewer than a request allows.
const MAX_FOCUS_SESSIONS: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct ControlRequest {
    pub version: u16,
    pub id: String,
    pub command: ControlCommand,
    /// The agtk session the caller runs in, if any. agtk acts in the window
    /// whose focus holds it, so what an agent starts shows next to it.
    pub origin_session_id: Option<String>,
}

impl ControlRequest {
    /// A request from this process, which names its agtk session when it
    /// runs in one.
    pub fn new(id: String, command: ControlCommand) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            id,
            command,
            origin_session_id: std::env::var("AGTK_SESSION_ID")
                .ok()
                .filter(|id| !id.is_empty()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ControlCommand {
    AppGetState,
    UiInspect,
    UiCapture,
    UiShow(UiShowParams),
    UiOpenDiff(UiOpenDiffParams),
    UiOpenFile(UiOpenFileParams),
    UiOpenBoard(UiOpenBoardParams),
    AppearanceSet(AppearanceSetParams),
    ShortcutSet(ShortcutSetParams),
    StateHookGet,
    StateHookSet(StateHookSetParams),
    ProjectSet(ProjectSetParams),
    ProjectRemove(ProjectRemoveParams),
    ProjectShelve(ProjectShelveParams),
    ProjectUnshelve(ProjectUnshelveParams),
    WorktreeList(WorktreeListParams),
    WorktreeCreate(WorktreeCreateParams),
    WorktreeReap(WorktreeReapParams),
    PrList(PrListParams),
    PrAcknowledge(PrAcknowledgeParams),
    PrSetAutoReview(PrSetAutoReviewParams),
    PrLaunchReview(PrLaunchReviewParams),
    ClaudePresetsSet(ClaudePresetsSetParams),
    ClaudePresetsGet,
    ClaudePresetApply(ClaudePresetApplyParams),
    BriefPost(BriefPostParams),
    BriefGet,
    /// Shows a short message above the pinned session's panel.
    NudgePost(NudgePostParams),
    NudgeClear,
    AgentList(AgentListParams),
    AgentPreview(AgentPreviewParams),
    AgentRestore(AgentRestoreParams),
    SessionCreate(CreateSessionParams),
    SessionSelect(SessionIdParams),
    /// Shows one session in the right sidebar's panel, next to the selected one.
    SessionPin(SessionIdParams),
    SessionUnpin,
    /// Shows only these sessions in the session list until `FocusExit`.
    FocusEnter(FocusEnterParams),
    FocusExit,
    /// The log of which session was selected when.
    SessionVisits(SessionVisitsParams),
    SessionSendInput(SendInputParams),
    SessionGetText(GetTextParams),
    SessionRename(RenameSessionParams),
    SessionSetWorktree(SetSessionWorktreeParams),
    SessionClose(CloseSessionParams),
    SessionRestart(SessionIdParams),
    SessionFork(SessionIdParams),
    /// Stops an agent but keeps its row, saved, until `SessionUnpark` resumes it.
    SessionPark(SessionParkParams),
    /// Resumes a parked agent's conversation in its row.
    SessionUnpark(SessionIdParams),
    /// Keeps a session in Always On, or no longer.
    SessionSetAlwaysOn(SessionSetAlwaysOnParams),
    SessionSetState(SessionSetStateParams),
    /// An agent's report that it waits on others, or no longer does.
    SessionSetWaitingOnOthers(SessionSetWaitingOnOthersParams),
    SessionReportTurnEnd(SessionReportTurnEndParams),
    /// What an agent needs from the user, or from the agent that started it.
    SessionAskUser(SessionAskUserParams),
    SessionCloseAsks(SessionCloseAsksParams),
    /// The calling agent wants to hear when the session's agent stops, or no longer.
    SessionNotifyWhenDone(SessionNotifyWhenDoneParams),
    /// Text for the agent that started the calling one.
    SessionMessageManager(SessionMessageManagerParams),
    SessionOpenMagit(SessionIdParams),
    SessionOpenBranchReview(SessionIdParams),
}

pub fn control_timeout(command: &ControlCommand) -> Duration {
    match command {
        ControlCommand::PrList(_)
        | ControlCommand::PrAcknowledge(_)
        | ControlCommand::PrSetAutoReview(_)
        | ControlCommand::PrLaunchReview(_) => PR_CONTROL_TIMEOUT,
        ControlCommand::UiOpenDiff(_) | ControlCommand::UiOpenFile(_) => DIFF_CONTROL_TIMEOUT,
        ControlCommand::WorktreeList(_)
        | ControlCommand::WorktreeCreate(_)
        | ControlCommand::WorktreeReap(_) => WORKTREE_CONTROL_TIMEOUT,
        _ => DEFAULT_CONTROL_TIMEOUT,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateSessionParams {
    pub kind: SessionKind,
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub name: Option<String>,
    pub project_root: Option<PathBuf>,
    pub worktree_path: Option<PathBuf>,
    pub initial_input: Option<String>,
    /// The session works for the user, not for the agent that asks for it, so
    /// agtk does not record that one as its starter.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub independent: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionIdParams {
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SendInputParams {
    pub session_id: String,
    pub text: String,
    #[serde(default = "default_true")]
    pub append_enter: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NudgePostParams {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FocusEnterParams {
    pub session_ids: Vec<String>,
    /// Names the window as well; an empty name clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionVisitsParams {
    /// Only visits at or after this time, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub since_ms: u64,
    /// The latest visits win when there are more.
    #[serde(default = "default_visit_limit")]
    pub limit: u32,
}

impl Default for SessionVisitsParams {
    fn default() -> Self {
        Self {
            since_ms: 0,
            limit: default_visit_limit(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetTextParams {
    pub session_id: String,
    #[serde(default = "default_text_lines")]
    pub lines: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenameSessionParams {
    pub session_id: String,
    pub name: String,
    /// The user asked for this name. An agent may otherwise name its own session
    /// only while that has a name agtk made up.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_asked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetSessionWorktreeParams {
    pub session_id: String,
    pub worktree_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CloseSessionParams {
    pub session_id: String,
    #[serde(default)]
    pub allow_missing: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppearanceSetParams {
    pub theme: Option<ThemeKey>,
    pub follow_system: Option<bool>,
    pub font: Option<String>,
    pub ui_font_size: Option<u8>,
    /// The text size of the reader view.
    pub reader_font_size: Option<u8>,
    pub viewer_font_size: Option<u8>,
    /// The point size of the terminal in the pinned session's panel.
    pub pinned_font_size: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutSetParams {
    pub action: ShortcutAction,
    pub accelerator: Option<String>,
    #[serde(default)]
    pub reset: bool,
}

/// Replaces the state hook. Without a command, no hook runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StateHookSetParams {
    pub command: Option<String>,
    #[serde(default = "crate::state_hook::default_states")]
    pub states: Vec<AgentSignalState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectSetParams {
    pub root: PathBuf,
    pub is_pinned: Option<bool>,
    pub is_collapsed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRemoveParams {
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectShelveParams {
    pub root: PathBuf,
    /// Also when an agent is at work, or a session cannot come back as it was.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectUnshelveParams {
    pub root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeListParams {
    pub project_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeCreateParams {
    pub project_root: PathBuf,
    pub branch: String,
    pub base_branch: Option<String>,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorktreeReapParams {
    pub path: PathBuf,
    pub expected_head: String,
    pub expected_status_hash: String,
    pub delete_branch: DeleteBranch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrListParams {
    pub project_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrAcknowledgeParams {
    pub project_root: PathBuf,
    pub pull_request_id: u64,
    pub marker: PrAttention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrSetAutoReviewParams {
    pub project_root: PathBuf,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrLaunchReviewParams {
    pub project_root: PathBuf,
    pub pull_request_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudePresetsSetParams {
    pub presets: Vec<ClaudeModelPreset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudePresetApplyParams {
    pub session_id: String,
    pub preset_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentListParams {
    #[serde(default = "default_agent_limit")]
    pub limit: u32,
    #[serde(default = "default_agent_max_age_days")]
    pub max_age_days: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentPreviewParams {
    pub provider: AgentProvider,
    pub provider_session_id: String,
    #[serde(default = "default_preview_messages")]
    pub max_messages: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentRestoreParams {
    pub provider: AgentProvider,
    pub provider_session_id: String,
    pub cwd: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub worktree_path: Option<PathBuf>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentSignalState {
    Busy,
    Ready,
    Waiting,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSetStateParams {
    pub session_id: String,
    pub state: AgentSignalState,
    /// The provider conversation the agent is on now, as its hook reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The prompt the user just submitted, as the agent's hook reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The id of that prompt in the agent's log, which says who sent it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    /// The agent's closing message, or the end of it, when its turn ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    /// The agent left something running that can start its next turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_background_work: bool,
    /// The hook passes the `note` in the answer on to the agent. With a note at
    /// the end of a turn, that turn goes on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_note: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSetWaitingOnOthersParams {
    pub session_id: String,
    /// False takes the report back.
    #[serde(default = "default_true")]
    pub waiting: bool,
    /// What the session waits for, as one short line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// When the wait should be over, such as `2026-12-24T11:05`, local time
    /// unless it has an offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// The session it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaited_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionParkParams {
    pub session_id: String,
    /// When the session comes back to the user, such as `2027-01-04`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSetAlwaysOnParams {
    pub session_id: String,
    /// False takes the session out of Always On.
    #[serde(default = "default_true")]
    pub always_on: bool,
}

/// How an agent's turn ended. That others have the next step is
/// `session.set_waiting_on_others`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnOutcome {
    /// The user has to answer something. How agents asked before there was
    /// `session.ask_user`.
    Question,
    /// The work is finished and nothing is open.
    Done,
    /// There is something to read, such as an answer or an offer, and nothing
    /// waits for the user.
    Read,
    /// Takes back what was reported.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionReportTurnEndParams {
    pub session_id: String,
    pub outcome: TurnOutcome,
    /// What the user has to answer, as one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

/// A new ask, or a change to the one that `ask_id` names, which opens it again
/// when it was closed. A change keeps what it leaves out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionAskUserParams {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_id: Option<String>,
    /// What it asks, as one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What the user has to know to decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<String>,
    /// Answers the user can give with one click.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_answers: Option<Vec<SuggestedAnswer>>,
    /// From an agent that started before there were suggested answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_yes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_no: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<AskLink>>,
    /// The tickets it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tickets: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionCloseAsksParams {
    pub session_id: String,
    pub ask_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionNotifyWhenDoneParams {
    pub session_id: String,
    /// False turns it off again.
    #[serde(default = "default_true")]
    pub notify: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionMessageManagerParams {
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UiSurface {
    Launch,
    Appearance,
    Shortcuts,
    Search,
    Changes,
    Files,
    Brief,
    Updates,
    Worktrees,
    Agents,
    PullRequests,
    ReviewSettings,
    ClaudeModels,
    /// The close prompt for the selected session, when its worktree could go with it.
    CloseSession,
    /// The dialog that picks the sessions focus mode shows.
    Focus,
    /// The selected Claude session's reader view.
    Reader,
    /// The page in Preferences that lets the user's phone in.
    Phone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiShowParams {
    pub surface: UiSurface,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiDiffScope {
    All,
    Staged,
    Unstaged,
    Untracked,
    Committed,
    Commit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiOpenDiffParams {
    pub session_id: String,
    pub scope: UiDiffScope,
    pub path: String,
    pub commit_id: Option<String>,
}

/// Shows a file read-only. `path` is relative to the session worktree or absolute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiOpenFileParams {
    pub session_id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
}

/// Shows the project's board, with one task opened when `taskId` names one. The
/// tasks are those of its ticket system, or else its sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiOpenBoardParams {
    pub project_root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidRequest,
    UnsupportedVersion,
    MethodNotFound,
    NotImplemented,
    InvalidParams,
    RequestTooLarge,
    SessionNotFound,
    OperationRefused,
    InternalError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlResponse {
    pub version: u16,
    pub id: String,
    pub body: ResponseBody,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResponseBody {
    Success(Value),
    Failure(ControlError),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WireRequest {
    version: u16,
    id: String,
    method: String,
    #[serde(default = "empty_params")]
    params: Value,
    #[serde(default)]
    origin_session_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EncodedRequest<'a> {
    version: u16,
    id: &'a str,
    method: &'a str,
    params: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin_session_id: Option<&'a str>,
}

#[derive(Serialize)]
struct EncodedSuccessResponse<'a> {
    version: u16,
    id: &'a str,
    result: &'a Value,
}

#[derive(Serialize)]
struct EncodedFailureResponse<'a> {
    version: u16,
    id: &'a str,
    error: &'a ControlError,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecodedSuccessResponse {
    version: u16,
    id: String,
    result: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DecodedFailureResponse {
    version: u16,
    id: String,
    error: ControlError,
}

pub fn decode_request(bytes: &[u8]) -> Result<ControlRequest, ControlError> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err(ControlError::new(
            ErrorCode::RequestTooLarge,
            "Request exceeds the 1 MiB limit",
        ));
    }
    let wire: WireRequest = serde_json::from_slice(bytes).map_err(|error| {
        ControlError::with_details(
            ErrorCode::InvalidRequest,
            "Request is not a valid protocol envelope",
            json!({ "reason": error.to_string() }),
        )
    })?;
    if wire.version != PROTOCOL_VERSION {
        return Err(ControlError::with_details(
            ErrorCode::UnsupportedVersion,
            "Protocol version is not supported",
            json!({ "supported": [PROTOCOL_VERSION], "received": wire.version }),
        ));
    }
    validate_id("requestId", &wire.id, MAX_REQUEST_ID_CHARS)?;
    if let Some(origin) = &wire.origin_session_id {
        validate_id("originSessionId", origin, MAX_SESSION_ID_CHARS)?;
    }

    let command = match wire.method.as_str() {
        "app.get_state" => {
            decode_empty_params(wire.params)?;
            ControlCommand::AppGetState
        }
        "ui.inspect" => {
            decode_empty_params(wire.params)?;
            ControlCommand::UiInspect
        }
        "ui.capture" => {
            decode_empty_params(wire.params)?;
            ControlCommand::UiCapture
        }
        "ui.show" => ControlCommand::UiShow(decode_params(wire.params)?),
        "ui.open_diff" => {
            let params: UiOpenDiffParams = decode_params(wire.params)?;
            validate_ui_open_diff(&params)?;
            ControlCommand::UiOpenDiff(params)
        }
        "ui.open_file" => {
            let params: UiOpenFileParams = decode_params(wire.params)?;
            validate_ui_open_file(&params)?;
            ControlCommand::UiOpenFile(params)
        }
        "ui.open_board" => {
            let params: UiOpenBoardParams = decode_params(wire.params)?;
            validate_ui_open_board(&params)?;
            ControlCommand::UiOpenBoard(params)
        }
        "appearance.set" => {
            let params: AppearanceSetParams = decode_params(wire.params)?;
            validate_appearance(&params)?;
            ControlCommand::AppearanceSet(params)
        }
        "shortcut.set" => {
            let params: ShortcutSetParams = decode_params(wire.params)?;
            validate_shortcut(&params)?;
            ControlCommand::ShortcutSet(params)
        }
        "state_hook.get" => {
            decode_empty_params(wire.params)?;
            ControlCommand::StateHookGet
        }
        "state_hook.set" => {
            let params: StateHookSetParams = decode_params(wire.params)?;
            validate_state_hook(&params)?;
            ControlCommand::StateHookSet(params)
        }
        "project.set" => {
            let params: ProjectSetParams = decode_params(wire.params)?;
            validate_project(&params)?;
            ControlCommand::ProjectSet(params)
        }
        "project.remove" => {
            let params: ProjectRemoveParams = decode_params(wire.params)?;
            validate_absolute_path(&params.root, "project root")?;
            ControlCommand::ProjectRemove(params)
        }
        "project.shelve" => {
            let params: ProjectShelveParams = decode_params(wire.params)?;
            validate_absolute_path(&params.root, "project root")?;
            ControlCommand::ProjectShelve(params)
        }
        "project.unshelve" => {
            let params: ProjectUnshelveParams = decode_params(wire.params)?;
            validate_absolute_path(&params.root, "project root")?;
            ControlCommand::ProjectUnshelve(params)
        }
        "worktree.list" => {
            let params: WorktreeListParams = decode_params(wire.params)?;
            validate_absolute_path(&params.project_root, "project root")?;
            ControlCommand::WorktreeList(params)
        }
        "worktree.create" => {
            let params: WorktreeCreateParams = decode_params(wire.params)?;
            validate_worktree_create(&params)?;
            ControlCommand::WorktreeCreate(params)
        }
        "worktree.reap" => {
            let params: WorktreeReapParams = decode_params(wire.params)?;
            validate_worktree_reap(&params)?;
            ControlCommand::WorktreeReap(params)
        }
        "pr.list" => {
            let params: PrListParams = decode_params(wire.params)?;
            validate_pr_project(&params.project_root)?;
            ControlCommand::PrList(params)
        }
        "pr.acknowledge" => {
            let params: PrAcknowledgeParams = decode_params(wire.params)?;
            validate_pr_project(&params.project_root)?;
            validate_pr_id(params.pull_request_id)?;
            ControlCommand::PrAcknowledge(params)
        }
        "pr.set_auto_review" => {
            let params: PrSetAutoReviewParams = decode_params(wire.params)?;
            validate_pr_project(&params.project_root)?;
            ControlCommand::PrSetAutoReview(params)
        }
        "pr.launch_review" => {
            let params: PrLaunchReviewParams = decode_params(wire.params)?;
            validate_pr_project(&params.project_root)?;
            validate_pr_id(params.pull_request_id)?;
            ControlCommand::PrLaunchReview(params)
        }
        "claude.presets_set" => {
            let params: ClaudePresetsSetParams = decode_params(wire.params)?;
            ClaudePresetPreferences::new(params.presets.clone())
                .map_err(|error| invalid_params(&error.to_string()))?;
            ControlCommand::ClaudePresetsSet(params)
        }
        "claude.presets_get" => {
            decode_empty_params(wire.params)?;
            ControlCommand::ClaudePresetsGet
        }
        "claude.preset_apply" => {
            let params: ClaudePresetApplyParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            validate_preset_id(&params.preset_id)?;
            ControlCommand::ClaudePresetApply(params)
        }
        "brief.post" => {
            let params: BriefPostParams = decode_params(wire.params)?;
            params
                .validate()
                .map_err(|error| invalid_params(&error.to_string()))?;
            ControlCommand::BriefPost(params)
        }
        "brief.get" => {
            decode_empty_params(wire.params)?;
            ControlCommand::BriefGet
        }
        "nudge.post" => {
            let params: NudgePostParams = decode_params(wire.params)?;
            if params.text.trim().is_empty() {
                return Err(invalid_params("text cannot be empty"));
            }
            if params.text.chars().count() > MAX_NUDGE_CHARS {
                return Err(invalid_params("text is longer than 300 characters"));
            }
            ControlCommand::NudgePost(params)
        }
        "nudge.clear" => {
            decode_empty_params(wire.params)?;
            ControlCommand::NudgeClear
        }
        "agent.list" => {
            let params: AgentListParams = decode_params(wire.params)?;
            validate_agent_list(&params)?;
            ControlCommand::AgentList(params)
        }
        "agent.preview" => {
            let params: AgentPreviewParams = decode_params(wire.params)?;
            validate_agent_preview(&params)?;
            ControlCommand::AgentPreview(params)
        }
        "agent.restore" => {
            let params: AgentRestoreParams = decode_params(wire.params)?;
            validate_agent_restore(&params)?;
            ControlCommand::AgentRestore(params)
        }
        "session.create" => {
            let params: CreateSessionParams = decode_params(wire.params)?;
            validate_create_session(&params)?;
            ControlCommand::SessionCreate(params)
        }
        "session.select" => ControlCommand::SessionSelect(decode_session_params(wire.params)?),
        "session.pin" => ControlCommand::SessionPin(decode_session_params(wire.params)?),
        "session.unpin" => {
            decode_empty_params(wire.params)?;
            ControlCommand::SessionUnpin
        }
        "focus.enter" => {
            let params: FocusEnterParams = decode_params(wire.params)?;
            if params.session_ids.is_empty() {
                return Err(invalid_params("sessionIds needs at least one session"));
            }
            if params.session_ids.len() > MAX_FOCUS_SESSIONS {
                return Err(invalid_params("sessionIds lists more than 200 sessions"));
            }
            for id in &params.session_ids {
                validate_session_id(id)?;
            }
            ControlCommand::FocusEnter(params)
        }
        "focus.exit" => {
            decode_empty_params(wire.params)?;
            ControlCommand::FocusExit
        }
        "session.send_input" => {
            let params: SendInputParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            if params.text.len() > MAX_INPUT_BYTES {
                return Err(invalid_params("text exceeds the 64 KiB limit"));
            }
            ControlCommand::SessionSendInput(params)
        }
        "session.visits" => {
            let params: SessionVisitsParams = decode_params(wire.params)?;
            if !(1..=MAX_VISITS).contains(&params.limit) {
                return Err(invalid_params("limit must be between 1 and 1000"));
            }
            ControlCommand::SessionVisits(params)
        }
        "session.get_text" => {
            let params: GetTextParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            if !(1..=MAX_TEXT_LINES).contains(&params.lines) {
                return Err(invalid_params("lines must be between 1 and 20000"));
            }
            ControlCommand::SessionGetText(params)
        }
        "session.rename" => {
            let params: RenameSessionParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            validate_name(&params.name)?;
            ControlCommand::SessionRename(params)
        }
        "session.set_worktree" => {
            let params: SetSessionWorktreeParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            validate_absolute_path(&params.worktree_path, "worktree path")?;
            ControlCommand::SessionSetWorktree(params)
        }
        "session.close" => {
            let params: CloseSessionParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            ControlCommand::SessionClose(params)
        }
        "session.set_state" => {
            let mut params: SessionSetStateParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            if let Some(conversation_id) = &params.conversation_id {
                validate_provider_session_id(conversation_id)?;
            }
            params.prompt = params.prompt.as_deref().and_then(submitted_prompt);
            if let Some(prompt_id) = &params.prompt_id {
                validate_provider_session_id(prompt_id)?;
            }
            ControlCommand::SessionSetState(params)
        }
        "session.set_waiting_on_others" => {
            let mut params: SessionSetWaitingOnOthersParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            params.reason = params.reason.as_deref().and_then(one_line);
            let has_details = params.reason.is_some()
                || params.until.is_some()
                || params.awaited_session_id.is_some();
            if has_details && !params.waiting {
                return Err(invalid_params(
                    "reason, until and awaitedSessionId only go with waiting",
                ));
            }
            if let Some(until) = &params.until {
                validate_local_time(until, "until")?;
            }
            if let Some(awaited) = &params.awaited_session_id {
                validate_session_id(awaited)?;
                if *awaited == params.session_id {
                    return Err(invalid_params("a session cannot wait for itself"));
                }
            }
            if let Some(reason) = &params.reason
                && reason.chars().count() > MAX_WAIT_REASON_CHARS
            {
                return Err(invalid_params("reason is longer than 120 characters"));
            }
            ControlCommand::SessionSetWaitingOnOthers(params)
        }
        "session.report_turn_end" => {
            let mut params: SessionReportTurnEndParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            params.question = params.question.as_deref().and_then(one_line);
            match (&params.question, params.outcome) {
                (None, TurnOutcome::Question) => {
                    return Err(invalid_params("a question outcome needs the question"));
                }
                (Some(_), TurnOutcome::Done | TurnOutcome::Read | TurnOutcome::None) => {
                    return Err(invalid_params("question only goes with a question outcome"));
                }
                (Some(question), TurnOutcome::Question)
                    if question.chars().count() > MAX_QUESTION_CHARS =>
                {
                    return Err(invalid_params("question is longer than 200 characters"));
                }
                _ => {}
            }
            ControlCommand::SessionReportTurnEnd(params)
        }
        "session.ask_user" => {
            let mut params: SessionAskUserParams = decode_params(wire.params)?;
            validate_ask(&mut params)?;
            ControlCommand::SessionAskUser(params)
        }
        "session.close_asks" => {
            let params: SessionCloseAsksParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            if params.ask_ids.is_empty() || params.ask_ids.len() > 50 {
                return Err(invalid_params("askIds needs between 1 and 50 ask IDs"));
            }
            for ask_id in &params.ask_ids {
                validate_id("ask ID", ask_id, 40)?;
            }
            ControlCommand::SessionCloseAsks(params)
        }
        "session.notify_when_done" => {
            let params: SessionNotifyWhenDoneParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            ControlCommand::SessionNotifyWhenDone(params)
        }
        "session.message_manager" => {
            let params: SessionMessageManagerParams = decode_params(wire.params)?;
            if params.text.trim().is_empty() {
                return Err(invalid_params("text is empty"));
            }
            if params.text.chars().count() > MAX_MANAGER_MESSAGE_CHARS {
                return Err(invalid_params("text is longer than 4000 characters"));
            }
            ControlCommand::SessionMessageManager(params)
        }
        "session.restart" => ControlCommand::SessionRestart(decode_session_params(wire.params)?),
        "session.fork" => ControlCommand::SessionFork(decode_session_params(wire.params)?),
        "session.park" => {
            let params: SessionParkParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            if let Some(until) = &params.until {
                validate_local_time(until, "until")?;
            }
            ControlCommand::SessionPark(params)
        }
        "session.unpark" => ControlCommand::SessionUnpark(decode_session_params(wire.params)?),
        "session.set_always_on" => {
            let params: SessionSetAlwaysOnParams = decode_params(wire.params)?;
            validate_session_id(&params.session_id)?;
            ControlCommand::SessionSetAlwaysOn(params)
        }
        "session.open_magit" => {
            ControlCommand::SessionOpenMagit(decode_session_params(wire.params)?)
        }
        "session.open_branch_review" => {
            ControlCommand::SessionOpenBranchReview(decode_session_params(wire.params)?)
        }
        _ => {
            return Err(ControlError::with_details(
                ErrorCode::MethodNotFound,
                "Control method is not supported",
                json!({ "method": wire.method }),
            ));
        }
    };

    Ok(ControlRequest {
        version: wire.version,
        id: wire.id,
        command,
        origin_session_id: wire.origin_session_id,
    })
}

pub fn encode_request(request: &ControlRequest) -> serde_json::Result<String> {
    let (method, params) = request.command.wire_parts()?;
    let mut encoded = serde_json::to_string(&EncodedRequest {
        version: request.version,
        id: &request.id,
        method,
        params,
        origin_session_id: request.origin_session_id.as_deref(),
    })?;
    encoded.push('\n');
    Ok(encoded)
}

pub fn encode_response(response: &ControlResponse) -> serde_json::Result<String> {
    let mut encoded = match &response.body {
        ResponseBody::Success(result) => serde_json::to_string(&EncodedSuccessResponse {
            version: response.version,
            id: &response.id,
            result,
        })?,
        ResponseBody::Failure(error) => serde_json::to_string(&EncodedFailureResponse {
            version: response.version,
            id: &response.id,
            error,
        })?,
    };
    encoded.push('\n');
    Ok(encoded)
}

pub fn decode_response(bytes: &[u8]) -> Result<ControlResponse, ControlError> {
    let value: Value = serde_json::from_slice(bytes).map_err(invalid_response)?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid_response("response is not an object"))?;
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    if has_result == has_error {
        return Err(invalid_response(
            "response must contain exactly one of result or error",
        ));
    }

    let response = if has_result {
        let decoded: DecodedSuccessResponse =
            serde_json::from_value(value).map_err(invalid_response)?;
        ControlResponse {
            version: decoded.version,
            id: decoded.id,
            body: ResponseBody::Success(decoded.result),
        }
    } else {
        let decoded: DecodedFailureResponse =
            serde_json::from_value(value).map_err(invalid_response)?;
        ControlResponse {
            version: decoded.version,
            id: decoded.id,
            body: ResponseBody::Failure(decoded.error),
        }
    };
    if response.version != PROTOCOL_VERSION {
        return Err(ControlError::new(
            ErrorCode::UnsupportedVersion,
            "Response protocol version is not supported",
        ));
    }
    validate_id("responseId", &response.id, MAX_REQUEST_ID_CHARS)?;
    Ok(response)
}

impl ControlCommand {
    pub const fn method(&self) -> &'static str {
        match self {
            Self::AppGetState => "app.get_state",
            Self::UiInspect => "ui.inspect",
            Self::UiCapture => "ui.capture",
            Self::UiShow(_) => "ui.show",
            Self::UiOpenDiff(_) => "ui.open_diff",
            Self::UiOpenFile(_) => "ui.open_file",
            Self::UiOpenBoard(_) => "ui.open_board",
            Self::AppearanceSet(_) => "appearance.set",
            Self::ShortcutSet(_) => "shortcut.set",
            Self::StateHookGet => "state_hook.get",
            Self::StateHookSet(_) => "state_hook.set",
            Self::ProjectSet(_) => "project.set",
            Self::ProjectRemove(_) => "project.remove",
            Self::ProjectShelve(_) => "project.shelve",
            Self::ProjectUnshelve(_) => "project.unshelve",
            Self::WorktreeList(_) => "worktree.list",
            Self::WorktreeCreate(_) => "worktree.create",
            Self::WorktreeReap(_) => "worktree.reap",
            Self::PrList(_) => "pr.list",
            Self::PrAcknowledge(_) => "pr.acknowledge",
            Self::PrSetAutoReview(_) => "pr.set_auto_review",
            Self::PrLaunchReview(_) => "pr.launch_review",
            Self::ClaudePresetsSet(_) => "claude.presets_set",
            Self::ClaudePresetsGet => "claude.presets_get",
            Self::ClaudePresetApply(_) => "claude.preset_apply",
            Self::BriefPost(_) => "brief.post",
            Self::BriefGet => "brief.get",
            Self::NudgePost(_) => "nudge.post",
            Self::NudgeClear => "nudge.clear",
            Self::AgentList(_) => "agent.list",
            Self::AgentPreview(_) => "agent.preview",
            Self::AgentRestore(_) => "agent.restore",
            Self::SessionCreate(_) => "session.create",
            Self::SessionSelect(_) => "session.select",
            Self::SessionPin(_) => "session.pin",
            Self::SessionUnpin => "session.unpin",
            Self::FocusEnter(_) => "focus.enter",
            Self::FocusExit => "focus.exit",
            Self::SessionVisits(_) => "session.visits",
            Self::SessionSendInput(_) => "session.send_input",
            Self::SessionGetText(_) => "session.get_text",
            Self::SessionRename(_) => "session.rename",
            Self::SessionSetWorktree(_) => "session.set_worktree",
            Self::SessionClose(_) => "session.close",
            Self::SessionRestart(_) => "session.restart",
            Self::SessionFork(_) => "session.fork",
            Self::SessionPark(_) => "session.park",
            Self::SessionUnpark(_) => "session.unpark",
            Self::SessionSetAlwaysOn(_) => "session.set_always_on",
            Self::SessionSetState(_) => "session.set_state",
            Self::SessionSetWaitingOnOthers(_) => "session.set_waiting_on_others",
            Self::SessionReportTurnEnd(_) => "session.report_turn_end",
            Self::SessionAskUser(_) => "session.ask_user",
            Self::SessionCloseAsks(_) => "session.close_asks",
            Self::SessionNotifyWhenDone(_) => "session.notify_when_done",
            Self::SessionMessageManager(_) => "session.message_manager",
            Self::SessionOpenMagit(_) => "session.open_magit",
            Self::SessionOpenBranchReview(_) => "session.open_branch_review",
        }
    }

    fn wire_parts(&self) -> serde_json::Result<(&'static str, Value)> {
        match self {
            Self::AppGetState => Ok(("app.get_state", empty_params())),
            Self::UiInspect => Ok(("ui.inspect", empty_params())),
            Self::UiCapture => Ok(("ui.capture", empty_params())),
            Self::UiShow(params) => Ok(("ui.show", serde_json::to_value(params)?)),
            Self::UiOpenDiff(params) => Ok(("ui.open_diff", serde_json::to_value(params)?)),
            Self::UiOpenFile(params) => Ok(("ui.open_file", serde_json::to_value(params)?)),
            Self::UiOpenBoard(params) => Ok(("ui.open_board", serde_json::to_value(params)?)),
            Self::AppearanceSet(params) => Ok(("appearance.set", serde_json::to_value(params)?)),
            Self::ShortcutSet(params) => Ok(("shortcut.set", serde_json::to_value(params)?)),
            Self::StateHookGet => Ok(("state_hook.get", empty_params())),
            Self::StateHookSet(params) => Ok(("state_hook.set", serde_json::to_value(params)?)),
            Self::ProjectSet(params) => Ok(("project.set", serde_json::to_value(params)?)),
            Self::ProjectRemove(params) => Ok(("project.remove", serde_json::to_value(params)?)),
            Self::ProjectShelve(params) => Ok(("project.shelve", serde_json::to_value(params)?)),
            Self::ProjectUnshelve(params) => {
                Ok(("project.unshelve", serde_json::to_value(params)?))
            }
            Self::WorktreeList(params) => Ok(("worktree.list", serde_json::to_value(params)?)),
            Self::WorktreeCreate(params) => Ok(("worktree.create", serde_json::to_value(params)?)),
            Self::WorktreeReap(params) => Ok(("worktree.reap", serde_json::to_value(params)?)),
            Self::PrList(params) => Ok(("pr.list", serde_json::to_value(params)?)),
            Self::PrAcknowledge(params) => Ok(("pr.acknowledge", serde_json::to_value(params)?)),
            Self::PrSetAutoReview(params) => {
                Ok(("pr.set_auto_review", serde_json::to_value(params)?))
            }
            Self::PrLaunchReview(params) => Ok(("pr.launch_review", serde_json::to_value(params)?)),
            Self::ClaudePresetsSet(params) => {
                Ok(("claude.presets_set", serde_json::to_value(params)?))
            }
            Self::ClaudePresetsGet => Ok(("claude.presets_get", empty_params())),
            Self::ClaudePresetApply(params) => {
                Ok(("claude.preset_apply", serde_json::to_value(params)?))
            }
            Self::BriefPost(params) => Ok(("brief.post", serde_json::to_value(params)?)),
            Self::BriefGet => Ok(("brief.get", empty_params())),
            Self::NudgePost(params) => Ok(("nudge.post", serde_json::to_value(params)?)),
            Self::NudgeClear => Ok(("nudge.clear", empty_params())),
            Self::AgentList(params) => Ok(("agent.list", serde_json::to_value(params)?)),
            Self::AgentPreview(params) => Ok(("agent.preview", serde_json::to_value(params)?)),
            Self::AgentRestore(params) => Ok(("agent.restore", serde_json::to_value(params)?)),
            Self::SessionCreate(params) => Ok(("session.create", serde_json::to_value(params)?)),
            Self::SessionSelect(params) => Ok(("session.select", serde_json::to_value(params)?)),
            Self::SessionPin(params) => Ok(("session.pin", serde_json::to_value(params)?)),
            Self::SessionUnpin => Ok(("session.unpin", empty_params())),
            Self::FocusEnter(params) => Ok(("focus.enter", serde_json::to_value(params)?)),
            Self::FocusExit => Ok(("focus.exit", empty_params())),
            Self::SessionVisits(params) => Ok(("session.visits", serde_json::to_value(params)?)),
            Self::SessionSendInput(params) => {
                Ok(("session.send_input", serde_json::to_value(params)?))
            }
            Self::SessionGetText(params) => Ok(("session.get_text", serde_json::to_value(params)?)),
            Self::SessionRename(params) => Ok(("session.rename", serde_json::to_value(params)?)),
            Self::SessionSetWorktree(params) => {
                Ok(("session.set_worktree", serde_json::to_value(params)?))
            }
            Self::SessionClose(params) => Ok(("session.close", serde_json::to_value(params)?)),
            Self::SessionRestart(params) => Ok(("session.restart", serde_json::to_value(params)?)),
            Self::SessionFork(params) => Ok(("session.fork", serde_json::to_value(params)?)),
            Self::SessionPark(params) => Ok(("session.park", serde_json::to_value(params)?)),
            Self::SessionUnpark(params) => Ok(("session.unpark", serde_json::to_value(params)?)),
            Self::SessionSetAlwaysOn(params) => {
                Ok(("session.set_always_on", serde_json::to_value(params)?))
            }
            Self::SessionSetState(params) => {
                Ok(("session.set_state", serde_json::to_value(params)?))
            }
            Self::SessionSetWaitingOnOthers(params) => Ok((
                "session.set_waiting_on_others",
                serde_json::to_value(params)?,
            )),
            Self::SessionReportTurnEnd(params) => {
                Ok(("session.report_turn_end", serde_json::to_value(params)?))
            }
            Self::SessionAskUser(params) => Ok(("session.ask_user", serde_json::to_value(params)?)),
            Self::SessionCloseAsks(params) => {
                Ok(("session.close_asks", serde_json::to_value(params)?))
            }
            Self::SessionNotifyWhenDone(params) => {
                Ok(("session.notify_when_done", serde_json::to_value(params)?))
            }
            Self::SessionMessageManager(params) => {
                Ok(("session.message_manager", serde_json::to_value(params)?))
            }
            Self::SessionOpenMagit(params) => {
                Ok(("session.open_magit", serde_json::to_value(params)?))
            }
            Self::SessionOpenBranchReview(params) => {
                Ok(("session.open_branch_review", serde_json::to_value(params)?))
            }
        }
    }
}

impl ControlResponse {
    pub fn success(id: impl Into<String>, result: Value) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            id: id.into(),
            body: ResponseBody::Success(result),
        }
    }

    pub fn failure(
        id: impl Into<String>,
        code: ErrorCode,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            id: id.into(),
            body: ResponseBody::Failure(ControlError {
                code,
                message: message.into(),
                details,
            }),
        }
    }

    pub(crate) fn from_error(id: impl Into<String>, error: ControlError) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            id: id.into(),
            body: ResponseBody::Failure(error),
        }
    }
}

impl ControlError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    fn with_details(code: ErrorCode, message: impl Into<String>, details: Value) -> Self {
        Self {
            code,
            message: message.into(),
            details: Some(details),
        }
    }
}

fn decode_empty_params(params: Value) -> Result<(), ControlError> {
    if params.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err(invalid_params("params must be an empty object"))
    }
}

fn decode_session_params(params: Value) -> Result<SessionIdParams, ControlError> {
    let params: SessionIdParams = decode_params(params)?;
    validate_session_id(&params.session_id)?;
    Ok(params)
}

fn validate_create_session(params: &CreateSessionParams) -> Result<(), ControlError> {
    if params.kind == SessionKind::Custom
        && params
            .command
            .as_deref()
            .is_none_or(|command| command.trim().is_empty())
    {
        return Err(invalid_params(
            "custom sessions require a non-empty command",
        ));
    }
    if params
        .command
        .as_deref()
        .is_some_and(|command| command.trim().is_empty())
    {
        return Err(invalid_params("command cannot be blank"));
    }
    if let Some(name) = &params.name {
        validate_name(name)?;
    }
    if params
        .initial_input
        .as_ref()
        .is_some_and(|input| input.len() > MAX_INPUT_BYTES)
    {
        return Err(invalid_params("initialInput exceeds the 64 KiB limit"));
    }
    Ok(())
}

/// The text as one line, or None when it is blank.
pub fn one_line(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then_some(line)
}

/// Tidies the texts, and refuses an ask that would not help the user decide.
fn validate_ask(params: &mut SessionAskUserParams) -> Result<(), ControlError> {
    validate_session_id(&params.session_id)?;
    if let Some(ask_id) = &params.ask_id {
        validate_id("ask ID", ask_id, 40)?;
    }
    params.title = params.title.as_deref().and_then(one_line);
    let fields = [
        ("title", &mut params.title, ask::MAX_TITLE_CHARS),
        ("about", &mut params.about, ask::MAX_ABOUT_CHARS),
        ("advice", &mut params.advice, ask::MAX_ADVICE_CHARS),
        ("ifYes", &mut params.if_yes, ask::MAX_RESULT_CHARS),
        ("ifNo", &mut params.if_no, ask::MAX_RESULT_CHARS),
    ];
    for (name, field, limit) in fields {
        let text = field.as_deref().map(str::trim).filter(|it| !it.is_empty());
        *field = text.map(str::to_owned);
        if field.as_ref().is_some_and(|it| it.chars().count() > limit) {
            return Err(invalid_params(&format!(
                "{name} is longer than {limit} characters"
            )));
        }
    }
    if params.ask_id.is_none() {
        if params.title.is_none() {
            return Err(invalid_params(
                "an ask needs a title: what it asks, in one line",
            ));
        }
        if params.about.is_none() {
            return Err(invalid_params(
                "an ask needs about: what it is about, with enough for the user to decide without \
                 reading the conversation back",
            ));
        }
    }
    if let Some(answers) = &mut params.suggested_answers {
        validate_suggested_answers(answers)?;
    }
    let links = params.links.as_deref().unwrap_or_default();
    if links.len() > ask::MAX_LINKS {
        return Err(invalid_params("an ask has at most 8 links"));
    }
    for link in links {
        let is_address = link.url.starts_with("https://") || link.url.starts_with("http://");
        if !is_address && !link.url.starts_with('/') || link.url.chars().any(char::is_control) {
            return Err(invalid_params(
                "a link's url must be an http(s) address or an absolute path",
            ));
        }
        let label = one_line(&link.label);
        if label.as_ref() != Some(&link.label)
            || link.label.chars().count() > ask::MAX_LINK_LABEL_CHARS
        {
            return Err(invalid_params(
                "a link's label must be one line of at most 80 characters",
            ));
        }
    }
    let tickets = params.tickets.as_deref().unwrap_or_default();
    if tickets.len() > ask::MAX_TICKETS {
        return Err(invalid_params("an ask names at most 20 tickets"));
    }
    for ticket in tickets {
        validate_id("ticket", ticket, 80)?;
    }
    Ok(())
}

/// Tidies the answers an agent suggests, which are the texts of buttons.
fn validate_suggested_answers(answers: &mut [SuggestedAnswer]) -> Result<(), ControlError> {
    if answers.len() > ask::MAX_ANSWERS {
        return Err(invalid_params("an ask has at most 4 suggested answers"));
    }
    if answers.iter().filter(|answer| answer.is_advised).count() > 1 {
        return Err(invalid_params(
            "at most one suggested answer can be the advised one",
        ));
    }
    for answer in answers.iter_mut() {
        answer.text = one_line(&answer.text)
            .filter(|text| text.chars().count() <= ask::MAX_ANSWER_CHARS)
            .ok_or_else(|| {
                invalid_params(
                    "a suggested answer's text must have between 1 and 80 characters: put what \
                     happens then in result",
                )
            })?;
        let result = answer.result.as_deref().map(str::trim);
        answer.result = result.filter(|it| !it.is_empty()).map(str::to_owned);
        let length = answer.result.as_ref().map_or(0, |it| it.chars().count());
        if length > ask::MAX_RESULT_CHARS {
            return Err(invalid_params(
                "a suggested answer's result is longer than 600 characters",
            ));
        }
    }
    let texts = answers.iter().map(|answer| &answer.text);
    if texts.collect::<HashSet<_>>().len() < answers.len() {
        return Err(invalid_params("two suggested answers are the same"));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), ControlError> {
    let trimmed = name.trim();
    if trimmed != name || !(1..=80).contains(&name.chars().count()) {
        return Err(invalid_params(
            "name must be trimmed and contain between 1 and 80 characters",
        ));
    }
    Ok(())
}

fn validate_appearance(params: &AppearanceSetParams) -> Result<(), ControlError> {
    if params.theme.is_none()
        && params.follow_system.is_none()
        && params.font.is_none()
        && params.ui_font_size.is_none()
        && params.reader_font_size.is_none()
        && params.viewer_font_size.is_none()
        && params.pinned_font_size.is_none()
    {
        return Err(invalid_params(
            "at least one appearance setting is required",
        ));
    }
    if let Some(font) = &params.font {
        let character_count = font.chars().count();
        if font.trim() != font || !(1..=120).contains(&character_count) || font.contains('\0') {
            return Err(invalid_params(
                "font must be trimmed and contain between 1 and 120 characters",
            ));
        }
    }
    if let Some(size) = params.ui_font_size
        && !(crate::appearance::MIN_UI_FONT_SIZE..=crate::appearance::MAX_UI_FONT_SIZE)
            .contains(&size)
    {
        return Err(invalid_params("ui font size must be between 9 and 24"));
    }
    if let Some(size) = params.reader_font_size
        && !(crate::appearance::MIN_READER_FONT_SIZE..=crate::appearance::MAX_READER_FONT_SIZE)
            .contains(&size)
    {
        return Err(invalid_params("reader font size must be between 9 and 32"));
    }
    if let Some(size) = params.viewer_font_size
        && !(crate::appearance::MIN_VIEWER_FONT_SIZE..=crate::appearance::MAX_VIEWER_FONT_SIZE)
            .contains(&size)
    {
        return Err(invalid_params("viewer font size must be between 8 and 48"));
    }
    if let Some(size) = params.pinned_font_size
        && !(crate::appearance::MIN_TERMINAL_FONT_SIZE..=crate::appearance::MAX_TERMINAL_FONT_SIZE)
            .contains(&size)
    {
        return Err(invalid_params("pinned font size must be between 6 and 32"));
    }
    Ok(())
}

fn validate_shortcut(params: &ShortcutSetParams) -> Result<(), ControlError> {
    if params.reset == params.accelerator.is_some() {
        return Err(invalid_params(
            "provide exactly one of accelerator or reset=true",
        ));
    }
    if let Some(accelerator) = &params.accelerator
        && (accelerator.trim() != accelerator
            || !(1..=120).contains(&accelerator.chars().count())
            || accelerator.contains('\0'))
    {
        return Err(invalid_params(
            "accelerator must be trimmed and contain between 1 and 120 characters",
        ));
    }
    Ok(())
}

fn validate_state_hook(params: &StateHookSetParams) -> Result<(), ControlError> {
    if let Some(command) = &params.command
        && (command.trim().is_empty()
            || command.chars().count() > crate::state_hook::MAX_COMMAND_CHARS
            || command.contains('\0'))
    {
        return Err(invalid_params(
            "hook command must not be blank or contain NUL, and at most 4096 characters",
        ));
    }
    if params.states.is_empty() {
        return Err(invalid_params("hook needs at least one state"));
    }
    if params
        .states
        .iter()
        .enumerate()
        .any(|(index, state)| params.states[..index].contains(state))
    {
        return Err(invalid_params("hook states must not repeat"));
    }
    Ok(())
}

fn validate_project(params: &ProjectSetParams) -> Result<(), ControlError> {
    validate_absolute_path(&params.root, "project root")?;
    if params.is_pinned.is_none() && params.is_collapsed.is_none() {
        return Err(invalid_params("at least one project setting is required"));
    }
    Ok(())
}

fn validate_worktree_create(params: &WorktreeCreateParams) -> Result<(), ControlError> {
    validate_absolute_path(&params.project_root, "project root")?;
    if !is_valid_branch_name(&params.branch) {
        return Err(invalid_params(
            "branch must be a concise lowercase kebab-case slug",
        ));
    }
    if let Some(base) = &params.base_branch
        && (base.trim() != base || base.is_empty() || base.len() > 240 || base.contains('\0'))
    {
        return Err(invalid_params("base branch is invalid"));
    }
    if params.purpose.trim() != params.purpose
        || !(1..=240).contains(&params.purpose.chars().count())
        || params.purpose.contains('\0')
    {
        return Err(invalid_params(
            "purpose must be trimmed and contain between 1 and 240 characters",
        ));
    }
    Ok(())
}

fn validate_worktree_reap(params: &WorktreeReapParams) -> Result<(), ControlError> {
    validate_absolute_path(&params.path, "worktree path")?;
    validate_guard_token("expectedHead", &params.expected_head)?;
    validate_guard_token("expectedStatusHash", &params.expected_status_hash)?;
    Ok(())
}

fn validate_pr_project(project_root: &std::path::Path) -> Result<(), ControlError> {
    validate_absolute_path(project_root, "project root")
}

fn validate_pr_id(pull_request_id: u64) -> Result<(), ControlError> {
    if pull_request_id == 0 {
        return Err(invalid_params("pullRequestId must be greater than zero"));
    }
    Ok(())
}

fn validate_preset_id(value: &str) -> Result<(), ControlError> {
    let valid = (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte));
    if !valid {
        return Err(invalid_params("presetId contains unsupported characters"));
    }
    Ok(())
}

fn validate_agent_list(params: &AgentListParams) -> Result<(), ControlError> {
    if !(1..=500).contains(&params.limit) {
        return Err(invalid_params("limit must be between 1 and 500"));
    }
    if !(1..=3_650).contains(&params.max_age_days) {
        return Err(invalid_params("maxAgeDays must be between 1 and 3650"));
    }
    Ok(())
}

fn validate_agent_preview(params: &AgentPreviewParams) -> Result<(), ControlError> {
    validate_provider_session_id(&params.provider_session_id)?;
    if !(1..=100).contains(&params.max_messages) {
        return Err(invalid_params("maxMessages must be between 1 and 100"));
    }
    Ok(())
}

fn validate_agent_restore(params: &AgentRestoreParams) -> Result<(), ControlError> {
    validate_provider_session_id(&params.provider_session_id)?;
    for (path, label) in [
        (&params.cwd, "cwd"),
        (&params.project_root, "project root"),
        (&params.worktree_path, "worktree path"),
    ] {
        if let Some(path) = path {
            validate_absolute_path(path, label)?;
        }
    }
    if let Some(name) = &params.name {
        validate_name(name)?;
    }
    Ok(())
}

fn validate_local_time(value: &str, label: &str) -> Result<(), ControlError> {
    match crate::timestamps::parse_local_millis(value) {
        Some(_) => Ok(()),
        None => Err(invalid_params(&format!(
            "{label} is not a time such as 2026-12-24T11:05"
        ))),
    }
}

fn validate_provider_session_id(value: &str) -> Result<(), ControlError> {
    // Claude and Codex use UUIDs. The ID goes into argv after --resume, so a
    // leading '-' would read as a flag.
    if !(1..=240).contains(&value.len())
        || value.starts_with(['-', '.'])
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(invalid_params("provider session ID is invalid"));
    }
    Ok(())
}

fn validate_absolute_path(path: &std::path::Path, label: &str) -> Result<(), ControlError> {
    if !path.is_absolute() {
        return Err(invalid_params(&format!("{label} must be an absolute path")));
    }
    Ok(())
}

fn validate_guard_token(field: &str, value: &str) -> Result<(), ControlError> {
    if value.is_empty() || value.len() > 128 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid_params(&format!(
            "{field} must be a hexadecimal token"
        )));
    }
    Ok(())
}

fn decode_params<T: for<'de> Deserialize<'de>>(params: Value) -> Result<T, ControlError> {
    serde_json::from_value(params).map_err(|error| {
        ControlError::with_details(
            ErrorCode::InvalidParams,
            "Method parameters are invalid",
            json!({ "reason": error.to_string() }),
        )
    })
}

fn validate_session_id(session_id: &str) -> Result<(), ControlError> {
    validate_id("sessionId", session_id, MAX_SESSION_ID_CHARS)
}

fn validate_ui_open_diff(params: &UiOpenDiffParams) -> Result<(), ControlError> {
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};

    validate_session_id(&params.session_id)?;
    let path = Path::new(&params.path);
    if params.path.is_empty()
        || params.path.len() > 4096
        || params.path.as_bytes().contains(&0)
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
        || path.as_os_str().as_bytes() != params.path.as_bytes()
    {
        return Err(invalid_params("path must be a relative worktree path"));
    }
    match (params.scope, params.commit_id.as_deref()) {
        (UiDiffScope::Commit, Some(commit_id))
            if (commit_id.len() == 40 || commit_id.len() == 64)
                && commit_id
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) => {}
        (UiDiffScope::Commit, _) => {
            return Err(invalid_params(
                "commit scope requires a full lowercase commit ID",
            ));
        }
        (_, Some(_)) => {
            return Err(invalid_params("commitId is only valid for commit scope"));
        }
        (_, None) => {}
    }
    Ok(())
}

fn validate_ui_open_file(params: &UiOpenFileParams) -> Result<(), ControlError> {
    use std::path::{Component, Path};

    validate_session_id(&params.session_id)?;
    let path = Path::new(&params.path);
    if params.path.is_empty()
        || params.path.len() > 4096
        || params.path.contains('\0')
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(invalid_params(
            "path must be a worktree-relative or absolute file path without ..",
        ));
    }
    if params.line == Some(0) || params.column == Some(0) {
        return Err(invalid_params("line and column start at 1"));
    }
    Ok(())
}

fn validate_ui_open_board(params: &UiOpenBoardParams) -> Result<(), ControlError> {
    if !params.project_root.is_absolute() {
        return Err(invalid_params("projectRoot must be an absolute path"));
    }
    params
        .task_id
        .as_deref()
        .map_or(Ok(()), |id| validate_id("taskId", id, 200))
}

fn validate_id(field: &str, value: &str, max_chars: usize) -> Result<(), ControlError> {
    if value.is_empty()
        || value.chars().count() > max_chars
        || value.chars().any(char::is_whitespace)
    {
        return Err(ControlError::with_details(
            ErrorCode::InvalidParams,
            "Identifier is empty, too long, or contains whitespace",
            json!({ "field": field }),
        ));
    }
    Ok(())
}

fn invalid_params(message: &str) -> ControlError {
    ControlError::new(ErrorCode::InvalidParams, message)
}

fn invalid_response(reason: impl ToString) -> ControlError {
    ControlError::with_details(
        ErrorCode::InvalidRequest,
        "Response is not a valid protocol envelope",
        json!({ "reason": reason.to_string() }),
    )
}

fn empty_params() -> Value {
    json!({})
}

const fn default_true() -> bool {
    true
}

const fn default_text_lines() -> u32 {
    200
}

const fn default_visit_limit() -> u32 {
    200
}

const fn default_agent_limit() -> u32 {
    100
}

const fn default_agent_max_age_days() -> u32 {
    90
}

const fn default_preview_messages() -> u32 {
    40
}
