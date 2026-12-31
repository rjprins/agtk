//! Run against a private compositor, never the user's display:
//! scripts/test-native-ui.sh [NAME...]
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use agtk::control::{ControlClient, ErrorCode, ResponseBody, decode_request};
use agtk::instance::{InstanceName, InstancePaths};
use agtk::persist::Store;
use serde_json::{Value, json};

struct App {
    _display_guard: MutexGuard<'static, ()>,
    directory: tempfile::TempDir,
    paths: InstancePaths,
    child: Option<Child>,
}

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static PRIVATE_DISPLAY_LOCK: Mutex<()> = Mutex::new(());

impl App {
    fn new() -> Self {
        let display_guard = PRIVATE_DISPLAY_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let directory = tempfile::tempdir().unwrap();
        let fake_agent = directory.path().join("fake-agent");
        std::fs::write(
            &fake_agent,
            "#!/bin/sh\nprintf '__RESTORE_ARGS_%s_%s__\\n' \"$1\" \"$2\"\nwhile IFS= read -r line; do printf '__INPUT_%s__\\n' \"$line\"; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_agent, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake_emacs = directory.path().join("fake-emacsclient");
        std::fs::write(
            &fake_emacs,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$AGTK_EMACS_ARGS_FILE\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_emacs, std::fs::Permissions::from_mode(0o700)).unwrap();
        let fake_az = directory.path().join("fake-az");
        std::fs::write(
            &fake_az,
            "#!/bin/sh\n[ -e \"$AGTK_AZURE_PRS_FILE.slow\" ] && sleep 10\ncase \"$1 $2 $3\" in\n  'account show --query') printf '%s\\n' 'reviewer@example.com' ;;\n  'repos pr list') case \"$*\" in *'--status all'*) [ -e \"$AGTK_AZURE_PRS_FILE.all\" ] && exec cat \"$AGTK_AZURE_PRS_FILE.all\" ;; esac; cat \"$AGTK_AZURE_PRS_FILE\" ;;\n  'repos pr show') cat \"$AGTK_AZURE_PRS_FILE.show\" ;;\n  'repos pr policy') cat \"$AGTK_AZURE_PRS_FILE.policies\" ;;\n  'repos pr work-item') cat \"$AGTK_AZURE_PBIS_FILE\" ;;\n  'devops invoke --org') cat \"$AGTK_AZURE_THREADS_FILE\" ;;\n  *) printf '%s\\n' 'unexpected az command' >&2; exit 2 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_az, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            directory.path().join("gitconfig"),
            format!(
                "[agtk]\n\tworktreeTemplate = {}/worktrees/{{repo-name}}/{{branch}}\n",
                directory.path().canonicalize().unwrap().display()
            ),
        )
        .unwrap();
        std::fs::write(directory.path().join("azure-prs.json"), "[]").unwrap();
        std::fs::write(directory.path().join("azure-pbis.json"), "[]").unwrap();
        std::fs::write(
            directory.path().join("azure-threads.json"),
            r#"{"value":[]}"#,
        )
        .unwrap();
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let name =
            InstanceName::parse(&format!("ui-test-{}-{sequence}", std::process::id())).unwrap();
        let paths = InstancePaths::new(name, directory.path(), directory.path());
        let mut app = Self {
            _display_guard: display_guard,
            directory,
            paths,
            child: None,
        };
        app.start();
        app
    }

    /// An app whose maximized window starts at (0, 0), so that its coordinates
    /// are the pointer's on a screen of any size.
    fn maximized() -> Self {
        let mut app = Self::new();
        app.stop();
        Store::open(&app.paths.database())
            .unwrap()
            .set_preference(
                "windowSize",
                &json!({"width":1000,"height":700,"maximized":true}),
            )
            .unwrap();
        app.start();
        app
    }

    fn start(&mut self) {
        let display = std::env::var("AGTK_TEST_DISPLAY").expect("private display required");
        assert!(std::path::Path::new(&display).is_absolute());
        self.child = Some(self.command().spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            assert!(
                self.child.as_mut().unwrap().try_wait().unwrap().is_none(),
                "UI crashed"
            );
            let request = decode_request(
                br#"{"version":1,"id":"probe","method":"app.get_state","params":{}}"#,
            )
            .unwrap();
            if ControlClient::new(self.paths.control_socket())
                .send(&request)
                .is_ok()
            {
                return;
            }
            thread::sleep(Duration::from_millis(30));
        }
        panic!("UI did not start");
    }

    fn command(&self) -> Command {
        let display = std::env::var("AGTK_TEST_DISPLAY").expect("private display required");
        assert!(std::path::Path::new(&display).is_absolute());
        let mut command = Command::new(env!("CARGO_BIN_EXE_agtk"));
        command
            .env("WAYLAND_DISPLAY", display)
            .env("GDK_BACKEND", "wayland")
            .env("GSK_RENDERER", "cairo")
            .env("AGTK_INSTANCE", self.paths.name().as_str())
            .env("AGTK_RUNTIME_ROOT", self.directory.path())
            .env("AGTK_STATE_ROOT", self.directory.path())
            .env(
                "PATH",
                std::env::join_paths(std::iter::once(self.directory.path().join("bin")).chain(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
                ))
                .unwrap(),
            )
            // Worktrees land in the test directory instead of ~/worktrees.
            .env("GIT_CONFIG_GLOBAL", self.directory.path().join("gitconfig"))
            .env("CLAUDE_CONFIG_DIR", self.directory.path().join("claude"))
            .env("CODEX_HOME", self.directory.path().join("codex"))
            .env("AGTK_CODEX_BIN", self.directory.path().join("fake-agent"))
            .env("AGTK_CLAUDE_BIN", self.directory.path().join("fake-agent"))
            .env(
                "AGTK_EMACSCLIENT",
                self.directory.path().join("fake-emacsclient"),
            )
            .env(
                "AGTK_EMACS_ARGS_FILE",
                self.directory.path().join("emacs-args"),
            )
            .env("AGTK_AZURE_BIN", self.directory.path().join("fake-az"))
            .env("AGTK_GITHUB_BIN", self.directory.path().join("fake-gh"))
            .env("AGTK_BD_BIN", self.directory.path().join("fake-bd"))
            .env(
                "AGTK_BD_ISSUES_FILE",
                self.directory.path().join("bd-issues.json"),
            )
            .env(
                "AGTK_AZURE_PRS_FILE",
                self.directory.path().join("azure-prs.json"),
            )
            .env(
                "AGTK_AZURE_THREADS_FILE",
                self.directory.path().join("azure-threads.json"),
            )
            .env(
                "AGTK_AZURE_PBIS_FILE",
                self.directory.path().join("azure-pbis.json"),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    fn activate_existing(&self) {
        let mut child = self.command().spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("UI did not start");
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Ends every session host, as a reboot would, and waits for their sockets to go.
    fn kill_hosts(&self) {
        let sessions = self.paths.sessions_dir();
        for entry in std::fs::read_dir(&sessions).unwrap().flatten() {
            if let Ok(mut socket) = UnixStream::connect(entry.path()) {
                let _ = socket.set_read_timeout(Some(Duration::from_secs(1)));
                let _ = agtk::session::receive_attachment(&socket);
                let _ = socket.write_all(b"K");
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_dir(&sessions).unwrap().flatten().count() > 0 {
            assert!(Instant::now() < deadline, "session hosts did not stop");
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn request(&self, method: &str, params: Value) -> Value {
        match self.request_body(method, params) {
            ResponseBody::Success(result) => result,
            body => panic!("{method}: {body:?}"),
        }
    }

    fn request_body(&self, method: &str, params: Value) -> ResponseBody {
        self.request_body_from(None, method, params)
    }

    /// A request as the agent in session `origin` makes it.
    fn request_body_from(&self, origin: Option<&str>, method: &str, params: Value) -> ResponseBody {
        let mut wire = json!({"version":1,"id":"test","method":method,"params":params});
        if let Some(origin) = origin {
            wire["originSessionId"] = json!(origin);
        }
        let request = decode_request(&serde_json::to_vec(&wire).unwrap()).unwrap();
        ControlClient::new(self.paths.control_socket())
            .send(&request)
            .unwrap()
            .body
    }

    fn activate_action(&self, action: &str) {
        self.activate_action_with(action, "[]");
    }

    /// Activates a window action that takes a string, such as a brief item id.
    fn activate_target_action(&self, action: &str, target: &str) {
        self.activate_action_with(action, &format!("[<{}>]", json!(target)));
    }

    fn activate_action_with(&self, action: &str, parameters: &str) {
        let id = self.paths.name().application_id();
        let path = format!("/{}/window/1", id.replace('.', "/"));
        let output = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                &id,
                "--object-path",
                &path,
                "--method",
                "org.gtk.Actions.Activate",
                action,
                parameters,
                "{}",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn wait_text(&self, id: &str, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let result = self.request("session.get_text", json!({"sessionId":id,"lines":200}));
            if result["text"].as_str().unwrap().contains(needle) {
                return result["text"].as_str().unwrap().into();
            }
            thread::sleep(Duration::from_millis(30));
        }
        panic!(
            "terminal did not contain {needle}: {}",
            self.request("session.get_text", json!({"sessionId":id,"lines":200}))
        );
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop();
        if let Ok(entries) = std::fs::read_dir(self.paths.sessions_dir()) {
            for entry in entries.flatten() {
                if let Ok(mut socket) = UnixStream::connect(entry.path()) {
                    let _ = socket.set_read_timeout(Some(Duration::from_secs(1)));
                    let _ = agtk::session::receive_attachment(&socket);
                    let _ = socket.write_all(b"K");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn controlled_launches_fill_an_empty_view_but_never_take_the_selection() {
    let app = App::new();
    let first = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    let first_id = first["id"].as_str().unwrap();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], first_id);
    let second = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    let second_id = second["id"].as_str().unwrap();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], first_id);
    let order = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(order, vec![first_id, second_id]);
}

/// The board's columns as inspection lists them: each title with its cards' labels.
fn board_columns(app: &App) -> Vec<(String, Vec<String>)> {
    let inspection = app.request("ui.inspect", json!({}));
    let Some(board) = find_node(&inspection["root"], "board") else {
        return Vec::new();
    };
    let label = |node: &Value| node["label"].as_str().unwrap_or_default().to_owned();
    board["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["role"] == "list")
        .map(|column| {
            let cards = column["children"].as_array().unwrap();
            (label(column), cards.iter().map(label).collect())
        })
        .collect()
}

/// Waits for the links to pull requests on a card, or on a session without one.
fn wait_pull_requests(app: &App, card: &str, expected: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        let links = find_node(&inspection["root"], card)
            .and_then(|card| card["children"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|link| link["label"].as_str())
            .collect::<Vec<_>>();
        if links == expected {
            return;
        }
        assert!(Instant::now() < deadline, "{card}: {links:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn find_node<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|child| find_node(child, id))
}

fn wait_board(app: &App, what: &str, is_right: impl Fn(&[(String, Vec<String>)]) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let columns = board_columns(app);
        if is_right(&columns) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {columns:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Answers the board's questions about Azure DevOps from files, and fails on
/// anything that could change a ticket.
const BOARD_AZ: &str = r#"#!/bin/sh
here=$(dirname "$0")
case "$1 $2 $3" in
  'account show --query') echo reviewer@example.com; exit ;;
  'repos pr list') case "$*" in *'--status all'*) echo '[]' ;; *) cat "$here/azure-prs.json" ;; esac; exit ;;
  'repos pr work-item'|'repos pr policy') echo '[]'; exit ;;
  'devops invoke --org') echo '{"value":[]}'; exit ;;
esac
[ "$1" = rest ] || exit 2
case "$*" in
  *' get'*/workitemtypes*|*/workitemtypes*' get') cat "$here/types.json" ;;
  *' get'*/workitemtypecategories*|*/workitemtypecategories*' get') cat "$here/categories.json" ;;
  */wiql*'MODE (Recursive)'*) cat "$here/tree.json" ;;
  */wiql*'= @me'*) cat "$here/own.json" ;;
  */workitemsbatch*Relations*) cat "$here/items.json" ;;
  */workitemsbatch*) echo '{"value":[null]}' ;;
  *) echo "unexpected az command: $*" >&2; exit 2 ;;
esac
"#;

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_board_shows_the_chosen_epics_of_azure_devops_and_the_users_other_work() {
    let mut app = App::new();
    let here = app.directory.path().canonicalize().unwrap();
    let project = here.join("web");
    let worktree = here.join("12-pay-by-card");
    std::fs::create_dir_all(&worktree).unwrap();
    for args in [
        &["init", "-q", "web"][..],
        &[
            "-C",
            "web",
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        let git = Command::new("git").args(args).current_dir(&here).status();
        assert!(git.unwrap().success());
    }
    let write = |name: &str, value: Value| {
        std::fs::write(here.join(name), value.to_string()).unwrap();
    };
    std::fs::write(here.join("fake-az"), BOARD_AZ).unwrap();
    write(
        "types.json",
        json!({"value":[{"name":"Story","states":[
            {"name":"New","category":"Proposed"},{"name":"In review","category":"InProgress"},
            {"name":"Ready for testing","category":"InProgress"},{"name":"Done","category":"Completed"},
            {"name":"Removed","category":"Removed"}]}]}),
    );
    write(
        "categories.json",
        json!({"value":[
            {"referenceName":"Microsoft.RequirementCategory","workItemTypes":[{"name":"Story"}]},
            {"referenceName":"Microsoft.EpicCategory","workItemTypes":[{"name":"Epic"}]}]}),
    );
    let child = |id: u64| json!({"source":{"id":1},"target":{"id":id}});
    write(
        "tree.json",
        json!({"workItemRelations":[{"source":null,"target":{"id":1}},
            child(11), child(12), child(13), child(14)]}),
    );
    write("own.json", json!({"workItems":[{"id":11},{"id":20}]}));
    let ticket = |id: u64, title: &str, state: &str, relations: Value| {
        json!({"id":id,"relations":relations,"fields":{"System.Title":title,"System.State":state,
            "System.WorkItemType":if id == 1 { "Epic" } else { "Story" },"System.TeamProject":"project"}})
    };
    let after = |id: u64| {
        json!([{"rel":"System.LinkTypes.Dependency-Reverse",
            "url":format!("https://dev.azure.com/org/1/_apis/wit/workItems/{id}")}])
    };
    write(
        "items.json",
        json!({"value":[
            ticket(1, "Shop", "New", json!([])),
            ticket(11, "Show the prices", "Ready for testing", json!([])),
            ticket(12, "Pay by card", "In review", json!([{"rel":"ArtifactLink",
                "url":"vstfs:///Git/PullRequestId/a%2Fb%2F42"}])),
            ticket(13, "Send the bill", "New", after(12)),
            ticket(14, "Print the prices", "New", after(11)),
            ticket(20, "Fix the logo", "New", json!([])),
        ]}),
    );
    write(
        "azure-prs.json",
        json!([{"pullRequestId":42,"title":"Pay by card","sourceRefName":"refs/heads/pay",
            "targetRefName":"refs/heads/main","creationDate":"2026-09-22T10:00:00Z","isDraft":false,
            "createdBy":{"displayName":"Me","uniqueName":"reviewer@example.com"},"reviewers":[]}]),
    );
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    let root = project.to_str().unwrap();
    store
        .set_preference("boardEpics", &json!({ root: ["1"] }))
        .unwrap();
    drop(store);
    app.start();

    let expected = |paying: &str| {
        let cards = |cards: &[&str]| cards.iter().map(|card| (*card).to_owned()).collect();
        vec![
            (
                "New 3".to_owned(),
                cards(&[
                    // What is built holds nothing up while it is tested.
                    "Print the prices | Can start | 0",
                    "Fix the logo | Can start | 0",
                    "Send the bill | Waits for Pay by card | 0",
                ]),
            ),
            (
                "In review 1".to_owned(),
                cards(&[&format!("Pay by card | {paying} | 1")]),
            ),
            (
                "Ready for testing 1".to_owned(),
                cards(&["Show the prices | Waits for testing | 0"]),
            ),
            ("Done 0".to_owned(), Vec::new()),
        ]
    };
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "the tickets as read", |columns| {
        columns == expected("Waits for review")
    });
    app.request("pr.list", json!({"projectRoot":project}));
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "what the pull request waits for", |columns| {
        columns == expected("Waits: review of PR 42")
    });
    // Its card leads there, also without a session.
    let link = "PR 42 | https://dev.azure.com/org/project/_git/repo/pullrequest/42?_a=files";
    wait_pull_requests(&app, "board-card-12", &[link]);
    wait_pull_requests(&app, "board-card-11", &[]);

    // Only its worktree says which ticket the session is for.
    let agent = app.request(
        "session.create",
        json!({"kind":"claude","cwd":worktree,"projectRoot":project,"worktreePath":worktree,
            "name":"paying"}),
    );
    app.request(
        "session.report_turn_end",
        json!({"sessionId":agent["id"],"outcome":"question","question":"Which bank?"}),
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "the agent's question on its card", |columns| {
        columns == expected("Your turn: Which bank?")
    });

    // A manager without a ticket of its own asks about two of them at once.
    let manager = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"manager"}),
    );
    let ask = app.request(
        "session.ask_user",
        json!({"sessionId":manager["id"],"title":"May both start?","about":"They are ready.",
            "tickets":["#14","AB#12"]}),
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    let first_of = |columns: &[(String, Vec<String>)], column: usize| {
        columns
            .get(column)
            .and_then(|(_, cards)| cards.first().cloned())
            .unwrap_or_default()
    };
    wait_board(&app, "the ask on both cards", |columns| {
        first_of(columns, 0) == "Print the prices | Your turn: May both start? | 0"
            && first_of(columns, 1) == "Pay by card | Your turn: Which bank? (and 1 more) | 1"
    });
    // One answer settles it on both.
    app.request(
        "session.close_asks",
        json!({"sessionId":manager["id"],"askIds":[ask["askId"]]}),
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "the cards after the answer", |columns| {
        columns == expected("Your turn: Which bank?")
    });

    // An opened card brings what waits for it to the top of the other columns.
    app.request(
        "ui.open_board",
        json!({"projectRoot":project,"taskId":"12"}),
    );
    wait_board(&app, "the card after the opened one on top", |columns| {
        columns
            .first()
            .is_some_and(|(_, cards)| cards[0] == "Send the bill | Waits for Pay by card | 0")
    });
}

/// Answers the board's questions about beads from a file.
fn write_fake_bd(app: &App) {
    let fake_bd = app.directory.path().join("fake-bd");
    // Fails without --readonly: agtk may not change the tasks.
    std::fs::write(
        &fake_bd,
        "#!/bin/sh\n[ \"$1\" = --readonly ] || exit 3\ncase \"$2\" in\n  list) cat \"$AGTK_BD_ISSUES_FILE\" ;;\n  statuses) printf '%s' '{\"custom_statuses\":[{\"name\":\"review\",\"category\":\"wip\"}]}' ;;\n  *) exit 2 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_bd, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A task as beads lists it.
fn issue(id: &str, title: &str, status: &str, needs: &[&str]) -> Value {
    json!({"id":id,"title":title,"status":status,"priority":1,"issue_type":"task",
        "dependencies":needs.iter().map(|need| json!({"depends_on_id":need,"type":"blocks"})).collect::<Vec<_>>()})
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_board_button_opens_the_ticket_of_the_session_and_goes_back() {
    let app = App::new();
    let here = app.directory.path().canonicalize().unwrap();
    let project = here.join("shop");
    let second = here.join("bakery");
    for project in [&project, &second] {
        std::fs::create_dir_all(project.join(".beads")).unwrap();
    }
    write_fake_bd(&app);
    std::fs::write(
        here.join("bd-issues.json"),
        json!([
            issue("sh-1", "Choose a style", "review", &[]),
            issue("sh-2", "Build the shop", "open", &["sh-1"]),
        ])
        .to_string(),
    )
    .unwrap();
    let node = |id: &str| find_node(&app.request("ui.inspect", json!({}))["root"], id).cloned();
    let wait = |what: &str, is_right: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !is_right() {
            assert!(
                Instant::now() < deadline,
                "{what}: {:?} {:?}",
                node("ticket"),
                node("board-toggle")
            );
            thread::sleep(Duration::from_millis(50));
        }
    };
    let is_open = || node("board-toggle").is_some_and(|toggle| toggle["isSelected"] == true);
    let create = |name: &str, project: Option<&std::path::PathBuf>| {
        let cwd = project.unwrap_or(&here);
        let session = app.request(
            "session.create",
            json!({"kind":"claude","cwd":cwd,"projectRoot":project,"name":name}),
        );
        session["id"].as_str().unwrap().to_owned()
    };

    let styling = create("sh-1 style", Some(&project));
    app.request("session.select", json!({"sessionId":styling}));
    wait("the ticket above its session", &|| {
        node("ticket").is_some_and(|ticket| {
            let label = ticket["label"].as_str().unwrap();
            label.starts_with("sh-1 Choose a style | Review | ") && label.ends_with(" | 1")
        })
    });
    assert!(!is_open());

    app.activate_action("show-board");
    wait("the board with the session's card open", &|| {
        node("board-detail").is_some_and(|detail| detail["label"] == "Choose a style")
    });
    assert!(is_open() && node("ticket").is_none());
    app.activate_action("show-board");
    wait("the session again", &|| {
        !is_open() && node("ticket").is_some()
    });
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        styling
    );
    assert_eq!(node("terminal-pane").unwrap()["isVisible"], true);

    // A session without a ticket opens the board and no card.
    let manager = create("manager", Some(&project));
    app.request("session.select", json!({"sessionId":manager}));
    assert!(node("ticket").is_none());
    app.activate_action("show-board");
    wait("the board without a card", &|| {
        node("board").is_some() && node("board-detail").is_none()
    });

    // That session runs, so it stands above the columns; the one with a ticket
    // has its card.
    let loose = |id: &str| {
        let label = node(&format!("board-loose-{id}"))?["label"].clone();
        Some(label.as_str().unwrap().to_owned())
    };
    assert_eq!(loose(&styling), None);
    app.request(
        "session.report_turn_end",
        json!({"sessionId":manager,"outcome":"question","question":"Which style?"}),
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait("the manager above the columns", &|| {
        loose(&manager).as_deref() == Some("manager | asks you something")
    });
    // The agent it starts works on a ticket, so that one has a card.
    let started = app.request_body_from(
        Some(&manager),
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"sh-2 shop"}),
    );
    let ResponseBody::Success(started) = started else {
        panic!("{started:?}");
    };
    let started = started["id"].as_str().unwrap();
    app.request(
        "session.set_state",
        json!({"sessionId":started,"state":"busy"}),
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait("how the manager's agents stand", &|| {
        loose(&manager).as_deref() == Some("manager | asks you something · agents: 1 working")
    });
    assert_eq!(loose(started), None);
    app.request(
        "session.set_state",
        json!({"sessionId":manager,"state":"idle","conversationId":"manager-1"}),
    );
    app.request("session.park", json!({"sessionId":manager}));
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait("the board without the parked manager", &|| {
        node("board").is_some() && loose(&manager).is_none()
    });

    // The board's title leads to the other boards, and the button still back.
    app.activate_target_action("project-board", second.to_str().unwrap());
    wait("the other board", &|| {
        node("board").is_some_and(|board| board["label"] == second.to_str().unwrap())
    });
    app.activate_action("show-board");
    wait("the session the user came from", &|| {
        node("terminal-pane").is_some_and(|pane| pane["isVisible"] == true)
    });

    // Outside a project with a board the button goes to the last one.
    let notes = create("notes", None);
    app.request("session.select", json!({"sessionId":notes}));
    app.activate_action("show-board");
    wait("the last board", &|| {
        node("board").is_some_and(|board| board["label"] == second.to_str().unwrap())
    });
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_opened_card_borrows_the_right_sidebar() {
    let app = App::new();
    let project = app.directory.path().canonicalize().unwrap().join("shop");
    std::fs::create_dir_all(project.join(".beads")).unwrap();
    write_fake_bd(&app);
    std::fs::write(
        app.directory.path().join("bd-issues.json"),
        json!([
            issue("sh-1", "Choose a style", "open", &[]),
            issue("sh-2", "Build the shop", "open", &["sh-1"]),
        ])
        .to_string(),
    )
    .unwrap();
    let session = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"manager"}),
    );
    let node = |id: &str| find_node(&app.request("ui.inspect", json!({}))["root"], id).cloned();
    // Whether the sidebar is open, its page and the card that shows in it.
    let sidebar = || {
        let card = node("board-detail").filter(|card| card["isVisible"] == true);
        (
            node("changes-sidebar").unwrap()["isVisible"] == true,
            node("changes-header").unwrap()["label"].clone(),
            card.map(|card| card["label"].clone()),
        )
    };
    let wait = |what: &str, is_open: bool, page: &str, card: Option<&str>| {
        let expected = (is_open, json!(page), card.map(|card| json!(card)));
        let deadline = Instant::now() + Duration::from_secs(8);
        while sidebar() != expected {
            assert!(Instant::now() < deadline, "{what}: {:?}", sidebar());
            thread::sleep(Duration::from_millis(50));
        }
    };
    let open_card = |id: &str| {
        app.request("ui.open_board", json!({"projectRoot":project,"taskId":id}));
    };
    let leave = || app.request("session.select", json!({"sessionId":session["id"]}));
    let preference = |key: &str| {
        let store = Store::open(&app.paths.database()).unwrap();
        store.preference(key).unwrap()
    };

    // The card opens the closed sidebar, which closes again with it.
    wait("a closed sidebar", false, "Changes", None);
    open_card("sh-1");
    wait("the card", true, "Task", Some("Choose a style"));
    open_card("sh-2");
    wait("the next card", true, "Task", Some("Build the shop"));
    leave();
    wait("the closed sidebar again", false, "Changes", None);

    // An open sidebar goes back to the page it had.
    app.request("ui.show", json!({"surface":"files"}));
    wait("the files", true, "Files", None);
    open_card("sh-1");
    wait(
        "the card over the files",
        true,
        "Task",
        Some("Choose a style"),
    );
    leave();
    wait("the files again", true, "Files", None);

    // With another page in front the card is still open, and it can come back.
    open_card("sh-1");
    wait("the card once more", true, "Task", Some("Choose a style"));
    app.request("ui.show", json!({"surface":"brief"}));
    wait("the brief", true, "Brief", None);
    assert_eq!(node("board-detail").unwrap()["label"], "Choose a style");
    open_card("sh-1");
    wait(
        "the card over the brief",
        true,
        "Task",
        Some("Choose a style"),
    );
    leave();
    wait("the brief again", true, "Brief", None);

    // A card is no choice of a page, so a restart does not bring one back.
    open_card("sh-1");
    wait("the last card", true, "Task", Some("Choose a style"));
    thread::sleep(Duration::from_millis(300));
    assert_eq!(preference("changesSidebarPage"), Some(json!("brief")));
    let pages = preference("changesSidebarPages").unwrap_or_default();
    assert!(!pages.to_string().contains("task"), "{pages}");
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn a_double_click_on_a_card_goes_to_its_session() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::maximized();
    let project = app.directory.path().canonicalize().unwrap().join("shop");
    std::fs::create_dir_all(project.join(".beads")).unwrap();
    write_fake_bd(&app);
    std::fs::write(
        app.directory.path().join("bd-issues.json"),
        json!([
            issue("sh-1", "Choose a style", "open", &[]),
            issue("sh-2", "Build the shop", "review", &[]),
        ])
        .to_string(),
    )
    .unwrap();
    let create = |name: &str| {
        let session = app.request(
            "session.create",
            json!({"kind":"claude","cwd":project,"projectRoot":project,"name":name}),
        );
        session["id"].as_str().unwrap().to_owned()
    };
    let building = create("sh-2 shop");
    let manager = create("manager");
    app.request("session.select", json!({"sessionId":manager}));

    let node = |id: &str| find_node(&app.request("ui.inspect", json!({}))["root"], id).cloned();
    let selected = || app.request("app.get_state", json!({}))["selectedSessionId"].clone();
    let opened = || node("board-detail").map(|card| card["label"].clone());
    let wait = |what: &str, is_right: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !is_right() {
            assert!(Instant::now() < deadline, "{what}: {:?}", opened());
            thread::sleep(Duration::from_millis(50));
        }
    };

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let send = |path: &str, interface: &str, method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            path,
            interface,
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap()
    };
    let remote = send(
        "/org/gnome/Mutter/RemoteDesktop",
        destination,
        "CreateSession",
        None,
    );
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        send(
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters,
        );
        thread::sleep(Duration::from_millis(40));
    };
    call("Start", None);
    thread::sleep(Duration::from_millis(1_000));
    // Near the right edge of the card, which the opening sidebar moves away.
    let click = |id: &str, count: usize| {
        // The sidebar may still be on its way.
        thread::sleep(Duration::from_millis(800));
        let bounds = node(id).unwrap()["bounds"].clone();
        let at = |key: &str| bounds[key].as_f64().unwrap();
        let x = at("x") + at("width") - 30.0;
        let y = at("y") + at("height") / 2.0;
        for motion in [(-10000.0, -10000.0), (x, y)] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
        }
        for _ in 0..count {
            for down in [true, false] {
                call("NotifyPointerButton", Some((272_i32, down).to_variant()));
            }
            // Time for the first click to open the card.
            thread::sleep(Duration::from_millis(60));
        }
    };

    // One click opens the card, and a later one closes it.
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait("the board", &|| node("board-card-sh-2").is_some());
    click("board-card-sh-2", 1);
    wait("the card", &|| opened() == Some(json!("Build the shop")));
    click("board-card-sh-2", 1);
    wait("the closed card", &|| opened().is_none());
    assert_eq!(selected(), manager);

    // A double-click goes to the session, and the sidebar closes again.
    click("board-card-sh-2", 2);
    wait("the session of the card", &|| {
        selected() == building
            && node("terminal-pane").is_some_and(|pane| pane["isVisible"] == true)
            && node("changes-sidebar").unwrap()["isVisible"] == false
    });

    // Without a session there is only the card to open.
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait("the board again", &|| node("board-card-sh-1").is_some());
    click("board-card-sh-1", 2);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(opened(), Some(json!("Choose a style")));
    assert_eq!(selected(), building);
    // Also when it was open already, and the first click closes it.
    click("board-card-sh-1", 2);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(opened(), Some(json!("Choose a style")));
    call("Stop", None);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_board_of_a_project_without_a_ticket_system_has_its_sessions() {
    let app = App::new();
    let here = app.directory.path().canonicalize().unwrap();
    let project = here.join("letters");
    std::fs::create_dir_all(&project).unwrap();
    let logs = here.join("codex/sessions/2026/09/15");
    std::fs::create_dir_all(&logs).unwrap();
    let write_log = |id: &str, prompt: &str, cwd: &std::path::Path| {
        let lines = [
            json!({"type":"session_meta","payload":{"id":id,"cwd":cwd,"git":{"branch":id}}}),
            json!({"type":"response_item","payload":{"role":"user","content":prompt}}),
            json!({"type":"response_item","payload":{"role":"assistant","content":"Done."}}),
        ];
        let name = format!("rollout-2026-09-15T10-00-00-{id}.jsonl");
        std::fs::write(
            logs.join(name),
            lines.map(|line| line.to_string()).join("\n"),
        )
        .unwrap();
    };
    for args in [
        &["init", "-q", "letters"][..],
        &[
            "-C",
            "letters",
            "remote",
            "add",
            "origin",
            "git@github.com:me/letters.git",
        ][..],
    ] {
        let git = Command::new("git").args(args).current_dir(&here).status();
        assert!(git.unwrap().success());
    }
    // The branches come in the order of their names: b0 is codex-old-1.
    let pull_request = |number: u64, state: &str| {
        json!({"nodes":[{"number":number,"title":"Letters","state":state,"isDraft":false,
            "url":format!("https://github.com/me/letters/pull/{number}"),"viewerDidAuthor":true,
            "headRepository":{"nameWithOwner":"me/letters"}}]})
    };
    let answer = json!({"data":{"r0":{"defaultBranchRef":{"name":"main"},
        "b0":pull_request(3, "MERGED"),"b1":pull_request(4, "OPEN")}}});
    let fake_gh = here.join("fake-gh");
    std::fs::write(
        &fake_gh,
        format!("#!/bin/sh\n[ \"$1 $2\" = 'api graphql' ] || exit 2\necho '{answer}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&fake_gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    write_log("codex-old-1", "Find the old letters", &project);
    write_log("codex-other-1", "Something else", &here);
    let create = |name: &str| {
        let session = app.request(
            "session.create",
            json!({"kind":"codex","command":"/bin/sh","args":["-c","exec sleep 60"],
                "cwd":project,"projectRoot":project,"name":name}),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.request("session.set_state", json!({"sessionId":id,"state":"idle"}));
        id
    };
    let writing = create("write the letters");
    let sending = create("send the letters");
    let stamps = create("buy stamps");
    app.request(
        "session.report_turn_end",
        json!({"sessionId":writing,"outcome":"question","question":"Which paper?"}),
    );
    app.request(
        "session.set_waiting_on_others",
        json!({"sessionId":sending,"awaitedSessionId":writing}),
    );
    write_log("codex-stamps-1", "Buy stamps for the letters", &project);
    app.request(
        "session.set_state",
        json!({"sessionId":stamps,"state":"idle","conversationId":"codex-stamps-1"}),
    );
    app.request("session.park", json!({"sessionId":stamps}));

    let columns = |parked: &[&str], done: &[&str]| {
        let column = |title: &str, cards: &[&str]| {
            let cards = cards
                .iter()
                .map(|card| (*card).to_owned())
                .collect::<Vec<_>>();
            (format!("{title} {}", cards.len()), cards)
        };
        vec![
            column(
                "In progress",
                &[
                    "write the letters | Your turn: Which paper? | 1",
                    "send the letters | Waits for write the letters | 0",
                ],
            ),
            column("Parked", parked),
            column("Done", done),
        ]
    };
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "the sessions as tasks", |shown| {
        shown
            == columns(
                &["buy stamps | Put away for later | 0"],
                &["Find the old letters |  | 0"],
            )
    });

    // A session has the pull request of its branch, also when it is closed.
    let link =
        |label: &str, number: u64| format!("{label} | https://github.com/me/letters/pull/{number}");
    wait_pull_requests(&app, "board-card-codex-old-1", &[&link("PR 3 merged", 3)]);
    wait_pull_requests(&app, &format!("board-card-{stamps}"), &[&link("PR 4", 4)]);
    wait_pull_requests(&app, &format!("board-card-{writing}"), &[]);

    // Done folds to its name and count, and agtk remembers that.
    app.activate_action("board-toggle-done");
    wait_board(&app, "Done folded away", |shown| {
        shown.len() == 3 && shown[2] == ("Done 1".to_owned(), Vec::new())
    });
    let is_folded = || {
        let store = Store::open(&app.paths.database()).unwrap();
        store.preference("boardDoneFolded").unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(8);
    while is_folded() != Some(json!(true)) {
        assert!(Instant::now() < deadline, "the fold was not saved");
        thread::sleep(Duration::from_millis(50));
    }
    app.activate_action("board-toggle-done");
    wait_board(&app, "Done with its cards again", |shown| {
        shown.len() == 3 && shown[2].1 == ["Find the old letters |  | 0"]
    });

    // A session that closes is done, and the board shows that right away.
    app.request("session.close", json!({"sessionId":stamps}));
    wait_board(&app, "the closed session gone from Parked", |shown| {
        shown.len() == 3 && shown[1].1.is_empty() && shown[2].1.len() == 2
    });
    // Its conversation is there to go back to.
    app.request(
        "ui.open_board",
        json!({"projectRoot":project,"taskId":"codex-stamps-1"}),
    );
    wait_board(&app, "the closed session under Done", |shown| {
        // Both logs are as old, so either can come first.
        let mut done = shown[2].1.clone();
        done.sort();
        shown[1].1.is_empty()
            && done
                == [
                    "Buy stamps for the letters |  | 0",
                    "Find the old letters |  | 0",
                ]
    });
    let inspection = app.request("ui.inspect", json!({}));
    let detail = find_node(&inspection["root"], "board-detail").unwrap();
    assert_eq!(detail["label"], "Buy stamps for the letters");
    assert_eq!(
        detail["children"][0]["label"],
        "Buy stamps for the letters, closed"
    );

    // From a session the board opens on that session, which has no bar of its own.
    app.request("session.select", json!({"sessionId":sending}));
    let inspection = app.request("ui.inspect", json!({}));
    assert!(find_node(&inspection["root"], "ticket").is_none());
    app.activate_action("show-board");
    wait_board(&app, "the board again", |shown| !shown.is_empty());
    let inspection = app.request("ui.inspect", json!({}));
    let detail = find_node(&inspection["root"], "board-detail").unwrap();
    assert_eq!(detail["label"], "send the letters");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_board_shows_the_tasks_and_follows_the_sessions_on_them() {
    let app = App::new();
    let project = app.directory.path().join("shop");
    std::fs::create_dir_all(project.join(".beads")).unwrap();
    let project = project.canonicalize().unwrap();
    write_fake_bd(&app);
    let write_issues = |issues: Value| {
        std::fs::write(
            app.directory.path().join("bd-issues.json"),
            issues.to_string(),
        )
        .unwrap();
    };
    write_issues(json!([
        issue("sh-1", "Choose a style", "review", &[]),
        issue("sh-2", "Build the shop", "open", &["sh-1"]),
        issue("sh-3", "Write the terms", "open", &[]),
        issue("sh-4", "Pick a name", "closed", &[]),
    ]));

    let other = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    let refused = app.request_body("ui.open_board", json!({"projectRoot":app.directory.path()}));
    assert!(
        matches!(&refused, ResponseBody::Failure(error) if error.code == ErrorCode::InvalidParams),
        "{refused:?}"
    );
    app.request("ui.open_board", json!({"projectRoot":project}));
    let expected = |sh3: &str| {
        vec![
            (
                "Open 2".to_owned(),
                vec![
                    format!("Write the terms | {sh3} | 0"),
                    "Build the shop | Waits for Choose a style | 0".to_owned(),
                ],
            ),
            ("In progress 0".to_owned(), Vec::new()),
            (
                "Review 1".to_owned(),
                vec!["Choose a style | Your turn: review it | 1".to_owned()],
            ),
            ("Closed 1".to_owned(), vec!["Pick a name |  | 0".to_owned()]),
        ]
    };
    wait_board(&app, "the tasks as read", |columns| {
        columns == expected("Can start")
    });

    // A session with the id in its name works on the task; its question is the user's.
    let agent = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"sh-3 terms"}),
    );
    let agent_id = agent["id"].as_str().unwrap();
    app.request(
        "session.report_turn_end",
        json!({"sessionId":agent_id,"outcome":"question","question":"Which law?"}),
    );
    // Reopening draws at once, also while the test window is not the active one.
    app.request(
        "ui.open_board",
        json!({"projectRoot":project,"taskId":"sh-3"}),
    );
    wait_board(&app, "the agent's question on its card", |columns| {
        columns == expected("Your turn: Which law?")
    });
    let inspection = app.request("ui.inspect", json!({}));
    let detail = find_node(&inspection["root"], "board-detail").unwrap();
    assert_eq!(detail["label"], "Write the terms");
    assert_eq!(
        detail["children"][0]["label"],
        "sh-3 terms, asks you something"
    );

    // What the board had to wait for is done, so the next task can start.
    write_issues(json!([
        issue("sh-1", "Choose a style", "closed", &[]),
        issue("sh-2", "Build the shop", "open", &["sh-1"]),
    ]));
    app.request("ui.open_board", json!({"projectRoot":project}));
    wait_board(&app, "the tasks read again", |columns| {
        columns
            .first()
            .is_some_and(|(_, cards)| *cards == ["Build the shop | Can start | 0"])
    });

    // Closing the session behind the board leaves the board in view.
    app.request("session.close", json!({"sessionId":other["id"]}));
    let inspection = app.request("ui.inspect", json!({}));
    assert!(find_node(&inspection["root"], "board").is_some());

    // A session takes the board's place, and the board is still there to go back to.
    app.request("session.select", json!({"sessionId":agent_id}));
    let inspection = app.request("ui.inspect", json!({}));
    assert!(find_node(&inspection["root"], "board").is_none());
    assert_eq!(
        find_node(&inspection["root"], "terminal-pane").unwrap()["isVisible"],
        true
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn metadata_and_child_survive_ui_restart() {
    let mut app = App::new();
    let session = app.request("session.create", json!({"kind":"custom","command":"/bin/sh","args":["-c","stty -echo; printf '__AGTK_PID_%s__\\n' \"$$\"; exec /bin/sh -i"],"name":"before rename","cwd":app.directory.path(),"projectRoot":app.directory.path()}));
    let id = session["id"].as_str().unwrap();
    app.request(
        "session.rename",
        json!({"sessionId":id,"name":"durable name"}),
    );
    let text = app.wait_text(id, "__AGTK_PID_");
    let pid = text
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("__AGTK_PID_")?
                .strip_suffix("__")?
                .parse::<u32>()
                .ok()
        })
        .expect("rendered child PID");
    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    let recovered = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(recovered["name"], "durable name");
    assert_eq!(recovered["kind"], "custom");
    assert_eq!(recovered["cwd"], app.directory.path().to_str().unwrap());
    assert_eq!(state["selectedSessionId"], id);
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"printf '__AGTK_PID_%s__\\n' \"$$\"","appendEnter":true}),
    );
    app.wait_text(id, &format!("__AGTK_PID_{pid}__"));
    app.request("session.close", json!({"sessionId":id}));
    assert!(
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn workspace_inspection_preserves_two_pane_tui_structure() {
    let app = App::new();
    let inspection = app.request("ui.inspect", json!({}));
    let root = inspection["root"].as_object().unwrap();
    assert_eq!(root["isVisible"], true);
    let children = root["children"].as_array().unwrap();
    let surface_anchors = children[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "surface-anchors")
        .unwrap();
    let pull_requests = surface_anchors["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "pull-requests")
        .unwrap();
    assert_eq!(pull_requests["isSelected"], false);
    let ids = children
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["sidebar", "terminal-pane", "status-bar"]);
    let sidebar = children
        .iter()
        .find(|node| node["id"] == "sidebar")
        .unwrap();
    assert_eq!(sidebar["role"], "complementary");
    assert_eq!(sidebar["children"][0]["id"], "brand");
    assert_eq!(sidebar["children"][1]["id"], "sessions");
    assert_eq!(sidebar["children"][2]["id"], "sidebar-controls");
    assert_eq!(children[1]["role"], "main");
    let sidebar_control_ids = sidebar["children"][2]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        sidebar_control_ids,
        ["shortcuts", "appearance", "launch", "sidebar-toggle"]
    );
    let context_ids = children[1]["children"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(context_ids, ["context-input", "pr-context"]);
    let context_input_ids = children[1]["children"][0]["children"][0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(context_input_ids, ["last-input"]);
    assert_eq!(
        app.request("ui.show", json!({"surface":"launch"}))["shown"],
        true
    );
    let inspection = app.request("ui.inspect", json!({}));
    let launch = inspection["root"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "sidebar")
        .unwrap()["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "sidebar-controls")
        .unwrap()["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "launch")
        .unwrap();
    let launch_child_ids = launch["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        launch_child_ids,
        [
            "launch-pr-branch",
            "launch-review",
            "launch-existing-worktree",
            "launch-project-input",
            "launch-worktree-input",
            "launch-new-worktree",
            "launch-agent",
            "launch-branch",
            "launch-base-branch",
            "launch-cancel",
            "launch-submit"
        ]
    );
    let launch_child = |id: &str| {
        launch["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == id)
            .unwrap()
    };
    assert_eq!(launch_child("launch-existing-worktree")["isVisible"], true);
    assert_eq!(launch_child("launch-existing-worktree")["isSelected"], true);
    assert_eq!(launch_child("launch-worktree-input")["isEnabled"], true);
    assert_eq!(launch_child("launch-new-worktree")["isVisible"], true);
    assert_eq!(launch_child("launch-new-worktree")["isEnabled"], true);
    assert_eq!(launch_child("launch-branch")["isVisible"], true);
    assert_eq!(launch_child("launch-branch")["isEnabled"], false);
    assert_eq!(launch_child("launch-base-branch")["isVisible"], true);
    assert_eq!(launch_child("launch-base-branch")["isEnabled"], false);
    thread::sleep(Duration::from_millis(50));
    // The capture shows the open dialog window.
    let transient = app.request("ui.capture", json!({}));
    assert!(transient["path"].as_str().is_some());
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn reactivating_an_existing_app_presents_the_main_window_not_a_modal() {
    let app = App::new();
    let project = app.directory.path().join("reactivation-project");
    std::fs::create_dir(&project).unwrap();
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":project,
            "projectRoot":project
        }),
    );
    let id = session["id"].as_str().unwrap();
    assert_eq!(
        app.request("ui.show", json!({"surface":"pull-requests"}))["shown"],
        true
    );
    let inspection = app.request("ui.inspect", json!({}));
    assert!(
        inspection["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|child| child["children"].as_array().into_iter().flatten())
            .flat_map(|child| child["children"].as_array().into_iter().flatten())
            .any(|node| node["id"] == "pull-requests" && node["isSelected"] == true)
    );

    app.activate_existing();

    let inspection = app.request("ui.inspect", json!({}));
    assert!(
        inspection["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|child| child["children"].as_array().into_iter().flatten())
            .flat_map(|child| child["children"].as_array().into_iter().flatten())
            .any(|node| node["id"] == "pull-requests" && node["isSelected"] == false)
    );
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn sidebar_width_is_restored_on_ui_restart() {
    let mut app = App::new();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    store.set_preference("sidebarWidth", &json!(480)).unwrap();
    app.start();

    let inspection = app.request("ui.inspect", json!({}));
    let sidebar_width = inspection["root"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "sidebar")
        .unwrap()["bounds"]["width"]
        .as_f64()
        .unwrap();
    assert_eq!(sidebar_width, 480.0);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn window_size_is_restored_on_ui_restart() {
    let mut app = App::new();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    store
        .set_preference("windowSize", &json!({"width": 1300, "height": 700}))
        .unwrap();
    app.start();

    let inspection = app.request("ui.inspect", json!({}));
    let bounds = &inspection["root"]["bounds"];
    assert_eq!(
        (bounds["width"].as_f64(), bounds["height"].as_f64()),
        (Some(1300.0), Some(700.0))
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn status_bar_follows_the_terminal_and_selected_conversation() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }
    let mut app = App::new();
    let session = app.request(
        "session.create",
        json!({"kind":"codex","cwd":app.directory.path(),"name":"usage test"}),
    );
    let id = session["id"].as_str().unwrap();
    let logs = app.directory.path().join("codex/sessions/2026/10/06");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("rollout-usage-test.jsonl"),
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "total_token_usage":{"input_tokens":1000,"output_tokens":200},
        "last_token_usage":{"total_tokens":250},"model_context_window":1000}}})
        .to_string()
            + "\n",
    )
    .unwrap();
    app.request(
        "session.set_state",
        json!({"sessionId":id,"state":"idle","conversationId":"usage-test"}),
    );
    app.request("session.select", json!({"sessionId":id}));
    for width in [1200, 800] {
        app.stop();
        Store::open(&app.paths.database())
            .unwrap()
            .set_preference("windowSize", &json!({"width":width,"height":700}))
            .unwrap();
        app.start();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            let root = &inspection["root"];
            let session = find(root, "session-usage").unwrap();
            if session["label"].as_str().unwrap().contains("1.2k tokens") {
                assert_eq!(find(root, "context-usage").unwrap()["label"], "25%");
                let bounds = |name| find(root, name).unwrap()["bounds"].clone();
                let terminal = bounds("terminal-pane");
                let account = bounds("account-usage");
                let system = bounds("system-usage");
                // The usage and the buttons after it are centered as one group.
                let left = |b: &Value| b["x"].as_f64().unwrap();
                let right = |b: &Value| left(b) + b["width"].as_f64().unwrap();
                let session = bounds("session-usage");
                let group_right = [
                    "claude-model",
                    "claude-effort",
                    "reader-toggle",
                    "share-clipboard",
                ]
                .into_iter()
                .filter(|name| find(root, name).unwrap()["isVisible"] == true)
                .map(|name| right(&bounds(name)))
                .fold(right(&session), f64::max);
                let center = (left(&session) + group_right) / 2.0;
                assert!(
                    ((left(&terminal) + right(&terminal)) / 2.0 - center).abs() <= 2.0,
                    "{terminal} {session} {group_right}"
                );
                assert!(right(&account) <= left(&session));
                assert!(group_right <= left(&system));
                break;
            }
            assert!(Instant::now() < deadline, "usage did not appear: {session}");
            thread::sleep(Duration::from_millis(50));
        }
    }
    let shell = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    app.request("session.select", json!({"sessionId":shell["id"]}));
    let inspection = app.request("ui.inspect", json!({}));
    assert!(
        !find(&inspection["root"], "session-usage").unwrap()["label"]
            .as_str()
            .unwrap()
            .contains("1.2k")
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_narrow_window_keeps_the_stored_sidebar_width() {
    let mut app = App::new();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    store.set_preference("sidebarWidth", &json!(600)).unwrap();
    store
        .set_preference("changesSidebarOpen", &json!(true))
        .unwrap();
    store
        .set_preference("changesSidebarWidth", &json!(500))
        .unwrap();
    // Too narrow for both panels at their stored widths, so GTK narrows the sidebar.
    store
        .set_preference("windowSize", &json!({"width": 1150, "height": 700}))
        .unwrap();
    app.start();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut shown = 0.0;
    while Instant::now() < deadline {
        let inspection = app.request("ui.inspect", json!({}));
        shown = inspection["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "sidebar")
            .unwrap()["bounds"]["width"]
            .as_f64()
            .unwrap();
        if shown < 600.0 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(shown < 600.0, "sidebar was not narrowed: {shown}");
    // Give a wrongly queued save time to land before checking.
    thread::sleep(Duration::from_millis(500));
    assert_eq!(store.preference("sidebarWidth").unwrap(), Some(json!(600)));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn changes_sidebar_width_is_restored_on_ui_restart() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let mut app = App::new();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    store
        .set_preference("changesSidebarOpen", &json!(true))
        .unwrap();
    store
        .set_preference("changesSidebarWidth", &json!(300))
        .unwrap();
    app.start();

    // The sidebar slides open, so wait for the layout to settle.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut bounds = Value::Null;
    while Instant::now() < deadline {
        let inspection = app.request("ui.inspect", json!({}));
        let changes = find(&inspection["root"], "changes-sidebar").unwrap();
        assert_eq!(changes["isVisible"], true);
        bounds = changes["bounds"].clone();
        if bounds["width"] == 300.0 && bounds["x"] == 900.0 {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("changes sidebar did not settle at 300 px: {bounds}");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn launch_surface_populates_project_and_git_worktree_choices() {
    let app = App::new();
    let project = app.directory.path().join("launch-project");
    std::fs::create_dir(&project).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(&project)
            .status()
            .unwrap();
        assert!(status.success(), "git command failed: {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "agtk test"]);
    git(&["config", "user.email", "agtk@example.test"]);
    std::fs::write(project.join("README"), "launch probe\n").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-qm", "initial"]);

    let session = app.request(
        "session.create",
        json!({
            "kind":"shell",
            "cwd":project,
            "projectRoot":project,
            "name":"launch choices"
        }),
    );
    let id = session["id"].as_str().unwrap();
    assert_eq!(
        app.request("ui.show", json!({"surface":"launch"}))["shown"],
        true
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let inspection = app.request("ui.inspect", json!({}));
        let launch = inspection["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "sidebar")
            .unwrap()["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "sidebar-controls")
            .unwrap()["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "launch")
            .unwrap()
            .clone();
        let options = |input: &str| {
            launch["children"]
                .as_array()
                .unwrap()
                .iter()
                .find(|node| node["id"] == input)
                .unwrap()["children"]
                .as_array()
                .unwrap()
                .len()
        };
        if options("launch-project-input") == 1 && options("launch-worktree-input") == 1 {
            app.request("session.close", json!({"sessionId":id}));
            return;
        }
        thread::sleep(Duration::from_millis(30));
    }
    panic!("launch choices were not populated");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn terminal_appearance_updates_live_and_survives_ui_restart() {
    let mut app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "printf '\\033[31m__THEME_PROBE__\\033[0m\\n'; exec /bin/sh -i"],
            "name":"theme probe",
            "cwd":app.directory.path()
        }),
    );
    let id = session["id"].as_str().unwrap();
    app.wait_text(id, "__THEME_PROBE__");
    let before = app.request("ui.capture", json!({}));

    let appearance = app.request(
        "appearance.set",
        json!({"theme":"tokyo-night","followSystem":false,"font":"Monospace 13","uiFontSize":15}),
    );
    assert_eq!(appearance["theme"], "tokyo-night");
    assert_eq!(appearance["effectiveTheme"], "tokyo-night");
    assert_eq!(appearance["font"], "Monospace 13");
    assert_eq!(appearance["uiFontSize"], 15);
    let after = app.request("ui.capture", json!({}));
    assert_ne!(before["sha256"], after["sha256"]);

    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["appearance"]["theme"], "tokyo-night");
    assert_eq!(state["appearance"]["effectiveTheme"], "tokyo-night");
    assert_eq!(state["appearance"]["followSystem"], false);
    assert_eq!(state["appearance"]["font"], "Monospace 13");
    assert_eq!(state["appearance"]["uiFontSize"], 15);
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn ctrl_scroll_resizes_each_surface_independently() {
    use glib::variant::ToVariant;

    let display = std::env::var("AGTK_TEST_DISPLAY").unwrap();
    assert!(display.contains("agtk-scroll-"));
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    let project = app.directory.path().join("viewer-project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("sample.rs"), "fn before() {}\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "sample.rs"],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        assert!(
            Command::new("git")
                .current_dir(&project)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(project.join("sample.rs"), "fn after() {}\n").unwrap();
    std::fs::write(
        project.join("notes.md"),
        "# Font resizing\n\nPreview text follows the viewer size.\n\n```rust\nfn after() {}\n```\n",
    )
    .unwrap();
    let input_path = app.directory.path().join("wheel-input");
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom", "command":"/bin/sh", "cwd":project,
            "args":["-c", "stty raw -echo; printf '\\033[?1000h\\033[?1006h__FONT_SCROLL__\\r\\n'; cat > \"$1\"", "font-scroll", input_path]
        }),
    );
    let id = session["id"].as_str().unwrap();
    app.wait_text(id, "__FONT_SCROLL__");
    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let key = |code: u32, state: bool| {
        call("NotifyKeyboardKeycode", Some((code, state).to_variant()));
    };
    let wheel = |steps: i32| {
        call(
            "NotifyPointerAxisDiscrete",
            Some((0_u32, steps).to_variant()),
        );
    };
    let move_to = |x: f64, y: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
    };
    let assert_sizes = |ui: u8, font: &str, viewer: u8| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let appearance = app.request("app.get_state", json!({}))["appearance"].clone();
            if appearance["uiFontSize"] == ui
                && appearance["font"] == font
                && appearance["viewerFontSize"] == viewer
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected UI {ui}, terminal {font}, viewer {viewer}: {appearance}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    thread::sleep(Duration::from_millis(300));
    // Super+Up maximizes the disposable window so coordinates start at (0, 0).
    key(125, true);
    key(103, true);
    key(103, false);
    key(125, false);
    thread::sleep(Duration::from_millis(300));
    let input_before_zoom = std::fs::read_to_string(&input_path).unwrap();

    // The terminal keeps keyboard focus while the pointer is over the sidebar.
    move_to(120.0, 250.0);
    key(29, true);
    wheel(-1);
    assert_sizes(14, "Monospace 11", 11);
    wheel(1);
    assert_sizes(13, "Monospace 11", 11);

    move_to(700.0, 350.0);
    for _ in 0..3 {
        wheel(-1);
    }
    assert_sizes(13, "Monospace 14", 11);
    wheel(1);
    assert_sizes(13, "Monospace 13", 11);
    // Smooth touchpad deltas accumulate, including sub-step motion.
    for _ in 0..5 {
        call(
            "NotifyPointerAxis",
            Some((0.0_f64, -10.0_f64, 4_u32).to_variant()),
        );
    }
    call(
        "NotifyPointerAxis",
        Some((0.0_f64, 0.0_f64, 5_u32).to_variant()),
    );
    assert_sizes(13, "Monospace 14", 11);
    assert_eq!(
        std::fs::read_to_string(&input_path).unwrap(),
        input_before_zoom,
        "zoom must not send terminal input"
    );
    key(29, false);
    wheel(-1);
    thread::sleep(Duration::from_millis(100));
    assert_sizes(13, "Monospace 14", 11);
    let input = std::fs::read_to_string(&input_path).unwrap();
    assert!(
        input.contains("\x1b[<64;"),
        "ordinary scrolling must still reach the terminal: {input:?}"
    );

    // Limits apply independently: UI at its maximum must not block terminal zoom.
    app.request(
        "appearance.set",
        json!({"uiFontSize":24, "font":"Monospace 31"}),
    );
    key(29, true);
    wheel(-1);
    assert_sizes(24, "Monospace 32", 11);
    wheel(-1);
    move_to(120.0, 250.0);
    wheel(-1);
    thread::sleep(Duration::from_millis(100));
    assert_sizes(24, "Monospace 32", 11);
    app.request(
        "appearance.set",
        json!({"uiFontSize":9, "font":"Monospace 6"}),
    );
    wheel(1);
    move_to(700.0, 350.0);
    wheel(1);
    thread::sleep(Duration::from_millis(100));
    assert_sizes(9, "Monospace 6", 11);
    key(29, false);
    app.request(
        "appearance.set",
        json!({"uiFontSize":13, "font":"Monospace 14"}),
    );
    app.activate_action("increase-font-size");
    assert_sizes(14, "Monospace 15", 12);
    let wait_for_viewer = || {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            if inspection.to_string().contains("rendered:") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "viewer did not render: {inspection}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    app.request("ui.open_file", json!({"sessionId":id,"path":"sample.rs"}));
    wait_for_viewer();
    move_to(700.0, 350.0);
    let before = app.request("ui.capture", json!({}));
    key(29, true);
    wheel(-1);
    assert_sizes(14, "Monospace 15", 13);
    key(29, false);
    let after = app.request("ui.capture", json!({}));
    assert_ne!(before["sha256"], after["sha256"], "viewer must resize live");
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        for (name, capture) in [("font-before.png", &before), ("font-after.png", &after)] {
            std::fs::copy(
                capture["path"].as_str().unwrap(),
                std::path::Path::new(&target).join(name),
            )
            .unwrap();
        }
    }

    app.request(
        "ui.open_diff",
        json!({"sessionId":id,"path":"sample.rs","scope":"unstaged"}),
    );
    wait_for_viewer();
    move_to(700.0, 350.0);
    key(29, true);
    wheel(-1);
    assert_sizes(14, "Monospace 15", 14);
    wheel(-100);
    assert_sizes(14, "Monospace 15", 48);
    wheel(100);
    assert_sizes(14, "Monospace 15", 8);
    wheel(-6);
    assert_sizes(14, "Monospace 15", 14);
    key(29, false);

    app.request("ui.open_file", json!({"sessionId":id,"path":"notes.md"}));
    wait_for_viewer();
    move_to(700.0, 350.0);
    let before = app.request("ui.capture", json!({}));
    key(29, true);
    wheel(-3);
    assert_sizes(14, "Monospace 15", 17);
    key(29, false);
    let after = app.request("ui.capture", json!({}));
    assert_ne!(
        before["sha256"], after["sha256"],
        "Markdown preview must resize live"
    );
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        for (name, capture) in [
            ("markdown-before.png", &before),
            ("markdown-after.png", &after),
        ] {
            std::fs::copy(
                capture["path"].as_str().unwrap(),
                std::path::Path::new(&target).join(name),
            )
            .unwrap();
        }
    }
    call("Stop", None);

    let store = Store::open(&app.paths.database()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while store.preference("appearance").unwrap().unwrap()["viewerFontSize"] != 17 {
        assert!(Instant::now() < deadline, "font size was not saved");
        thread::sleep(Duration::from_millis(30));
    }
    app.stop();
    app.start();
    let appearance = app.request("app.get_state", json!({}))["appearance"].clone();
    assert_eq!(appearance["uiFontSize"], 14);
    assert_eq!(appearance["font"], "Monospace 15");
    assert_eq!(appearance["viewerFontSize"], 17);
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn emacs_actions_use_the_selected_sessions_repository_context() {
    let app = App::new();
    let project = app.directory.path().join("emacs-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    std::fs::write(project.join("tracked"), "base").unwrap();
    for args in [&["add", "tracked"][..], &["commit", "-qm", "base"][..]] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":project,
            "projectRoot":project,
            "worktreePath":project,
            "name":"emacs probe"
        }),
    );
    let id = session["id"].as_str().unwrap();

    let magit = app.request("session.open_magit", json!({"sessionId":id}));
    assert_eq!(magit["action"], "magit");
    assert_eq!(magit["path"], project.to_str().unwrap());
    let args = std::fs::read_to_string(app.directory.path().join("emacs-args")).unwrap();
    assert!(args.contains("magit-status"));
    let review = app.request("session.open_branch_review", json!({"sessionId":id}));
    assert_eq!(review["action"], "branch-review");
    let args = std::fs::read_to_string(app.directory.path().join("emacs-args")).unwrap();
    assert!(args.contains("branch-review"));
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_claude_launch_without_a_model_gets_the_saved_default() {
    let mut app = App::new();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference(
            "claudeDefaults",
            &json!({"model":"claude-opus-5-6","effort":"xhigh"}),
        )
        .unwrap();
    app.start();
    let create = |name: &str, args: Value| {
        app.request(
            "session.create",
            json!({"kind":"claude","cwd":app.directory.path(),"name":name,"args":args}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let plain = create("default probe", json!([]));
    app.wait_text(&plain, "__RESTORE_ARGS_--model_claude-opus-5-6__");
    // A launch that names its model keeps it.
    let chosen = create("chosen probe", json!(["--model", "sonnet"]));
    app.wait_text(&chosen, "__RESTORE_ARGS_--model_sonnet__");
    for id in [plain, chosen] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn claude_model_presets_are_exact_provider_only_and_durable() {
    let mut app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"claude",
            "cwd":app.directory.path(),
            "name":"claude preset probe"
        }),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    // A fresh Claude session only gets the agtk hook settings.
    app.wait_text(&id, "__RESTORE_ARGS_--settings_");

    let inspection = app.request("ui.inspect", json!({}));
    let status_bar = inspection["root"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "status-bar")
        .unwrap();
    let claude_model = status_bar["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "claude-model")
        .unwrap();
    assert_eq!(claude_model["isVisible"], true);
    assert_eq!(claude_model["isEnabled"], true);
    assert_eq!(
        app.request("ui.show", json!({"surface":"claude-models"}))["shown"],
        true
    );
    let capture = app.request("ui.capture", json!({}));
    assert!(capture["path"].as_str().is_some());

    let applied = app.request(
        "claude.preset_apply",
        json!({"sessionId":id,"presetId":"opus-high"}),
    );
    assert_eq!(applied["commandsSent"], 2);
    app.wait_text(&id, "__INPUT_/model opus__");
    app.wait_text(&id, "__INPUT_/effort high__");

    app.request(
        "claude.presets_set",
        json!({"presets":[{
            "id":"focused",
            "name":"Focused",
            "model":"sonnet",
            "effort":"xhigh"
        }]}),
    );
    app.stop();
    app.start();
    app.request(
        "claude.preset_apply",
        json!({"sessionId":id,"presetId":"focused"}),
    );
    app.wait_text(&id, "__INPUT_/model sonnet__");
    app.wait_text(&id, "__INPUT_/effort xhigh__");

    let shell = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":app.directory.path(),
            "name":"not claude"
        }),
    );
    let shell_id = shell["id"].as_str().unwrap();
    match app.request_body(
        "claude.preset_apply",
        json!({"sessionId":shell_id,"presetId":"focused"}),
    ) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        response => panic!("preset unexpectedly reached a non-Claude session: {response:?}"),
    }
    app.request("session.close", json!({"sessionId":shell_id}));
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn mark_all_read_closes_the_pr_updates_that_are_listed() {
    let mut app = App::new();
    let project = app.directory.path().canonicalize().unwrap().join("project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let pr = |id: u64, author: &str| {
        json!({
            "pullRequestId":id,
            "title":format!("PR {id}"),
            "sourceRefName":format!("refs/heads/branch-{id}"),
            "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z",
            "isDraft":false,
            "createdBy":{"displayName":author,"uniqueName":format!("{author}@example.com")},
            "lastMergeSourceCommit":{"commitId":"0123456789abcdef"},
            "mergeStatus":"succeeded",
            "reviewers":[{"displayName":"reviewer","uniqueName":"reviewer@example.com","vote":0}]
        })
    };
    // The signed-in user is reviewer@example.com, so 42 is their own PR.
    std::fs::write(
        app.directory.path().join("azure-prs.json"),
        json!([pr(42, "reviewer"), pr(43, "colleague")]).to_string(),
    )
    .unwrap();
    std::fs::write(
        app.directory.path().join("azure-threads.json"),
        json!({"value":[{"id":4,"status":"active","comments":[{
            "id":1,"commentType":"text","content":"Why this?",
            "publishedDate":"2026-10-01T10:00:00Z","lastUpdatedDate":"2026-10-01T10:00:00Z",
            "author":{"displayName":"Third","uniqueName":"third@example.com"}
        }]}]})
        .to_string(),
    )
    .unwrap();
    let id = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // My PRs leaves the updates on other PRs open; All closes those too.
    for (only_mine, expected) in [
        (true, &["42:comment:4:1"][..]),
        (
            false,
            &["42:comment:4:1", "43:comment:4:1", "43:published"][..],
        ),
    ] {
        app.stop();
        let store = Store::open(&app.paths.database()).unwrap();
        let mut preferences = store
            .preference("pullRequests")
            .unwrap()
            .unwrap_or_else(|| json!({}));
        preferences["updatesOnlyMine"] = json!(only_mine);
        store.set_preference("pullRequests", &preferences).unwrap();
        app.start();
        app.request("session.select", json!({"sessionId":id}));
        app.request("pr.list", json!({"projectRoot":project}));
        app.activate_action("updates-read-all");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let preferences = store.preference("pullRequests").unwrap().unwrap();
            let closed = preferences["updatesClosed"]
                .as_object()
                .map(|closed| closed.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            if closed == expected {
                break;
            }
            assert!(Instant::now() < deadline, "{closed:?}");
            thread::sleep(Duration::from_millis(30));
        }
    }
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn azure_pr_attention_and_review_launch_use_the_project_context() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let app = App::new();
    let project = app.directory.path().join("azure-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Test"][..],
        &["config", "user.email", "test@example.com"][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    // The origin is an Azure URL for detection, rewritten to a local bare
    // repository so review checkouts can fetch the PR branches.
    let origin = app.directory.path().join("azure-origin.git");
    let origin_text = origin.to_str().unwrap().to_owned();
    let rewrite = format!("url.{origin_text}.insteadOf");
    assert!(
        Command::new("git")
            .args(["init", "-q", "--bare", &origin_text])
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(project.join("tracked"), "base").unwrap();
    for args in [
        &["add", "tracked"][..],
        &["commit", "-qm", "base"][..],
        &["branch", "-M", "feature"][..],
        &["branch", "later-attention"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
        &[
            "config",
            &rewrite,
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
        &["push", "-q", "origin", "feature", "later-attention"][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let project = project.canonicalize().unwrap();
    let review_checkout = |id: u64| {
        app.directory
            .path()
            .canonicalize()
            .unwrap()
            .join(format!("worktrees/azure-project/pr-{id}"))
    };

    let pr = |id: u64, branch: &str| {
        json!({
            "pullRequestId":id,
            "title":format!("Review {branch}"),
            "sourceRefName":format!("refs/heads/{branch}"),
            "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z",
            "isDraft":false,
            "createdBy":{"displayName":"Colleague","uniqueName":"colleague@example.com"},
            "lastMergeSourceCommit":{"commitId":"0123456789abcdef"},
            "mergeStatus":"succeeded",
            "reviewers":[]
        })
    };
    let pr_file = app.directory.path().join("azure-prs.json");
    std::fs::write(
        &pr_file,
        serde_json::to_vec(&json!([pr(42, "feature")])).unwrap(),
    )
    .unwrap();

    let baseline = app.request("pr.list", json!({"projectRoot":project}));
    assert_eq!(baseline["pullRequests"][0]["attention"], Value::Null);
    assert_eq!(
        baseline["pullRequests"][0]["worktreePath"],
        project.to_str().unwrap()
    );

    std::fs::write(
        &pr_file,
        serde_json::to_vec(&json!([pr(42, "feature"), pr(43, "review-me")])).unwrap(),
    )
    .unwrap();
    let changed = app.request("pr.list", json!({"projectRoot":project}));
    let added = changed["pullRequests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["pullRequest"]["id"] == 43)
        .unwrap();
    assert_eq!(added["attention"], "new");
    assert_eq!(
        app.request("app.get_state", json!({}))["attention"]["count"],
        1
    );
    assert_eq!(
        app.request(
            "pr.acknowledge",
            json!({"projectRoot":project,"pullRequestId":43,"marker":"published"})
        )["acknowledged"],
        false
    );
    assert_eq!(
        app.request(
            "pr.acknowledge",
            json!({"projectRoot":project,"pullRequestId":43,"marker":"new"})
        )["acknowledged"],
        true
    );
    assert_eq!(
        app.request("app.get_state", json!({}))["attention"]["count"],
        0
    );

    // The user is busy in another session when the review starts.
    app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    let review = app.request(
        "pr.launch_review",
        json!({"projectRoot":project,"pullRequestId":42}),
    );
    assert_eq!(review["name"], "review: PR #42");
    // Each review runs in its own detached checkout at the PR tip.
    assert_eq!(review["cwd"], review_checkout(42).to_str().unwrap());
    assert_eq!(
        review["worktreePath"],
        review_checkout(42).to_str().unwrap()
    );
    assert_eq!(review["projectRoot"], project.to_str().unwrap());
    // A review never takes the selection away from what the user was doing.
    assert_eq!(review["isSelected"], false);
    let review_id = review["id"].as_str().unwrap();
    app.request("session.select", json!({"sessionId":review_id}));

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        let pr_context = inspection["root"]["children"][1]["children"][0]["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "pr-context")
            .unwrap();
        if pr_context["isVisible"] == true {
            assert_eq!(pr_context["label"], "PR #42: Review feature");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "PR context did not become visible"
        );
        thread::sleep(Duration::from_millis(30));
    }
    let row_pr = |app: &App, id: &str| -> Value {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], &format!("session-pr-{id}"))
            .cloned()
            .expect("session row has a PR node")
    };
    let review_pr = row_pr(&app, review_id);
    assert_eq!(review_pr["isVisible"], true, "{review_pr}");
    assert_eq!(review_pr["label"], "PR #42");
    let inspection = app.request("ui.inspect", json!({}));
    let caption = find(&inspection["root"], &format!("session-caption-{review_id}")).unwrap();
    assert_eq!(caption["label"], "Colleague · Review feature");

    assert_eq!(
        app.request(
            "pr.set_auto_review",
            json!({"projectRoot":project,"enabled":true})
        )["enabled"],
        true
    );
    std::fs::write(
        &pr_file,
        serde_json::to_vec(&json!([
            pr(42, "feature"),
            pr(43, "review-me"),
            pr(44, "later-attention")
        ]))
        .unwrap(),
    )
    .unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    let deadline = Instant::now() + Duration::from_secs(5);
    let auto_review_id = loop {
        let state = app.request("app.get_state", json!({}));
        if let Some(id) = state["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|session| {
                (session["name"] == "review: PR #44")
                    .then(|| session["id"].as_str().unwrap().to_owned())
            })
        {
            break id;
        }
        assert!(
            Instant::now() < deadline,
            "automatic PR review did not launch"
        );
        thread::sleep(Duration::from_millis(30));
    };
    let state = app.request("app.get_state", json!({}));
    assert_ne!(state["selectedSessionId"], auto_review_id.as_str());
    // The detached review checkout is on no branch, so the review links to its
    // PR by name: in the row at once, and in the PR bar once selected.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let node = row_pr(&app, &auto_review_id);
        if node["isVisible"] == true {
            assert_eq!(node["label"], "PR #44");
            break;
        }
        assert!(Instant::now() < deadline, "row PR button did not appear");
        thread::sleep(Duration::from_millis(30));
    }
    app.request("session.select", json!({"sessionId":auto_review_id}));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        let pr_context = find(&inspection["root"], "pr-context").unwrap();
        if pr_context["isVisible"] == true && pr_context["label"] != "PR #42: Review feature" {
            assert_eq!(pr_context["label"], "PR #44: Review later-attention");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "PR bar did not show the reviewed PR"
        );
        thread::sleep(Duration::from_millis(30));
    }
    thread::sleep(Duration::from_millis(50));
    let capture = app.request("ui.capture", json!({}));
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        let path = std::path::Path::new(capture["path"].as_str().unwrap());
        let _ = std::fs::copy(path, std::path::Path::new(&target).join("session-pr.png"));
    }

    // The dialog opens last, so the capture above shows the main window.
    assert_eq!(
        app.request("ui.show", json!({"surface":"pull-requests"}))["shown"],
        true
    );
    thread::sleep(Duration::from_millis(100));
    let inspection = app.request("ui.inspect", json!({}));
    let pr_node = inspection["root"]["children"][0]["children"][3]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "pull-requests")
        .unwrap();
    assert_eq!(pr_node["isSelected"], true, "PR inspection node: {pr_node}");
    let capture = app.request("ui.capture", json!({}));
    assert!(
        capture["path"].as_str().is_some(),
        "unexpected capture: {capture}"
    );

    // Once PR #42 merges, its review session and checkout go; #44's review stays.
    std::fs::write(
        &pr_file,
        serde_json::to_vec(&json!([pr(43, "review-me"), pr(44, "later-attention")])).unwrap(),
    )
    .unwrap();
    std::fs::write(
        app.directory.path().join("azure-prs.json.show"),
        r#"{"status":"completed"}"#,
    )
    .unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    let deadline = Instant::now() + Duration::from_secs(10);
    while review_checkout(42).exists() {
        assert!(
            Instant::now() < deadline,
            "merged PR review checkout was not removed"
        );
        thread::sleep(Duration::from_millis(30));
    }
    let state = app.request("app.get_state", json!({}));
    let sessions = state["sessions"].as_array().unwrap();
    assert!(!sessions.iter().any(|session| session["id"] == review_id));
    assert!(
        sessions
            .iter()
            .any(|session| session["id"] == auto_review_id.as_str())
    );
    app.request("session.close", json!({"sessionId":auto_review_id}));
    assert!(review_checkout(44).is_dir());

    // A project on the shelf starts no reviews, and its PRs do not count.
    app.request("project.shelve", json!({"root":project}));
    std::fs::write(
        &pr_file,
        json!([pr(44, "later-attention"), pr(45, "later-attention")]).to_string(),
    )
    .unwrap();
    let listed = app.request("pr.list", json!({"projectRoot":project}));
    assert_eq!(listed["pullRequests"].as_array().unwrap().len(), 2);
    match app.request_body(
        "pr.launch_review",
        json!({"projectRoot":project,"pullRequestId":45}),
    ) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        body => panic!("a review started in a shelved project: {body:?}"),
    }
    thread::sleep(Duration::from_millis(700));
    let state = app.request("app.get_state", json!({}));
    let sessions = state["sessions"].as_array().unwrap();
    assert!(
        !sessions
            .iter()
            .any(|session| session["name"] == "review: PR #45")
    );
    assert_eq!(state["attention"]["count"], 0);
    assert!(!review_checkout(45).exists());
    app.request("project.unshelve", json!({"root":project}));
    let state = app.request("app.get_state", json!({}));
    assert!(state["attention"]["count"].as_u64().unwrap() > 0);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_unselected_session_reports_its_current_screen() {
    let app = App::new();
    let shown = app.request("session.create", json!({"kind":"shell"}));
    let hidden = app.request("session.create", json!({"kind":"shell"}));
    let id = hidden["id"].as_str().unwrap();
    app.request("session.select", json!({"sessionId":shown["id"]}));
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"seq 1000 1100","appendEnter":true}),
    );
    // Not the last number: that is in the typed command too.
    let text = app.wait_text(id, "1099");
    assert!(text.contains("1095"), "{text}");
    assert!(!text.contains("1010"), "{text}");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn session_pr_button_shows_a_check_once_a_reviewer_approves() {
    let mut app = App::new();
    let project = app.directory.path().join("approved-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let pr_file = app.directory.path().join("azure-prs.json");
    let write_reviewers = |reviewers: Value| {
        let prs = json!([{
            "pullRequestId":42, "title":"Review feature",
            "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z", "isDraft":false,
            "createdBy":{"displayName":"Colleague","uniqueName":"colleague@example.com"},
            "reviewers":reviewers
        }]);
        std::fs::write(&pr_file, serde_json::to_vec(&prs).unwrap()).unwrap();
    };
    let write_votes = |votes: &[i64]| {
        let reviewers = votes
            .iter()
            .map(|vote| json!({"vote":vote}))
            .collect::<Vec<_>>();
        write_reviewers(json!(reviewers));
    };
    write_votes(&[0, -10]);
    let session = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project,"name":"review: PR #42"}),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    let button = |app: &App| -> Value {
        let inspection = app.request("ui.inspect", json!({}));
        let sessions = &inspection["root"]["children"][0]["children"][1]["children"];
        let session = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-{id}"))
            .unwrap();
        session["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-pr-{id}"))
            .unwrap()
            .clone()
    };
    let marker = |app: &App, kind: &str| -> bool {
        let pr = button(app);
        assert_eq!(pr["isVisible"], true);
        pr["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-pr-{kind}-{id}"))
            .unwrap()["isVisible"]
            == true
    };
    let approved = |app: &App| marker(app, "approved");
    app.request("pr.list", json!({"projectRoot":project}));
    assert!(!approved(&app));
    thread::sleep(Duration::from_millis(300));
    let unapproved_bounds = button(&app)["bounds"].clone();

    // The author approving their own PR does not count.
    write_reviewers(json!([{"uniqueName":"colleague@example.com","vote":10}]));
    app.request("pr.list", json!({"projectRoot":project}));
    assert!(!approved(&app));

    // One approval is enough, also next to a reviewer who disagrees.
    write_votes(&[5, -10]);
    app.request("pr.list", json!({"projectRoot":project}));
    assert!(approved(&app));
    assert!(!marker(&app, "attention"));
    // The check does not push the button or its letters aside.
    thread::sleep(Duration::from_millis(300));
    assert_eq!(button(&app)["bounds"], unapproved_bounds);

    // It stands next to the new comments dot.
    std::fs::write(
        app.directory.path().join("azure-threads.json"),
        serde_json::to_vec(&json!({"value":[{
            "status":"active", "comments":[{
                "commentType":"text", "content":"Please fix this",
                "publishedDate":"2026-10-01T10:00:00Z"
            }]
        }]}))
        .unwrap(),
    )
    .unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    assert!(approved(&app));
    assert!(marker(&app, "attention"));
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        let capture = app.request("ui.capture", json!({}));
        std::fs::copy(
            capture["path"].as_str().unwrap(),
            std::path::Path::new(&target).join("session-pr-approved.png"),
        )
        .unwrap();
    }

    app.stop();
    app.start();
    assert!(approved(&app));

    write_votes(&[0, -10]);
    app.request("pr.list", json!({"projectRoot":project}));
    assert!(!approved(&app));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_session_keeps_its_pr_button_once_the_pr_is_merged() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }
    let mut app = App::new();
    let project = app.directory.path().join("merged-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let pr_file = app.directory.path().join("azure-prs.json");
    let all_file = app.directory.path().join("azure-prs.json.all");
    let show_file = app.directory.path().join("azure-prs.json.show");
    let pr = |id: u64, title: &str| {
        json!({
            "pullRequestId":id, "title":title, "status":"active",
            "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z", "isDraft":false,
            "createdBy":{"displayName":"Reviewer","uniqueName":"reviewer@example.com"},
            "reviewers":[{"uniqueName":"colleague@example.com","vote":10}]
        })
    };
    let write = |path: &std::path::Path, value: Value| {
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    write(&pr_file, json!([pr(42, "First change")]));
    let session = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project,"name":"worker"}),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    app.request("session.select", json!({"sessionId":id}));
    // Waits for the row and the PR bar to show this PR, merged or still open.
    let wait_for = |app: &App, number: u64, title: &str, merged: bool| {
        let bar = format!(
            "PR #{number}{}: {title}",
            if merged { " merged" } else { "" }
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            let root = &inspection["root"];
            let node = |id: String| find(root, &id).unwrap().clone();
            let button = node(format!("session-pr-{id}"));
            let context = node("pr-context".to_owned());
            if button["isVisible"] == true
                && button["label"] == format!("PR #{number}")
                && node(format!("session-pr-merged-{id}"))["isVisible"] == merged
                && node(format!("session-pr-approved-{id}"))["isVisible"] != merged
                && context["isVisible"] == true
                && context["label"] == bar
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected {bar}, got {context} and {button}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    let list = |app: &App| app.request("pr.list", json!({"projectRoot":project}));
    list(&app);
    wait_for(&app, 42, "First change", false);

    // It merged, and is too old for the list of closed PRs.
    write(&pr_file, json!([]));
    write(
        &show_file,
        json!({"status":"completed","closedDate":"2026-09-16T10:00:00Z"}),
    );
    list(&app);
    wait_for(&app, 42, "First change", true);
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        thread::sleep(Duration::from_millis(300));
        let capture = app.request("ui.capture", json!({}));
        std::fs::copy(
            capture["path"].as_str().unwrap(),
            std::path::Path::new(&target).join("session-pr-merged.png"),
        )
        .unwrap();
    }

    // Neither selecting the session, another poll nor a restart takes it away.
    let other = app.request("session.create", json!({"kind":"shell"}));
    app.request("session.select", json!({"sessionId":other["id"]}));
    app.request("session.select", json!({"sessionId":id}));
    thread::sleep(Duration::from_millis(500));
    list(&app);
    wait_for(&app, 42, "First change", true);
    app.stop();
    app.start();
    app.request("session.select", json!({"sessionId":id}));
    list(&app);
    wait_for(&app, 42, "First change", true);

    // The session's next PR takes over, until it merges as well.
    write(&pr_file, json!([pr(50, "Second change")]));
    list(&app);
    wait_for(&app, 50, "Second change", false);
    write(&pr_file, json!([]));
    std::fs::remove_file(&show_file).unwrap();
    let mut merged = pr(50, "Second change");
    merged["status"] = json!("completed");
    let now = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .unwrap();
    merged["closedDate"] = json!(String::from_utf8(now.stdout).unwrap().trim());
    write(&all_file, json!([merged]));
    list(&app);
    wait_for(&app, 50, "Second change", true);

    // A new session on that branch is on the merged PR too.
    let late = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project,"name":"late"}),
    );
    list(&app);
    let inspection = app.request("ui.inspect", json!({}));
    let mark = format!("session-pr-merged-{}", late["id"].as_str().unwrap());
    assert_eq!(find(&inspection["root"], &mark).unwrap()["isVisible"], true);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_agent_hears_the_news_on_its_own_pr_once_it_rests() {
    let mut app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let project = app.directory.path().join("news-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let file = |name: &str| app.directory.path().join(name);
    let (prs, policies, show, threads) = (
        file("azure-prs.json"),
        file("azure-prs.json.policies"),
        file("azure-prs.json.show"),
        file("azure-threads.json"),
    );
    let write = |path: &std::path::Path, value: Value| {
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    // The signed-in user of the fake az wrote it.
    let open_pr = |reviewers: Value| {
        json!([{
            "pullRequestId":42, "title":"First change", "status":"active",
            "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z", "isDraft":false, "mergeStatus":"succeeded",
            "createdBy":{"displayName":"Reviewer","uniqueName":"reviewer@example.com"},
            "reviewers":reviewers
        }])
    };
    write(&prs, open_pr(json!([])));
    let failed = |build: u64| {
        json!([{
            "status":"rejected",
            "configuration":{"type":{"id":"0609b952-1397-4640-95ec-e00a01b2c241"}},
            "context":{"buildId":build,"buildDefinitionName":"Quality gate","isExpired":false}
        }])
    };
    let comments = |texts: &[&str]| {
        let comments = texts
            .iter()
            .enumerate()
            .map(|(index, text)| {
                json!({
                    "id":index + 1, "commentType":"text", "content":text,
                    "publishedDate":"2026-09-16T10:00:00Z",
                    "author":{"displayName":"Jane","uniqueName":"jane@example.com"}
                })
            })
            .collect::<Vec<_>>();
        json!({"value":[{"id":9,"status":"active","comments":comments}]})
    };
    write(&policies, failed(1));
    write(&threads, comments(&["Old remark"]));
    let session = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"worker"}),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    let list = |app: &App| app.request("pr.list", json!({"projectRoot":project}));
    let set_state = |app: &App, state: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":state}));
    };
    let text = |app: &App| {
        app.request("session.get_text", json!({"sessionId":id,"lines":400}))["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // Longer than an agent has to rest before it hears news.
    let hears = |app: &App, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !text(app).contains(needle) {
            assert!(Instant::now() < deadline, "no {needle} in {}", text(app));
            thread::sleep(Duration::from_millis(100));
        }
    };
    set_state(&app, "idle");
    list(&app);

    // A new failed build and a comment, while the agent is at work. It reports
    // that it waits on others, and an approval ends that before it hears anything.
    set_state(&app, "busy");
    let reported = app.request(
        "session.set_waiting_on_others",
        json!({"sessionId":id,"reason":"review of PR 42"}),
    );
    assert_eq!(reported["waitingOnOthers"]["reason"], "review of PR 42");
    write(
        &prs,
        open_pr(json!([{"uniqueName":"jane@example.com","vote":10}])),
    );
    write(&policies, failed(2));
    write(&threads, comments(&["Old remark", "Rename this"]));
    list(&app);
    thread::sleep(Duration::from_millis(1_500));
    assert!(!text(&app).contains("agtk has news"), "{}", text(&app));
    let rests = app.request("session.set_state", json!({"sessionId":id,"state":"ready"}));
    assert_eq!(rests["waitingOnOthers"], Value::Null);
    hears(
        &app,
        "GOT[This message ended your report that you wait on others (\"review of PR 42\").",
    );
    let heard = text(&app);
    assert!(heard.contains("GOT[> Rename this]"), "{heard}");
    assert!(heard.contains("Quality gate failed"), "{heard}");
    assert!(heard.contains("buildId=2"), "{heard}");
    assert!(!heard.contains("Old remark"), "{heard}");
    assert!(!heard.contains("buildId=1"), "{heard}");

    // Neither another poll nor a restart tells it again; the merge it does tell.
    set_state(&app, "ready");
    list(&app);
    app.stop();
    app.start();
    // A real agent draws its input box again when agtk comes back.
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"redraw"}),
    );
    set_state(&app, "ready");
    write(&prs, json!([]));
    write(
        &show,
        // After its last turn, so it cannot know.
        json!({"status":"completed","closedDate":"2099-09-17T10:00:00Z"}),
    );
    list(&app);
    hears(&app, "It was merged into main.");
    // The terminal starts empty after the restart, so this is all it heard since.
    let heard = text(&app);
    assert_eq!(heard.matches("GOT[agtk has news").count(), 1, "{heard}");
    assert!(!heard.contains("Rename this"), "{heard}");
    // It did not report again, so there was nothing to end.
    assert!(!heard.contains("ended your report"), "{heard}");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn news_reaches_a_fullscreen_agent_whose_page_is_showing() {
    let app = App::new();
    // Draws on the alternate screen, as Claude Code does in fullscreen. Lines that
    // scroll off there are gone, so its rows no longer count from zero.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\033[?1049h'\nseq 1 200\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let manager = app.request("session.create", json!({"kind":"claude","name":"manager"}));
    let manager = manager["id"].as_str().unwrap().to_owned();
    let created = app.request_body_from(
        Some(&manager),
        "session.create",
        json!({"kind":"claude","name":"worker"}),
    );
    let ResponseBody::Success(worker) = created else {
        panic!("{created:?}");
    };
    app.request("session.select", json!({"sessionId":manager}));
    app.request(
        "session.set_state",
        json!({"sessionId":manager,"state":"idle"}),
    );
    let sent = app.request_body_from(
        worker["id"].as_str(),
        "session.message_manager",
        json!({"text":"Red or blue?"}),
    );
    assert!(matches!(sent, ResponseBody::Success(_)), "{sent:?}");
    // Longer than the manager has to rest.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let text = app.request("session.get_text", json!({"sessionId":manager,"lines":200}));
        if text["text"]
            .as_str()
            .unwrap()
            .contains("GOT[> Red or blue?]")
        {
            break;
        }
        assert!(Instant::now() < deadline, "no message in {text}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_independent_session_has_no_link_to_the_agent_that_started_it() {
    let app = App::new();
    let starter = app.request("session.create", json!({"kind":"claude","name":"starter"}));
    let starter = starter["id"].as_str().unwrap().to_owned();
    let start =
        |params: Value| match app.request_body_from(Some(&starter), "session.create", params) {
            ResponseBody::Success(session) => session,
            body => panic!("{body:?}"),
        };
    let report_done = || {
        app.request_body_from(
            Some(&starter),
            "session.report_turn_end",
            json!({"sessionId":starter,"outcome":"done"}),
        )
    };

    let peer = start(json!({"kind":"claude","name":"peer","independent":true}));
    assert_eq!(peer["startedBy"], Value::Null);
    app.request(
        "session.set_state",
        json!({"sessionId":peer["id"],"state":"busy"}),
    );
    let sent = app.request_body_from(
        peer["id"].as_str(),
        "session.message_manager",
        json!({"text":"Hello?"}),
    );
    assert!(
        matches!(&sent, ResponseBody::Failure(error) if error.code == ErrorCode::OperationRefused),
        "{sent:?}"
    );
    // The starter does not wait for it.
    let reported = report_done();
    assert!(matches!(reported, ResponseBody::Success(_)), "{reported:?}");

    let worker = start(json!({"kind":"claude","name":"worker"}));
    assert_eq!(worker["startedBy"], json!(starter));
    app.request(
        "session.set_state",
        json!({"sessionId":worker["id"],"state":"busy"}),
    );
    let reported = report_done();
    assert!(matches!(reported, ResponseBody::Failure(_)), "{reported:?}");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_manager_hears_when_an_agent_it_follows_stops_and_gets_its_messages() {
    let mut app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let from = |app: &App, origin: &str, method: &str, params: Value| match app.request_body_from(
        Some(origin),
        method,
        params,
    ) {
        ResponseBody::Success(result) => result,
        body => panic!("{method}: {body:?}"),
    };
    let is_refused = |app: &App, origin: &str, method: &str, params: Value| {
        matches!(
            app.request_body_from(Some(origin), method, params),
            ResponseBody::Failure(error) if error.code == ErrorCode::OperationRefused
        )
    };
    let id_of = |session: Value| session["id"].as_str().unwrap().to_owned();
    let manager = id_of(app.request("session.create", json!({"kind":"claude","name":"manager"})));
    let worker = id_of(from(
        &app,
        &manager,
        "session.create",
        json!({"kind":"claude","name":"worker"}),
    ));
    let set_state = |app: &App, id: &str, state: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":state}));
    };
    let heard = |app: &App| {
        app.request("session.get_text", json!({"sessionId":manager,"lines":400}))["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // Longer than both agents have to rest.
    let hears = |app: &App, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !heard(app).contains(needle) {
            assert!(Instant::now() < deadline, "no {needle} in {}", heard(app));
            thread::sleep(Duration::from_millis(100));
        }
    };
    let ended = format!("GOT[- \"worker\" ({worker}) ended its turn.]");

    set_state(&app, &manager, "idle");
    set_state(&app, &worker, "busy");
    let followed = from(
        &app,
        &manager,
        "session.notify_when_done",
        json!({"sessionId":worker}),
    );
    assert_eq!(followed["notifiesWhenDone"], json!([manager]));
    assert_eq!(followed["state"], "busy");
    // Neither may wake the other in turn, and nobody started the manager.
    assert!(is_refused(
        &app,
        &worker,
        "session.notify_when_done",
        json!({"sessionId":manager})
    ));
    assert!(is_refused(
        &app,
        &manager,
        "session.message_manager",
        json!({"text":"Hello?"})
    ));

    // A report at the end of a turn reaches the manager in one prompt with it.
    let sent = from(
        &app,
        &worker,
        "session.message_manager",
        json!({"text":"PR 7 is up"}),
    );
    assert_eq!(sent["managerId"], json!(manager));
    set_state(&app, &worker, "ready");
    hears(&app, "GOT[> PR 7 is up]");
    let text = heard(&app);
    assert!(text.contains(&ended), "{text}");
    assert_eq!(text.matches("GOT[agtk has news").count(), 1, "{text}");
    assert!(!text.contains("ended your report"), "{text}");

    // It is told once, also after a restart, and stays on for the next turn.
    set_state(&app, &manager, "ready");
    app.stop();
    app.start();
    // A real agent draws its input box again when agtk comes back.
    app.request(
        "session.send_input",
        json!({"sessionId":manager,"text":"redraw"}),
    );
    set_state(&app, &manager, "ready");
    set_state(&app, &worker, "ready");
    thread::sleep(Duration::from_secs(8));
    assert!(!heard(&app).contains("agtk has news"), "{}", heard(&app));
    // The next stop ends the manager's report that it waits on others.
    from(
        &app,
        &manager,
        "session.set_waiting_on_others",
        json!({"sessionId":manager}),
    );
    set_state(&app, &worker, "busy");
    set_state(&app, &worker, "waiting");
    hears(
        &app,
        &format!("GOT[- \"worker\" ({worker}) asks something and waits for an answer.]"),
    );
    hears(
        &app,
        "GOT[This message ended your report that you wait on others. If",
    );

    // A wait for something else starts no turn of the manager, and goes along
    // with the next thing it hears.
    set_state(&app, &manager, "ready");
    set_state(&app, &worker, "busy");
    from(
        &app,
        &worker,
        "session.set_waiting_on_others",
        json!({"sessionId":worker,"reason":"deploy to DEV"}),
    );
    set_state(&app, &worker, "ready");
    thread::sleep(Duration::from_secs(8));
    assert!(!heard(&app).contains("deploy to DEV"), "{}", heard(&app));
    from(
        &app,
        &worker,
        "session.message_manager",
        json!({"text":"PR 8 is up"}),
    );
    hears(&app, "GOT[> PR 8 is up]");
    assert!(
        heard(&app).contains("ended its turn and waits on others: deploy to DEV"),
        "{}",
        heard(&app)
    );

    // The manager turns it off again.
    set_state(&app, &manager, "ready");
    let unfollowed = from(
        &app,
        &manager,
        "session.notify_when_done",
        json!({"sessionId":worker,"notify":false}),
    );
    assert_eq!(unfollowed["notifiesWhenDone"], json!([]));
    set_state(&app, &worker, "busy");
    set_state(&app, &worker, "ready");
    thread::sleep(Duration::from_secs(8));
    assert!(!heard(&app).contains(&ended), "{}", heard(&app));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn news_from_agtk_does_not_answer_an_open_question() {
    let app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let id_of = |session: Value| session["id"].as_str().unwrap().to_owned();
    let manager = id_of(app.request("session.create", json!({"kind":"claude","name":"manager"})));
    let from = |origin: &str, method: &str, params: Value| match app.request_body_from(
        Some(origin),
        method,
        params,
    ) {
        ResponseBody::Success(result) => result,
        body => panic!("{method}: {body:?}"),
    };
    let worker = id_of(from(
        &manager,
        "session.create",
        json!({"kind":"claude","name":"worker"}),
    ));
    for id in [&manager, &worker] {
        app.request("session.set_state", json!({"sessionId":id,"state":"idle"}));
    }
    app.request(
        "session.report_turn_end",
        json!({"sessionId":manager,"outcome":"question","question":"May PR 7 open?"}),
    );
    from(
        &worker,
        "session.message_manager",
        json!({"text":"PR 8 is ready"}),
    );
    let heard = || {
        app.request("session.get_text", json!({"sessionId":manager,"lines":400}))["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !heard().contains("GOT[> PR 8 is ready]") {
        assert!(Instant::now() < deadline, "no news in {}", heard());
        thread::sleep(Duration::from_millis(100));
    }
    let question = || {
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == manager.as_str())
            .unwrap()["asks"][0]["title"]
            .clone()
    };
    assert_eq!(question(), "May PR 7 open?");
    // An agent that supervises it can still answer.
    app.request(
        "session.send_input",
        json!({"sessionId":manager,"text":"Yes, open it"}),
    );
    assert_eq!(question(), Value::Null);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn what_the_user_types_into_an_agent_does_not_wake_its_manager() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let from = |origin: &str, method: &str, params: Value| match app.request_body_from(
        Some(origin),
        method,
        params,
    ) {
        ResponseBody::Success(result) => result,
        body => panic!("{method}: {body:?}"),
    };
    let id_of = |session: Value| session["id"].as_str().unwrap().to_owned();
    let manager = id_of(app.request("session.create", json!({"kind":"claude","name":"manager"})));
    let worker = id_of(from(
        &manager,
        "session.create",
        json!({"kind":"claude","name":"worker"}),
    ));
    let text = |id: &str| {
        app.request("session.get_text", json!({"sessionId":id,"lines":400}))["text"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let wait_text = |id: &str, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !text(id).contains(needle) {
            assert!(Instant::now() < deadline, "no {needle} in {}", text(id));
            thread::sleep(Duration::from_millis(100));
        }
    };
    // As the agent's hooks report a turn.
    let takes_turn = || {
        app.request(
            "session.set_state",
            json!({"sessionId":worker,"state":"busy","prompt":"hi"}),
        );
        app.request(
            "session.set_state",
            json!({"sessionId":worker,"state":"ready"}),
        );
    };
    for id in [&manager, &worker] {
        app.request("session.set_state", json!({"sessionId":id,"state":"idle"}));
    }
    from(
        &manager,
        "session.notify_when_done",
        json!({"sessionId":worker}),
    );
    app.request("session.select", json!({"sessionId":worker}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let send = |path: &str, interface: &str, method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            path,
            interface,
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap()
    };
    let remote = send(
        "/org/gnome/Mutter/RemoteDesktop",
        destination,
        "CreateSession",
        None,
    );
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        send(
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters,
        );
    };
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
        thread::sleep(Duration::from_millis(50));
    };
    call("Start", None);
    thread::sleep(Duration::from_millis(300));
    // Activate the window in the private compositor, with a click in the terminal.
    for (x, y) in [(-10000.0_f64, -10000.0_f64), (500.0, 350.0)] {
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
    }
    for down in [true, false] {
        call("NotifyPointerButton", Some((272_i32, down).to_variant()));
    }
    thread::sleep(Duration::from_millis(300));
    // The first key can get lost, so there are two before Enter.
    for code in [35, 23, 28] {
        tap(code);
    }
    wait_text(&worker, "i]");
    takes_turn();
    thread::sleep(Duration::from_secs(8));
    assert!(
        !text(&manager).contains("agtk has news"),
        "{}",
        text(&manager)
    );

    // The next turn is the manager's own work again.
    from(
        &manager,
        "session.send_input",
        json!({"sessionId":worker,"text":"go on","appendEnter":true}),
    );
    takes_turn();
    wait_text(
        &manager,
        &format!("GOT[- \"worker\" ({worker}) ended its turn.]"),
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn session_pr_attention_follows_comments_acknowledgement_and_restart() {
    let mut app = App::new();
    let project = app.directory.path().join("azure-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let pr_file = app.directory.path().join("azure-prs.json");
    let mut prs = json!([
        {
            "pullRequestId":42, "title":"Review feature",
            "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z", "isDraft":false,
            "createdBy":{"displayName":"Colleague"}, "reviewers":[]
        },
        {
            "pullRequestId":43, "title":"Review later",
            "sourceRefName":"refs/heads/later", "targetRefName":"refs/heads/main",
            "creationDate":"2026-09-15T10:00:00Z", "isDraft":false,
            "createdBy":{"displayName":"Colleague"}, "reviewers":[]
        }
    ]);
    std::fs::write(&pr_file, serde_json::to_vec(&json!([prs[0]])).unwrap()).unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    let threads_file = app.directory.path().join("azure-threads.json");
    // PR #103630 had only system events, not review comments.
    std::fs::write(
        &threads_file,
        serde_json::to_vec(&json!({"value":[{
            "status":null, "comments":[{
                "commentType":"system", "content":"Branch updated",
                "publishedDate":"2026-10-01T09:00:00Z"
            }]
        }]}))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(&pr_file, serde_json::to_vec(&prs).unwrap()).unwrap();
    let new = app.request("pr.list", json!({"projectRoot":project}));
    assert!(
        new["pullRequests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["pullRequest"]["id"] == 43 && item["attention"] == "new" })
    );
    let mut ids = Vec::new();
    for name in ["feature session", "review: PR #43"] {
        let session = app.request(
            "session.create",
            json!({"kind":"shell","cwd":project,"projectRoot":project,"name":name}),
        );
        ids.push(session["id"].as_str().unwrap().to_owned());
    }
    // Both linked sessions remain in the background as their comments arrive.
    let other = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    app.request("session.select", json!({"sessionId":other["id"]}));
    let attention = |app: &App, id: &str| -> Value {
        let inspection = app.request("ui.inspect", json!({}));
        let sessions = &inspection["root"]["children"][0]["children"][1]["children"];
        let session = sessions
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-{id}"))
            .unwrap();
        let pr = session["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-pr-{id}"))
            .unwrap();
        pr["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == format!("session-pr-attention-{id}"))
            .expect("session PR button exposes its activity marker")
            .clone()
    };
    assert_eq!(attention(&app, &ids[0])["isVisible"], false);
    assert_eq!(attention(&app, &ids[1])["isVisible"], false);

    prs[1]["isDraft"] = json!(true);
    std::fs::write(&pr_file, serde_json::to_vec(&prs).unwrap()).unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    prs[1]["isDraft"] = json!(false);
    std::fs::write(&pr_file, serde_json::to_vec(&prs).unwrap()).unwrap();
    let published = app.request("pr.list", json!({"projectRoot":project}));
    assert!(
        published["pullRequests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["pullRequest"]["id"] == 43 && item["attention"] == "published" })
    );
    assert_eq!(attention(&app, &ids[1])["isVisible"], false);

    for date in ["2026-10-01T10:00:00Z", "2026-10-01T11:00:00Z"] {
        std::fs::write(
            &threads_file,
            serde_json::to_vec(&json!({"value":[{
                "status":"active", "comments":[{
                    "commentType":"text", "content":"Please fix this",
                    "publishedDate":date
                }]
            }]}))
            .unwrap(),
        )
        .unwrap();
        app.request("pr.list", json!({"projectRoot":project}));
        assert_eq!(attention(&app, &ids[0])["isVisible"], true);
        assert_eq!(attention(&app, &ids[1])["isVisible"], true);
        if date == "2026-10-01T11:00:00Z"
            && let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR")
        {
            let capture = app.request("ui.capture", json!({}));
            std::fs::copy(
                capture["path"].as_str().unwrap(),
                std::path::Path::new(&target).join("session-pr-attention.png"),
            )
            .unwrap();
        }
        app.request(
            "pr.acknowledge",
            json!({"projectRoot":project,"pullRequestId":42,"marker":"review"}),
        );
        assert_eq!(attention(&app, &ids[0])["isVisible"], false);
        // Acknowledging one PR leaves the other session's marker visible.
        assert_eq!(attention(&app, &ids[1])["isVisible"], true);
    }
    app.stop();
    app.start();
    assert_eq!(attention(&app, &ids[0])["isVisible"], false);
    assert_eq!(attention(&app, &ids[1])["isVisible"], true);
    std::fs::write(&pr_file, "[]").unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    assert_eq!(attention(&app, &ids[1])["isVisible"], false);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn session_pr_bar_uses_cache_during_refresh_and_after_restart() {
    let mut app = App::new();
    let project = app.directory.path().join("azure-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q", "-b", "feature"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let pr_file = app.directory.path().join("azure-prs.json");
    let pbi_file = app.directory.path().join("azure-pbis.json");
    std::fs::write(&pbi_file, serde_json::to_vec(&json!([
        {"id":237561,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Monitor workflows"}},
        {"id":237562,"fields":{"System.WorkItemType":"Product Backlog Item","System.Title":"Alert on failures"}},
        {"id":237563,"fields":{"System.WorkItemType":"Task","System.Title":"Implementation task"}}
    ])).unwrap()).unwrap();
    let mut pr = json!({
        "pullRequestId":42, "title":"Cached review",
        "sourceRefName":"refs/heads/feature", "targetRefName":"refs/heads/main",
        "creationDate":"2026-09-15T10:00:00Z", "isDraft":false,
        "createdBy":{"displayName":"Colleague"}, "reviewers":[]
    });
    std::fs::write(&pr_file, serde_json::to_vec(&json!([pr])).unwrap()).unwrap();
    let other = app.request(
        "session.create",
        json!({"kind":"shell","cwd":app.directory.path()}),
    );
    let other_id = other["id"].as_str().unwrap();
    let session = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project}),
    );
    let id = session["id"].as_str().unwrap();
    app.request("session.select", json!({"sessionId":id}));
    let context = |app: &App| {
        let inspection = app.request("ui.inspect", json!({}));
        inspection["root"]["children"][1]["children"][0]["children"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "pr-context")
            .unwrap()
            .clone()
    };
    let wait_label = |app: &App, label: &str, timeout: Duration| {
        let deadline = Instant::now() + timeout;
        loop {
            let node = context(app);
            if node["isVisible"] == true && node["label"] == label {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "PR bar did not show {label}: {node}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    wait_label(&app, "PR #42: Cached review", Duration::from_secs(5));
    let assert_pbis = |node: &Value| {
        let labels = node["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| {
                assert_eq!(child["role"], "link");
                assert_eq!(child["isVisible"], true);
                child["label"].as_str().unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(labels, ["PBI #237561", "PBI #237562"]);
    };
    assert_pbis(&context(&app));

    let slow = app.directory.path().join("azure-prs.json.slow");
    std::fs::write(&slow, "").unwrap();
    app.request("session.select", json!({"sessionId":other_id}));
    assert_eq!(context(&app)["isVisible"], false);
    app.request("session.select", json!({"sessionId":id}));
    let node = context(&app);
    assert_eq!(
        node["isVisible"], true,
        "cached PR should appear before the slow Azure lookup"
    );
    assert_eq!(node["label"], "PR #42: Cached review");
    assert_pbis(&node);

    app.stop();
    app.start();
    let node = context(&app);
    assert_eq!(
        node["isVisible"], true,
        "saved PR should appear immediately after restarting"
    );
    assert_eq!(node["label"], "PR #42: Cached review");
    assert_pbis(&node);

    pr["title"] = json!("Refreshed review");
    std::fs::write(&pr_file, serde_json::to_vec(&json!([pr])).unwrap()).unwrap();
    std::fs::remove_file(&slow).unwrap();
    wait_label(&app, "PR #42: Refreshed review", Duration::from_secs(15));

    std::fs::write(&pr_file, "invalid JSON").unwrap();
    app.request("session.select", json!({"sessionId":other_id}));
    app.request("session.select", json!({"sessionId":id}));
    // This lookup queues behind the session refresh, so its failure is a completion barrier.
    assert!(matches!(
        app.request_body("pr.list", json!({"projectRoot":project})),
        ResponseBody::Failure(_)
    ));
    let node = context(&app);
    assert_eq!(
        node["isVisible"], true,
        "failed refresh should retain the cached PR"
    );
    assert_eq!(node["label"], "PR #42: Refreshed review");
    assert_pbis(&node);

    std::fs::write(&pbi_file, "[]").unwrap();
    std::fs::write(&pr_file, serde_json::to_vec(&json!([pr])).unwrap()).unwrap();
    app.request("session.select", json!({"sessionId":other_id}));
    app.request("session.select", json!({"sessionId":id}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !context(&app)["children"].as_array().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "unlinked PBIs should disappear from the PR bar"
        );
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(context(&app)["isVisible"], true);

    // The PR list is what finds out that the PR was abandoned, not merged.
    std::fs::write(&pr_file, "[]").unwrap();
    std::fs::write(
        app.directory.path().join("azure-prs.json.show"),
        r#"{"status":"abandoned"}"#,
    )
    .unwrap();
    app.request("pr.list", json!({"projectRoot":project}));
    let deadline = Instant::now() + Duration::from_secs(5);
    while context(&app)["isVisible"] == true {
        assert!(
            Instant::now() < deadline,
            "PR bar should disappear when the PR is abandoned"
        );
        thread::sleep(Duration::from_millis(30));
    }
    std::fs::write(&slow, "").unwrap();
    app.request("session.select", json!({"sessionId":other_id}));
    app.request("session.select", json!({"sessionId":id}));
    assert_eq!(
        context(&app)["isVisible"],
        false,
        "removed PR should also be evicted from the cache"
    );
    std::fs::remove_file(slow).unwrap();
    app.request("session.close", json!({"sessionId":id}));
    app.request("session.close", json!({"sessionId":other_id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn closing_a_session_does_not_wait_for_a_slow_pr_lookup() {
    let app = App::new();
    let project = app.directory.path().join("azure-project");
    std::fs::create_dir(&project).unwrap();
    for args in [
        &["init", "-q"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://dev.azure.com/org/project/_git/repo",
        ][..],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    // Selecting a session in an Azure project looks up its PR through the slow fake az.
    let slow = app.directory.path().join("azure-prs.json.slow");
    std::fs::write(&slow, "").unwrap();
    let session = app.request(
        "session.create",
        json!({"kind":"shell","cwd":project,"projectRoot":project}),
    );
    let id = session["id"].as_str().unwrap().to_owned();

    let started = Instant::now();
    app.request("session.close", json!({"sessionId":id}));
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "close waited {:?} behind the PR lookup",
        started.elapsed()
    );
    std::fs::remove_file(slow).unwrap();
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn renaming_an_agent_session_renames_it_in_the_agent_once_idle() {
    let app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"claude",
            "cwd":app.directory.path(),
            "name":"before rename"
        }),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    app.wait_text(&id, "__RESTORE_ARGS_");
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"start a turn","appendEnter":true}),
    );
    app.wait_text(&id, "__INPUT_start a turn__");

    let renamed = app.request("session.rename", json!({"sessionId":id,"name":"Planner"}));
    assert_eq!(renamed["state"], "busy");
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"still busy","appendEnter":true}),
    );
    let text = app.wait_text(&id, "__INPUT_still busy__");
    assert!(!text.contains("/rename"), "rename reached a busy agent");

    app.request("session.set_state", json!({"sessionId":id,"state":"ready"}));
    app.wait_text(&id, "__INPUT_/rename Planner__");
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_agent_names_its_session_once_and_the_name_stays() {
    let app = App::new();
    // As the installer leaves it.
    std::fs::create_dir_all(app.directory.path().join("claude")).unwrap();
    std::fs::write(
        app.directory.path().join("claude/.claude.json"),
        r#"{"mcpServers":{"agtk":{"command":"agtk-mcp"}}}"#,
    )
    .unwrap();
    let project = app.directory.path().join("shop");
    std::fs::create_dir(&project).unwrap();
    let start = |name: Option<&str>| {
        let session = app.request(
            "session.create",
            json!({"kind":"claude","cwd":project,"name":name}),
        );
        session["id"].as_str().unwrap().to_owned()
    };
    // What the hook that reports a prompt gets back.
    let prompt = |id: &str| {
        app.request(
            "session.set_state",
            json!({
                "sessionId":id,"state":"busy","prompt":"Go","takesNote":true,
                "conversationId":format!("talk-{id}")
            }),
        )
    };
    let ends_turn = |id: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":"ready"}));
    };
    let rename = |origin: &str, id: &str, name: &str, user_asked: bool| {
        let params = json!({"sessionId":id,"name":name,"userAsked":user_asked});
        match app.request_body_from(Some(origin), "session.rename", params) {
            ResponseBody::Success(session) => Ok(session["name"].as_str().unwrap().to_owned()),
            ResponseBody::Failure(error) => Err(error.code),
        }
    };
    let session = |id: &str| {
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == id)
            .unwrap()
            .clone()
    };
    let refused = Err(ErrorCode::OperationRefused);

    let id = start(None);
    assert_eq!(session(&id)["name"], "shop");
    app.wait_text(&id, "__RESTORE_ARGS_");
    // It is asked with each prompt until it has named the session.
    for _ in 0..2 {
        let note = prompt(&id)["note"].as_str().unwrap().to_owned();
        assert!(
            note.contains("rename_session") && note.contains(&id),
            "{note}"
        );
    }
    assert_eq!(
        rename(&id, &id, "Send the orders", false).unwrap(),
        "Send the orders"
    );
    assert_eq!(rename(&id, &id, "Fix the tests", false), refused);
    // Its report on the turn stands: nothing was typed into the terminal.
    app.request(
        "session.report_turn_end",
        json!({"sessionId":id,"outcome":"done"}),
    );
    ends_turn(&id);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(session(&id)["state"], "ready");
    assert!(session(&id)["doneAt"].is_u64());
    // Claude takes the name over with the next prompt, once.
    let answer = prompt(&id);
    assert_eq!(answer["title"], "Send the orders");
    assert_eq!(answer["note"], Value::Null);
    assert_eq!(prompt(&id)["title"], Value::Null);
    let text = app.request("session.get_text", json!({"sessionId":id,"lines":100}));
    assert!(!text["text"].as_str().unwrap().contains("/rename"));

    // The name also stays when the agent starts again, until the user wants another.
    let restarted = app.request("session.restart", json!({"sessionId":id}));
    let id = restarted["id"].as_str().unwrap().to_owned();
    assert_eq!(prompt(&id)["note"], Value::Null);
    assert_eq!(rename(&id, &id, "Fix the tests", false), refused);
    assert_eq!(rename(&id, &id, "Orders", true).unwrap(), "Orders");

    // Nobody asks an agent to name a session that got its name at the start, or
    // from the user; another agent may still rename it.
    let given = start(Some("Review"));
    assert_eq!(prompt(&given)["note"], Value::Null);
    assert_eq!(rename(&given, &given, "Mine", false), refused);
    assert_eq!(
        rename(&id, &given, "Second review", false).unwrap(),
        "Second review"
    );
    let renamed = start(None);
    app.request(
        "session.rename",
        json!({"sessionId":renamed,"name":"By hand"}),
    );
    assert_eq!(prompt(&renamed)["note"], Value::Null);
    assert_eq!(rename(&renamed, &renamed, "Mine", false), refused);

    // A made-up name is still one after a restart, and so is that of a fork.
    let unnamed = start(None);
    let restarted = app.request("session.restart", json!({"sessionId":unnamed}));
    let unnamed = restarted["id"].as_str().unwrap().to_owned();
    assert!(prompt(&unnamed)["note"].is_string());
    let talk = session(&id)["conversationId"].as_str().unwrap().to_owned();
    let logs = app.directory.path().join("claude/projects/shop");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join(format!("{talk}.jsonl")),
        json!({"type":"user","sessionId":talk}).to_string() + "\n",
    )
    .unwrap();
    let fork = app.request("session.fork", json!({"sessionId":id}));
    assert_eq!(fork["name"], "Orders fork");
    let fork = fork["id"].as_str().unwrap();
    assert_eq!(rename(fork, fork, "Returns", false).unwrap(), "Returns");
    assert_eq!(rename(fork, fork, "Refunds", false), refused);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn shortcut_overrides_are_validated_and_survive_ui_restart() {
    let mut app = App::new();
    assert_eq!(
        app.request("ui.show", json!({"surface":"shortcuts"}))["shown"],
        true
    );
    let result = app.request(
        "shortcut.set",
        json!({"action":"toggle-sidebar","accelerator":"<Alt>b"}),
    );
    let shortcut = result["shortcuts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|shortcut| shortcut["action"] == "toggle-sidebar")
        .unwrap();
    assert_eq!(shortcut["accelerator"], "<Alt>b");
    let inspection = app.request("ui.inspect", json!({}));
    let shortcuts = inspection["root"]["children"][0]["children"][2]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["id"] == "shortcuts")
        .unwrap();
    assert_eq!(shortcuts["isSelected"], true);

    let duplicate = app.request_body(
        "shortcut.set",
        json!({"action":"launch-in-project","accelerator":"<Alt>b"}),
    );
    assert!(matches!(
        duplicate,
        ResponseBody::Failure(ref error) if error.code == agtk::control::ErrorCode::InvalidParams
    ));
    let unmodified = app.request_body(
        "shortcut.set",
        json!({"action":"launch-in-project","accelerator":"n"}),
    );
    assert!(matches!(
        unmodified,
        ResponseBody::Failure(ref error) if error.code == agtk::control::ErrorCode::InvalidParams
    ));

    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    let shortcut = state["shortcuts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|shortcut| shortcut["action"] == "toggle-sidebar")
        .unwrap();
    assert_eq!(shortcut["accelerator"], "<Alt>b");
    app.request(
        "shortcut.set",
        json!({"action":"toggle-sidebar","reset":true}),
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn next_goes_to_every_waiting_session_also_in_collapsed_projects() {
    let app = App::new();
    let hidden_project = app.directory.path().join("hidden");
    let hidden_worktree = app.directory.path().join("hidden-worktree");
    std::fs::create_dir(&hidden_project).unwrap();
    std::fs::create_dir(&hidden_worktree).unwrap();
    let agent = |cwd: &std::path::Path, project: &std::path::Path, state: &str| {
        let session = app.request(
            "session.create",
            json!({"kind":"codex","cwd":cwd,"projectRoot":project,"worktreePath":cwd}),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        if state == "ready" {
            app.request("session.set_state", json!({"sessionId":id,"state":"busy"}));
        }
        assert_eq!(
            app.request("session.set_state", json!({"sessionId":id,"state":state}))["state"],
            state
        );
        id
    };
    let hidden_ready = agent(&hidden_project, &hidden_project, "ready");
    let hidden_waiting = agent(&hidden_worktree, &hidden_project, "waiting");
    let visible_ready = agent(app.directory.path(), app.directory.path(), "ready");
    let visible_waiting = agent(app.directory.path(), app.directory.path(), "waiting");
    let idle = agent(app.directory.path(), app.directory.path(), "idle");
    app.request(
        "project.set",
        json!({"root":hidden_project,"isCollapsed":true}),
    );
    app.request("session.select", json!({"sessionId":idle}));

    // What needs the user comes first and then what there is to read, each with
    // the longest waiting first. After the last it starts over. The idle one has
    // nothing new.
    for expected in [
        &hidden_waiting,
        &visible_waiting,
        &hidden_ready,
        &visible_ready,
        &hidden_waiting,
    ] {
        app.activate_action("next-ready-session");
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            expected.as_str()
        );
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn relative_and_recent_session_navigation_skip_collapsed_projects() {
    let app = App::new();
    let hidden_project = app.directory.path().join("hidden");
    std::fs::create_dir(&hidden_project).unwrap();
    let session = |project: &std::path::Path| {
        app.request(
            "session.create",
            json!({"kind":"codex","cwd":project,"projectRoot":project}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = session(app.directory.path());
    let hidden = session(&hidden_project);
    let second = session(app.directory.path());
    for id in [&first, &hidden, &second] {
        app.request("session.select", json!({"sessionId":id}));
    }
    app.request(
        "project.set",
        json!({"root":hidden_project,"isCollapsed":true}),
    );

    for (action, expected) in [
        ("last-session", &first),
        ("last-session", &second),
        ("next-session", &first),
        ("previous-session", &second),
    ] {
        app.activate_action(action);
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            expected.as_str()
        );
    }

    // A hidden current session starts navigation from the corresponding end.
    for (action, expected) in [("next-session", &first), ("previous-session", &second)] {
        app.request("session.select", json!({"sessionId":hidden}));
        app.activate_action(action);
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            expected.as_str()
        );
    }

    app.request(
        "project.set",
        json!({"root":app.directory.path(),"isCollapsed":true}),
    );
    for action in ["last-session", "next-session", "previous-session"] {
        app.activate_action(action);
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            second
        );
    }

    app.request(
        "project.set",
        json!({"root":hidden_project,"isCollapsed":false}),
    );
    app.activate_action("last-session");
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        hidden
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn cwd_only_launch_infers_and_persists_its_project_and_worktree() {
    let mut app = App::new();
    let root = app.directory.path().join("project");
    let cwd = root.join("src/deep");
    std::fs::create_dir_all(&cwd).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "exec sleep 30"],
            "cwd":cwd,
            "name":"cwd-only"
        }),
    );
    assert_eq!(session["cwd"], cwd.to_string_lossy().as_ref());
    assert_eq!(session["projectRoot"], root.to_string_lossy().as_ref());
    assert_eq!(session["worktreePath"], root.to_string_lossy().as_ref());

    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(
        state["projects"][0]["root"],
        root.to_string_lossy().as_ref()
    );
    let restored = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == session["id"])
        .unwrap();
    assert_eq!(restored["projectRoot"], session["projectRoot"]);
    assert_eq!(restored["worktreePath"], session["worktreePath"]);
    app.request("session.close", json!({"sessionId":session["id"]}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn sessions_group_by_project_and_worktree_with_durable_project_state() {
    let mut app = App::new();
    let worktree = app.directory.path().join("feature-worktree");
    std::fs::create_dir(&worktree).unwrap();
    let main = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "exec sleep 30"],
            "name":"main session",
            "cwd":app.directory.path(),
            "projectRoot":app.directory.path()
        }),
    );
    let feature = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "exec sleep 30"],
            "name":"feature session",
            "cwd":worktree,
            "projectRoot":app.directory.path(),
            "worktreePath":worktree
        }),
    );
    let root = app.directory.path().to_string_lossy();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["projects"].as_array().unwrap().len(), 1);
    assert_eq!(state["projects"][0]["root"], root.as_ref());
    assert_eq!(state["worktreeGroups"].as_array().unwrap().len(), 1);
    assert_eq!(
        state["worktreeGroups"][0]["path"],
        worktree.to_string_lossy().as_ref()
    );

    app.request(
        "project.set",
        json!({"root":root.as_ref(),"isPinned":true,"isCollapsed":true}),
    );
    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["projects"][0]["isPinned"], true);
    assert_eq!(state["projects"][0]["isCollapsed"], true);
    app.request(
        "session.close",
        json!({"sessionId":main["id"].as_str().unwrap()}),
    );
    app.request(
        "session.close",
        json!({"sessionId":feature["id"].as_str().unwrap()}),
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_project_without_sessions_stays_listed_as_inactive_until_removed() {
    let mut app = App::new();
    let project = app.directory.path().join("old-project");
    std::fs::create_dir(&project).unwrap();
    let root = project.to_string_lossy().to_string();
    let listed = |app: &App| {
        app.request("app.get_state", json!({}))["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|listed| listed["root"] == root.as_str())
            .cloned()
    };
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "exec sleep 30"],
            "cwd":project,
            "projectRoot":project
        }),
    );
    assert_eq!(listed(&app).unwrap()["isActive"], true);
    match app.request_body("project.remove", json!({"root":root})) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        body => panic!("removed a project that has sessions: {body:?}"),
    }

    app.request(
        "session.close",
        json!({"sessionId":session["id"].as_str().unwrap()}),
    );
    assert_eq!(listed(&app).unwrap()["isActive"], false);
    app.stop();
    app.start();
    assert_eq!(listed(&app).unwrap()["isActive"], false);

    app.request("project.set", json!({"root":root,"isPinned":true}));
    assert_eq!(listed(&app).unwrap()["isActive"], true);
    app.request("project.set", json!({"root":root,"isPinned":false}));
    assert_eq!(listed(&app).unwrap()["isActive"], false);

    let removed = app.request("project.remove", json!({"root":root}));
    assert!(
        removed["projects"]
            .as_array()
            .unwrap()
            .iter()
            .all(|listed| listed["root"] != root.as_str())
    );
    match app.request_body("project.remove", json!({"root":root})) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::InvalidParams),
        body => panic!("removed a project twice: {body:?}"),
    }
    app.stop();
    app.start();
    assert!(listed(&app).is_none());
}

/// What the shelf tests look at, in one app with two projects.
struct Shelf {
    app: App,
    project: std::path::PathBuf,
}

impl Shelf {
    fn new() -> Self {
        let app = App::new();
        let base = app.directory.path().canonicalize().unwrap();
        for name in ["learn-app", "other"] {
            std::fs::create_dir(base.join(name)).unwrap();
        }
        let logs = base.join("codex/sessions/2026/12/28");
        std::fs::create_dir_all(&logs).unwrap();
        for conversation in ["resting", "working", "parked"] {
            std::fs::write(
                logs.join(format!("rollout-2026-12-28T10-00-00-{conversation}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{conversation}\"}}}}\n"
                ),
            )
            .unwrap();
        }
        let project = base.join("learn-app");
        Self { app, project }
    }

    /// An agent in the project whose conversation has its own name.
    fn agent(&self, name: &str, state: &str) -> String {
        let id = self.start("codex", name, &self.project);
        self.app.request(
            "session.set_state",
            json!({"sessionId":id,"state":state,"conversationId":name}),
        );
        id
    }

    fn start(&self, kind: &str, name: &str, project: &std::path::Path) -> String {
        let session = self.app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh","args":["-c","exec sleep 60"],
                "cwd":project,"projectRoot":project,"name":name
            }),
        );
        session["id"].as_str().unwrap().to_owned()
    }

    fn session(&self, name: &str) -> Option<Value> {
        self.app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["name"] == name)
            .cloned()
    }

    /// Waits until the named session is in `state`; it is gone for a moment
    /// while it starts again.
    fn wait_state(&self, name: &str, state: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let session = self.session(name);
            if let Some(session) = &session
                && session["state"] == state
            {
                return session["id"].as_str().unwrap().to_owned();
            }
            assert!(
                Instant::now() < deadline,
                "{name} is not {state}: {session:?}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }

    fn is_listed(&self, name: &str) -> bool {
        let id = self.session(name).unwrap()["id"].clone();
        let row = format!("session-{}", id.as_str().unwrap());
        fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
            (node["id"] == id).then_some(node).or_else(|| {
                node["children"]
                    .as_array()?
                    .iter()
                    .find_map(|child| find(child, id))
            })
        }
        let inspection = self.app.request("ui.inspect", json!({}));
        find(&inspection["root"], &row).unwrap()["isVisible"] == true
    }

    fn root(&self) -> Value {
        json!({"root":self.project})
    }

    fn refusal(&self, method: &str, params: Value) -> ErrorCode {
        match self.app.request_body(method, params) {
            ResponseBody::Failure(error) => error.code,
            body => panic!("{method} was not refused: {body:?}"),
        }
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_shelved_project_is_out_of_sight_and_comes_back_as_it_was() {
    let mut shelf = Shelf::new();
    let resting = shelf.agent("resting", "idle");
    shelf.agent("working", "busy");
    let parked = shelf.agent("parked", "idle");
    shelf
        .app
        .request("session.park", json!({"sessionId":parked}));
    shelf.wait_state("parked", "exited");
    shelf.start("custom", "server", &shelf.project);
    let other = shelf.start(
        "custom",
        "elsewhere",
        &shelf.project.with_file_name("other"),
    );
    shelf
        .app
        .request("session.select", json!({"sessionId":resting}));

    // An agent at work and a program without a conversation need a second word.
    assert_eq!(
        shelf.refusal("project.shelve", shelf.root()),
        ErrorCode::OperationRefused
    );
    assert!(shelf.is_listed("resting"));
    assert_eq!(
        shelf.refusal("project.unshelve", shelf.root()),
        ErrorCode::OperationRefused
    );

    let shelved = shelf
        .app
        .request("project.shelve", json!({"root":shelf.project,"force":true}));
    let project = |answer: &Value| {
        answer["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|listed| listed["name"] == "learn-app")
            .unwrap()
            .clone()
    };
    assert!(project(&shelved)["shelvedAt"].is_u64());
    assert_eq!(project(&shelved)["isActive"], false);
    for name in ["resting", "working", "parked", "server"] {
        shelf.wait_state(name, "exited");
        assert!(!shelf.is_listed(name), "{name} still shows");
        assert_eq!(shelf.session(name).unwrap()["isShelved"], true);
    }
    assert!(shelf.is_listed("elsewhere"));
    let state = shelf.app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], other.as_str());
    assert_eq!(state["attention"]["count"], 0);

    // Nothing starts or shows there, and nothing in it gets lost by trying.
    for (method, params) in [
        ("session.select", json!({"sessionId":resting})),
        ("session.pin", json!({"sessionId":resting})),
        ("session.unpark", json!({"sessionId":parked})),
        ("session.restart", json!({"sessionId":resting})),
        ("ui.open_board", json!({"projectRoot":shelf.project})),
        (
            "session.create",
            json!({"kind":"custom","command":"/bin/sh","cwd":shelf.project,"projectRoot":shelf.project}),
        ),
    ] {
        assert_eq!(shelf.refusal(method, params), ErrorCode::OperationRefused);
    }

    // It stays on the shelf when agtk starts again.
    shelf.app.stop();
    shelf.app.start();
    for name in ["resting", "working", "parked", "server"] {
        shelf.wait_state(name, "exited");
        assert!(!shelf.is_listed(name), "{name} shows after a restart");
    }

    let back = shelf.app.request("project.unshelve", shelf.root());
    assert!(project(&back)["shelvedAt"].is_null());
    let resumed = shelf.wait_state("resting", "idle");
    shelf
        .app
        .wait_text(&resumed, "__RESTORE_ARGS_resume_resting__");
    let resumed = shelf.wait_state("working", "idle");
    shelf
        .app
        .wait_text(&resumed, "__RESTORE_ARGS_resume_working__");
    shelf.wait_state("server", "running");
    for name in ["resting", "working", "server"] {
        assert!(shelf.is_listed(name), "{name} did not come back");
        assert_eq!(shelf.session(name).unwrap()["isShelved"], false);
    }
    let parked = shelf.session("parked").unwrap();
    assert_eq!(parked["state"], "exited");
    assert!(parked["parkedAt"].is_u64());

    // The one cut off in the middle of its turn is the user's move.
    let state = shelf.app.request("app.get_state", json!({}));
    assert_eq!(state["attention"]["count"], 1);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_project_brought_back_or_shelved_at_once_keeps_its_open_sessions() {
    let shelf = Shelf::new();
    shelf.agent("resting", "idle");
    shelf.start("custom", "server", &shelf.project);
    let force = json!({"root":shelf.project,"force":true});
    // The sessions still stop, or are about to start, when the next change comes.
    for _ in 0..3 {
        shelf.app.request("project.shelve", force.clone());
        shelf.app.request("project.unshelve", shelf.root());
    }
    shelf.wait_state("resting", "idle");
    shelf.wait_state("server", "running");
    shelf.app.request("project.shelve", force);
    for name in ["resting", "server"] {
        shelf.wait_state(name, "exited");
    }
    shelf.app.request("project.unshelve", shelf.root());
    shelf.wait_state("resting", "idle");
    shelf.wait_state("server", "running");
    let state = shelf.app.request("app.get_state", json!({}));
    assert_eq!(state["sessions"].as_array().unwrap().len(), 2);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_crash_around_the_shelf_loses_no_session() {
    let mut shelf = Shelf::new();
    let resting = shelf.agent("resting", "idle");
    let root = shelf.project.to_string_lossy().into_owned();
    shelf.app.stop();
    // As if agtk crashed after it saved the project, and before it stopped the agent.
    let store = Store::open(&shelf.app.paths.database()).unwrap();
    let preference = |shelved_at: Value| {
        let mut projects = store.preference("projects").unwrap().unwrap();
        projects["projects"][&root]["shelvedAt"] = shelved_at;
        store.set_preference("projects", &projects).unwrap();
    };
    preference(json!(1));
    shelf.app.start();
    shelf.wait_state("resting", "exited");
    assert!(!shelf.is_listed("resting"));
    shelf.app.stop();

    // As if it crashed while the project came back: the agent did not start yet.
    preference(Value::Null);
    shelf.app.start();
    let inspection = shelf.app.request("ui.inspect", json!({}));
    let offered = inspection.to_string();
    assert!(
        offered.contains(&format!("resume-session-{resting}")),
        "agtk does not offer to resume it"
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn slow_worktree_lookup_does_not_delay_or_overwrite_a_session_rename() {
    let app = App::new();
    let repo = app.directory.path().join("repo");
    let target = app.directory.path().join("target");
    for root in [&repo, &target] {
        assert!(
            Command::new("git")
                .args(["init", "-q"])
                .arg(root)
                .status()
                .unwrap()
                .success()
        );
    }
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom", "command":"/bin/sh", "args":["-c", "exec sleep 30"],
            "cwd":repo, "projectRoot":repo, "worktreePath":repo
        }),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    let bin = app.directory.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(
        &git,
        r#"#!/bin/sh
case "$*" in
  *'rev-parse --show-toplevel'*)
    if [ -e "$PWD/.slow-git" ]; then
      : > "$PWD/.slow-git-started"
      while [ -e "$PWD/.slow-git" ]; do sleep 0.02; done
    fi ;;
esac
exec /usr/bin/git "$@"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(target.join(".slow-git"), "").unwrap();
    let request = decode_request(
        &serde_json::to_vec(&json!({
            "version":1, "id":"move", "method":"session.set_worktree",
            "params":{"sessionId":id, "worktreePath":target}
        }))
        .unwrap(),
    )
    .unwrap();
    let client = ControlClient::new(app.paths.control_socket());
    let moving = thread::spawn(move || client.send(&request));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !target.join(".slow-git-started").exists() {
        assert!(Instant::now() < deadline, "worktree lookup did not start");
        thread::sleep(Duration::from_millis(10));
    }
    let rename = decode_request(
        &serde_json::to_vec(&json!({
            "version":1, "id":"rename", "method":"session.rename",
            "params":{"sessionId":id, "name":"chosen name"}
        }))
        .unwrap(),
    )
    .unwrap();
    let renamed = ControlClient::new(app.paths.control_socket())
        .send_with_timeout(&rename, Duration::from_secs(1));
    std::fs::remove_file(target.join(".slow-git")).unwrap();
    let moved = moving.join().unwrap().unwrap();

    assert!(matches!(renamed.unwrap().body, ResponseBody::Success(_)));
    let ResponseBody::Success(moved) = moved.body else {
        panic!("move failed");
    };
    assert_eq!(moved["name"], "chosen name");
    assert_eq!(moved["worktreePath"], target.to_string_lossy().as_ref());
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_session_can_move_to_another_worktree_and_keeps_it_across_restart() {
    let mut app = App::new();
    let repo = app.directory.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
    for arguments in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Agtk Test"],
        vec!["config", "user.email", "agtk@example.invalid"],
        vec!["add", "README.md"],
        vec!["commit", "-m", "fixture"],
        vec!["worktree", "add", "-b", "fix", "../repo-fix"],
    ] {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    let repo = repo.canonicalize().unwrap();
    let fix = app
        .directory
        .path()
        .join("repo-fix")
        .canonicalize()
        .unwrap();
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c", "exec sleep 30"],
            "cwd":repo,
            "projectRoot":repo,
            "worktreePath":repo
        }),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    assert_eq!(session["name"], "repo");

    // A registered ancestor must not claim this repository's sibling worktree.
    app.request(
        "project.set",
        json!({"root":app.directory.path(),"isPinned":true}),
    );

    let moved = app.request(
        "session.set_worktree",
        json!({"sessionId":id,"worktreePath":fix}),
    );
    assert_eq!(moved["worktreePath"], fix.to_string_lossy().as_ref());
    assert_eq!(moved["projectRoot"], repo.to_string_lossy().as_ref());
    assert_eq!(
        moved["name"], "repo-fix",
        "a generated name follows the worktree"
    );
    let state = app.request("app.get_state", json!({}));
    assert_eq!(
        state["worktreeGroups"][0]["path"],
        fix.to_string_lossy().as_ref()
    );

    let refused = app.request_body(
        "session.set_worktree",
        json!({"sessionId":id,"worktreePath":app.directory.path()}),
    );
    assert!(
        matches!(refused, ResponseBody::Failure(ref error) if error.code == ErrorCode::OperationRefused),
        "{refused:?}"
    );

    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    let recovered = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(recovered["worktreePath"], fix.to_string_lossy().as_ref());
    assert_eq!(recovered["projectRoot"], repo.to_string_lossy().as_ref());
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn closing_the_last_session_in_a_worktree_offers_to_remove_it() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let app = App::new();
    let repo = app.directory.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
    for arguments in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Agtk Test"],
        vec!["config", "user.email", "agtk@example.invalid"],
        vec!["add", "README.md"],
        vec!["commit", "-m", "fixture"],
        vec!["worktree", "add", "-b", "fix", "../repo-fix"],
        vec!["worktree", "add", "--detach", "../repo-missing"],
    ] {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    // A stale registration for another checkout must not block this one's scan.
    std::fs::remove_dir_all(app.directory.path().join("repo-missing")).unwrap();
    let repo = repo.canonicalize().unwrap();
    let fix = app
        .directory
        .path()
        .join("repo-fix")
        .canonicalize()
        .unwrap();
    std::fs::write(fix.join("notes.txt"), "uncommitted\n").unwrap();
    let create = |app: &App, worktree: &std::path::Path| {
        let session = app.request(
            "session.create",
            json!({
                "kind":"custom",
                "command":"/bin/sh",
                "args":["-c", "exec sleep 30"],
                "cwd":worktree,
                "projectRoot":repo,
                "worktreePath":worktree
            }),
        );
        session["id"].as_str().unwrap().to_owned()
    };

    // The main checkout never offers removal.
    let main = create(&app, &repo);
    app.request("session.select", json!({"sessionId":main}));
    let shown = app.request("ui.show", json!({"surface":"close-session"}));
    assert_eq!(shown["shown"], false);

    let first = create(&app, &fix);
    let second = create(&app, &fix);
    app.request("session.select", json!({"sessionId":first}));
    let shown = app.request("ui.show", json!({"surface":"close-session"}));
    assert_eq!(
        shown["shown"], false,
        "another session still uses the worktree"
    );
    app.request("session.close", json!({"sessionId":second}));

    let shown = app.request("ui.show", json!({"surface":"close-session"}));
    assert_eq!(shown["shown"], true);
    let deadline = Instant::now() + Duration::from_secs(10);
    let prompt = loop {
        let inspection = app.request("ui.inspect", json!({}));
        let prompt = find(&inspection["root"], "close-prompt")
            .expect("close prompt is open")
            .clone();
        assert_eq!(prompt["isVisible"], true);
        assert_eq!(
            find(&prompt, "close-prompt-remove").unwrap()["isEnabled"],
            true
        );
        assert_eq!(
            find(&prompt, "close-prompt-remove-regardless").unwrap()["isEnabled"],
            true
        );
        if find(&prompt, "close-prompt-status").unwrap()["label"] != "Checking the worktree…" {
            break prompt;
        }
        assert!(
            Instant::now() < deadline,
            "worktree scan did not finish: {prompt}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let status = find(&prompt, "close-prompt-status").unwrap()["label"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(status.contains("uncommitted changes"), "{status}");
    let branch = find(&prompt, "close-prompt-delete-branch").unwrap();
    assert_eq!(branch["isVisible"], true);
    assert_eq!(branch["label"], "Also delete branch fix");
    assert_eq!(
        branch["isSelected"], false,
        "an unmerged branch is kept by default"
    );
    thread::sleep(Duration::from_millis(50));
    let capture = app.request("ui.capture", json!({}));
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        let path = std::path::Path::new(capture["path"].as_str().unwrap());
        let _ = std::fs::copy(path, std::path::Path::new(&target).join("close-prompt.png"));
    }

    app.request("session.close", json!({"sessionId":first}));
    app.request("session.close", json!({"sessionId":main}));
    assert!(fix.exists(), "control closes never remove worktrees");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn control_api_completes_disposable_worktree_lifecycle() {
    let app = App::new();
    let repo = app.directory.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    for arguments in [
        vec!["init", "-b", "main"],
        vec!["config", "user.name", "Agtk Test"],
        vec!["config", "user.email", "agtk@example.invalid"],
    ] {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
    }
    std::fs::write(repo.join("README.md"), "fixture\n").unwrap();
    for arguments in [vec!["add", "README.md"], vec!["commit", "-m", "fixture"]] {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
    }

    let initial = app.request("worktree.list", json!({"projectRoot":repo}));
    assert_eq!(initial["worktrees"].as_array().unwrap().len(), 1);
    app.request("project.set", json!({"root":repo,"isPinned":true}));
    assert_eq!(
        app.request("ui.show", json!({"surface":"worktrees"}))["shown"],
        true
    );
    thread::sleep(Duration::from_millis(50));
    let worktree_surface = app.request("ui.capture", json!({}));
    assert!(worktree_surface["path"].as_str().is_some());
    let created = app.request(
        "worktree.create",
        json!({
            "projectRoot":repo,
            "branch":"native-control",
            "baseBranch":"main",
            "purpose":"exercise isolated native control"
        }),
    );
    let created_path = created["path"].as_str().unwrap();
    assert!(std::path::Path::new(created_path).exists());
    for arguments in [
        vec!["config", "branch.native-control.remote", "origin"],
        vec![
            "config",
            "branch.native-control.merge",
            "refs/heads/native-control",
        ],
    ] {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success());
    }

    let inventory = app.request("worktree.list", json!({"projectRoot":repo}));
    let preview = inventory["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|worktree| worktree["path"] == created_path)
        .unwrap();
    let result = app.request(
        "worktree.reap",
        json!({
            "path":created_path,
            "expectedHead":preview["head"],
            "expectedStatusHash":preview["statusHash"],
            "deleteBranch":"force"
        }),
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["branchDeleted"], true);
    assert!(!std::path::Path::new(created_path).exists());
    assert!(result["atticTag"].as_str().unwrap().starts_with("attic/"));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn recent_agent_surface_uses_isolated_logs_and_readiness_survives_restart() {
    let mut app = App::new();
    let codex_logs = app.directory.path().join("codex/sessions/2026/09/15");
    let project = app.directory.path().join("provider-project");
    std::fs::create_dir_all(&codex_logs).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        codex_logs.join("session.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-native-1\",\"cwd\":{:?}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":\"Inspect the restored native workspace\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"role\":\"assistant\",\"content\":\"The workspace is ready.\"}}}}\n",
            project.to_string_lossy()
        ),
    )
    .unwrap();
    let discovered = app.request("agent.list", json!({"limit":20,"maxAgeDays":30}));
    assert_eq!(discovered.as_array().unwrap().len(), 1);
    assert_eq!(discovered[0]["providerSessionId"], "codex-native-1");
    let preview = app.request(
        "agent.preview",
        json!({"provider":"codex","providerSessionId":"codex-native-1","maxMessages":10}),
    );
    assert_eq!(preview["messages"].as_array().unwrap().len(), 2);
    assert_eq!(
        app.request("ui.show", json!({"surface":"agents"}))["shown"],
        true
    );
    thread::sleep(Duration::from_millis(120));
    let capture = app.request("ui.capture", json!({}));
    assert!(capture["width"].as_i64().unwrap() <= 1400);
    assert!(capture["height"].as_i64().unwrap() <= 900);

    let restored = app.request(
        "agent.restore",
        json!({
            "provider":"codex",
            "providerSessionId":"codex-native-1",
            "cwd":project,
            "projectRoot":project,
            "name":"restored provider"
        }),
    );
    let restored_id = restored["id"].as_str().unwrap();
    assert_eq!(restored["state"], "idle");
    app.wait_text(restored_id, "__RESTORE_ARGS_resume_codex-native-1__");
    assert!(
        app.request("agent.list", json!({"limit":20,"maxAgeDays":30}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    app.request("session.close", json!({"sessionId":restored_id}));

    let session = app.request(
        "session.create",
        json!({
            "kind":"codex",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":project,
            "name":"readiness probe"
        }),
    );
    let id = session["id"].as_str().unwrap();
    assert_eq!(session["state"], "idle");
    // A turn that finishes in front of the user counts as viewed, so look elsewhere.
    let other = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":project,
            "name":"elsewhere"
        }),
    );
    let other_id = other["id"].as_str().unwrap();
    let busy = app.request("session.set_state", json!({"sessionId":id,"state":"busy"}));
    assert_eq!(busy["state"], "busy");
    // Only what needs the user asks for attention, not a result to read.
    for (state, count) in [("waiting", 1), ("ready", 0)] {
        let session = app.request("session.set_state", json!({"sessionId":id,"state":state}));
        assert_eq!(session["state"], state);
        let attention = app.request("app.get_state", json!({}))["attention"].clone();
        assert_eq!(attention["count"], count, "{state}");
    }
    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    let probe = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap();
    assert_eq!(probe["state"], "ready");
    app.request("session.close", json!({"sessionId":other_id}));
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private display"]
fn an_exited_agent_offers_to_resume_its_reported_conversation() {
    let mut app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"codex",
            "command":"/bin/sh",
            "args":["-c","printf '__READY__\\n'; read line"],
            "cwd":app.directory.path(),
            "name":"resumable"
        }),
    );
    let id = session["id"].as_str().unwrap();
    app.wait_text(id, "__READY__");
    app.request(
        "session.set_state",
        json!({"sessionId":id,"state":"busy","conversationId":"codex-conv-1"}),
    );
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"done","appendEnter":true}),
    );
    app.wait_text(id, "Press Enter to resume the conversation");

    // The reported conversation is saved with the row, so it outlives the UI.
    app.stop();
    app.start();
    app.wait_text(id, "Press Enter to resume the conversation");
}

#[test]
#[ignore = "requires a private display"]
fn a_restarted_agent_resumes_its_conversation_in_the_same_place() {
    let app = App::new();
    // A script, because Codex has a `-c` of its own, which a restart keeps.
    let script = app.directory.path().join("ready.sh");
    std::fs::write(&script, "printf '__READY__\\n'; read line\n").unwrap();
    let agent = |name: &str| {
        let session = app.request(
            "session.create",
            json!({
                "kind":"codex",
                "command":"/bin/sh",
                "args":[script],
                "cwd":app.directory.path(),
                "name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        id
    };
    let first = agent("first");
    let second = agent("second");
    for (id, conversation) in [(&first, "codex-conv-1"), (&second, "codex-conv-2")] {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":"idle","conversationId":conversation}),
        );
    }
    // Only the first conversation has a log, so only it can be resumed.
    let logs = app.directory.path().join("codex/sessions/2026/09/30");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("rollout-2026-09-30T10-00-00-codex-conv-1.jsonl"),
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-conv-1\"}}\n",
    )
    .unwrap();

    let restarted = app.request("session.restart", json!({"sessionId":first}));
    let restarted = restarted["id"].as_str().unwrap();
    assert_ne!(restarted, first);
    app.wait_text(restarted, "__RESTORE_ARGS_resume_codex-conv-1__");
    let fresh = app.request("session.restart", json!({"sessionId":second}));
    app.wait_text(fresh["id"].as_str().unwrap(), "__RESTORE_ARGS___");

    let state = app.request("app.get_state", json!({}));
    let names = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["first", "second"]);
    assert!(
        state["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["id"] != first.as_str() && session["id"] != second.as_str())
    );
}

#[test]
#[ignore = "requires a private display"]
fn a_conversation_runs_in_one_session_only() {
    let app = App::new();
    // A script, because Codex has a `-c` of its own, which a relaunch keeps.
    let script = app.directory.path().join("ready.sh");
    std::fs::write(&script, "printf '__READY__\\n'; read line\n").unwrap();
    let agent = |origin: Option<&str>, name: &str| {
        let body = app.request_body_from(
            origin,
            "session.create",
            json!({
                "kind":"codex",
                "command":"/bin/sh",
                "args":[script],
                "cwd":app.directory.path(),
                "projectRoot":app.directory.path(),
                "name":name
            }),
        );
        let ResponseBody::Success(session) = body else {
            panic!("{body:?}");
        };
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        id
    };
    let report = |id: &str| {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":"idle","conversationId":"codex-conv-1"}),
        );
    };
    let sessions = || {
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .clone()
    };
    let refusal = |method: &str, params: Value| match app.request_body(method, params) {
        ResponseBody::Failure(error) => {
            assert_eq!(error.code, ErrorCode::OperationRefused);
            error.details.unwrap()["reason"]
                .as_str()
                .unwrap()
                .to_owned()
        }
        body => panic!("{method} started the conversation twice: {body:?}"),
    };
    let logs = app.directory.path().join("codex/sessions/2026/12/28");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("rollout-2026-12-28T10-00-00-codex-conv-1.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-conv-1\",\"cwd\":{:?}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":\"Manage it\"}}}}\n",
            app.directory.path().to_string_lossy()
        ),
    )
    .unwrap();
    let manager = agent(None, "manager");
    let last = agent(None, "last");
    report(&manager);
    let restore = json!({"provider":"codex","providerSessionId":"codex-conv-1"});
    let reason = refusal("agent.restore", restore.clone());
    assert!(reason.contains(&manager), "{reason}");

    // A parked one starts again in its row, not in a second one.
    let position = sessions()[0]["position"].clone();
    app.request("session.park", json!({"sessionId":manager}));
    app.wait_text(&manager, "Press Enter to resume the conversation");
    let restored = app.request("agent.restore", restore);
    let manager = restored["id"].as_str().unwrap().to_owned();
    app.wait_text(&manager, "__RESTORE_ARGS_resume_codex-conv-1__");
    assert_eq!(restored["name"], "manager");
    assert_eq!(restored["position"], position);
    assert_eq!(sessions().len(), 2);

    // A copy can still come about, as with /resume inside an agent.
    let copy = agent(None, "copy");
    report(&copy);
    let worker = agent(Some(&copy), "worker");
    app.request("session.park", json!({"sessionId":manager}));
    app.wait_text(&manager, "Press Enter to resume the conversation");
    let reason = refusal("session.unpark", json!({"sessionId":manager}));
    assert!(reason.contains(&copy), "{reason}");

    // The user gets to see the one that runs.
    app.request("session.select", json!({"sessionId":last}));
    app.activate_target_action("session-resume", &manager);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.request("app.get_state", json!({}))["selectedSessionId"] != copy.as_str() {
        assert!(Instant::now() < deadline, "the running one did not show");
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(sessions().len(), 4);

    // The one that stays takes over what the closed one started.
    app.request("session.close", json!({"sessionId":copy}));
    let sessions = sessions();
    let worker = sessions.iter().find(|session| session["id"] == worker);
    assert_eq!(worker.unwrap()["startedBy"], manager);
}

#[test]
#[ignore = "requires a private display"]
fn a_session_kept_always_on_over_control_stays_so_after_a_restart() {
    let mut app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"codex","command":"/bin/sh","args":["-c","exec sleep 60"],
            "cwd":app.directory.path(),"name":"manager"
        }),
    );
    let id = session["id"].as_str().unwrap().to_owned();
    assert_eq!(session["isAlwaysOn"], false);
    app.request("session.set_state", json!({"sessionId":id,"state":"ready"}));

    // Asking twice keeps it on: this sets the mark, where the menu turns it over.
    for _ in 0..2 {
        let kept = app.request("session.set_always_on", json!({"sessionId":id}));
        assert_eq!(kept["isAlwaysOn"], true);
    }
    let done = json!({"sessionId":id,"outcome":"done"});
    match app.request_body("session.report_turn_end", done) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        body => panic!("an always-on session was done: {body:?}"),
    }

    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["sessions"][0]["isAlwaysOn"], true);

    let off = json!({"sessionId":id,"alwaysOn":false});
    let freed = app.request("session.set_always_on", off);
    assert_eq!(freed["isAlwaysOn"], false);

    let unknown = json!({"sessionId":"codex-gone"});
    match app.request_body("session.set_always_on", unknown) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::SessionNotFound),
        body => panic!("an unknown session was kept: {body:?}"),
    }
}

#[test]
#[ignore = "requires a private display"]
fn a_shell_runs_its_initial_command_once_it_starts() {
    let app = App::new();
    let session = app.request(
        "session.create",
        json!({
            "kind":"shell",
            "cwd":app.directory.path(),
            "initialInput":"echo __SHELL_$((6*7))__"
        }),
    );
    // The shell computes 42, so this is its output, not the echoed input.
    app.wait_text(session["id"].as_str().unwrap(), "__SHELL_42__");
}

#[test]
#[ignore = "requires a private display"]
fn a_forked_agent_copies_its_conversation_into_a_new_row_below_it() {
    let app = App::new();
    let agent = |kind: &str, name: &str| {
        let session = app.request(
            "session.create",
            json!({
                "kind":kind,
                "command":"/bin/sh",
                "args":["-c","printf '__READY__\\n'; read line"],
                "cwd":app.directory.path(),
                "name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        id
    };
    let claude = agent("claude", "claude");
    let codex = agent("codex", "codex");
    let fresh = agent("claude", "fresh");
    for (id, conversation) in [
        (&claude, "claude-conv-1"),
        (&codex, "codex-conv-1"),
        (&fresh, "claude-conv-2"),
    ] {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":"idle","conversationId":conversation}),
        );
    }
    // A conversation without a log has not started, so it has nothing to copy.
    let claude_logs = app.directory.path().join("claude/projects/demo");
    std::fs::create_dir_all(&claude_logs).unwrap();
    std::fs::write(
        claude_logs.join("claude-conv-1.jsonl"),
        "{\"type\":\"user\",\"sessionId\":\"claude-conv-1\"}\n",
    )
    .unwrap();
    let codex_logs = app.directory.path().join("codex/sessions/2026/09/30");
    std::fs::create_dir_all(&codex_logs).unwrap();
    std::fs::write(
        codex_logs.join("rollout-2026-09-30T10-00-00-codex-conv-1.jsonl"),
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex-conv-1\"}}\n",
    )
    .unwrap();

    let claude_fork = app.request("session.fork", json!({"sessionId":claude}));
    let claude_fork = claude_fork["id"].as_str().unwrap().to_owned();
    app.wait_text(&claude_fork, "__RESTORE_ARGS_--resume_claude-conv-1__");
    let codex_fork = app.request("session.fork", json!({"sessionId":codex}));
    let codex_fork = codex_fork["id"].as_str().unwrap().to_owned();
    app.wait_text(&codex_fork, "__RESTORE_ARGS_fork_codex-conv-1__");
    match app.request_body("session.fork", json!({"sessionId":fresh})) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        body => panic!("forked a conversation that has no log: {body:?}"),
    }

    // Each fork sits below its original, which keeps running and keeps the selection.
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], claude.as_str());
    let mut sessions = state["sessions"].as_array().unwrap().clone();
    sessions.sort_by_key(|session| session["position"].as_i64().unwrap());
    let names = sessions
        .iter()
        .map(|session| session["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        ["claude", "claude fork", "codex", "codex fork", "fresh"]
    );
    assert!(sessions.iter().all(|session| session["state"] != "exited"));

    // The Claude fork holds its own conversation from the start, so a restart
    // resumes the copy. Codex names its copy itself, found later in the logs.
    let records = Store::open(&app.paths.database())
        .unwrap()
        .sessions()
        .unwrap();
    let record = |id: &str| records.iter().find(|record| record.id == id).unwrap();
    let copy = record(&claude_fork).conversation_id.clone().unwrap();
    assert_ne!(copy, "claude-conv-1");
    assert_eq!(
        record(&claude_fork).args,
        [
            "--resume",
            "claude-conv-1",
            "--fork-session",
            "--session-id",
            copy.as_str()
        ]
    );
    assert_eq!(record(&codex_fork).conversation_id, None);
    assert_eq!(
        record(&claude).conversation_id.as_deref(),
        Some("claude-conv-1")
    );
}

#[test]
#[ignore = "requires a private display"]
fn sessions_that_lost_their_host_are_offered_for_resume_at_startup() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let mut app = App::new();
    let create = |app: &App, kind: &str, name: &str, script: &str| {
        let session = app.request(
            "session.create",
            json!({
                "kind":kind,
                "command":"/bin/sh",
                "args":["-c",script],
                "cwd":app.directory.path(),
                "name":name
            }),
        );
        session["id"].as_str().unwrap().to_owned()
    };
    let agent = create(&app, "codex", "agent", "printf '__READY__\\n'; read line");
    app.wait_text(&agent, "__READY__");
    app.request(
        "session.set_state",
        json!({"sessionId":agent,"state":"idle","conversationId":"codex-conv-1"}),
    );
    let shell = create(&app, "shell", "shell", "printf '__SHELL__\\n'; read line");
    app.wait_text(&shell, "__SHELL__");
    // A session that ended on its own was not open, so it is not offered.
    let finished = create(&app, "shell", "finished", "sleep 0.3");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = app.request("app.get_state", json!({}));
        let exited = state["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == finished.as_str() && session["state"] == "exited");
        if exited {
            break;
        }
        assert!(Instant::now() < deadline, "finished session did not exit");
        thread::sleep(Duration::from_millis(30));
    }

    app.stop();
    app.kill_hosts();
    app.start();

    let state = app.request("app.get_state", json!({}));
    for session in state["sessions"].as_array().unwrap() {
        assert_eq!(session["state"], "exited", "{session}");
    }
    let inspection = app.request("ui.inspect", json!({}));
    let prompt = find(&inspection["root"], "resume-prompt").expect("resume prompt is offered");
    assert_eq!(prompt["isVisible"], true);
    let offered = prompt["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|choice| {
            assert_eq!(choice["isSelected"], true, "{choice}");
            choice["id"].as_str().unwrap().to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        offered,
        [
            format!("resume-session-{agent}"),
            format!("resume-session-{shell}")
        ]
    );
    thread::sleep(Duration::from_millis(50));
    let capture = app.request("ui.capture", json!({}));
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        let path = std::path::Path::new(capture["path"].as_str().unwrap());
        let _ = std::fs::copy(
            path,
            std::path::Path::new(&target).join("resume-prompt.png"),
        );
    }

    // Rows that were already exited at startup are not offered again.
    app.stop();
    app.start();
    let inspection = app.request("ui.inspect", json!({}));
    assert!(find(&inspection["root"], "resume-prompt").is_none());
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn files_page_refreshes_the_same_worktree_and_can_be_reopened() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let app = App::new();
    let project = app.directory.path().join("refresh-project");
    std::fs::create_dir(&project).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&project)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(project.join("before.txt"), "before\n").unwrap();
    app.request("session.create", json!({"kind":"shell","cwd":project}));
    assert_eq!(
        app.request("ui.show", json!({"surface":"files"}))["shown"],
        true
    );

    let wait_for_count = |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let inspection = app.request("ui.inspect", json!({}));
            if find(&inspection["root"], "files-page")
                .and_then(|page| page["label"].as_str())
                .is_some_and(|label| label.contains(expected))
            {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("Files page did not refresh to {expected}");
    };
    wait_for_count("1 file");

    // Reopening Files refreshes synchronously inside a GTK notification callback.
    assert_eq!(
        app.request("ui.show", json!({"surface":"changes"}))["shown"],
        true
    );
    assert_eq!(
        app.request("ui.show", json!({"surface":"files"}))["shown"],
        true
    );
    wait_for_count("1 file");

    // Refresh explicitly: the private compositor may leave the window inactive,
    // which pauses the periodic background refresh.
    std::fs::write(project.join("after.txt"), "after\n").unwrap();
    app.request("ui.show", json!({"surface":"files"}));
    wait_for_count("2 files");
    std::fs::remove_file(project.join("before.txt")).unwrap();
    app.request("ui.show", json!({"surface":"files"}));
    wait_for_count("1 file");
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn files_page_lists_the_worktree_and_opens_files_read_only() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }
    fn git(project: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(project)
                .status()
                .unwrap()
                .success()
        );
    }

    let app = App::new();
    let project = app.directory.path().join("files-project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    git(&project, &["init", "-q"]);
    git(&project, &["config", "user.name", "Test"]);
    git(&project, &["config", "user.email", "test@example.com"]);
    std::fs::write(project.join("src/lib.rs"), "fn one() {}\nfn two() {}\n").unwrap();
    std::fs::write(project.join(".gitignore"), "target/\n").unwrap();
    git(&project, &["add", "."]);
    git(&project, &["commit", "-qm", "base"]);
    std::fs::create_dir(project.join("target")).unwrap();
    std::fs::write(project.join("target/ignored"), "x").unwrap();
    std::fs::write(project.join("notes.md"), "untracked\n").unwrap();
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom",
            "command":"/bin/sh",
            "args":["-c","exec sleep 30"],
            "cwd":project,
            "projectRoot":project,
            "worktreePath":project,
            "name":"files probe"
        }),
    );
    let id = session["id"].as_str().unwrap();
    assert_eq!(
        app.request("ui.show", json!({"surface":"files"}))["shown"],
        true
    );

    let wait_for = |id: &str, needle: &str| -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut last = Value::Null;
        while Instant::now() < deadline {
            let inspection = app.request("ui.inspect", json!({}));
            last = find(&inspection["root"], id)
                .cloned()
                .unwrap_or(Value::Null);
            if last["label"]
                .as_str()
                .is_some_and(|label| label.contains(needle))
            {
                return last;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("{id} never showed {needle}: {last}");
    };
    // Ignored build output is browsable alongside tracked and untracked files.
    let page = wait_for("files-page", "4 files");
    assert_eq!(page["isVisible"], true);
    assert_eq!(wait_for("changes-header", "Files")["role"], "tablist");
    wait_for("files-tree", "tree: 4 rows");

    let ignored = app.request(
        "ui.open_file",
        json!({"sessionId":id,"path":"target/ignored"}),
    );
    assert_eq!(ignored["opened"], true);
    wait_for("diff-viewer", "rendered: 1 lines");

    let opened = app.request(
        "ui.open_file",
        json!({"sessionId":id,"path":"src/lib.rs","line":2,"column":4}),
    );
    assert_eq!(opened["opened"], true);
    wait_for("diff-viewer", "rendered: 3 lines");
    let tab = wait_for(opened["tabId"].as_str().unwrap(), "src/lib.rs (File)");
    assert_eq!(tab["isSelected"], true);

    // The same file-opening route handles image bytes and returns to text cleanly.
    std::fs::write(project.join("image.png"), include_bytes!("../galaxy.png")).unwrap();
    app.request("ui.open_file", json!({"sessionId":id,"path":"image.png"}));
    wait_for("diff-viewer", "rendered: image 512 × 512");
    // Cross the text bridge's size limit with a valid image, and retain SVG's
    // intrinsic dimensions even though the viewer fits it into a smaller pane.
    let mut svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="900"><rect width="1600" height="900" fill="red"/></svg>"#.to_vec();
    svg.resize(4 * 1024 * 1024, b' ');
    std::fs::write(project.join("large.svg"), svg).unwrap();
    app.request("ui.open_file", json!({"sessionId":id,"path":"large.svg"}));
    wait_for("diff-viewer", "rendered: image 1600 × 900");
    std::fs::write(project.join("bad.png"), b"not an image").unwrap();
    app.request("ui.open_file", json!({"sessionId":id,"path":"bad.png"}));
    wait_for("diff-viewer", "error: Could not display this image");
    app.request("ui.open_file", json!({"sessionId":id,"path":"src/lib.rs"}));
    wait_for("diff-viewer", "rendered: 3 lines");

    let missing = app.request_body(
        "ui.open_file",
        json!({"sessionId":id,"path":"src/missing.rs"}),
    );
    assert!(matches!(missing, ResponseBody::Failure(_)), "{missing:?}");
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn brief_read_and_hidden_marks_survive_reposts_and_restarts() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let mut app = App::new();
    let items = |suffix: &str| {
        json!([
            {"id":"ado-pr:1","section":"Waiting on you","text":format!("Review PR 1{suffix}"),
             "link":"https://dev.azure.com/org/project/_git/repo/pullrequest/1",
             "session":{"id":"shell-gone"}},
            {"id":"todoist:7","section":"Tasks","text":format!("Renew passport{suffix}")},
            {"id":"gmail:abc","section":"Waiting on you","text":format!("Reply to the landlord{suffix}")}
        ])
    };
    let posted = app.request(
        "brief.post",
        json!({"items":items(""),"links":[
            {"label":"Google Calendar","url":"https://calendar.google.com/calendar/u/0/r"},
            {"label":"Todoist","url":"https://app.todoist.com/app/today"}
        ]}),
    );
    assert_eq!(posted["unreadCount"], 3);
    assert_eq!(
        posted["changes"]["added"],
        json!(["ado-pr:1", "todoist:7", "gmail:abc"])
    );

    // The session button still marks an item read, though the panel does not show it.
    app.activate_target_action("brief-session", "ado-pr:1");
    app.activate_target_action("brief-hide", "todoist:7");
    let brief = app.request("brief.get", json!({}));
    assert_eq!(brief["unreadCount"], 1, "{brief}");
    let marks = |brief: &Value| {
        brief["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().unwrap().to_owned(),
                    item["read"].as_bool().unwrap(),
                    item["hidden"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = vec![
        ("ado-pr:1".to_owned(), true, false),
        ("todoist:7".to_owned(), false, true),
        ("gmail:abc".to_owned(), false, false),
    ];
    assert_eq!(marks(&brief), expected);

    app.request("ui.show", json!({"surface":"brief"}));
    let inspection = app.request("ui.inspect", json!({}));
    let page = find(&inspection["root"], "brief-page").unwrap();
    let selected = |nodes: &Value| {
        nodes
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| !node["id"].as_str().unwrap().starts_with("brief-link:"))
            .map(|node| {
                (
                    node["id"].as_str().unwrap().to_owned(),
                    node["isSelected"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    // Tasks has only a hidden item, so it has no section on show.
    assert_eq!(
        selected(&page["children"]),
        [
            ("brief-section:Waiting on you".to_owned(), true),
            ("brief-hidden".to_owned(), false)
        ]
    );
    let section = find(page, "brief-section:Waiting on you").unwrap();
    assert_eq!(section["label"], "Waiting on you 2");
    assert_eq!(
        selected(&section["children"]),
        [
            ("brief-item:ado-pr:1".to_owned(), false),
            ("brief-item:gmail:abc".to_owned(), false)
        ]
    );
    // Hidden starts collapsed; opening it lists the hidden item and is remembered.
    let hidden = find(page, "brief-hidden").unwrap();
    assert_eq!(hidden["label"], "Hidden 1");
    assert_eq!(hidden["children"][0]["isVisible"], false);
    app.activate_action("brief-toggle-hidden");

    app.stop();
    app.start();
    app.request("ui.show", json!({"surface":"brief"}));
    let inspection = app.request("ui.inspect", json!({}));
    let hidden = find(&inspection["root"], "brief-hidden").unwrap();
    assert_eq!(hidden["isSelected"], true);
    assert_eq!(hidden["children"][0]["id"], "brief-item:todoist:7");
    assert_eq!(hidden["children"][0]["isVisible"], true);
    // The links stay through a restart and a post that leaves them out.
    let link_labels = |inspection: &Value| {
        (0..3)
            .filter_map(|index| find(&inspection["root"], &format!("brief-link:{index}")))
            .map(|node| node["label"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        link_labels(&inspection),
        [
            "Google Calendar (calendar.google.com)",
            "Todoist (app.todoist.com)"
        ]
    );
    // Hidden sits at the bottom of the page, like Inactive Projects.
    let page = find(&inspection["root"], "brief-page").unwrap();
    let bottom = |node: &Value| {
        node["bounds"]["y"].as_f64().unwrap() + node["bounds"]["height"].as_f64().unwrap()
    };
    let last_item = find(page, "brief-item:gmail:abc").unwrap();
    assert!(hidden["bounds"]["y"].as_f64().unwrap() > bottom(last_item) + 100.0);
    assert!(bottom(page) - bottom(hidden) < 20.0, "{page}");
    let reposted = app.request(
        "brief.post",
        json!({"items":items(" (updated)"),"replaceSections":["Waiting on you","Tasks"]}),
    );
    assert_eq!(marks(&reposted), expected);
    assert_eq!(reposted["links"][1]["label"], "Todoist");
    assert_eq!(reposted["changes"]["added"], json!([]));
    assert_eq!(reposted["items"][0]["text"], "Review PR 1 (updated)");

    // The assistant unhides an item that needs attention again; read stays.
    let unhidden = app.request("brief.post", json!({"items":[],"unhideIds":["todoist:7"]}));
    assert_eq!(unhidden["changes"]["unhidden"], json!(["todoist:7"]));
    assert_eq!(marks(&unhidden)[1], ("todoist:7".to_owned(), false, false));
    // The panel's unhide button does the same.
    app.activate_target_action("brief-hide", "gmail:abc");
    app.activate_target_action("brief-unhide", "gmail:abc");
    let brief = app.request("brief.get", json!({}));
    assert_eq!(marks(&brief)[2], ("gmail:abc".to_owned(), false, false));
    let inspection = app.request("ui.inspect", json!({}));
    assert!(find(&inspection["root"], "brief-hidden").is_none());
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn collapsed_brief_sections_are_remembered_by_name_and_change_no_marks() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }
    let section = |app: &App, name: &str| {
        app.request("ui.show", json!({"surface":"brief"}));
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], &format!("brief-section:{name}")).cloned()
    };
    let item_visible =
        |section: &Value, index: usize| section["children"][index]["isVisible"].as_bool().unwrap();

    let mut app = App::new();
    let agenda = json!([
        {"id":"cal:standup","section":"Agenda","text":"09:30 Stand-up"},
        {"id":"cal:review","section":"Agenda","text":"14:00 Sprint review"}
    ]);
    app.request("brief.post", json!({"items":agenda}));
    app.request(
        "brief.post",
        json!({"items":[{"id":"todoist:7","section":"To do","text":"Renew passport"}]}),
    );
    let before = app.request("brief.get", json!({}));
    let shown = section(&app, "Agenda").unwrap();
    assert_eq!(shown["isSelected"], true);
    assert!(item_visible(&shown, 0) && item_visible(&shown, 1));

    // Collapsing hides the items and changes nothing the assistant sees.
    app.activate_target_action("brief-toggle-section", "Agenda");
    assert_eq!(app.request("brief.get", json!({})), before);
    let collapsed = section(&app, "Agenda").unwrap();
    assert_eq!(collapsed["isSelected"], false);
    assert_eq!(collapsed["label"], "Agenda 2");
    assert!(!item_visible(&collapsed, 0) && !item_visible(&collapsed, 1));
    assert_eq!(section(&app, "To do").unwrap()["isSelected"], true);

    app.stop();
    app.start();
    assert_eq!(section(&app, "Agenda").unwrap()["isSelected"], false);
    // The section leaves the brief and comes back the next day, still collapsed.
    app.request(
        "brief.post",
        json!({"items":[],"replaceSections":["Agenda"]}),
    );
    assert!(section(&app, "Agenda").is_none());
    app.request("brief.post", json!({"items":agenda}));
    assert_eq!(section(&app, "Agenda").unwrap()["isSelected"], false);

    app.activate_target_action("brief-toggle-section", "Agenda");
    let expanded = section(&app, "Agenda").unwrap();
    assert_eq!(expanded["isSelected"], true);
    assert!(item_visible(&expanded, 0));
}

#[test]
#[ignore = "requires a private compositor via AGTK_TEST_DISPLAY"]
fn a_comment_box_keeps_its_height_in_a_brief_that_scrolls() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    let app = App::new();
    let items = (0..30)
        .map(|index| {
            json!({
                "id":format!("todoist:{index}"),
                "section":"Tasks",
                "text":"An item long enough to wrap, so that the whole list has to scroll",
            })
        })
        .collect::<Vec<_>>();
    app.request("brief.post", json!({"items":items}));
    app.request("ui.show", json!({"surface":"brief"}));
    app.activate_target_action("brief-comment", "todoist:1");
    // The list gives a row its minimum height, which must still fit some lines.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        let height = find(&inspection["root"], "brief-comment:todoist:1")
            .map_or(0.0, |node| node["bounds"]["height"].as_f64().unwrap());
        if height >= 84.0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the comment box is only {height}px high"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn clicking_a_brief_row_marks_it_done_its_button_adds_a_comment_and_sessions_restore() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    // scripts/test-terminal-scroll.sh's small monitor puts the window at (0, 0).
    let display = std::env::var("AGTK_TEST_DISPLAY").unwrap();
    assert!(display.contains("agtk-scroll-"));
    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    let items = json!([
        {"id":"todoist:7","section":"Tasks","text":"Renew passport"},
        {"id":"gmail:abc","section":"Waiting on you","text":"Reply to the landlord",
         "link":"https://mail.google.com/mail/u/0/#inbox/abc"}
    ]);
    app.request("brief.post", json!({"items":items}));
    app.request("ui.show", json!({"surface":"brief"}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let key = |code: u32, state: bool| {
        call("NotifyKeyboardKeycode", Some((code, state).to_variant()));
    };
    let click = |x: f64, y: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
        call("NotifyPointerButton", Some((272_i32, true).to_variant()));
        call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    };
    thread::sleep(Duration::from_millis(300));
    // Super+Up maximizes the disposable window so coordinates start at (0, 0).
    key(125, true);
    key(103, true);
    key(103, false);
    key(125, false);
    thread::sleep(Duration::from_millis(500));

    // The first click in a headless session only activates the window.
    click(160.0, 400.0);
    thread::sleep(Duration::from_millis(200));
    let item = |brief: &Value, id: &str| {
        brief["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap()
            .clone()
    };
    let row_bounds = |id: &str| {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], &format!("brief-item:{id}")).unwrap()["bounds"].clone()
    };
    // The row's text, left of its buttons.
    let click_text = |id: &str| {
        let bounds = row_bounds(id);
        click(
            bounds["x"].as_f64().unwrap() + 40.0,
            bounds["y"].as_f64().unwrap() + 10.0,
        );
    };
    // The button left of the hide button, counted from the row's right edge.
    let click_button = |id: &str, from_right: f64| {
        let bounds = row_bounds(id);
        click(
            bounds["x"].as_f64().unwrap() + bounds["width"].as_f64().unwrap() - from_right,
            bounds["y"].as_f64().unwrap() + 16.0,
        );
    };
    // A comment without done, as the comment under an item opens it.
    let open_comment = |id: &str| app.activate_target_action("brief-comment", id);
    let tap = |code: u32| {
        key(code, true);
        key(code, false);
    };
    const O: u32 = 24;
    const K: u32 = 37;
    const ENTER: u32 = 28;
    const ESCAPE: u32 = 1;
    const SHIFT: u32 = 42;
    const BACKSPACE: u32 = 14;
    // Waits for the item's comment node: its role, its words and, for the box, focus.
    let wait_comment = |id: &str, role: &str, text: &str| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            let row = find(&inspection["root"], &format!("brief-item:{id}")).unwrap();
            let node = row["children"].get(0);
            if node.is_some_and(|node| {
                node["role"] == role
                    && node["label"] == text
                    && (role != "textbox" || node["isSelected"] == true)
            }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "no {role} saying {text:?} under {id}: {row}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    let wait_no_comment = |id: &str| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            let row = find(&inspection["root"], &format!("brief-item:{id}")).unwrap();
            if row["children"].as_array().unwrap().is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "a comment is still under {id}: {row}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };

    // The comment box opens with the focus in it, and marks nothing read.
    open_comment("gmail:abc");
    wait_comment("gmail:abc", "textbox", "");
    let brief = app.request("brief.get", json!({}));
    assert_eq!(item(&brief, "gmail:abc")["read"], false);
    tap(O);
    tap(K);
    wait_comment("gmail:abc", "textbox", "ok");
    // Shift+Enter adds a line.
    key(SHIFT, true);
    tap(ENTER);
    key(SHIFT, false);
    tap(K);
    wait_comment("gmail:abc", "textbox", "ok\nk");
    // A post rebuilds the rows, but the box keeps its words, cursor and focus.
    app.request(
        "brief.post",
        json!({"items":[{"id":"todoist:9","section":"Tasks","text":"Arrived meanwhile"}]}),
    );
    wait_comment("gmail:abc", "textbox", "ok\nk");
    tap(O);
    wait_comment("gmail:abc", "textbox", "ok\nko");
    assert_eq!(
        item(&app.request("brief.get", json!({})), "gmail:abc")["comment"],
        Value::Null,
        "nothing is saved before Enter"
    );
    // Enter saves it, and it shows under the item.
    tap(ENTER);
    wait_comment("gmail:abc", "note", "ok\nko");
    let brief = app.request("brief.get", json!({}));
    let saved = item(&brief, "gmail:abc");
    assert_eq!(saved["comment"], "ok\nko");
    let commented_at = saved["commentedAt"].as_u64().unwrap();
    assert_eq!(saved["read"], false);

    // Clicking the comment edits it; Escape closes without saving.
    let inspection = app.request("ui.inspect", json!({}));
    let note = find(&inspection["root"], "brief-comment:gmail:abc").unwrap()["bounds"].clone();
    click(
        note["x"].as_f64().unwrap() + 20.0,
        note["y"].as_f64().unwrap() + 6.0,
    );
    wait_comment("gmail:abc", "textbox", "ok\nko");
    tap(K);
    wait_comment("gmail:abc", "textbox", "ok\nkok");
    tap(ESCAPE);
    wait_comment("gmail:abc", "note", "ok\nko");
    let brief = app.request("brief.get", json!({}));
    assert_eq!(item(&brief, "gmail:abc")["commentedAt"], commented_at);

    // An assistant handles the comment while its box is open and untouched.
    open_comment("gmail:abc");
    wait_comment("gmail:abc", "textbox", "ok\nko");
    let cleared = app.request(
        "brief.post",
        json!({"clearComments":[{"id":"gmail:abc","commentedAt":commented_at}]}),
    );
    assert_eq!(cleared["changes"]["commentsCleared"], json!(["gmail:abc"]));
    wait_no_comment("gmail:abc");

    // Saving it empty removes a comment.
    open_comment("gmail:abc");
    wait_comment("gmail:abc", "textbox", "");
    tap(O);
    tap(ENTER);
    wait_comment("gmail:abc", "note", "o");
    open_comment("gmail:abc");
    wait_comment("gmail:abc", "textbox", "o");
    tap(BACKSPACE);
    wait_comment("gmail:abc", "textbox", "");
    tap(ENTER);
    wait_no_comment("gmail:abc");
    assert_eq!(
        item(&app.request("brief.get", json!({})), "gmail:abc")["comment"],
        Value::Null
    );

    // The row's buttons keep their own clicks: the last one hides, not done.
    click_button("todoist:9", 16.0);
    let deadline = Instant::now() + Duration::from_secs(3);
    while item(&app.request("brief.get", json!({})), "todoist:9")["hidden"] != true {
        assert!(Instant::now() < deadline, "the hide button did not hide");
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        item(&app.request("brief.get", json!({})), "todoist:9")["done"],
        false
    );
    // The button left of hide marks done with a comment; Escape does neither.
    click_button("gmail:abc", 44.0);
    wait_comment("gmail:abc", "textbox", "");
    tap(O);
    tap(ESCAPE);
    wait_no_comment("gmail:abc");
    assert_eq!(
        item(&app.request("brief.get", json!({})), "gmail:abc")["done"],
        false
    );
    click_button("gmail:abc", 44.0);
    wait_comment("gmail:abc", "textbox", "");
    tap(O);
    tap(ENTER);
    wait_comment("gmail:abc", "note", "o");
    let commented = item(&app.request("brief.get", json!({})), "gmail:abc");
    assert_eq!(
        (
            &commented["comment"],
            &commented["done"],
            &commented["hidden"]
        ),
        (&json!("o"), &json!(true), &json!(true))
    );

    // A click on the row's text marks it done, with no box.
    click_text("todoist:7");
    let deadline = Instant::now() + Duration::from_secs(3);
    while item(&app.request("brief.get", json!({})), "todoist:7")["done"] != true {
        assert!(Instant::now() < deadline, "the row click did not mark done");
        thread::sleep(Duration::from_millis(30));
    }
    // A hidden item takes a comment too, and shows it in Hidden.
    app.activate_action("brief-toggle-hidden");
    open_comment("todoist:9");
    wait_comment("todoist:9", "textbox", "");
    tap(O);
    tap(ENTER);
    wait_comment("todoist:9", "note", "o");
    let brief = app.request("brief.get", json!({}));
    let commented_at = item(&brief, "todoist:9")["commentedAt"].as_u64().unwrap();
    // Retired, the comment leaves the panel but not get_brief, even over a restart.
    app.request("brief.post", json!({"retireIds":["todoist:9"]}));
    app.stop();
    app.start();
    app.request("ui.show", json!({"surface":"brief"}));
    let retired = app.request("brief.get", json!({}))["retired"]
        .as_array()
        .unwrap()
        .iter()
        .find(|retired| retired["id"] == "todoist:9")
        .unwrap()
        .clone();
    assert_eq!(retired["comment"], "o");
    let reposted = app.request(
        "brief.post",
        json!({"items":[{"id":"todoist:9","section":"Tasks","text":"Back again"}]}),
    );
    assert_eq!(item(&reposted, "todoist:9")["comment"], "o");
    assert_eq!(item(&reposted, "todoist:9")["commentedAt"], commented_at);
    app.request("brief.post", json!({"retireIds":["todoist:9"]}));

    let brief = app.request("brief.get", json!({}));
    let done = item(&brief, "todoist:7");
    assert!(done["comment"].is_null());
    assert_eq!(
        (&done["done"], &done["read"], &done["hidden"]),
        (&json!(true), &json!(true), &json!(true))
    );
    let done_at = done["doneAt"].as_u64().unwrap();
    // Done moves the item into Hidden.
    let inspection = app.request("ui.inspect", json!({}));
    let hidden = find(&inspection["root"], "brief-hidden").unwrap();
    assert_eq!(
        find(hidden, "brief-item:todoist:7").unwrap()["label"],
        "Tasks: Renew passport (done)"
    );

    // A closed conversation: the session button offers a restore, and Enter
    // picks the dialog's default, Restore.
    let codex_logs = app.directory.path().join("codex/sessions/2026/10/21");
    let project = app.directory.path().join("brief-project");
    std::fs::create_dir_all(&codex_logs).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        codex_logs.join("session.jsonl"),
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"codex-brief-1\",\"cwd\":{:?}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"role\":\"user\",\"content\":\"Fix the flaky test\"}}}}\n",
            project.to_string_lossy()
        ),
    )
    .unwrap();
    app.request(
        "brief.post",
        json!({"items":[{
            "id":"agent:codex-brief-1","section":"Waiting on you","text":"Codex finished the fix",
            "session":{"id":"codex-gone","provider":"codex","conversationId":"codex-brief-1"}
        }]}),
    );
    app.activate_target_action("brief-session", "agent:codex-brief-1");
    thread::sleep(Duration::from_millis(500));
    key(28, true);
    key(28, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    let restored_id = loop {
        let state = app.request("app.get_state", json!({}));
        if let Some(session) = state["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["conversationId"] == "codex-brief-1")
        {
            break session["id"].as_str().unwrap().to_owned();
        }
        assert!(
            Instant::now() < deadline,
            "the conversation was not restored: {state}"
        );
        thread::sleep(Duration::from_millis(50));
    };
    app.wait_text(&restored_id, "__RESTORE_ARGS_resume_codex-brief-1__");
    let brief = app.request("brief.get", json!({}));
    assert_eq!(item(&brief, "agent:codex-brief-1")["read"], true);
    app.request("session.close", json!({"sessionId":restored_id}));

    app.stop();
    app.start();
    let reposted = app.request(
        "brief.post",
        json!({"items":items,"replaceSections":["Tasks","Waiting on you"]}),
    );
    assert_eq!(item(&reposted, "todoist:7")["doneAt"], done_at);
    app.activate_target_action("brief-done", "todoist:7");
    let undone = item(&app.request("brief.get", json!({})), "todoist:7");
    assert_eq!(
        (&undone["done"], &undone["doneAt"], &undone["hidden"]),
        (&json!(false), &Value::Null, &json!(false))
    );
    // Undoing done brings it back out of Hidden.
    let inspection = app.request("ui.inspect", json!({}));
    let hidden = find(&inspection["root"], "brief-hidden").unwrap();
    assert!(find(hidden, "brief-item:todoist:7").is_none());
    assert!(find(&inspection["root"], "brief-item:todoist:7").is_some());
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_brief_session_link_selects_its_session() {
    let app = App::new();
    let create = |name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh","args":["-c","exec sleep 30"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = create("first");
    let second = create("second");
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        first
    );
    app.request(
        "brief.post",
        json!({"items":[
            {"id":"agent:second","section":"Waiting on you","text":"Second is ready",
             "session":{"id":second}},
            {"id":"agent:gone","section":"Waiting on you","text":"Closed and unknown",
             "session":{"id":"shell-gone"}}
        ]}),
    );
    app.activate_target_action("brief-session", "agent:second");
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], second);
    let brief = app.request("brief.get", json!({}));
    assert_eq!(brief["items"][0]["read"], true);
    assert_eq!(brief["items"][0]["session"], json!({"id":second}));

    // Without a conversation there is nothing to restore; the selection stays.
    app.activate_target_action("brief-session", "agent:gone");
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], second);
    app.request("session.close", json!({"sessionId":first}));
    app.request("session.close", json!({"sessionId":second}));
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn files_auto_reload_by_default_and_respect_the_global_preference() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }
    fn wait_for(app: &App, id: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let inspection = app.request("ui.inspect", json!({}));
            let node = find(&inspection["root"], id)
                .cloned()
                .unwrap_or(Value::Null);
            if predicate(&node) {
                return node;
            }
            assert!(
                Instant::now() < deadline,
                "{id} did not reach expected state: {node}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
    use glib::variant::ToVariant;
    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let click = |app: &App, target: &str| {
        for (code, pressed) in [
            (56_u32, true),
            (15, true),
            (15, false),
            (56, false),
            (125, true),
            (103, true),
            (103, false),
            (125, false),
        ] {
            call("NotifyKeyboardKeycode", Some((code, pressed).to_variant()));
        }
        thread::sleep(Duration::from_millis(300));
        let inspection = app.request("ui.inspect", json!({}));
        let bounds = &find(&inspection["root"], target).unwrap()["bounds"];
        let x = bounds["x"].as_f64().unwrap() + bounds["width"].as_f64().unwrap() / 2.0;
        let y = bounds["y"].as_f64().unwrap() + bounds["height"].as_f64().unwrap() / 2.0;
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        thread::sleep(Duration::from_millis(100));
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
        call("NotifyPointerButton", Some((272_i32, true).to_variant()));
        call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    };
    let mut app = App::maximized();
    let project = app.directory.path().join("auto-reload-project");
    std::fs::create_dir_all(&project).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .arg(&project)
            .status()
            .unwrap()
            .success()
    );
    let path = project.join("sample.txt");
    std::fs::write(&path, "one").unwrap();
    for args in [
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-qm",
            "base",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
    }
    let session = app.request(
        "session.create",
        json!({
            "kind":"custom", "command":"/bin/sh", "args":["-c","exec sleep 120"],
            "cwd":project, "projectRoot":project, "worktreePath":project
        }),
    );
    let id = session["id"].as_str().unwrap();
    app.request("ui.open_file", json!({"sessionId":id,"path":"sample.txt"}));
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("rendered: 1 lines"))
    });
    wait_for(&app, "auto-reload", |node| {
        node["isVisible"] == true && node["isSelected"] == true
    });
    click(&app, "diff-viewer");
    thread::sleep(Duration::from_millis(200));
    click(&app, "diff-viewer");
    app.activate_existing();
    std::fs::write(&path, "one\ntwo").unwrap();
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("rendered: 2 lines"))
    });

    click(&app, "auto-reload");
    wait_for(&app, "auto-reload", |node| node["isSelected"] == false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Store::open(&app.paths.database())
        .unwrap()
        .preference("autoReload")
        .unwrap()
        != Some(json!(false))
    {
        assert!(
            Instant::now() < deadline,
            "checkbox preference was not saved"
        );
        thread::sleep(Duration::from_millis(30));
    }
    app.stop();
    app.start();
    app.request("ui.open_file", json!({"sessionId":id,"path":"sample.txt"}));
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("rendered: 2 lines"))
    });
    wait_for(&app, "auto-reload", |node| {
        node["isVisible"] == true && node["isSelected"] == false
    });
    click(&app, "diff-viewer");
    thread::sleep(Duration::from_millis(200));
    click(&app, "diff-viewer");
    std::fs::write(&path, "one\ntwo\nthree").unwrap();
    wait_for(&app, "diff-stale", |node| {
        node["isVisible"] == true && node["isEnabled"] == true
    });
    let inspection = app.request("ui.inspect", json!({}));
    assert!(
        find(&inspection["root"], "diff-viewer").unwrap()["label"]
            .as_str()
            .unwrap()
            .contains("rendered: 2 lines")
    );
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        std::fs::create_dir_all(&target).unwrap();
        let capture = app.request("ui.capture", json!({}));
        std::fs::copy(
            capture["path"].as_str().unwrap(),
            std::path::Path::new(&target).join("auto-reload.png"),
        )
        .unwrap();
    }
    click(&app, "auto-reload");
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("rendered: 3 lines"))
    });
    // The same global setting applies when switching from a file to a live diff.
    app.request(
        "ui.open_diff",
        json!({"sessionId":id,"path":"sample.txt","scope":"unstaged"}),
    );
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("line changes"))
    });
    std::fs::write(&path, "one").unwrap();
    wait_for(&app, "diff-viewer", |node| {
        node["label"]
            .as_str()
            .is_some_and(|s| s.contains("no longer present"))
    });
    call("Stop", None);
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn ctrl_f_searches_the_open_file_without_intercepting_terminal_input() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        if node["id"] == id {
            return Some(node);
        }
        node["children"]
            .as_array()?
            .iter()
            .find_map(|child| find(child, id))
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::new();
    let path = app.directory.path().join("search.txt");
    std::fs::write(&path, "first needle\nsecond needle\n").unwrap();
    let input_path = app.directory.path().join("search-input");
    let session = app.request("session.create", json!({"kind":"custom", "command":"/bin/sh", "args":["-c", "stty raw -echo; printf '__SEARCH_READY__'; cat > \"$1\"", "search", input_path], "cwd":app.directory.path()}));
    let id = session["id"].as_str().unwrap();
    app.wait_text(id, "__SEARCH_READY__");

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let key =
        |code: u32, down: bool| call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
    let tap = |code: u32| {
        key(code, true);
        key(code, false);
    };
    thread::sleep(Duration::from_millis(300));
    key(125, true);
    tap(103);
    key(125, false);
    thread::sleep(Duration::from_millis(300));
    // Activate and focus the terminal in the private compositor.
    call(
        "NotifyPointerMotionRelative",
        Some((-10000.0_f64, -10000.0_f64).to_variant()),
    );
    call(
        "NotifyPointerMotionRelative",
        Some((700.0_f64, 350.0_f64).to_variant()),
    );
    call("NotifyPointerButton", Some((272_i32, true).to_variant()));
    call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    thread::sleep(Duration::from_millis(300));
    call("NotifyPointerButton", Some((272_i32, true).to_variant()));
    call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    thread::sleep(Duration::from_millis(100));
    key(29, true);
    tap(33);
    key(29, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !std::fs::read(&input_path).unwrap_or_default().contains(&6) {
        assert!(
            Instant::now() < deadline,
            "Ctrl+F did not reach the terminal: input={:?}, state={}",
            std::fs::read(&input_path),
            app.request("ui.inspect", json!({}))
        );
        thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        find(&app.request("ui.inspect", json!({}))["root"], "search").unwrap()["isSelected"],
        false
    );

    app.request("ui.open_file", json!({"sessionId":id, "path":path}));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !app
        .request("ui.inspect", json!({}))
        .to_string()
        .contains("rendered: 3 lines")
    {
        assert!(
            Instant::now() < deadline,
            "file did not render: {}",
            app.request("ui.inspect", json!({}))
        );
        thread::sleep(Duration::from_millis(30));
    }
    key(29, true);
    tap(33);
    key(29, false);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        if find(&inspection["root"], "search").unwrap()["isSelected"] == true {
            break;
        }
        assert!(Instant::now() < deadline, "Ctrl+F did not open file search");
        thread::sleep(Duration::from_millis(30));
    }
    // Search for "needle", then Escape returns focus to the viewer.
    for code in [49, 18, 18, 32, 38, 18, 28] {
        tap(code);
    }
    thread::sleep(Duration::from_millis(200));
    // Search focuses the matched source text, so Ctrl+F must also reopen the bar.
    key(29, true);
    tap(33);
    key(29, false);
    tap(1);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let inspection = app.request("ui.inspect", json!({}));
        if find(&inspection["root"], "search").unwrap()["isSelected"] == false {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Escape did not close file search"
        );
        thread::sleep(Duration::from_millis(30));
    }
    call("Stop", None);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_pinned_session_stays_in_the_side_panel_while_the_main_area_changes() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }
    let mut app = App::new();
    let shell = |name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh","args":["-c","exec sleep 30"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let first = shell("first");
    let second = shell("second");
    let assistant = app.request(
        "session.create",
        json!({
            "kind":"codex","command":"/bin/sh",
            "args":["-c","printf '__READY__\\n'; while read line; do printf '__GOT_%s__\\n' \"$line\"; done"],
            "cwd":app.directory.path(),"name":"assistant"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.wait_text(&assistant, "__READY__");
    let panel = |app: &App| {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], "pinned-panel").unwrap().clone()
    };
    assert_eq!(panel(&app)["isVisible"], false);

    // Pinning opens the right sidebar and leaves the selection alone.
    let pinned = app.request("session.pin", json!({"sessionId":assistant}));
    assert_eq!(pinned["pinnedSessionId"], assistant);
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], assistant);
    assert_eq!(state["selectedSessionId"], first);
    let pinned_flags = state["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|session| session["isPinned"].as_bool().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(pinned_flags, [false, false, true]);
    assert_eq!(panel(&app)["isVisible"], true);
    assert_eq!(panel(&app)["label"], "assistant");

    // Its terminal keeps working in the panel.
    app.request(
        "session.send_input",
        json!({"sessionId":assistant,"text":"ping","appendEnter":true}),
    );
    app.wait_text(&assistant, "__GOT_ping__");

    // Selecting it goes to the panel; next and previous pass over its row.
    let selected = app.request("session.select", json!({"sessionId":assistant}));
    assert_eq!(selected["selectedSessionId"], first);
    assert_eq!(selected["pinnedSessionId"], assistant);
    for expected in [&second, &first, &second] {
        app.activate_action("next-session");
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            expected.as_str()
        );
    }

    // The pin and the open sidebar survive a restart of agtk.
    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], assistant);
    assert_eq!(state["selectedSessionId"], second);
    assert_eq!(panel(&app)["isVisible"], true);

    // A restarted agent gets a new session, which takes over the panel.
    app.request(
        "session.set_state",
        json!({"sessionId":assistant,"state":"idle","conversationId":"codex-conv-1"}),
    );
    let restarted = app.request("session.restart", json!({"sessionId":assistant}));
    let restarted = restarted["id"].as_str().unwrap().to_owned();
    assert_ne!(restarted, assistant);
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], restarted);
    assert_eq!(state["selectedSessionId"], second);

    // Pinning the selected session swaps the two: the old one returns to the main area.
    app.request("session.pin", json!({"sessionId":second}));
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], second);
    assert_eq!(state["selectedSessionId"], first);
    assert_eq!(panel(&app)["label"], "second");
    let selected = app.request("session.select", json!({"sessionId":restarted}));
    assert_eq!(selected["selectedSessionId"], restarted);

    // Closing the pinned session empties the panel; unpinning nothing is fine.
    app.request("session.close", json!({"sessionId":second}));
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], Value::Null);
    assert_eq!(panel(&app)["isVisible"], false);
    let unpinned = app.request("session.unpin", json!({}));
    assert_eq!(unpinned["pinnedSessionId"], Value::Null);

    // An unpinned session is back among the rows that can be selected.
    app.request("session.pin", json!({"sessionId":first}));
    app.request("session.unpin", json!({}));
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], Value::Null);
    assert_eq!(state["selectedSessionId"], restarted);
    let selected = app.request("session.select", json!({"sessionId":first}));
    assert_eq!(selected["selectedSessionId"], first);
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        first
    );

    match app.request_body("session.pin", json!({"sessionId":"shell-gone"})) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::SessionNotFound),
        body => panic!("pinning an unknown session succeeded: {body:?}"),
    }
    for id in [&first, &restarted] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn focus_mode_shows_only_the_focus_set_until_it_is_exited() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }
    let mut app = App::new();
    let agent = |app: &App, name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"codex","command":"/bin/sh","args":["-c","exec sleep 60"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let shown = |app: &App, id: &str| {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], &format!("session-{id}")).unwrap()["isVisible"]
            .as_bool()
            .unwrap()
    };
    let banner = |app: &App| {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], "focus-banner").unwrap().clone()
    };
    let focus = |app: &App| app.request("app.get_state", json!({}))["focusMode"].clone();
    let refused = |body: ResponseBody| match body {
        ResponseBody::Failure(error) => error.code,
        body => panic!("expected a refusal: {body:?}"),
    };

    let first = agent(&app, "first");
    let second = agent(&app, "second");
    let third = agent(&app, "third");
    assert_eq!(
        focus(&app),
        json!({"active":false,"sessionIds":[],"windowName":null})
    );
    assert_eq!(banner(&app)["isVisible"], false);
    app.request("session.select", json!({"sessionId":second}));

    // Entering hides the rest and moves the selection off a hidden session.
    let entered = app.request(
        "focus.enter",
        json!({"sessionIds":[first.clone(), third.clone()]}),
    );
    assert_eq!(entered["focusMode"]["active"], true);
    assert!(shown(&app, &first) && shown(&app, &third));
    assert!(!shown(&app, &second));
    assert_eq!(banner(&app)["isVisible"], true);
    assert_eq!(
        banner(&app)["label"],
        "Focus mode: 2 sessions shown, 1 hidden"
    );
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        first
    );

    // Nothing but an exit brings a hidden session back.
    assert_eq!(
        refused(app.request_body("session.select", json!({"sessionId":second}))),
        ErrorCode::OperationRefused
    );
    for expected in [&third, &first] {
        app.activate_action("next-session");
        assert_eq!(
            app.request("app.get_state", json!({}))["selectedSessionId"],
            expected.as_str()
        );
    }
    assert_eq!(
        refused(app.request_body("focus.enter", json!({"sessionIds":["codex-gone"]}))),
        ErrorCode::SessionNotFound
    );
    assert_eq!(focus(&app)["sessionIds"].as_array().unwrap().len(), 2);

    // A session started over the control socket joins the set and shows.
    let fourth = agent(&app, "fourth");
    assert!(shown(&app, &fourth));
    assert_eq!(
        banner(&app)["label"],
        "Focus mode: 3 sessions shown, 1 hidden"
    );

    // A pinned session always shows, and goes back into hiding once unpinned.
    app.request("session.pin", json!({"sessionId":second}));
    assert!(shown(&app, &second));
    app.request("session.unpin", json!({}));
    assert!(!shown(&app, &second));

    // A restarted agent keeps its side: in focus, or hidden.
    for id in [&first, &second] {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":"idle","conversationId":format!("conv-{id}")}),
        );
    }
    let first = app.request("session.restart", json!({"sessionId":first}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = app.request("session.restart", json!({"sessionId":second}))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(shown(&app, &first));
    assert!(!shown(&app, &second));

    // Focus mode and its set survive a restart of agtk.
    app.stop();
    app.start();
    let state = focus(&app);
    assert_eq!(state["active"], true);
    let mut expected = vec![first.clone(), third.clone(), fourth.clone()];
    expected.sort();
    assert_eq!(state["sessionIds"], json!(expected));
    assert!(!shown(&app, &second));
    assert_ne!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        second
    );

    // A closed session leaves the set.
    app.request("session.close", json!({"sessionId":fourth}));
    assert_eq!(focus(&app)["sessionIds"].as_array().unwrap().len(), 2);

    // Exiting shows every session and keeps the set for next time.
    let exited = app.request("focus.exit", json!({}));
    assert_eq!(exited["focusMode"]["active"], false);
    assert_eq!(
        exited["focusMode"]["sessionIds"].as_array().unwrap().len(),
        2
    );
    assert!(shown(&app, &second));
    assert_eq!(banner(&app)["isVisible"], false);
    let selected = app.request("session.select", json!({"sessionId":second}));
    assert_eq!(selected["selectedSessionId"], second);

    for id in [&first, &second, &third] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_pinned_agent_keeps_its_panel_when_it_resumes_after_a_reboot() {
    let mut app = App::new();
    let create = |kind: &str, name: &str| {
        let session = app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh",
                "args":["-c","printf '__READY__\\n'; read line"],
                "cwd":app.directory.path(),"name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        id
    };
    let main = create("shell", "main");
    let assistant = create("codex", "assistant");
    app.request(
        "session.set_state",
        json!({"sessionId":assistant,"state":"idle","conversationId":"codex-conv-1"}),
    );
    app.request("session.pin", json!({"sessionId":assistant}));

    app.stop();
    app.kill_hosts();
    app.start();

    // The ended session still holds the panel, so its successor finds it there.
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], assistant);
    assert_eq!(state["selectedSessionId"], main);
    assert_eq!(state["sessions"][1]["state"], "exited");
    let resumed = app.request("session.restart", json!({"sessionId":assistant}));
    let resumed = resumed["id"].as_str().unwrap().to_owned();
    assert_ne!(resumed, assistant);
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], resumed);
    assert_eq!(state["selectedSessionId"], main);

    // And the new session is the one agtk pins the next time it starts.
    app.stop();
    app.start();
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["pinnedSessionId"], resumed);
    for id in [&main, &resumed] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn keys_typed_in_the_pinned_panel_reach_its_session_and_mark_its_turn_viewed() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::new();
    // Each typist writes the keys it gets to its own file.
    let typist = |name: &str, kind: &str| {
        let input = app.directory.path().join(format!("{name}-input"));
        let session = app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh",
                "args":["-c","stty raw -echo; printf '__READY__'; cat > \"$1\"", name, input],
                "cwd":app.directory.path(),"name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        (id, input)
    };
    let (main, main_input) = typist("main", "custom");
    let (other, _) = typist("other", "codex");
    let (assistant, panel_input) = typist("assistant", "codex");
    app.request("session.pin", json!({"sessionId":assistant}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let key =
        |code: u32, down: bool| call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
    let tap = |code: u32| {
        key(code, true);
        key(code, false);
    };
    thread::sleep(Duration::from_millis(300));
    key(125, true);
    tap(103);
    key(125, false);
    thread::sleep(Duration::from_millis(300));
    // Activate the window in the private compositor.
    call(
        "NotifyPointerMotionRelative",
        Some((-10000.0_f64, -10000.0_f64).to_variant()),
    );
    call(
        "NotifyPointerMotionRelative",
        Some((500.0_f64, 350.0_f64).to_variant()),
    );
    call("NotifyPointerButton", Some((272_i32, true).to_variant()));
    call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    thread::sleep(Duration::from_millis(300));

    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "{what}: {}",
                app.request("app.get_state", json!({}))
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    let in_panel = || {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], "pinned-panel").unwrap()["isSelected"] == true
    };
    let typed = |input: &std::path::Path, byte: u8| {
        std::fs::read(input).unwrap_or_default().contains(&byte)
    };
    let state_of = |id: &str| {
        let state = app.request("app.get_state", json!({}));
        state["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == id)
            .unwrap()["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    // Going to the pinned session puts the keyboard in its panel.
    app.request("session.select", json!({"sessionId":assistant}));
    wait_for("the panel did not take the focus", &in_panel);
    tap(30);
    wait_for("the key did not reach the pinned session", &|| {
        typed(&panel_input, b'a')
    });
    assert!(!typed(&main_input, b'a'));

    // Going to a session in the main area takes the keyboard back there.
    app.request("session.select", json!({"sessionId":main}));
    wait_for("the panel kept the focus", &|| !in_panel());
    tap(48);
    wait_for("the key did not reach the selected session", &|| {
        typed(&main_input, b'b')
    });
    assert!(!typed(&panel_input, b'b'));

    // A turn that finishes in the panel stays ready until the user goes there.
    let finish_turn = |id: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":"busy"}));
        app.request("session.set_state", json!({"sessionId":id,"state":"ready"}))["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(finish_turn(&assistant), "ready");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(state_of(&assistant), "ready");
    app.request("session.select", json!({"sessionId":assistant}));
    wait_for("going to the panel did not mark its turn viewed", &|| {
        state_of(&assistant) == "idle"
    });
    // And one that finishes while the user is in the panel is viewed at once.
    assert_eq!(finish_turn(&assistant), "idle");

    // Next ready passes through the panel like through any other session.
    for id in [&other, &assistant] {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":"waiting"}),
        );
    }
    app.activate_action("next-ready-session");
    wait_for("next ready did not leave the panel", &|| !in_panel());
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        other
    );
    app.activate_action("next-ready-session");
    wait_for("next ready did not go to the panel", &in_panel);
    assert_eq!(
        app.request("app.get_state", json!({}))["selectedSessionId"],
        other
    );
    app.activate_action("next-ready-session");
    wait_for("next ready did not return to the selected session", &|| {
        !in_panel()
    });

    call("Stop", None);
    for id in [&main, &other, &assistant] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn session_visits_log_each_switch_and_survive_a_restart() {
    let mut app = App::new();
    let create = |name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh","args":["-c","exec sleep 30"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let visited = |app: &App, params: Value| {
        let result = app.request("session.visits", params);
        let visits = result["visits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|visit| {
                assert!(visit["at"].as_u64().unwrap() <= result["now"].as_u64().unwrap());
                (
                    visit["sessionId"].as_str().unwrap().to_owned(),
                    visit["name"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<Vec<_>>();
        (visits, result["now"].as_u64().unwrap())
    };
    let entry = |id: &str, name: &str| (id.to_owned(), name.to_owned());

    // The first session fills the empty main area, which is the first visit.
    let first = create("first");
    let second = create("second");
    let assistant = create("assistant");
    assert_eq!(visited(&app, json!({})).0, [entry(&first, "first")]);

    app.request("session.select", json!({"sessionId":second}));
    // Selecting the selected session again is not a switch.
    app.request("session.select", json!({"sessionId":second}));
    app.request(
        "session.rename",
        json!({"sessionId":first,"name":"first renamed"}),
    );
    thread::sleep(Duration::from_millis(5));
    let (_, before_return) = visited(&app, json!({}));
    thread::sleep(Duration::from_millis(5));
    app.request("session.select", json!({"sessionId":first}));
    let all = [
        entry(&first, "first"),
        entry(&second, "second"),
        entry(&first, "first renamed"),
    ];
    let (visits, now) = visited(&app, json!({}));
    assert_eq!(visits, all);
    assert_eq!(visited(&app, json!({"sinceMs":before_return})).0, all[2..]);
    assert_eq!(visited(&app, json!({"limit":2})).0, all[1..]);
    assert_eq!(visited(&app, json!({"sinceMs":now + 1})).0, []);

    // Going to the pinned session's panel leaves the main area as it is.
    app.request("session.pin", json!({"sessionId":assistant}));
    app.request("session.select", json!({"sessionId":assistant}));
    assert_eq!(visited(&app, json!({})).0, all);

    // A restart shows the same session again, which adds no visit.
    app.stop();
    app.start();
    assert_eq!(visited(&app, json!({})).0, all);
    for id in [&first, &second, &assistant] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_nudge_shows_above_the_pinned_panel_until_it_is_dismissed() {
    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }
    let mut app = App::new();
    let create = |app: &App, name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh","args":["-c","exec sleep 30"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let nudge = |app: &App| app.request("app.get_state", json!({}))["nudge"].clone();
    let bar = |app: &App| {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], "pinned-nudge").unwrap().clone()
    };
    let main = create(&app, "main");
    let assistant = create(&app, "assistant");

    // Without a pinned session there is no panel to show it in.
    match app.request_body("nudge.post", json!({"text":"Too early"})) {
        ResponseBody::Failure(error) => assert_eq!(error.code, ErrorCode::OperationRefused),
        body => panic!("a nudge without a pinned session succeeded: {body:?}"),
    }
    assert_eq!(nudge(&app), Value::Null);
    assert_eq!(bar(&app)["isVisible"], false);

    // The user closed the right sidebar, and a restart leaves it closed.
    app.request("session.pin", json!({"sessionId":assistant}));
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference("changesSidebarOpen", &json!(false))
        .unwrap();
    app.start();
    let inspection = app.request("ui.inspect", json!({}));
    assert_eq!(
        find(&inspection["root"], "pinned-panel").unwrap()["isVisible"],
        false
    );

    // A nudge opens it again.
    let posted = app.request("nudge.post", json!({"text":"  Five sessions open  "}));
    let inspection = app.request("ui.inspect", json!({}));
    assert_eq!(
        find(&inspection["root"], "pinned-panel").unwrap()["isVisible"],
        true
    );
    assert_eq!(posted["nudge"], "Five sessions open");
    assert_eq!(nudge(&app), "Five sessions open");
    assert_eq!(bar(&app)["isVisible"], true);
    assert_eq!(bar(&app)["label"], "Five sessions open");

    // A new nudge replaces the one before; the user dismisses it with its button.
    app.request("nudge.post", json!({"text":"The review waits for you"}));
    assert_eq!(nudge(&app), "The review waits for you");
    app.activate_action("nudge-dismiss");
    assert_eq!(nudge(&app), Value::Null);
    assert_eq!(bar(&app)["isVisible"], false);

    // The caller can take it back, and it goes with the panel.
    app.request("nudge.post", json!({"text":"End of the block"}));
    assert_eq!(app.request("nudge.clear", json!({}))["nudge"], Value::Null);
    assert_eq!(nudge(&app), Value::Null);
    app.request("nudge.post", json!({"text":"End of the block"}));
    app.request("session.unpin", json!({}));
    assert_eq!(nudge(&app), Value::Null);
    for id in [&main, &assistant] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_pinned_panel_keeps_a_font_size_of_its_own() {
    let mut app = App::new();
    // Each shell answers a line of input with the columns of its terminal.
    let shell = |app: &App, name: &str| {
        let session = app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh",
                "args":["-c","stty -echo; printf '__READY__\\n'; while read tag; do printf '__%s_%s__\\n' \"$tag\" \"$(stty size | cut -d' ' -f2)\"; done"],
                "cwd":app.directory.path(),"name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        id
    };
    let tags = AtomicU64::new(0);
    let columns = |app: &App, id: &str| -> u32 {
        let tag = format!("t{}", tags.fetch_add(1, Ordering::Relaxed));
        app.request(
            "session.send_input",
            json!({"sessionId":id,"text":tag,"appendEnter":true}),
        );
        let text = app.wait_text(id, &format!("__{tag}_"));
        text.lines()
            .find_map(|line| {
                line.trim()
                    .strip_prefix(&format!("__{tag}_"))?
                    .strip_suffix("__")
            })
            .unwrap()
            .parse()
            .unwrap()
    };
    // A terminal learns its new width a moment after its font or its place
    // changes, and the sidebar slides open, so wait until the width stands still.
    let wait_columns = |app: &App, id: &str, what: &str, fits: &dyn Fn(u32) -> bool| -> u32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut before = 0;
        loop {
            let now = columns(app, id);
            if now == before && fits(now) {
                return now;
            }
            assert!(Instant::now() < deadline, "{what}: {now} columns");
            before = now;
            thread::sleep(Duration::from_millis(200));
        }
    };
    let appearance = |app: &App| app.request("app.get_state", json!({}))["appearance"].clone();

    let main = shell(&app, "main");
    let assistant = shell(&app, "assistant");
    app.request("session.pin", json!({"sessionId":assistant}));
    assert_eq!(appearance(&app)["pinnedFontSize"], Value::Null);
    // Let the sidebar slide open before measuring: it takes room from the main area.
    thread::sleep(Duration::from_millis(700));
    let main_columns = wait_columns(&app, &main, "the main terminal has no width", &|c| c > 0);
    let panel_columns = wait_columns(&app, &assistant, "the panel terminal has no width", &|c| {
        c > 0
    });

    // A smaller size in the panel fits more columns there, and only there.
    let set = app.request("appearance.set", json!({"pinnedFontSize":7}));
    assert_eq!(set["pinnedFontSize"], 7);
    assert_eq!(set["font"], "Monospace 11");
    let small_panel = wait_columns(&app, &assistant, "the panel kept its font", &|c| {
        c > panel_columns
    });
    assert_eq!(
        wait_columns(&app, &main, "the main terminal has no width", &|c| c > 0),
        main_columns
    );

    // The terminal font changes the main area, and no longer the panel.
    app.request("appearance.set", json!({"font":"Monospace 16"}));
    wait_columns(&app, &main, "the main terminal kept its font", &|c| {
        c < main_columns
    });
    assert_eq!(
        wait_columns(&app, &assistant, "the panel has no width", &|c| c > 0),
        small_panel
    );
    assert_eq!(appearance(&app)["pinnedFontSize"], 7);

    // The size is kept over a restart, and stays with the panel, not the session.
    app.stop();
    app.start();
    assert_eq!(appearance(&app)["pinnedFontSize"], 7);
    wait_columns(&app, &assistant, "the restart lost the panel font", &|c| {
        c == small_panel
    });
    app.request("session.pin", json!({"sessionId":main}));
    wait_columns(
        &app,
        &main,
        "the new pinned session kept the main font",
        &|c| c == small_panel,
    );

    for id in [&main, &assistant] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn ctrl_scroll_over_the_pinned_panel_resizes_only_its_terminal() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    // A maximized window starts at (0, 0), so its coordinates are the pointer's.
    let mut app = App::new();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference(
            "windowSize",
            &json!({"width":1200,"height":800,"maximized":true}),
        )
        .unwrap();
    app.start();
    let create = |name: &str| {
        app.request(
            "session.create",
            json!({
                "kind":"custom","command":"/bin/sh","args":["-c","exec sleep 30"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let main = create("main");
    let assistant = create("assistant");
    app.request("session.pin", json!({"sessionId":assistant}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let key = |code: u32, state: bool| {
        call("NotifyKeyboardKeycode", Some((code, state).to_variant()));
    };
    let wheel = |steps: i32| {
        call(
            "NotifyPointerAxisDiscrete",
            Some((0_u32, steps).to_variant()),
        );
    };
    // Puts the pointer inside a part of the window, a share of its width from its left edge.
    let move_into = |node: &str, across: f64| {
        let inspection = app.request("ui.inspect", json!({}));
        let bounds = &find(&inspection["root"], node).unwrap()["bounds"];
        let x = bounds["x"].as_f64().unwrap() + bounds["width"].as_f64().unwrap() * across;
        let y = bounds["y"].as_f64().unwrap() + bounds["height"].as_f64().unwrap() * 0.6;
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
    };
    let assert_sizes = |font: &str, pinned: Value| {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let appearance = app.request("app.get_state", json!({}))["appearance"].clone();
            if appearance["font"] == font && appearance["pinnedFontSize"] == pinned {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "expected terminal {font}, pinned {pinned}: {appearance}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    // Let the sidebar slide open, then click in the panel: that makes the
    // window the active one, so that it gets the keys.
    thread::sleep(Duration::from_millis(700));
    move_into("pinned-panel", 0.5);
    call("NotifyPointerButton", Some((272_i32, true).to_variant()));
    call("NotifyPointerButton", Some((272_i32, false).to_variant()));
    thread::sleep(Duration::from_millis(300));
    // The virtual keyboard drops its first key, so spend one.
    key(42, true);
    key(42, false);

    // Over the panel only its own size moves. It starts from the terminal size.
    key(29, true);
    wheel(1);
    assert_sizes("Monospace 11", json!(10));
    wheel(1);
    assert_sizes("Monospace 11", json!(9));
    wheel(-1);
    assert_sizes("Monospace 11", json!(10));
    key(29, false);

    // The shortcut that enlarges everything takes the panel along.
    app.activate_action("increase-font-size");
    assert_sizes("Monospace 12", json!(11));

    call("Stop", None);
    for id in [&main, &assistant] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

/// A TUI that reports the mouse and copies with wl-copy on each release. It writes
/// what it gets, without the mouse reports, to the file in its first argument.
const FULLSCREEN_TUI: &str = r#"
import os, re, subprocess, sys, tty
tty.setraw(0)
os.write(1, b"\x1b[?1000h\x1b[?1006hselect these words please\r\n__READY__")
mouse = re.compile(rb"\x1b\[<\d+;\d+;\d+([Mm])")
with open(sys.argv[1], "ab", buffering=0) as received:
    while data := os.read(0, 4096):
        for report in mouse.finditer(data):
            if report.group(1) == b"m":
                subprocess.run(["wl-copy", "these words"],
                               env={**os.environ, "WAYLAND_DISPLAY": sys.argv[2]})
        received.write(mouse.sub(b"", data))
"#;

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn ctrl_scroll_over_the_reader_or_an_ask_resizes_only_those() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    let logs = app.directory.path().join("claude/projects/demo");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("reader-1.jsonl"),
        [
            json!({"type":"user","uuid":"r1","parentUuid":null,
                "message":{"role":"user","content":"Hi"}}),
            json!({"type":"assistant","uuid":"r2","parentUuid":"r1",
                "message":{"role":"assistant","content":[{"type":"text","text":"An answer to read"}]}}),
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    )
    .unwrap();
    let id = app.request(
        "session.create",
        json!({"kind":"claude","cwd":app.directory.path(),"name":"reader"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.request(
        "session.set_state",
        json!({"sessionId":id,"state":"ready","conversationId":"reader-1"}),
    );
    assert_eq!(
        app.request("ui.show", json!({"surface":"reader"}))["shown"],
        true
    );

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
        thread::sleep(Duration::from_millis(60));
    };
    let sizes = |app: &App| {
        let appearance = app.request("app.get_state", json!({}))["appearance"].clone();
        (
            appearance["uiFontSize"].as_u64().unwrap(),
            appearance["readerFontSize"].as_u64().unwrap(),
        )
    };
    let wait_for_sizes = |expected: (u64, u64)| {
        let deadline = Instant::now() + Duration::from_secs(3);
        while sizes(&app) != expected {
            assert!(
                Instant::now() < deadline,
                "expected UI and reader {expected:?}, not {:?}",
                sizes(&app)
            );
            thread::sleep(Duration::from_millis(30));
        }
    };
    let ctrl_scroll_at = |x: f64, y: f64, steps: i32| {
        for motion in [(-10000.0, -10000.0), (x, y)] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
        }
        call("NotifyKeyboardKeycode", Some((29_u32, true).to_variant()));
        call(
            "NotifyPointerAxisDiscrete",
            Some((0_u32, steps).to_variant()),
        );
        call("NotifyKeyboardKeycode", Some((29_u32, false).to_variant()));
    };
    call("Start", None);
    thread::sleep(Duration::from_millis(1_000));
    // The first key only wakes the virtual keyboard.
    for down in [true, false] {
        call("NotifyKeyboardKeycode", Some((42_u32, down).to_variant()));
    }

    wait_for_sizes((13, 13));
    let before = app.request("ui.capture", json!({}));
    ctrl_scroll_at(700.0, 350.0, -4);
    wait_for_sizes((13, 17));
    thread::sleep(Duration::from_millis(300));
    let after = app.request("ui.capture", json!({}));
    assert_ne!(
        before["sha256"], after["sha256"],
        "the reader must resize live"
    );
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        for (name, capture) in [("reader-before.png", &before), ("reader-after.png", &after)] {
            std::fs::copy(
                capture["path"].as_str().unwrap(),
                std::path::Path::new(&target).join(name),
            )
            .unwrap();
        }
    }
    // Over the sidebar only the UI changes, and the reader keeps its size.
    ctrl_scroll_at(120.0, 400.0, 2);
    wait_for_sizes((11, 17));

    // The ask panel has the reader's size, so there a scroll changes that one.
    let set_state = |state: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":state}));
    };
    set_state("busy");
    let ask = app.request(
        "session.ask_user",
        json!({"sessionId":id,"title":"May it open?","about":"It is **tested**."}),
    )["askId"]
        .clone();
    set_state("ready");
    let panel = || {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        let panel = find_node(&root, "ask-panel").unwrap();
        let bounds = panel["bounds"].clone();
        let side = |name: &str| bounds[name].as_f64().unwrap_or_default();
        (panel["isVisible"] == true)
            .then(|| (side("x"), side("y"), side("width"), side("height")))
            .filter(|(_, _, _, height)| *height > 0.0)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while panel().is_none() {
        assert!(
            Instant::now() < deadline,
            "no ask panel: {}",
            app.request("app.get_state", json!({}))["sessions"]
        );
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(300));
    let (x, y, width, height) = panel().unwrap();
    ctrl_scroll_at(x + width / 2.0, y + height / 2.0, -4);
    wait_for_sizes((11, 21));
    thread::sleep(Duration::from_millis(300));
    let larger = panel().unwrap().3;
    if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
        let capture = app.request("ui.capture", json!({}));
        std::fs::copy(
            capture["path"].as_str().unwrap(),
            std::path::Path::new(&target).join("ask-after.png"),
        )
        .unwrap();
    }
    assert!(larger > height, "the panel stayed {height} high: {larger}");
    app.request("session.close_asks", json!({"sessionId":id,"askIds":[ask]}));

    app.activate_action("increase-font-size");
    wait_for_sizes((12, 22));
    call("Stop", None);

    app.stop();
    app.start();
    assert_eq!(sizes(&app), (12, 22));
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn the_reader_toggle_takes_a_click_at_the_bottom_edge_of_the_screen() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::maximized();
    let id = app.request(
        "session.create",
        json!({"kind":"claude","cwd":app.directory.path(),"name":"reader"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.request("session.select", json!({"sessionId":id}));
    let toggle = || {
        let inspection = app.request("ui.inspect", json!({}));
        find_node(&inspection["root"], "reader-toggle")
            .unwrap()
            .clone()
    };

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let send = |path: &str, interface: &str, method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            path,
            interface,
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap()
    };
    let remote = send(
        "/org/gnome/Mutter/RemoteDesktop",
        destination,
        "CreateSession",
        None,
    );
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        send(
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters,
        );
        thread::sleep(Duration::from_millis(60));
    };
    call("Start", None);
    thread::sleep(Duration::from_millis(1_000));

    // Near both ends of the button, with the pointer pushed down until the
    // screen stops it.
    for from_left in [true, false] {
        let before = toggle();
        assert_eq!(before["isVisible"], true);
        let left = before["bounds"]["x"].as_f64().unwrap();
        let width = before["bounds"]["width"].as_f64().unwrap();
        let x = left + if from_left { 2.0 } else { width - 2.0 };
        for motion in [(-10000.0, -10000.0), (x, 0.0), (0.0, 10000.0)] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
        }
        for down in [true, false] {
            call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while toggle()["isSelected"] == before["isSelected"] {
            assert!(
                Instant::now() < deadline,
                "a click at the bottom edge missed {before}"
            );
            thread::sleep(Duration::from_millis(30));
        }
    }
    call("Stop", None);
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn text_selected_in_an_agent_terminal_takes_a_comment_for_that_session() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    // A maximized window starts at (0, 0), so its coordinates are the pointer's.
    let mut app = App::new();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference(
            "windowSize",
            &json!({"width":1200,"height":800,"maximized":true}),
        )
        .unwrap();
    app.start();
    // Each typist shows a line to select and writes the keys it gets to its own file.
    let typist = |name: &str, kind: &str| {
        let input = app.directory.path().join(format!("{name}-input"));
        let session = app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh",
                "args":["-c","stty raw -echo; printf 'select these words please\\r\\n__READY__'; cat > \"$1\"", name, input],
                "cwd":app.directory.path(),"name":name
            }),
        );
        let id = session["id"].as_str().unwrap().to_owned();
        app.wait_text(&id, "__READY__");
        (id, input)
    };
    let (agent, agent_input) = typist("agent", "codex");
    let (shell, shell_input) = typist("shell", "custom");
    // Like Claude's fullscreen TUI: it takes the mouse, and copies what it
    // selected with wl-copy when the mouse lets go.
    let fullscreen_input = app.directory.path().join("fullscreen-input");
    let fullscreen = app.request(
        "session.create",
        json!({
            "kind":"claude","command":"/usr/bin/python3",
            "args":["-c", FULLSCREEN_TUI, fullscreen_input, std::env::var("AGTK_TEST_DISPLAY").unwrap()],
            "cwd":app.directory.path(),"name":"fullscreen"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.wait_text(&fullscreen, "__READY__");

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let tap = |code: u32| {
        call("NotifyKeyboardKeycode", Some((code, true).to_variant()));
        call("NotifyKeyboardKeycode", Some((code, false).to_variant()));
    };
    let button = |down: bool| {
        call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        thread::sleep(Duration::from_millis(50));
    };
    // The terminal's first line, where the typist's text is.
    let first_line = || {
        let inspection = app.request("ui.inspect", json!({}));
        let bounds = &find(&inspection["root"], "terminal-pane").unwrap()["bounds"];
        (
            bounds["x"].as_f64().unwrap() + 14.0,
            bounds["y"].as_f64().unwrap() + 14.0,
        )
    };
    let move_to = |x: f64, y: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
    };
    // Double-clicks the first word of the first line, which selects it.
    let select_word = || {
        let (x, y) = first_line();
        move_to(x, y);
        for _ in 0..2 {
            call("NotifyPointerButton", Some((272_i32, true).to_variant()));
            thread::sleep(Duration::from_millis(40));
            call("NotifyPointerButton", Some((272_i32, false).to_variant()));
            thread::sleep(Duration::from_millis(40));
        }
        thread::sleep(Duration::from_millis(300));
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(30));
        }
    };
    let received = |input: &std::path::Path| std::fs::read_to_string(input).unwrap_or_default();

    // A click makes the window the active one, so that it gets the keys.
    thread::sleep(Duration::from_millis(700));
    let (x, y) = first_line();
    move_to(x, y + 200.0);
    button(true);
    button(false);
    thread::sleep(Duration::from_millis(300));
    // The virtual keyboard drops its first key, so spend one.
    tap(42);

    // In an agent session, the keys go to the comment box, and Enter sends the
    // selection with the comment to that session.
    app.request("session.select", json!({"sessionId":agent}));
    thread::sleep(Duration::from_millis(300));
    select_word();
    tap(45);
    tap(28);
    wait_for("the comment did not reach the agent", &|| {
        received(&agent_input).ends_with("x\r")
    });
    // A paste turns each newline into a carriage return.
    assert_eq!(
        received(&agent_input),
        "Comment on this text from your terminal:\r```\rselect\r```\rx\r"
    );

    // In a shell, a selection only copies, and keys still go to the terminal.
    app.request("session.select", json!({"sessionId":shell}));
    thread::sleep(Duration::from_millis(300));
    select_word();
    tap(45);
    wait_for("the key did not reach the shell", &|| {
        received(&shell_input) == "x"
    });
    let share_button = || {
        let inspection = app.request("ui.inspect", json!({}));
        find(&inspection["root"], "share-clipboard")
            .unwrap()
            .clone()
    };
    assert_eq!(share_button()["isVisible"], false);

    // A TUI that selects and copies by itself gets the box for what it copied.
    app.request("session.select", json!({"sessionId":fullscreen}));
    thread::sleep(Duration::from_millis(300));
    let (x, y) = first_line();
    move_to(x, y);
    button(true);
    button(false);
    thread::sleep(Duration::from_millis(1000));
    tap(45);
    tap(28);
    wait_for("the comment did not reach the fullscreen agent", &|| {
        received(&fullscreen_input).ends_with("x\r")
    });
    assert_eq!(
        received(&fullscreen_input),
        "Comment on this text from your terminal:\r```\rthese words\r```\rx\r"
    );

    // The status bar's button saves the clipboard to a file for the agent.
    app.request("session.select", json!({"sessionId":agent}));
    thread::sleep(Duration::from_millis(300));
    let share = share_button();
    assert_eq!(share["isVisible"], true);
    let middle = |start: &str, size: &str| {
        let bounds = &share["bounds"];
        bounds[start].as_f64().unwrap() + bounds[size].as_f64().unwrap() / 2.0
    };
    move_to(middle("x", "width"), middle("y", "height"));
    button(true);
    button(false);
    thread::sleep(Duration::from_millis(500));
    tap(45);
    tap(28);
    let shared = app.directory.path().join("rut-notes/paste-");
    let reply = format!("x\r\rClipboard contents: {}", shared.display());
    wait_for("the shared clipboard did not reach the agent", &|| {
        received(&agent_input).contains(&reply)
    });

    call("Stop", None);
    for id in [&agent, &shell, &fullscreen] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

/// A TUI that takes the mouse, shows a file path and a URL, and writes the mouse
/// reports and other input it gets to the file in its first argument.
const MOUSE_REPORTING_TUI: &str = r#"
import os, sys, tty
tty.setraw(0)
os.write(1, b"\x1b[?1000h\x1b[?1002h\x1b[?1006hlinked.rs is the file\r\nhttps://example.com/a?b=1 is the link\r\n__READY__")
with open(sys.argv[1], "ab", buffering=0) as received:
    while data := os.read(0, 4096):
        received.write(data)
"#;

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn a_click_on_a_terminal_link_opens_it_without_the_program_seeing_the_click() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    // A maximized window starts at (0, 0), so its coordinates are the pointer's.
    let mut app = App::new();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference(
            "windowSize",
            &json!({"width":1200,"height":800,"maximized":true}),
        )
        .unwrap();
    app.start();
    std::fs::write(app.directory.path().join("linked.rs"), "fn main() {}\n").unwrap();
    let reports = app.directory.path().join("mouse-reports");
    let id = app.request(
        "session.create",
        json!({
            "kind":"claude","command":"/usr/bin/python3",
            "args":["-c", MOUSE_REPORTING_TUI, reports],
            "cwd":app.directory.path(),"name":"mouse"
        }),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.wait_text(&id, "__READY__");

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let button = |down: bool| {
        call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        thread::sleep(Duration::from_millis(40));
    };
    let nudge = |x: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((x, 0.0_f64).to_variant()),
        );
        thread::sleep(Duration::from_millis(40));
    };
    // Inside the path on the terminal's first line. Not on its first character:
    // VTE finds no link in the screen's first cell after a hover over an empty line.
    let first_line = || {
        let inspection = app.request("ui.inspect", json!({}));
        let bounds = &find(&inspection["root"], "terminal-pane").unwrap()["bounds"];
        (
            bounds["x"].as_f64().unwrap() + 44.0,
            bounds["y"].as_f64().unwrap() + 14.0,
        )
    };
    let move_to_link = || {
        let (x, y) = first_line();
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
    };
    // Presses and releases of the left button, from the SGR mouse reports.
    let clicks = || {
        let reports = std::fs::read_to_string(&reports).unwrap_or_default();
        // A report ends at its first M or m; pasted text may follow it.
        let reports: Vec<&str> = reports
            .split("\x1b[<")
            .skip(1)
            .filter_map(|report| report.split_inclusive(['M', 'm']).next())
            .collect();
        let count = |end: char| {
            reports
                .iter()
                .filter(|report| report.starts_with("0;") && report.ends_with(end))
                .count()
        };
        (count('M'), count('m'))
    };
    let file_tab_open = || {
        app.request("ui.inspect", json!({}))
            .to_string()
            .contains("linked.rs (File)")
    };

    // A click makes the window the active one; well below the path.
    thread::sleep(Duration::from_millis(700));
    let (x, y) = first_line();
    call(
        "NotifyPointerMotionRelative",
        Some((-10000.0_f64, -10000.0_f64).to_variant()),
    );
    call(
        "NotifyPointerMotionRelative",
        Some((x, y + 200.0).to_variant()),
    );
    button(true);
    button(false);
    thread::sleep(Duration::from_millis(600));
    // On a small screen that click only closes the sidebar over the terminal.
    let (presses, releases) = clicks();
    let after = |more: usize| (presses + more, releases + more);

    // A double-click on the path goes to the program, which selects with it,
    // and opens nothing.
    move_to_link();
    for _ in 0..2 {
        button(true);
        button(false);
    }
    thread::sleep(Duration::from_millis(800));
    assert_eq!(
        clicks(),
        after(2),
        "a double-click on a link reaches the program"
    );
    assert!(!file_tab_open(), "a double-click opened the link");

    // A drag that starts on the path selects in the program.
    thread::sleep(Duration::from_millis(600));
    move_to_link();
    button(true);
    for _ in 0..4 {
        nudge(15.0);
    }
    button(false);
    thread::sleep(Duration::from_millis(800));
    assert_eq!(clicks(), after(3), "a drag from a link reaches the program");
    assert!(
        std::fs::read_to_string(&reports)
            .unwrap()
            .contains("\x1b[<32;"),
        "the program saw no drag"
    );
    assert!(!file_tab_open(), "a drag opened the link");

    // A right-click shows a menu instead, which the program does not see. The
    // copied text comes back when pasted, so the terminal has the keys again.
    let right_click = || {
        for down in [true, false] {
            call("NotifyPointerButton", Some((273_i32, down).to_variant()));
            thread::sleep(Duration::from_millis(40));
        }
        thread::sleep(Duration::from_millis(400));
    };
    let tap = |codes: &[u32]| {
        for code in codes {
            call("NotifyKeyboardKeycode", Some((*code, true).to_variant()));
        }
        for code in codes.iter().rev() {
            call("NotifyKeyboardKeycode", Some((*code, false).to_variant()));
        }
        thread::sleep(Duration::from_millis(200));
    };
    let (ctrl, shift, v) = (29, 42, 47);
    // The first key only wakes the virtual keyboard.
    tap(&[shift]);
    for (line, copied) in [(0.0, "linked.rs"), (19.0, "https://example.com/a?b=1")] {
        move_to_link();
        call(
            "NotifyPointerMotionRelative",
            Some((0.0_f64, line).to_variant()),
        );
        right_click();
        // Copy is the second entry.
        call(
            "NotifyPointerMotionRelative",
            Some((0.0_f64, 56.0_f64).to_variant()),
        );
        button(true);
        button(false);
        thread::sleep(Duration::from_millis(400));
        tap(&[ctrl, shift, v]);
        let received = std::fs::read_to_string(&reports).unwrap();
        assert!(received.contains(copied), "no {copied} in {received:?}");
        assert!(
            !received.contains("\x1b[<2;"),
            "the program saw a right-click"
        );
    }
    assert_eq!(clicks(), after(3), "the program saw a click in the menu");
    assert!(!file_tab_open(), "copying opened the link");

    // A plain click, with a little travel as a hand makes, opens the file in
    // agtk, and the program never sees it. Each step above also shows that
    // the handed-back clicks left nothing waiting.
    thread::sleep(Duration::from_millis(600));
    move_to_link();
    button(true);
    nudge(2.0);
    button(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !file_tab_open() {
        assert!(Instant::now() < deadline, "the click did not open the file");
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(300));
    assert_eq!(clicks(), after(3), "the program saw the click on the link");

    call("Stop", None);
    app.request("session.close", json!({"sessionId":id}));
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn a_session_the_user_resumes_gets_the_keyboard() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::maximized();
    let create = |name: &str, kind: &str| {
        app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh","args":["-c","exec sleep 60"],
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let main = create("main", "custom");
    let agent = create("agent", "codex");
    app.request(
        "session.set_state",
        json!({"sessionId":agent,"state":"idle","conversationId":"codex-conv-1"}),
    );
    app.request("session.select", json!({"sessionId":main}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let pause = |millis: u64| thread::sleep(Duration::from_millis(millis));
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    let click = |(x, y): (f64, f64)| {
        for motion in [(-10000.0, -10000.0), (x, y)] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
            pause(20);
        }
        for down in [true, false] {
            call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        }
    };
    // The agent gets another id each time it starts.
    let agent_in = |state: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let reply = app.request("app.get_state", json!({}));
            let sessions = reply["sessions"].as_array().unwrap();
            if let Some(session) = sessions
                .iter()
                .find(|session| session["name"] == "agent" && session["state"] == state)
            {
                return session["id"].as_str().unwrap().to_owned();
            }
            assert!(Instant::now() < deadline, "no {state} agent: {reply}");
            pause(30);
        }
    };
    let selected = || app.request("app.get_state", json!({}))["selectedSessionId"].clone();
    const SHIFT: u32 = 42;
    const ENTER: u32 = 28;
    const A: u32 = 30;
    const B: u32 = 48;

    // The first click only activates the window, and the first key is lost.
    pause(500);
    click((700.0, 400.0));
    pause(300);
    tap(SHIFT);

    // The play button on the row of a session that is not selected.
    app.request("session.park", json!({"sessionId":agent}));
    let parked = agent_in("exited");
    assert_eq!(selected(), main.as_str());
    pause(300);
    let inspection = app.request("ui.inspect", json!({}));
    let play = &find(&inspection["root"], &format!("session-park-{parked}")).unwrap()["bounds"];
    let bound = |name: &str| play[name].as_f64().unwrap();
    click((
        bound("x") + bound("width") / 2.0,
        bound("y") + bound("height") / 2.0,
    ));
    let resumed = agent_in("idle");
    app.wait_text(&resumed, "__RESTORE_ARGS_resume_codex-conv-1__");
    assert_eq!(selected(), resumed.as_str());
    tap(A);
    tap(ENTER);
    app.wait_text(&resumed, "__INPUT_a__");

    // Enter in the terminal of the selected session.
    app.request("session.park", json!({"sessionId":resumed}));
    app.wait_text(&agent_in("exited"), "Press Enter to resume");
    tap(ENTER);
    let resumed = agent_in("idle");
    app.wait_text(&resumed, "__RESTORE_ARGS_resume_codex-conv-1__");
    assert_eq!(selected(), resumed.as_str());
    tap(B);
    tap(ENTER);
    app.wait_text(&resumed, "__INPUT_b__");

    // A script that resumes it leaves the user where they are.
    app.request("session.park", json!({"sessionId":resumed}));
    let parked = agent_in("exited");
    app.request("session.select", json!({"sessionId":main}));
    app.request("session.unpark", json!({"sessionId":parked}));
    let resumed = agent_in("idle");
    assert_eq!(selected(), main.as_str());

    call("Stop", None);
    for id in [&main, &resumed] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn dragging_a_session_to_waiting_on_others_asks_for_a_reason() {
    use glib::variant::ToVariant;

    fn find<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        (node["id"] == id).then_some(node).or_else(|| {
            node["children"]
                .as_array()?
                .iter()
                .find_map(|child| find(child, id))
        })
    }

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::new();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    store
        .set_preference("sidebarQueueView", &json!(true))
        .unwrap();
    // Maximized, so window coordinates are pointer coordinates.
    store
        .set_preference(
            "windowSize",
            &json!({"width":1000,"height":700,"maximized":true}),
        )
        .unwrap();
    app.start();
    let input = app.directory.path().join("main-input");
    let create = |name: &str, kind: &str, args: Value| {
        app.request(
            "session.create",
            json!({
                "kind":kind,"command":"/bin/sh","args":args,
                "cwd":app.directory.path(),"name":name
            }),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    // The shown session writes the keys it gets to a file.
    let main = create(
        "main",
        "custom",
        json!([
            "-c",
            "stty raw -echo; printf '__READY__'; cat > \"$1\"",
            "main",
            input
        ]),
    );
    app.wait_text(&main, "__READY__");
    let agent = |name: &str| {
        let id = create(name, "codex", json!(["-c", "exec sleep 60"]));
        // Nothing to Do has both, right above Waiting on Others.
        for state in ["busy", "ready"] {
            app.request("session.set_state", json!({"sessionId":id,"state":state}));
        }
        id
    };
    let first = agent("first");
    let second = agent("second");
    app.request("session.select", json!({"sessionId":main}));
    // A session moves to another group once its state has lasted.
    thread::sleep(Duration::from_secs(6));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let pause = |millis: u64| thread::sleep(Duration::from_millis(millis));
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    let button = |down: bool| call("NotifyPointerButton", Some((272_i32, down).to_variant()));
    let nudge = |x: f64, y: f64| {
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        pause(20);
    };
    let move_to = |(x, y): (f64, f64)| {
        nudge(-10000.0, -10000.0);
        nudge(x, y);
    };
    let bounds_of = |id: &str| {
        let inspection = app.request("ui.inspect", json!({}));
        let row = find(&inspection["root"], &format!("session-{id}")).unwrap();
        let bound = |name: &str| row["bounds"][name].as_f64().unwrap();
        (bound("x"), bound("y"), bound("width"), bound("height"))
    };
    let middle_of = |id: &str| {
        let (x, y, width, height) = bounds_of(id);
        (x + width / 2.0, y + height / 2.0)
    };
    let drag = |from: (f64, f64), to: (f64, f64)| {
        move_to(from);
        button(true);
        pause(50);
        for _ in 0..20 {
            nudge((to.0 - from.0) / 20.0, (to.1 - from.1) / 20.0);
        }
        pause(200);
        button(false);
        pause(700);
    };
    let mark_of = |id: &str| {
        let sessions = store.sessions().unwrap();
        let record = sessions.into_iter().find(|record| record.id == id);
        record.unwrap().turn_mark
    };
    let wait_for = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "{what}: {:?} {:?}",
                mark_of(&first),
                mark_of(&second)
            );
            pause(30);
        }
    };
    let on_others = |id: &str| mark_of(id).is_some_and(|mark| mark.on_others);
    let reason = |id: &str| mark_of(id).and_then(|mark| mark.reason);
    let typed = || std::fs::read_to_string(&input).unwrap_or_default();
    const ENTER: u32 = 28;
    const ESCAPE: u32 = 1;
    const SHIFT: u32 = 42;
    const A: u32 = 30;
    const B: u32 = 48;
    const X: u32 = 45;

    // The first click only activates the window, and the first key is lost.
    pause(500);
    move_to((700.0, 400.0));
    button(true);
    button(false);
    pause(300);
    tap(SHIFT);

    // On the group's header, which comes right after the last of Nothing to Do.
    let below = [&first, &second]
        .map(|id| bounds_of(id))
        .map(|(_, y, _, height)| y + height)
        .into_iter()
        .fold(0.0, f64::max);
    let from = middle_of(&first);
    drag(from, (from.0, below + 18.0));
    wait_for("the drop did not move the session", &|| on_others(&first));
    assert_eq!(reason(&first), None, "it moves before the answer");
    tap(X);
    tap(A);
    tap(ENTER);
    wait_for("Enter did not save the reason", &|| {
        reason(&first).as_deref() == Some("xa")
    });
    pause(300);

    // On a session in the group; Escape leaves out what was typed.
    drag(middle_of(&second), middle_of(&first));
    wait_for("the drop did not move the session", &|| on_others(&second));
    tap(X);
    tap(ESCAPE);
    pause(500);
    assert!(on_others(&second));
    assert_eq!(reason(&second), None);

    // The keyboard is back in the terminal, which saw nothing of the answers.
    tap(A);
    wait_for("the terminal did not get the keyboard back", &|| {
        typed() == "a"
    });

    // Back to Your Turn asks nothing.
    let (x, y, width, _) = [&first, &second]
        .map(|id| bounds_of(id))
        .into_iter()
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .unwrap();
    // Your Turn is empty now: its header is right above that of Waiting on Others.
    drag(middle_of(&first), (x + width / 2.0, y - 50.0));
    wait_for("the drop did not move the session back", &|| {
        !on_others(&first)
    });
    assert_eq!(reason(&first), None);
    tap(B);
    wait_for("the terminal lost the keyboard", &|| typed() == "ab");

    call("Stop", None);
    for id in [&main, &first, &second] {
        app.request("session.close", json!({"sessionId":id}));
    }
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn a_question_stands_until_the_user_answers_and_finished_work_is_marked() {
    let mut app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference("sidebarQueueView", &json!(true))
        .unwrap();
    app.start();
    let project = app.directory.path().join("asking-project");
    std::fs::create_dir(&project).unwrap();
    let id = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"asker"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let conversation = "3f0c2f0e-0000-4000-8000-000000000001";
    let logs = app.directory.path().join("claude/projects/asking");
    std::fs::create_dir_all(&logs).unwrap();
    let write_entry = |entry: Value| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(logs.join(format!("{conversation}.jsonl")))
            .unwrap();
        writeln!(file, "{entry}").unwrap();
    };
    let log = |prompt_id: &str, origin: &str| {
        write_entry(json!({
            "type":"user","promptId":prompt_id,"turnOrigin":origin,
            "message":{"role":"user","content":"Go on"}
        }));
    };
    let set_state = |app: &App, state: &str| {
        app.request(
            "session.set_state",
            json!({"sessionId":id,"state":state,"conversationId":conversation}),
        )
    };
    let prompted = |app: &App, prompt_id: &str| {
        app.request(
            "session.set_state",
            json!({
                "sessionId":id,"state":"busy","conversationId":conversation,
                "prompt":"Go on","promptId":prompt_id
            }),
        );
    };
    let report = |app: &App, params: Value| {
        let mut request = json!({"sessionId":id});
        request
            .as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        app.request_body("session.report_turn_end", request)
    };
    let session = |app: &App| {
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == id.as_str())
            .unwrap()
            .clone()
    };
    let ask = json!({"outcome":"question","question":"Merge PR 7 now?"});
    let is_open = |app: &App| session(app)["asks"][0]["title"] == "Merge PR 7 now?";
    // Longer than agtk needs to look a prompt up.
    let settle = || thread::sleep(Duration::from_millis(2_500));

    set_state(&app, "busy");
    assert!(matches!(
        report(&app, ask.clone()),
        ResponseBody::Success(_)
    ));
    set_state(&app, "ready");
    assert!(is_open(&app));

    // A timer starts a turn, and the agent says something else at its end.
    log("timer-1", "scheduled");
    prompted(&app, "timer-1");
    settle();
    set_state(&app, "ready");
    assert!(is_open(&app));
    // With its question open the agent is not done.
    assert!(matches!(
        report(&app, json!({"outcome":"done"})),
        ResponseBody::Failure(_)
    ));

    app.stop();
    app.start();
    set_state(&app, "ready");
    assert!(is_open(&app));

    // The user answers from another device, which only the log tells.
    log("phone-1", "human");
    prompted(&app, "phone-1");
    settle();
    assert_eq!(session(&app)["asks"], json!([]));

    // An answer in agtk itself closes it at once.
    report(&app, ask);
    set_state(&app, "ready");
    assert!(is_open(&app));
    app.request(
        "session.send_input",
        json!({"sessionId":id,"text":"Yes, merge it"}),
    );
    assert_eq!(session(&app)["asks"], json!([]));

    // Finished work stays marked until the next prompt.
    assert!(matches!(
        report(&app, json!({"outcome":"done"})),
        ResponseBody::Success(_)
    ));
    set_state(&app, "ready");
    assert!(session(&app)["doneAt"].is_u64());
    log("phone-2", "human");
    prompted(&app, "phone-2");
    assert_eq!(session(&app)["doneAt"], Value::Null);

    // An agent that forgets to report its question: the log has it.
    write_entry(json!({
        "type":"assistant",
        "message":{"role":"assistant","content":[
            {"type":"text","text":"It is merged. Shall I remove the branch?"}
        ]}
    }));
    set_state(&app, "ready");
    settle();
    assert_eq!(
        session(&app)["asks"][0]["title"],
        "Shall I remove the branch?"
    );
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn asks_have_rows_of_their_own_and_a_panel_with_their_context() {
    let mut app = App::maximized();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference("sidebarQueueView", &json!(true))
        .unwrap();
    app.start();
    let project = app.directory.path().join("asking-project");
    std::fs::create_dir(&project).unwrap();
    let create = |app: &App, name: &str| {
        app.request(
            "session.create",
            json!({"kind":"claude","cwd":project,"projectRoot":project,"name":name}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let other = create(&app, "other");
    let asker = create(&app, "asker");
    let set_state = |app: &App, id: &str, state: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":state}));
    };
    let ask = |app: &App, params: Value| {
        let mut request = json!({"sessionId":asker});
        request
            .as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        app.request("session.ask_user", request)
    };
    let titles = |app: &App| {
        let state = app.request("app.get_state", json!({}));
        let sessions = state["sessions"].as_array().unwrap().clone();
        let session = sessions
            .iter()
            .find(|session| session["id"] == asker.as_str());
        session.unwrap()["asks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ask| ask["title"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let node = |app: &App, id: &str| {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        find_node(&root, id).cloned()
    };
    let wait_for = |app: &App, what: &str, is_right: &dyn Fn(&App) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(12);
        while !is_right(app) {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(100));
        }
    };
    let row_shows = |app: &App, id: &str| node(app, id).is_some_and(|row| row["isVisible"] == true);
    set_state(&app, &other, "idle");
    app.request("session.select", json!({"sessionId":other}));

    set_state(&app, &asker, "busy");
    let first = ask(
        &app,
        json!({
            "title":"May the PRs open?","about":"Two PRs, **both tested**.",
            "advice":"Yes","ifYes":"Both open","ifNo":"The work stays on its branches",
            "links":[{"label":"PR 7","url":"https://example.org/7"}]
        }),
    )["askId"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = ask(
        &app,
        json!({"title":"Did the message go out?","about":"It may need a correction."}),
    )["askId"]
        .as_str()
        .unwrap()
        .to_owned();
    let row = |ask: &str| format!("ask-row-{asker}/{ask}");
    let own = format!("session-{asker}");
    // The turn that asked can go on for minutes.
    wait_for(
        &app,
        "no rows for the asks while the turn goes on",
        &|app| {
            row_shows(app, &row(&first)) && row_shows(app, &row(&second)) && row_shows(app, &own)
        },
    );
    // They stand for the session while its agent rests.
    set_state(&app, &asker, "ready");
    wait_for(&app, "the session has a row next to its asks", &|app| {
        row_shows(app, &row(&first)) && row_shows(app, &row(&second)) && !row_shows(app, &own)
    });
    let label = node(&app, &row(&first)).unwrap()["label"].clone();
    assert_eq!(label, "May the PRs open? | asking-project · asker");
    assert_eq!(node(&app, "ask-panel").unwrap()["isVisible"], false);

    // Its panel goes through both, the oldest first.
    app.request("session.select", json!({"sessionId":asker}));
    let panel = |app: &App| {
        let panel = node(app, "ask-panel").unwrap();
        let label = panel["label"]
            .as_str()
            .filter(|_| panel["isVisible"] == true);
        label.unwrap_or_default().to_owned()
    };
    wait_for(&app, "no panel", &|app| {
        panel(app).starts_with("May the PRs open?") && panel(app).ends_with("1 of 2")
    });
    assert_eq!(node(&app, &row(&first)).unwrap()["isSelected"], true);

    // While it works on something else, the asks stay and it has its own row too.
    app.request("session.select", json!({"sessionId":other}));
    thread::sleep(Duration::from_millis(1_100));
    set_state(&app, &asker, "busy");
    wait_for(&app, "no row for the session at work", &|app| {
        row_shows(app, &own) && row_shows(app, &row(&first)) && row_shows(app, &row(&second))
    });
    set_state(&app, &asker, "ready");

    // Which of the two a reply answers is for the agent to say.
    app.request(
        "session.send_input",
        json!({"sessionId":asker,"text":"Yes, open them"}),
    );
    wait_for(&app, "the asks stayed while it reads the reply", &|app| {
        !row_shows(app, &row(&first)) && !row_shows(app, &row(&second))
    });
    let note = app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"busy","prompt":"Yes, open them","takesNote":true}),
    )["note"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(note.contains(&first) && note.contains(&second), "{note}");
    let left = app.request(
        "session.close_asks",
        json!({"sessionId":asker,"askIds":[first]}),
    );
    assert_eq!(left["asks"][0]["id"], second.as_str());
    set_state(&app, &asker, "ready");
    wait_for(&app, "the other ask did not come back", &|app| {
        row_shows(app, &row(&second)) && !row_shows(app, &row(&first))
    });

    // One ask is answered by the reply. When it was none, the agent opens it
    // again without saying everything twice.
    app.request(
        "session.send_input",
        json!({"sessionId":asker,"text":"Which message?"}),
    );
    assert!(titles(&app).is_empty());
    let note = app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"busy","prompt":"Which message?","takesNote":true}),
    )["note"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        note.contains(&second) && note.contains("closed it"),
        "{note}"
    );
    let again = ask(&app, json!({"askId":second}));
    assert_eq!(again["asks"][0]["about"], "It may need a correction.");
    set_state(&app, &asker, "ready");

    // They outlive a restart.
    app.stop();
    app.start();
    set_state(&app, &asker, "ready");
    assert_eq!(titles(&app), ["Did the message go out?"]);
}

/// What the phone gets from agtk, by way of `tailscale serve`.
fn phone_request(app: &App, login: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream = UnixStream::connect(app.paths.web_socket()).unwrap();
    let method = if body.is_some() { "POST" } else { "GET" };
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: laptop\r\nConnection: close\r\nX-Agtk: 1\r\n\
         Tailscale-User-Login: {login}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut stream, &mut answer).unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head[9..12].parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or_default())
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn the_phone_answers_an_ask_and_leaves_the_window_as_it_is() {
    let mut app = App::new();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    let bin = app.directory.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tailscale = bin.join("tailscale");
    std::fs::write(
        &tailscale,
        "#!/bin/sh\necho '{\"BackendState\":\"Running\",\"Self\":{\"UserID\":1,\"DNSName\":\"laptop.example.ts.net.\"},\"User\":{\"1\":{\"LoginName\":\"me@example.com\"}}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&tailscale, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!app.paths.web_socket().exists(), "it is off at first");
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    for preference in ["phoneAccess", "sidebarQueueView"] {
        store.set_preference(preference, &json!(true)).unwrap();
    }
    drop(store);
    app.start();
    let me = |app: &App, path: &str, body: Option<Value>| {
        phone_request(app, "me@example.com", path, body)
    };
    let create = |app: &App, name: &str| {
        app.request(
            "session.create",
            json!({"kind":"claude","cwd":app.directory.path(),"name":name}),
        )["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let set_state = |app: &App, id: &str, state: &str| {
        app.request("session.set_state", json!({"sessionId":id,"state":state}));
    };
    let (asker, second, other) = (
        create(&app, "asker"),
        create(&app, "second"),
        create(&app, "other"),
    );
    app.request("session.select", json!({"sessionId":other}));
    let ask = |app: &App, id: &str, params: Value| {
        set_state(app, id, "busy");
        let mut request = json!({"sessionId":id});
        let fields = request.as_object_mut().unwrap();
        fields.extend(params.as_object().unwrap().clone());
        let ask = app.request("session.ask_user", request)["askId"].clone();
        set_state(app, id, "ready");
        ask.as_str().unwrap().to_owned()
    };
    let first_ask = ask(
        &app,
        &asker,
        json!({"title":"Which color?","about":"For the **door**.",
            "suggestedAnswers":[{"text":"Red","isAdvised":true},{"text":"Blue"}]}),
    );
    let second_ask = ask(
        &app,
        &second,
        json!({"title":"Which size?","about":"For the window."}),
    );
    app.wait_text(&asker, "\u{276f}");

    assert_eq!(
        phone_request(&app, "you@example.com", "/api/queue", None).0,
        403
    );
    let (_, queue) = me(&app, "/api/queue", None);
    let group = |queue: &Value, name: &str| {
        let groups = queue["groups"].as_array().unwrap();
        let group = groups.iter().find(|group| group["name"] == name);
        let items = group.and_then(|group| group["items"].as_array().cloned());
        items
            .unwrap_or_default()
            .iter()
            .map(|item| item["title"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(group(&queue, "your-turn"), ["Which color?", "Which size?"]);

    let (_, session) = me(&app, &format!("/api/sessions/{asker}"), None);
    assert_eq!(session["asks"][0]["about"], "<p>For the <b>door</b>.</p>");
    assert_eq!(session["takesMessage"], true);

    // The answer reaches the agent, and the phone goes on to the other ask.
    let answer = format!("/api/sessions/{asker}/asks/{first_ask}/answer");
    let (status, answered) = me(&app, &answer, Some(json!({"picked":"Green","text":""})));
    assert_eq!((status, answered["next"].is_null()), (409, true));
    let (status, answered) = me(
        &app,
        &answer,
        Some(json!({"picked":"Red","text":"Not too dark"})),
    );
    assert_eq!(status, 200, "{answered}");
    assert_eq!(answered["next"], json!({"session":second,"ask":second_ask}));
    let screen = app.wait_text(&asker, "Not too dark");
    assert!(
        screen.contains("Which color?") && screen.contains("Red"),
        "{screen}"
    );
    let state = app.request("app.get_state", json!({}));
    assert_eq!(state["selectedSessionId"], other.as_str());
    let (status, _) = me(&app, &answer, Some(json!({"picked":"Red","text":""})));
    assert_eq!(status, 409, "answered twice");

    // A message that the phone sends again goes once.
    let message = format!("/api/sessions/{other}/message");
    for _ in 0..2 {
        let body = json!({"text":"Go on please","key":"k1"});
        assert_eq!(me(&app, &message, Some(body)).0, 200);
    }
    let body = json!({"text":"And then stop","key":"k2"});
    assert_eq!(me(&app, &message, Some(body)).0, 200);
    let screen = app.wait_text(&other, "GOT[And then stop]");
    assert_eq!(screen.matches("GOT[Go on please]").count(), 1, "{screen}");

    // A dialog in the terminal would take the message for a choice.
    set_state(&app, &other, "waiting");
    let body = json!({"text":"Yes","key":"k3"});
    assert_eq!(me(&app, &message, Some(body)).0, 409);

    // Reading a result on the phone counts as reading it.
    set_state(&app, &second, "busy");
    set_state(&app, &second, "ready");
    let read = format!("/api/sessions/{second}/read");
    assert_eq!(me(&app, &read, Some(json!({}))).0, 200);
    let (_, session) = me(&app, &format!("/api/sessions/{second}"), None);
    assert_eq!(session["state"], "idle");
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn an_open_ask_takes_the_place_of_the_message_box_until_it_is_collapsed() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    for preference in ["sidebarQueueView", "readerView"] {
        store.set_preference(preference, &json!(true)).unwrap();
    }
    drop(store);
    let logs = app.directory.path().join("claude/projects/demo");
    std::fs::create_dir_all(&logs).unwrap();
    let answer = "A part of the answer.\n\n".repeat(40) + "The end of the answer.";
    std::fs::write(
        logs.join("asking-1.jsonl"),
        [
            json!({"type":"user","uuid":"r1","parentUuid":null,
                "message":{"role":"user","content":"Hi"}}),
            json!({"type":"assistant","uuid":"r2","parentUuid":"r1",
                "message":{"role":"assistant","content":[{"type":"text","text":answer}]}}),
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    )
    .unwrap();
    app.start();
    let asker = app.request(
        "session.create",
        json!({"kind":"claude","cwd":app.directory.path(),"name":"asker"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ask = |title: &str| {
        let set_state = |state: &str| {
            app.request(
                "session.set_state",
                json!({"sessionId":asker,"state":state,"conversationId":"asking-1"}),
            );
        };
        set_state("busy");
        let ask = app.request(
            "session.ask_user",
            json!({
                "sessionId":asker,"title":title,"about":"Why it **matters**.",
                "suggestedAnswers":[{"text":"Red","isAdvised":true},{"text":"Blue"}]
            }),
        );
        set_state("ready");
        ask["askId"].as_str().unwrap().to_owned()
    };

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    let click = |x: f64, y: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
        for down in [true, false] {
            call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        }
    };
    let node = |id: &str| {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        find_node(&root, id).cloned()
    };
    let wait_for = |what: &str, is_right: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !is_right() {
            assert!(
                Instant::now() < deadline,
                "{what}: {}",
                app.request("app.get_state", json!({}))
            );
            thread::sleep(Duration::from_millis(100));
        }
    };
    let click_node = |id: &str| {
        let bounds = node(id).unwrap()["bounds"].clone();
        let middle = |start: &str, size: &str| {
            bounds[start].as_f64().unwrap() + bounds[size].as_f64().unwrap() / 2.0
        };
        click(middle("x", "width"), middle("y", "height"));
    };
    let shows = |id: &str| node(id).is_some_and(|node| node["isVisible"] == true);
    let has_keyboard = |id: &str| node(id).is_some_and(|node| node["isSelected"] == true);
    let side = |id: &str, name: &str| node(id).unwrap()["bounds"][name].as_f64().unwrap();
    let capture = |name: &str| {
        if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
            thread::sleep(Duration::from_millis(400));
            let capture = app.request("ui.capture", json!({}));
            let target = std::path::Path::new(&target).join(name);
            std::fs::copy(capture["path"].as_str().unwrap(), target).unwrap();
        }
    };
    const ESCAPE: u32 = 1;
    const ENTER: u32 = 28;
    let type_yes = |id: &str| {
        for code in [21, 18, 31] {
            tap(code);
        }
        wait_for("the box did not take the keys", &|| {
            node(id).unwrap()["label"] == "yes"
        });
    };

    // The first click in a headless session only activates the window, and its
    // first key gets lost, so that is a Shift.
    wait_for("no message box", &|| shows("reader-composer"));
    click_node("reader-composer");
    tap(42);
    wait_for("the message box did not get the keyboard", &|| {
        has_keyboard("reader-composer")
    });

    // The ask takes the place of the empty message box, and its keyboard.
    let first = ask("Which color?");
    wait_for("the ask is not in the place of the message box", &|| {
        has_keyboard("ask-answer") && !shows("reader-composer")
    });
    capture("ask-open.png");

    // Collapsed, its title stays above the message box.
    tap(ESCAPE);
    wait_for("no message box under the title", &|| {
        has_keyboard("reader-composer") && shows("ask-panel") && !shows("ask-answer")
    });
    thread::sleep(Duration::from_millis(300));
    let title_end = side("ask-panel", "y") + side("ask-panel", "height");
    assert!(title_end <= side("reader-composer", "y"));
    assert!(!shows("ask-suggested-1"));
    capture("ask-collapsed.png");

    // It opens over what the user has begun when they say so, and that waits.
    type_yes("reader-composer");
    click_node("ask-fold");
    wait_for("the ask did not open", &|| {
        has_keyboard("ask-answer") && !shows("reader-composer")
    });
    click_node("ask-fold");
    wait_for("the message is gone", &|| {
        has_keyboard("reader-composer") && node("reader-composer").unwrap()["label"] == "yes"
    });

    // An ask that comes while the user writes does not take the box away.
    app.request(
        "session.close_asks",
        json!({"sessionId":asker,"askIds":[first]}),
    );
    wait_for("the panel stayed", &|| !shows("ask-panel"));
    let second = ask("Which size?");
    wait_for("no title of the ask", &|| shows("ask-panel"));
    thread::sleep(Duration::from_millis(300));
    assert!(has_keyboard("reader-composer") && !shows("ask-answer"));

    // Its row opens it. After the answer, the message is there again.
    click_node(&format!("ask-row-{asker}/{second}"));
    wait_for("its row did not open the ask", &|| {
        has_keyboard("ask-answer") && !shows("reader-composer")
    });
    type_yes("ask-answer");
    tap(ENTER);
    app.wait_text(&asker, "GOT[yes]");
    wait_for("the message did not come back", &|| {
        has_keyboard("reader-composer")
            && !shows("ask-panel")
            && node("reader-composer").unwrap()["label"] == "yes"
    });

    // The terminal has an input of its own, so there the ask goes under it.
    app.activate_action("toggle-reader");
    wait_for("the reader stayed", &|| !shows("reader-composer"));
    let third = ask("Which shape?");
    wait_for("no ask under the terminal", &|| shows("ask-answer"));
    thread::sleep(Duration::from_millis(300));
    assert!(
        !has_keyboard("ask-answer"),
        "the terminal lost the keyboard"
    );
    capture("ask-terminal.png");
    app.activate_action("toggle-reader");
    wait_for("the ask took the place of the message", &|| {
        has_keyboard("reader-composer") && shows("ask-panel") && !shows("ask-answer")
    });

    // Its top edge drags the height, up to where the conversation needs its room.
    let long = "A line of the context.\n\n".repeat(60);
    app.request(
        "session.ask_user",
        json!({"sessionId":asker,"askId":third,"about":long}),
    );
    click_node("ask-fold");
    wait_for("the ask did not open", &|| shows("ask-handle"));
    thread::sleep(Duration::from_millis(300));
    let drag = |up: f64| {
        let x = side("ask-handle", "x") + side("ask-handle", "width") / 2.0;
        let y = side("ask-handle", "y") + side("ask-handle", "height") / 2.0;
        for motion in [(-10000.0, -10000.0), (x, y)] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
        }
        thread::sleep(Duration::from_millis(100));
        call("NotifyPointerButton", Some((272_i32, true).to_variant()));
        for _ in 0..10 {
            let step = (0.0_f64, -up / 10.0);
            call("NotifyPointerMotionRelative", Some(step.to_variant()));
            thread::sleep(Duration::from_millis(30));
        }
        thread::sleep(Duration::from_millis(200));
        call("NotifyPointerButton", Some((272_i32, false).to_variant()));
        thread::sleep(Duration::from_millis(200));
        side("ask-context", "height")
    };
    let is_near = |height: f64, expected: f64| (height - expected).abs() <= 3.0;
    assert_eq!(side("ask-context", "height"), 320.0);
    let end = side("ask-panel", "y") + side("ask-panel", "height");
    let higher = drag(100.0);
    assert!(is_near(higher, 420.0), "{higher}");
    capture("ask-higher.png");
    let lower = drag(-200.0);
    assert!(is_near(lower, 220.0), "{lower}");
    assert_eq!(
        side("ask-panel", "y") + side("ask-panel", "height"),
        end,
        "the lower edge moved"
    );
    let highest = drag(700.0);
    assert!(
        highest > 420.0 && side("ask-panel", "y") > 120.0,
        "{highest}"
    );
    capture("ask-highest.png");
    let kept = drag(-200.0);
    call("Stop", None);
    app.stop();
    app.start();
    app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"ready"}),
    );
    app.request("session.select", json!({"sessionId":asker}));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        let height = find_node(&root, "ask-context").unwrap()["bounds"]["height"].clone();
        if height == kept {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{height} after a restart, not {kept}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn a_review_is_decided_comment_by_comment_and_posted_from_its_ask() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    // Keeps what is posted. The pull request has a commit that nobody reviewed.
    std::fs::write(
        app.directory.path().join("fake-az"),
        r#"#!/bin/sh
case "$*" in
  *"--http-method POST"*) while [ "$#" -gt 0 ]; do [ "$1" = "--in-file" ] && { cat "$2"; echo; } >> "$0.posted"; shift; done; echo '{"id":77}' ;;
  "devops invoke"*) echo '{"value":[]}' ;;
  "repos pr show"*) echo '{"pullRequestId":42,"status":"active","lastMergeSourceCommit":{"commitId":"0123456789abcdef"}}' ;;
  "account show"*) echo 'me@example.com' ;;
  *) echo '[]' ;;
esac
"#,
    )
    .unwrap();
    app.stop();
    let store = Store::open(&app.paths.database()).unwrap();
    for preference in ["sidebarQueueView", "readerView"] {
        store.set_preference(preference, &json!(true)).unwrap();
    }
    drop(store);
    app.start();
    let checkout = app.directory.path().join("pr-42");
    std::fs::create_dir(&checkout).unwrap();
    let git = |arguments: &[&str]| {
        let status = Command::new("git")
            .args(["-c", "user.name=A", "-c", "user.email=a@example.com"])
            .args(arguments)
            .current_dir(&checkout)
            .status();
        assert!(status.unwrap().success());
    };
    git(&["init", "-q"]);
    let origin = "https://dev.azure.com/org/project/_git/repo";
    git(&["remote", "add", "origin", origin]);
    let code = (1..=20)
        .map(|n| format!("total_{n} = price * {n}\n"))
        .collect::<String>();
    std::fs::write(checkout.join("app.py"), code).unwrap();
    git(&["add", "app.py"]);
    git(&["commit", "-q", "-m", "Add prices"]);
    let reviewer = app.request(
        "session.create",
        json!({"kind":"claude","cwd":checkout,"projectRoot":checkout,"name":"review: PR #42"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let write = |second: &str| {
        let review = json!({"comments":[
            {"id":1,"kind":"suggestion","file":"app.py","line":12,
             "comment":"Suggestion: use `Decimal` here.\n\nA float loses cents in a long sum.",
             "reason":"I summed a year of prices: **3 cents** off."},
            {"id":2,"kind":"nit","file":"app.py","line":3,"comment":second,"reason":"Taste."},
            {"id":3,"kind":"question","comment":"Question: is there a ticket for this?"},
            {"id":4,"kind":"blocking","file":"app.py","line":18,
             "comment":"This one fails when `price` is empty.","reason":"I ran it."}
        ]});
        std::fs::write(checkout.join("REVIEW.json"), review.to_string()).unwrap();
    };
    let turn = || {
        for state in ["busy", "ready"] {
            app.request(
                "session.set_state",
                json!({"sessionId":reviewer,"state":state}),
            );
        }
    };
    let posted = || {
        let posted = app.directory.path().join("fake-az.posted");
        let posted = std::fs::read_to_string(posted).unwrap_or_default();
        let comments = posted.lines().map(|line| {
            let body = serde_json::from_str::<Value>(line).unwrap();
            body["comments"][0]["content"].as_str().unwrap().to_owned()
        });
        comments.collect::<Vec<_>>()
    };

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let invoke = |path: &str, interface: &str, method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            path,
            interface,
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap()
    };
    let remote = invoke(
        "/org/gnome/Mutter/RemoteDesktop",
        destination,
        "CreateSession",
        None,
    );
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        let interface = "org.gnome.Mutter.RemoteDesktop.Session";
        invoke(&remote_path, interface, method, parameters);
    };
    call("Start", None);
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    let node = |id: &str| {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        find_node(&root, id).cloned()
    };
    let shows = |id: &str| node(id).is_some_and(|node| node["isVisible"] == true);
    let label = |id: &str| {
        let node = node(id).filter(|node| node["isVisible"] == true);
        node.map_or_else(String::new, |node| {
            node["label"].as_str().unwrap_or_default().to_owned()
        })
    };
    let wait_for = |what: &str, is_right: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !is_right() {
            assert!(
                Instant::now() < deadline,
                "{what}: {} | {}",
                label("ask-panel"),
                label("ask-review")
            );
            thread::sleep(Duration::from_millis(100));
        }
    };
    let click = |id: &str| {
        let bounds = node(id).unwrap()["bounds"].clone();
        let middle = |start: &str, size: &str| {
            bounds[start].as_f64().unwrap() + bounds[size].as_f64().unwrap() / 2.0
        };
        let target = (middle("x", "width"), middle("y", "height"));
        for motion in [(-10000.0, -10000.0), target] {
            call("NotifyPointerMotionRelative", Some(motion.to_variant()));
        }
        thread::sleep(Duration::from_millis(100));
        for down in [true, false] {
            call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        }
    };
    // The button that says this, once a click on it counts.
    let press = |text: &str| {
        let find = || {
            (1..=3)
                .map(|n| format!("ask-suggested-{n}"))
                .find(|id| label(id) == text)
        };
        wait_for(&format!("no button {text}"), &|| find().is_some());
        thread::sleep(Duration::from_millis(600));
        click(&find().unwrap());
    };
    let capture = |name: &str| {
        if let Ok(target) = std::env::var("AGTK_TEST_CAPTURE_DIR") {
            thread::sleep(Duration::from_millis(400));
            let capture = app.request("ui.capture", json!({}));
            let target = std::path::Path::new(&target).join(name);
            std::fs::copy(capture["path"].as_str().unwrap(), target).unwrap();
        }
    };

    // The comments are one ask, with what is wrong first.
    write("Nit: a loop is shorter.");
    turn();
    app.request("session.select", json!({"sessionId":reviewer}));
    wait_for("no ask for the review", &|| {
        label("ask-panel").starts_with("PR #42: 4 review comments to decide")
    });
    wait_for("no first comment", &|| {
        label("ask-review")
            == "1 of 4 | Blocking | app.py:18 | Open | This one fails when `price` is empty."
    });
    capture("review-comment.png");
    // The first click in a headless session only activates the window, and its
    // first key gets lost, so that is a Shift.
    click("ask-answer");
    tap(42);
    wait_for("the answer box did not get the keyboard", &|| {
        node("ask-answer").unwrap()["isSelected"] == true
    });
    thread::sleep(Duration::from_millis(500));

    // Each decision goes on to the next comment. What the user typed stays with
    // the comment it is about.
    for code in [21, 18, 31] {
        tap(code);
    }
    wait_for("the keys did not go in the answer box", &|| {
        label("ask-answer") == "yes"
    });
    press("Approve");
    wait_for("not on to the next", &|| {
        label("ask-review").starts_with("2 of 4 | Question")
            && label("ask-panel").starts_with("PR #42: 3 of 4 review comments to decide")
            && label("ask-answer").is_empty()
    });
    click("review-earlier");
    wait_for("the remark is gone", &|| label("ask-answer") == "yes");
    click("review-later");
    press("Reject");
    wait_for("not on to the third", &|| {
        label("ask-review").starts_with("3 of 4 | Suggestion | app.py:12 | Open")
    });
    press("Edit…");
    wait_for("no box to edit in", &|| {
        node("review-edit").is_some_and(|edit| edit["isSelected"] == true)
    });
    for code in [21, 18, 31] {
        tap(code);
    }
    wait_for("the keys did not go in the box", &|| {
        label("review-edit").starts_with("yesSuggestion: use")
    });
    capture("review-edit.png");
    press("Save and Approve");
    wait_for("not on to the last", &|| {
        label("ask-review").starts_with("4 of 4 | Nit | app.py:3 | Open")
    });

    // What the user says about one goes to the agent, and the ask stays. The
    // agent's new text has to be decided again, and the rest stays decided.
    wait_for("the answer box did not get the keyboard back", &|| {
        node("ask-answer").unwrap()["isSelected"] == true
    });
    for code in [21, 18, 31, 28] {
        tap(code);
    }
    app.wait_text(&reviewer, "Review comment 2 in REVIEW.json");
    app.wait_text(&reviewer, "GOT[yes]");
    write("Nit: drop these lines.");
    turn();
    wait_for("the new text does not show", &|| {
        label("ask-review").ends_with("| Open | Nit: drop these lines.")
            && label("ask-panel").starts_with("PR #42: 1 of 4 review comments to decide")
    });
    click("review-earlier");
    wait_for("the edited one is gone", &|| {
        label("ask-review").contains("app.py:12 | Approved | yesSuggestion: use")
    });
    click("review-later");
    press("Approve");
    wait_for("no page to post them", &|| label("ask-review") == "Post 3");
    capture("review-post.png");
    assert!(posted().is_empty());

    // The pull request has a newer commit, and that is for the user to know.
    press("Post 3 Comments");
    wait_for("no warning", &|| {
        label("ask-review").contains("commits that came after this review")
    });
    capture("review-warning.png");
    assert!(posted().is_empty());
    press("Post Anyway");
    wait_for("the ask stayed", &|| !shows("ask-panel"));
    let sent = posted();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0], "This one fails when `price` is empty.");
    assert!(sent[1].starts_with("yesSuggestion: use `Decimal` here.\n\nA float"));
    assert_eq!(sent[2], "Nit: drop these lines.");

    // The same file is no news, and one that agtk cannot read goes back.
    turn();
    std::fs::write(checkout.join("REVIEW.json"), "{\"comments\":[{\"id\":5}]}").unwrap();
    turn();
    // Once its agent has rested for a few seconds.
    wait_for("the agent does not hear that its file is wrong", &|| {
        let text = app.request(
            "session.get_text",
            json!({"sessionId":reviewer,"lines":200}),
        );
        let text = text["text"].as_str().unwrap();
        text.contains("agtk cannot show your review comments") && text.contains("missing field")
    });
    assert!(!shows("ask-panel"));
    call("Stop", None);
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn an_answer_given_at_an_ask_closes_that_one_also_when_its_agent_was_parked() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let mut app = App::maximized();
    // Shows an input box, as Claude Code does, and echoes what it is sent.
    std::fs::write(
        app.directory.path().join("fake-agent"),
        "#!/bin/sh\nprintf '\\342\\235\\257 \\n'\nwhile IFS= read -r line; do printf 'GOT[%s]\\n\\342\\235\\257 \\n' \"$line\"; done\n",
    )
    .unwrap();
    app.stop();
    Store::open(&app.paths.database())
        .unwrap()
        .set_preference("sidebarQueueView", &json!(true))
        .unwrap();
    app.start();
    let project = app.directory.path().join("asking-project");
    std::fs::create_dir(&project).unwrap();
    let asker = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"asker"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ask = |title: &str| {
        app.request(
            "session.ask_user",
            json!({"sessionId":asker,"title":title,"about":"Why it matters."}),
        )["askId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"busy","conversationId":"asking-1"}),
    );
    let first = ask("May the PRs open?");
    let second = ask("Did the message go out?");
    app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"ready"}),
    );

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let remote_path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &remote_path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    let click = |x: f64, y: f64| {
        call(
            "NotifyPointerMotionRelative",
            Some((-10000.0_f64, -10000.0_f64).to_variant()),
        );
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
        thread::sleep(Duration::from_millis(100));
        for down in [true, false] {
            call("NotifyPointerButton", Some((272_i32, down).to_variant()));
        }
    };
    let node = |id: &str| {
        let root = app.request("ui.inspect", json!({}))["root"].clone();
        find_node(&root, id).cloned()
    };
    let wait_for = |what: &str, is_right: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !is_right() {
            assert!(
                Instant::now() < deadline,
                "{what}: {}",
                app.request("app.get_state", json!({}))
            );
            thread::sleep(Duration::from_millis(100));
        }
    };
    let click_node = |id: &str| {
        let bounds = node(id).unwrap()["bounds"].clone();
        let middle = |start: &str, size: &str| {
            bounds[start].as_f64().unwrap() + bounds[size].as_f64().unwrap() / 2.0
        };
        click(middle("x", "width"), middle("y", "height"));
    };
    let asker_now = || {
        let state = app.request("app.get_state", json!({}));
        let sessions = state["sessions"].as_array().unwrap().clone();
        let mut named = sessions.into_iter();
        named.find(|session| session["name"] == "asker")
    };
    let titles = || {
        let asks = asker_now().unwrap()["asks"].as_array().unwrap().clone();
        let titles = asks.iter().map(|ask| ask["title"].as_str().unwrap());
        titles.map(str::to_owned).collect::<Vec<_>>()
    };
    const Y: u32 = 21;
    const E: u32 = 18;
    const S: u32 = 31;
    const ENTER: u32 = 28;
    let type_yes = || {
        for code in [Y, E, S] {
            tap(code);
        }
        wait_for("the box did not take the keys", &|| {
            node("ask-answer").unwrap()["label"] == "yes"
        });
    };

    let row = |ask: &str| format!("ask-row-{asker}/{ask}");
    wait_for("no rows for the asks", &|| {
        node(&row(&second)).is_some_and(|row| row["isVisible"] == true)
    });
    // The first click in a headless session only activates the window, and its
    // first key gets lost, so that is a Shift.
    click(700.0, 600.0);
    tap(42);
    thread::sleep(Duration::from_millis(300));

    // Its row leads to the box, so that one can type right away.
    click_node(&row(&second));
    wait_for("the box of the ask did not get the keyboard", &|| {
        let panel = node("ask-panel").unwrap()["label"].clone();
        panel
            .as_str()
            .is_some_and(|label| label.starts_with("Did the message go out?"))
            && node("ask-answer").unwrap()["isSelected"] == true
    });
    type_yes();
    // What is typed stays with its ask.
    click_node(&row(&first));
    wait_for("the other ask has its own box", &|| {
        node("ask-answer").unwrap()["label"] == ""
    });
    click_node(&row(&second));
    wait_for("the draft is gone", &|| {
        node("ask-answer").unwrap()["label"] == "yes"
    });
    tap(ENTER);

    // The agent gets the question along, and only that ask closes.
    let heard = app.wait_text(&asker, "GOT[yes]");
    assert!(heard.contains("GOT[> Did the message go out?]"), "{heard}");
    assert_eq!(titles(), ["May the PRs open?"]);
    let note = app.request(
        "session.set_state",
        json!({
            "sessionId":asker,"state":"busy","takesNote":true,
            "prompt":"> Did the message go out?\n\nyes"
        }),
    )["note"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        note.contains(&format!("answer to your ask {second}")) && note.contains(&first),
        "{note}"
    );

    // A parked agent starts again to hear the answer.
    app.request(
        "session.set_state",
        json!({"sessionId":asker,"state":"ready"}),
    );
    app.request("session.park", json!({"sessionId":asker}));
    wait_for("the agent did not stop", &|| {
        asker_now().unwrap()["state"] == "exited"
    });
    wait_for("no box for the parked ask", &|| {
        node("ask-answer").unwrap()["isVisible"] == true
    });
    click_node("ask-answer");
    type_yes();
    tap(ENTER);
    // Its row is gone for a moment.
    wait_for("the agent did not start again", &|| {
        asker_now().is_some_and(|session| session["id"] != asker.as_str())
    });
    let again = asker_now().unwrap()["id"].as_str().unwrap().to_owned();
    wait_for("the answer did not arrive", &|| titles().is_empty());
    let heard = app.wait_text(&again, "GOT[yes]");
    assert!(heard.contains("GOT[> May the PRs open?]"), "{heard}");

    // A click gives an answer the agent suggests, with what is typed as a remark.
    let suggest = |title: &str, answers: Value| {
        let ask = app.request(
            "session.ask_user",
            json!({
                "sessionId":again,"title":title,"about":"Why it matters.",
                "suggestedAnswers":answers
            }),
        );
        ask["askId"].as_str().unwrap().to_owned()
    };
    app.request(
        "session.set_state",
        json!({"sessionId":again,"state":"busy","conversationId":"asking-1"}),
    );
    suggest(
        "Which color?",
        json!([{"text":"Red","result":"It stands out.","isAdvised":true},{"text":"Blue"}]),
    );
    suggest("Which size?", json!([{"text":"Small"},{"text":"Large"}]));
    app.request(
        "session.set_state",
        json!({"sessionId":again,"state":"ready"}),
    );
    wait_for("no suggested answers", &|| {
        node("ask-suggested-1").is_some_and(|button| button["label"] == "Red")
            && node("ask-suggested-2").unwrap()["isVisible"] == true
    });
    click_node("ask-answer");
    type_yes();
    // A click on an ask that has only just appeared does not count.
    thread::sleep(Duration::from_millis(700));
    // The next ask has its buttons in the same place, but nobody has read it.
    let bounds = node("ask-suggested-1").unwrap()["bounds"].clone();
    click_node("ask-suggested-1");
    for down in [true, false] {
        call("NotifyPointerButton", Some((272_i32, down).to_variant()));
    }
    wait_for("the next ask does not show its answers", &|| {
        node("ask-suggested-1").is_some_and(|button| button["label"] == "Small")
    });
    assert_eq!(node("ask-suggested-1").unwrap()["bounds"]["x"], bounds["x"]);
    thread::sleep(Duration::from_millis(700));
    assert_eq!(titles(), ["Which size?"]);
    let heard = app.wait_text(&again, "GOT[Red]");
    let heard = &heard[heard.find("GOT[> Which color?]").expect("no question")..];
    assert!(heard.contains("GOT[yes]"), "{heard}");

    // With Ctrl it goes into the box, to change it first.
    const CTRL: u32 = 29;
    call("NotifyKeyboardKeycode", Some((CTRL, true).to_variant()));
    click_node("ask-suggested-2");
    wait_for("the answer is not in the box", &|| {
        node("ask-answer").unwrap()["label"] == "Large"
    });
    call("NotifyKeyboardKeycode", Some((CTRL, false).to_variant()));
    assert_eq!(titles(), ["Which size?"]);

    // After an answer the view goes on to the next ask, also in another session.
    let other = app.request(
        "session.create",
        json!({"kind":"claude","cwd":project,"projectRoot":project,"name":"other"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let ask_in = |id: &str, conversation: &str, title: &str| {
        let set_state = |state: &str| {
            app.request(
                "session.set_state",
                json!({"sessionId":id,"state":state,"conversationId":conversation}),
            );
        };
        set_state("busy");
        app.request(
            "session.ask_user",
            json!({"sessionId":id,"title":title,"about":"Why it matters."}),
        );
        set_state("ready");
    };
    let selected = || app.request("app.get_state", json!({}))["selectedSessionId"].clone();
    let asks_here = |id: &str, title: &str| {
        let panel = node("ask-panel").unwrap();
        selected() == id
            && panel["isVisible"] == true
            && panel["label"].as_str().unwrap().starts_with(title)
            && node("ask-answer").unwrap()["isSelected"] == true
    };
    ask_in(&other, "asking-2", "Which shape?");
    app.request(
        "session.set_state",
        json!({"sessionId":again,"state":"ready"}),
    );
    app.request("session.select", json!({"sessionId":again}));
    wait_for("the draft is gone", &|| {
        node("ask-answer").unwrap()["label"] == "Large"
    });
    click_node("ask-answer");
    tap(ENTER);
    wait_for("the view did not go on to the other session", &|| {
        asks_here(&other, "Which shape?")
    });
    app.wait_text(&again, "GOT[Large]");

    // An agent that starts again for its answer does not take the user back.
    ask_in(&again, "asking-1", "Which day?");
    app.request("session.park", json!({"sessionId":other}));
    let named_other = || {
        let state = app.request("app.get_state", json!({}));
        let sessions = state["sessions"].as_array().unwrap().clone();
        let mut named = sessions.into_iter();
        named.find(|session| session["name"] == "other")
    };
    wait_for("the agent did not stop", &|| {
        named_other().unwrap()["state"] == "exited"
    });
    wait_for("no box for the parked ask", &|| {
        node("ask-answer").unwrap()["isVisible"] == true
    });
    click_node("ask-answer");
    type_yes();
    tap(ENTER);
    wait_for("the view did not go back for the last ask", &|| {
        asks_here(&again, "Which day?")
    });
    wait_for("the agent did not start again", &|| {
        named_other().is_some_and(|session| session["id"] != other.as_str())
    });
    let restarted = named_other().unwrap()["id"].as_str().unwrap().to_owned();
    // It gets the answer once it has rested for a moment.
    wait_for("the answer did not arrive", &|| {
        named_other().unwrap()["asks"]
            .as_array()
            .unwrap()
            .is_empty()
    });
    app.wait_text(&restarted, "GOT[yes]");
    assert!(asks_here(&again, "Which day?"), "{}", selected());

    // After the last one it stays.
    type_yes();
    tap(ENTER);
    wait_for("the last ask stayed", &|| titles().is_empty());
    thread::sleep(Duration::from_millis(500));
    assert_eq!(selected(), again.as_str());
    call("Stop", None);
}

#[test]
#[ignore = "requires AGTK_TEST_DISPLAY private Wayland compositor"]
fn an_agent_that_stops_without_a_report_is_asked_once() {
    let app = App::new();
    // As the installer leaves it.
    std::fs::create_dir_all(app.directory.path().join("claude")).unwrap();
    std::fs::write(
        app.directory.path().join("claude/.claude.json"),
        r#"{"mcpServers":{"agtk":{"command":"agtk-mcp"}}}"#,
    )
    .unwrap();
    let id_of = |session: Value| session["id"].as_str().unwrap().to_owned();
    let agent = id_of(app.request("session.create", json!({"kind":"claude","name":"agent"})));
    let shown = id_of(app.request("session.create", json!({"kind":"shell","name":"shown"})));
    app.request("session.select", json!({"sessionId":shown}));
    let stops = |takes_note: bool| {
        app.request(
            "session.set_state",
            json!({
                "sessionId":agent,"state":"ready","lastMessage":"It is done.","takesNote":takes_note
            }),
        )
    };
    let works = || {
        app.request(
            "session.set_state",
            json!({"sessionId":agent,"state":"busy","prompt":"Go"}),
        );
    };
    let state = || {
        app.request("app.get_state", json!({}))["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|session| session["id"] == agent.as_str())
            .unwrap()["state"]
            .clone()
    };
    works();
    let note = stops(true)["note"].as_str().unwrap().to_owned();
    assert!(note.contains("ask_user"), "{note}");
    // The turn goes on, so the session has not stopped.
    assert_eq!(state(), "busy");
    // The hook of the second stop takes no note, whatever the agent did.
    assert_eq!(stops(false)["note"], Value::Null);
    assert_eq!(state(), "ready");

    works();
    app.request(
        "session.report_turn_end",
        json!({"sessionId":agent,"outcome":"read"}),
    );
    assert_eq!(stops(true)["note"], Value::Null);
    assert_eq!(state(), "ready");
}

#[test]
#[ignore = "requires a private Mutter display and AGTK_TEST_BUS session bus"]
fn a_session_is_parked_until_a_day_chosen_from_its_menu() {
    use glib::variant::ToVariant;

    assert_eq!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(),
        std::env::var("AGTK_TEST_BUS").unwrap()
    );
    let app = App::maximized();
    let id = app.request(
        "session.create",
        json!({"kind":"claude","cwd":app.directory.path(),"name":"later"}),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned();
    app.request(
        "session.set_state",
        json!({
            "sessionId":id,"state":"idle",
            "conversationId":"3f0c2f0e-0000-4000-8000-000000000001"
        }),
    );
    app.request("session.select", json!({"sessionId":id}));

    let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).unwrap();
    let destination = "org.gnome.Mutter.RemoteDesktop";
    let remote = bus
        .call_sync(
            Some(destination),
            "/org/gnome/Mutter/RemoteDesktop",
            destination,
            "CreateSession",
            None,
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    let path = remote.child_value(0).str().unwrap().to_owned();
    let call = |method: &str, parameters: Option<glib::Variant>| {
        bus.call_sync(
            Some(destination),
            &path,
            "org.gnome.Mutter.RemoteDesktop.Session",
            method,
            parameters.as_ref(),
            None,
            gio::DBusCallFlags::NONE,
            5000,
            None::<&gio::Cancellable>,
        )
        .unwrap();
    };
    call("Start", None);
    let pause = |millis: u64| thread::sleep(Duration::from_millis(millis));
    let tap = |code: u32| {
        for down in [true, false] {
            call("NotifyKeyboardKeycode", Some((code, down).to_variant()));
        }
    };
    // A click makes the window active, and the first key is lost.
    for (x, y) in [(-10_000.0, -10_000.0), (600.0, 300.0)] {
        call("NotifyPointerMotionRelative", Some((x, y).to_variant()));
    }
    for down in [true, false] {
        call("NotifyPointerButton", Some((272_i32, down).to_variant()));
    }
    tap(42);
    pause(300);

    app.activate_target_action("session-park-until", &id);
    pause(600);
    // Enter on the first button: Tomorrow.
    tap(28);
    let deadline = Instant::now() + Duration::from_secs(5);
    let session = loop {
        let state = app.request("app.get_state", json!({}));
        let session = state["sessions"][0].clone();
        if session["parkedAt"].is_u64() {
            break session;
        }
        assert!(Instant::now() < deadline, "{session}");
        pause(50);
    };
    let until = session["parkedUntil"].as_u64().unwrap() / 1_000;
    let tomorrow = glib::DateTime::now_local().unwrap().add_days(1).unwrap();
    let day = glib::DateTime::from_unix_local(until as i64).unwrap();
    assert_eq!(
        day.format("%F %T").unwrap(),
        tomorrow.format("%F 00:00:00").unwrap()
    );

    app.activate_target_action("session-keep-parked", &id);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let state = app.request("app.get_state", json!({}));
        if state["sessions"][0]["parkedUntil"].is_null() {
            assert!(state["sessions"][0]["parkedAt"].is_u64());
            break;
        }
        assert!(Instant::now() < deadline, "{state}");
        pause(50);
    }
    call("Stop", None);
}
