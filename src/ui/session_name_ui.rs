//! The name an agent gives its own session, once, in place of one that agtk made
//! up. See docs/decisions/0015-session-names.md.

use super::sessions::Renamer;
use super::*;
use crate::control::{AgentSignalState, RenameSessionParams, SessionSetStateParams};
use crate::launch_model::NO_AGTK_TOOLS;

const NAME_STAYS: &str = "this session has its name already, and that stays, so that the user can \
     find the session by it. When the user asked for this name, call again with userAsked true, or \
     run agtkctl session rename with --user-asked";

/// What agtk says to the agent with a prompt, as long as the session has a name
/// that agtk made up.
fn naming_request(record: &SessionRecord) -> String {
    format!(
        "agtk: this session is called \"{}\", a name agtk made up, and the user finds it back by \
         its name. Once you know what the work is, and before this turn ends, name it with one \
         call of the agtk tool rename_session, with sessionId \"{}\". Say in two to six words what \
         the work is, such as \"Day-ahead orders to the bid tool\", in the language the user \
         writes in. Leave out the project, which the list shows already, and start with the \
         ticket's ID when the work is about a ticket. The name stays, so name the task and not \
         the step you are at. When there is no task yet, such as after a greeting, leave it: agtk \
         asks again. Do not mention the name to the user.",
        record.name, record.id
    )
}

impl Workspace {
    /// Answers `session.rename`.
    pub(super) fn rename_over_control(&self, params: RenameSessionParams, pending: PendingRequest) {
        let own = self
            .asking_agent(&pending)
            .filter(|agent| agent.id == params.session_id);
        if own
            .as_ref()
            .is_some_and(|agent| !agent.awaits_name() && !params.user_asked)
        {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not rename session",
                NAME_STAYS.to_owned(),
            );
            return;
        }
        let renamer = if own.is_some() {
            Renamer::OwnAgent
        } else {
            Renamer::Other
        };
        self.rename_session(&params.session_id, params.name, renamer, Some(pending));
    }

    /// Asks the agent to name its session, while nobody has.
    pub(super) fn naming_note(&self, record: &SessionRecord) -> Option<String> {
        let can_name = record.awaits_name()
            && self.claude_has_agtk_tools()
            && !record.args.iter().any(|arg| arg == NO_AGTK_TOOLS);
        can_name.then(|| naming_request(record))
    }

    /// The name that Claude has yet to take over, for the hook that reports a
    /// prompt to pass on.
    pub(super) fn title_for_prompt(&self, params: &SessionSetStateParams) -> Option<String> {
        if !params.takes_note || params.prompt.is_none() || params.state != AgentSignalState::Busy {
            return None;
        }
        self.sessions
            .borrow_mut()
            .get_mut(&params.session_id)?
            .title_for_prompt
            .take()
    }
}
