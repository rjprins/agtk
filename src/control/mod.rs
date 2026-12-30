mod client;
mod protocol;
mod server;
mod state;
mod wait;

pub use client::{ClientError, ControlClient};
pub use protocol::{
    AgentListParams, AgentPreviewParams, AgentRestoreParams, AgentSignalState, AppearanceSetParams,
    ClaudePresetApplyParams, ClaudePresetsSetParams, CloseSessionParams, ControlCommand,
    ControlError, ControlRequest, ControlResponse, CreateSessionParams, ErrorCode,
    FocusEnterParams, GetTextParams, MAX_QUESTION_CHARS, MAX_WAIT_REASON_CHARS, NudgePostParams,
    PROTOCOL_VERSION, PrAcknowledgeParams, PrLaunchReviewParams, PrListParams,
    PrSetAutoReviewParams, ProjectRemoveParams, ProjectSetParams, ProjectShelveParams,
    ProjectUnshelveParams, RenameSessionParams, ResponseBody, SendInputParams,
    SessionAskUserParams, SessionCloseAsksParams, SessionIdParams, SessionMessageManagerParams,
    SessionNotifyWhenDoneParams, SessionParkParams, SessionReportTurnEndParams,
    SessionSetAlwaysOnParams, SessionSetStateParams, SessionSetWaitingOnOthersParams,
    SessionVisitsParams, SetSessionWorktreeParams, ShortcutSetParams, StateHookSetParams,
    TurnOutcome, UiDiffScope, UiOpenBoardParams, UiOpenDiffParams, UiOpenFileParams, UiShowParams,
    UiSurface, WorktreeCreateParams, WorktreeListParams, WorktreeReapParams, control_timeout,
    decode_request, decode_response, encode_request, encode_response, one_line,
};
pub(crate) use server::bind_private_socket;
pub use server::{ControlServer, PendingRequest};
pub use state::{
    AppState, AppearanceSummary, AskSummary, AttentionSummary, Bounds, CaptureResult, FocusSummary,
    ProjectSummary, SessionSummary, ShortcutSummary, TextSnapshot, UiInspection, UiNode,
    WaitingOnOthersSummary, WindowState, WorktreeGroupSummary,
};
pub use wait::WaitCondition;

pub use crate::session::{SessionKind, SessionState};
