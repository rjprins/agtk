//! How an agent's turn ended: what it reported, what agtk finds in its message
//! when it reported nothing, and who sent it a prompt. See
//! docs/decisions/0012-turn-reports.md and 0014-asks.md.

use super::queue_ui::{QueueFacts, standing_mark};
use super::*;
use crate::agent_hooks::REPORT_REQUEST;
use crate::ask::{self, Ask, open_asks, unanswered};
use crate::control::MAX_QUESTION_CHARS;
use crate::control::{
    AgentSignalState, SessionReportTurnEndParams, SessionSetStateParams, TurnOutcome,
};
use crate::launch_model::NO_AGTK_TOOLS;
use crate::persist::{TurnMark, now_millis};
use crate::providers::{AgentProvider, PromptOrigin};
use crate::reply_suggestions::closing_question;
use crate::text::truncate_chars;
use std::time::Instant;

/// How long after a reply closed an ask the prompt that did so can come in.
const JUST_ANSWERED: Duration = Duration::from_secs(15);

/// How often to look in the log for a prompt, once a second. Claude writes it
/// a moment after its hook reports it.
const MAX_LOOKUPS: u8 = 15;

/// Where a session's turn stood, for the one that takes its row over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KeptTurn {
    mark: Option<TurnMark>,
    asks: Vec<Ask>,
    done_at: Option<u64>,
    read_at: Option<u64>,
}

impl KeptTurn {
    pub(super) const NONE: Self = Self {
        mark: None,
        asks: Vec::new(),
        done_at: None,
        read_at: None,
    };

    pub(super) fn of(record: &SessionRecord) -> Self {
        Self {
            mark: record.turn_mark.clone(),
            asks: record.asks.clone(),
            done_at: record.done_at,
            read_at: record.read_at,
        }
    }

    pub(super) fn apply(self, record: &mut SessionRecord) {
        record.turn_mark = self.mark;
        record.asks = self.asks;
        record.done_at = self.done_at;
        record.read_at = self.read_at;
    }
}

/// What speaks against a report that the work is done.
fn done_refusal(record: &SessionRecord, facts: QueueFacts) -> Option<String> {
    if record.always_on {
        return Some(
            "the user keeps this session always on, so it is never done. End your turn without \
             this report"
                .to_owned(),
        );
    }
    if let Some(ask) = open_asks(&record.asks).next() {
        return Some(format!(
            "your ask {} is still open: \"{}\". When it was settled, close it with close_asks first",
            ask.id, ask.title
        ));
    }
    if let Some(pr) = facts.pr.filter(|pr| pr.is_own && pr.is_open) {
        return Some(format!(
            "pull request {} of this session is still open. When others have the next step, use \
             set_waiting_on_others",
            pr.id
        ));
    }
    facts
        .started_working
        .then(|| "an agent this session started still works".to_owned())
}

/// How far the session's work counts as done.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum DoneMark {
    #[default]
    No,
    /// Nothing speaks against it, but its agent did not report it either.
    Possible,
    Reported,
}

impl DoneMark {
    pub(super) fn of(record: &SessionRecord, facts: QueueFacts) -> Self {
        let can_be_done = matches!(record.state, SessionState::Ready | SessionState::Idle)
            && done_refusal(record, facts).is_none()
            && !standing_mark(record, facts).is_some_and(|mark| mark.on_others);
        match record.done_at {
            _ if !can_be_done => Self::No,
            Some(_) => Self::Reported,
            None => Self::Possible,
        }
    }
}

/// Whether the agent reported its work done and that still holds.
pub(super) fn is_done(record: &SessionRecord, facts: QueueFacts) -> bool {
    DoneMark::of(record, facts) == DoneMark::Reported
}

/// What a report of finished work, or of something to read, becomes as a session
/// goes from `previous` to `next`: new work ends it. The agent reports from within a turn, so the end of
/// that turn, or a permission it asks for in it, leaves it alone.
pub(super) fn done_after(
    previous: SessionState,
    next: SessionState,
    done_at: Option<u64>,
) -> Option<u64> {
    let starts = matches!(next, SessionState::Busy | SessionState::Running)
        && previous != SessionState::Waiting;
    done_at.filter(|_| !starts)
}

/// How often to read the log for the message that ended a turn: the agent can
/// come to rest a moment before it is there.
const MAX_MESSAGE_READS: u8 = 4;

/// A question from an agent's message, without its bold and code marks.
pub(super) fn plain_question(text: &str) -> String {
    truncate_chars(&text.replace("**", "").replace('`', ""), MAX_QUESTION_CHARS)
}

pub(super) fn ends_turn(previous: SessionState, next: SessionState) -> bool {
    previous == SessionState::Busy && matches!(next, SessionState::Ready | SessionState::Idle)
}

/// Whether the agent said how its turn ended: what the user has to do, whom it
/// waits for, or that there is nothing to do. An ask from before counts, as the
/// user sees that one anyway.
fn has_reported(record: &SessionRecord) -> bool {
    record.done_at.is_some()
        || record.read_at.is_some()
        || open_asks(&record.asks).next().is_some()
        || record
            .turn_mark
            .as_ref()
            .is_some_and(|mark| mark.report.is_some())
}

/// Whether a question found in the message that ended the turn becomes an ask.
/// What the agent reported itself goes before it.
fn takes_found_question(record: &SessionRecord, turn_ended_at: u64) -> bool {
    !has_reported(record)
        && !record.is_parked()
        && record.waiting_since == Some(turn_ended_at)
        && matches!(record.state, SessionState::Ready | SessionState::Idle)
}

/// An ask without context that an agent reported in one line. The end of its
/// message says more, once the turn is over.
fn lacks_context(ask: &Ask) -> bool {
    ask.is_open() && ask.is_found && ask.context.about.is_none()
}

/// How a turn stopped, for whether the agent has to say more about it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StoppedTurn {
    /// The user has the session in front of them.
    is_watched: bool,
    /// Something it left running can start its next turn.
    has_background_work: bool,
    /// Its message ends with a question.
    asks_in_message: bool,
}

/// Whether to ask the agent how its turn ended. That takes it another step, so
/// only when it matters: nobody sees the message now, and it says nothing itself.
fn needs_report(record: &SessionRecord, turn: StoppedTurn) -> bool {
    record.kind == SessionKind::Claude
        && !has_reported(record)
        && !turn.is_watched
        && !turn.has_background_work
        // An always-on one ends turns all day, mostly with nothing to tell.
        && (!record.always_on || turn.asks_in_message)
        && !record.args.iter().any(|arg| arg == NO_AGTK_TOOLS)
}

/// Whether a line typed into the agent can be the answer to its question. A
/// command is not, and in a menu it is a choice there.
fn can_answer(input: &str, state: SessionState) -> bool {
    !input.starts_with(['/', '!']) && state != SessionState::Waiting
}

/// Who sent an agent a prompt through agtk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromptSender {
    /// The user, in the session itself.
    User,
    /// The user, in the box of an ask, which says what it answers.
    Answer,
    /// Another agent, or a script, over the control socket.
    Control,
    /// agtk on its own.
    Agtk,
}

/// How long after the user typed a prompt its hook can report it.
const TYPED_REPORT_WAIT: Duration = Duration::from_secs(10);

/// Who sent a session its prompts, as far as agtk knows.
#[derive(Default)]
pub(super) struct PromptWatch {
    /// The user started the turn that runs or ended last, by typing in agtk.
    by_user: Cell<bool>,
    /// Who is sending the agent a prompt right now, when it is not the user. The
    /// terminal reports what agtk feeds it as if it was typed.
    sending: Cell<Option<PromptSender>>,
    /// When the user typed a prompt that the agent's hook has yet to report.
    typed_at: Cell<Option<Instant>>,
    /// When the agent last ended a turn, as far as this run of agtk saw.
    turn_ended_at: Cell<Option<u64>>,
    /// agtk sent the agent a prompt on its own, which its hook will report.
    sent_by_agtk: Cell<bool>,
    unknown: RefCell<Option<UnknownPrompt>>,
    /// The ask that the user's last reply closed, and when.
    answered: RefCell<Option<(String, Instant)>>,
    /// The last review of this agent that agtk could not read, and how many
    /// there were.
    refused: RefCell<Option<(String, u8)>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnknownPrompt {
    id: String,
    lookups: u8,
    is_busy: bool,
}

impl PromptWatch {
    /// Whether the user started the turn, and nobody else gave it work since.
    pub(super) fn is_by_user(&self) -> bool {
        self.by_user.get()
    }

    /// Who sends what the terminal reports now.
    pub(super) fn sender(&self) -> PromptSender {
        self.sending.get().unwrap_or(PromptSender::User)
    }

    pub(super) fn turn_ended_at(&self) -> Option<u64> {
        self.turn_ended_at.get()
    }

    pub(super) fn note_turn_end(&self, at: u64) {
        self.turn_ended_at.set(Some(at));
    }

    /// agtk cannot read this content of a review. Returns how often that happened
    /// so far, or none when the agent was told about this one.
    pub(super) fn note_refusal(&self, source: &str) -> Option<u8> {
        let mut refused = self.refused.borrow_mut();
        let count = match refused.as_ref() {
            Some((last, _)) if last == source => return None,
            Some((_, count)) => count.saturating_add(1),
            None => 1,
        };
        *refused = Some((source.to_owned(), count));
        Some(count)
    }

    /// The user's reply closed this ask, or none.
    pub(super) fn note_answered(&self, ask: Option<String>) {
        self.answered.replace(ask.map(|ask| (ask, Instant::now())));
    }

    /// A prompt went in while the agent was at work or not. What the user adds
    /// to someone else's turn does not make it theirs.
    fn note_sent(&self, sender: PromptSender, works: bool) {
        match sender {
            PromptSender::User | PromptSender::Answer => {
                self.typed_at.set(Some(Instant::now()));
                self.by_user.set(self.by_user.get() || !works);
            }
            PromptSender::Control | PromptSender::Agtk => {
                self.typed_at.set(None);
                self.by_user.set(false);
            }
        }
    }

    /// The agent's hook reported a prompt: one the user did not type in agtk
    /// comes from a timer, a background task or another device.
    fn note_reported(&self) {
        let is_typed = self
            .typed_at
            .take()
            .is_some_and(|at| at.elapsed() < TYPED_REPORT_WAIT);
        if !is_typed {
            self.by_user.set(false);
        }
    }
}

impl Workspace {
    /// Answers `session.report_turn_end`.
    pub(super) fn report_turn_end(
        &self,
        params: SessionReportTurnEndParams,
        pending: PendingRequest,
    ) {
        let session_id = params.session_id;
        let record = self
            .sessions
            .borrow()
            .get(&session_id)
            .map(|session| session.record.clone());
        let Some(mut record) = record else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        let facts = self.queue_facts().remove(&session_id).unwrap_or_default();
        let refusal = if !status_ui::is_agent(record.kind) {
            Some("only an agent's session ends turns".to_owned())
        } else if record.state == SessionState::Exited {
            Some("session has exited".to_owned())
        } else if params.outcome == TurnOutcome::Done {
            done_refusal(&record, facts)
        } else {
            None
        };
        if let Some(reason) = refusal {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not report how the turn ended",
                reason,
            );
            return;
        }
        let now = now_millis();
        record.done_at = (params.outcome == TurnOutcome::Done).then_some(now);
        record.read_at = (params.outcome == TurnOutcome::Read).then_some(now);
        if params.outcome != TurnOutcome::Read {
            // An agent that asks this way knows of one question at a time: a new
            // one takes the place of the last, and `none` takes it back.
            let bare = open_asks(&record.asks)
                .filter(|ask| ask.is_found)
                .map(|ask| ask.id.clone())
                .collect::<Vec<_>>();
            ask::close(&mut record.asks, &bare, now);
        }
        let asked = params.question.map(|title| {
            let to_user = self.is_turn_by_user(&session_id);
            ask::add_found(&mut record.asks, title, None, to_user, now)
        });
        if params.outcome != TurnOutcome::None {
            // Others no longer have the next step, whatever the agent said before.
            record.turn_mark = record.turn_mark.filter(|mark| mark.report.is_none());
        }
        self.save_turn(record);
        if let Some(ask_id) = asked {
            self.tell_manager_of_ask(&session_id, &ask_id);
        }
        self.refresh_queue();
        self.respond_session_summary(pending, session_id, "Could not report the session");
    }

    /// Whether Claude Code knows agtk's MCP server, so that its agents can report
    /// anything at all. Read once: it changes when agtk is installed.
    pub(super) fn claude_has_agtk_tools(&self) -> bool {
        *self
            .claude_has_agtk_tools
            .get_or_init(crate::agent_hooks::claude_has_agtk_tools)
    }

    /// Whether the user started the turn that runs or ended last in the session.
    pub(super) fn is_turn_by_user(&self, id: &str) -> bool {
        let sessions = self.sessions.borrow();
        sessions
            .get(id)
            .is_some_and(|session| session.prompt_watch.is_by_user())
    }

    /// Agents forget to report a question. So when one ends its turn without a
    /// report, the question near the end of its message becomes an ask. One that
    /// was asked without any context gets the end of the message too.
    pub(super) fn look_for_question(&self, id: &str, read: u8) {
        let target = self.sessions.borrow().get(id).and_then(|session| {
            let record = &session.record;
            let ended_at = record.waiting_since?;
            let is_wanted =
                takes_found_question(record, ended_at) || record.asks.iter().any(lacks_context);
            is_wanted.then_some(())?;
            Some((
                AgentProvider::from_kind(record.kind)?,
                record.conversation_id.clone()?,
                ended_at,
            ))
        });
        let Some((provider, conversation, ended_at)) = target else {
            return;
        };
        let discovery = self.provider_discovery();
        let work = gio::spawn_blocking(move || {
            let turn = discovery.last_turn(provider, &conversation).ok()??;
            Some(turn.answer)
        });
        let workspace = self.clone();
        let id = id.to_owned();
        glib::spawn_future_local(async move {
            match work.await.ok().flatten() {
                // The log still ends with the prompt.
                None if read < MAX_MESSAGE_READS => {
                    glib::timeout_future(Duration::from_secs(1)).await;
                    let is_same_turn = workspace
                        .sessions
                        .borrow()
                        .get(&id)
                        .is_some_and(|session| session.record.waiting_since == Some(ended_at));
                    if is_same_turn {
                        workspace.look_for_question(&id, read + 1);
                    }
                }
                Some(message) => workspace.keep_found_question(&id, &message, ended_at),
                None => {}
            }
        });
    }

    fn keep_found_question(&self, id: &str, message: &str, ended_at: u64) {
        let to_user = self.is_turn_by_user(id);
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        let mut found = None;
        if takes_found_question(&record, ended_at) {
            let Some(question) = closing_question(message).map(plain_question) else {
                return;
            };
            found = Some(ask::add_found(
                &mut record.asks,
                question,
                Some(message),
                to_user,
                ended_at,
            ));
        } else {
            for bare in record.asks.iter_mut().filter(|ask| lacks_context(ask)) {
                bare.context.about = ask::end_of_message(message);
            }
        }
        self.save_turn(record);
        if let Some(ask_id) = found {
            self.tell_manager_of_ask(id, &ask_id);
        }
        self.show_park_state(id);
        self.refresh_queue();
    }

    /// The user, or an agent that supervises this one, typed a line into it.
    pub(super) fn note_typed_answer(&self, id: &str, input: &str) {
        let answers = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| can_answer(input, session.record.state));
        if answers {
            self.note_reply(id);
        }
    }

    /// The prompt that starts a turn, with what the agent has to know about its
    /// asks, for its hook to pass on.
    fn prompt_note(&self, id: &str, prompt: &str) -> Option<String> {
        let sessions = self.sessions.borrow();
        let session = sessions.get(id)?;
        // What agtk sends has the same in its text already.
        if session.prompt_watch.sent_by_agtk.get() {
            return None;
        }
        let asks = &session.record.asks;
        let just_closed = session.prompt_watch.answered.take();
        let answered = ask::answered_by(asks, prompt).or_else(|| {
            let (closed, at) = just_closed?;
            asks.iter()
                .find(|ask| ask.id == closed && !ask.is_open() && at.elapsed() < JUST_ANSWERED)
        });
        let answered = answered.map(|ask| {
            format!(
                "agtk took this message as the answer to your ask {}, \"{}\", and closed it. If \
                 it is not an answer, such as a question back, open the ask again at the end of \
                 your turn: call ask_user with this askId and only what changed.",
                ask.id, ask.title
            )
        });
        let open = unanswered(asks).collect::<Vec<_>>();
        let open = (!open.is_empty()).then(|| format!("agtk: {}", queue_ui::open_asks_note(&open)));
        let naming = self.naming_note(&session.record);
        let notes = answered
            .into_iter()
            .chain(open)
            .chain(naming)
            .collect::<Vec<_>>();
        (!notes.is_empty()).then(|| notes.join("\n\n"))
    }

    /// Asks an agent that is about to stop to say how its turn ended, once, when
    /// nobody could tell from the list. `None` lets it stop.
    fn stop_note(&self, id: &str, params: &SessionSetStateParams) -> Option<String> {
        if !self.claude_has_agtk_tools() {
            return None;
        }
        let sessions = self.sessions.borrow();
        let session = sessions.get(id)?;
        let turn = StoppedTurn {
            is_watched: self.is_watched(id),
            has_background_work: params.has_background_work,
            asks_in_message: params
                .last_message
                .as_deref()
                .is_some_and(|message| closing_question(message).is_some()),
        };
        needs_report(&session.record, turn).then(|| REPORT_REQUEST.to_owned())
    }

    /// What the agent's hook has to pass on to it, when its prompt was reported
    /// or its turn is about to end.
    pub(super) fn hook_note(&self, params: &SessionSetStateParams) -> Option<String> {
        if !params.takes_note {
            return None;
        }
        match params.state {
            AgentSignalState::Busy if params.prompt.is_some() => {
                let prompt = params.prompt.as_deref().unwrap_or_default();
                self.prompt_note(&params.session_id, prompt)
            }
            AgentSignalState::Ready => self.stop_note(&params.session_id, params),
            _ => None,
        }
    }

    /// Runs `send`, which feeds the session's terminal a prompt from `sender`.
    pub(super) fn send_as<T>(&self, id: &str, sender: PromptSender, send: impl FnOnce() -> T) -> T {
        let set = |sender| {
            if let Some(session) = self.sessions.borrow().get(id) {
                session.prompt_watch.sending.set(sender);
            }
        };
        set(Some(sender));
        let result = send();
        set(None);
        result
    }

    /// Someone sent the agent a prompt through agtk.
    pub(super) fn note_prompt_sender(&self, id: &str, sender: PromptSender) {
        if let Some(session) = self.sessions.borrow().get(id) {
            let works = matches!(
                session.record.state,
                SessionState::Busy | SessionState::Running | SessionState::Waiting
            );
            session.prompt_watch.note_sent(sender, works);
        }
        if sender == PromptSender::Control {
            self.note_agent_input(id);
        }
    }

    /// agtk is about to send the agent a prompt, which answers nothing.
    pub(super) fn note_own_prompt(&self, id: &str) {
        if let Some(session) = self.sessions.borrow().get(id) {
            session.prompt_watch.sent_by_agtk.set(true);
            session.prompt_watch.note_sent(PromptSender::Agtk, true);
        }
    }

    /// The agent's hook reported a prompt. A line typed in agtk has closed the
    /// question by now, but the user can also answer from another device, and a
    /// timer or a background task starts turns too. Only the log tells which.
    pub(super) fn note_hook_prompt(&self, id: &str, prompt: &str, prompt_id: Option<String>) {
        let sessions = self.sessions.borrow();
        let Some(session) = sessions.get(id) else {
            return;
        };
        let watch = &session.prompt_watch;
        watch.note_reported();
        let asks = &session.record.asks;
        if watch.sent_by_agtk.take()
            || unanswered(asks).next().is_none()
            // It says itself which ask it is about.
            || ask::answered_by(asks, prompt).is_some()
        {
            return;
        }
        watch.unknown.replace(prompt_id.map(|id| UnknownPrompt {
            id,
            lookups: 0,
            is_busy: false,
        }));
    }

    /// Looks up who sent the prompts agtk does not know about.
    pub(super) fn look_up_prompt_senders(&self) {
        let lookups = {
            let sessions = self.sessions.borrow();
            sessions
                .values()
                .filter_map(|session| {
                    let mut unknown = session.prompt_watch.unknown.borrow_mut();
                    let prompt = unknown.as_mut().filter(|prompt| !prompt.is_busy)?;
                    let conversation = session.record.conversation_id.clone()?;
                    if prompt.lookups >= MAX_LOOKUPS {
                        // Better a question that was answered than one that got lost.
                        *unknown = None;
                        return None;
                    }
                    prompt.lookups += 1;
                    prompt.is_busy = true;
                    Some((session.record.id.clone(), conversation, prompt.id.clone()))
                })
                .collect::<Vec<_>>()
        };
        for (id, conversation, prompt_id) in lookups {
            let discovery = self.provider_discovery();
            let wanted = prompt_id.clone();
            let work =
                gio::spawn_blocking(move || discovery.prompt_origin(&conversation, &wanted).ok());
            let workspace = self.clone();
            glib::spawn_future_local(async move {
                let origin = work.await.ok().flatten().flatten();
                workspace.take_prompt_sender(&id, &prompt_id, origin);
            });
        }
    }

    fn take_prompt_sender(&self, id: &str, prompt_id: &str, origin: Option<PromptOrigin>) {
        {
            let sessions = self.sessions.borrow();
            let Some(session) = sessions.get(id) else {
                return;
            };
            let mut unknown = session.prompt_watch.unknown.borrow_mut();
            let Some(prompt) = unknown.as_mut().filter(|prompt| prompt.id == prompt_id) else {
                return;
            };
            if origin.is_none() {
                prompt.is_busy = false;
                return;
            }
            *unknown = None;
        }
        if origin == Some(PromptOrigin::User) {
            self.note_reply(id);
        }
    }

    /// When the agent reported its work done, while nothing speaks against it.
    /// It reports from within a turn, so it can still be at work.
    pub(super) fn standing_done_at(&self, record: &SessionRecord) -> Option<u64> {
        let facts = self.queue_facts().remove(&record.id).unwrap_or_default();
        record
            .done_at
            .filter(|_| done_refusal(record, facts).is_none())
    }

    /// Marks the sessions whose work is done, on their rows and under their pages.
    pub(super) fn show_done_marks(&self, facts: &HashMap<String, QueueFacts>) {
        for session in self.sessions.borrow().values() {
            let facts = facts.get(&session.record.id).copied().unwrap_or_default();
            let mark = DoneMark::of(&session.record, facts);
            if let Some(suggestions) = &session.suggestions {
                suggestions.set_done(mark);
            }
            let is_done = mark == DoneMark::Reported;
            if session.is_done.replace(is_done) != is_done {
                for row in session.all_rows() {
                    status_ui::show_state_mark(&row.state_label, &session.record, is_done);
                }
            }
        }
    }

    pub(super) fn save_turn(&self, record: SessionRecord) {
        if let Some(session) = self.sessions.borrow_mut().get_mut(&record.id) {
            KeptTurn::of(&record).apply(&mut session.record);
        }
        self.persist_record(record);
    }
}

#[cfg(test)]
mod tests {
    use super::super::queue_ui::PrTurn;
    use super::*;

    fn agent(state: SessionState, state_changed_at: u64) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state,
            state_changed_at,
            ..SessionRecord::discovered("claude-1", PathBuf::from("/unused"))
        }
    }

    #[test]
    fn only_what_the_user_typed_into_a_resting_agent_starts_their_turn() {
        let watch = PromptWatch::default();
        // Its hook reports the same prompt a moment later.
        watch.note_sent(PromptSender::User, false);
        watch.note_reported();
        assert!(watch.is_by_user());
        // Then a background task ends and starts a turn.
        watch.note_reported();
        assert!(!watch.is_by_user());
        for sender in [PromptSender::Control, PromptSender::Agtk] {
            watch.note_sent(PromptSender::User, false);
            watch.note_sent(sender, true);
            watch.note_reported();
            assert!(!watch.is_by_user(), "{sender:?}");
            // What the user adds to it leaves it someone else's.
            watch.note_sent(PromptSender::User, true);
            watch.note_reported();
            assert!(!watch.is_by_user(), "{sender:?}");
        }
    }

    fn asks(state: SessionState, state_changed_at: u64) -> SessionRecord {
        let mut record = agent(state, state_changed_at);
        let title = "Merge it?".to_owned();
        ask::add_found(&mut record.asks, title, None, false, 50);
        record
    }

    fn own_pr(is_open: bool) -> QueueFacts {
        QueueFacts {
            pr: Some(PrTurn {
                id: 7,
                waits_on_others: is_open,
                need: None,
                is_open,
                activity_at: 10,
                approvals: 0,
                objections: 0,
                is_own: true,
            }),
            ..QueueFacts::default()
        }
    }

    #[test]
    fn an_agent_has_to_report_only_when_nobody_could_tell() {
        let quiet = agent(SessionState::Busy, 60);
        let unseen = StoppedTurn::default();
        assert!(needs_report(&quiet, unseen));
        for turn in [
            StoppedTurn {
                is_watched: true,
                ..unseen
            },
            StoppedTurn {
                has_background_work: true,
                ..unseen
            },
        ] {
            assert!(!needs_report(&quiet, turn), "{turn:?}");
        }
        // What it reported says enough, and an ask from before still stands.
        for reported in [
            SessionRecord {
                done_at: Some(70),
                ..quiet.clone()
            },
            SessionRecord {
                read_at: Some(70),
                ..quiet.clone()
            },
            asks(SessionState::Busy, 60),
        ] {
            assert!(!needs_report(&reported, unseen));
        }
        // A review of someone else's code has no tools of agtk, and Codex no hook.
        let review = SessionRecord {
            args: vec![NO_AGTK_TOOLS.to_owned()],
            ..quiet.clone()
        };
        let codex = SessionRecord {
            kind: SessionKind::Codex,
            ..quiet.clone()
        };
        assert!(!needs_report(&review, unseen) && !needs_report(&codex, unseen));
        let assistant = SessionRecord {
            always_on: true,
            ..quiet
        };
        assert!(!needs_report(&assistant, unseen));
        let asking = StoppedTurn {
            asks_in_message: true,
            ..unseen
        };
        assert!(needs_report(&assistant, asking));
    }

    #[test]
    fn finished_work_counts_while_nothing_speaks_against_it() {
        let done = SessionRecord {
            done_at: Some(50),
            ..agent(SessionState::Idle, 60)
        };
        assert!(is_done(&done, QueueFacts::default()));
        assert!(is_done(&done, own_pr(false)));
        assert!(!is_done(&done, own_pr(true)));
        assert!(!is_done(
            &done,
            QueueFacts {
                started_working: true,
                ..QueueFacts::default()
            }
        ));
        assert!(!is_done(
            &agent(SessionState::Idle, 60),
            QueueFacts::default()
        ));
        let asks = SessionRecord {
            done_at: Some(50),
            ..asks(SessionState::Idle, 60)
        };
        assert!(!is_done(&asks, QueueFacts::default()));
        let assistant = SessionRecord {
            always_on: true,
            ..done.clone()
        };
        assert!(!is_done(&assistant, QueueFacts::default()));
        // Without a report it is only possible, and not while others have the move.
        let quiet = agent(SessionState::Idle, 60);
        let mark = |facts| DoneMark::of(&quiet, facts);
        assert_eq!(mark(QueueFacts::default()), DoneMark::Possible);
        assert_eq!(mark(own_pr(true)), DoneMark::No);
    }

    #[test]
    fn new_work_ends_a_report_of_finished_work() {
        use SessionState::{Busy, Idle, Ready, Waiting};
        for (previous, next, kept) in [
            (Busy, Ready, true),
            (Ready, Idle, true),
            (Busy, Waiting, true),
            (Waiting, Busy, true),
            (Idle, Busy, false),
            (Ready, Busy, false),
        ] {
            assert_eq!(done_after(previous, next, Some(5)).is_some(), kept);
        }
    }

    #[test]
    fn a_question_in_the_message_counts_when_the_agent_reported_nothing() {
        let quiet = SessionRecord {
            waiting_since: Some(60),
            ..agent(SessionState::Ready, 60)
        };
        assert!(takes_found_question(&quiet, 60));
        // The agent has ended another turn since, or works again.
        assert!(!takes_found_question(&quiet, 50));
        assert!(!takes_found_question(
            &SessionRecord {
                state: SessionState::Busy,
                waiting_since: None,
                ..quiet.clone()
            },
            60
        ));
        let done = SessionRecord {
            done_at: Some(55),
            ..quiet.clone()
        };
        // The question at the end is an offer.
        let read = SessionRecord {
            read_at: Some(55),
            ..quiet.clone()
        };
        let asked_before = SessionRecord {
            asks: asks(SessionState::Ready, 60).asks,
            ..quiet.clone()
        };
        let waits = SessionRecord {
            turn_mark: Some(TurnMark {
                on_others: true,
                at: 55,
                pr_id: None,
                report: Some(crate::persist::WaitReport::default()),
                reason: None,
            }),
            ..quiet
        };
        for reported in [done, read, asked_before, waits] {
            assert!(!takes_found_question(&reported, 60));
        }
    }

    #[test]
    fn a_question_from_a_message_loses_its_marks() {
        assert_eq!(
            plain_question("Is it **red.txt** or `blue_2.txt`?"),
            "Is it red.txt or blue_2.txt?"
        );
    }

    #[test]
    fn a_command_or_a_choice_in_a_menu_answers_nothing() {
        assert!(can_answer("yes, merge it", SessionState::Idle));
        assert!(can_answer("yes", SessionState::Busy));
        assert!(!can_answer("/compact", SessionState::Idle));
        assert!(!can_answer("1", SessionState::Waiting));
    }
}
