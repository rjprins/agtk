//! Git worktrees: listing, creating, reviewing and reaping them.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, PoisonError};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::command_runner::BoundedByteOutput;
use crate::git;
use crate::persist::now_millis;
use layout::worktree_template;
use lifecycle::{ClassificationContext, classify};
use snapshot::status;

mod layout;
mod lifecycle;
mod merged;
mod reap;
mod snapshot;

pub use layout::WorktreeLayout;

pub use crate::AppResult as WorktreeResult;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PorcelainWorktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    /// The branch name on the remote that `branch` tracks, without the remote
    /// prefix (`feat/x` for upstream `origin/feat/x`). Only `linked_worktrees`
    /// fills it; branches that track nothing, or a local branch, have none.
    pub upstream: Option<String>,
    pub detached: bool,
    pub locked: bool,
    pub prunable: bool,
}

impl PorcelainWorktree {
    /// Whether this checkout works on remote branch `branch`: its local branch
    /// has that name, or tracks a remote branch with that name.
    pub fn works_on(&self, branch: &str) -> bool {
        self.branch.as_deref() == Some(branch) || self.upstream.as_deref() == Some(branch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeState {
    Active,
    Open,
    Merged,
    LocalOnly,
    Review,
    Stale,
    Ephemeral,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReapClass {
    Safe,
    Check,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub is_primary: bool,
    pub state: WorktreeState,
    pub reap_class: Option<ReapClass>,
    pub evidence: String,
    pub dirty: bool,
    pub ignored_only: bool,
    pub status_hash: String,
    pub locked: bool,
    pub prunable: bool,
    pub live_session_count: usize,
    pub last_commit_at: Option<u64>,
    pub unpushed_count: Option<u64>,
    pub drifted: bool,
    pub off_convention: bool,
    pub upstream_gone: bool,
    pub never_pushed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInventory {
    pub repo_root: PathBuf,
    pub default_branch: String,
    pub worktrees: Vec<WorktreeInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedWorktree {
    pub repo_root: PathBuf,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub purpose: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLocation {
    pub cwd: PathBuf,
    pub project_root: PathBuf,
    pub worktree_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeleteBranch {
    Auto,
    Never,
    Force,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReapRequest {
    pub path: PathBuf,
    pub expected_head: String,
    pub expected_status_hash: String,
    pub delete_branch: DeleteBranch,
    /// A person confirmed this removal, so the lifecycle class no longer gates it.
    /// The HEAD and content guards, salvage, and attic tags still apply.
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReapResult {
    pub ok: bool,
    pub aborted: bool,
    pub reason: Option<String>,
    pub repo_root: PathBuf,
    pub salvage_path: Option<PathBuf>,
    pub attic_tag: Option<String>,
    pub branch_deleted: bool,
}

#[derive(Debug, Clone)]
pub struct WorktreeManager {
    attic_root: PathBuf,
    home: Option<PathBuf>,
}

impl WorktreeManager {
    pub fn new(attic_root: PathBuf) -> Self {
        let home = std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map(PathBuf::from);
        Self { attic_root, home }
    }

    /// Resolve `~` in worktree templates against `home` instead of `$HOME`.
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = Some(home);
        self
    }

    pub fn layout(&self, repo_root: &Path) -> WorktreeResult<WorktreeLayout> {
        let repo_root = canonical_repo(repo_root)?;
        let template = worktree_template(&repo_root);
        Ok(WorktreeLayout {
            repo_root,
            template,
            home: self.home.clone(),
        })
    }

    pub fn repository_root(&self, path: &Path) -> WorktreeResult<PathBuf> {
        common_repo_root(path)
    }

    pub fn worktree_root(&self, path: &Path) -> WorktreeResult<PathBuf> {
        let path = path.canonicalize()?;
        let root = git_text(&path, ["rev-parse", "--show-toplevel"])?;
        Ok(PathBuf::from(root.trim()).canonicalize()?)
    }

    /// Return the checked-out branch for a worktree. Detached HEADs have no branch.
    pub fn branch_for_worktree(&self, path: &Path) -> WorktreeResult<Option<String>> {
        let root = self.worktree_root(path)?;
        match git_text(&root, ["symbolic-ref", "--quiet", "--short", "HEAD"]) {
            Ok(branch) => Ok(Some(branch.trim().to_owned())),
            Err(_) => Ok(None),
        }
    }

    pub fn branch_for_path_in_repo(
        &self,
        repo_root: &Path,
        file_path: &Path,
    ) -> WorktreeResult<Option<String>> {
        let repo_root = canonical_repo(repo_root)?;
        let output = git_text(&repo_root, ["worktree", "list", "--porcelain"])?;
        let file_path = file_path
            .canonicalize()
            .unwrap_or_else(|_| file_path.to_path_buf());
        Ok(parse_worktree_porcelain(&output)
            .into_iter()
            .filter(|worktree| file_path.starts_with(&worktree.path))
            .max_by_key(|worktree| worktree.path.components().count())
            .and_then(|worktree| worktree.branch))
    }

    pub fn resolve_session_location(
        &self,
        cwd: &Path,
        known_project_roots: &[PathBuf],
    ) -> SessionLocation {
        let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        let worktree_path = self.worktree_root(&cwd).ok();
        // A registered ancestor can contain several repositories and their
        // sibling worktrees. Git ownership must win over that path prefix.
        let project_root = worktree_path
            .as_deref()
            .and_then(git::primary_worktree)
            .or_else(|| {
                known_project_roots
                    .iter()
                    .filter(|root| cwd.starts_with(root))
                    .max_by_key(|root| root.components().count())
                    .cloned()
            })
            .unwrap_or_else(|| cwd.clone());
        SessionLocation {
            cwd,
            project_root,
            worktree_path,
        }
    }

    /// Return the linked checkout paths without running per-worktree status
    /// and classification commands. Launch controls only need these paths,
    /// and repositories with many worktrees must not wait for full inventory
    /// hashing before showing their choices.
    pub fn linked_paths(&self, repo_root: &Path) -> WorktreeResult<Vec<PathBuf>> {
        Ok(self
            .linked_worktrees(repo_root)?
            .into_iter()
            .map(|worktree| worktree.path)
            .collect())
    }

    /// Like `linked_paths`, with branches. PR matching only needs these, and a
    /// full `list` hashes files in every worktree.
    pub fn linked_worktrees(&self, repo_root: &Path) -> WorktreeResult<Vec<PorcelainWorktree>> {
        let repo_root = canonical_repo(repo_root)?;
        let output = git_text(&repo_root, ["worktree", "list", "--porcelain"])?;
        let mut worktrees = parse_worktree_porcelain(&output);
        // Upstreams only help PR matching, so a failure here must not hide worktrees.
        let upstreams = git_text(
            &repo_root,
            [
                "for-each-ref",
                "--format=%(refname)%00%(upstream:remotename)%00%(upstream:remoteref)",
                "refs/heads",
            ],
        )
        .map(|output| parse_branch_upstreams(&output))
        .unwrap_or_default();
        for worktree in &mut worktrees {
            worktree.upstream = worktree
                .branch
                .as_ref()
                .and_then(|branch| upstreams.get(branch).cloned());
        }
        Ok(worktrees)
    }

    pub fn list(
        &self,
        repo_root: &Path,
        live_paths: &[PathBuf],
    ) -> WorktreeResult<WorktreeInventory> {
        self.inventory(repo_root, live_paths, None)
    }

    /// Inspect one registered checkout without reading other worktrees' files.
    /// A stale or unreadable sibling must not block its removal preview.
    pub fn inspect(
        &self,
        repo_root: &Path,
        path: &Path,
        live_paths: &[PathBuf],
    ) -> WorktreeResult<Option<WorktreeInfo>> {
        let path = path.canonicalize()?;
        Ok(self
            .inventory(repo_root, live_paths, Some(&path))?
            .worktrees
            .into_iter()
            .next())
    }

    /// Lists the repository's worktrees, or only the one at `only`. Each
    /// costs several git calls, so reaping one worktree inspects just it.
    fn inventory(
        &self,
        repo_root: &Path,
        live_paths: &[PathBuf],
        only: Option<&Path>,
    ) -> WorktreeResult<WorktreeInventory> {
        let repo_root = canonical_repo(repo_root)?;
        let output = git_text(&repo_root, ["worktree", "list", "--porcelain"])?;
        let parsed = parse_worktree_porcelain(&output);
        let default_branch = default_branch(&repo_root)?;
        let layout = self.layout(&repo_root)?;
        let now = now_millis();
        let merge_targets = merged::targets(&repo_root, &default_branch);
        let classification = ClassificationContext {
            repo_root: &repo_root,
            default_branch: &default_branch,
            merge_targets: &merge_targets,
            layout: &layout,
            now,
        };
        let selected = parsed
            .into_iter()
            .enumerate()
            .filter(|(_, worktree)| only.is_none_or(|only| worktree.path == only))
            .collect();
        let worktrees = map_in_parallel(selected, |(index, worktree)| {
            let status = status(&worktree.path)?;
            let live_session_count = live_paths
                .iter()
                .filter(|path| paths_equal(path, &worktree.path))
                .count();
            Ok(classify(
                worktree,
                index == 0,
                status,
                live_session_count,
                &classification,
            ))
        })?;
        Ok(WorktreeInventory {
            repo_root,
            default_branch,
            worktrees,
        })
    }

    /// Branches a new worktree can start from. The first is the default:
    /// origin's main branch, whatever it is called, when there is one. Of the
    /// others, a branch that is only on origin keeps its `origin/`, because git
    /// does not find it by its bare name.
    pub fn branch_names(&self, repo_root: &Path) -> WorktreeResult<Vec<String>> {
        let repo_root = canonical_repo(repo_root)?;
        let mut branches = git::branches(&repo_root)?;
        let known = branches.iter().cloned().collect::<HashSet<_>>();
        branches.retain(|branch| {
            branch
                .strip_prefix("origin/")
                .is_none_or(|name| !known.contains(name))
        });
        branches.sort_by(|a, b| {
            let name = |branch: &str| branch.strip_prefix("origin/").unwrap_or(branch).to_owned();
            name(a).cmp(&name(b))
        });
        let first = [
            git::default_base(&repo_root),
            default_branch(&repo_root).ok(),
        ];
        for branch in first.into_iter().flatten().rev() {
            branches.retain(|other| other != &branch);
            branches.insert(0, branch);
        }
        Ok(branches)
    }

    pub fn create(
        &self,
        repo_root: &Path,
        branch: &str,
        base: Option<&str>,
        purpose: &str,
    ) -> WorktreeResult<CreatedWorktree> {
        let repo_root = canonical_repo(repo_root)?;
        validate_branch(branch)?;
        let purpose = purpose.trim();
        if purpose.is_empty() || purpose.chars().count() > 240 {
            return Err("purpose must contain between 1 and 240 characters".into());
        }
        git_text(&repo_root, ["check-ref-format", "--branch", branch])?;
        let base = base.map(str::trim).filter(|base| !base.is_empty());
        let base = match base {
            Some(base) => base.to_owned(),
            None => default_branch(&repo_root)?,
        };
        git_text(
            &repo_root,
            ["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        )?;
        let path = self.layout(&repo_root)?.path_for(branch)?;
        if path.exists() {
            return Err(format!("worktree target already exists: {}", path.display()).into());
        }
        let path = with_canonical_parent(&path)?;
        let branch_ref = format!("refs/heads/{branch}");
        let branch_exists = git_success(
            &repo_root,
            ["rev-parse", "--verify", "--quiet", &branch_ref],
        );
        let mut arguments = os_args(&["worktree", "add"]);
        if branch_exists {
            arguments.push(path.as_os_str().to_owned());
            arguments.push(branch.into());
        } else {
            // A new branch tracks nothing until pushed: tracking a remote base
            // would link it to that branch's PR and make `git pull` rebase onto it.
            arguments.extend(os_args(&["--no-track", "-b", branch]));
            arguments.push(path.as_os_str().to_owned());
            arguments.push(base.clone().into());
        }
        run_slow_git(&repo_root, arguments)?;
        if !branch_exists {
            // The Changes panel and Emacs branch review compare against it.
            git_text(
                &repo_root,
                [
                    "config",
                    &format!("branch.{branch}.agtk-base-branch"),
                    &base,
                ],
            )?;
        }
        git_text(
            &repo_root,
            ["config", &format!("branch.{branch}.description"), purpose],
        )?;
        Ok(CreatedWorktree {
            repo_root,
            path,
            branch: Some(branch.to_owned()),
            purpose: purpose.to_owned(),
        })
    }

    /// Reuse a branch's worktree or check it out at the configured location.
    /// Local branches and edits stay intact; remote-only branches track origin.
    pub fn checkout_branch(&self, repo_root: &Path, branch: &str) -> WorktreeResult<PathBuf> {
        let repo_root = canonical_repo(repo_root)?;
        if branch.is_empty() || branch.starts_with('-') {
            return Err("source branch is invalid".into());
        }
        let branch_ref = format!("refs/heads/{branch}");
        git_text(&repo_root, ["check-ref-format", &branch_ref])?;
        if let Some(worktree) = self
            .linked_worktrees(&repo_root)?
            .into_iter()
            .find(|worktree| worktree.branch.as_deref() == Some(branch))
        {
            return Ok(worktree.path);
        }
        let path = self.layout(&repo_root)?.path_for(branch)?;
        if path.exists() {
            return Err(format!("worktree target already exists: {}", path.display()).into());
        }
        let path = with_canonical_parent(&path)?;
        let local = git_success(&repo_root, ["show-ref", "--verify", "--quiet", &branch_ref]);
        let remote_ref = format!("refs/remotes/origin/{branch}");
        if !local {
            // Fetch the exact PR branch, even with a restricted clone refspec.
            let refspec = format!("+{branch_ref}:{remote_ref}");
            run_slow_git(
                &repo_root,
                os_args(&[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "fetch",
                    "origin",
                    &refspec,
                ]),
            )?;
            let fetch_specs = git_text(&repo_root, ["config", "--get-all", "remote.origin.fetch"])
                .unwrap_or_default();
            if !fetch_specs.lines().any(|spec| {
                let spec = spec.trim_start_matches('+');
                spec == "refs/heads/*:refs/remotes/origin/*"
                    || spec == refspec.trim_start_matches('+')
            }) {
                git_text(
                    &repo_root,
                    ["remote", "set-branches", "--add", "origin", branch],
                )?;
            }
        }
        // A PR can introduce a repo-relative post-checkout hook.
        let mut args = os_args(&["-c", "core.hooksPath=/dev/null", "worktree", "add"]);
        if !local {
            args.extend(os_args(&["--track", "-b", branch]));
        }
        args.push(path.as_os_str().to_owned());
        args.push(if local {
            branch.into()
        } else {
            remote_ref.into()
        });
        run_slow_git(&repo_root, args)?;
        Ok(path)
    }

    /// The detached `pr-<id>` checkout at the repository's worktree location,
    /// created at the PR's current source tip. An existing checkout moves to
    /// that tip when it has no edits, so an earlier review's untracked notes survive.
    pub fn review_checkout(
        &self,
        repo_root: &Path,
        pull_request_id: u64,
        source_branch: &str,
    ) -> WorktreeResult<PathBuf> {
        let repo_root = canonical_repo(repo_root)?;
        let source_branch = source_branch.trim();
        if source_branch.is_empty()
            || source_branch.starts_with('-')
            || source_branch.contains('\0')
        {
            return Err("source branch is invalid".into());
        }
        let path = with_canonical_parent(&self.layout(&repo_root)?.review_path(pull_request_id)?)?;
        if path == repo_root {
            return Err("review target is the primary checkout".into());
        }
        // The PR author controls the checked-out tree, and a repo-relative
        // core.hooksPath (husky) would run a post-checkout hook from it.
        let no_hooks = || os_args(&["-c", "core.hooksPath=/dev/null"]);
        let mut fetch = no_hooks();
        fetch.extend(os_args(&["fetch", "origin", source_branch]));
        run_slow_git(&repo_root, fetch)?;
        let tip = format!("origin/{source_branch}");
        if path.exists() {
            if !self.linked_paths(&repo_root)?.contains(&path) {
                return Err(format!("review target is not a worktree: {}", path.display()).into());
            }
            let edited = !git_text(&path, ["status", "--porcelain", "--untracked-files=no"])?
                .trim()
                .is_empty();
            if !edited {
                let mut checkout = no_hooks();
                checkout.extend(os_args(&["checkout", "--quiet", "--detach", &tip]));
                run_slow_git(&path, checkout)?;
            }
            ignore_review_file(&path);
            return Ok(path);
        }
        let mut arguments = no_hooks();
        arguments.extend(os_args(&["worktree", "add", "--detach"]));
        arguments.push(path.as_os_str().to_owned());
        arguments.push(tip.into());
        run_slow_git(&repo_root, arguments)?;
        ignore_review_file(&path);
        Ok(path)
    }
}

/// Keeps the file with the comments of a review out of Git, through the ignore
/// list that stays on this machine. Otherwise each finished review would look
/// like a checkout with edits. The review works without it too.
fn ignore_review_file(checkout: &Path) {
    let line = format!("/{}", crate::review_comments::FILE);
    let is_ignored = ["check-ignore", "--quiet", crate::review_comments::FILE];
    if git::succeeds(checkout, is_ignored) {
        return;
    }
    let Ok(list) = git_text(checkout, ["rev-parse", "--git-path", "info/exclude"]) else {
        return;
    };
    let list = checkout.join(list.trim());
    let mut ignored = fs::read_to_string(&list).unwrap_or_default();
    if ignored.lines().any(|ignored| ignored == line) {
        return;
    }
    if !ignored.is_empty() && !ignored.ends_with('\n') {
        ignored.push('\n');
    }
    ignored.push_str(&line);
    ignored.push('\n');
    if let Some(folder) = list.parent() {
        let _ = fs::create_dir_all(folder);
    }
    let _ = fs::write(&list, ignored);
}

pub fn parse_worktree_porcelain(output: &str) -> Vec<PorcelainWorktree> {
    output
        .split("\n\n")
        .filter_map(|block| {
            let mut path = None;
            let mut head = None;
            let mut branch = None;
            let mut detached = false;
            let mut locked = false;
            let mut prunable = false;
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(value));
                } else if let Some(value) = line.strip_prefix("HEAD ") {
                    head = Some(value.to_owned());
                } else if let Some(value) = line.strip_prefix("branch refs/heads/") {
                    branch = Some(value.to_owned());
                } else if line == "detached" {
                    detached = true;
                } else if line == "locked" || line.starts_with("locked ") {
                    locked = true;
                } else if line == "prunable" || line.starts_with("prunable ") {
                    prunable = true;
                }
            }
            Some(PorcelainWorktree {
                path: path?,
                head,
                branch,
                upstream: None,
                detached,
                locked,
                prunable,
            })
        })
        .collect()
}

/// Maps each local branch to the remote branch name it tracks, from
/// `for-each-ref --format=%(refname)%00%(upstream:remotename)%00%(upstream:remoteref)`.
/// Any remote counts; a branch tracking another local branch (remote `.`) or
/// nothing is left out.
pub fn parse_branch_upstreams(output: &str) -> HashMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\0');
            let branch = fields.next()?.strip_prefix("refs/heads/")?;
            let remote = fields.next()?;
            let remote_branch = fields.next()?.strip_prefix("refs/heads/")?;
            (!remote.is_empty() && remote != "." && !remote_branch.is_empty())
                .then(|| (branch.to_owned(), remote_branch.to_owned()))
        })
        .collect()
}

fn canonical_repo(path: &Path) -> WorktreeResult<PathBuf> {
    let path = path.canonicalize()?;
    let root = git_text(&path, ["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(root.trim()).canonicalize()?;
    if root != path {
        return Err(format!(
            "path is not the primary repository root: {}",
            path.display()
        )
        .into());
    }
    Ok(root)
}

fn common_repo_root(worktree: &Path) -> WorktreeResult<PathBuf> {
    let common = git_text(
        worktree,
        ["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    let common = PathBuf::from(common.trim());
    common
        .parent()
        .ok_or_else(|| "git common directory has no parent".into())
        .and_then(|path| path.canonicalize().map_err(Into::into))
}

fn default_branch(repo_root: &Path) -> WorktreeResult<String> {
    match git::default_branch(repo_root) {
        Some(branch) => Ok(branch),
        None => Ok(git_text(repo_root, ["symbolic-ref", "--short", "HEAD"])?
            .trim()
            .to_owned()),
    }
}

/// Creates the parent of a worktree target and resolves it, so the path
/// matches what `git worktree list` reports.
fn with_canonical_parent(path: &Path) -> WorktreeResult<PathBuf> {
    let parent = path.parent().ok_or("worktree target has no parent")?;
    fs::create_dir_all(parent)?;
    Ok(parent
        .canonicalize()?
        .join(path.file_name().ok_or("invalid worktree target")?))
}

/// Whether `branch` is a concise lowercase kebab-case slug, the only shape
/// agtk creates worktrees for.
pub fn is_valid_branch_name(branch: &str) -> bool {
    (1..=120).contains(&branch.len())
        && branch.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || (byte == b'-' && index > 0)
        })
        && !branch.ends_with('-')
        && !branch.contains("--")
}

fn validate_branch(branch: &str) -> WorktreeResult<()> {
    if !is_valid_branch_name(branch) {
        return Err("branch must be a concise lowercase kebab-case slug".into());
    }
    Ok(())
}

fn paths_equal(left: &Path, right: &Path) -> bool {
    left.canonicalize().ok() == right.canonicalize().ok()
}

/// Applies `work` to each item on a few threads and returns the results in
/// item order, or the first item's error. Each worktree costs several git
/// calls, and one after another 32 of them took over four seconds.
fn map_in_parallel<T: Send, R: Send>(
    items: Vec<T>,
    work: impl Fn(T) -> WorktreeResult<R> + Sync,
) -> WorktreeResult<Vec<R>> {
    let threads = thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(1, 8)
        .min(items.len().max(1));
    let queue = Mutex::new(items.into_iter().enumerate());
    let mut results = thread::scope(|scope| {
        let workers = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
                        let Some((index, item)) = next else {
                            return done;
                        };
                        done.push((index, work(item)));
                    }
                })
            })
            .collect::<Vec<_>>();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect::<Vec<_>>()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

fn git_text<'a>(cwd: &Path, args: impl IntoIterator<Item = &'a str>) -> WorktreeResult<String> {
    let output = run_git(cwd, args.into_iter().map(OsString::from).collect())?;
    String::from_utf8(output.stdout).map_err(Into::into)
}

fn git_success<'a>(cwd: &Path, args: impl IntoIterator<Item = &'a str>) -> bool {
    git::succeeds(cwd, args)
}

fn run_git(cwd: &Path, args: Vec<OsString>) -> WorktreeResult<BoundedByteOutput> {
    Ok(git::run_checked(cwd, args)?)
}

/// For git calls that wait on the network or run checkout hooks.
fn run_slow_git(cwd: &Path, args: Vec<OsString>) -> WorktreeResult<BoundedByteOutput> {
    Ok(git::checked(git::run_with_timeout(
        cwd,
        args,
        git::LONG_TIMEOUT,
    )?)?)
}

fn checked_output(mut command: Command) -> WorktreeResult<Output> {
    let output = command.output()?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .to_owned()
            .into())
    }
}

fn os_args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}
