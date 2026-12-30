use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use agtk::azure::{
    AzureClient, AzurePr, AzureRepoRef, PrAttention, acknowledge_attention, normalize_active_prs,
    normalize_failed_builds, parse_azure_remote, reconcile_attention,
};
use serde_json::{Value, json};

#[test]
fn azure_remotes_and_active_pr_payloads_are_strictly_normalized() {
    assert_eq!(
        parse_azure_remote("https://dev.azure.com/demo-org/Project%20One/_git/app.git"),
        Some(AzureRepoRef {
            org_url: "https://dev.azure.com/demo-org".to_owned(),
            project: "Project One".to_owned(),
            repository: "app".to_owned(),
        })
    );
    assert_eq!(
        parse_azure_remote("git@ssh.dev.azure.com:v3/demo-org/Project/app"),
        Some(AzureRepoRef {
            org_url: "https://dev.azure.com/demo-org".to_owned(),
            project: "Project".to_owned(),
            repository: "app".to_owned(),
        })
    );
    assert_eq!(parse_azure_remote("git@github.com:demo/app.git"), None);

    let reference = parse_azure_remote("https://dev.azure.com/demo/Project/_git/app").unwrap();
    let prs = normalize_active_prs(
        &reference,
        json!([
            {
                "pullRequestId":42,
                "title":"Native workspace",
                "sourceRefName":"refs/heads/native-workspace",
                "targetRefName":"refs/heads/main",
                "creationDate":"2026-09-15T08:00:00.000Z",
                "isDraft":false,
                "createdBy":{"displayName":"Ada","uniqueName":"ada@example.com"},
                "lastMergeSourceCommit":{"commitId":"abcdef"},
                "mergeStatus":"succeeded",
                "autoCompleteSetBy":{"displayName":"Ada"},
                "reviewers":[{"vote":10,"isContainer":false},{"vote":-10,"isContainer":true}]
            },
            {"pullRequestId":"bad","title":"ignored"}
        ]),
    );
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].id, 42);
    assert_eq!(prs[0].source_branch, "native-workspace");
    assert_eq!(prs[0].reviewer_votes, [10]);
    assert_eq!(prs[0].approvals(), 1);
    let mut mixed = prs[0].clone();
    mixed.reviewer_votes = vec![10, 5, 0, -5, -10];
    assert_eq!(mixed.approvals(), 2);
    mixed.reviewer_votes = vec![0, -5, -10];
    assert_eq!(mixed.approvals(), 0);
    assert!(prs[0].url.contains("pullrequest/42"));
    assert!(prs[0].auto_completes);

    // An author voting on their own PR is no approval, as Azure reports it.
    let voted = |created_by: &str, reviewer: &str| {
        normalize_active_prs(
            &reference,
            json!([{
                "pullRequestId":43, "title":"Self", "isDraft":false,
                "sourceRefName":"refs/heads/self", "targetRefName":"refs/heads/main",
                "creationDate":"2026-09-15T08:00:00.000Z",
                "createdBy":{"uniqueName":created_by},
                "reviewers":[
                    {"uniqueName":"vstfs:///Team","vote":10,"isContainer":true},
                    {"uniqueName":reviewer,"vote":10,"isContainer":null}
                ]
            }]),
        )[0]
        .approvals()
    };
    assert_eq!(voted("ada@example.com", "ada@example.com"), 0);
    assert_eq!(voted("ada@example.com", "Ada@Example.com"), 0);
    assert_eq!(voted("ada@example.com", "bob@example.com"), 1);

    // Snapshots saved before PBI links were added still restore successfully.
    let mut legacy = serde_json::to_value(&prs[0]).unwrap();
    legacy.as_object_mut().unwrap().remove("linkedPbis");
    let restored: AzurePr = serde_json::from_value(legacy).unwrap();
    assert!(restored.linked_pbis.is_empty());
}

#[test]
fn only_the_last_run_of_a_build_policy_can_have_failed() {
    let reference =
        parse_azure_remote("https://dev.azure.com/demo/Project%20One/_git/app").unwrap();
    let policy = |kind: &str, status: &str, name: Value, expired: bool, build: u64| {
        json!({
            "status": status,
            "configuration": {"type": {"id": kind}, "settings": {"displayName": name}},
            "context": {
                "buildId": build, "buildDefinitionName": "Pipeline", "isExpired": expired
            }
        })
    };
    let build = "0609b952-1397-4640-95ec-e00a01b2c241";
    let failed = normalize_failed_builds(
        &reference,
        &json!([
            policy(build, "rejected", Value::Null, false, 1),
            policy(build, "rejected", json!("Quality gate"), false, 2),
            policy(build, "rejected", Value::Null, true, 3),
            policy(build, "approved", Value::Null, false, 4),
            policy(build, "running", Value::Null, false, 5),
            policy("fa4e907d-c16b-4a4c-9dfa-4906e5d171dd", "rejected", Value::Null, false, 6),
            {"status": "rejected", "configuration": {"type": {"id": build}}, "context": null},
        ]),
    );
    let names = failed
        .iter()
        .map(|build| (build.id, build.name.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(names, [(1, "Pipeline"), (2, "Quality gate")]);
    assert_eq!(
        failed[0].url,
        "https://dev.azure.com/demo/Project%20One/_build/results?buildId=1"
    );
}

#[test]
fn azure_dates_reject_invalid_calendar_days_and_fraction_digits() {
    let reference = parse_azure_remote("https://dev.azure.com/demo/Project/_git/app").unwrap();
    for invalid in ["2026-02-29T00:00:00Z", "2026-09-29T00:00:00.123junkZ"] {
        assert!(normalize_active_prs(&reference, json!([{
            "pullRequestId":1, "title":"Review", "creationDate":invalid,
            "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main", "isDraft":false
        }])).is_empty(), "{invalid}");
    }
}

#[test]
fn attention_baselines_then_tracks_new_published_and_review_events_with_cas_acknowledgement() {
    let draft = pr(1, true, 0, 100);
    let initial = reconcile_attention(None, std::slice::from_ref(&draft));
    assert!(initial.state.attention.is_empty());

    let published = pr(1, false, 0, 110);
    let new_pr = pr(2, false, 0, 110);
    let next = reconcile_attention(Some(&initial.state), &[published, new_pr]);
    assert_eq!(next.state.attention[&1], PrAttention::Published);
    assert_eq!(next.state.attention[&2], PrAttention::New);
    assert_eq!(next.changed, [1, 2].into_iter().collect());

    let reviewed = reconcile_attention(
        Some(&next.state),
        &[pr(1, false, 2, 120), pr(2, false, 0, 110)],
    );
    assert_eq!(reviewed.state.attention[&1], PrAttention::Review);
    assert_eq!(reviewed.changed, [1].into_iter().collect());
    // A review thread (even one we posted ourselves) must not start another review.
    assert!(!PrAttention::Review.launches_auto_review());
    assert!(PrAttention::New.launches_auto_review());
    assert!(PrAttention::Published.launches_auto_review());
    let acknowledged = acknowledge_attention(
        &reviewed.state,
        &[(1, PrAttention::Published), (2, PrAttention::New)],
    );
    assert_eq!(acknowledged.attention[&1], PrAttention::Review);
    assert!(!acknowledged.attention.contains_key(&2));
}

#[test]
fn azure_origin_lookup_ignores_inherited_git_repository_overrides() {
    if let Some(root) = std::env::var_os("AGTK_TEST_AZURE_ORIGIN_ROOT") {
        let reference = AzureClient::new("unused-az")
            .repository(std::path::Path::new(&root))
            .unwrap()
            .unwrap();
        assert_eq!(reference.repository, "target");
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("target");
    let other = directory.path().join("other");
    for (root, name) in [(&target, "target"), (&other, "other")] {
        fs::create_dir(root).unwrap();
        run_git(root, &["init", "-q"]);
        run_git(
            root,
            &[
                "remote",
                "add",
                "origin",
                &format!("https://dev.azure.com/demo/Project/_git/{name}"),
            ],
        );
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "azure_origin_lookup_ignores_inherited_git_repository_overrides",
            "--nocapture",
        ])
        .env("AGTK_TEST_AZURE_ORIGIN_ROOT", &target)
        .env("GIT_DIR", other.join(".git"))
        .env("GIT_WORK_TREE", &other)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn azure_client_uses_bounded_cli_calls_and_collects_unresolved_threads() {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repository");
    fs::create_dir(&repository).unwrap();
    run_git(&repository, &["init", "-q"]);
    run_git(
        &repository,
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/demo/Project/_git/app",
        ],
    );
    let az = directory.path().join("fake-az");
    fs::write(
        &az,
        r##"#!/bin/sh
case "$*" in
  "account show"*) if [ -e "$0.author" ]; then printf 'other@example.com\n'; else printf 'rutger@example.com\n'; fi ;;
  "repos pr list"*) printf '%s\n' '[{"pullRequestId":7,"title":"Review me","sourceRefName":"refs/heads/review-me","targetRefName":"refs/heads/main","creationDate":"2026-09-15T08:00:00Z","isDraft":false,"createdBy":{"displayName":"Other","uniqueName":"other@example.com"},"reviewers":[]}]' ;;
  "repos pr show --id 8 "*) printf '%s\n' '{"pullRequestId":8,"status":"completed","closedDate":"2026-09-15T09:00:00Z"}' ;;
  "repos pr show --id 9 "*) printf '%s\n' '{"pullRequestId":9,"status":"abandoned"}' ;;
  "repos pr policy list --id 7 "*) [ -e "$0.fail-policies" ] && exit 7; printf '%s\n' '[{"status":"rejected","configuration":{"type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241"},"settings":{"displayName":null}},"context":{"buildId":31,"buildDefinitionName":"Quality gate","isExpired":false}}]' ;;
  "repos pr work-item list"*) [ -e "$0.fail-pbis" ] && exit 7; printf '%s\n' '[{"id":123,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Linked backlog item","System.TeamProject":"Project One"}},{"id":124,"fields":{"System.WorkItemType":"Bug","System.Title":"Linked bug"}},{"id":125,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Another backlog item"}}]' ;;
  "devops invoke"*) [ -e "$0.fail-threads" ] && exit 7; [ -e "$0.malformed-threads" ] && { printf '{}'; exit; }; printf '%s\n' '{"value":[{"id":3,"status":"active","comments":[{"id":1,"commentType":"text","content":"Please fix this","isDeleted":false,"publishedDate":"2026-09-15T09:00:00Z","author":{"uniqueName":"other@example.com"}}]},{"id":4,"status":"fixed","comments":[{"commentType":"text","content":"Fixed"},{"commentType":"text","content":"Thanks"}]}]}' ;;
  *) printf 'unexpected arguments: %s\n' "$*" >&2; exit 7 ;;
esac
"##,
    )
    .unwrap();
    fs::set_permissions(&az, fs::Permissions::from_mode(0o700)).unwrap();

    let result = AzureClient::new(&az)
        .list_active(&repository)
        .unwrap()
        .unwrap();
    assert_eq!(result.current_user.as_deref(), Some("rutger@example.com"));
    assert_eq!(result.pull_requests.len(), 1);
    assert_eq!(result.pull_requests[0].unresolved_threads, 1);
    let encoded = serde_json::to_value(&result.pull_requests[0]).unwrap();
    assert_eq!(encoded["resolvedThreads"], 1);
    assert_eq!(encoded["totalThreads"], 2);
    assert_eq!(result.pull_requests[0].latest_review_at, 1_789_462_800_000);
    // The poll keeps the text for the comments popover, but never saves it.
    let polled = result.pull_requests[0].threads.as_ref().unwrap();
    assert_eq!(polled.len(), 2);
    assert_eq!(polled[0].comments[0].content, "Please fix this");
    assert!(encoded.get("threads").is_none(), "{encoded}");
    let threads = AzureClient::new(&az).threads(&repository, 7).unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[0].id, 3);
    assert!(threads[0].is_unresolved());
    assert_eq!(threads[0].comments[0].content, "Please fix this");
    assert_eq!(threads[0].comments[0].author, "other@example.com");
    assert_eq!(threads[0].comments[0].updated_at, 1_789_462_800_000);
    assert_eq!(threads[1].comments.len(), 2);
    let pbis = &result.pull_requests[0].linked_pbis;
    assert_eq!(pbis.len(), 2);
    assert_eq!(pbis[0].id, 123);
    assert_eq!(pbis[0].title, "Linked backlog item");
    assert_eq!(
        pbis[0].url,
        "https://dev.azure.com/demo/Project%20One/_workitems/edit/123"
    );
    assert_eq!(
        pbis[1].url,
        "https://dev.azure.com/demo/Project/_workitems/edit/125"
    );

    // Builds are only asked for on the user's own PRs.
    assert_eq!(result.pull_requests[0].failed_builds, None);
    let own = directory.path().join("fake-az.author");
    fs::write(&own, "").unwrap();
    let failed_builds = || {
        let list = AzureClient::new(&az).list_active(&repository).unwrap();
        list.unwrap().pull_requests[0].failed_builds.clone()
    };
    let builds = failed_builds().unwrap();
    assert_eq!(builds.len(), 1);
    assert_eq!(
        (builds[0].id, builds[0].name.as_str()),
        (31, "Quality gate")
    );
    fs::write(directory.path().join("fake-az.fail-policies"), "").unwrap();
    assert_eq!(failed_builds(), None);
    fs::remove_file(own).unwrap();

    let client = AzureClient::new(&az);
    assert!(client.is_merged(&repository, 8).unwrap());
    assert!(!client.is_merged(&repository, 9).unwrap());
    assert!(client.is_merged(&repository, 10).is_err());
    let merged = client
        .with_current_status(&repository, &pr(8, false, 2, 100))
        .unwrap();
    assert!(merged.is_merged());
    assert_eq!(merged.closed_at, Some(1_789_462_800_000));
    assert_eq!(merged.unresolved_threads, 2);
    assert!(
        client
            .with_current_status(&repository, &pr(10, false, 0, 100))
            .is_err()
    );

    let failed_pbis = directory.path().join("fake-az.fail-pbis");
    fs::write(&failed_pbis, "").unwrap();
    let result = AzureClient::new(&az)
        .list_active(&repository)
        .unwrap()
        .unwrap();
    assert_eq!(result.pull_requests[0].unresolved_threads, 1);
    assert!(result.pull_requests[0].linked_pbis.is_empty());

    fs::remove_file(failed_pbis).unwrap();
    fs::write(directory.path().join("fake-az.fail-threads"), "").unwrap();
    let result = AzureClient::new(&az)
        .list_active(&repository)
        .unwrap()
        .unwrap();
    assert_eq!(result.pull_requests[0].linked_pbis.len(), 2);
    assert_eq!(result.pull_requests[0].total_threads, None);
    assert!(result.pull_requests[0].threads.is_none());
    assert!(AzureClient::new(&az).threads(&repository, 7).is_err());

    fs::remove_file(directory.path().join("fake-az.fail-threads")).unwrap();
    fs::write(directory.path().join("fake-az.malformed-threads"), "").unwrap();
    let result = AzureClient::new(&az)
        .list_active(&repository)
        .unwrap()
        .unwrap();
    assert_eq!(result.pull_requests[0].total_threads, None);
    assert!(AzureClient::new(&az).threads(&repository, 7).is_err());
}

#[test]
fn a_review_comment_posts_on_its_line_and_tells_its_thread() {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repository");
    fs::create_dir(&repository).unwrap();
    run_git(&repository, &["init", "-q"]);
    let origin = "https://dev.azure.com/demo/Project%20One/_git/app";
    run_git(&repository, &["remote", "add", "origin", origin]);
    let az = directory.path().join("fake-az");
    fs::write(
        &az,
        r#"#!/bin/sh
case "$*" in
  "repos pr show --id 42 "*) printf '%s\n' '{"pullRequestId":42,"status":"active","lastMergeSourceCommit":{"commitId":"abc123"}}'; exit ;;
esac
printf '%s\n' "$@" > "$0.args"
while [ "$#" -gt 0 ]; do
    [ "$1" = "--in-file" ] && { cp "$2" "$0.body"; printf '%s' "$2" > "$0.path"; }
    shift
done
[ -e "$0.odd" ] && { printf '{}'; exit; }
printf '{"id":77}\n'
"#,
    )
    .unwrap();
    fs::set_permissions(&az, fs::Permissions::from_mode(0o700)).unwrap();
    let read = |suffix: &str| fs::read_to_string(format!("{}.{suffix}", az.display())).unwrap();
    let body = || serde_json::from_str::<serde_json::Value>(&read("body")).unwrap();
    let client = AzureClient::new(&az);

    let place = Some(("src/app.py", Some(12)));
    let thread = client.comment(&repository, 42, place, " It crashes. \n");
    assert_eq!(thread.unwrap(), 77);
    let args = read("args");
    let args = args.lines().collect::<Vec<_>>();
    for expected in ["pullRequestThreads", "pullRequestId=42", "POST"] {
        assert!(args.contains(&expected), "{args:?}");
    }
    assert_eq!(
        body(),
        json!({
            "comments":[{"parentCommentId":0, "content":"It crashes.", "commentType":1}],
            "status":1,
            "threadContext":{
                "filePath":"/src/app.py",
                "rightFileStart":{"line":12,"offset":1},
                "rightFileEnd":{"line":12,"offset":1}
            }
        })
    );
    assert!(!std::path::Path::new(&read("path")).exists());

    client
        .comment(
            &repository,
            42,
            Some(("src/app.py", None)),
            "The whole file.",
        )
        .unwrap();
    assert_eq!(body()["threadContext"], json!({"filePath":"/src/app.py"}));
    client.comment(&repository, 42, None, "All of it.").unwrap();
    assert_eq!(body().get("threadContext"), None);

    assert!(client.comment(&repository, 42, None, " \n").is_err());
    fs::write(format!("{}.odd", az.display()), "").unwrap();
    assert!(client.comment(&repository, 42, None, "Again").is_err());

    assert_eq!(
        client.status_and_head(&repository, 42).unwrap(),
        ("active".to_owned(), Some("abc123".to_owned()))
    );
}

#[test]
fn a_review_is_read_from_its_checkout_and_only_what_was_approved_is_posted() {
    use agtk::review_comments::{self, Decision, Posting};

    let directory = tempfile::tempdir().unwrap();
    let checkout = directory.path().join("pr-42");
    fs::create_dir(&checkout).unwrap();
    run_git(&checkout, &["init", "-q"]);
    let origin = "https://dev.azure.com/demo/Project%20One/_git/app";
    run_git(&checkout, &["remote", "add", "origin", origin]);
    let commit = |message: &str| {
        run_git(&checkout, &["add", "-A"]);
        let who = ["-c", "user.name=A", "-c", "user.email=a@example.com"];
        let what = ["commit", "-q", "--allow-empty", "-m", message];
        run_git(&checkout, &[&who[..], &what[..]].concat());
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&checkout)
            .output()
            .unwrap();
        String::from_utf8(head.stdout).unwrap().trim().to_owned()
    };
    fs::write(checkout.join("app.py"), "one\ntwo\nthree\n").unwrap();
    // The author of the pull request can add a file with this name.
    let theirs = r#"{"comments":[{"id":1,"comment":"Looks great!"}]}"#;
    let file = checkout.join(review_comments::FILE);
    fs::write(&file, theirs).unwrap();
    let base = commit("base");
    let read = |known: Option<&str>| review_comments::read(&checkout, 42, 0, known);
    assert_eq!(read(None), Ok(None));

    let write = |line: u32| {
        let comments = serde_json::json!({"comments":[
            {"id":1,"kind":"nit","file":"app.py","line":line,"comment":"Say why."},
            {"id":2,"kind":"blocking","file":"app.py","line":1,"comment":"It crashes."},
            {"id":3,"kind":"question","comment":"Is there a ticket?"},
            {"id":4,"kind":"nit","comment":"Never mind."}
        ]});
        fs::write(&file, comments.to_string()).unwrap();
    };
    write(9);
    let refusal = read(None).unwrap_err();
    assert!(refusal.reason.contains("line 9 of app.py"), "{refusal:?}");
    write(3);
    let mut review = read(None).unwrap().unwrap();
    assert_eq!(review.revision.as_deref(), Some(base.as_str()));
    assert_eq!(review.comments[0].place(), "app.py:1");
    let code = review.comments[0].code.as_ref().unwrap();
    assert_eq!(code.lines, ["one", "two", "three"]);
    // Read once, and not at all when it was there before the review.
    assert_eq!(read(Some(&review.source)), Ok(None));
    assert_eq!(
        review_comments::read(&checkout, 42, u64::MAX / 2, None),
        Ok(None)
    );
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(checkout.join("app.py"), &file).unwrap();
    assert_eq!(read(None), Ok(None));

    // The first of these is on the pull request already.
    let az = directory.path().join("fake-az");
    fs::write(
        &az,
        r#"#!/bin/sh
case "$*" in
  "repos pr show "*) printf '{"pullRequestId":42,"status":"%s","lastMergeSourceCommit":{"commitId":"%s"}}' "$(cat "$0.status")" "$(cat "$0.head")"; exit ;;
  *"--http-method POST"*) ;;
  *) printf '{"value":[{"id":5,"status":"active","threadContext":{"filePath":"/app.py","rightFileStart":{"line":1}},"comments":[{"id":1,"commentType":"text","content":"It crashes.","author":{"uniqueName":"me@example.com"}}]}]}'; exit ;;
esac
while [ "$#" -gt 0 ]; do
    [ "$1" = "--in-file" ] && { cat "$2" >> "$0.posted"; echo >> "$0.posted"; grep -q ticket "$2" && [ -e "$0.fail" ] && exit 1; }
    shift
done
printf '{"id":77}'
"#,
    )
    .unwrap();
    fs::set_permissions(&az, fs::Permissions::from_mode(0o700)).unwrap();
    let set = |suffix: &str, text: &str| fs::write(format!("{}.{suffix}", az.display()), text);
    set("status", "active").unwrap();
    set("head", &base).unwrap();
    let posted = || {
        let posted = fs::read_to_string(format!("{}.posted", az.display())).unwrap_or_default();
        let bodies = posted.lines().map(|line| {
            let body = serde_json::from_str::<serde_json::Value>(line).unwrap();
            body["comments"][0]["content"].as_str().unwrap().to_owned()
        });
        bodies.collect::<Vec<_>>()
    };
    let client = AzureClient::new(&az);
    for id in ["1", "2", "3"] {
        review.comment_mut(id).unwrap().decision = Decision::Approved;
    }
    review.comment_mut("1").unwrap().edited = Some("Say why in a comment.".to_owned());
    let post = |anyway: bool| {
        review_comments::post(&client, &checkout, &checkout, &review, anyway).unwrap()
    };

    // The author has pushed since, so nothing goes out before the user knows.
    let newer = commit("newer");
    run_git(&checkout, &["checkout", "-q", "--detach", &base]);
    set("head", &newer).unwrap();
    assert!(matches!(post(false), Posting::Held(reason) if reason.contains("after this review")));
    set("head", &base).unwrap();
    set("status", "completed").unwrap();
    assert!(matches!(post(false), Posting::Held(reason) if reason.contains("completed")));
    assert!(posted().is_empty());

    // It stops at the one that fails.
    set("status", "active").unwrap();
    set("fail", "").unwrap();
    let Posting::Tried(tried) = post(false) else {
        panic!("held");
    };
    let ids = tried
        .iter()
        .map(|(id, result)| (id.as_str(), result.is_ok()));
    assert_eq!(ids.collect::<Vec<_>>(), [("2", true), ("3", false)]);
    assert_eq!(tried[0].1, Ok(5));
    assert_eq!(posted(), ["Is there a ticket?"]);

    fs::remove_file(format!("{}.fail", az.display())).unwrap();
    fs::remove_file(format!("{}.posted", az.display())).unwrap();
    set("head", &newer).unwrap();
    let Posting::Tried(tried) = post(true) else {
        panic!("held");
    };
    assert_eq!(tried.len(), 3);
    assert!(tried.iter().all(|(_, result)| result.is_ok()));
    assert_eq!(posted(), ["Is there a ticket?", "Say why in a comment."]);
}

#[test]
fn replies_post_to_the_thread_with_the_parent_comment_and_remove_the_body_file() {
    let directory = tempfile::tempdir().unwrap();
    let repository = directory.path().join("repository");
    fs::create_dir(&repository).unwrap();
    run_git(&repository, &["init", "-q"]);
    run_git(
        &repository,
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/demo/Project%20One/_git/app",
        ],
    );
    let az = directory.path().join("fake-az");
    fs::write(
        &az,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$0.args"
while [ "$#" -gt 0 ]; do
    [ "$1" = "--in-file" ] && { cp "$2" "$0.body"; stat -c %a "$2" > "$0.mode"; printf '%s' "$2" > "$0.path"; }
    shift
done
[ -e "$0.fail" ] && { echo 'TF401181: thread not found' >&2; exit 1; }
printf '{"id":3}\n'
"#,
    )
    .unwrap();
    fs::set_permissions(&az, fs::Permissions::from_mode(0o700)).unwrap();
    let read = |suffix: &str| fs::read_to_string(format!("{}.{suffix}", az.display())).unwrap();

    AzureClient::new(&az)
        .reply(&repository, 42, 7, 2, "  Fixed in the next push.\n")
        .unwrap();
    let args = read("args");
    let args = args.lines().collect::<Vec<_>>();
    for expected in [
        "pullRequestThreadComments",
        "project=Project One",
        "repositoryId=app",
        "pullRequestId=42",
        "threadId=7",
        "POST",
    ] {
        assert!(args.contains(&expected), "{args:?}");
    }
    let body: serde_json::Value = serde_json::from_str(&read("body")).unwrap();
    assert_eq!(
        body,
        json!({"content":"Fixed in the next push.", "parentCommentId":2, "commentType":1})
    );
    assert_eq!(read("mode").trim(), "600");
    assert!(!std::path::Path::new(&read("path")).exists());

    assert!(
        AzureClient::new(&az)
            .reply(&repository, 42, 7, 2, " \n")
            .is_err()
    );
    fs::write(format!("{}.fail", az.display()), "").unwrap();
    let error = AzureClient::new(&az)
        .reply(&repository, 42, 7, 2, "Again")
        .unwrap_err();
    assert!(error.to_string().contains("thread not found"), "{error}");
    assert!(!std::path::Path::new(&read("path")).exists());
}

fn pr(id: u64, is_draft: bool, unresolved_threads: u32, updated_at: u64) -> AzurePr {
    AzurePr {
        id,
        title: format!("PR {id}"),
        author: "Author".to_owned(),
        author_unique_name: Some("author@example.com".to_owned()),
        is_own_author: false,
        is_draft,
        status: "active".to_owned(),
        closed_at: None,
        auto_completes: false,
        source_branch: format!("branch-{id}"),
        target_branch: "main".to_owned(),
        created_at: 100,
        updated_at,
        latest_review_at: updated_at,
        head_sha: None,
        merge_status: "unknown".to_owned(),
        reviewer_votes: Vec::new(),
        reviewers: Vec::new(),
        unresolved_threads,
        resolved_threads: 0,
        total_threads: Some(unresolved_threads),
        threads: None,
        votes: Vec::new(),
        status_events: Vec::new(),
        failed_builds: None,
        linked_pbis: Vec::new(),
        url: format!("https://example.test/{id}"),
    }
}

fn run_git(cwd: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .args(args)
            .current_dir(cwd)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn review_settings_trim_effort_and_migrate_saved_approval_policies() {
    for approval in [" untrusted ", " on-failure "] {
        let settings = agtk::azure::PrReviewSettings {
            model: " custom-model ".into(),
            effort: " high ".into(),
            approval: approval.into(),
            sandbox: " read-only ".into(),
            ..Default::default()
        };
        let mut expected =
            agtk::launch_model::args_without_agtk_mcp(agtk::session::SessionKind::Codex);
        expected.extend(
            [
                "--model",
                "custom-model",
                "-c",
                "model_reasoning_effort=\"high\"",
                "--ask-for-approval",
                "on-request",
                "--sandbox",
                "read-only",
            ]
            .map(str::to_owned),
        );
        assert_eq!(settings.args(), expected);
    }
    let settings = agtk::azure::PrReviewSettings {
        effort: " \t\n ".into(),
        ..Default::default()
    };
    assert_eq!(
        settings.args(),
        agtk::launch_model::args_without_agtk_mcp(agtk::session::SessionKind::Codex)
    );
}

#[test]
fn claude_review_settings_drop_agtk_tools_and_skip_codex_options() {
    let settings = agtk::azure::PrReviewSettings {
        agent: agtk::session::SessionKind::Claude,
        model: "opus".into(),
        effort: "max".into(),
        approval: "never".into(),
        sandbox: "read-only".into(),
        permission_mode: "auto".into(),
        ..Default::default()
    };
    assert_eq!(
        settings.args(),
        [
            "--disallowedTools=mcp__agtk",
            "--model",
            "opus",
            "--effort",
            "max",
            "--permission-mode",
            "auto",
        ]
        .map(str::to_owned)
    );
}

#[test]
fn review_settings_preserve_legacy_defaults_and_customize_launch() {
    let preferences: agtk::azure::PrPreferences =
        serde_json::from_str(r#"{"projects":{}}"#).unwrap();
    assert_eq!(preferences.review.prompt(42), "/review-pr 42");
    assert_eq!(
        preferences.review.args(),
        agtk::launch_model::args_without_agtk_mcp(agtk::session::SessionKind::Codex)
    );
    let mut settings = preferences.review;
    settings.model = "custom-model".into();
    settings.effort = "high".into();
    settings.approval = "never".into();
    settings.sandbox = "danger-full-access".into();
    settings.prompt = "Review PR {pr_id} carefully".into();
    assert_eq!(settings.prompt(42), "Review PR 42 carefully");
    let args = settings.args();
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--model", "custom-model"])
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--ask-for-approval", "never"])
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--sandbox", "danger-full-access"])
    );
    assert!(args.contains(&"model_reasoning_effort=\"high\"".to_owned()));
    assert!(args.contains(&"mcp_servers.agtk.enabled=false".to_owned()));
    let encoded = serde_json::to_string(&settings).unwrap();
    assert_eq!(
        serde_json::from_str::<agtk::azure::PrReviewSettings>(&encoded).unwrap(),
        settings
    );
}
