//! Turns az CLI JSON into agtk's pull request types.

use serde_json::{Map, Value};

use super::remote::percent_encode;
use super::{
    AzurePr, AzureRepoRef, FailedBuild, LinkedPbi, PrStatusChange, PrStatusEvent, PrThread,
    PrThreadComment, PrVote,
};

/// The id of Azure DevOps' build policy type, the same in every organization.
const BUILD_POLICY: &str = "0609b952-1397-4640-95ec-e00a01b2c241";

pub fn normalize_active_prs(reference: &AzureRepoRef, value: Value) -> Vec<AzurePr> {
    let Some(candidates) = value.as_array() else {
        return Vec::new();
    };
    candidates
        .iter()
        .filter_map(|candidate| normalize_active_pr(reference, candidate.as_object()?))
        .collect()
}

fn normalize_active_pr(reference: &AzureRepoRef, raw: &Map<String, Value>) -> Option<AzurePr> {
    let id = raw.get("pullRequestId")?.as_u64().filter(|id| *id > 0)?;
    let title = nonempty(raw.get("title")?)?;
    let source_branch = branch(raw.get("sourceRefName")?)?;
    let target_branch = branch(raw.get("targetRefName")?)?;
    let created_at = parse_timestamp(nonempty(raw.get("creationDate")?)?)?;
    let is_draft = raw.get("isDraft")?.as_bool()?;
    let created_by = raw.get("createdBy").and_then(Value::as_object);
    let author_unique_name = created_by
        .and_then(|created| created.get("uniqueName"))
        .and_then(nonempty)
        .map(str::to_owned);
    let author = created_by
        .and_then(|created| created.get("displayName"))
        .and_then(nonempty)
        .map(str::to_owned)
        .or_else(|| author_unique_name.clone())
        .unwrap_or_else(|| "Unknown".to_owned());
    let head_sha = head_commit(raw);
    let merge_status = raw
        .get("mergeStatus")
        .and_then(nonempty)
        .unwrap_or("unknown")
        .to_owned();
    let people = raw
        .get("reviewers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|reviewer| reviewer.get("isContainer").and_then(Value::as_bool) != Some(true))
        .filter(|reviewer| {
            let name = reviewer.get("uniqueName").and_then(nonempty);
            !name
                .zip(author_unique_name.as_deref())
                .is_some_and(|(name, author)| name.eq_ignore_ascii_case(author))
        })
        .collect::<Vec<_>>();
    let reviewer_votes = people
        .iter()
        .filter_map(|reviewer| reviewer.get("vote").and_then(Value::as_i64))
        .filter(|vote| matches!(vote, -10 | -5 | 0 | 5 | 10))
        .collect();
    let reviewers = people
        .iter()
        .filter_map(|reviewer| reviewer.get("uniqueName").and_then(nonempty))
        .map(str::to_owned)
        .collect();
    Some(AzurePr {
        id,
        title: title.to_owned(),
        author,
        author_unique_name,
        is_own_author: false,
        is_draft,
        status: status(raw).unwrap_or_else(|| "active".to_owned()),
        closed_at: closed_at(raw),
        auto_completes: raw.get("autoCompleteSetBy").is_some_and(Value::is_object),
        source_branch,
        target_branch,
        created_at,
        updated_at: created_at,
        latest_review_at: 0,
        head_sha,
        merge_status,
        reviewer_votes,
        reviewers,
        unresolved_threads: 0,
        resolved_threads: 0,
        total_threads: None,
        threads: None,
        votes: Vec::new(),
        status_events: Vec::new(),
        failed_builds: None,
        linked_pbis: Vec::new(),
        url: format!(
            "{}/{}/_git/{}/pullrequest/{id}?_a=files",
            reference.org_url,
            percent_encode(&reference.project),
            percent_encode(&reference.repository)
        ),
    })
}

/// A PR's status, and when it was completed or abandoned.
/// The last commit of the PR's branch.
pub(super) fn head_commit(raw: &Map<String, Value>) -> Option<String> {
    raw.get("lastMergeSourceCommit")?
        .get("commitId")
        .and_then(nonempty)
        .map(str::to_owned)
}

pub(super) fn normalize_status(raw: &Value) -> Option<(String, Option<u64>)> {
    let raw = raw.as_object()?;
    Some((status(raw)?, closed_at(raw)))
}

fn status(raw: &Map<String, Value>) -> Option<String> {
    raw.get("status")
        .and_then(nonempty)
        .map(str::to_ascii_lowercase)
}

fn closed_at(raw: &Map<String, Value>) -> Option<u64> {
    raw.get("closedDate")
        .and_then(nonempty)
        .and_then(parse_timestamp)
}

pub(super) fn normalize_linked_pbis(reference: &AzureRepoRef, value: &Value) -> Vec<LinkedPbi> {
    let mut pbis = value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let fields = item.get("fields")?.as_object()?;
            let kind = fields.get("System.WorkItemType").and_then(nonempty)?;
            if !kind.eq_ignore_ascii_case("Product Backlog Item") {
                return None;
            }
            let id = item.get("id")?.as_u64().filter(|id| *id > 0)?;
            let title = fields
                .get("System.Title")
                .and_then(nonempty)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("PBI #{id}"));
            let project = fields
                .get("System.TeamProject")
                .and_then(nonempty)
                .unwrap_or(&reference.project);
            Some(LinkedPbi {
                id,
                title,
                url: format!(
                    "{}/{}/_workitems/edit/{id}",
                    reference.org_url,
                    percent_encode(project)
                ),
            })
        })
        .collect::<Vec<_>>();
    pbis.sort_by_key(|pbi| pbi.id);
    pbis.dedup_by_key(|pbi| pbi.id);
    pbis
}

/// The failed builds among a PR's policy evaluations. Azure DevOps keeps one
/// evaluation per build policy, of its last run. An expired one says nothing of
/// the PR as it is now.
pub fn normalize_failed_builds(reference: &AzureRepoRef, value: &Value) -> Vec<FailedBuild> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter(|policy| policy.get("status").and_then(nonempty) == Some("rejected"))
        .filter(|policy| {
            policy
                .pointer("/configuration/type/id")
                .and_then(nonempty)
                .is_some_and(|id| id.eq_ignore_ascii_case(BUILD_POLICY))
        })
        .filter_map(|policy| {
            let run = policy.get("context")?;
            if run.get("isExpired").and_then(Value::as_bool) == Some(true) {
                return None;
            }
            let id = run.get("buildId")?.as_u64().filter(|id| *id > 0)?;
            // The name the policy gives the build, else its pipeline's own.
            let name = policy
                .pointer("/configuration/settings/displayName")
                .and_then(nonempty)
                .or_else(|| run.get("buildDefinitionName").and_then(nonempty))
                .map_or_else(|| id.to_string(), str::to_owned);
            Some(FailedBuild {
                id,
                name,
                url: format!(
                    "{}/{}/_build/results?buildId={id}",
                    reference.org_url,
                    percent_encode(&reference.project)
                ),
            })
        })
        .collect()
}

/// Threads with at least one comment a person wrote, in the order Azure
/// DevOps sent them. Deleted threads and comments and system events are left out.
pub fn normalize_threads(value: &Value) -> Vec<PrThread> {
    let threads = value
        .get("value")
        .and_then(Value::as_array)
        .or_else(|| value.as_array());
    threads
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|thread| thread.get("isDeleted").and_then(Value::as_bool) != Some(true))
        .filter_map(|thread| {
            let comments = thread
                .get("comments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_object)
                .filter(|comment| comment.get("isDeleted").and_then(Value::as_bool) != Some(true))
                .filter(|comment| {
                    comment
                        .get("commentType")
                        .and_then(nonempty)
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("text"))
                })
                .filter_map(|comment| {
                    let content = comment.get("content").and_then(nonempty)?.to_owned();
                    let updated_at = ["lastContentUpdatedDate", "lastUpdatedDate", "publishedDate"]
                        .into_iter()
                        .find_map(|key| {
                            comment
                                .get(key)
                                .and_then(nonempty)
                                .and_then(parse_timestamp)
                        })
                        .unwrap_or(0);
                    let (author, author_unique_name) = person(comment.get("author"));
                    Some(PrThreadComment {
                        id: comment.get("id").and_then(Value::as_u64).unwrap_or(0),
                        author,
                        author_unique_name,
                        content,
                        updated_at,
                    })
                })
                .collect::<Vec<_>>();
            if comments.is_empty() {
                return None;
            }
            let context = thread.get("threadContext").and_then(Value::as_object);
            let file_path = context
                .and_then(|context| context.get("filePath"))
                .and_then(nonempty)
                .map(str::to_owned);
            let line = ["rightFileStart", "leftFileStart"]
                .into_iter()
                .find_map(|key| {
                    context?
                        .get(key)?
                        .get("line")?
                        .as_u64()
                        .filter(|line| *line > 0)
                });
            Some(PrThread {
                id: thread.get("id").and_then(Value::as_u64).unwrap_or(0),
                status: thread
                    .get("status")
                    .and_then(nonempty)
                    .unwrap_or("unknown")
                    .to_ascii_lowercase(),
                file_path,
                line,
                comments,
            })
        })
        .collect()
}

/// The display name, falling back to the unique name, and the unique name.
fn person(value: Option<&Value>) -> (String, Option<String>) {
    let person = value.and_then(Value::as_object);
    let field = |key: &str| person.and_then(|person| person.get(key)).and_then(nonempty);
    let unique_name = field("uniqueName").map(str::to_owned);
    let name = field("displayName")
        .map(str::to_owned)
        .or_else(|| unique_name.clone())
        .unwrap_or_else(|| "Unknown".to_owned());
    (name, unique_name)
}

/// A system thread of the given type: its id, its properties' values, who
/// acted and when its first comment was made.
struct SystemThread<'a> {
    id: u64,
    properties: &'a Value,
    /// The comment's author is a service account, so the person comes from the
    /// thread's identities, by the id in the type's `...ByIdentity` property.
    actor: Option<&'a Value>,
    at: u64,
}

impl SystemThread<'_> {
    fn property(&self, key: &str) -> Option<&Value> {
        self.properties.get(key)?.get("$value")
    }
}

fn system_threads<'a>(
    value: &'a Value,
    kind: &'a str,
    actor_property: &'a str,
) -> impl Iterator<Item = SystemThread<'a>> + 'a {
    value
        .get("value")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|thread| thread.get("isDeleted").and_then(Value::as_bool) != Some(true))
        .filter_map(move |thread| {
            let properties = thread.get("properties")?;
            let kind_value = properties.get("CodeReviewThreadType")?.get("$value")?;
            if kind_value.as_str() != Some(kind) {
                return None;
            }
            let comment = thread.get("comments")?.as_array()?.first()?;
            let at = ["publishedDate", "lastUpdatedDate"]
                .into_iter()
                .find_map(|key| {
                    comment
                        .get(key)
                        .and_then(nonempty)
                        .and_then(parse_timestamp)
                })
                .or_else(|| {
                    thread
                        .get("publishedDate")
                        .and_then(nonempty)
                        .and_then(parse_timestamp)
                })?;
            let identity = properties
                .get(actor_property)
                .and_then(|property| property.get("$value"))
                .and_then(|id| match id {
                    Value::String(id) => Some(id.clone()),
                    Value::Number(id) => Some(id.to_string()),
                    _ => None,
                })
                .and_then(|id| thread.get("identities")?.get(id));
            Some(SystemThread {
                id: thread.get("id").and_then(Value::as_u64).unwrap_or(0),
                properties,
                actor: identity.or_else(|| comment.get("author")),
                at,
            })
        })
}

/// The votes in a PR's vote-update system threads, oldest first as Azure DevOps
/// sent them. Each vote, also a changed one, has its own thread.
pub fn normalize_votes(value: &Value) -> Vec<PrVote> {
    system_threads(value, "VoteUpdate", "CodeReviewVotedByIdentity")
        .filter_map(|thread| {
            let vote = thread.property("CodeReviewVoteResult").and_then(|vote| {
                vote.as_i64()
                    .or_else(|| vote.as_str().and_then(|vote| vote.trim().parse().ok()))
            })?;
            let (voter, voter_unique_name) = person(thread.actor);
            Some(PrVote {
                thread_id: thread.id,
                voter,
                voter_unique_name,
                vote,
                at: thread.at,
            })
        })
        .collect()
}

/// Publishing a draft, completing and abandoning, from the draft and status
/// system threads, in the order Azure DevOps sent them.
pub fn normalize_status_events(value: &Value) -> Vec<PrStatusEvent> {
    let published = system_threads(value, "IsDraftUpdate", "CodeReviewIsDraftUpdatedByIdentity")
        .filter_map(|thread| {
            let now_draft = thread.property("CodeReviewIsDraftNowSet")?;
            let now_draft = now_draft
                .as_bool()
                .or_else(|| now_draft.as_str().map(|value| value.trim() == "1"))?;
            (!now_draft).then_some((thread, PrStatusChange::Published))
        });
    let status = system_threads(value, "StatusUpdate", "CodeReviewStatusUpdatedByIdentity")
        .filter_map(|thread| {
            let change = match thread.property("CodeReviewStatus")?.as_str()? {
                status if status.eq_ignore_ascii_case("completed") => PrStatusChange::Completed,
                status if status.eq_ignore_ascii_case("abandoned") => PrStatusChange::Abandoned,
                _ => return None,
            };
            Some((thread, change))
        });
    published
        .chain(status)
        .map(|(thread, change)| {
            let (actor, actor_unique_name) = person(thread.actor);
            PrStatusEvent {
                thread_id: thread.id,
                change,
                actor,
                actor_unique_name,
                at: thread.at,
            }
        })
        .collect()
}

/// When anything last happened on a PR, in Unix milliseconds; 0 when Azure
/// DevOps sent no threads. Pushes, votes and status changes have system
/// threads of their own, and resolving a thread moves its update time.
pub(super) fn latest_activity(value: &Value) -> u64 {
    value
        .get("value")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|thread| {
            ["lastUpdatedDate", "publishedDate"]
                .into_iter()
                .find_map(|key| parse_timestamp(nonempty(thread.get(key)?)?))
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
pub(super) fn normalize_thread_summary(value: &Value) -> ThreadSummary {
    summarize_threads(&normalize_threads(value))
}

pub(super) fn summarize_threads(threads: &[PrThread]) -> ThreadSummary {
    let mut summary = ThreadSummary::default();
    for thread in threads {
        summary.total_threads += 1;
        if thread.is_unresolved() {
            summary.unresolved_threads += 1;
        } else if thread.is_resolved() {
            summary.resolved_threads += 1;
        }
        for comment in &thread.comments {
            summary.latest_review_at = summary.latest_review_at.max(comment.updated_at);
        }
    }
    summary
}

#[derive(Debug, Default)]
pub(super) struct ThreadSummary {
    pub(super) unresolved_threads: u32,
    pub(super) resolved_threads: u32,
    pub(super) total_threads: u32,
    pub(super) latest_review_at: u64,
}

fn nonempty(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn branch(value: &Value) -> Option<String> {
    nonempty(value)?
        .strip_prefix("refs/heads/")
        .filter(|branch| !branch.is_empty())
        .map(str::to_owned)
}

pub(super) fn strip_git(mut value: String) -> String {
    if value.ends_with(".git") {
        value.truncate(value.len() - 4);
    }
    value
}

fn parse_timestamp(value: &str) -> Option<u64> {
    crate::timestamps::parse_utc_millis(value.as_bytes())
}
