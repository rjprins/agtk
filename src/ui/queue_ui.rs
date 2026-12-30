//! Parking sessions, and the sidebar's Queue view.
//!
//! A parked session's agent stops, but its row stays, saved, until the user
//! resumes its conversation. The Queue view starts with what needs the user:
//! each ask, and the sessions that cannot go on. Below that it lists the
//! sessions by what they wait for, the longest waiting at the top.

use std::thread;
use std::time::Instant;

use super::wait_over::WaitOver;
use super::*;
use crate::ask::{Ask, open_asks};
use crate::azure::PrAttention;
use crate::control::{
    MAX_WAIT_REASON_CHARS, SessionSetWaitingOnOthersParams, WaitingOnOthersSummary, one_line,
};
use crate::persist::{TurnMark, WaitReport, now_millis};
use crate::providers::AgentProvider;
use crate::text::strip_control_characters;
use crate::timestamps::parse_local_millis;

pub(super) const QUEUE_VIEW_PREFERENCE: &str = "sidebarQueueView";
pub(super) const COLLAPSED_GROUPS_PREFERENCE: &str = "queueCollapsedGroups";
/// Whether the parked group was unfolded, from when no other group folded.
pub(super) const PARKED_EXPANDED_PREFERENCE: &str = "parkedSessionsExpanded";
pub(super) const AUTO_ADVANCE_PREFERENCE: &str = "autoAdvance";

/// Where a session falls in the Queue view, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QueueGroup {
    /// What needs the user: each ask, and sessions that cannot go on.
    YourTurn,
    /// Agents without work that need nothing: first those whose last turn the
    /// user has not read yet.
    NothingToDo,
    /// Sessions the user keeps going, such as an assistant: never finished.
    AlwaysOn,
    /// Agents at work.
    Working,
    /// Agents that wait for reviewers, a deploy, or the agent that started them.
    WaitingOnOthers,
    /// Shells and other programs, which take no turns.
    Terminals,
    Parked,
}

impl QueueGroup {
    pub(super) const ALL: [Self; 7] = [
        Self::YourTurn,
        Self::NothingToDo,
        Self::AlwaysOn,
        Self::Working,
        Self::WaitingOnOthers,
        Self::Terminals,
        Self::Parked,
    ];

    /// `facts` is what agtk knows about whom the session waits on.
    pub(super) fn of(record: &SessionRecord, facts: QueueFacts) -> Self {
        Self::with_reason(record, facts).0
    }

    /// The group, and whether only the session's asks put it there. Then their
    /// rows stand for the session, which needs none of its own.
    pub(super) fn with_reason(record: &SessionRecord, facts: QueueFacts) -> (Self, bool) {
        let asks_user = || asks_ui::user_asks(record, facts).next().is_some();
        if record.is_parked() {
            return if park_ui::is_back(record, facts) {
                (Self::YourTurn, asks_user())
            } else {
                (Self::Parked, false)
            };
        }
        if !status_ui::is_agent(record.kind) {
            let group = if record.always_on {
                Self::AlwaysOn
            } else {
                Self::Terminals
            };
            return (group, false);
        }
        let mark = standing_mark(record, facts);
        let group = match record.state {
            // A permission or a choice: nothing goes on without the user.
            SessionState::Waiting if mark.is_none() => Self::YourTurn,
            _ if record.always_on => Self::AlwaysOn,
            SessionState::Busy | SessionState::Running | SessionState::Reconnecting => {
                Self::Working
            }
            _ => match mark {
                Some(mark) if mark.on_others && facts.wait_over.is_none() => Self::WaitingOnOthers,
                Some(_) => Self::YourTurn,
                None if record.state == SessionState::Exited || has_ended_wait(record, facts) => {
                    Self::YourTurn
                }
                None if asks_user() => return (Self::YourTurn, true),
                None if asks_ui::manager_asks(record, facts).next().is_some() => {
                    Self::WaitingOnOthers
                }
                None => Self::at_rest(record, facts),
            },
        };
        (group, false)
    }

    /// The group of an agent that ended its turn and asked nothing.
    fn at_rest(record: &SessionRecord, facts: QueueFacts) -> Self {
        if is_read(record, facts) && facts.waits_on_others() {
            Self::WaitingOnOthers
        } else if !facts.reports_to_manager() && facts.pr.is_some_and(|pr| pr.need.is_some()) {
            Self::YourTurn
        } else {
            Self::NothingToDo
        }
    }

    /// The groups an agent moves between by what it does, not by the user's choice.
    pub(super) const fn follows_agent(self) -> bool {
        matches!(
            self,
            Self::YourTurn | Self::Working | Self::WaitingOnOthers | Self::NothingToDo
        )
    }

    /// The two groups the user can drag a session to.
    pub(super) const fn takes_drops(self) -> bool {
        matches!(self, Self::YourTurn | Self::WaitingOnOthers)
    }

    /// The groups whose sessions the user can drag to one of those: the agent
    /// rests there, so whose move it is can be the user's to say.
    const fn gives_drags(self) -> bool {
        matches!(
            self,
            Self::YourTurn | Self::WaitingOnOthers | Self::NothingToDo
        )
    }

    /// A count asks for attention, which finished turns do not need.
    pub(super) const fn shows_count(self) -> bool {
        !matches!(self, Self::NothingToDo)
    }

    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::AlwaysOn => "always-on",
            Self::YourTurn => "your-turn",
            Self::Working => "working",
            Self::WaitingOnOthers => "waiting-on-others",
            Self::NothingToDo => "nothing-to-do",
            Self::Terminals => "terminals",
            Self::Parked => "parked",
        }
    }

    pub(super) fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|group| group.name() == name)
    }

    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::AlwaysOn => "Always On",
            Self::YourTurn => "Your Turn",
            Self::Working => "Working",
            Self::WaitingOnOthers => "Waiting on Others",
            Self::NothingToDo => "Nothing to Do",
            Self::Terminals => "Terminals",
            Self::Parked => "Parked",
        }
    }

    /// Whether its rows show how long they have waited.
    pub(super) const fn shows_age(self) -> bool {
        matches!(
            self,
            Self::YourTurn | Self::WaitingOnOthers | Self::NothingToDo | Self::Parked
        )
    }
}

/// A row of the Queue view below a group's header.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum QueueItem {
    /// By session ID and ask ID.
    Ask(String, String),
    Session(String),
}

/// The folded groups as `saved`. Without that only the parked group is
/// folded, unless `parked_expanded` says the user had unfolded it.
pub(super) fn collapsed_groups(
    saved: Option<&serde_json::Value>,
    parked_expanded: bool,
) -> BTreeSet<QueueGroup> {
    match saved.and_then(serde_json::Value::as_array) {
        Some(names) => names
            .iter()
            .filter_map(|name| QueueGroup::parse(name.as_str()?))
            .collect(),
        None if parked_expanded => BTreeSet::new(),
        None => BTreeSet::from([QueueGroup::Parked]),
    }
}

/// What the user's own pull request needs before it can go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PrNeed {
    Changes,
    /// Review comments the user has not seen.
    Comments,
    Build,
    /// It is approved and does not complete by itself.
    Completing,
}

impl PrNeed {
    pub(super) fn describe(self, id: u64) -> String {
        match self {
            Self::Changes => format!("a reviewer wants changes in PR {id}"),
            Self::Comments => format!("there are new comments on PR {id}"),
            Self::Build => format!("the build of PR {id} failed"),
            Self::Completing => format!("PR {id} is approved"),
        }
    }
}

/// What the pull request linked to a session says about whose move it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PrTurn {
    pub(super) id: u64,
    /// The user's own PR: open and published, and nothing stops it. Its
    /// reviewers have it, or it completes by itself. Someone else's PR never
    /// waits on others this way.
    pub(super) waits_on_others: bool,
    /// What stops the user's own published PR, if anything does.
    pub(super) need: Option<PrNeed>,
    /// Neither completed nor abandoned.
    pub(super) is_open: bool,
    /// When the PR opened, last saw review activity or closed, in Unix milliseconds.
    pub(super) activity_at: u64,
    pub(super) approvals: usize,
    /// Votes that wait for the author or reject the PR.
    pub(super) objections: usize,
    pub(super) is_own: bool,
}

impl PrTurn {
    /// `has_unseen_review` is review activity the user has not acknowledged.
    pub(super) fn of(pull_request: &AzurePr, has_unseen_review: bool) -> Self {
        let approvals = pull_request.approvals();
        let votes = pull_request.reviewer_votes.iter();
        let objections = votes.filter(|vote| **vote < 0).count();
        let is_published =
            pull_request.is_own_author && pull_request.status == "active" && !pull_request.is_draft;
        let failed_builds = pull_request.failed_builds.as_ref();
        let need = if !is_published {
            None
        } else if objections > 0 {
            Some(PrNeed::Changes)
        } else if has_unseen_review {
            Some(PrNeed::Comments)
        } else if failed_builds.is_some_and(|failed| !failed.is_empty()) {
            Some(PrNeed::Build)
        } else if approvals > 0 && !pull_request.auto_completes {
            Some(PrNeed::Completing)
        } else {
            None
        };
        Self {
            id: pull_request.id,
            waits_on_others: is_published && need.is_none(),
            need,
            is_open: pull_request.status == "active",
            activity_at: pull_request
                .created_at
                .max(pull_request.latest_review_at)
                .max(pull_request.closed_at.unwrap_or_default()),
            approvals,
            objections,
            is_own: pull_request.is_own_author,
        }
    }

    /// The activity that counts for the user's wait: only on their own PR.
    fn own_activity_at(self) -> u64 {
        if self.is_own { self.activity_at } else { 0 }
    }
}

/// What agtk knows about whom a session waits on, besides the session itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct QueueFacts {
    /// The pull request linked to the session.
    pub(super) pr: Option<PrTurn>,
    /// A session this one started through agtk is still at work.
    pub(super) started_working: bool,
    /// When a session this one started last stopped work, in Unix milliseconds.
    /// Only of those it does not hear about by itself.
    pub(super) started_done_at: u64,
    /// Nothing will end the session's wait on others any more.
    pub(super) wait_over: Option<WaitOver>,
    /// The day until which the session was parked has come.
    pub(super) park_over: bool,
    /// The agent that started the session can still answer it, so what it asks
    /// is for that agent.
    pub(super) has_manager: bool,
    /// Another agent hears each time this one stops.
    pub(super) is_followed: bool,
    /// In Unix milliseconds, for what the user put off.
    pub(super) now: u64,
}

impl QueueFacts {
    fn reports_to_manager(self) -> bool {
        self.has_manager && self.is_followed
    }

    /// Someone else has the move: the reviewers of the user's own PR, or a
    /// session this one started.
    fn waits_on_others(self) -> bool {
        self.started_working || self.pr.is_some_and(|pr| pr.waits_on_others)
    }

    /// The latest news from others: on the user's own PR, or a started
    /// session that finished.
    fn news_at(self) -> u64 {
        self.pr
            .map_or(0, PrTurn::own_activity_at)
            .max(self.started_done_at)
    }

    /// Counts in `started`, a session this one started. `is_followed` says that
    /// agtk tells this one when it stops.
    pub(super) fn add_started(&mut self, started: &SessionRecord, is_followed: bool) {
        if !status_ui::is_agent(started.kind) {
            return;
        }
        let at_work = !started.is_parked()
            && matches!(
                started.state,
                SessionState::Busy
                    | SessionState::Running
                    | SessionState::Waiting
                    | SessionState::Reconnecting
            );
        if at_work {
            self.started_working = true;
        } else if !is_followed {
            let done_at = if started.state == SessionState::Exited {
                status_ui::state_since(started)
            } else {
                turn_waiting_since(started)
            };
            self.started_done_at = self.started_done_at.max(done_at);
        }
    }
}

/// Whether the PR can still say something new to a mark set at `at`. One that
/// had merged by then cannot: the session's next PR is what the mark waits for.
fn has_news_after(pull_request: &AzurePr, at: u64) -> bool {
    !pull_request.is_merged() || pull_request.closed_at.is_some_and(|closed| closed > at)
}

/// Brings an agent's report up to date with the session's PR. Returns whether
/// that changed it. An agent often reports right after it opened its PR, before
/// agtk knows of it, so the report takes the PR on once it is linked. Votes can
/// go away again, as a push resets them: the next one is news then.
fn follow_pr(mark: &mut TurnMark, pull_request: &AzurePr) -> bool {
    let is_new = mark.pr_id.is_none() && has_news_after(pull_request, mark.at);
    let Some(report) = &mut mark.report else {
        return false;
    };
    if is_new {
        mark.pr_id = Some(pull_request.id);
        return true;
    }
    if mark.pr_id != Some(pull_request.id) {
        return false;
    }
    let pr = PrTurn::of(pull_request, false);
    let approvals = report.approvals.min(pr.approvals);
    let objections = report.objections.min(pr.objections);
    let changed = (approvals, objections) != (report.approvals, report.objections);
    (report.approvals, report.objections) = (approvals, objections);
    changed
}

/// Whether the mark still says whose move it is: it ends once the PR it was
/// set with saw review activity after it, or left the session, or a session
/// this one started finished after it. A vote also ends what an agent reported.
pub(super) fn mark_holds(mark: &TurnMark, facts: QueueFacts) -> bool {
    let has_new_vote = |pr: PrTurn| {
        mark.report.as_ref().is_some_and(|report| {
            pr.approvals > report.approvals || pr.objections > report.objections
        })
    };
    let pr_holds = match mark.pr_id {
        Some(id) => facts
            .pr
            .is_some_and(|pr| pr.id == id && pr.activity_at <= mark.at && !has_new_vote(pr)),
        None => true,
    };
    pr_holds && facts.started_done_at <= mark.at
}

/// The session's mark, while it says whose move it is. An agent that asks the
/// user something waits on them, whatever it reported before.
pub(super) fn standing_mark(record: &SessionRecord, facts: QueueFacts) -> Option<&TurnMark> {
    record.turn_mark.as_ref().filter(|mark| {
        let asks = mark.report.is_some() && record.state == SessionState::Waiting;
        !asks && mark_holds(mark, facts)
    })
}

/// Whether something happened to what the session waited for, such as a comment
/// on its pull request or an agent that finished, and nobody took that up yet.
fn has_ended_wait(record: &SessionRecord, facts: QueueFacts) -> bool {
    record
        .turn_mark
        .as_ref()
        .is_some_and(|mark| mark.on_others && !mark_holds(mark, facts))
}

/// The agent's own report that it waits on others, while it stands.
pub(super) fn standing_report(
    record: &SessionRecord,
    facts: QueueFacts,
) -> Option<(&TurnMark, &WaitReport)> {
    let mark = standing_mark(record, facts)?;
    Some((mark, mark.report.as_ref()?))
}

/// What the mark becomes as a session goes from `previous` to `next`. Work for
/// the agent, or a turn it ends, settles whose move it is again after the
/// user's mark. An agent reports from within a turn, so its report outlives the
/// end of that turn, and a question in it, and ends when a new one starts.
pub(super) fn turn_mark_after(
    previous: SessionState,
    next: SessionState,
    mark: Option<TurnMark>,
) -> Option<TurnMark> {
    let works = matches!(next, SessionState::Busy | SessionState::Running);
    let ends = match &mark {
        Some(TurnMark {
            report: Some(_), ..
        }) => works && previous != SessionState::Waiting,
        _ => works || matches!(next, SessionState::Ready | SessionState::Waiting),
    };
    mark.filter(|_| !ends)
}

/// What agtk adds to news it sends an agent that reported it waits on others:
/// the prompt ends that report, and only the agent knows if it still waits.
fn ended_report_note(report: &WaitReport) -> String {
    let reason = report
        .reason
        .as_ref()
        .map_or_else(String::new, |reason| format!(" (\"{reason}\")"));
    strip_control_characters(&format!(
        "This message ended your report that you wait on others{reason}. If the next step is \
         still not the user's, call set_waiting_on_others again as the last thing you do, also \
         when nothing needs work. Don't do that if you have a question or decision for the user, \
         or if your work is done."
    ))
}

/// What agtk adds to a prompt for an agent whose asks are still open: it need
/// not ask again, as agtk keeps showing them.
pub(super) fn open_asks_note(asks: &[&Ask]) -> String {
    let list = asks
        .iter()
        .map(|ask| format!("- {}: \"{}\"", ask.id, ask.title))
        .collect::<Vec<_>>()
        .join("\n");
    strip_control_characters(&format!(
        "These asks of yours are still open and agtk keeps showing them, so do not ask them \
         again:\n{list}\nIf this message answers one, or it no longer matters, close it with \
         close_asks."
    ))
}

/// What agtk adds to news for an agent without an ask it knows of. It may
/// have missed one, such as a decision asked for without a question mark.
const MISSED_QUESTION_NOTE: &str = "If your last message asked the user something that is still \
                                    open, ask it again at the end.";

/// The news with what the agent has to know about its own reports and asks.
fn with_notes(news: &str, report: Option<&WaitReport>, asks: &[&Ask]) -> String {
    let mut prompt = news.to_owned();
    if asks.is_empty() {
        prompt.push(' ');
        prompt.push_str(MISSED_QUESTION_NOTE);
    }
    let notes = [
        report.map(ended_report_note),
        (!asks.is_empty()).then(|| open_asks_note(asks)),
    ];
    for note in notes.into_iter().flatten() {
        prompt.push_str("\n\n");
        prompt.push_str(&note);
    }
    prompt
}

/// When the session began to wait on the user. Records from before agtk
/// tracked that fall back to their last state change.
pub(super) fn turn_waiting_since(record: &SessionRecord) -> u64 {
    record
        .waiting_since
        .unwrap_or_else(|| status_ui::state_since(record))
}

/// Since when the session waits where the queue lists it. News from others,
/// on its PR or from a session it started, starts the wait over, as a new
/// turn does.
pub(super) fn queue_since(record: &SessionRecord, facts: QueueFacts) -> u64 {
    if record.is_parked() {
        return if park_ui::is_back(record, facts) {
            park_ui::back_since(record, facts)
        } else {
            record.parked_at.unwrap_or_default()
        };
    }
    match QueueGroup::of(record, facts) {
        QueueGroup::YourTurn | QueueGroup::WaitingOnOthers | QueueGroup::NothingToDo => {
            // A mark starts the wait where the move was handed over.
            match standing_mark(record, facts) {
                Some(mark) => mark.at,
                None => turn_waiting_since(record).max(facts.news_at()),
            }
        }
        QueueGroup::Working => status_ui::state_since(record),
        // These keep the order of the project list.
        QueueGroup::AlwaysOn | QueueGroup::Terminals => 0,
        // Dealt with above.
        QueueGroup::Parked => 0,
    }
}

/// Whether nothing of the agent's last turn is left for the user to read.
pub(super) fn is_read(record: &SessionRecord, facts: QueueFacts) -> bool {
    // An agent that hears how it went reads the result for the user.
    record.state == SessionState::Idle || facts.reports_to_manager()
}

/// Where the shortcut for the next waiting session puts this one, or `None` when
/// it skips it: what needs the user first, and then what there is to read, the
/// longest waiting first.
fn next_rank(record: &SessionRecord, facts: QueueFacts) -> Option<(QueueGroup, u64)> {
    if let Some(ask) = asks_ui::user_asks(record, facts).next() {
        return Some((QueueGroup::YourTurn, ask.at));
    }
    let group = QueueGroup::of(record, facts);
    let is_unread = group == QueueGroup::NothingToDo && !is_read(record, facts);
    (group == QueueGroup::YourTurn || is_unread).then(|| (group, queue_since(record, facts)))
}

/// What `waiting_since` becomes as a session goes from `previous` to `next`.
/// Work starts the wait over; the end of a turn starts it; looking at the
/// session, which turns Ready into Idle, leaves it alone.
pub(super) fn waiting_since_after(
    previous: SessionState,
    next: SessionState,
    current: Option<u64>,
    now: u64,
) -> Option<u64> {
    match next {
        SessionState::Busy | SessionState::Running => None,
        SessionState::Ready | SessionState::Waiting | SessionState::Idle
            if matches!(previous, SessionState::Busy | SessionState::Running) =>
        {
            Some(now)
        }
        _ => current,
    }
}

/// Why the session itself is in Your Turn, apart from its asks.
fn your_turn_reason(record: &SessionRecord, facts: QueueFacts) -> Option<String> {
    if record.state == SessionState::Waiting {
        return Some("Waits for your answer in the session".to_owned());
    }
    if let Some(mark) = standing_mark(record, facts) {
        if !mark.on_others {
            return mark.reason.clone();
        }
        return Some(facts.wait_over?.describe(mark.wait_reason()));
    }
    if record.state == SessionState::Exited {
        return None;
    }
    if has_ended_wait(record, facts) {
        let mark = record.turn_mark.as_ref()?;
        let news = "There is news on what it waited for";
        return Some(match mark.wait_reason() {
            Some(reason) => format!("{news}: {reason}"),
            None => news.to_owned(),
        });
    }
    let pr = facts.pr?;
    let need = pr.need?.describe(pr.id);
    // It stands on its own here, where the board has it in a sentence.
    Some(crate::text::capitalized(&need))
}

/// Under the caption of a row in the queue: what the agent asks, or what it
/// waits for.
pub(super) fn row_reason(
    record: &SessionRecord,
    group: QueueGroup,
    facts: QueueFacts,
) -> Option<String> {
    match group {
        _ if record.is_parked() => park_ui::describe(record, facts),
        QueueGroup::YourTurn => your_turn_reason(record, facts),
        QueueGroup::WaitingOnOthers => match standing_mark(record, facts) {
            Some(mark) => mark.wait_reason().map(str::to_owned),
            None => asks_ui::manager_asks(record, facts)
                .next()
                .map(|ask| format!("Asks its manager: {}", ask.title)),
        },
        _ => None,
    }
}

/// An agent can be parked once agtk knows its conversation, which it resumes from.
pub(super) const fn can_park(record: &SessionRecord) -> bool {
    matches!(record.kind, SessionKind::Claude | SessionKind::Codex)
        && record.conversation_id.is_some()
}

/// The row's title: the name, and why nothing runs in it.
pub(super) fn row_title(record: &SessionRecord) -> String {
    if record.is_parked() {
        format!("{} (parked)", record.name)
    } else if record.state == SessionState::Exited {
        format!("{} (exited)", record.name)
    } else {
        record.name.clone()
    }
}

/// What the session belongs to, in front of the caption in the Queue view,
/// which has no project headers: its manager, or else its project. The project
/// is left out when the caption already names it.
fn queue_caption_prefix(record: &SessionRecord, manager: Option<&SessionRecord>) -> Option<String> {
    if let Some(manager) = manager {
        return Some(format!("{} ·", manager.name));
    }
    let root = record.project_root.as_deref()?;
    let project = root.file_name()?.to_str()?.to_owned();
    let directory = record
        .worktree_path
        .as_deref()
        .or(record.cwd.as_deref())
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str());
    (directory != Some(project.as_str())).then(|| format!("{project} ·"))
}

/// One window's choice between the project list and the queue, and its controls.
#[derive(Clone)]
pub(super) struct QueueSidebar {
    pub(super) is_queue: Rc<Cell<bool>>,
    collapsed: Rc<RefCell<BTreeSet<QueueGroup>>>,
    pub(super) bar: gtk::Box,
    view: adw::ToggleGroup,
    pub(super) projects: project_menu::ProjectMenu,
}

impl QueueSidebar {
    pub(super) fn new() -> Self {
        let view = adw::ToggleGroup::new();
        view.add(
            adw::Toggle::builder()
                .name("projects")
                .label("Projects")
                .tooltip("Sessions by project")
                .build(),
        );
        view.add(
            adw::Toggle::builder()
                .name("queue")
                .label("Queue")
                .tooltip("Sessions by what they wait for, the longest waiting first")
                .build(),
        );
        view.set_active_name(Some("projects"));
        view.set_hexpand(true);
        let projects = project_menu::ProjectMenu::new();
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        bar.add_css_class("queue-bar");
        bar.append(&view);
        bar.append(&projects.button);
        Self {
            is_queue: Rc::default(),
            collapsed: Rc::default(),
            bar,
            view,
            projects,
        }
    }
}

impl Workspace {
    pub(super) fn install_queue_sidebar(&self) {
        let workspace = self.clone();
        self.queue.view.connect_active_name_notify(move |view| {
            workspace.set_queue_view(view.active_name().as_deref() == Some("queue"));
        });
        self.install_project_menu();
    }

    pub(super) fn load_queue_view(&self, is_queue: bool, collapsed: BTreeSet<QueueGroup>) {
        *self.queue.collapsed.borrow_mut() = collapsed;
        self.queue.is_queue.set(is_queue);
        self.queue
            .view
            .set_active_name(Some(if is_queue { "queue" } else { "projects" }));
    }

    /// Starts a further window in the same view as `source`.
    pub(super) fn copy_queue_view_from(&self, source: &Workspace) {
        self.load_queue_view(
            source.queue.is_queue.get(),
            source.queue.collapsed.borrow().clone(),
        );
    }

    fn set_queue_view(&self, is_queue: bool) {
        if self.queue.is_queue.replace(is_queue) == is_queue {
            return;
        }
        self.save_window_preference(QUEUE_VIEW_PREFERENCE, serde_json::json!(is_queue));
        self.window_rebuild_sidebar();
    }

    pub(super) fn is_queue_group_expanded(&self, group: QueueGroup) -> bool {
        !self.queue.collapsed.borrow().contains(&group)
    }

    fn set_queue_group_expanded(&self, group: QueueGroup, expanded: bool) {
        let names = {
            let mut collapsed = self.queue.collapsed.borrow_mut();
            if expanded {
                collapsed.remove(&group);
            } else {
                collapsed.insert(group);
            }
            collapsed
                .iter()
                .map(|group| group.name())
                .collect::<Vec<_>>()
        };
        self.save_window_preference(COLLAPSED_GROUPS_PREFERENCE, serde_json::json!(names));
        self.window_rebuild_sidebar();
    }

    /// Reorders the windows that show the queue, after a session changed place in it.
    pub(super) fn refresh_queue(&self) {
        for window in self.all_windows() {
            if window.queue.is_queue.get() {
                window.window_rebuild_sidebar();
            } else {
                // The project list stays as it is, but an ask can have come or gone.
                window.refresh_ask_panel();
            }
        }
    }

    /// What this window lists, per queue group in queue order. Groups without
    /// anything are left out.
    pub(super) fn queue_groups(&self) -> Vec<(QueueGroup, Vec<QueueItem>)> {
        self.queue_groups_without(&self.queue_facts(), |record| self.hides(&record.id))
    }

    /// The queue without the sessions that `is_hidden` names.
    pub(super) fn queue_groups_without(
        &self,
        facts: &HashMap<String, QueueFacts>,
        is_hidden: impl Fn(&SessionRecord) -> bool,
    ) -> Vec<(QueueGroup, Vec<QueueItem>)> {
        self.update_queue_places(facts);
        let sessions = self.sessions.borrow();
        let mut ranked = Vec::new();
        for session in sessions.values() {
            let record = &session.record;
            if is_hidden(record) {
                continue;
            }
            let facts = facts.get(&record.id).copied().unwrap_or_default();
            for ask in asks_ui::user_asks(record, facts) {
                let rank = (QueueGroup::YourTurn, false, ask.at, record.position);
                ranked.push((rank, QueueItem::Ask(record.id.clone(), ask.id.clone())));
            }
            let place = session.listed_place(facts);
            if !place.is_shown_by_asks() {
                let rank = place.rank(record.position);
                ranked.push((rank, QueueItem::Session(record.id.clone())));
            }
        }
        ranked.sort();
        QueueGroup::ALL
            .into_iter()
            .map(|group| {
                let items = ranked
                    .iter()
                    .filter(|((member, ..), _)| *member == group)
                    .map(|(_, item)| item.clone())
                    .collect::<Vec<_>>();
                (group, items)
            })
            // The two groups the user drags to stay, so either can take a drop.
            .filter(|(group, items)| !items.is_empty() || group.takes_drops())
            .collect()
    }

    /// How much is in Your Turn, in all windows together.
    pub(super) fn your_turn_count(&self, facts: &HashMap<String, QueueFacts>) -> usize {
        self.sessions
            .borrow()
            .values()
            .filter(|session| !self.record_is_shelved(&session.record))
            .map(|session| {
                let record = &session.record;
                let facts = facts.get(&record.id).copied().unwrap_or_default();
                let (group, by_asks) = QueueGroup::with_reason(record, facts);
                let own = group == QueueGroup::YourTurn && !by_asks;
                asks_ui::user_asks(record, facts).count() + usize::from(own)
            })
            .sum()
    }

    /// Where the session stands in the queue now.
    pub(super) fn queue_group_of(&self, id: &str) -> Option<QueueGroup> {
        let record = self.sessions.borrow().get(id)?.record.clone();
        let facts = self.queue_facts().remove(id).unwrap_or_default();
        Some(QueueGroup::of(&record, facts))
    }

    /// What agtk knows about whom each session waits on, by session id: the
    /// pull request linked to it and the sessions it started.
    pub(super) fn queue_facts(&self) -> HashMap<String, QueueFacts> {
        let sessions = self.sessions.borrow();
        let mut facts = sessions
            .values()
            .map(|session| {
                let pr = self.session_pr_turn(&session.record);
                (
                    session.record.id.clone(),
                    QueueFacts {
                        pr,
                        ..QueueFacts::default()
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        for session in sessions.values() {
            if let Some(starter) = session.record.started_by.as_deref()
                && starter != session.record.id
                && let Some(starter_facts) = facts.get_mut(starter)
            {
                let news = self.agent_news.borrow();
                let is_followed = news
                    .listeners(&session.record.id)
                    .any(|listener| listener == starter);
                starter_facts.add_started(&session.record, is_followed);
            }
        }
        let now = now_millis();
        for session in sessions.values() {
            if let Some(facts) = facts.get_mut(&session.record.id) {
                facts.now = now;
                facts.has_manager = started_ui::live_starter_of(&session.record, |id| {
                    sessions.get(id).map(|session| &session.record)
                })
                .is_some();
                facts.is_followed = self
                    .agent_news
                    .borrow()
                    .listeners(&session.record.id)
                    .next()
                    .is_some();
            }
            if session
                .record
                .parked_until
                .is_some_and(|until| until <= now)
                && let Some(facts) = facts.get_mut(&session.record.id)
            {
                facts.park_over = true;
            }
            let Some(mark) = &session.record.turn_mark else {
                continue;
            };
            let awaited = mark
                .report
                .as_ref()
                .and_then(|report| sessions.get(report.session_id.as_deref()?))
                .map(|awaited| &awaited.record);
            if let Some(facts) = facts.get_mut(&session.record.id) {
                let is_watched = facts.started_working || facts.pr.is_some_and(|pr| pr.is_open);
                facts.wait_over = WaitOver::of(mark, awaited, is_watched, now);
            }
        }
        facts
    }

    /// Whether the user can drag `dragged` into `group`: to Your Turn or Waiting
    /// on Others, from any group where its agent rests. One with an ask in Your
    /// Turn can always go to Waiting on Others.
    pub(super) fn can_move_to_queue_group(&self, dragged: &str, group: QueueGroup) -> bool {
        // A parked one that is back in Your Turn has no agent that could wait.
        let is_parked = self
            .sessions
            .borrow()
            .get(dragged)
            .is_none_or(|session| session.record.is_parked());
        !is_parked
            && group.takes_drops()
            && self.queue_group_of(dragged).is_some_and(|from| {
                from.gives_drags() && from != group
                    || group == QueueGroup::WaitingOnOthers && self.has_user_asks(dragged)
            })
    }

    /// Moves a session dropped at `at` on `row` to `group`, and asks there
    /// what it waits for when it went to others.
    pub(super) fn drop_in_queue_group(
        &self,
        id: String,
        group: QueueGroup,
        row: &impl IsA<gtk::Widget>,
        at: (f64, f64),
    ) {
        let point = gtk::graphene::Point::new(at.0 as f32, at.1 as f32);
        let dropped_at = row.compute_point(&self.sidebar_panel, &point);
        // The move rebuilds the sidebar, which can remove this row mid-drop.
        let workspace = self.clone();
        glib::idle_add_local_once(move || {
            let Some(marked_at) = workspace.move_to_queue_group(&id, group) else {
                return;
            };
            if group == QueueGroup::WaitingOnOthers
                && let Some(point) = dropped_at
            {
                workspace.ask_wait_reason(id, marked_at, &point);
            }
        });
    }

    /// Puts the session in `group` by the user's own call, until something
    /// happens to it; see `TurnMark`. Returns when, or `None` if it stayed.
    fn move_to_queue_group(&self, id: &str, group: QueueGroup) -> Option<u64> {
        if !self.can_move_to_queue_group(id, group) {
            return None;
        }
        let marked_at = now_millis();
        let record = {
            let mut sessions = self.sessions.borrow_mut();
            let session = sessions.get_mut(id)?;
            let pr_id = self
                .session_pr_cache
                .borrow()
                .get(id)
                .filter(|pull_request| has_news_after(pull_request, marked_at))
                .map(|pull_request| pull_request.id);
            session.record.turn_mark = Some(TurnMark {
                on_others: group == QueueGroup::WaitingOnOthers,
                at: marked_at,
                pr_id,
                report: None,
                reason: None,
            });
            // The user moved it, so it goes there without delay.
            session.queue_place.set(None);
            session.record.clone()
        };
        self.persist_record(record);
        self.refresh_queue();
        Some(marked_at)
    }

    /// Asks what the session the user just moved waits for, at the point in
    /// the sidebar where it was dropped. The session has moved already, so
    /// Escape or an empty answer only leaves out the reason.
    fn ask_wait_reason(&self, id: String, marked_at: u64, point: &gtk::graphene::Point) {
        let entry = gtk::Entry::builder()
            .placeholder_text("What is it waiting for?")
            .tooltip_text("Enter saves the reason, Escape leaves it out")
            .max_length(MAX_WAIT_REASON_CHARS as i32)
            .width_chars(30)
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("What is it waiting for?")]);
        // The panel stays when a rebuild of the sidebar replaces the rows.
        let popover = gtk::Popover::builder().child(&entry).build();
        popover.set_parent(&self.sidebar_panel);
        let (x, y) = (point.x() as i32, point.y() as i32);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x, y, 1, 1)));

        let closing = popover.downgrade();
        entry.connect_activate(move |_| {
            if let Some(popover) = closing.upgrade() {
                popover.popdown();
            }
        });
        // On the entry, so this runs before the popover closes itself.
        let escape = gtk::EventControllerKey::new();
        let discarded = entry.downgrade();
        escape.connect_key_pressed(move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape
                && let Some(entry) = discarded.upgrade()
            {
                entry.set_text("");
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(escape);

        let workspace = self.clone();
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        popover.connect_closed(move |popover| {
            // A click elsewhere closes it too, and keeps what was typed.
            workspace.set_wait_reason(&id, marked_at, &entry.text());
            if let Some(focus) = &focus {
                focus.grab_focus();
            }
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    }

    /// Adds what the session waits for to the mark the user set at
    /// `marked_at`, unless something ended that mark by now.
    fn set_wait_reason(&self, id: &str, marked_at: u64, reason: &str) {
        let Some(reason) = one_line(reason) else {
            return;
        };
        let record = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.clone());
        let Some(mut record) = record else {
            return;
        };
        if let Some(mark) = &mut record.turn_mark
            && mark.at == marked_at
            && mark.report.is_none()
        {
            mark.reason = Some(reason);
            self.save_turn(record);
            self.refresh_queue();
        }
    }

    /// Answers `session.set_waiting_on_others`: the agent's report that others
    /// have the move, or that they no longer do. The user's own mark gives way
    /// to a report, and stays when the agent takes one back.
    pub(super) fn set_waiting_on_others(
        &self,
        params: SessionSetWaitingOnOthersParams,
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
        let until = params.until.as_deref().and_then(parse_local_millis);
        let refusal = if !status_ui::is_agent(record.kind) {
            Some("only an agent's session can wait on others")
        } else if record.state == SessionState::Exited {
            Some("session has exited")
        } else if until.is_some_and(|until| until <= now_millis()) {
            Some("until has passed already")
        } else if params
            .awaited_session_id
            .as_ref()
            .is_some_and(|awaited| !self.sessions.borrow().contains_key(awaited))
        {
            Some("the session it waits for does not exist")
        } else {
            None
        };
        if let Some(reason) = refusal {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not set whom the session waits on",
                reason.to_owned(),
            );
            return;
        }
        if params.waiting {
            let pr = self
                .session_pr_cache
                .borrow()
                .get(&session_id)
                .filter(|pull_request| has_news_after(pull_request, now_millis()))
                .map(|pull_request| PrTurn::of(pull_request, false));
            record.turn_mark = Some(TurnMark {
                on_others: true,
                at: now_millis(),
                pr_id: pr.map(|pr| pr.id),
                report: Some(WaitReport {
                    reason: params.reason,
                    until,
                    session_id: params.awaited_session_id,
                    approvals: pr.map_or(0, |pr| pr.approvals),
                    objections: pr.map_or(0, |pr| pr.objections),
                }),
                reason: None,
            });
            record.done_at = None;
        } else {
            record.turn_mark = record.turn_mark.filter(|mark| mark.report.is_none());
        }
        self.save_turn(record);
        self.refresh_queue();
        self.respond_session_summary(pending, session_id, "Could not report the session");
    }

    /// A prompt is new work, also when it reaches the agent within a turn.
    pub(super) fn end_wait_report(&self, id: &str) {
        let record = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.clone());
        let Some(mut record) = record else {
            return;
        };
        if record
            .turn_mark
            .as_ref()
            .is_some_and(|mark| mark.report.is_some())
        {
            record.turn_mark = None;
            self.save_turn(record);
            self.refresh_queue();
        }
    }

    /// The prompt agtk sends the session on its own, with what becomes of the
    /// agent's own reports: the prompt ends one that it waits on others, also one
    /// that news on the PR already ended, and leaves its open asks standing.
    pub(super) fn with_turn_notes(&self, id: &str, prompt: &str) -> String {
        let sessions = self.sessions.borrow();
        let record = sessions.get(id).map(|session| &session.record);
        let report = record.and_then(|record| record.turn_mark.as_ref()?.report.as_ref());
        let asks = record
            .map(|record| open_asks(&record.asks).collect::<Vec<_>>())
            .unwrap_or_default();
        with_notes(prompt, report, &asks)
    }

    /// Keeps the session's report up to date with its PR; see `follow_pr`.
    pub(super) fn link_wait_report_to_pr(&self, id: &str, pull_request: &AzurePr) {
        let record = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.clone());
        let Some(mut record) = record else {
            return;
        };
        if let Some(mark) = &mut record.turn_mark
            && follow_pr(mark, pull_request)
        {
            self.save_turn(record);
        }
    }

    /// The reports of agents that say they wait on others and still do, by session id.
    pub(super) fn waiting_on_others_summaries(&self) -> HashMap<String, WaitingOnOthersSummary> {
        let facts = self.queue_facts();
        self.sessions
            .borrow()
            .values()
            .filter_map(|session| {
                let record = &session.record;
                let facts = facts.get(&record.id).copied().unwrap_or_default();
                let (mark, report) = standing_report(record, facts)?;
                let summary = WaitingOnOthersSummary {
                    since: mark.at,
                    reason: report.reason.clone(),
                    until: report.until,
                    awaited_session_id: report.session_id.clone(),
                };
                Some((record.id.clone(), summary))
            })
            .collect()
    }

    /// Answers with the session as it is now. It queues behind the save, so
    /// the caller observes a durable change.
    pub(super) fn respond_session_summary(
        &self,
        pending: PendingRequest,
        session_id: String,
        failure: &'static str,
    ) {
        self.run_io(
            || Ok(()),
            move |workspace, _| {
                let id = pending.request.id.clone();
                let response = workspace
                    .session_summary(&session_id)
                    .and_then(|summary| serde_json::to_value(summary).map_err(|e| e.to_string()));
                let _ = pending.respond(match response {
                    Ok(summary) => ControlResponse::success(id, summary),
                    Err(error) => ControlResponse::failure(
                        id,
                        ErrorCode::InternalError,
                        failure,
                        Some(serde_json::json!({ "reason": error })),
                    ),
                });
            },
        );
    }

    /// Lets a group header of the queue take a dragged session.
    fn enable_queue_group_drop(&self, row: &gtk::ListBoxRow, group: QueueGroup) {
        let target = gtk::DropTarget::new(String::static_type(), gtk::gdk::DragAction::MOVE);
        target.set_preload(true);
        let motion_workspace = self.clone();
        target.connect_motion(move |target, _, _| {
            let Some(row) = target.widget() else {
                return gtk::gdk::DragAction::empty();
            };
            let allowed = target
                .value()
                .and_then(|value| value.get::<String>().ok())
                .is_some_and(|dragged| motion_workspace.can_move_to_queue_group(&dragged, group));
            if !allowed {
                row.remove_css_class("drop-into");
                return gtk::gdk::DragAction::empty();
            }
            row.add_css_class("drop-into");
            gtk::gdk::DragAction::MOVE
        });
        target.connect_leave(|target| {
            if let Some(row) = target.widget() {
                row.remove_css_class("drop-into");
            }
        });
        let drop_workspace = self.clone();
        target.connect_drop(move |target, value, x, y| {
            let Some(row) = target.widget() else {
                return false;
            };
            row.remove_css_class("drop-into");
            let Ok(dragged) = value.get::<String>() else {
                return false;
            };
            if !drop_workspace.can_move_to_queue_group(&dragged, group) {
                return false;
            }
            drop_workspace.drop_in_queue_group(dragged, group, &row, (x, y));
            true
        });
        row.add_controller(target);
    }

    /// Shows the queue's extra captions on this window's rows, or hides them
    /// for the project list.
    pub(super) fn show_queue_captions(&self) {
        let is_queue = self.queue.is_queue.get();
        let facts = self.queue_facts();
        let sessions = self.sessions.borrow();
        for session in sessions.values() {
            let Some(row) = session.row(self.window_id) else {
                continue;
            };
            let manager = started_ui::manager_of(&session.record, |id| {
                sessions.get(id).map(|session| &session.record)
            });
            let prefix = is_queue
                .then(|| queue_caption_prefix(&session.record, manager))
                .flatten();
            row.project_label.set_tooltip_text(
                manager
                    .map(|manager| format!("Started by {}", manager.name))
                    .as_deref(),
            );
            row.project_label.set_text(prefix.as_deref().unwrap_or(""));
            row.project_label.set_visible(prefix.is_some());
            let place_of = |session: &SessionView| {
                let facts = facts.get(&session.record.id).copied();
                session.listed_place(facts.unwrap_or_default())
            };
            let place = place_of(session);
            let group = place.group;
            let started = (is_queue && group == QueueGroup::AlwaysOn)
                .then(|| {
                    started_ui::started_summary(
                        sessions
                            .values()
                            .filter(|started| {
                                started.record.started_by.as_deref()
                                    == Some(session.record.id.as_str())
                            })
                            .map(|started| place_of(started).group),
                    )
                })
                .flatten();
            row.started_label.set_text(started.as_deref().unwrap_or(""));
            row.started_label.set_visible(started.is_some());
            row.caption_line.set_visible(started.is_none());
            let facts = facts.get(&session.record.id).copied().unwrap_or_default();
            let reason = is_queue
                .then(|| row_reason(&session.record, group, facts))
                .flatten();
            let reason = reason.as_deref();
            // What the user has to do is worth a second line.
            let is_question = group == QueueGroup::YourTurn;
            row.wait_label.set_wrap(is_question);
            row.wait_label.set_lines(if is_question { 2 } else { 1 });
            row.wait_label.set_text(reason.unwrap_or(""));
            row.wait_label.set_tooltip_text(reason);
            row.wait_label.set_visible(reason.is_some());
            let shows_age = is_queue && group.shows_age();
            row.age_label.set_visible(shows_age);
            if shows_age {
                refresh_age_label(&row.age_label, place.since);
            }
        }
    }

    /// Keeps the shown waiting times current.
    pub(super) fn refresh_age_labels(&self) {
        for session in self.sessions.borrow().values() {
            let Some(place) = session.queue_place.get() else {
                continue;
            };
            for row in session.all_rows() {
                if row.age_label.is_visible() {
                    refresh_age_label(&row.age_label, place.since);
                }
            }
        }
        for window in self.all_windows() {
            window.asks.refresh_ages();
        }
    }

    /// What the session's own pull request says about whose move it is, when
    /// agtk linked the session to one.
    pub(super) fn session_pr_turn(&self, record: &SessionRecord) -> Option<PrTurn> {
        let cache = self.session_pr_cache.borrow();
        let pull_request = cache.get(&record.id)?;
        let has_unseen_review = record
            .project_root
            .as_deref()
            .and_then(|root| self.pr_attention(root, pull_request.id))
            == Some(PrAttention::Review);
        Some(PrTurn::of(pull_request, has_unseen_review))
    }

    /// Heads one group of the Queue view, and folds it.
    pub(super) fn queue_group_header(
        &self,
        group: QueueGroup,
        count: usize,
        is_expanded: bool,
    ) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        row.add_css_class("queue-group");
        let contents = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        contents.add_css_class("dim-label");
        let label = gtk::Label::new(Some(group.title()));
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.add_css_class("heading");
        let count_label = gtk::Label::new(Some(&count.to_string()));
        count_label.add_css_class("numeric");
        let icon = gtk::Image::from_icon_name(if is_expanded {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        });
        icon.set_pixel_size(14);
        count_label.set_visible(group.shows_count());
        contents.append(&icon);
        contents.append(&label);
        contents.append(&count_label);
        let fold_hint = if is_expanded {
            "Click to hide these sessions"
        } else {
            "Click to show these sessions"
        };
        let tooltip = match group {
            QueueGroup::YourTurn => {
                format!("{fold_hint}\nDrag a session here when it is your move again")
            }
            QueueGroup::WaitingOnOthers => {
                format!("{fold_hint}\nDrag a session here while you wait on someone else")
            }
            QueueGroup::NothingToDo => {
                format!("{fold_hint}\nNothing here waits for you: what you have not read is on top")
            }
            _ => fold_hint.to_owned(),
        };
        let toggle = gtk::Button::builder()
            .child(&contents)
            .hexpand(true)
            .tooltip_text(tooltip)
            .build();
        toggle.add_css_class("flat");
        toggle.update_state(&[gtk::accessible::State::Expanded(Some(is_expanded))]);
        let workspace = self.clone();
        toggle.connect_clicked(move |_| workspace.set_queue_group_expanded(group, !is_expanded));
        row.set_child(Some(&toggle));
        if group.takes_drops() {
            self.enable_queue_group_drop(&row, group);
        }
        row
    }

    /// The sessions waiting on the user that this window lists, longest waiting
    /// first. The pinned session is always in view, so it only counts while
    /// its turn is new or it asks something.
    fn waiting_session_ids(&self) -> Vec<String> {
        let facts = self.queue_facts();
        let sessions = self.sessions.borrow();
        let mut waiting = sessions
            .values()
            .map(|session| &session.record)
            .filter(|record| !self.hides(&record.id))
            .filter(|record| {
                !self.is_pinned(&record.id)
                    || matches!(record.state, SessionState::Ready | SessionState::Waiting)
            })
            .filter_map(|record| {
                let facts = facts.get(&record.id).copied().unwrap_or_default();
                Some((
                    next_rank(record, facts)?,
                    record.position,
                    record.id.clone(),
                ))
            })
            .collect::<Vec<_>>();
        waiting.sort();
        waiting.into_iter().map(|(.., id)| id).collect()
    }

    /// Goes to the session that has waited on the user longest. From one of
    /// those it goes on to the next, so pressing again walks the queue.
    pub(super) fn select_next_waiting_session(&self) {
        if !self.go_to_next_waiting_session() {
            self.show_error("No session is waiting on you");
        }
    }

    fn go_to_next_waiting_session(&self) -> bool {
        let waiting = self.waiting_session_ids();
        if waiting.is_empty() {
            return false;
        }
        let current = self.focused_session_id();
        let index = waiting
            .iter()
            .position(|id| current.as_deref() == Some(id.as_str()))
            .map_or(0, |index| (index + 1) % waiting.len());
        self.show_session(&waiting[index]);
        true
    }

    pub(super) fn load_auto_advance(&self, enabled: bool) {
        self.auto_advance.set(enabled);
        for window in self.all_windows() {
            window.preferences.show_auto_advance(enabled);
        }
    }

    pub(super) fn set_auto_advance(&self, enabled: bool) {
        if self.auto_advance.get() == enabled {
            return;
        }
        self.load_auto_advance(enabled);
        self.save_preference(AUTO_ADVANCE_PREFERENCE, serde_json::json!(enabled));
    }

    /// The user gave the agent in `id` work. With auto-advance on, the window
    /// they did that in goes on to the session that has waited longest.
    pub(super) fn advance_after_input(&self, id: &str) {
        if !self.auto_advance.get() {
            return;
        }
        let is_agent = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| status_ui::is_agent(session.record.kind));
        if !is_agent {
            return;
        }
        for window in self.all_windows() {
            if window.selected_session_id().as_deref() == Some(id)
                && !window.is_pinned(id)
                && window.window.is_active()
            {
                // Once the input has made the session busy, so it left the queue.
                glib::idle_add_local_once(move || {
                    window.go_to_next_waiting_session();
                });
            }
        }
    }

    pub(super) fn toggle_always_on(&self, id: &str) {
        let is_on = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| session.record.always_on);
        self.set_always_on(id, !is_on);
    }

    /// Marks the session always on, or takes the mark off again. False when
    /// there is no such session.
    pub(super) fn set_always_on(&self, id: &str, always_on: bool) -> bool {
        let record = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return false;
            };
            session.record.always_on = always_on;
            session.record.clone()
        };
        self.persist_record(record);
        self.show_park_state(id);
        self.refresh_queue();
        true
    }

    /// Parks the session, or resumes it when it is parked.
    pub(super) fn toggle_park(&self, id: &str) {
        let parked = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| session.record.is_parked());
        if parked {
            self.resume_exited_session(id);
        } else if let Err(error) = self.park_session(id, None, false) {
            self.show_error(error);
        }
    }

    /// Answers `session.park` and `session.unpark`.
    pub(super) fn handle_park_control(&self, pending: PendingRequest) {
        let (session_id, park, until) = match &pending.request.command {
            ControlCommand::SessionPark(params) => {
                let until = params.until.as_deref().and_then(parse_local_millis);
                (params.session_id.clone(), true, until)
            }
            ControlCommand::SessionUnpark(params) => (params.session_id.clone(), false, None),
            _ => return,
        };
        let record = self
            .sessions
            .borrow()
            .get(&session_id)
            .map(|session| session.record.clone());
        let Some(record) = record else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        if !park {
            if !record.is_parked() {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not resume the session",
                    "the session is not parked".to_owned(),
                );
            } else if record.state != SessionState::Exited {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not resume the session",
                    "its agent is still stopping; try again in a moment".to_owned(),
                );
            } else if let Some(copy) = self.running_copy_of(&record) {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not resume the session",
                    agents_ui::already_open(&copy),
                );
            } else {
                self.relaunch_agent(&session_id, record.conversation_id, false, Some(pending));
            }
            return;
        }
        let by_agent = self.asking_agent(&pending).is_some();
        if let Err(error) = self.park_session(&session_id, until, by_agent) {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not park the session",
                error.to_owned(),
            );
            return;
        }
        self.respond_session_summary(pending, session_id, "Could not report the parked session");
    }

    /// Stops the session's agent and keeps its row to pick up later. The mark
    /// is saved before the agent stops, so after a crash in between agtk still
    /// finds the session parked. A parked session only takes another `until`,
    /// the time it comes back to the user. `by_agent` says who parks it.
    pub(super) fn park_session(
        &self,
        id: &str,
        until: Option<u64>,
        by_agent: bool,
    ) -> Result<(), &'static str> {
        let Some(mut record) = self.sessions.borrow().get(id).map(|s| s.record.clone()) else {
            return Err("the session is gone");
        };
        if until.is_some_and(|until| until <= now_millis()) {
            return Err("until has passed already");
        }
        if record.is_parked() {
            if until.is_some() {
                record.parked_until = until;
                if let Some(session) = self.sessions.borrow_mut().get_mut(id) {
                    session.record.parked_until = until;
                }
                self.persist_record(record);
                self.show_park_state(id);
                self.refresh_queue();
            }
            return Ok(());
        }
        if !can_park(&record) {
            return Err(
                "only a Claude or Codex session whose conversation agtk knows can be parked, \
                 because it resumes from that conversation",
            );
        }
        let parked = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return Err("the session is gone");
            };
            session.record.parked_at = Some(now_millis());
            session.record.parked_until = until;
            session.record.parked_by_agent = by_agent;
            session.record.parked_at_work = matches!(
                session.record.state,
                SessionState::Busy | SessionState::Waiting
            );
            session.record.clone()
        };
        self.persist_record(parked.clone());
        for window in self.all_windows() {
            if window.is_pinned(id) {
                window.unpin_session(false);
            }
        }
        self.show_park_state(id);
        self.rebuild_sidebar();
        if parked.state != SessionState::Exited {
            self.stop_hosts(&[id.to_owned()]);
        }
        Ok(())
    }

    /// Stops the hosts of parked or shelved sessions, all at once. Their rows
    /// stay: the terminal's end marks each exited, as for any agent that stops.
    pub(super) fn stop_hosts(&self, ids: &[String]) {
        let targets = {
            let sessions = self.sessions.borrow();
            ids.iter()
                .filter_map(|id| {
                    let session = sessions.get(id)?;
                    Some((
                        session.record.name.clone(),
                        session.record.socket_path.clone(),
                        session.control.as_ref()?.try_clone(),
                    ))
                })
                .collect::<Vec<_>>()
        };
        if targets.is_empty() {
            return;
        }
        self.run_io(
            move || {
                let mut stopping = Vec::new();
                for (name, socket, control) in targets {
                    let sent = control.and_then(|mut control| {
                        control.set_write_timeout(Some(Duration::from_secs(1)))?;
                        control.write_all(b"K")
                    });
                    if let Err(error) = sent {
                        eprintln!("agtk: could not ask the host of {name} to stop: {error}");
                    }
                    stopping.push((name, socket));
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                // The rest had the same time, so each gets one last look.
                stopping.retain(|(_, socket)| {
                    while socket.exists() {
                        if Instant::now() >= deadline {
                            return true;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    false
                });
                Ok(stopping)
            },
            |workspace, result| {
                let names = result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>();
                if !names.is_empty() {
                    workspace.show_error(&format!("Could not stop {}", names.join(", ")));
                }
            },
        );
    }

    /// Shows on the session's rows whether it is parked or can be.
    pub(super) fn show_park_state(&self, id: &str) {
        let sessions = self.sessions.borrow();
        let Some(session) = sessions.get(id) else {
            return;
        };
        for row in session.all_rows() {
            show_park_controls(row, &session.record);
        }
    }

    /// Fills in when the agents that wait on the user began to, for sessions
    /// saved before agtk kept that: the time of their last answer in their log.
    pub(super) fn backfill_waiting_since(&self) {
        let conversations = self
            .sessions
            .borrow()
            .values()
            .filter(|session| {
                session.record.waiting_since.is_none()
                    && matches!(
                        session.record.state,
                        SessionState::Ready | SessionState::Waiting | SessionState::Idle
                    )
                    && status_ui::is_agent(session.record.kind)
            })
            .filter_map(|session| {
                let provider = AgentProvider::from_kind(session.record.kind)?;
                let conversation = session.record.conversation_id.clone()?;
                Some((session.record.id.clone(), provider, conversation))
            })
            .collect::<Vec<_>>();
        if conversations.is_empty() {
            return;
        }
        let discovery = self.provider_discovery();
        self.run_slow(
            move || {
                let keys = conversations
                    .iter()
                    .map(|(_, provider, conversation)| (*provider, conversation.clone()))
                    .collect::<Vec<_>>();
                let messages = discovery.last_agent_messages(&keys, 1)?;
                Ok(conversations
                    .into_iter()
                    .filter_map(|(id, provider, conversation)| {
                        let at = messages.get(&(provider, conversation))?.timestamp?;
                        Some((id, at))
                    })
                    .collect::<Vec<_>>())
            },
            |workspace, result| {
                let Ok(found) = result else {
                    return;
                };
                let mut changed = Vec::new();
                {
                    let mut sessions = workspace.sessions.borrow_mut();
                    for (id, at) in found {
                        if let Some(session) = sessions.get_mut(&id)
                            && session.record.waiting_since.is_none()
                        {
                            session.record.waiting_since = Some(at);
                            changed.push(session.record.clone());
                        }
                    }
                }
                if changed.is_empty() {
                    return;
                }
                for record in changed {
                    workspace.persist_record(record);
                }
                workspace.refresh_queue();
            },
        );
    }
}

/// The park button of one row, its menu items for the queue, and its dimmed
/// look while parked.
pub(super) fn show_park_controls(row: &SessionRow, record: &SessionRecord) {
    let parked = record.is_parked();
    let (icon, tooltip, item) = if parked {
        (
            "media-playback-start-symbolic",
            "Resume the parked session",
            "Resume Parked Session",
        )
    } else {
        (
            "media-playback-pause-symbolic",
            "Park the session: stop its agent and keep it for later",
            "Park Session",
        )
    };
    row.park_button.set_visible(parked || can_park(record));
    if row.park_button.icon_name().as_deref() != Some(icon) {
        row.park_button.set_icon_name(icon);
        row.park_button.set_tooltip_text(Some(tooltip));
    }
    if parked {
        row.row.add_css_class("session-parked");
    } else {
        row.row.remove_css_class("session-parked");
    }
    let shown = (0..row.park_menu.n_items())
        .filter_map(|index| {
            row.park_menu
                .item_attribute_value(index, "label", Some(glib::VariantTy::STRING))?
                .get::<String>()
        })
        .collect::<Vec<_>>();
    let mut wanted = Vec::new();
    if parked || can_park(record) {
        wanted.push((item, "win.session-park"));
        wanted.push(("Park Until…", "win.session-park-until"));
    }
    if parked && (record.parked_by_agent || record.parked_until.is_some()) {
        wanted.push(("Keep Parked", "win.session-keep-parked"));
    }
    wanted.push(if record.always_on {
        ("Remove from Always On", "win.session-always-on")
    } else {
        ("Keep in Always On", "win.session-always-on")
    });
    if open_asks(&record.asks).next().is_some() {
        wanted.push(("Mark Its Asks as Answered", "win.session-asks-answered"));
    }
    if !shown.iter().eq(wanted.iter().map(|(label, _)| *label)) {
        row.park_menu.remove_all();
        for (label, action) in wanted {
            row.park_menu
                .append_item(&menus::targeted_item(label, action, &record.id));
        }
    }
    let title = row_title(record);
    if row.label.text() != title {
        row.label.set_text(&title);
    }
}

pub(super) fn refresh_age_label(label: &gtk::Label, since: u64) {
    let text = status_ui::elapsed_since(since);
    if label.text() != text {
        label.set_text(&text);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        PrTurn, QueueFacts, QueueGroup, can_park, collapsed_groups, ended_report_note, follow_pr,
        has_news_after, mark_holds, next_rank, queue_since, row_title, standing_report,
        turn_mark_after, waiting_since_after, with_notes, your_turn_reason,
    };
    use crate::ask::add_found;

    const NONE: QueueFacts = QueueFacts {
        pr: None,
        started_working: false,
        started_done_at: 0,
        wait_over: None,
        park_over: false,
        has_manager: false,
        is_followed: false,
        now: 0,
    };

    fn queue_rank(record: &SessionRecord, facts: QueueFacts) -> (QueueGroup, bool, u64, i64) {
        QueuePlace::of(record, facts).rank(record.position)
    }

    fn with_pr(pr: PrTurn) -> QueueFacts {
        QueueFacts {
            pr: Some(pr),
            ..NONE
        }
    }
    use crate::azure::AzurePr;
    use crate::persist::{SessionRecord, TurnMark, WaitReport};
    use crate::session::{SessionKind, SessionState};
    use crate::ui::queue_place::QueuePlace;
    use crate::ui::wait_over::WaitOver;
    use std::path::PathBuf;

    fn agent(id: &str, state: SessionState) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state,
            name: id.to_owned(),
            conversation_id: Some(format!("{id}-conversation")),
            ..SessionRecord::discovered(id, PathBuf::from("/unused"))
        }
    }

    #[test]
    fn sessions_fall_in_groups_by_what_they_wait_for() {
        // A result to read, and one the user has read.
        for state in [SessionState::Ready, SessionState::Idle] {
            assert_eq!(
                QueueGroup::of(&agent("a", state), NONE),
                QueueGroup::NothingToDo
            );
        }
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Waiting), NONE),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Exited), NONE),
            QueueGroup::YourTurn
        );
        assert_eq!(
            QueueGroup::of(&agent("a", SessionState::Busy), NONE),
            QueueGroup::Working
        );
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        assert_eq!(QueueGroup::of(&shell, NONE), QueueGroup::Terminals);
        let mut parked = agent("p", SessionState::Exited);
        parked.parked_at = Some(5);
        assert_eq!(QueueGroup::of(&parked, NONE), QueueGroup::Parked);
        for group in QueueGroup::ALL {
            assert_eq!(QueueGroup::parse(group.name()), Some(group));
        }
    }

    fn asking(state: SessionState) -> SessionRecord {
        let mut record = agent("a", state);
        let title = "Merge it?".to_owned();
        add_found(&mut record.asks, title, None, false, 50);
        record.state_changed_at = 60;
        record
    }

    #[test]
    fn the_rows_of_its_asks_stand_for_an_agent_that_rests() {
        for state in [SessionState::Ready, SessionState::Idle] {
            let place = QueueGroup::with_reason(&asking(state), NONE);
            assert_eq!(place, (QueueGroup::YourTurn, true));
        }
        // Elsewhere the session has a row of its own next to its ask.
        let busy = QueueGroup::with_reason(&asking(SessionState::Busy), NONE);
        assert_eq!(busy, (QueueGroup::Working, false));
        let mut waits = asking(SessionState::Idle);
        waits.turn_mark = Some(reported(None));
        let place = QueueGroup::with_reason(&waits, NONE);
        assert_eq!(place, (QueueGroup::WaitingOnOthers, false));
        // A permission is something else than its ask.
        let blocked = QueueGroup::with_reason(&asking(SessionState::Waiting), NONE);
        assert_eq!(blocked, (QueueGroup::YourTurn, false));
        for record in [asking(SessionState::Busy), waits] {
            assert_eq!(next_rank(&record, NONE), Some((QueueGroup::YourTurn, 50)));
        }
    }

    #[test]
    fn an_agent_with_a_manager_leaves_the_user_alone() {
        let managed = QueueFacts {
            has_manager: true,
            is_followed: true,
            ..NONE
        };
        let ready = agent("a", SessionState::Ready);
        assert_eq!(QueueGroup::of(&ready, managed), QueueGroup::NothingToDo);
        assert_eq!(next_rank(&ready, managed), None);
        let asks = asking(SessionState::Ready);
        assert_eq!(QueueGroup::of(&asks, managed), QueueGroup::WaitingOnOthers);
        assert_eq!(next_rank(&asks, managed), None);
        // Its manager does not hear of the result, so the user has to read it.
        let unheard = QueueFacts {
            is_followed: false,
            ..managed
        };
        assert_eq!(QueueGroup::of(&ready, unheard), QueueGroup::NothingToDo);
        assert!(next_rank(&ready, unheard).is_some());
        assert!(queue_rank(&ready, unheard) < queue_rank(&ready, managed));
        // Only the user can allow something.
        let blocked = agent("a", SessionState::Waiting);
        assert_eq!(QueueGroup::of(&blocked, managed), QueueGroup::YourTurn);
    }

    #[test]
    fn what_needs_the_user_comes_before_what_there_is_to_read() {
        let mut result = agent("result", SessionState::Ready);
        result.waiting_since = Some(10);
        let mut ranks =
            [&result, &asking(SessionState::Ready)].map(|record| next_rank(record, NONE).unwrap());
        ranks.sort();
        assert_eq!(
            ranks,
            [(QueueGroup::YourTurn, 50), (QueueGroup::NothingToDo, 10)]
        );
        assert_eq!(next_rank(&agent("a", SessionState::Idle), NONE), None);
    }

    #[test]
    fn an_always_on_session_stays_apart_and_only_counts_for_next_when_it_asks() {
        let mut assistant = agent("assistant", SessionState::Ready);
        assistant.waiting_since = Some(100);
        assert_eq!(
            next_rank(&assistant, NONE),
            Some((QueueGroup::NothingToDo, 100))
        );
        assistant.always_on = true;
        for state in [SessionState::Ready, SessionState::Busy, SessionState::Idle] {
            assistant.state = state;
            assert_eq!(QueueGroup::of(&assistant, NONE), QueueGroup::AlwaysOn);
            assert_eq!(next_rank(&assistant, NONE), None);
        }
        assistant.state = SessionState::Waiting;
        assert_eq!(
            next_rank(&assistant, NONE),
            Some((QueueGroup::YourTurn, 100))
        );
        assistant.parked_at = Some(200);
        assert_eq!(QueueGroup::of(&assistant, NONE), QueueGroup::Parked);
        assert_eq!(next_rank(&assistant, NONE), None);
    }

    #[test]
    fn folded_groups_are_read_back_and_parked_starts_folded() {
        let saved = serde_json::json!(["working", "gone", 3]);
        assert_eq!(
            collapsed_groups(Some(&saved), false),
            BTreeSet::from([QueueGroup::Working])
        );
        assert!(collapsed_groups(Some(&serde_json::json!([])), false).is_empty());
        assert_eq!(
            collapsed_groups(None, false),
            BTreeSet::from([QueueGroup::Parked])
        );
        assert!(collapsed_groups(None, true).is_empty());
    }

    #[test]
    fn the_longest_waiting_session_comes_first() {
        let mut recent = agent("recent", SessionState::Ready);
        recent.waiting_since = Some(200);
        recent.position = 0;
        let mut old = agent("old", SessionState::Ready);
        old.waiting_since = Some(100);
        old.position = 1;
        let busy = agent("busy", SessionState::Busy);
        let mut ranks = [&recent, &busy, &old]
            .map(|record| (queue_rank(record, NONE), record.id.clone()))
            .to_vec();
        ranks.sort();
        let order = ranks.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        assert_eq!(order, ["old", "recent", "busy"]);
    }

    #[test]
    fn unread_results_come_before_the_read_ones_of_which_the_last_comes_first() {
        let rank = |state: SessionState, at: u64| {
            let record = SessionRecord {
                waiting_since: Some(at),
                ..agent("a", state)
            };
            queue_rank(&record, NONE)
        };
        let ranks = [
            rank(SessionState::Ready, 150),
            rank(SessionState::Ready, 300),
            rank(SessionState::Idle, 200),
            rank(SessionState::Idle, 100),
        ];
        assert!(ranks.is_sorted(), "{ranks:?}");
    }

    #[test]
    fn the_last_parked_session_comes_first() {
        let parked = |id: &str, at: u64| SessionRecord {
            parked_at: Some(at),
            ..agent(id, SessionState::Exited)
        };
        let busy = agent("busy", SessionState::Busy);
        let mut ranks = [&parked("old", 100), &parked("recent", 200), &busy]
            .map(|record| (queue_rank(record, NONE), record.id.clone()))
            .to_vec();
        ranks.sort();
        let order = ranks.into_iter().map(|(_, id)| id).collect::<Vec<_>>();
        assert_eq!(order, ["busy", "recent", "old"]);
    }

    fn own_pr(votes: &[i64]) -> AzurePr {
        serde_json::from_value(serde_json::json!({
            "id": 7, "title": "Fix it", "author": "Me", "isOwnAuthor": true,
            "isDraft": false, "sourceBranch": "fix", "targetBranch": "main",
            "createdAt": 100, "updatedAt": 0, "latestReviewAt": 300,
            "mergeStatus": "succeeded", "reviewerVotes": votes, "unresolvedThreads": 0,
            "url": "https://dev.azure.com/org/project/_git/repo/pullrequest/7"
        }))
        .unwrap()
    }

    #[test]
    fn an_own_pr_out_for_review_waits_on_others_once_the_turn_was_seen() {
        let pr = with_pr(PrTurn::of(&own_pr(&[]), false));
        assert!(pr.waits_on_others());
        let seen = agent("a", SessionState::Idle);
        assert_eq!(QueueGroup::of(&seen, pr), QueueGroup::WaitingOnOthers);
        // A new turn is the user's to read first, and a permission theirs to give.
        let new_turn = agent("a", SessionState::Ready);
        assert_eq!(QueueGroup::of(&new_turn, pr), QueueGroup::NothingToDo);
        let asks = agent("a", SessionState::Waiting);
        assert_eq!(QueueGroup::of(&asks, pr), QueueGroup::YourTurn);
        // It waits since the PR's last review activity, when that came later.
        let mut early = agent("a", SessionState::Idle);
        early.waiting_since = Some(200);
        assert_eq!(queue_since(&early, pr), 300);
    }

    #[test]
    fn an_own_pr_that_cannot_go_on_is_the_users() {
        let unseen = PrTurn::of(&own_pr(&[]), true);
        let approved = PrTurn::of(&own_pr(&[10]), false);
        let wants_changes = PrTurn::of(&own_pr(&[-5]), false);
        let mut completes = own_pr(&[10]);
        completes.auto_completes = true;
        let completes = with_pr(PrTurn::of(&completes, false));
        let mut draft = own_pr(&[]);
        draft.is_draft = true;
        let mut merged = own_pr(&[]);
        merged.status = "completed".to_owned();
        let seen = agent("a", SessionState::Idle);
        for (pr, reason) in [
            (unseen, "There are new comments on PR 7"),
            (approved, "PR 7 is approved"),
            (wants_changes, "A reviewer wants changes in PR 7"),
        ] {
            let facts = with_pr(pr);
            assert_eq!(QueueGroup::of(&seen, facts), QueueGroup::YourTurn);
            assert_eq!(your_turn_reason(&seen, facts).as_deref(), Some(reason));
        }
        assert_eq!(
            QueueGroup::of(&seen, completes),
            QueueGroup::WaitingOnOthers
        );
        // A draft is still the agent's, and a merged one needs nothing.
        for pr in [PrTurn::of(&draft, false), PrTurn::of(&merged, false)] {
            assert_eq!(QueueGroup::of(&seen, with_pr(pr)), QueueGroup::NothingToDo);
        }
        // Someone else's PR is not the user's to wait on, nor does it set their wait.
        let mut theirs = own_pr(&[]);
        theirs.is_own_author = false;
        let theirs = with_pr(PrTurn::of(&theirs, false));
        assert_eq!(QueueGroup::of(&seen, theirs), QueueGroup::NothingToDo);
        let mut early = agent("a", SessionState::Idle);
        early.waiting_since = Some(200);
        assert_eq!(queue_since(&early, theirs), 200);
    }

    #[test]
    fn a_dragged_session_waits_until_its_pr_has_news_after_the_drag() {
        let mut review = own_pr(&[]);
        review.is_own_author = false;
        let quiet = with_pr(PrTurn::of(&review, false));
        let mut session = agent("a", SessionState::Idle);
        session.turn_mark = Some(TurnMark {
            on_others: true,
            at: 400,
            pr_id: Some(7),
            report: None,
            reason: None,
        });
        assert_eq!(QueueGroup::of(&session, quiet), QueueGroup::WaitingOnOthers);
        assert_eq!(queue_since(&session, quiet), 400);
        // The author answers after the drag: it is the user's move again.
        review.latest_review_at = 500;
        let answered = with_pr(PrTurn::of(&review, false));
        assert_eq!(QueueGroup::of(&session, answered), QueueGroup::YourTurn);
        assert_eq!(
            your_turn_reason(&session, answered).as_deref(),
            Some("There is news on what it waited for")
        );
        // So it is once the PR merges, which it stays linked after.
        let mut merged = own_pr(&[]);
        merged.is_own_author = false;
        merged.status = "completed".to_owned();
        merged.closed_at = Some(500);
        let merged = with_pr(PrTurn::of(&merged, false));
        assert_eq!(QueueGroup::of(&session, merged), QueueGroup::YourTurn);
        // The PR was abandoned and left the session.
        assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::YourTurn);
        // Without a PR the mark lasts until the agent moves.
        let mut colleague = agent("b", SessionState::Idle);
        colleague.turn_mark = Some(TurnMark {
            on_others: true,
            at: 400,
            pr_id: None,
            report: None,
            reason: None,
        });
        assert_eq!(
            QueueGroup::of(&colleague, NONE),
            QueueGroup::WaitingOnOthers
        );
        let mark = colleague.turn_mark.as_ref().unwrap();
        assert!(mark_holds(mark, answered));
    }

    #[test]
    fn a_mark_set_after_the_merge_does_not_belong_to_that_pr() {
        assert!(has_news_after(&own_pr(&[]), 400));
        let mut merged = own_pr(&[]);
        merged.status = "completed".to_owned();
        merged.closed_at = Some(300);
        assert!(!has_news_after(&merged, 400));
        // agtk can hear of the PR only once it is merged: that is news.
        assert!(has_news_after(&merged, 200));
    }

    #[test]
    fn taking_an_own_pr_back_keeps_it_in_your_turn() {
        let waiting = with_pr(PrTurn::of(&own_pr(&[]), false));
        let mut session = agent("a", SessionState::Idle);
        session.turn_mark = Some(TurnMark {
            on_others: false,
            at: 400,
            pr_id: Some(7),
            report: None,
            reason: None,
        });
        assert_eq!(QueueGroup::of(&session, waiting), QueueGroup::YourTurn);
    }

    #[test]
    fn a_session_waits_on_others_while_one_it_started_works() {
        let mut review = agent("review", SessionState::Busy);
        review.started_by = Some("lead".to_owned());
        let mut facts = NONE;
        facts.add_started(&review, false);
        let mut lead = agent("lead", SessionState::Idle);
        lead.waiting_since = Some(100);
        assert_eq!(QueueGroup::of(&lead, facts), QueueGroup::WaitingOnOthers);
        assert_eq!(queue_since(&lead, facts), 100);
        // A new turn of its own is the user's to read first.
        let fresh = agent("lead", SessionState::Ready);
        assert_eq!(QueueGroup::of(&fresh, facts), QueueGroup::NothingToDo);
        // Asking for permission is still work the lead waits on.
        let mut asks = agent("review", SessionState::Waiting);
        asks.started_by = Some("lead".to_owned());
        let mut facts = NONE;
        facts.add_started(&asks, true);
        assert_eq!(QueueGroup::of(&lead, facts), QueueGroup::WaitingOnOthers);
    }

    #[test]
    fn a_finished_started_session_ends_the_wait_for_it() {
        let mut review = agent("review", SessionState::Ready);
        review.waiting_since = Some(500);
        let mut facts = NONE;
        facts.add_started(&review, false);
        let mut lead = agent("lead", SessionState::Idle);
        lead.waiting_since = Some(100);
        assert_eq!(QueueGroup::of(&lead, facts), QueueGroup::NothingToDo);
        // A shell it opened, or a parked agent, is no work it waits on.
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        let mut parked = agent("p", SessionState::Busy);
        parked.parked_at = Some(1);
        let mut facts = NONE;
        facts.add_started(&shell, false);
        facts.add_started(&parked, false);
        assert!(!facts.started_working);
        // A drag before the started session finished gives way to that news.
        let mut marked = agent("lead", SessionState::Idle);
        marked.turn_mark = Some(TurnMark {
            on_others: true,
            at: 400,
            pr_id: None,
            report: None,
            reason: None,
        });
        let mut facts = NONE;
        facts.add_started(&review, false);
        assert_eq!(QueueGroup::of(&marked, facts), QueueGroup::YourTurn);
        // agtk tells the lead itself, so the user need not look.
        let mut facts = NONE;
        facts.add_started(&review, true);
        assert_eq!(QueueGroup::of(&marked, facts), QueueGroup::WaitingOnOthers);
    }

    #[test]
    fn the_agent_moving_ends_the_users_mark() {
        let mark = Some(TurnMark {
            on_others: true,
            at: 1,
            pr_id: None,
            report: None,
            reason: None,
        });
        for (previous, next) in [
            (SessionState::Idle, SessionState::Busy),
            (SessionState::Idle, SessionState::Running),
            (SessionState::Busy, SessionState::Ready),
            (SessionState::Busy, SessionState::Waiting),
        ] {
            assert_eq!(turn_mark_after(previous, next, mark.clone()), None);
        }
        // Looking at the session turns Ready into Idle: that is no move.
        for next in [SessionState::Idle, SessionState::Exited] {
            assert_eq!(
                turn_mark_after(SessionState::Ready, next, mark.clone()),
                mark
            );
        }
    }

    fn reported(pr_id: Option<u64>) -> TurnMark {
        TurnMark {
            on_others: true,
            at: 400,
            pr_id,
            report: Some(WaitReport {
                reason: Some("review of PR 7".to_owned()),
                ..WaitReport::default()
            }),
            reason: None,
        }
    }

    #[test]
    fn a_mark_says_what_it_waits_for_in_the_words_of_who_set_it() {
        let mut mark = reported(None);
        assert_eq!(mark.wait_reason(), Some("review of PR 7"));
        mark.report = None;
        assert_eq!(mark.wait_reason(), None);
        mark.reason = Some("answer from Sanne".to_owned());
        assert_eq!(mark.wait_reason(), Some("answer from Sanne"));
        // It is saved with the session, and a mark from before it still loads.
        let saved = serde_json::to_value(&mark).unwrap();
        assert_eq!(saved["reason"], "answer from Sanne");
        assert_eq!(serde_json::from_value::<TurnMark>(saved).unwrap(), mark);
        let old = serde_json::json!({"onOthers": true, "at": 400});
        assert_eq!(
            serde_json::from_value::<TurnMark>(old).unwrap().reason,
            None
        );
    }

    #[test]
    fn an_agents_report_outlives_its_turn_and_moves_the_session_right_away() {
        // It reports while it works: until the turn ends it is still at work.
        let mut session = agent("a", SessionState::Busy);
        session.turn_mark = Some(reported(None));
        assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::Working);
        // The end of the turn moves it, before the user saw that turn.
        for next in [SessionState::Ready, SessionState::Idle] {
            session.turn_mark = turn_mark_after(session.state, next, session.turn_mark.take());
            session.state = next;
            assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::WaitingOnOthers);
        }
        assert_eq!(queue_since(&session, NONE), 400);
        assert!(standing_report(&session, NONE).is_some());
        // New work ends it, and the next turn is the user's to read.
        for (previous, next) in [
            (SessionState::Idle, SessionState::Busy),
            (SessionState::Ready, SessionState::Busy),
        ] {
            assert_eq!(
                turn_mark_after(previous, next, session.turn_mark.clone()),
                None
            );
        }
    }

    #[test]
    fn a_wait_that_nothing_will_end_comes_back_to_the_user() {
        let mut session = agent("a", SessionState::Idle);
        session.turn_mark = Some(reported(None));
        let group = |wait_over| {
            let facts = QueueFacts { wait_over, ..NONE };
            QueueGroup::of(&session, facts)
        };
        assert_eq!(group(None), QueueGroup::WaitingOnOthers);
        assert_eq!(group(Some(WaitOver::TimePassed)), QueueGroup::YourTurn);
        session.state = SessionState::Busy;
        let facts = QueueFacts {
            wait_over: Some(WaitOver::Quiet),
            ..NONE
        };
        assert_eq!(QueueGroup::of(&session, facts), QueueGroup::Working);
    }

    #[test]
    fn news_names_the_report_it_ends() {
        let mut report = WaitReport {
            reason: Some("review of PR 7".to_owned()),
            ..WaitReport::default()
        };
        let note = ended_report_note(&report);
        assert!(
            note.starts_with(
                "This message ended your report that you wait on others (\"review of PR 7\"). If"
            ),
            "{note}"
        );
        report.reason = Some("deploy\u{1b}[201~".to_owned());
        assert!(!ended_report_note(&report).contains('\u{1b}'));
        report.reason = None;
        let note = ended_report_note(&report);
        assert!(note.contains("that you wait on others. If"), "{note}");
    }

    #[test]
    fn news_asks_an_agent_to_repeat_only_a_question_agtk_does_not_show() {
        let record = asking(SessionState::Idle);
        let known = with_notes("News.", None, &[&record.asks[0]]);
        assert!(known.contains("- ask-50: \"Merge it?\""), "{known}");
        assert!(!known.contains("ask it again at the end"), "{known}");
        let unknown = with_notes("News.", Some(&WaitReport::default()), &[]);
        assert!(
            unknown.starts_with("News. If your last message asked the user something"),
            "{unknown}"
        );
        assert!(
            unknown.contains("\n\nThis message ended your report"),
            "{unknown}"
        );
    }

    #[test]
    fn a_question_in_the_turn_is_the_users_and_leaves_the_report() {
        let mut session = agent("a", SessionState::Busy);
        session.turn_mark = Some(reported(None));
        session.turn_mark = turn_mark_after(
            SessionState::Busy,
            SessionState::Waiting,
            session.turn_mark.take(),
        );
        session.state = SessionState::Waiting;
        assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::YourTurn);
        assert_eq!(standing_report(&session, NONE), None);
        // The user allows the tool call, and the same turn goes on to its end.
        for next in [SessionState::Busy, SessionState::Ready] {
            session.turn_mark = turn_mark_after(session.state, next, session.turn_mark.take());
            session.state = next;
        }
        assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::WaitingOnOthers);
    }

    #[test]
    fn news_on_the_pr_ends_an_agents_report() {
        let mut session = agent("a", SessionState::Idle);
        // The reviewer asked for changes before the report: it still waits.
        session.turn_mark = Some(TurnMark {
            report: Some(WaitReport {
                reason: None,
                approvals: 0,
                objections: 1,
                ..WaitReport::default()
            }),
            ..reported(Some(7))
        });
        let group = |pr: &AzurePr| QueueGroup::of(&session, with_pr(PrTurn::of(pr, false)));
        assert_eq!(group(&own_pr(&[-5])), QueueGroup::WaitingOnOthers);
        // The reviewer resets that vote: nothing to act on yet.
        let mut cleared = own_pr(&[0]);
        cleared.is_draft = true;
        assert_eq!(group(&cleared), QueueGroup::WaitingOnOthers);
        // An approval, another vote against it, or a comment is news.
        assert_eq!(group(&own_pr(&[10])), QueueGroup::YourTurn);
        assert_eq!(group(&own_pr(&[-5, -10])), QueueGroup::YourTurn);
        let mut commented = own_pr(&[-5]);
        commented.latest_review_at = 500;
        assert_eq!(group(&commented), QueueGroup::YourTurn);
        // Once closed, the PR leaves the session.
        assert_eq!(QueueGroup::of(&session, NONE), QueueGroup::YourTurn);
    }

    #[test]
    fn an_approval_after_the_votes_were_reset_is_news() {
        let mut session = agent("a", SessionState::Idle);
        let mut mark = reported(Some(7));
        mark.report.as_mut().unwrap().approvals = 1;
        assert!(!follow_pr(&mut mark, &own_pr(&[10])));
        assert!(follow_pr(&mut mark, &own_pr(&[0])));
        session.turn_mark = Some(mark);
        let group =
            |votes: &[i64]| QueueGroup::of(&session, with_pr(PrTurn::of(&own_pr(votes), false)));
        assert_eq!(group(&[0]), QueueGroup::WaitingOnOthers);
        assert_eq!(group(&[10]), QueueGroup::YourTurn);
    }

    #[test]
    fn a_report_takes_on_the_pr_agtk_finds_later() {
        let mut mark = reported(None);
        assert!(follow_pr(&mut mark, &own_pr(&[10])));
        assert_eq!(mark.pr_id, Some(7));
        // The approval came after the report, since the PR was new then.
        assert!(!mark_holds(
            &mark,
            with_pr(PrTurn::of(&own_pr(&[10]), false))
        ));
        // The user's own mark stays as it was set.
        mark.report = None;
        mark.pr_id = None;
        assert!(!follow_pr(&mut mark, &own_pr(&[])));
        assert_eq!(mark.pr_id, None);
    }

    #[test]
    fn a_finished_started_session_ends_an_agents_report() {
        let mut review = agent("review", SessionState::Ready);
        review.waiting_since = Some(500);
        let mut facts = NONE;
        facts.add_started(&review, false);
        let mut lead = agent("lead", SessionState::Idle);
        lead.turn_mark = Some(reported(None));
        assert_eq!(QueueGroup::of(&lead, facts), QueueGroup::YourTurn);
    }

    #[test]
    fn work_restarts_the_wait_and_looking_leaves_it() {
        let finished = waiting_since_after(SessionState::Busy, SessionState::Ready, None, 10);
        assert_eq!(finished, Some(10));
        let viewed = waiting_since_after(SessionState::Ready, SessionState::Idle, finished, 20);
        assert_eq!(viewed, Some(10));
        let asked = waiting_since_after(SessionState::Busy, SessionState::Waiting, None, 30);
        assert_eq!(asked, Some(30));
        assert_eq!(
            waiting_since_after(SessionState::Idle, SessionState::Busy, viewed, 40),
            None
        );
        assert_eq!(
            waiting_since_after(SessionState::Busy, SessionState::Exited, Some(7), 50),
            Some(7)
        );
        assert_eq!(
            waiting_since_after(SessionState::Reconnecting, SessionState::Idle, Some(7), 60),
            Some(7)
        );
    }

    #[test]
    fn only_an_agent_with_a_known_conversation_can_be_parked() {
        assert!(can_park(&agent("a", SessionState::Idle)));
        let mut unknown = agent("a", SessionState::Idle);
        unknown.conversation_id = None;
        assert!(!can_park(&unknown));
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        assert!(!can_park(&shell));
    }

    #[test]
    fn the_title_says_why_nothing_runs() {
        assert_eq!(row_title(&agent("a", SessionState::Idle)), "a");
        assert_eq!(row_title(&agent("a", SessionState::Exited)), "a (exited)");
        let mut parked = agent("a", SessionState::Exited);
        parked.parked_at = Some(1);
        assert_eq!(row_title(&parked), "a (parked)");
    }
}
