//! Tasks from beads, which keeps them in the project itself.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use super::{Board, Column, ColumnKind, Outsider, Task, sort_columns};
use crate::command_runner::run_bounded;

/// The first call starts beads' database server, which takes a while.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn read(root: &Path) -> Result<Board, String> {
    let issues = run_beads(root, &["list", "--all", "--limit", "0", "--json"])?;
    // Older versions of bd have no such command; the tasks then name the columns.
    let statuses = run_beads(root, &["statuses", "--json"]).unwrap_or_default();
    parse(&issues, &statuses)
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
pub(super) fn parse(issues: &str, statuses: &str) -> Result<Board, String> {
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
    let mut tasks = Vec::new();
    let mut epics = Vec::new();
    let mut outsiders = Vec::new();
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
        if issue.issue_type == "epic" {
            outsiders.push(Outsider {
                id: issue.id.clone(),
                title: issue.title.clone(),
                is_open: !done.contains(&issue.status),
                needs,
            });
            epics.push((issue.priority, issue.id, issue.title));
            continue;
        }
        let is_for_person = issue
            .labels
            .into_iter()
            .flatten()
            .filter_map(|label| label.strip_prefix("who:").map(str::to_owned))
            .any(|who| !matches!(who.as_str(), "ai" | "agent" | "agents"));
        tasks.push(Task {
            epics: epics_of(&issue.id, &parents, &epic_ids),
            id: issue.id,
            title: issue.title,
            description: issue.description,
            notes: issue.notes,
            status: issue.status,
            priority: issue.priority,
            facts: vec![format!("priority {}", issue.priority)],
            needs,
            is_for_person,
            closed_at: issue.closed_at,
            ..Task::default()
        });
    }
    epics.sort();
    let epics = epics.into_iter().map(|(_, id, title)| (id, title));
    Ok(Board::new(columns, epics.collect(), tasks, outsiders))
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
    sort_columns(&mut columns);
    columns
}

fn column_title(status: &str) -> String {
    let words = status.replace(['_', '-'], " ");
    let mut characters = words.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}
