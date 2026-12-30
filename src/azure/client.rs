//! Lists pull requests and their details through the az CLI.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::normalize::{
    head_commit, latest_activity, normalize_active_prs, normalize_failed_builds,
    normalize_linked_pbis, normalize_status, normalize_status_events, normalize_threads,
    normalize_votes, summarize_threads,
};
use super::remote::parse_azure_remote;
use super::{AzurePr, AzurePrList, AzureRepoRef, AzureResult, FailedBuild, LinkedPbi, PrThread};
use crate::command_runner::run_bounded;

/// What `az rest` needs a token for: Azure DevOps, the same for every organization.
const DEVOPS_RESOURCE: &str = "499b84ac-1321-427f-aa17-267ca6975798";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const PR_LIMIT: &str = "100";
/// Covers about a week of a small team's merges.
const CLOSED_PR_LIMIT: &str = "40";
const DETAIL_CONCURRENCY: usize = 4;

#[derive(Debug, Clone)]
pub struct AzureClient {
    command: OsString,
}

impl AzureClient {
    pub fn from_environment() -> Self {
        Self::new(
            std::env::var_os("AGTK_AZURE_BIN")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| OsString::from("az")),
        )
    }

    pub fn new(command: impl Into<OsString>) -> Self {
        Self {
            command: command.into(),
        }
    }

    pub fn repository(&self, project_root: &Path) -> AzureResult<Option<AzureRepoRef>> {
        let root = project_root.canonicalize()?;
        // The configured URL, not `remote get-url`: an insteadOf rewrite to a
        // mirror or SSH alias must not hide the Azure origin.
        let Some(remote) = crate::git::optional(&root, ["config", "--get", "remote.origin.url"])
        else {
            return Ok(None);
        };
        Ok(parse_azure_remote(remote.trim()))
    }

    pub fn list_active(&self, project_root: &Path) -> AzureResult<Option<AzurePrList>> {
        let Some(reference) = self.repository(project_root)? else {
            return Ok(None);
        };
        let current_user = self
            .az_text([
                "account",
                "show",
                "--query",
                "user.name",
                "--only-show-errors",
                "-o",
                "tsv",
            ])
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let raw = self.az_json([
            "repos",
            "pr",
            "list",
            "--org",
            &reference.org_url,
            "--project",
            &reference.project,
            "--repository",
            &reference.repository,
            "--status",
            "active",
            "--top",
            PR_LIMIT,
            "--only-show-errors",
            "-o",
            "json",
        ])?;
        let mut pull_requests = normalize_active_prs(&reference, raw);
        if let Some(user) = current_user.as_deref() {
            for pull_request in &mut pull_requests {
                pull_request.is_own_author = pull_request
                    .author_unique_name
                    .as_deref()
                    .is_some_and(|author| author.eq_ignore_ascii_case(user));
            }
        }
        self.add_pr_details(&reference, &mut pull_requests);
        pull_requests.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| right.id.cmp(&left.id))
        });
        Ok(Some(AzurePrList {
            repository: reference,
            current_user,
            pull_requests,
        }))
    }

    /// The PRs completed or abandoned since `since` (Unix milliseconds), newest
    /// first, with their threads. A closed PR does not change, so one found in
    /// `known` is reused instead of fetching its threads again.
    pub fn recent_closed(
        &self,
        project_root: &Path,
        since: u64,
        known: &[AzurePr],
        current_user: Option<&str>,
    ) -> AzureResult<Vec<AzurePr>> {
        let Some(reference) = self.repository(project_root)? else {
            return Err("project origin is not an Azure DevOps repository".into());
        };
        let raw = self.az_json([
            "repos",
            "pr",
            "list",
            "--org",
            &reference.org_url,
            "--project",
            &reference.project,
            "--repository",
            &reference.repository,
            "--status",
            "all",
            "--top",
            CLOSED_PR_LIMIT,
            "--only-show-errors",
            "-o",
            "json",
        ])?;
        let mut closed = Vec::new();
        let mut fetch = Vec::new();
        for mut pull_request in normalize_active_prs(&reference, raw) {
            if pull_request.status == "active"
                || pull_request
                    .closed_at
                    .is_none_or(|closed_at| closed_at < since)
            {
                continue;
            }
            match known
                .iter()
                .find(|known| known.id == pull_request.id && known.threads.is_some())
            {
                Some(known) => closed.push(known.clone()),
                None => {
                    if let Some(user) = current_user {
                        pull_request.is_own_author = pull_request
                            .author_unique_name
                            .as_deref()
                            .is_some_and(|author| author.eq_ignore_ascii_case(user));
                    }
                    fetch.push(pull_request);
                }
            }
        }
        self.add_pr_details(&reference, &mut fetch);
        closed.extend(fetch);
        closed.sort_by_key(|pull_request| std::cmp::Reverse(pull_request.closed_at));
        Ok(closed)
    }

    /// Whether a PR that left the active list was completed (merged), not abandoned.
    pub fn is_merged(&self, project_root: &Path, id: u64) -> AzureResult<bool> {
        let raw = self.show(project_root, id)?;
        match raw.get("status").and_then(Value::as_str) {
            Some(status) => Ok(status == "completed"),
            None => Err("Azure PR response has no status".into()),
        }
    }

    /// `pull_request` with the status it has now, for one that left the active list.
    pub fn with_current_status(
        &self,
        project_root: &Path,
        pull_request: &AzurePr,
    ) -> AzureResult<AzurePr> {
        let raw = self.show(project_root, pull_request.id)?;
        let (status, closed_at) =
            normalize_status(&raw).ok_or("Azure PR response has no status")?;
        Ok(AzurePr {
            status,
            closed_at,
            ..pull_request.clone()
        })
    }

    fn show(&self, project_root: &Path, id: u64) -> AzureResult<Value> {
        let Some(reference) = self.repository(project_root)? else {
            return Err("project origin is not an Azure DevOps repository".into());
        };
        let id = id.to_string();
        self.az_json([
            "repos",
            "pr",
            "show",
            "--id",
            &id,
            "--org",
            &reference.org_url,
            "--detect",
            "false",
            "--only-show-errors",
            "-o",
            "json",
        ])
    }

    fn add_pr_details(&self, reference: &AzureRepoRef, pull_requests: &mut [AzurePr]) {
        for chunk in pull_requests.chunks_mut(DETAIL_CONCURRENCY) {
            let results = thread::scope(|scope| {
                chunk
                    .iter()
                    .map(|pull_request| {
                        let client = self.clone();
                        let reference = reference.clone();
                        let id = pull_request.id;
                        let wants_builds =
                            pull_request.is_own_author && pull_request.status == "active";
                        scope.spawn(move || {
                            (
                                client.raw_threads(&reference, id).ok(),
                                client.linked_pbis(&reference, id).ok(),
                                wants_builds
                                    .then(|| client.failed_builds(&reference, id).ok())
                                    .flatten(),
                            )
                        })
                    })
                    .collect::<Vec<_>>()
                    .into_iter()
                    .map(|handle| handle.join().ok())
                    .collect::<Vec<_>>()
            });
            for (pull_request, details) in chunk.iter_mut().zip(results) {
                let Some((summary, linked_pbis, failed_builds)) = details else {
                    continue;
                };
                if let Some(raw) = summary {
                    let threads = normalize_threads(&raw);
                    pull_request.votes = normalize_votes(&raw);
                    pull_request.status_events = normalize_status_events(&raw);
                    let summary = summarize_threads(&threads);
                    pull_request.threads = Some(threads);
                    pull_request.unresolved_threads = summary.unresolved_threads;
                    pull_request.resolved_threads = summary.resolved_threads;
                    pull_request.total_threads = Some(summary.total_threads);
                    pull_request.latest_review_at = summary.latest_review_at;
                    pull_request.updated_at = pull_request
                        .updated_at
                        .max(summary.latest_review_at)
                        .max(latest_activity(&raw));
                }
                if let Some(linked_pbis) = linked_pbis {
                    pull_request.linked_pbis = linked_pbis;
                }
                pull_request.failed_builds = failed_builds;
            }
        }
    }

    fn linked_pbis(&self, reference: &AzureRepoRef, id: u64) -> AzureResult<Vec<LinkedPbi>> {
        let id = id.to_string();
        let raw = self.az_json([
            "repos",
            "pr",
            "work-item",
            "list",
            "--id",
            &id,
            "--org",
            &reference.org_url,
            "--detect",
            "false",
            "--only-show-errors",
            "-o",
            "json",
        ])?;
        Ok(normalize_linked_pbis(reference, &raw))
    }

    fn failed_builds(&self, reference: &AzureRepoRef, id: u64) -> AzureResult<Vec<FailedBuild>> {
        let id = id.to_string();
        let raw = self.az_json([
            "repos",
            "pr",
            "policy",
            "list",
            "--id",
            &id,
            "--org",
            &reference.org_url,
            "--detect",
            "false",
            "--only-show-errors",
            "-o",
            "json",
        ])?;
        if !raw.is_array() {
            return Err("Azure PR policy response is not an array".into());
        }
        Ok(normalize_failed_builds(reference, &raw))
    }

    /// The PR's comment threads with their text, for the user to read.
    pub fn threads(&self, project_root: &Path, id: u64) -> AzureResult<Vec<PrThread>> {
        let Some(reference) = self.repository(project_root)? else {
            return Err("project origin is not an Azure DevOps repository".into());
        };
        self.thread_details(&reference, id)
    }

    /// Posts the user's reply to a comment in a PR thread, as the signed-in az account.
    pub fn reply(
        &self,
        project_root: &Path,
        id: u64,
        thread_id: u64,
        parent_comment_id: u64,
        content: &str,
    ) -> AzureResult<()> {
        let content = content.trim();
        if content.is_empty() {
            return Err("a reply needs text".into());
        }
        let Some(reference) = self.repository(project_root)? else {
            return Err("project origin is not an Azure DevOps repository".into());
        };
        let body = serde_json::json!({
            "content": content,
            "parentCommentId": parent_comment_id,
            "commentType": 1,
        });
        let thread = format!("threadId={thread_id}");
        self.post(
            &reference,
            "pullRequestThreadComments",
            id,
            &[&thread],
            &body,
        )
        .map(drop)
    }

    /// Posts a comment on the PR as the signed-in az account, on a line of the
    /// new version of `file` when it is about one. Returns the thread it is in.
    pub fn comment(
        &self,
        project_root: &Path,
        id: u64,
        place: Option<(&str, Option<u32>)>,
        content: &str,
    ) -> AzureResult<u64> {
        let content = content.trim();
        if content.is_empty() {
            return Err("a comment needs text".into());
        }
        let Some(reference) = self.repository(project_root)? else {
            return Err("project origin is not an Azure DevOps repository".into());
        };
        let mut body = serde_json::json!({
            "comments": [{ "parentCommentId": 0, "content": content, "commentType": 1 }],
            "status": 1,
        });
        if let Some((file, line)) = place {
            let mut context = serde_json::json!({
                "filePath": format!("/{}", file.trim_start_matches('/')),
            });
            if let Some(line) = line {
                let position = serde_json::json!({ "line": line, "offset": 1 });
                context["rightFileStart"] = position.clone();
                context["rightFileEnd"] = position;
            }
            body["threadContext"] = context;
        }
        let text = self.post(&reference, "pullRequestThreads", id, &[], &body)?;
        serde_json::from_str::<Value>(&text)?
            .get("id")
            .and_then(Value::as_u64)
            .ok_or_else(|| "Azure DevOps did not say which thread it made".into())
    }

    /// Sends `body` to a resource of a PR and returns the answer.
    fn post(
        &self,
        reference: &AzureRepoRef,
        resource: &str,
        id: u64,
        parameters: &[&str],
        body: &Value,
    ) -> AzureResult<String> {
        // az reads a request body only from a file. Keep it private: it is the
        // user's unposted text.
        let path = std::env::temp_dir().join(format!(
            "agtk-pr-post-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(&serde_json::to_vec(body)?)?;
        }
        let project = format!("project={}", reference.project);
        let repository = format!("repositoryId={}", reference.repository);
        let pull_request = format!("pullRequestId={id}");
        let file = path.to_string_lossy();
        let mut args = vec![
            "devops",
            "invoke",
            "--org",
            &reference.org_url,
            "--area",
            "git",
            "--resource",
            resource,
            "--route-parameters",
            &project,
            &repository,
            &pull_request,
        ];
        args.extend(parameters);
        args.extend([
            "--http-method",
            "POST",
            "--in-file",
            &file,
            "--api-version",
            "7.1",
            "--only-show-errors",
            "-o",
            "json",
        ]);
        let result = self.az_text(args);
        let _ = std::fs::remove_file(&path);
        result
    }

    /// The PR's status and the last commit of its branch, as they are now.
    pub fn status_and_head(
        &self,
        project_root: &Path,
        id: u64,
    ) -> AzureResult<(String, Option<String>)> {
        let raw = self.show(project_root, id)?;
        let (status, _) = normalize_status(&raw).ok_or("Azure PR response has no status")?;
        Ok((status, raw.as_object().and_then(head_commit)))
    }

    fn thread_details(&self, reference: &AzureRepoRef, id: u64) -> AzureResult<Vec<PrThread>> {
        Ok(normalize_threads(&self.raw_threads(reference, id)?))
    }

    fn raw_threads(&self, reference: &AzureRepoRef, id: u64) -> AzureResult<Value> {
        let project = format!("project={}", reference.project);
        let repository = format!("repositoryId={}", reference.repository);
        let pull_request = format!("pullRequestId={id}");
        let raw = self.az_json([
            "devops",
            "invoke",
            "--org",
            &reference.org_url,
            "--area",
            "git",
            "--resource",
            "pullRequestThreads",
            "--route-parameters",
            &project,
            &repository,
            &pull_request,
            "--api-version",
            "7.1",
            "--only-show-errors",
            "-o",
            "json",
        ])?;
        if !raw.is_array() && !raw.get("value").is_some_and(Value::is_array) {
            return Err("Azure PR thread response is not an array".into());
        }
        Ok(raw)
    }

    /// Asks the Azure DevOps REST API at `url`, with a JSON `body` for a query.
    pub(crate) fn rest(&self, url: &str, body: Option<&Value>) -> AzureResult<Value> {
        let body = body.map(Value::to_string);
        let mut args = vec![
            "rest",
            "--resource",
            DEVOPS_RESOURCE,
            "--url",
            url,
            "--only-show-errors",
        ];
        match &body {
            Some(body) => args.extend(["--method", "post", "--body", body]),
            None => args.extend(["--method", "get"]),
        }
        self.az_json(args)
    }

    fn az_json<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> AzureResult<Value> {
        let text = self.az_text(args)?;
        Ok(serde_json::from_str(&text)?)
    }

    fn az_text<'a>(&self, args: impl IntoIterator<Item = &'a str>) -> AzureResult<String> {
        run_command(&self.command, args.into_iter().map(OsString::from))
    }
}

fn run_command(
    program: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = OsString>,
) -> AzureResult<String> {
    let mut command = Command::new(program);
    command.args(args);
    let output = run_bounded(command, COMMAND_TIMEOUT, OUTPUT_LIMIT)?;
    if !output.status.success() {
        return Err(format!(
            "command exited with {}: {}",
            output.status,
            output.stderr.trim()
        )
        .into());
    }
    Ok(output.stdout)
}
