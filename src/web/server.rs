//! Answers the phone's requests. `tailscale serve` connects to the socket as
//! root and nobody else can, so its header about who asks can be trusted.

use std::collections::VecDeque;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};
use tiny_http::{Header, Method, Request, Response, Server};

use super::owner::Owner;
use super::{Refusal, WebCommand, WebReply, WebRequest, WebSession, render};
use crate::control::bind_private_socket;
use crate::reader::transcript::Transcript;
use crate::reader::{find_claude_transcript, read_from};

const WORKERS: usize = 4;
const MAX_BODY_BYTES: u64 = 256 * 1024;
/// The window can be busy for a moment, but not longer than this.
const WINDOW_TIMEOUT: Duration = Duration::from_secs(10);
const SHUTDOWN_CHECK: Duration = Duration::from_millis(100);
/// How many blocks a conversation opens with.
const INITIAL_BLOCKS: usize = 40;
/// Conversations kept in memory, as reading a long one again takes a while.
const MAX_CONVERSATIONS: usize = 3;

const LOGIN_HEADER: &str = "Tailscale-User-Login";
/// The page sends this with everything that changes something. Another site
/// cannot: for a header of its own the browser asks agtk first, which says no.
const PAGE_HEADER: &str = "X-Agtk";

const INDEX: &str = include_str!("page/index.html");
const SCRIPT: &str = include_str!("page/app.js");
const STYLE: &str = include_str!("page/style.css");
const MANIFEST: &str = include_str!("page/manifest.webmanifest");
const ICON: &[u8] = include_bytes!("../../galaxy.png");

/// The page runs its own script and nothing else, whatever an agent wrote.
const CONTENT_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self'; connect-src 'self'; manifest-src 'self'; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'";

/// Serves the page until it is dropped.
pub struct WebServer {
    server: Arc<Server>,
    shutdown: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl WebServer {
    /// Listens on `socket_path`. The window answers what comes out of the receiver.
    /// `owner_login` gives the login name of the only one who may use the page.
    pub fn start(
        socket_path: &Path,
        claude_config_dir: PathBuf,
        owner_login: fn() -> Option<String>,
    ) -> io::Result<(Self, UnboundedReceiver<WebRequest>)> {
        let listener = bind_private_socket(socket_path)?;
        let server = Arc::new(Server::from_listener(listener, None).map_err(io::Error::other)?);
        let shutdown = Arc::new(AtomicBool::new(false));
        let (window, requests) = unbounded();
        let site = Arc::new(Site {
            owner: Owner::new(owner_login),
            window,
            shutdown: shutdown.clone(),
            conversations: Conversations::new(claude_config_dir),
            page: page_version(),
        });
        let workers = (0..WORKERS)
            .map(|_| {
                let (server, site) = (server.clone(), site.clone());
                thread::Builder::new()
                    .name("agtk-web".to_owned())
                    .spawn(move || {
                        while !site.shutdown.load(Ordering::Acquire) {
                            // An error is what `unblock` wakes the worker with.
                            if let Ok(request) = server.recv() {
                                site.answer(request);
                            }
                        }
                    })
            })
            .collect::<io::Result<_>>()?;
        let server = Self {
            server,
            shutdown,
            workers,
        };
        Ok((server, requests))
    }
}

impl Drop for WebServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        for _ in &self.workers {
            self.server.unblock();
        }
        // The server takes its socket file away with it, which has to be before
        // another one can make it again.
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Changes with the page, so that one that is open on the phone loads again.
fn page_version() -> String {
    let mut hasher = DefaultHasher::new();
    (INDEX, SCRIPT, STYLE).hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Reply {
    fn page(content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.into(),
        }
    }

    fn json(value: &Value) -> Self {
        Self::page("application/json", value.to_string())
    }

    fn failure(status: u16, message: &str) -> Self {
        Self {
            status,
            ..Self::json(&json!({ "error": message }))
        }
    }

    fn refusal(refusal: Refusal) -> Self {
        match refusal {
            Refusal::Gone => Self::failure(404, "This session is gone"),
            Refusal::Because(reason) => Self::failure(409, &reason),
            Refusal::Busy => Self::failure(503, "agtk does not answer"),
        }
    }
}

struct Site {
    owner: Owner,
    window: UnboundedSender<WebRequest>,
    shutdown: Arc<AtomicBool>,
    conversations: Conversations,
    page: String,
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    let mut headers = request
        .headers()
        .iter()
        .filter(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name));
    let value = headers.next()?.value.as_str();
    // Twice the same header is no answer to who asks.
    headers.next().is_none().then_some(value)
}

impl Site {
    fn answer(&self, mut request: Request) {
        let reply = self.reply(&mut request);
        let headers = [
            ("Content-Type", reply.content_type),
            ("Content-Security-Policy", CONTENT_POLICY),
            ("X-Content-Type-Options", "nosniff"),
            ("Referrer-Policy", "no-referrer"),
            ("Cache-Control", "no-store"),
        ];
        let mut response = Response::from_data(reply.body).with_status_code(reply.status);
        for (name, value) in headers {
            if let Ok(header) = Header::from_bytes(name, value) {
                response.add_header(header);
            }
        }
        // The phone can be out of reach by now.
        let _ = request.respond(response);
    }

    fn reply(&self, request: &mut Request) -> Reply {
        if !header(request, LOGIN_HEADER).is_some_and(|login| self.owner.is(login)) {
            return Reply::failure(403, "Only the owner of this computer can use agtk");
        }
        let url = request.url().to_owned();
        let (path, query) = url.split_once('?').unwrap_or((&url, ""));
        let parts = path
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        match request.method() {
            Method::Get => self.get(&parts, query),
            Method::Post => {
                let is_from_page = header(request, PAGE_HEADER).is_some()
                    && header(request, "Sec-Fetch-Site").is_none_or(|site| site == "same-origin");
                if !is_from_page {
                    return Reply::failure(403, "This did not come from agtk's page");
                }
                let mut body = Vec::new();
                let read = request
                    .as_reader()
                    .take(MAX_BODY_BYTES + 1)
                    .read_to_end(&mut body);
                if read.is_err() {
                    return Reply::failure(400, "The request broke off");
                }
                if body.len() as u64 > MAX_BODY_BYTES {
                    return Reply::failure(413, "This message is too long");
                }
                let body = serde_json::from_slice(&body).unwrap_or_default();
                self.post(&parts, &body)
            }
            _ => Reply::failure(405, "agtk does not know this request"),
        }
    }

    fn get(&self, parts: &[&str], query: &str) -> Reply {
        match parts {
            [] => Reply::page("text/html; charset=utf-8", INDEX),
            ["app.js"] => Reply::page("text/javascript; charset=utf-8", SCRIPT),
            ["style.css"] => Reply::page("text/css; charset=utf-8", STYLE),
            ["manifest.webmanifest"] => Reply::page("application/manifest+json", MANIFEST),
            ["icon.png"] => Reply::page("image/png", ICON),
            ["api", "queue"] => self.send(WebCommand::Queue),
            ["api", "sessions", id] => match self.ask_window(WebCommand::Session((*id).into())) {
                Ok(WebReply::Session(session)) => self.session(*session, query),
                Ok(_) => Reply::refusal(Refusal::Busy),
                Err(refusal) => Reply::refusal(refusal),
            },
            _ => Reply::failure(404, "There is no such page"),
        }
    }

    fn post(&self, parts: &[&str], body: &Value) -> Reply {
        let text = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
        match parts {
            ["api", "sessions", id, "read"] => self.send(WebCommand::MarkRead((*id).into())),
            ["api", "sessions", id, "message"] => self.send(WebCommand::Message {
                session: (*id).into(),
                text: text("text"),
                key: text("key"),
            }),
            ["api", "sessions", id, "asks", ask, "answer"] => self.send(WebCommand::Answer {
                session: (*id).into(),
                ask: (*ask).into(),
                picked: body["picked"].as_str().map(str::to_owned),
                text: text("text"),
            }),
            _ => Reply::failure(404, "agtk does not know this request"),
        }
    }

    /// Passes a command on whose answer needs nothing more.
    fn send(&self, command: WebCommand) -> Reply {
        let value = match self.ask_window(command) {
            Ok(WebReply::Queue(queue)) => serde_json::to_value(queue).map(|mut queue| {
                queue["page"] = json!(self.page);
                queue
            }),
            Ok(WebReply::Answered(answered)) => serde_json::to_value(answered),
            Ok(WebReply::Done) => Ok(json!({})),
            Ok(WebReply::Session(_)) => return Reply::refusal(Refusal::Busy),
            Err(refusal) => return Reply::refusal(refusal),
        };
        value.map_or_else(
            |error| Reply::failure(500, &error.to_string()),
            |value| Reply::json(&value),
        )
    }

    fn ask_window(&self, command: WebCommand) -> Result<WebReply, Refusal> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.window
            .unbounded_send(WebRequest { command, reply })
            .map_err(|_| Refusal::Busy)?;
        let deadline = Instant::now() + WINDOW_TIMEOUT;
        loop {
            match answer.recv_timeout(SHUTDOWN_CHECK) {
                Ok(reply) => return reply,
                // The window that waits for this server to end answers nobody.
                Err(RecvTimeoutError::Timeout)
                    if !self.shutdown.load(Ordering::Acquire) && Instant::now() < deadline => {}
                Err(_) => return Err(Refusal::Busy),
            }
        }
    }

    fn session(&self, session: WebSession, query: &str) -> Reply {
        let conversation = session.conversation.as_deref().map(|id| {
            self.conversations
                .read(id, session.base_dir.as_deref(), query)
        });
        Reply::json(&json!({
            "page": self.page,
            "id": session.id,
            "name": session.name,
            "caption": session.caption,
            "state": session.state,
            "status": session.status,
            "takesMessage": session.takes_message,
            "asks": session.asks.iter().map(render::ask).collect::<Vec<_>>(),
            "screen": session.screen,
            "conversation": conversation,
        }))
    }
}

fn parameter<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

/// The conversations the phone read last, the newest at the end.
struct Conversations {
    claude_config_dir: PathBuf,
    open: Mutex<VecDeque<(String, Arc<Mutex<Conversation>>)>>,
}

#[derive(Default)]
struct Conversation {
    path: Option<PathBuf>,
    offset: u64,
    transcript: Transcript,
}

impl Conversations {
    fn new(claude_config_dir: PathBuf) -> Self {
        Self {
            claude_config_dir,
            open: Mutex::default(),
        }
    }

    fn open(&self, id: &str) -> Arc<Mutex<Conversation>> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let index = open.iter().position(|(known, _)| known == id);
        let entry = index
            .and_then(|index| open.remove(index))
            .unwrap_or_else(|| (id.to_owned(), Arc::default()));
        let conversation = entry.1.clone();
        open.push_back(entry);
        if open.len() > MAX_CONVERSATIONS {
            open.pop_front();
        }
        conversation
    }

    /// What was said, from the block the page has as its first, or the last
    /// ones. The blocks are left out when the page has this version already.
    fn read(&self, id: &str, base_dir: Option<&Path>, query: &str) -> Value {
        let conversation = self.open(id);
        let mut conversation = conversation.lock().unwrap_or_else(PoisonError::into_inner);
        conversation.catch_up(&self.claude_config_dir, id);
        let version = format!("{id}-{}", conversation.offset);
        let queued = conversation.transcript.queued();
        if parameter(query, "version") == Some(version.as_str()) {
            return json!({"version": version, "queued": queued});
        }
        let blocks = conversation.transcript.blocks();
        let from = parameter(query, "from").and_then(|from| from.parse().ok());
        // Going back to an earlier prompt can leave fewer than the page has.
        let first = from
            .filter(|from| *from < blocks.len())
            .unwrap_or_else(|| blocks.len().saturating_sub(INITIAL_BLOCKS));
        json!({
            "version": version,
            "queued": queued,
            "first": first,
            "blocks": blocks[first..]
                .iter()
                .map(|block| render::block(block, base_dir))
                .collect::<Vec<_>>(),
        })
    }
}

impl Conversation {
    fn catch_up(&mut self, claude_config_dir: &Path, id: &str) {
        if self.path.is_none() {
            self.path = find_claude_transcript(claude_config_dir, id);
        }
        let Some(path) = &self.path else {
            return;
        };
        let Ok(length) = fs::metadata(path).map(|metadata| metadata.len()) else {
            return;
        };
        if length < self.offset {
            self.transcript = Transcript::default();
            self.offset = 0;
        }
        if length > self.offset {
            self.offset = read_from(path, self.offset, &mut self.transcript).0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::WebQueue;
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    struct Phone {
        socket: PathBuf,
        directory: tempfile::TempDir,
        _server: WebServer,
        commands: mpsc::Receiver<WebCommand>,
    }

    fn session(id: &str) -> WebSession {
        WebSession {
            id: id.to_owned(),
            name: "Prices".to_owned(),
            caption: "shop".to_owned(),
            state: "ready",
            status: None,
            takes_message: true,
            asks: Vec::new(),
            conversation: Some("talk-1".to_owned()),
            base_dir: None,
            screen: None,
        }
    }

    impl Phone {
        /// A server for me@example.com, with a window that has the session "s1".
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let socket = directory.path().join("run/web.sock");
            let (server, mut requests) =
                WebServer::start(&socket, directory.path().join("claude"), || {
                    Some("me@example.com".to_owned())
                })
                .unwrap();
            let (seen, commands) = mpsc::channel();
            thread::spawn(move || {
                let context = glib::MainContext::new();
                while let Ok(request) = context.block_on(requests.recv()) {
                    let _ = seen.send(request.command.clone());
                    let reply = match &request.command {
                        WebCommand::Queue => Ok(WebReply::Queue(WebQueue {
                            now: 7,
                            groups: Vec::new(),
                        })),
                        WebCommand::Session(id) if id == "s1" => {
                            Ok(WebReply::Session(Box::new(session(id))))
                        }
                        WebCommand::Session(_) => Err(Refusal::Gone),
                        WebCommand::Answer { .. } => Err(Refusal::Because("Too late".to_owned())),
                        _ => Ok(WebReply::Done),
                    };
                    request.reply(reply);
                }
            });
            Self {
                socket,
                directory,
                _server: server,
                commands,
            }
        }

        fn send(&self, head: &str, headers: &[&str], body: &str) -> (u16, String) {
            let mut stream = UnixStream::connect(&self.socket).unwrap();
            let mut request = format!("{head} HTTP/1.1\r\nHost: laptop\r\nConnection: close\r\n");
            for header in headers {
                request.push_str(&format!("{header}\r\n"));
            }
            request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
            stream.write_all(request.as_bytes()).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            let status = answer[9..12].parse().unwrap();
            let body = answer.split_once("\r\n\r\n").unwrap().1.to_owned();
            (status, body)
        }

        fn get(&self, path: &str) -> (u16, Value) {
            let (status, body) = self.send(&format!("GET {path}"), &[ME], "");
            (status, serde_json::from_str(&body).unwrap())
        }

        fn write_log(&self, lines: &[Value]) {
            let project = self.directory.path().join("claude/projects/shop");
            fs::create_dir_all(&project).unwrap();
            let mut log = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(project.join("talk-1.jsonl"))
                .unwrap();
            for line in lines {
                writeln!(log, "{line}").unwrap();
            }
        }
    }

    const ME: &str = "Tailscale-User-Login: me@example.com";
    const PAGE: &str = "X-Agtk: 1";

    fn prompt(number: usize) -> Value {
        json!({
            "type": "user",
            "uuid": format!("u{number}"),
            "parentUuid": number.checked_sub(1).map(|parent| format!("u{parent}")),
            "message": {"role": "user", "content": format!("Prompt {number}")},
        })
    }

    #[test]
    fn only_the_owner_gets_an_answer() {
        let phone = Phone::new();
        for headers in [
            &[][..],
            &["Tailscale-User-Login: other@example.com"],
            &["Tailscale-User-Login: "],
            &[ME, "Tailscale-User-Login: other@example.com"],
        ] {
            for path in ["/", "/app.js", "/api/queue", "/api/sessions/s1"] {
                let (status, body) = phone.send(&format!("GET {path}"), headers, "");
                assert_eq!(status, 403, "{path} for {headers:?}: {body}");
            }
        }
        assert!(
            phone.commands.try_recv().is_err(),
            "the window heard of a stranger"
        );
        assert_eq!(phone.send("GET /", &[ME], "").0, 200);
        assert_eq!(phone.get("/api/queue").1["now"], 7);
    }

    #[test]
    fn another_site_cannot_send_anything() {
        let phone = Phone::new();
        let post = "POST /api/sessions/s1/message";
        let body = r#"{"text":"Hi","key":"k1"}"#;
        assert_eq!(phone.send(post, &[ME], body).0, 403);
        assert_eq!(
            phone
                .send(post, &[ME, PAGE, "Sec-Fetch-Site: cross-site"], body)
                .0,
            403
        );
        // What a browser asks first when another site tries it with the header.
        assert_eq!(
            phone.send("OPTIONS /api/sessions/s1/message", &[ME], "").0,
            405
        );
        assert!(phone.commands.try_recv().is_err());
        let same_site = "Sec-Fetch-Site: same-origin";
        assert_eq!(phone.send(post, &[ME, PAGE, same_site], body).0, 200);
        assert_eq!(
            phone.commands.recv().unwrap(),
            WebCommand::Message {
                session: "s1".to_owned(),
                text: "Hi".to_owned(),
                key: "k1".to_owned(),
            }
        );
    }

    #[test]
    fn a_refusal_comes_with_its_reason() {
        let phone = Phone::new();
        let (status, body) = phone.send(
            "POST /api/sessions/s1/asks/ask-1/answer",
            &[ME, PAGE],
            r#"{"picked":"Yes","text":"now"}"#,
        );
        assert_eq!((status, body.as_str()), (409, r#"{"error":"Too late"}"#));
        assert_eq!(phone.get("/api/sessions/s2").0, 404);
        let long = "x".repeat(MAX_BODY_BYTES as usize + 1);
        let post = "POST /api/sessions/s1/message";
        assert_eq!(phone.send(post, &[ME, PAGE], &long).0, 413);
    }

    #[test]
    fn a_conversation_comes_in_parts() {
        let phone = Phone::new();
        // Before Claude wrote anything.
        let (_, session) = phone.get("/api/sessions/s1");
        assert_eq!(session["conversation"]["blocks"], json!([]));

        phone.write_log(&(0..60).map(prompt).collect::<Vec<_>>());
        let (_, session) = phone.get("/api/sessions/s1");
        let talk = &session["conversation"];
        assert_eq!(talk["first"], 20);
        assert_eq!(talk["blocks"].as_array().unwrap().len(), INITIAL_BLOCKS);
        assert_eq!(talk["blocks"][0]["text"], "Prompt 20");

        let version = talk["version"].as_str().unwrap();
        let (_, same) = phone.get(&format!("/api/sessions/s1?version={version}&from=20"));
        assert_eq!(same["conversation"]["blocks"], Value::Null);

        phone.write_log(&[prompt(60)]);
        let (_, more) = phone.get(&format!("/api/sessions/s1?version={version}&from=20"));
        assert_eq!(more["conversation"]["first"], 20);
        assert_eq!(more["conversation"]["blocks"][40]["text"], "Prompt 60");
        let (_, earlier) = phone.get("/api/sessions/s1?from=0");
        assert_eq!(earlier["conversation"]["blocks"][0]["text"], "Prompt 0");
    }

    #[test]
    fn the_server_can_start_again_right_away() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("run/web.sock");
        for _ in 0..3 {
            let server = WebServer::start(&socket, PathBuf::new(), || None).unwrap();
            assert!(UnixStream::connect(&socket).is_ok());
            drop(server);
            assert!(!socket.exists());
        }
    }
}
