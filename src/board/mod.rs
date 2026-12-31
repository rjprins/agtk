//! The tasks in a ticket system, and what follows from them: which ones can
//! move now, whose move each one is, and how much other work a task holds up.
//! A board belongs to a ticket system and a project points to one. Beads keeps
//! its tasks in the project itself, so there the two are the same. Azure DevOps
//! has the work of a whole team, so there the user chooses which epics show.
//! A project without a ticket system has its agent sessions as tasks.
//! agtk only reads the ticket system.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::azure::AzurePr;

mod azure_devops;
mod beads;
pub mod github;
mod sessions;

pub use azure_devops::AzureProject;
pub use sessions::{SessionTask, Stage, of_sessions};

/// On a card, the title of the task it waits for only has to be recognised.
const NEED_TITLE_CHARS: usize = 44;

/// A pull request to open from the board, wherever it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrLink {
    pub id: u64,
    pub title: String,
    pub url: String,
    /// The user wrote it.
    pub is_own: bool,
    pub stage: PrStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrStage {
    Draft,
    InReview,
    Merged,
}

impl PrLink {
    pub fn label(&self) -> String {
        let id = self.id;
        match self.stage {
            PrStage::Draft => format!("PR {id} draft"),
            PrStage::InReview => format!("PR {id}"),
            PrStage::Merged => format!("PR {id} merged"),
        }
    }
}

impl From<&AzurePr> for PrLink {
    fn from(pull_request: &AzurePr) -> Self {
        Self {
            id: pull_request.id,
            title: pull_request.title.clone(),
            url: pull_request.url.clone(),
            is_own: pull_request.is_own_author,
            stage: if pull_request.is_merged() {
                PrStage::Merged
            } else if pull_request.is_draft {
                PrStage::Draft
            } else {
                PrStage::InReview
            },
        }
    }
}

/// A task, whatever its ticket system calls it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub description: String,
    /// What was found or done so far, such as the hand-over of a review.
    pub notes: String,
    /// The name of its column.
    pub status: String,
    /// The lowest is the most urgent.
    pub priority: u8,
    /// What else its ticket system says about it in a word or two, such as who has it.
    pub facts: Vec<String>,
    /// Every epic it belongs to, the nearest first.
    pub epics: Vec<String>,
    /// The tasks that have to be done before this one, done or not.
    pub needs: Vec<String>,
    /// A person has to do it, not an agent.
    pub is_for_person: bool,
    /// The colleague who has it.
    pub held_by: Option<String>,
    /// Put away for now, though its state does not say so.
    pub is_on_hold: bool,
    /// The pull requests for it, the closed ones too.
    pub pull_requests: Vec<u64>,
    /// When it was closed, as the ticket system writes it.
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub status: String,
    pub title: String,
    pub kind: ColumnKind,
}

/// What tasks can wait for without having a card: an epic, or a task that is not
/// on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outsider {
    pub id: String,
    pub title: String,
    pub is_open: bool,
    pub needs: Vec<String>,
}

/// What a column says about the tasks in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    /// Nobody works on it yet.
    Open,
    /// Someone works on it.
    Started,
    /// It waits for the user to look at it.
    Review,
    /// It waits for colleagues to look at it.
    PeerReview,
    /// It is built and others test it. What comes after it can start.
    Testing,
    /// Put away for later on purpose.
    Later,
    Done,
}

/// What an agent session or a pull request says about its task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It asks the user something.
    Asks(String),
    Works,
    /// The pull request needs the user, with what for.
    NeedsUser(String),
    /// It waits on others, with the reason when it gave one.
    Waits(Option<String>),
    /// It reported its work done.
    Finished,
    /// It ended its turn, was parked or has exited.
    Rests,
    /// The same, but the user keeps it going, so it asks for nothing.
    AlwaysOn,
}

/// Whose move a task is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Move {
    /// The user's, with what to do when that is known.
    Yours(String),
    /// An agent works on it.
    Working,
    /// Nothing is in its way, so an agent can start on it.
    CanStart,
    /// Nobody can do anything yet, with a line that says why.
    Waiting(String),
    Done,
}

impl Move {
    /// The order of the cards in a column.
    const fn rank(&self) -> u8 {
        match self {
            Self::Yours(_) => 0,
            Self::Working => 1,
            Self::CanStart => 2,
            Self::Waiting(_) => 3,
            Self::Done => 4,
        }
    }
}

/// A task with what follows from the others and from its sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub whose_move: Move,
    /// How many open tasks cannot be done before this one, also further on.
    pub holds_up: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Board {
    pub columns: Vec<Column>,
    pub epics: Vec<Epic>,
    tasks: HashMap<String, Task>,
    /// The tasks and epics that wait for each one, straight after it.
    waiting_for: HashMap<String, Vec<String>>,
    /// What has no card and can still stand between two tasks.
    outsiders: HashMap<String, Outsider>,
    /// How many open tasks wait for each task, also through others.
    holds_up: HashMap<String, usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Epic {
    pub id: String,
    pub title: String,
    pub done: usize,
    pub total: usize,
}

impl Board {
    /// `epics` are the ones to choose from, by ID and title, in their order.
    fn new(
        columns: Vec<Column>,
        epics: Vec<(String, String)>,
        tasks: Vec<Task>,
        outsiders: Vec<Outsider>,
    ) -> Self {
        let mut board = Self {
            columns,
            ..Self::default()
        };
        let needs = tasks.iter().map(|task| (&task.id, &task.needs));
        let outside = outsiders.iter().map(|other| (&other.id, &other.needs));
        for (id, needs) in needs.chain(outside) {
            for need in needs {
                board
                    .waiting_for
                    .entry(need.clone())
                    .or_default()
                    .push(id.clone());
            }
        }
        board.tasks = tasks
            .into_iter()
            .map(|task| (task.id.clone(), task))
            .collect();
        board.outsiders = outsiders
            .into_iter()
            .map(|other| (other.id.clone(), other))
            .collect();
        board.holds_up = board
            .tasks
            .keys()
            .map(|id| (id.clone(), board.count_after(id)))
            .collect();
        board.epics = epics
            .into_iter()
            .filter_map(|(id, title)| {
                let own = board
                    .tasks
                    .values()
                    .filter(|task| task.epics.contains(&id))
                    .collect::<Vec<_>>();
                (!own.is_empty()).then(|| Epic {
                    done: own.iter().filter(|task| !board.is_open(&task.id)).count(),
                    total: own.len(),
                    id,
                    title,
                })
            })
            .collect();
        board
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.get(id)
    }

    /// The title of a task or an epic.
    pub fn title<'a>(&'a self, id: &'a str) -> &'a str {
        self.tasks
            .get(id)
            .map(|task| task.title.as_str())
            .or_else(|| Some(self.outsiders.get(id)?.title.as_str()))
            .unwrap_or(id)
    }

    pub fn column(&self, status: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.status == status)
    }

    fn kind(&self, task: &Task) -> ColumnKind {
        self.column(&task.status)
            .map_or(ColumnKind::Open, |column| column.kind)
    }

    /// Whether what comes after it has to wait. A task that is built does not
    /// hold that up while others test it.
    fn is_open(&self, id: &str) -> bool {
        match self.tasks.get(id) {
            Some(task) => !matches!(self.kind(task), ColumnKind::Done | ColumnKind::Testing),
            // A task that is gone from the ticket system holds nothing up.
            None => self.outsiders.get(id).is_some_and(|other| other.is_open),
        }
    }

    /// The finished tasks of its epics are only built, and still have to be tested.
    pub fn has_testing(&self) -> bool {
        self.columns
            .iter()
            .any(|column| column.kind == ColumnKind::Testing)
    }

    pub fn is_in_testing(&self, task: &Task) -> bool {
        self.kind(task) == ColumnKind::Testing
    }

    /// The tasks that this pull request is for.
    pub fn tasks_of_pull_request(&self, id: u64) -> impl Iterator<Item = &str> {
        self.tasks
            .values()
            .filter(move |task| task.pull_requests.contains(&id))
            .map(|task| task.id.as_str())
    }

    /// Whether it is in the hands of others, so an agent has nothing to do on it.
    pub fn is_with_others(&self, task: &Task) -> bool {
        task.held_by.is_some()
            || matches!(
                self.kind(task),
                ColumnKind::PeerReview | ColumnKind::Testing
            )
    }

    /// The tasks this one still waits for.
    pub fn open_needs(&self, id: &str) -> Vec<&str> {
        self.tasks.get(id).map_or_else(Vec::new, |task| {
            task.needs
                .iter()
                .map(String::as_str)
                .filter(|need| self.is_open(need))
                .collect()
        })
    }

    /// The open tasks that wait for this one and nothing in between, the one
    /// that holds up the most first.
    pub fn directly_after(&self, id: &str) -> Vec<&str> {
        let mut after = self
            .waiting_for
            .get(id)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|after| self.tasks.contains_key(*after) && self.is_open(after))
            .collect::<Vec<_>>();
        after.sort_by_key(|after| std::cmp::Reverse(self.holds_up(after)));
        after
    }

    /// How many open tasks wait for this one, also through others.
    pub fn holds_up(&self, id: &str) -> usize {
        self.holds_up.get(id).copied().unwrap_or_default()
    }

    fn count_after(&self, id: &str) -> usize {
        if !self.is_open(id) {
            return 0;
        }
        let mut seen = HashSet::from([id]);
        let mut next = vec![id];
        while let Some(current) = next.pop() {
            for after in self.waiting_for.get(current).into_iter().flatten() {
                if self.is_open(after) && seen.insert(after) {
                    next.push(after);
                }
            }
        }
        seen.remove(id);
        seen.into_iter()
            .filter(|after| self.tasks.contains_key(*after))
            .count()
    }

    /// Whose move the task is. `standings` are those of the sessions that work on
    /// it and of its pull requests.
    pub fn whose_move(&self, task: &Task, standings: &[Standing]) -> Move {
        let kind = self.kind(task);
        if kind == ColumnKind::Done {
            return Move::Done;
        }
        if let Some(question) = standings.iter().find_map(|standing| match standing {
            Standing::Asks(question) => Some(question),
            _ => None,
        }) {
            return Move::Yours(question.clone());
        }
        if standings.contains(&Standing::Works) {
            return Move::Working;
        }
        if let Some(what) = standings.iter().find_map(|standing| match standing {
            Standing::NeedsUser(what) => Some(what),
            _ => None,
        }) {
            return Move::Yours(what.clone());
        }
        // Nothing holds up the test of what is built.
        if kind != ColumnKind::Testing {
            let needs = self.open_needs(&task.id);
            if let Some(first) = needs.first() {
                let title = shorten(self.title(first), NEED_TITLE_CHARS);
                return Move::Waiting(match needs.len() {
                    1 => format!("Waits for {title}"),
                    count => format!("Waits for {title} and {} more", count - 1),
                });
            }
        }
        // The one that says why tells the most.
        if let Some(reason) = standings.iter().find_map(|standing| match standing {
            Standing::Waits(reason) => reason.as_ref(),
            _ => None,
        }) {
            return Move::Waiting(format!("Waits: {reason}"));
        }
        match kind {
            ColumnKind::Testing => return Move::Waiting("Waits for testing".to_owned()),
            ColumnKind::PeerReview => return Move::Waiting("Waits for review".to_owned()),
            _ => {}
        }
        if standings.contains(&Standing::Waits(None)) {
            return Move::Waiting("Waits on others".to_owned());
        }
        if let Some(colleague) = &task.held_by {
            return Move::Waiting(format!("With {colleague}"));
        }
        if task.is_on_hold {
            return Move::Waiting("On hold".to_owned());
        }
        match kind {
            ColumnKind::Review => Move::Yours("review it".to_owned()),
            ColumnKind::Later => Move::Waiting("Put away for later".to_owned()),
            _ if task.is_for_person => Move::Yours(String::new()),
            // An agent that needs the user asks. Without that there is a result
            // to read, which can wait.
            _ if standings.contains(&Standing::Finished) => {
                Move::Waiting("Its agent is done".to_owned())
            }
            _ if standings.first() == Some(&Standing::AlwaysOn) => {
                Move::Waiting("Always on".to_owned())
            }
            _ if !standings.is_empty() => Move::Waiting("Its agent has stopped".to_owned()),
            ColumnKind::Started => Move::Yours("no agent works on it".to_owned()),
            _ => Move::CanStart,
        }
    }

    /// The cards of each column, in the order to look at them: whose move it
    /// is, then what holds up the most, then the priority.
    pub fn cards(
        &self,
        epic: Option<&str>,
        standings: &HashMap<String, Vec<Standing>>,
    ) -> Vec<(&Column, Vec<Card>)> {
        self.columns
            .iter()
            .map(|column| {
                let mut tasks = self
                    .tasks
                    .values()
                    .filter(|task| task.status == column.status)
                    .filter(|task| epic.is_none_or(|epic| task.epics.iter().any(|own| own == epic)))
                    .map(|task| {
                        let own = standings.get(&task.id).map_or(&[][..], Vec::as_slice);
                        let card = Card {
                            id: task.id.clone(),
                            title: task.title.clone(),
                            whose_move: self.whose_move(task, own),
                            holds_up: self.holds_up(&task.id),
                        };
                        (task, card)
                    })
                    .collect::<Vec<_>>();
                tasks.sort_by(|(left_task, left), (right_task, right)| {
                    left.whose_move
                        .rank()
                        .cmp(&right.whose_move.rank())
                        // Finished work has no next step, so there the newest comes first.
                        .then_with(|| right_task.closed_at.cmp(&left_task.closed_at))
                        .then_with(|| right.holds_up.cmp(&left.holds_up))
                        .then_with(|| left_task.priority.cmp(&right_task.priority))
                        .then_with(|| left.id.cmp(&right.id))
                });
                (column, tasks.into_iter().map(|(_, card)| card).collect())
            })
            .collect()
    }

    /// The task a session or directory with this name belongs to, such as
    /// "la-gcl.26 pivot" or "la-gcl.26-pivot".
    pub fn task_in_name(&self, name: &str) -> Option<&str> {
        let name = name.to_lowercase();
        name.split(|character: char| {
            !character.is_ascii_alphanumeric() && !matches!(character, '-' | '.' | '_')
        })
        .find_map(|word| {
            let mut word = word.trim_matches(['.', '-']);
            loop {
                if let Some((id, _)) = self.tasks.get_key_value(word) {
                    return Some(id.as_str());
                }
                // Only at a dash: "la-gcl.260" is no part of "la-gcl.2".
                word = word.rsplit_once('-')?.0;
            }
        })
    }
}

/// A ticket system that agtk can read, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TicketSystem {
    /// The beads store in this directory.
    Beads(PathBuf),
    /// The Azure DevOps project that has the repository.
    AzureDevOps(AzureProject),
}

/// An epic the user can choose to have on the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpicChoice {
    pub id: String,
    pub title: String,
    /// Its tasks that are not done.
    pub open: usize,
    /// Those the user has.
    pub own: usize,
}

impl TicketSystem {
    /// The one that has the tasks of the project at `root`. Cheap enough to ask
    /// each time the project list is drawn.
    pub fn of_project(root: &Path) -> Option<Self> {
        if root.join(".beads").is_dir() {
            return Some(Self::Beads(root.to_owned()));
        }
        AzureProject::of_checkout(root).map(Self::AzureDevOps)
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Beads(_) => "beads",
            Self::AzureDevOps(_) => "Azure DevOps",
        }
    }

    /// Whether it has too much for one board, so the user chooses the epics.
    pub const fn has_epic_choice(&self) -> bool {
        matches!(self, Self::AzureDevOps(_))
    }

    /// Reads the tasks: those of the `chosen` epics and the user's own when
    /// there is a choice, and all of them otherwise. This can take seconds.
    pub fn read(&self, chosen: &[String]) -> Result<Board, String> {
        match self {
            Self::Beads(root) => beads::read(root),
            Self::AzureDevOps(project) => project.read(chosen),
        }
    }

    /// The epics to choose from, with the `chosen` ones. This can take seconds.
    pub fn epic_choices(&self, chosen: &[String]) -> Result<Vec<EpicChoice>, String> {
        match self {
            Self::Beads(_) => Ok(Vec::new()),
            Self::AzureDevOps(project) => project.epic_choices(chosen),
        }
    }

    /// What tells an agent how to read one task.
    pub fn read_command(&self, id: &str) -> String {
        match self {
            Self::Beads(_) => format!("bd show {id}"),
            Self::AzureDevOps(project) => project.read_command(id),
        }
    }

    /// The page of a task or an epic in the browser.
    pub fn url(&self, id: &str) -> Option<String> {
        match self {
            Self::Beads(_) => None,
            Self::AzureDevOps(project) => Some(project.url(id)),
        }
    }
}

/// What starts comes after what is open, and what is done comes last. The sort
/// is stable, so the ticket system's own order stays within each part.
fn sort_columns(columns: &mut [Column]) {
    columns.sort_by_key(|column| match column.kind {
        ColumnKind::Open => 0,
        ColumnKind::Started | ColumnKind::Review | ColumnKind::PeerReview | ColumnKind::Testing => {
            1
        }
        ColumnKind::Later => 2,
        ColumnKind::Done => 3,
    });
}

/// Cuts `text` to at most this many characters, with a mark that it was cut.
pub fn shorten(text: &str, characters: usize) -> String {
    if text.chars().count() <= characters {
        return text.to_owned();
    }
    let mut short = text.chars().take(characters - 1).collect::<String>();
    short.truncate(short.trim_end_matches([' ', ',', ':']).len());
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUSES: &str = r#"{"built_in_statuses":[
        {"name":"open","category":"active"},{"name":"in_progress","category":"wip"},
        {"name":"blocked","category":"wip"},{"name":"deferred","category":"frozen"},
        {"name":"closed","category":"done"}],
        "custom_statuses":[{"name":"review","category":"wip"}]}"#;

    fn issue(id: &str, status: &str, needs: &[&str]) -> serde_json::Value {
        serde_json::json!({
            "id": id, "title": format!("Task {id}"), "status": status, "priority": 1,
            "issue_type": "task", "labels": ["who:ai"], "parent": "p-1",
            "dependencies": needs.iter()
                .map(|need| serde_json::json!({"depends_on_id": need, "type": "blocks"}))
                .chain([serde_json::json!({"depends_on_id": "p-1", "type": "parent-child"})])
                .collect::<Vec<_>>(),
        })
    }

    fn epic(id: &str) -> serde_json::Value {
        serde_json::json!({"id": id, "title": format!("Epic {id}"), "status": "open",
            "priority": 0, "issue_type": "epic", "labels": null, "dependencies": null})
    }

    fn board(mut issues: Vec<serde_json::Value>) -> Board {
        issues.push(epic("p-1"));
        beads::parse(&serde_json::Value::Array(issues).to_string(), STATUSES).unwrap()
    }

    fn move_of(board: &Board, id: &str, sessions: &[Standing]) -> Move {
        board.whose_move(board.task(id).unwrap(), sessions)
    }

    #[test]
    fn the_columns_are_the_ticket_systems_own_states() {
        let titles = |board: &Board| {
            board
                .columns
                .iter()
                .map(|column| column.title.clone())
                .collect::<Vec<_>>()
        };
        let plain = board(vec![issue("p-1.1", "open", &[])]);
        assert_eq!(titles(&plain), ["Open", "In progress", "Review", "Closed"]);
        let more = board(vec![
            issue("p-1.1", "deferred", &[]),
            issue("p-1.2", "blocked", &[]),
        ]);
        assert_eq!(
            titles(&more),
            [
                "Open",
                "In progress",
                "Review",
                "Blocked",
                "Deferred",
                "Closed"
            ]
        );
        // An older bd does not list its states.
        let old = beads::parse(&format!("[{}]", issue("p-1.1", "review", &[])), "").unwrap();
        assert_eq!(titles(&old), ["Open", "In progress", "Review", "Closed"]);
    }

    #[test]
    fn a_task_holds_up_everything_that_comes_after_it() {
        let board = board(vec![
            issue("p-1.1", "open", &[]),
            issue("p-1.2", "open", &["p-1.1"]),
            issue("p-1.3", "open", &["p-1.2", "p-1.1"]),
            issue("p-1.4", "closed", &["p-1.1"]),
            issue("p-1.5", "open", &["p-1.4", "gone"]),
        ]);
        assert_eq!(board.holds_up("p-1.1"), 2);
        assert_eq!(board.holds_up("p-1.2"), 1);
        assert_eq!(board.holds_up("p-1.4"), 0);
        assert_eq!(board.open_needs("p-1.3"), ["p-1.2", "p-1.1"]);
        assert_eq!(board.directly_after("p-1.1"), ["p-1.2", "p-1.3"]);
        // A finished need and one that no longer exists hold nothing up.
        assert_eq!(move_of(&board, "p-1.5", &[]), Move::CanStart);
    }

    #[test]
    fn tasks_that_need_each_other_do_not_hang_the_count() {
        let board = board(vec![
            issue("p-1.1", "open", &["p-1.2"]),
            issue("p-1.2", "open", &["p-1.1"]),
        ]);
        assert_eq!(board.holds_up("p-1.1"), 1);
    }

    #[test]
    fn an_open_epic_can_stand_between_two_tasks() {
        let mut second = epic("p-2");
        second["dependencies"] = serde_json::json!([{"depends_on_id": "p-1.1", "type": "blocks"}]);
        let board = board(vec![
            issue("p-1.1", "open", &[]),
            second,
            issue("p-1.2", "open", &["p-2"]),
        ]);
        assert_eq!(board.holds_up("p-1.1"), 1);
        assert_eq!(
            move_of(&board, "p-1.2", &[]),
            Move::Waiting("Waits for Epic p-2".to_owned())
        );
    }

    #[test]
    fn whose_move_follows_the_state_the_needs_and_the_sessions() {
        let mut own = issue("p-1.6", "open", &[]);
        own["labels"] = serde_json::json!(["who:rutger"]);
        let board = board(vec![
            issue("p-1.1", "open", &[]),
            issue("p-1.2", "review", &[]),
            issue("p-1.3", "review", &["p-1.1"]),
            issue("p-1.4", "in_progress", &[]),
            issue("p-1.5", "closed", &[]),
            own,
        ]);
        let asks = Standing::Asks("Merge it?".to_owned());
        assert_eq!(move_of(&board, "p-1.1", &[]), Move::CanStart);
        assert_eq!(move_of(&board, "p-1.1", &[Standing::Works]), Move::Working);
        assert_eq!(
            move_of(&board, "p-1.1", &[Standing::Works, asks.clone()]),
            Move::Yours("Merge it?".to_owned())
        );
        assert_eq!(
            move_of(&board, "p-1.2", &[Standing::Rests]),
            Move::Yours("review it".to_owned())
        );
        // A review that needs something else first is not the user's yet.
        assert_eq!(
            move_of(&board, "p-1.3", &[]),
            Move::Waiting("Waits for Task p-1.1".to_owned())
        );
        assert_eq!(
            move_of(&board, "p-1.4", &[Standing::Waits(Some("CI".to_owned()))]),
            Move::Waiting("Waits: CI".to_owned())
        );
        assert_eq!(
            move_of(&board, "p-1.4", &[]),
            Move::Yours("no agent works on it".to_owned())
        );
        assert_eq!(
            move_of(&board, "p-1.4", &[Standing::Rests]),
            Move::Waiting("Its agent has stopped".to_owned())
        );
        assert_eq!(
            move_of(&board, "p-1.4", &[Standing::Rests, Standing::Finished]),
            Move::Waiting("Its agent is done".to_owned())
        );
        assert_eq!(move_of(&board, "p-1.5", &[asks]), Move::Done);
        assert_eq!(move_of(&board, "p-1.6", &[]), Move::Yours(String::new()));
    }

    #[test]
    fn a_column_starts_with_what_the_user_can_move() {
        let mut own = issue("p-1.4", "open", &[]);
        own["labels"] = serde_json::json!(["who:rutger"]);
        let board = board(vec![
            issue("p-1.1", "open", &[]),
            issue("p-1.2", "open", &["p-1.3"]),
            issue("p-1.3", "open", &[]),
            own,
        ]);
        let cards = board.cards(None, &HashMap::new());
        let ids = cards[0].1.iter().map(|card| card.id.as_str());
        assert_eq!(
            ids.collect::<Vec<_>>(),
            ["p-1.4", "p-1.3", "p-1.1", "p-1.2"]
        );
        assert!(board.cards(Some("p-9"), &HashMap::new())[0].1.is_empty());
        assert_eq!(board.epics[0].total, 4);
    }

    #[test]
    fn a_long_text_is_cut_and_a_short_one_is_not() {
        assert_eq!(shorten("Short", 10), "Short");
        assert_eq!(shorten("Choose: what to build", 9), "Choose…");
        assert_eq!(shorten("groep één", 9), "groep één");
    }

    #[test]
    fn a_session_belongs_to_the_task_in_its_name() {
        let board = board(vec![
            issue("p-gcl.2", "open", &[]),
            issue("p-gcl.26", "open", &[]),
            issue("p-gcl.26.1", "open", &[]),
        ]);
        for (name, expected) in [
            ("p-gcl.26 pivot: healthy use", Some("p-gcl.26")),
            ("P-gcl.2 maximal plan", Some("p-gcl.2")),
            ("Mac for iOS builds (p-gcl.26.1)", Some("p-gcl.26.1")),
            ("p-gcl.26-pivot", Some("p-gcl.26")),
            ("p-gcl.260 other", None),
            ("p-gcl.26.9", None),
            ("CAO", None),
        ] {
            assert_eq!(board.task_in_name(name), expected, "{name}");
        }
    }
}
