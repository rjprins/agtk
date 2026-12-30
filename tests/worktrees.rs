use std::fs;
use std::path::Path;
use std::process::Command;

use agtk::worktrees::{
    DeleteBranch, ReapClass, ReapRequest, WorktreeManager, WorktreeState, is_valid_branch_name,
    parse_branch_upstreams, parse_worktree_porcelain,
};

#[test]
fn porcelain_parser_preserves_detached_locked_and_prunable_flags() {
    let parsed = parse_worktree_porcelain(
        "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /repo-pr-1\nHEAD def\ndetached\nlocked reason\nprunable stale\n\n",
    );

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].branch.as_deref(), Some("main"));
    assert!(parsed[1].detached);
    assert!(parsed[1].locked);
    assert!(parsed[1].prunable);
}

#[test]
fn linked_worktree_paths_include_every_checkout_without_status_scanning() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let extra = fixture.root().parent().unwrap().join("demo-extra");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "extra-work",
            extra.to_str().unwrap(),
            "main",
        ],
    );

    let paths = manager.linked_paths(fixture.root()).unwrap();

    assert_eq!(paths, vec![fixture.root().to_path_buf(), extra]);
}

#[test]
fn linked_worktrees_report_each_checkout_branch() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let extra = fixture.root().parent().unwrap().join("demo-linked-branch");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "linked-work",
            extra.to_str().unwrap(),
            "main",
        ],
    );

    let worktrees = manager.linked_worktrees(fixture.root()).unwrap();

    let branches = worktrees
        .iter()
        .map(|worktree| (worktree.path.clone(), worktree.branch.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        branches,
        vec![
            (fixture.root().to_path_buf(), Some("main".to_owned())),
            (extra, Some("linked-work".to_owned())),
        ]
    );
}

#[test]
fn branch_upstreams_strip_any_remote_and_skip_local_or_missing_upstreams() {
    let upstreams = parse_branch_upstreams(
        "refs/heads/main\0origin\0refs/heads/main\n\
         refs/heads/trade-data\0origin\0refs/heads/feat/trade_data\n\
         refs/heads/fork-work\0fork\0refs/heads/feat/fork\n\
         refs/heads/local-only\0\0\n\
         refs/heads/on-main\0.\0refs/heads/main\n",
    );
    assert_eq!(upstreams.get("main").map(String::as_str), Some("main"));
    assert_eq!(
        upstreams.get("trade-data").map(String::as_str),
        Some("feat/trade_data")
    );
    assert_eq!(
        upstreams.get("fork-work").map(String::as_str),
        Some("feat/fork")
    );
    assert_eq!(upstreams.get("local-only"), None);
    assert_eq!(upstreams.get("on-main"), None);
}

#[test]
fn linked_worktrees_report_the_remote_branch_each_checkout_tracks() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let remote = fixture.root().parent().unwrap().join("remote.git");
    git(
        fixture.root(),
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        fixture.root(),
        &["remote", "add", "upstream", remote.to_str().unwrap()],
    );
    git(
        fixture.root(),
        &["push", "upstream", "main:feat/trade_data"],
    );
    let tracking = fixture.root().parent().unwrap().join("demo-tracking");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "--track",
            "-b",
            "trade-data",
            tracking.to_str().unwrap(),
            "upstream/feat/trade_data",
        ],
    );
    let untracked = fixture.root().parent().unwrap().join("demo-untracked");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "local-only",
            untracked.to_str().unwrap(),
            "main",
        ],
    );

    let worktrees = manager.linked_worktrees(fixture.root()).unwrap();

    let upstream_of = |path: &Path| {
        worktrees
            .iter()
            .find(|worktree| worktree.path == path)
            .unwrap()
            .upstream
            .clone()
    };
    assert_eq!(upstream_of(&tracking), Some("feat/trade_data".to_owned()));
    assert_eq!(upstream_of(&untracked), None);
    assert_eq!(upstream_of(fixture.root()), None);
}

#[test]
fn inspection_and_reaping_ignore_missing_sibling_worktrees() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let created = manager
        .create(
            fixture.root(),
            "keep-checking",
            Some("main"),
            "close preview",
        )
        .unwrap();
    fs::write(created.path.join("notes.txt"), "keep in attic\n").unwrap();
    let missing = manager
        .create(fixture.root(), "missing", Some("main"), "stale checkout")
        .unwrap();
    let expected = manager
        .list(fixture.root(), &[])
        .unwrap()
        .worktrees
        .into_iter()
        .find(|row| row.path == created.path)
        .unwrap();
    fs::remove_dir_all(&missing.path).unwrap();
    assert!(
        manager
            .linked_worktrees(fixture.root())
            .unwrap()
            .iter()
            .any(|row| row.path == missing.path && row.prunable)
    );

    // Session paths can reach the checkout through a symlink.
    let alias = fixture.root().parent().unwrap().join("alias");
    std::os::unix::fs::symlink(&created.path, &alias).unwrap();
    let preview = manager
        .inspect(fixture.root(), &alias, &[])
        .unwrap()
        .unwrap();
    assert_eq!(preview, expected);
    assert!(preview.dirty);
    assert!(!preview.is_primary);
    let live = manager
        .inspect(fixture.root(), &alias, std::slice::from_ref(&alias))
        .unwrap()
        .unwrap();
    assert_eq!(live.live_session_count, 1);
    assert!(manager.inspect(fixture.root(), &missing.path, &[]).is_err());

    let result = manager
        .reap(
            ReapRequest {
                path: preview.path,
                expected_head: preview.head.unwrap(),
                expected_status_hash: preview.status_hash,
                delete_branch: DeleteBranch::Never,
                confirmed: true,
            },
            &[],
        )
        .unwrap();
    assert!(result.ok, "{:?}", result.reason);
    assert!(result.salvage_path.unwrap().is_file());
    assert!(!created.path.exists());
    assert!(fixture.root().exists());
}

#[test]
fn inspection_only_returns_registered_worktree_roots() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let primary = manager
        .inspect(fixture.root(), fixture.root(), &[])
        .unwrap()
        .unwrap();
    assert!(primary.is_primary);

    let nested = fixture.root().join("nested");
    fs::create_dir(&nested).unwrap();
    assert!(
        manager
            .inspect(fixture.root(), &nested, &[])
            .unwrap()
            .is_none()
    );
    let other = Repository::new();
    assert!(
        manager
            .inspect(fixture.root(), other.root(), &[])
            .unwrap()
            .is_none()
    );
}

#[test]
fn status_hash_follows_contents_around_deleted_and_oddly_named_files() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let root = fixture.root();
    // A deleted tracked file sits between the others and takes the index fallback.
    fs::remove_file(root.join("README.md")).unwrap();
    for (name, content) in [
        ("\"quoted", "q"),
        ("a.txt", "a"),
        ("b.txt", "b"),
        ("new\nline", "n"),
    ] {
        fs::write(root.join(name), content).unwrap();
    }
    let hash = || {
        manager.list(root, &[]).unwrap().worktrees[0]
            .status_hash
            .clone()
    };
    let first = hash();
    assert_eq!(hash(), first);

    // Status lines for untracked files carry no content, so only the file hashes see these.
    fs::write(root.join("b.txt"), "B").unwrap();
    let second = hash();
    assert_ne!(second, first);
    fs::write(root.join("new\nline"), "N").unwrap();
    assert_ne!(hash(), second);
}

#[test]
fn worktree_root_resolves_nested_directories_in_linked_checkouts() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let extra = fixture.root().parent().unwrap().join("demo-nested-extra");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "nested-work",
            extra.to_str().unwrap(),
            "main",
        ],
    );
    let nested = extra.join("src/deep");
    fs::create_dir_all(&nested).unwrap();

    assert_eq!(manager.worktree_root(&nested).unwrap(), extra);
    assert_eq!(manager.repository_root(&nested).unwrap(), fixture.root());

    let location = manager.resolve_session_location(&nested, &[]);
    assert_eq!(location.cwd, nested);
    assert_eq!(location.project_root, fixture.root());
    assert_eq!(location.worktree_path, Some(extra));
}

#[test]
fn git_repository_ownership_takes_precedence_over_known_parent_projects() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let parent = fixture.root().parent().unwrap().to_path_buf();
    let linked = parent.join("demo-linked");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "linked-work",
            linked.to_str().unwrap(),
            "main",
        ],
    );
    let nested = linked.join("src/deep");
    fs::create_dir_all(&nested).unwrap();
    let known = [parent, fixture.root().to_path_buf()];

    for (cwd, checkout) in [
        (fixture.root(), fixture.root()),
        (nested.as_path(), linked.as_path()),
    ] {
        let location = manager.resolve_session_location(cwd, &known);

        assert_eq!(location.project_root, fixture.root());
        assert_eq!(location.worktree_path.as_deref(), Some(checkout));
    }
}

#[test]
fn branch_for_worktree_resolves_the_checked_out_branch() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let extra = fixture.root().parent().unwrap().join("demo-branch-extra");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "pr-feature",
            extra.to_str().unwrap(),
            "main",
        ],
    );

    assert_eq!(
        manager.branch_for_worktree(&extra).unwrap().as_deref(),
        Some("pr-feature")
    );
}

#[test]
fn branch_for_path_in_repo_resolves_a_file_in_another_worktree() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let extra = fixture.root().parent().unwrap().join("demo-edited-extra");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "edited-feature",
            extra.to_str().unwrap(),
            "main",
        ],
    );
    let edited = extra.join("src/edited.rs");
    fs::create_dir_all(edited.parent().unwrap()).unwrap();
    fs::write(&edited, "changed").unwrap();

    assert_eq!(
        manager
            .branch_for_path_in_repo(fixture.root(), &edited)
            .unwrap()
            .as_deref(),
        Some("edited-feature")
    );
}

#[test]
fn create_records_purpose_and_base_and_groups_worktrees_by_repository_under_home() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());

    let created = manager
        .create(
            fixture.root(),
            "native-feature",
            Some("main"),
            "test native worktree creation",
        )
        .expect("create worktree");

    assert_eq!(
        created.path,
        fixture.home().join("worktrees/demo/native-feature")
    );
    assert_eq!(
        git(
            fixture.root(),
            &["config", "--get", "branch.native-feature.description"]
        )
        .trim(),
        "test native worktree creation"
    );
    assert_eq!(
        git(
            fixture.root(),
            &["config", "--get", "branch.native-feature.agtk-base-branch"]
        )
        .trim(),
        "main"
    );
    assert_eq!(created.branch.as_deref(), Some("native-feature"));
}

#[test]
fn base_branch_choices_start_with_origins_default_branch() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    git(fixture.root(), &["branch", "feature/base"]);
    assert_eq!(
        manager.branch_names(fixture.root()).unwrap(),
        ["main", "feature/base"],
        "without a remote there is no origin/main to offer"
    );

    git(fixture.root(), &["branch", "-m", "main", "master"]);
    let clone = fixture.root().parent().unwrap().join("clone");
    git(
        fixture.root(),
        &[
            "clone",
            "-q",
            fixture.root().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["branch", "--no-track", "zebra", "origin/master"]);
    git(&clone, &["branch", "--no-track", "apple", "origin/master"]);
    let branches = manager.branch_names(&clone).unwrap();
    assert_eq!(
        branches,
        [
            "origin/master",
            "master",
            "apple",
            "origin/feature/base",
            "zebra"
        ]
    );
    for (index, base) in branches.iter().enumerate() {
        manager
            .create(&clone, &format!("from-{index}"), Some(base), "try a base")
            .unwrap_or_else(|error| panic!("{base} is offered but does not work: {error}"));
    }
}

#[test]
fn a_new_branch_from_a_remote_base_tracks_nothing_until_pushed() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let clone = fixture.root().parent().unwrap().join("clone");
    git(fixture.root(), &["branch", "feature/base"]);
    git(
        fixture.root(),
        &[
            "clone",
            "-q",
            fixture.root().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );

    let created = manager
        .create(&clone, "stacked-work", Some("origin/feature/base"), "stack")
        .expect("create worktree");

    assert!(
        git(
            &clone,
            &["config", "--get-regexp", "^branch\\.stacked-work\\."]
        )
        .lines()
        .all(|line| !line.starts_with("branch.stacked-work.remote")
            && !line.starts_with("branch.stacked-work.merge")),
        "a new branch must not track its base"
    );
    assert_eq!(
        git(
            &clone,
            &["config", "--get", "branch.stacked-work.agtk-base-branch"]
        )
        .trim(),
        "origin/feature/base"
    );
    let worktree = manager
        .linked_worktrees(&clone)
        .unwrap()
        .into_iter()
        .find(|worktree| worktree.path == created.path)
        .expect("listed worktree");
    assert_eq!(worktree.upstream, None);
}

#[test]
fn configured_templates_place_worktrees_and_reviews_alike() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());

    git(
        fixture.root(),
        &["config", "agtk.worktreeTemplate", "../{repo-name}-{branch}"],
    );
    let layout = manager.layout(fixture.root()).unwrap();
    let parent = fixture.root().parent().unwrap();
    assert_eq!(layout.path_for("topic").unwrap(), parent.join("demo-topic"));
    assert_eq!(layout.review_path(9).unwrap(), parent.join("demo-pr-9"));

    git(
        fixture.root(),
        &["config", "agtk.worktreeTemplate", "~/src/{branch}"],
    );
    let created = manager
        .create(fixture.root(), "tilde-work", Some("main"), "tilde template")
        .unwrap();
    assert_eq!(created.path, fixture.home().join("src/tilde-work"));
    let inventory = manager.list(fixture.root(), &[]).unwrap();
    let listed = inventory
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    assert!(!listed.off_convention);
}

#[test]
fn pr_branch_checkout_reuses_local_work_without_resetting_it() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    git(fixture.root(), &["branch", "feature/Local-Work"]);
    let path = manager
        .checkout_branch(fixture.root(), "feature/Local-Work")
        .unwrap();
    assert_eq!(
        path,
        fixture.home().join("worktrees/demo/feature-Local-Work")
    );
    assert_eq!(
        manager.branch_for_worktree(&path).unwrap().as_deref(),
        Some("feature/Local-Work")
    );
    fs::write(path.join("README.md"), "local edits\n").unwrap();
    assert_eq!(
        manager
            .checkout_branch(fixture.root(), "feature/Local-Work")
            .unwrap(),
        path
    );
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "local edits\n"
    );
    assert_eq!(
        manager.checkout_branch(fixture.root(), "main").unwrap(),
        fixture.root()
    );
}

#[test]
fn pr_branch_checkout_fetches_a_remote_branch_and_tracks_it() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let clone = fixture.root().parent().unwrap().join("clone");
    git(
        fixture.root(),
        &[
            "clone",
            "-q",
            fixture.root().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    // The PR branch is created after cloning, so there is no cached remote ref.
    git(&clone, &["remote", "set-branches", "origin", "main"]);
    git(fixture.root(), &["checkout", "-q", "-b", "feature/remote"]);
    fs::write(fixture.root().join("remote.txt"), "PR contents\n").unwrap();
    git(fixture.root(), &["add", "remote.txt"]);
    git(fixture.root(), &["commit", "-qm", "PR branch"]);
    let path = manager.checkout_branch(&clone, "feature/remote").unwrap();
    assert_eq!(
        fs::read_to_string(path.join("remote.txt")).unwrap(),
        "PR contents\n"
    );
    assert_eq!(
        git(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]).trim(),
        "origin/feature/remote"
    );
    assert_eq!(
        manager.branch_for_worktree(&path).unwrap().as_deref(),
        Some("feature/remote")
    );
}

#[test]
fn new_branch_names_must_be_lowercase_kebab_case() {
    for branch in ["fix-login", "work-1760000000", "a", "v2-api"] {
        assert!(is_valid_branch_name(branch), "{branch}");
    }
    for branch in [
        "",
        "Fix-login",
        "fix login",
        "fix_login",
        "feature/login",
        "-fix",
        "fix-",
        "fix--login",
        &"a".repeat(121),
    ] {
        assert!(!is_valid_branch_name(branch), "{branch}");
    }
}

#[test]
fn pr_branch_checkout_refuses_invalid_names_and_occupied_paths() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    for branch in ["", "--detach", "@{-1}", "feature/../main"] {
        assert!(
            manager.checkout_branch(fixture.root(), branch).is_err(),
            "{branch}"
        );
    }
    git(fixture.root(), &["branch", "feature/taken"]);
    let path = manager
        .layout(fixture.root())
        .unwrap()
        .path_for("feature/taken")
        .unwrap();
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("keep.txt"), "keep").unwrap();
    assert!(
        manager
            .checkout_branch(fixture.root(), "feature/taken")
            .is_err()
    );
    assert_eq!(fs::read_to_string(path.join("keep.txt")).unwrap(), "keep");
}

#[test]
fn review_checkout_is_a_detached_pr_worktree_that_follows_the_source_tip() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    git(fixture.root(), &["checkout", "-q", "-b", "feature/topic"]);
    fs::write(fixture.root().join("topic.txt"), "one\n").unwrap();
    git(fixture.root(), &["add", "topic.txt"]);
    git(fixture.root(), &["commit", "-q", "-m", "topic one"]);
    let first = git(fixture.root(), &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let clone = fixture.root().parent().unwrap().join("clone");
    git(
        fixture.root(),
        &[
            "clone",
            "-q",
            fixture.root().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let clone = clone.canonicalize().unwrap();

    let path = manager
        .review_checkout(&clone, 42, "feature/topic")
        .expect("create review checkout");

    assert_eq!(path, fixture.home().join("worktrees/clone/pr-42"));
    assert_eq!(git(&path, &["rev-parse", "HEAD"]).trim(), first);
    assert!(manager.branch_for_worktree(&path).unwrap().is_none());
    let state = manager.list(&clone, &[]).unwrap();
    let review = state.worktrees.iter().find(|w| w.path == path).unwrap();
    assert_eq!(review.state, WorktreeState::Review);

    // Notes from an earlier review survive, while the checkout follows new pushes.
    fs::write(path.join("REVIEW.md"), "notes\n").unwrap();
    // The comments for agtk are no edits.
    fs::write(path.join("REVIEW.json"), "{}\n").unwrap();
    let status = git(&path, &["status", "--porcelain"]);
    assert!(!status.contains("REVIEW.json"), "{status}");
    fs::write(fixture.root().join("topic.txt"), "two\n").unwrap();
    git(fixture.root(), &["commit", "-q", "-am", "topic two"]);
    let second = git(fixture.root(), &["rev-parse", "HEAD"])
        .trim()
        .to_owned();

    let again = manager
        .review_checkout(&clone, 42, "feature/topic")
        .unwrap();

    assert_eq!(again, path);
    assert_eq!(git(&path, &["rev-parse", "HEAD"]).trim(), second);
    assert!(path.join("REVIEW.md").exists());
    let ignored = fs::read_to_string(clone.join(".git/info/exclude")).unwrap();
    let count = ignored.lines().filter(|line| *line == "/REVIEW.json");
    assert_eq!(count.count(), 1);

    // Edits to tracked files pin the checkout where it is.
    fs::write(path.join("topic.txt"), "edited\n").unwrap();
    fs::write(fixture.root().join("topic.txt"), "three\n").unwrap();
    git(fixture.root(), &["commit", "-q", "-am", "topic three"]);

    manager
        .review_checkout(&clone, 42, "feature/topic")
        .unwrap();

    assert_eq!(git(&path, &["rev-parse", "HEAD"]).trim(), second);
}

#[test]
fn review_checkout_runs_no_hooks_from_the_pull_request() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let marker = fixture.root().parent().unwrap().join("hook-ran");
    git(fixture.root(), &["checkout", "-q", "-b", "feature/hook"]);
    fs::create_dir(fixture.root().join(".hooks")).unwrap();
    let hook = fixture.root().join(".hooks/post-checkout");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    git(fixture.root(), &["add", ".hooks"]);
    git(fixture.root(), &["commit", "-q", "-m", "add hook"]);
    let clone = fixture.root().parent().unwrap().join("clone");
    git(
        fixture.root(),
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--branch",
            "main",
            fixture.root().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    // Like husky: hooks live in the tree, and git finds them relative to the checkout.
    git(&clone, &["config", "core.hooksPath", ".hooks"]);
    let clone = clone.canonicalize().unwrap();

    manager
        .review_checkout(&clone, 7, "feature/hook")
        .expect("create review checkout");
    assert!(!marker.exists(), "post-checkout hook ran on worktree add");

    manager
        .review_checkout(&clone, 7, "feature/hook")
        .expect("move review checkout");
    assert!(!marker.exists(), "post-checkout hook ran on checkout");

    manager
        .checkout_branch(&clone, "feature/hook")
        .expect("create regular PR branch checkout");
    assert!(
        !marker.exists(),
        "post-checkout hook ran on PR branch checkout"
    );
}

#[test]
fn inventory_distinguishes_live_upstream_and_gone_upstream() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());

    let open = manager
        .create(fixture.root(), "open-work", Some("main"), "open upstream")
        .unwrap();
    fs::write(open.path.join("open.txt"), "open\n").unwrap();
    git(&open.path, &["add", "open.txt"]);
    git_at(&open.path, &["commit", "-m", "open work"]);
    git(fixture.root(), &["remote", "add", "origin", "."]);
    let open_head = git(&open.path, &["rev-parse", "HEAD"]);
    git(
        fixture.root(),
        &[
            "update-ref",
            "refs/remotes/origin/open-work",
            open_head.trim(),
        ],
    );
    git(
        fixture.root(),
        &["config", "branch.open-work.remote", "origin"],
    );
    git(
        fixture.root(),
        &["config", "branch.open-work.merge", "refs/heads/open-work"],
    );

    let gone = manager
        .create(fixture.root(), "gone-work", Some("main"), "gone upstream")
        .unwrap();
    fs::write(gone.path.join("gone.txt"), "gone\n").unwrap();
    git(&gone.path, &["add", "gone.txt"]);
    git_at(&gone.path, &["commit", "-m", "gone work"]);
    git(
        fixture.root(),
        &["config", "branch.gone-work.remote", "origin"],
    );
    git(
        fixture.root(),
        &["config", "branch.gone-work.merge", "refs/heads/gone-work"],
    );

    let stale = manager
        .create(
            fixture.root(),
            "stale-work",
            Some("main"),
            "old remote work",
        )
        .unwrap();
    fs::write(stale.path.join("stale.txt"), "stale\n").unwrap();
    git(&stale.path, &["add", "stale.txt"]);
    git_at(&stale.path, &["commit", "-m", "stale work"]);
    let stale_head = git(&stale.path, &["rev-parse", "HEAD"]);
    git(
        fixture.root(),
        &[
            "update-ref",
            "refs/remotes/origin/stale-work",
            stale_head.trim(),
        ],
    );

    let inventory = manager.list(fixture.root(), &[]).unwrap();
    let find = |path: &Path| {
        inventory
            .worktrees
            .iter()
            .find(|worktree| worktree.path == path)
            .unwrap()
    };
    assert_eq!(find(&open.path).state, WorktreeState::Open);
    assert_eq!(find(&open.path).evidence, "upstream configured");
    assert_eq!(find(&gone.path).state, WorktreeState::Merged);
    assert_eq!(find(&gone.path).reap_class, Some(ReapClass::Check));
    assert_eq!(find(&gone.path).evidence, "upstream gone, merge unproven");
    assert_eq!(find(&stale.path).state, WorktreeState::Stale);
    assert_eq!(find(&stale.path).evidence, "idle for at least 14 days");
}

/// A worktree whose branch was pushed, and whose branch on origin is gone.
fn finished_branch(fixture: &Repository, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let created = manager
        .create(fixture.root(), name, Some("main"), "finished work")
        .unwrap();
    for (file, content) in files {
        fs::write(created.path.join(file), content).unwrap();
        git(&created.path, &["add", file]);
        git_at(&created.path, &["commit", "-m", &format!("add {file}")]);
    }
    let merge = format!("refs/heads/{name}");
    for (key, value) in [("remote", "origin"), ("merge", merge.as_str())] {
        git(
            fixture.root(),
            &["config", &format!("branch.{name}.{key}"), value],
        );
    }
    created.path
}

fn commit_on_main(fixture: &Repository, file: &str, content: &str) {
    fs::write(fixture.root().join(file), content).unwrap();
    git(fixture.root(), &["add", file]);
    git(fixture.root(), &["commit", "-m", &format!("change {file}")]);
}

fn squash_merge(fixture: &Repository, branch: &str) {
    git(fixture.root(), &["merge", "--squash", branch]);
    git(
        fixture.root(),
        &["commit", "-m", &format!("Merged {branch}")],
    );
}

#[test]
fn a_squash_merge_counts_as_merged_also_after_later_work_on_the_same_lines() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let path = finished_branch(
        &fixture,
        "squashed",
        &[("a.txt", "one\ntwo\n"), ("b.txt", "b\n")],
    );
    let find = || {
        let inventory = manager.list(fixture.root(), &[]).unwrap();
        inventory
            .worktrees
            .into_iter()
            .find(|worktree| worktree.path == path)
            .unwrap()
    };

    // The same file with other content is no merge.
    commit_on_main(&fixture, "a.txt", "one\n");
    assert_eq!(find().evidence, "upstream gone, merge unproven");
    assert_eq!(find().reap_class, Some(ReapClass::Check));
    git(fixture.root(), &["reset", "--hard", "HEAD~1"]);

    commit_on_main(&fixture, "before.txt", "before\n");
    squash_merge(&fixture, "squashed");
    // From here on, merging the branch would conflict.
    commit_on_main(&fixture, "a.txt", "something else\n");
    let objects = git(fixture.root(), &["count-objects", "-v"]);
    let row = find();
    assert_eq!(
        row.evidence,
        "upstream gone, squash-merged into default branch"
    );
    assert_eq!(row.state, WorktreeState::Merged);
    assert_eq!(row.reap_class, Some(ReapClass::Safe));
    assert_eq!(
        git(fixture.root(), &["count-objects", "-v"]),
        objects,
        "looking for the merge left objects in the repository"
    );

    let result = manager
        .reap(
            ReapRequest {
                path: path.clone(),
                expected_head: row.head.unwrap(),
                expected_status_hash: row.status_hash,
                delete_branch: DeleteBranch::Auto,
                confirmed: false,
            },
            &[],
        )
        .unwrap();
    assert!(result.branch_deleted, "{:?}", result.reason);
    assert!(result.attic_tag.is_some());
}

#[test]
fn work_after_a_squash_merge_keeps_the_branch_unproven() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let path = finished_branch(&fixture, "went-on", &[("a.txt", "a\n")]);
    squash_merge(&fixture, "went-on");
    fs::write(path.join("later.txt"), "not merged\n").unwrap();
    git(&path, &["add", "later.txt"]);
    git_at(&path, &["commit", "-m", "later work"]);

    let row = manager
        .inspect(fixture.root(), &path, &[])
        .unwrap()
        .unwrap();
    assert_eq!(row.evidence, "upstream gone, merge unproven");
    let result = manager
        .reap(
            ReapRequest {
                path,
                expected_head: row.head.unwrap(),
                expected_status_hash: row.status_hash,
                delete_branch: DeleteBranch::Auto,
                confirmed: false,
            },
            &[],
        )
        .unwrap();
    assert!(!result.branch_deleted);
}

#[test]
fn a_merge_that_only_origin_has_counts_before_the_local_branch_is_pulled() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let squashed = finished_branch(&fixture, "squashed", &[("a.txt", "a\n")]);
    let merged = finished_branch(&fixture, "merged", &[("b.txt", "b\n")]);
    squash_merge(&fixture, "squashed");
    git(fixture.root(), &["merge", "--no-ff", "merged"]);
    git(
        fixture.root(),
        &["update-ref", "refs/remotes/origin/main", "main"],
    );
    git(
        fixture.root(),
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    git(fixture.root(), &["reset", "--hard", "HEAD~2"]);

    let inventory = manager.list(fixture.root(), &[]).unwrap();
    let evidence = |path: &Path| {
        let row = inventory.worktrees.iter().find(|row| row.path == path);
        row.unwrap().evidence.clone()
    };
    assert_eq!(
        evidence(&squashed),
        "upstream gone, squash-merged into default branch"
    );
    assert_eq!(
        evidence(&merged),
        "upstream gone, merged into default branch"
    );
}

#[test]
fn inventory_covers_active_review_ephemeral_unknown_and_path_overlays() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let parent = fixture.root().parent().unwrap();
    let active = parent.join("odd-active-location");
    let review = parent.join("pr-42-checkout");
    let unknown = parent.join("bisect-checkout");
    let ephemeral = parent.join(".claude/worktrees/quick-fix");
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "active-work",
            active.to_str().unwrap(),
            "main",
        ],
    );
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "--detach",
            review.to_str().unwrap(),
            "main",
        ],
    );
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "--detach",
            unknown.to_str().unwrap(),
            "main",
        ],
    );
    git(
        fixture.root(),
        &[
            "worktree",
            "add",
            "-b",
            "quick-fix",
            ephemeral.to_str().unwrap(),
            "main",
        ],
    );

    let inventory = manager
        .list(fixture.root(), std::slice::from_ref(&active))
        .unwrap();
    let find = |path: &Path| {
        inventory
            .worktrees
            .iter()
            .find(|worktree| worktree.path == path)
            .unwrap()
    };
    assert_eq!(find(&active).state, WorktreeState::Active);
    assert_eq!(find(&active).evidence, "live session");
    assert!(find(&active).drifted);
    assert!(find(&active).off_convention);
    assert_eq!(find(&review).state, WorktreeState::Review);
    assert_eq!(find(&unknown).state, WorktreeState::Unknown);
    assert_eq!(find(&ephemeral).state, WorktreeState::Ephemeral);
}

#[test]
fn reap_aborts_on_drift_then_salvages_and_attic_tags_dirty_work() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let created = manager
        .create(
            fixture.root(),
            "discard-me",
            Some("main"),
            "exercise guarded reap",
        )
        .unwrap();
    fs::write(created.path.join("feature.txt"), "local commit\n").unwrap();
    git(&created.path, &["add", "feature.txt"]);
    git_at(&created.path, &["commit", "-m", "local work"]);
    fs::write(created.path.join("untracked.txt"), "recover me\n").unwrap();
    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    assert_eq!(worktree.state, WorktreeState::LocalOnly);
    assert!(worktree.dirty);

    let refused = manager.reap(
        ReapRequest {
            path: created.path.clone(),
            expected_head: worktree.head.clone().unwrap(),
            expected_status_hash: worktree.status_hash.clone(),
            delete_branch: DeleteBranch::Force,
            confirmed: false,
        },
        &[],
    );
    assert!(refused.unwrap_err().to_string().contains("LocalOnly"));
    assert!(created.path.exists());

    git(
        fixture.root(),
        &["config", "branch.discard-me.remote", "origin"],
    );
    git(
        fixture.root(),
        &["config", "branch.discard-me.merge", "refs/heads/discard-me"],
    );
    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    assert_eq!(worktree.state, WorktreeState::Merged);
    assert_eq!(worktree.reap_class, Some(ReapClass::Check));

    let moved = manager
        .reap(
            ReapRequest {
                path: created.path.clone(),
                expected_head: "wrong".to_owned(),
                expected_status_hash: worktree.status_hash.clone(),
                delete_branch: DeleteBranch::Force,
                confirmed: false,
            },
            &[],
        )
        .expect("guarded result");
    assert!(moved.aborted);
    assert!(created.path.exists());

    fs::write(
        created.path.join("untracked.txt"),
        "newer recoverable content\n",
    )
    .unwrap();
    let drifted = manager
        .reap(
            ReapRequest {
                path: created.path.clone(),
                expected_head: worktree.head.clone().unwrap(),
                expected_status_hash: worktree.status_hash.clone(),
                delete_branch: DeleteBranch::Force,
                confirmed: false,
            },
            &[],
        )
        .expect("content drift result");
    assert!(drifted.aborted);
    assert!(created.path.exists());

    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();

    let result = manager
        .reap(
            ReapRequest {
                path: created.path.clone(),
                expected_head: worktree.head.clone().unwrap(),
                expected_status_hash: worktree.status_hash.clone(),
                delete_branch: DeleteBranch::Force,
                confirmed: false,
            },
            &[],
        )
        .expect("reap worktree");
    assert!(result.ok);
    assert!(!created.path.exists());
    assert!(result.salvage_path.as_ref().unwrap().exists());
    let attic_tag = result.attic_tag.as_ref().unwrap();
    assert_eq!(
        git(fixture.root(), &["tag", "-l", attic_tag]).trim(),
        attic_tag
    );
    assert!(result.branch_deleted);
}

#[test]
fn a_confirmed_reap_removes_an_active_worktree_but_keeps_its_branch_unless_forced() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let created = manager
        .create(
            fixture.root(),
            "closing",
            Some("main"),
            "exercise confirmed reap",
        )
        .unwrap();
    fs::write(created.path.join("feature.txt"), "local commit\n").unwrap();
    git(&created.path, &["add", "feature.txt"]);
    git(&created.path, &["commit", "-m", "fresh work"]);
    fs::write(created.path.join("untracked.txt"), "recover me\n").unwrap();
    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    assert_eq!(worktree.state, WorktreeState::Active);
    assert_eq!(worktree.reap_class, None);
    let request = ReapRequest {
        path: created.path.clone(),
        expected_head: worktree.head.clone().unwrap(),
        expected_status_hash: worktree.status_hash.clone(),
        delete_branch: DeleteBranch::Never,
        confirmed: false,
    };

    let refused = manager.reap(request.clone(), &[]);
    assert!(refused.unwrap_err().to_string().contains("Active"));
    assert!(created.path.exists());

    let live = manager.reap(
        ReapRequest {
            confirmed: true,
            ..request.clone()
        },
        std::slice::from_ref(&created.path),
    );
    assert!(live.unwrap_err().to_string().contains("live sessions"));

    let kept = manager
        .reap(
            ReapRequest {
                confirmed: true,
                ..request.clone()
            },
            &[],
        )
        .expect("confirmed reap");
    assert!(kept.ok, "{:?}", kept.reason);
    assert!(!created.path.exists());
    assert!(!kept.branch_deleted);
    assert!(kept.salvage_path.as_ref().unwrap().exists());
    assert!(git(fixture.root(), &["branch", "--list", "closing"]).contains("closing"));

    let created = manager
        .create(
            fixture.root(),
            "closing-forced",
            Some("main"),
            "exercise forced delete",
        )
        .unwrap();
    fs::write(created.path.join("feature.txt"), "local commit\n").unwrap();
    git(&created.path, &["add", "feature.txt"]);
    git(&created.path, &["commit", "-m", "fresh work"]);
    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    let deleted = manager
        .reap(
            ReapRequest {
                path: created.path.clone(),
                expected_head: worktree.head.clone().unwrap(),
                expected_status_hash: worktree.status_hash.clone(),
                delete_branch: DeleteBranch::Force,
                confirmed: true,
            },
            &[],
        )
        .expect("forced reap");
    assert!(deleted.ok, "{:?}", deleted.reason);
    assert!(deleted.branch_deleted);
    let attic_tag = deleted.attic_tag.as_ref().unwrap();
    assert_eq!(
        git(fixture.root(), &["tag", "-l", attic_tag]).trim(),
        attic_tag
    );
    assert!(
        git(fixture.root(), &["branch", "--list", "closing-forced"])
            .trim()
            .is_empty()
    );
}

#[test]
fn staged_deletions_do_not_block_listing_or_reaping() {
    let fixture = Repository::new();
    let manager = WorktreeManager::new(fixture.attic()).with_home(fixture.home());
    let created = manager
        .create(
            fixture.root(),
            "drop-readme",
            Some("main"),
            "stage a deletion",
        )
        .unwrap();
    git(&created.path, &["rm", "-q", "README.md"]);
    git(
        fixture.root(),
        &["config", "branch.drop-readme.remote", "origin"],
    );
    git(
        fixture.root(),
        &[
            "config",
            "branch.drop-readme.merge",
            "refs/heads/drop-readme",
        ],
    );

    let preview = manager.list(fixture.root(), &[]).unwrap();
    let worktree = preview
        .worktrees
        .iter()
        .find(|worktree| worktree.path == created.path)
        .unwrap();
    assert!(worktree.dirty);

    let result = manager
        .reap(
            ReapRequest {
                path: created.path.clone(),
                expected_head: worktree.head.clone().unwrap(),
                expected_status_hash: worktree.status_hash.clone(),
                delete_branch: DeleteBranch::Force,
                confirmed: false,
            },
            &[],
        )
        .expect("reap worktree");
    assert!(result.ok, "{:?}", result.reason);
    assert!(!created.path.exists());
}

struct Repository {
    directory: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl Repository {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("demo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        git(&root, &["config", "user.name", "Agtk Test"]);
        git(&root, &["config", "user.email", "agtk@example.invalid"]);
        fs::write(root.join("README.md"), "fixture\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-m", "fixture"]);
        Self { directory, root }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn attic(&self) -> std::path::PathBuf {
        self.directory.path().join("attic")
    }

    /// Stands in for `$HOME`, so default worktrees stay inside the fixture.
    fn home(&self) -> std::path::PathBuf {
        self.directory.path().canonicalize().unwrap().join("home")
    }
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn git_at(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}
