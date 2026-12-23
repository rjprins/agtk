//! The tasks in a ticket system, and what follows from them: which ones can
//! move now, whose move each one is, and how much other work a task holds up.
//! A board belongs to a ticket system and a project points to one. Beads keeps
//! its tasks in the project itself, so there the two are the same. agtk only
//! reads the ticket system.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::command_runner::run_bounded;

/// The first call starts beads' database server, which takes a while.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// On a card, the title of the task it waits for only has to be recognised.
const NEED_TITLE_CHARS: usize = 44;
const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

/// A task, whatever its ticket system calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub description: String,
    /// What was found or done so far, such as the hand-over of a review.
    pub notes: String,
    /// The name of its column.
    pub status: String,
    /// Zero is the most urgent.
    pub priority: u8,
    /// Every epic it belongs to, the nearest first.
    pub epics: Vec<String>,
    /// The tasks that have to be done before this one, done or not.
    pub needs: Vec<String>,
    /// A person has to do it, not an agent.
    pub is_for_person: bool,
    /// When it was closed, as the ticket system writes it.
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub status: String,
    pub title: String,
    pub kind: ColumnKind,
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
    /// Put away for later on purpose.
    Later,
    Done,
}

/// What an agent session says about its task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// It asks the user something.
    Asks(String),
    Works,
    /// It waits on others, with the reason when it gave one.
    Waits(Option<String>),
    /// It reported its work done.
    Finished,
    /// It ended its turn, was parked or has exited.
    Rests,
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
    /// Open epics, which can stand between two tasks.
    open_epics: HashSet<String>,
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
    pub fn task(&self, id: &str) -> Option<&Task> {
        self.tasks.get(id)
    }

    /// The title of a task or an epic.
    pub fn title<'a>(&'a self, id: &'a str) -> &'a str {
        self.tasks
            .get(id)
            .map(|task| task.title.as_str())
            .or_else(|| {
                let epic = self.epics.iter().find(|epic| epic.id == id)?;
                Some(epic.title.as_str())
            })
            .unwrap_or(id)
    }

    pub fn column(&self, status: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.status == status)
    }

    fn is_done(&self, id: &str) -> bool {
        match self.tasks.get(id) {
            Some(task) => self
                .column(&task.status)
                .is_some_and(|column| column.kind == ColumnKind::Done),
            // A task that is gone from the ticket system holds nothing up.
            None => !self.open_epics.contains(id),
        }
    }

    /// The tasks this one still waits for.
    pub fn open_needs(&self, id: &str) -> Vec<&str> {
        self.tasks.get(id).map_or_else(Vec::new, |task| {
            task.needs
                .iter()
                .map(String::as_str)
                .filter(|need| !self.is_done(need))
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
            .filter(|after| self.tasks.contains_key(*after) && !self.is_done(after))
            .collect::<Vec<_>>();
        after.sort_by_key(|after| std::cmp::Reverse(self.holds_up(after)));
        after
    }

    /// How many open tasks wait for this one, also through others.
    pub fn holds_up(&self, id: &str) -> usize {
        self.holds_up.get(id).copied().unwrap_or_default()
    }

    fn count_after(&self, id: &str) -> usize {
        if self.is_done(id) {
            return 0;
        }
        let mut seen = HashSet::from([id]);
        let mut next = vec![id];
        while let Some(current) = next.pop() {
            for after in self.waiting_for.get(current).into_iter().flatten() {
                if !self.is_done(after) && seen.insert(after) {
                    next.push(after);
                }
            }
        }
        seen.remove(id);
        seen.into_iter()
            .filter(|after| self.tasks.contains_key(*after))
            .count()
    }

    /// Whose move the task is. `sessions` are the ones that work on it.
    pub fn whose_move(&self, task: &Task, sessions: &[Standing]) -> Move {
        let kind = self
            .column(&task.status)
            .map_or(ColumnKind::Open, |column| column.kind);
        if kind == ColumnKind::Done {
            return Move::Done;
        }
        if let Some(question) = sessions.iter().find_map(|standing| match standing {
            Standing::Asks(question) => Some(question),
            _ => None,
        }) {
            return Move::Yours(question.clone());
        }
        if sessions.contains(&Standing::Works) {
            return Move::Working;
        }
        let needs = self.open_needs(&task.id);
        if let Some(first) = needs.first() {
            let title = shorten(self.title(first), NEED_TITLE_CHARS);
            return Move::Waiting(match needs.len() {
                1 => format!("Waits for {title}"),
                count => format!("Waits for {title} and {} more", count - 1),
            });
        }
        if let Some(reason) = sessions.iter().find_map(|standing| match standing {
            Standing::Waits(reason) => Some(reason),
            _ => None,
        }) {
            return Move::Waiting(reason.as_ref().map_or_else(
                || "Waits on others".to_owned(),
                |reason| format!("Waits: {reason}"),
            ));
        }
        match kind {
            ColumnKind::Review => Move::Yours("review it".to_owned()),
            ColumnKind::Later => Move::Waiting("Put away for later".to_owned()),
            _ if task.is_for_person => Move::Yours(String::new()),
            _ if sessions.contains(&Standing::Finished) => {
                Move::Yours("its agent is done".to_owned())
            }
            // The agent did something, and nobody has said yet what comes next.
            _ if !sessions.is_empty() => Move::Yours("its agent has stopped".to_owned()),
            ColumnKind::Started => Move::Yours("no agent works on it".to_owned()),
            ColumnKind::Open => Move::CanStart,
            ColumnKind::Done => Move::Done,
        }
    }

    /// The cards of each column, in the order to look at them: whose move it
    /// is, then what holds up the most, then the priority.
    pub fn cards(
        &self,
        epic: Option<&str>,
        sessions: &HashMap<String, Vec<Standing>>,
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
                        let standings = sessions.get(&task.id).map_or(&[][..], Vec::as_slice);
                        let card = Card {
                            id: task.id.clone(),
                            title: task.title.clone(),
                            whose_move: self.whose_move(task, standings),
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
}

impl TicketSystem {
    /// The one that has the tasks of the project at `root`.
    pub fn of_project(root: &Path) -> Option<Self> {
        root.join(".beads")
            .is_dir()
            .then(|| Self::Beads(root.to_owned()))
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Self::Beads(_) => "beads",
        }
    }

    /// Reads all its tasks. This can take seconds.
    pub fn read(&self) -> Result<Board, String> {
        match self {
            Self::Beads(root) => read_beads(root),
        }
    }

    /// What tells an agent how to read one task.
    pub fn read_command(&self, id: &str) -> String {
        match self {
            Self::Beads(_) => format!("bd show {id}"),
        }
    }
}

fn read_beads(root: &Path) -> Result<Board, String> {
    let issues = run_beads(root, &["list", "--all", "--limit", "0", "--json"])?;
    // Older versions of bd have no such command; the tasks then name the columns.
    let statuses = run_beads(root, &["statuses", "--json"]).unwrap_or_default();
    parse_beads(&issues, &statuses)
}

fn run_beads(root: &Path, arguments: &[&str]) -> Result<String, String> {
    let program =
        std::env::var_os("AGTK_BD_BIN").map_or_else(|| PathBuf::from("bd"), PathBuf::from);
    let path = crate::session::login_shell_path().or_else(|| std::env::var_os("PATH"));
    // Resolved here, as Command looks a bare name up in agtk's own PATH.
    let program = path
        .as_ref()
        .filter(|_| program.components().count() == 1)
        .and_then(|path| {
            std::env::split_paths(path)
                .map(|directory| directory.join(&program))
                .find(|candidate| candidate.is_file())
        })
        .unwrap_or(program);
    let mut command = Command::new(program);
    command.current_dir(root).arg("--readonly").args(arguments);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    let output = run_bounded(command, READ_TIMEOUT, MAX_OUTPUT_BYTES)
        .map_err(|error| format!("Could not run bd: {error}"))?;
    if !output.status.success() {
        let reason = output.stderr.trim();
        let reason = if reason.is_empty() {
            output.stdout.trim()
        } else {
            reason
        };
        return Err(format!(
            "bd failed: {}",
            reason.lines().next().unwrap_or("no message")
        ));
    }
    Ok(output.stdout)
}

#[derive(Deserialize)]
struct BeadsIssue {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    priority: u8,
    #[serde(default)]
    issue_type: String,
    #[serde(default)]
    labels: Option<Vec<String>>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    dependencies: Option<Vec<BeadsDependency>>,
    #[serde(default)]
    closed_at: Option<String>,
}

#[derive(Deserialize)]
struct BeadsDependency {
    #[serde(default)]
    depends_on_id: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Deserialize, Default)]
struct BeadsStatuses {
    #[serde(default)]
    built_in_statuses: Vec<BeadsStatus>,
    #[serde(default)]
    custom_statuses: Vec<BeadsStatus>,
}

#[derive(Deserialize)]
struct BeadsStatus {
    name: String,
    #[serde(default)]
    category: String,
}

/// The board of what `bd list --all --json` and `bd statuses --json` print.
pub fn parse_beads(issues: &str, statuses: &str) -> Result<Board, String> {
    let issues = serde_json::from_str::<Vec<BeadsIssue>>(issues)
        .map_err(|error| format!("Could not read the tasks from bd: {error}"))?;
    let statuses = serde_json::from_str::<BeadsStatuses>(statuses).unwrap_or_default();
    let used = issues
        .iter()
        .filter(|issue| issue.issue_type != "epic")
        .map(|issue| issue.status.as_str())
        .collect::<BTreeSet<_>>();
    let columns = beads_columns(&statuses, &used);
    let done = columns
        .iter()
        .filter(|column| column.kind == ColumnKind::Done)
        .map(|column| column.status.clone())
        .collect::<HashSet<_>>();

    let parents = issues
        .iter()
        .filter_map(|issue| Some((issue.id.clone(), issue.parent.clone()?)))
        .collect::<HashMap<_, _>>();
    let epic_ids = issues
        .iter()
        .filter(|issue| issue.issue_type == "epic")
        .map(|issue| issue.id.clone())
        .collect::<HashSet<_>>();
    let mut board = Board {
        columns,
        ..Board::default()
    };
    let mut epics = Vec::new();
    for issue in issues {
        let needs = issue
            .dependencies
            .into_iter()
            .flatten()
            .filter(|dependency| {
                matches!(
                    dependency.kind.as_str(),
                    "blocks" | "conditional-blocks" | "waits-for"
                )
            })
            .map(|dependency| dependency.depends_on_id)
            .collect::<Vec<_>>();
        for need in &needs {
            board
                .waiting_for
                .entry(need.clone())
                .or_default()
                .push(issue.id.clone());
        }
        if issue.issue_type == "epic" {
            if !done.contains(&issue.status) {
                board.open_epics.insert(issue.id.clone());
            }
            epics.push((issue.priority, issue.id, issue.title));
            continue;
        }
        let is_for_person = issue
            .labels
            .into_iter()
            .flatten()
            .filter_map(|label| label.strip_prefix("who:").map(str::to_owned))
            .any(|who| !matches!(who.as_str(), "ai" | "agent" | "agents"));
        board.tasks.insert(
            issue.id.clone(),
            Task {
                epics: epics_of(&issue.id, &parents, &epic_ids),
                id: issue.id,
                title: issue.title,
                description: issue.description,
                notes: issue.notes,
                status: issue.status,
                priority: issue.priority,
                needs,
                is_for_person,
                closed_at: issue.closed_at,
            },
        );
    }
    board.holds_up = board
        .tasks
        .keys()
        .map(|id| (id.clone(), board.count_after(id)))
        .collect();
    epics.sort();
    board.epics = epics
        .into_iter()
        .filter_map(|(_, id, title)| {
            let own = board
                .tasks
                .values()
                .filter(|task| task.epics.contains(&id))
                .collect::<Vec<_>>();
            (!own.is_empty()).then(|| Epic {
                done: own
                    .iter()
                    .filter(|task| done.contains(&task.status))
                    .count(),
                total: own.len(),
                id,
                title,
            })
        })
        .collect();
    Ok(board)
}

fn epics_of(
    id: &str,
    parents: &HashMap<String, String>,
    epic_ids: &HashSet<String>,
) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut current = id;
    while let Some(parent) = parents.get(current) {
        if !seen.insert(parent) {
            break;
        }
        if epic_ids.contains(parent) {
            found.push(parent.clone());
        }
        current = parent;
    }
    found
}

/// Open, what is being worked on, the project's own states, what is put away
/// and what is closed. A state nobody uses only shows when most boards have it.
fn beads_columns(statuses: &BeadsStatuses, used: &BTreeSet<&str>) -> Vec<Column> {
    let mut columns = Vec::<Column>::new();
    let mut add = |status: &str, category: &str| {
        if columns.iter().any(|column| column.status == status) {
            return;
        }
        let kind = match (status, category) {
            ("closed", _) | (_, "done") => ColumnKind::Done,
            ("open", _) => ColumnKind::Open,
            ("review" | "in_review", _) => ColumnKind::Review,
            ("deferred" | "pinned", _) | (_, "frozen") => ColumnKind::Later,
            (_, "active") => ColumnKind::Open,
            _ => ColumnKind::Started,
        };
        columns.push(Column {
            status: status.to_owned(),
            title: column_title(status),
            kind,
        });
    };
    add("open", "active");
    add("in_progress", "wip");
    for status in &statuses.custom_statuses {
        add(&status.name, &status.category);
    }
    for status in &statuses.built_in_statuses {
        if used.contains(status.name.as_str()) {
            add(&status.name, &status.category);
        }
    }
    for status in used {
        add(status, "");
    }
    add("closed", "done");
    // Stable, so the project's own states keep the order it gave them.
    columns.sort_by_key(|column| match column.kind {
        ColumnKind::Open => 0,
        ColumnKind::Started | ColumnKind::Review => 1,
        ColumnKind::Later => 2,
        ColumnKind::Done => 3,
    });
    columns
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

fn column_title(status: &str) -> String {
    let words = status.replace(['_', '-'], " ");
    let mut characters = words.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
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
        parse_beads(&serde_json::Value::Array(issues).to_string(), STATUSES).unwrap()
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
        let old = parse_beads(&format!("[{}]", issue("p-1.1", "review", &[])), "").unwrap();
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
            Move::Waiting("Waits for p-2".to_owned())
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
            Move::Yours("its agent has stopped".to_owned())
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
