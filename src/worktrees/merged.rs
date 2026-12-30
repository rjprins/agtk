//! Finds out whether a branch's work is in the default branch.
//!
//! A squash merge puts the work there as one new commit, so the branch is no
//! ancestor of the default branch. Azure DevOps and GitHub both offer it, and in
//! a repository that uses it no finished branch would ever count as merged.

use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{WorktreeResult, git_success, git_text, now_millis};
use crate::git;

/// How a branch's work got into the default branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Merge {
    /// Its commits are in there.
    Ancestor,
    /// Its changes are in there, in other commits.
    Squashed,
}

/// Commits merged at a time. A squash commit is mostly among the first ones
/// after the branch last took in the default branch.
const BATCH: usize = 16;

/// The commits to look for a branch's work in: origin's copy of the default
/// branch, and the local branch when that has something of its own. The local one
/// alone is not enough, as it is only as new as the last pull.
pub(super) fn targets(repo_root: &Path, default_branch: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    for branch in [
        git::default_base(repo_root),
        Some(default_branch.to_owned()),
    ]
    .into_iter()
    .flatten()
    {
        let Ok(commit) = git_text(
            repo_root,
            ["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
        ) else {
            continue;
        };
        let commit = commit.trim().to_owned();
        if !targets
            .iter()
            .any(|target| is_ancestor(repo_root, &commit, target))
        {
            targets.push(commit);
        }
    }
    targets
}

/// How the work in `head` got into one of `targets`, or `None` when it is not
/// proven to be there.
pub(super) fn merged_into(repo_root: &Path, head: &str, targets: &[String]) -> Option<Merge> {
    if targets
        .iter()
        .any(|target| is_ancestor(repo_root, head, target))
    {
        return Some(Merge::Ancestor);
    }
    targets
        .iter()
        // A failure, such as a git without `merge-tree --stdin`, proves nothing.
        .any(|target| squashed_into(repo_root, head, target).unwrap_or(false))
        .then_some(Merge::Squashed)
}

fn is_ancestor(repo_root: &Path, commit: &str, target: &str) -> bool {
    git_success(repo_root, ["merge-base", "--is-ancestor", commit, target])
}

/// Whether some commit on the way to `target` already had everything `head`
/// changes: merging `head` into it leaves its files as they are. That commit is
/// the squash merge. `target` itself would not do, because later work on the same
/// lines makes the old branch look different again.
fn squashed_into(repo_root: &Path, head: &str, target: &str) -> WorktreeResult<bool> {
    let base = git_text(repo_root, ["merge-base", target, head])?;
    let base = base.trim();
    let changed = git::run_checked(
        repo_root,
        ["diff", "--name-only", "-z", "--no-renames", base, head],
    )?
    .stdout;
    let changed = String::from_utf8(changed)?;
    let paths = changed
        .split('\0')
        .filter(|path| !path.is_empty())
        .collect::<Vec<_>>();
    if paths.is_empty() {
        return Ok(true);
    }
    let range = format!("{base}..{target}");
    let mut arguments = vec![
        "--literal-pathspecs",
        "log",
        "--first-parent",
        "--reverse",
        "--format=%H %T",
        &range,
        "--",
    ];
    arguments.extend(paths);
    let log = git_text(repo_root, arguments)?;
    let commits = log
        .lines()
        .filter_map(|line| line.split_once(' '))
        .collect::<Vec<_>>();
    if commits.is_empty() {
        return Ok(false);
    }
    let scratch = ScratchObjects::new(repo_root)?;
    for batch in commits.chunks(BATCH) {
        if scratch.any_unchanged_by(repo_root, head, batch)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A place for the files that trial merges write, so that they do not pile up in
/// the repository. Git reads the repository's own objects through it.
struct ScratchObjects {
    path: PathBuf,
}

impl ScratchObjects {
    fn new(repo_root: &Path) -> WorktreeResult<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let objects = git_text(
            repo_root,
            [
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
        )?;
        let path = std::env::temp_dir().join(format!(
            "agtk-merge-{}-{}-{}",
            std::process::id(),
            now_millis(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let scratch = Self { path };
        fs::create_dir(scratch.path.join("info"))?;
        fs::write(scratch.path.join("info/alternates"), objects)?;
        Ok(scratch)
    }

    /// Whether merging `head` into one of `commits`, each with its tree, gives
    /// that same tree.
    fn any_unchanged_by(
        &self,
        repo_root: &Path,
        head: &str,
        commits: &[(&str, &str)],
    ) -> WorktreeResult<bool> {
        let input = self.path.join("merges");
        let mut file = File::create(&input)?;
        for (commit, _) in commits {
            writeln!(file, "{commit} {head}")?;
        }
        drop(file);
        let mut command = git::command(repo_root);
        command
            .args(["merge-tree", "--write-tree", "--stdin", "-z"])
            .args(["--no-messages", "--name-only"])
            .env("GIT_OBJECT_DIRECTORY", &self.path);
        let output = git::checked(git::output_from(
            File::open(&input)?.into(),
            command,
            git::TIMEOUT,
            git::OUTPUT_LIMIT,
        )?)?;
        Ok(clean_merges(&output.stdout)
            .zip(commits)
            .any(|(merged, (_, tree))| merged == Some(tree.as_bytes())))
    }
}

impl Drop for ScratchObjects {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The resulting tree of each merge in the output of `git merge-tree --stdin -z
/// --name-only --no-messages`, or `None` for one with conflicts. A merge is its
/// status, its tree, the files in conflict and an empty field.
fn clean_merges(output: &[u8]) -> impl Iterator<Item = Option<&[u8]>> {
    let mut fields = output.split(|byte| *byte == 0);
    std::iter::from_fn(move || {
        let status = fields.next().filter(|status| !status.is_empty())?;
        let tree = fields.next()?;
        fields.by_ref().find(|field| field.is_empty());
        Some((status == b"1").then_some(tree))
    })
}

#[cfg(test)]
mod tests {
    use super::clean_merges;

    #[test]
    fn a_merge_with_conflicts_has_no_tree_and_does_not_shift_the_next() {
        let output = b"1\0aaa\0\x000\0bbb\0src/a.rs\0src/b.rs\0\x001\0ccc\0\0";
        assert_eq!(
            clean_merges(output).collect::<Vec<_>>(),
            [Some(&b"aaa"[..]), None, Some(&b"ccc"[..])]
        );
        assert_eq!(clean_merges(b"").count(), 0);
    }
}
