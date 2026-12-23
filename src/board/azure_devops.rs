//! Tasks from Azure DevOps, which has the work of a whole team. The board gets
//! the epics the user chose, with everyone's tasks in them, and next to those
//! the tasks that are assigned to the user.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Board, Column, ColumnKind, EpicChoice, Outsider, Task, sort_columns};
use crate::azure::{AzureClient, AzureResult, parse_azure_remote, percent_encode};
use crate::text::html_to_text;

/// The most work items the API gives in one answer.
const BATCH: usize = 200;
/// A task of the user outside the chosen epics leaves the board this long after
/// it is done. A chosen epic keeps all of its tasks.
const DONE_DAYS: u32 = 14;
const OTHER_WORK: &str = "other";
/// Azure DevOps' name for the link to a task that has to be done first.
const PREDECESSOR: &str = "System.LinkTypes.Dependency-Reverse";
const REQUIREMENTS: &str = "Microsoft.RequirementCategory";
const BUGS: &str = "Microsoft.BugCategory";
const EPICS: &str = "Microsoft.EpicCategory";

/// A project in Azure DevOps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureProject {
    org_url: String,
    name: String,
}

impl AzureProject {
    /// The one that has the repository checked out at `root`. This reads git's
    /// config file itself, because the project list asks it each time it is drawn.
    pub(super) fn of_checkout(root: &Path) -> Option<Self> {
        type Known = HashMap<PathBuf, (SystemTime, Option<AzureProject>)>;
        static KNOWN: Mutex<Option<Known>> = Mutex::new(None);
        let config = root.join(".git/config");
        let changed_at = config.metadata().and_then(|data| data.modified()).ok()?;
        let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        let known = known.get_or_insert_default();
        if let Some((at, project)) = known.get(&config)
            && *at == changed_at
        {
            return project.clone();
        }
        let project = std::fs::read_to_string(&config)
            .ok()
            .and_then(|config| parse_azure_remote(origin_url(&config)?))
            .map(|reference| Self {
                org_url: reference.org_url,
                name: reference.project,
            });
        known.insert(config, (changed_at, project.clone()));
        project
    }

    pub(super) fn read_command(&self, id: &str) -> String {
        format!(
            "az boards work-item show --id {id} --org {} -o json",
            self.org_url
        )
    }

    pub(super) fn url(&self, id: &str) -> String {
        format!("{}/_workitems/edit/{id}", self.base())
    }

    fn base(&self) -> String {
        format!("{}/{}", self.org_url, percent_encode(&self.name))
    }

    pub(super) fn read(&self, chosen: &[String]) -> Result<Board, String> {
        self.try_read(chosen).map_err(|error| said(&*error))
    }

    fn try_read(&self, chosen: &[String]) -> AzureResult<Board> {
        let client = AzureClient::from_environment();
        let process = self.process(&client)?;
        // Only numbers, as they become part of a query.
        let chosen = chosen
            .iter()
            .filter_map(|id| id.parse().ok())
            .collect::<Vec<u64>>();
        let (links, own) = thread::scope(|scope| {
            let own = scope.spawn(|| self.own(&client, &process));
            let links = if chosen.is_empty() {
                Ok(Links::default())
            } else {
                self.links(
                    &client,
                    &format!(
                        "[Source].[System.Id] IN ({}) AND [Target].[System.State] NOT IN ({})",
                        list(chosen.iter().map(u64::to_string)),
                        quoted(&process.states("Removed")),
                    ),
                    "Recursive",
                )
            };
            (links, joined(own))
        });
        let (links, own) = (links?, own?);
        let ids = links.items.union(&own).copied().collect::<Vec<_>>();
        let items = self.items(&client, &ids, &json!({ "$expand": "Relations" }))?;
        // What the tasks wait for and belong to can be outside the chosen epics.
        let known = items.iter().map(|item| item.id).collect::<HashSet<_>>();
        let missing = items
            .iter()
            .flat_map(|item| item.needs().into_iter().chain(item.fields.parent))
            .filter(|id| !known.contains(id))
            .collect::<HashSet<_>>();
        let missing = missing.into_iter().collect::<Vec<_>>();
        let others = self.items(
            &client,
            &missing,
            &json!({ "fields": ["System.Title", "System.State", "System.WorkItemType"] }),
        )?;
        Ok(self.board(&process, &chosen, &links, &own, items, &others))
    }

    pub(super) fn epic_choices(&self, chosen: &[String]) -> Result<Vec<EpicChoice>, String> {
        self.try_epic_choices(chosen).map_err(|error| said(&*error))
    }

    fn try_epic_choices(&self, chosen: &[String]) -> AzureResult<Vec<EpicChoice>> {
        let client = AzureClient::from_environment();
        let process = self.process(&client)?;
        let (links, own) = thread::scope(|scope| {
            let own = scope.spawn(|| self.own(&client, &process));
            let finished = [process.states("Completed"), process.states("Removed")].concat();
            // The epics can be in another project, such as a portfolio.
            let links = self.links(
                &client,
                &format!(
                    "[Source].[System.WorkItemType] IN GROUP '{EPICS}' \
                     AND [Target].[System.TeamProject] = {} \
                     AND ([Target].[System.WorkItemType] IN GROUP '{REQUIREMENTS}' \
                     OR [Target].[System.WorkItemType] IN GROUP '{BUGS}') \
                     AND [Target].[System.State] NOT IN ({})",
                    quoted(std::slice::from_ref(&self.name)),
                    quoted(&finished),
                ),
                "Recursive, ReturnMatchingChildren",
            );
            (links, joined(own))
        });
        let (links, own) = (links?, own?);
        let mut ids = links.items.iter().copied().collect::<HashSet<_>>();
        // One without open tasks has to be here too, or it cannot be taken off.
        ids.extend(chosen.iter().filter_map(|id| id.parse::<u64>().ok()));
        let ids = ids.into_iter().collect::<Vec<_>>();
        let items = self.items(
            &client,
            &ids,
            &json!({ "fields": ["System.Title", "System.State", "System.WorkItemType"] }),
        )?;
        Ok(epic_choices(&process, chosen, &links, &own, &items))
    }

    /// How the project works: its kinds of work items and their states. This
    /// hardly ever changes, so it is read once.
    fn process(&self, client: &AzureClient) -> AzureResult<Arc<Process>> {
        static KNOWN: Mutex<Vec<(AzureProject, Arc<Process>)>> = Mutex::new(Vec::new());
        let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, process)) = known().iter().find(|(project, _)| project == self) {
            return Ok(process.clone());
        }
        let url = |what: &str| format!("{}/_apis/wit/{what}?api-version=7.1", self.base());
        let (types, categories) = thread::scope(|scope| {
            let types = scope.spawn(|| client.rest(&url("workitemtypes"), None));
            let categories = client.rest(&url("workitemtypecategories"), None);
            (joined(types), categories)
        });
        let process = Arc::new(Process::parse(types?, categories?)?);
        known().push((self.clone(), process.clone()));
        Ok(process)
    }

    /// The tasks assigned to the user: the open ones and those just done.
    fn own(&self, client: &AzureClient, process: &Process) -> AzureResult<HashSet<u64>> {
        #[derive(Deserialize)]
        struct Found {
            #[serde(rename = "workItems")]
            items: Vec<Reference>,
        }
        let query = format!(
            "SELECT [System.Id] FROM WorkItems WHERE [System.TeamProject] = {} \
             AND ([System.WorkItemType] IN GROUP '{REQUIREMENTS}' \
             OR [System.WorkItemType] IN GROUP '{BUGS}') \
             AND [System.AssignedTo] = @me AND [System.State] NOT IN ({}) \
             AND ([System.State] NOT IN ({}) \
             OR [Microsoft.VSTS.Common.ClosedDate] >= @today - {DONE_DAYS})",
            quoted(std::slice::from_ref(&self.name)),
            quoted(&process.states("Removed")),
            quoted(&process.states("Completed")),
        );
        let found = serde_json::from_value::<Found>(self.query(client, &query)?)?;
        Ok(found.items.into_iter().map(|item| item.id).collect())
    }

    /// The parents and children that a query over links finds.
    fn links(&self, client: &AzureClient, condition: &str, mode: &str) -> AzureResult<Links> {
        let query = format!(
            "SELECT [System.Id] FROM WorkItemLinks WHERE {condition} \
             AND [System.Links.LinkType] = 'System.LinkTypes.Hierarchy-Forward' MODE ({mode})"
        );
        Links::parse(self.query(client, &query)?)
    }

    fn query(&self, client: &AzureClient, query: &str) -> AzureResult<Value> {
        client.rest(
            &format!("{}/_apis/wit/wiql?api-version=7.1", self.base()),
            Some(&json!({ "query": query })),
        )
    }

    /// The work items with these IDs. `what` says what to read of each.
    fn items(&self, client: &AzureClient, ids: &[u64], what: &Value) -> AzureResult<Vec<WorkItem>> {
        #[derive(Deserialize)]
        struct Found {
            // Null for one that is gone or that the user may not see.
            value: Vec<Option<WorkItem>>,
        }
        // Not the project's address, as an epic can be in another project.
        let url = format!("{}/_apis/wit/workitemsbatch?api-version=7.1", self.org_url);
        let answers = thread::scope(|scope| {
            ids.chunks(BATCH)
                .map(|ids| {
                    let mut body = what.clone();
                    body["ids"] = json!(ids);
                    body["errorPolicy"] = json!("Omit");
                    let url = &url;
                    scope.spawn(move || client.rest(url, Some(&body)))
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(joined)
                .collect::<Vec<_>>()
        });
        let mut items = Vec::new();
        for answer in answers {
            let found = serde_json::from_value::<Found>(answer?)?;
            items.extend(found.value.into_iter().flatten());
        }
        Ok(items)
    }

    fn board(
        &self,
        process: &Process,
        chosen: &[u64],
        links: &Links,
        own: &HashSet<u64>,
        items: Vec<WorkItem>,
        others: &[WorkItem],
    ) -> Board {
        let titles = items
            .iter()
            .chain(others)
            .map(|item| (item.id, item.fields.title.clone()))
            .collect::<HashMap<_, _>>();
        let mut epics = chosen
            .iter()
            .filter_map(|id| Some((id.to_string(), titles.get(id)?.clone())))
            .collect::<Vec<_>>();
        if !epics.is_empty() {
            epics.push((OTHER_WORK.to_owned(), "Other work".to_owned()));
        }
        let mut outsiders = others
            .iter()
            .map(|item| item.outsider(process))
            .collect::<Vec<_>>();
        let mut tasks = Vec::new();
        for item in items {
            let is_task = process.tasks.contains(&item.fields.kind)
                && item.fields.project.eq_ignore_ascii_case(&self.name);
            if !is_task {
                outsiders.push(item.outsider(process));
                continue;
            }
            let epic = links
                .ancestors(item.id)
                .find(|ancestor| chosen.contains(ancestor))
                .map_or_else(|| OTHER_WORK.to_owned(), |epic| epic.to_string());
            let parent = item.fields.parent.and_then(|parent| titles.get(&parent));
            tasks.push(item.task(process, epic, parent, own));
        }
        let used = tasks
            .iter()
            .map(|task| task.status.as_str())
            .collect::<HashSet<_>>();
        Board::new(process.columns(&used), epics, tasks, outsiders)
    }
}

/// The kinds of work items in a project and their states.
#[derive(Debug, Default)]
struct Process {
    /// The kinds that are a task on the board.
    tasks: HashSet<String>,
    epics: HashSet<String>,
    /// The states of the tasks in their order, those of the main kind first.
    states: Vec<State>,
}

#[derive(Debug, Clone, Deserialize)]
struct State {
    name: String,
    /// What Azure DevOps counts it as, such as Proposed or Completed.
    category: String,
    /// Only another kind of task has it, such as a bug.
    #[serde(skip)]
    is_extra: bool,
}

impl Process {
    fn parse(types: Value, categories: Value) -> AzureResult<Self> {
        #[derive(Deserialize)]
        struct Listed<T> {
            value: Vec<T>,
        }
        #[derive(Deserialize)]
        struct Category {
            #[serde(rename = "referenceName")]
            id: String,
            #[serde(rename = "workItemTypes")]
            types: Vec<Named>,
        }
        #[derive(Deserialize)]
        struct Named {
            name: String,
        }
        #[derive(Deserialize)]
        struct Kind {
            name: String,
            #[serde(default)]
            states: Vec<State>,
        }
        let types = serde_json::from_value::<Listed<Kind>>(types)?.value;
        let categories = serde_json::from_value::<Listed<Category>>(categories)?.value;
        let names = |id: &str| {
            categories
                .iter()
                .filter(|category| category.id == id)
                .flat_map(|category| &category.types)
                .map(|named| named.name.clone())
                .collect::<Vec<_>>()
        };
        let tasks = [names(REQUIREMENTS), names(BUGS)].concat();
        let mut states = Vec::<State>::new();
        for (index, task) in tasks.iter().enumerate() {
            let kinds = types.iter().filter(|kind| kind.name == *task);
            for state in kinds.flat_map(|kind| &kind.states) {
                if states.iter().all(|known| known.name != state.name) {
                    states.push(State {
                        is_extra: index > 0,
                        ..state.clone()
                    });
                }
            }
        }
        if states.is_empty() {
            return Err("Azure DevOps gave no states for this project's tasks".into());
        }
        Ok(Self {
            tasks: tasks.into_iter().collect(),
            epics: names(EPICS).into_iter().collect(),
            states,
        })
    }

    /// The states of tasks in this category.
    fn states(&self, category: &str) -> Vec<String> {
        self.states
            .iter()
            .filter(|state| state.category == category)
            .map(|state| state.name.clone())
            .collect()
    }

    /// The states of the main kind of task, and those of others that are in use.
    fn columns(&self, used: &HashSet<&str>) -> Vec<Column> {
        let mut columns = self
            .states
            .iter()
            .filter(|state| state.category != "Removed")
            .filter(|state| !state.is_extra || used.contains(state.name.as_str()))
            .map(|state| Column {
                status: state.name.clone(),
                title: state.name.clone(),
                kind: self.kind(&state.name),
            })
            .collect::<Vec<_>>();
        sort_columns(&mut columns);
        columns
    }

    /// Azure DevOps has one category for all work that has started, so there the
    /// name has to tell a review and a test apart.
    fn kind(&self, state: &str) -> ColumnKind {
        let category = self
            .states
            .iter()
            .find(|known| known.name == state)
            .map(|known| known.category.as_str());
        let name = state.to_lowercase();
        match category {
            Some("Proposed") => ColumnKind::Open,
            Some("Completed" | "Removed") => ColumnKind::Done,
            Some("Resolved") => ColumnKind::Testing,
            Some(_) if name.contains("review") => ColumnKind::PeerReview,
            Some(_) if name.contains("test") => ColumnKind::Testing,
            Some(_) => ColumnKind::Started,
            // An epic, or a task of another project, with states of its own.
            None if matches!(
                name.as_str(),
                "done" | "closed" | "removed" | "completed" | "cancelled" | "inactive"
            ) =>
            {
                ColumnKind::Done
            }
            None => ColumnKind::Open,
        }
    }
}

/// Which work item is the parent of which.
#[derive(Debug, Default)]
struct Links {
    items: HashSet<u64>,
    parents: HashMap<u64, u64>,
}

#[derive(Deserialize)]
struct Reference {
    id: u64,
}

impl Links {
    fn parse(answer: Value) -> AzureResult<Self> {
        #[derive(Deserialize)]
        struct Found {
            #[serde(rename = "workItemRelations")]
            links: Vec<Link>,
        }
        #[derive(Deserialize)]
        struct Link {
            source: Option<Reference>,
            target: Option<Reference>,
        }
        let mut links = Self::default();
        for link in serde_json::from_value::<Found>(answer)?.links {
            let Some(target) = link.target else { continue };
            links.items.insert(target.id);
            if let Some(source) = link.source {
                links.parents.insert(target.id, source.id);
            }
        }
        Ok(links)
    }

    /// The parent, its parent and so on, after the item itself.
    fn ancestors(&self, id: u64) -> impl Iterator<Item = u64> {
        // No deeper than there are links, so a loop in them ends.
        std::iter::successors(Some(id), |id| self.parents.get(id).copied())
            .take(self.parents.len() + 1)
    }
}

#[derive(Debug, Deserialize)]
struct WorkItem {
    id: u64,
    fields: Fields,
    #[serde(default)]
    relations: Option<Vec<Relation>>,
    /// How each long text is written: html or markdown.
    #[serde(default, rename = "multilineFieldsFormat")]
    formats: HashMap<String, String>,
}

const DESCRIPTION: &str = "System.Description";
const ACCEPTANCE: &str = "Microsoft.VSTS.Common.AcceptanceCriteria";

#[derive(Debug, Default, Deserialize)]
struct Fields {
    #[serde(default, rename = "System.Title")]
    title: String,
    #[serde(default, rename = "System.State")]
    state: String,
    #[serde(default, rename = "System.WorkItemType")]
    kind: String,
    #[serde(default, rename = "System.TeamProject")]
    project: String,
    #[serde(default, rename = "System.Parent")]
    parent: Option<u64>,
    #[serde(default, rename = "System.Tags")]
    tags: String,
    #[serde(default, rename = "System.AssignedTo")]
    assigned_to: Option<Person>,
    #[serde(default, rename = "System.Description")]
    description: String,
    #[serde(default, rename = "Microsoft.VSTS.Common.AcceptanceCriteria")]
    acceptance: String,
    #[serde(default, rename = "Microsoft.VSTS.Common.Priority")]
    priority: Option<u8>,
    #[serde(default, rename = "Microsoft.VSTS.Common.ClosedDate")]
    closed_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Person {
    #[serde(default, rename = "displayName")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct Relation {
    #[serde(default)]
    rel: String,
    #[serde(default)]
    url: String,
}

impl WorkItem {
    /// The work items that have to be done before this one.
    fn needs(&self) -> Vec<u64> {
        self.relations
            .iter()
            .flatten()
            .filter(|relation| relation.rel == PREDECESSOR)
            .filter_map(|relation| relation.url.rsplit('/').next()?.parse().ok())
            .collect()
    }

    fn need_ids(&self) -> Vec<String> {
        self.needs().iter().map(u64::to_string).collect()
    }

    /// The pull requests linked to it, such as
    /// `vstfs:///Git/PullRequestId/project%2Frepository%2F42`.
    fn pull_requests(&self) -> Vec<u64> {
        self.relations
            .iter()
            .flatten()
            .filter(|relation| relation.url.starts_with("vstfs:///Git/PullRequestId/"))
            .filter_map(|relation| {
                let url = relation.url.to_lowercase();
                url.rsplit("%2f").next()?.parse().ok()
            })
            .collect()
    }

    fn outsider(&self, process: &Process) -> Outsider {
        Outsider {
            id: self.id.to_string(),
            title: self.fields.title.clone(),
            is_open: !matches!(
                process.kind(&self.fields.state),
                ColumnKind::Done | ColumnKind::Testing
            ),
            needs: self.need_ids(),
        }
    }

    fn task(
        self,
        process: &Process,
        epic: String,
        parent: Option<&String>,
        own: &HashSet<u64>,
    ) -> Task {
        let is_own = own.contains(&self.id);
        let assignee = self.fields.assigned_to.as_ref().map(|who| &who.name);
        let mut facts = vec![match assignee {
            _ if is_own => "yours".to_owned(),
            Some(name) => name.clone(),
            None => "not assigned".to_owned(),
        }];
        facts.extend(parent.cloned());
        let is_on_hold = self.fields.tags.split(';').any(|tag| {
            let tag = tag.trim().to_lowercase().replace('-', " ");
            matches!(tag.as_str(), "on hold" | "blocked")
        });
        let is_done = process.kind(&self.fields.state) == ColumnKind::Done;
        let mut description = self.text(DESCRIPTION, &self.fields.description);
        let acceptance = self.text(ACCEPTANCE, &self.fields.acceptance);
        if !acceptance.is_empty() {
            description.push_str("\n\nAcceptance criteria\n");
            description.push_str(&acceptance);
        }
        Task {
            needs: self.need_ids(),
            pull_requests: self.pull_requests(),
            held_by: assignee.filter(|_| !is_own).cloned(),
            id: self.id.to_string(),
            title: self.fields.title,
            description,
            status: self.fields.state,
            priority: self.fields.priority.unwrap_or(u8::MAX),
            facts,
            epics: vec![epic],
            is_on_hold,
            // One that was opened again keeps no place among the finished ones.
            closed_at: self.fields.closed_at.filter(|_| is_done),
            ..Task::default()
        }
    }

    fn text(&self, field: &str, value: &str) -> String {
        if self.formats.get(field).is_some_and(|how| how == "markdown") {
            value.trim().to_owned()
        } else {
            html_to_text(value)
        }
    }
}

/// The epics with open tasks, those where the user has the most first.
fn epic_choices(
    process: &Process,
    chosen: &[String],
    links: &Links,
    own: &HashSet<u64>,
    items: &[WorkItem],
) -> Vec<EpicChoice> {
    let mut counts = HashMap::<u64, (usize, usize)>::new();
    for item in items {
        // A finished one is only here because it is chosen, or above an open one.
        let is_open_task = process.tasks.contains(&item.fields.kind)
            && process.kind(&item.fields.state) != ColumnKind::Done;
        if !is_open_task {
            continue;
        }
        for ancestor in links.ancestors(item.id).collect::<HashSet<_>>() {
            let (open, mine) = counts.entry(ancestor).or_default();
            *open += 1;
            *mine += usize::from(own.contains(&item.id));
        }
    }
    let mut choices = items
        .iter()
        .filter_map(|item| {
            let id = item.id.to_string();
            let is_chosen = chosen.contains(&id);
            let is_epic = process.epics.contains(&item.fields.kind);
            let (open, own) = counts.get(&item.id).copied().unwrap_or_default();
            (is_chosen || (is_epic && open > 0)).then(|| EpicChoice {
                id,
                title: item.fields.title.clone(),
                open,
                own,
            })
        })
        .collect::<Vec<_>>();
    choices.sort_by(|left, right| {
        (right.own, right.open)
            .cmp(&(left.own, left.open))
            .then_with(|| left.title.cmp(&right.title))
    });
    choices
}

/// The address of the remote `origin` in a git config file.
fn origin_url(config: &str) -> Option<&str> {
    let mut is_origin = false;
    config.lines().map(str::trim).find_map(|line| {
        if line.starts_with('[') {
            is_origin = line == r#"[remote "origin"]"#;
            return None;
        }
        let (key, value) = line.split_once('=')?;
        (is_origin && key.trim().eq_ignore_ascii_case("url"))
            .then(|| value.trim().trim_matches('"'))
    })
}

fn joined<T>(handle: thread::ScopedJoinHandle<'_, AzureResult<T>>) -> AzureResult<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err("reading Azure DevOps stopped".into()))
}

/// What went wrong, without the lines az adds about how to use it.
fn said(error: &dyn std::error::Error) -> String {
    let text = error.to_string();
    let line = text.lines().next().unwrap_or_default();
    format!("Azure DevOps: {line}")
}

fn list(values: impl Iterator<Item = String>) -> String {
    values.collect::<Vec<_>>().join(", ")
}

/// Texts as a query takes them. An empty list would be an error there.
fn quoted(texts: &[String]) -> String {
    if texts.is_empty() {
        return "''".to_owned();
    }
    list(
        texts
            .iter()
            .map(|text| format!("'{}'", text.replace('\'', "''"))),
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Move, Standing};
    use super::*;

    fn project() -> AzureProject {
        AzureProject {
            org_url: "https://dev.azure.com/acme".to_owned(),
            name: "Web Shop".to_owned(),
        }
    }

    fn process() -> Process {
        let state = |name: &str, category: &str| json!({"name": name, "category": category});
        let types = json!({"value": [
            {"name": "Bug", "states": [
                state("New", "Proposed"), state("Committed", "InProgress"),
                state("Done", "Completed"), state("Removed", "Removed")]},
            {"name": "Product Backlog Item", "states": [
                state("New", "Proposed"), state("Approved", "Proposed"),
                state("In Progress", "InProgress"), state("In review", "InProgress"),
                state("Ready for testing", "InProgress"), state("Done", "Completed"),
                state("Removed", "Removed")]},
            {"name": "Epic", "states": [state("New", "Proposed")]},
        ]});
        let category =
            |id: &str, name: &str| json!({"referenceName": id, "workItemTypes": [{"name": name}]});
        let categories = json!({"value": [
            category(BUGS, "Bug"),
            category(EPICS, "Epic"),
            category(REQUIREMENTS, "Product Backlog Item"),
        ]});
        Process::parse(types, categories).unwrap()
    }

    /// A work item as the API gives it; `more` adds fields to it.
    fn item(id: u64, state: &str, needs: &[u64], more: Value) -> WorkItem {
        let mut fields = json!({
            "System.Title": format!("Ticket {id}"),
            "System.State": state,
            "System.WorkItemType": "Product Backlog Item",
            "System.TeamProject": "Web Shop",
        });
        for (name, value) in more.as_object().unwrap() {
            fields[name] = value.clone();
        }
        let relations = needs
            .iter()
            .map(|need| {
                json!({"rel": PREDECESSOR,
                    "url": format!("https://dev.azure.com/acme/1/_apis/wit/workItems/{need}")})
            })
            .collect::<Vec<_>>();
        serde_json::from_value(json!({"id": id, "fields": fields, "relations": relations})).unwrap()
    }

    fn links(pairs: &[(u64, u64)]) -> Links {
        let links = pairs
            .iter()
            .map(|(parent, child)| json!({"source": {"id": parent}, "target": {"id": child}}))
            .chain([json!({"source": null, "target": {"id": 1}})])
            .collect::<Vec<_>>();
        Links::parse(json!({ "workItemRelations": links })).unwrap()
    }

    fn epic(id: u64) -> WorkItem {
        item(id, "New", &[], json!({"System.WorkItemType": "Epic"}))
    }

    fn board(items: Vec<WorkItem>, others: &[WorkItem]) -> Board {
        let own = HashSet::from([10, 30]);
        let links = links(&[(1, 2), (2, 10), (2, 11), (2, 12), (2, 13)]);
        project().board(&process(), &[1], &links, &own, items, others)
    }

    fn move_of(board: &Board, id: &str, standings: &[Standing]) -> Move {
        board.whose_move(board.task(id).unwrap(), standings)
    }

    #[test]
    fn the_columns_are_the_states_of_the_main_kind_of_ticket() {
        let titles = |used: &[&str]| {
            process()
                .columns(&used.iter().copied().collect())
                .into_iter()
                .map(|column| (column.title, column.kind))
                .collect::<Vec<_>>()
        };
        let mut expected = vec![
            ("New".to_owned(), ColumnKind::Open),
            ("Approved".to_owned(), ColumnKind::Open),
            ("In Progress".to_owned(), ColumnKind::Started),
            ("In review".to_owned(), ColumnKind::PeerReview),
            ("Ready for testing".to_owned(), ColumnKind::Testing),
            ("Done".to_owned(), ColumnKind::Done),
        ];
        assert_eq!(titles(&["New"]), expected);
        // Only a bug has this state, so it shows once a bug is in it.
        expected.insert(5, ("Committed".to_owned(), ColumnKind::Started));
        assert_eq!(titles(&["Committed"]), expected);
    }

    #[test]
    fn a_chosen_epic_has_all_its_tickets_and_the_rest_is_other_work() {
        let board = board(
            vec![
                epic(1),
                item(2, "New", &[], json!({"System.WorkItemType": "Feature"})),
                item(10, "Ready for testing", &[], json!({})),
                item(11, "New", &[], json!({"System.Parent": 2})),
                item(12, "New", &[], json!({"System.TeamProject": "Elsewhere"})),
                item(30, "New", &[], json!({})),
            ],
            &[],
        );
        let epics = board
            .epics
            .iter()
            .map(|epic| (epic.title.as_str(), epic.done, epic.total))
            .collect::<Vec<_>>();
        // What waits for its test counts as built.
        assert_eq!(epics, [("Ticket 1", 1, 2), ("Other work", 0, 1)]);
        assert!(board.has_testing());
        assert_eq!(
            board.task("11").unwrap().facts,
            ["not assigned", "Ticket 2"]
        );
        assert!(board.task("12").is_none());
    }

    #[test]
    fn a_ticket_waits_for_open_ones_also_outside_the_board() {
        let board = board(
            vec![
                item(10, "Ready for testing", &[], json!({})),
                item(11, "New", &[10], json!({})),
                item(12, "New", &[11, 90], json!({})),
                item(13, "New", &[91], json!({})),
            ],
            &[
                item(90, "Ready for testing", &[], json!({})),
                item(91, "Approved", &[], json!({})),
            ],
        );
        // What is built holds nothing up while others test it.
        assert_eq!(move_of(&board, "11", &[]), Move::CanStart);
        assert_eq!(board.holds_up("10"), 0);
        assert_eq!(board.holds_up("11"), 1);
        assert_eq!(
            move_of(&board, "12", &[]),
            Move::Waiting("Waits for Ticket 11".to_owned())
        );
        assert_eq!(
            move_of(&board, "13", &[]),
            Move::Waiting("Waits for Ticket 91".to_owned())
        );
    }

    #[test]
    fn a_ticket_with_colleagues_is_not_the_users_move() {
        let held = json!({"System.AssignedTo": {"displayName": "Anna"}});
        let waits = |why: &str| Move::Waiting(why.to_owned());
        let board = board(
            vec![
                item(10, "Ready for testing", &[11], held.clone()),
                item(11, "In review", &[], json!({})),
                item(12, "In Progress", &[], held.clone()),
                item(13, "Approved", &[], json!({"System.Tags": "shop; On-Hold"})),
                item(30, "In Progress", &[], held),
            ],
            &[],
        );
        assert_eq!(
            move_of(&board, "10", &[Standing::Rests]),
            waits("Waits for testing")
        );
        assert_eq!(
            move_of(
                &board,
                "10",
                &[Standing::Waits(Some("DEV check".to_owned()))]
            ),
            waits("Waits: DEV check")
        );
        assert_eq!(move_of(&board, "11", &[]), waits("Waits for review"));
        let approved = Standing::NeedsUser("PR 7 is approved".to_owned());
        assert_eq!(
            move_of(&board, "11", &[Standing::Waits(None), approved.clone()]),
            Move::Yours("PR 7 is approved".to_owned())
        );
        // The agent is on it already.
        assert_eq!(
            move_of(&board, "11", &[Standing::Works, approved]),
            Move::Working
        );
        assert_eq!(move_of(&board, "12", &[]), waits("With Anna"));
        assert_eq!(move_of(&board, "13", &[]), waits("On hold"));
        // The user's own, so no colleague has it.
        assert_eq!(
            move_of(&board, "30", &[]),
            Move::Yours("no agent works on it".to_owned())
        );
    }

    #[test]
    fn a_ticket_has_its_text_and_its_pull_requests() {
        let mut ticket = item(
            10,
            "Done",
            &[],
            json!({"System.Description": "<h3>Why</h3><p>So&nbsp;it <b>works</b></p>",
                "Microsoft.VSTS.Common.AcceptanceCriteria": "# Works",
                "Microsoft.VSTS.Common.ClosedDate": "2026-12-01T10:00:00Z"}),
        );
        ticket
            .formats
            .insert(ACCEPTANCE.to_owned(), "markdown".to_owned());
        for (rel, url) in [
            ("ArtifactLink", "vstfs:///Git/PullRequestId/a%2Fb%2f42"),
            ("ArtifactLink", "vstfs:///Git/Commit/a%2Fb%2f43"),
        ] {
            ticket.relations.get_or_insert_default().push(Relation {
                rel: rel.to_owned(),
                url: url.to_owned(),
            });
        }
        let board = board(vec![ticket], &[]);
        let task = board.task("10").unwrap();
        assert_eq!(
            task.description,
            "Why\nSo it works\n\nAcceptance criteria\n# Works"
        );
        assert_eq!(task.pull_requests, [42]);
        assert_eq!(board.tasks_of_pull_request(42).collect::<Vec<_>>(), ["10"]);
        assert!(task.closed_at.is_some());
    }

    #[test]
    fn a_session_belongs_to_the_ticket_in_its_name_or_worktree() {
        let board = board(vec![item(48210, "New", &[], json!({}))], &[]);
        for (name, expected) in [
            ("48210 send the orders", Some("48210")),
            ("48210-send-the-orders", Some("48210")),
            ("Send the orders (#48210)", Some("48210")),
            ("482101 other", None),
            ("review: PR #11478", None),
        ] {
            assert_eq!(board.task_in_name(name), expected, "{name}");
        }
    }

    #[test]
    fn the_epics_to_choose_from_have_open_tickets_or_are_chosen() {
        let items = [
            epic(1),
            epic(3),
            epic(4),
            epic(5),
            item(10, "New", &[], json!({})),
            item(11, "In review", &[], json!({})),
            item(12, "Done", &[], json!({})),
        ];
        let links = links(&[(1, 10), (3, 11), (3, 2), (2, 13), (4, 12)]);
        let choices = epic_choices(
            &process(),
            &["5".to_owned()],
            &links,
            &HashSet::from([11]),
            &items,
        );
        let choices = choices
            .iter()
            .map(|choice| (choice.id.as_str(), choice.open, choice.own))
            .collect::<Vec<_>>();
        assert_eq!(choices, [("3", 1, 1), ("1", 1, 0), ("5", 0, 0)]);
    }

    #[test]
    fn a_checkout_of_an_azure_repository_has_its_projects_tickets() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(AzureProject::of_checkout(directory.path()), None);
        std::fs::create_dir(directory.path().join(".git")).unwrap();
        std::fs::write(
            directory.path().join(".git/config"),
            "[remote \"fork\"]\n\turl = git@github.com:acme/shop.git\n[remote \"origin\"]\n\
             \turl = git@ssh.dev.azure.com:v3/acme/Web%20Shop/shop\n[branch \"main\"]\n\tremote = origin\n",
        )
        .unwrap();
        let found = AzureProject::of_checkout(directory.path()).unwrap();
        assert_eq!(found, project());
        assert_eq!(
            found.url("12"),
            "https://dev.azure.com/acme/Web%20Shop/_workitems/edit/12"
        );
    }

    #[test]
    fn a_quote_in_a_name_stays_inside_the_query() {
        let names = ["Anna's".to_owned(), "Done".to_owned()];
        assert_eq!(quoted(&names), "'Anna''s', 'Done'");
        assert_eq!(quoted(&[]), "''");
    }
}
