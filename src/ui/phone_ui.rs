//! The user's phone: the page in Preferences that lets it in, and the window's
//! answers to what it asks. See docs/decisions/0017-phone.md.

use std::collections::VecDeque;

use super::pr_news_ui::takes_answer;
use super::queue_ui::QueueItem;
use super::turn_end_ui::PromptSender;
use super::*;
use crate::providers::DiscoveryRoots;
use crate::terminal_text::bounded_terminal_text;
use crate::web::{
    Refusal, Tailscale, WebCommand, WebGroup, WebItem, WebQueue, WebReply, WebServer, WebSession,
    owner_login, tailscale,
};

pub(super) const PHONE_PREFERENCE: &str = "phoneAccess";
pub(super) const PHONE_PAGE: &str = "phone";
/// How many messages agtk remembers, to not send one twice.
const REMEMBERED_MESSAGES: usize = 32;
const MAX_SCREEN_LINES: usize = 60;

/// What all windows share for the phone.
#[derive(Default)]
pub(super) struct Phone {
    server: RefCell<Option<WebServer>>,
    /// The keys of the messages that went to their agent, the newest at the end.
    sent: RefCell<VecDeque<String>>,
}

/// The Phone page in Preferences.
#[derive(Clone)]
pub(super) struct PhonePage {
    pub(super) page: adw::PreferencesPage,
    access: adw::SwitchRow,
    tailscale: adw::ActionRow,
    command: adw::ActionRow,
    address: adw::ActionRow,
    /// Set while code, not the user, changes the switch.
    updating: Rc<Cell<bool>>,
}

impl PhonePage {
    pub(super) fn new() -> Self {
        let access = adw::SwitchRow::builder()
            .title("Phone Access")
            .subtitle("Read and answer your agents on your phone")
            .build();
        let access_group = adw::PreferencesGroup::builder()
            .description(
                "A page with the queue, Claude's answers and what agents ask. Your phone gets there over Tailscale, and only with your own account. agtk itself opens no port.",
            )
            .build();
        access_group.add(&access);

        let tailscale = adw::ActionRow::builder()
            .title("Tailscale")
            .subtitle_selectable(true)
            .build();
        let command = adw::ActionRow::builder()
            .title("Run This Once")
            .subtitle_selectable(true)
            .build();
        let address = adw::ActionRow::builder()
            .title("Open on Your Phone")
            .subtitle_selectable(true)
            .visible(false)
            .build();
        let connection = adw::PreferencesGroup::builder().title("Connection").build();
        for row in [&tailscale, &command, &address] {
            connection.add(row);
        }
        add_copy_button(&command);
        add_copy_button(&address);

        let page = adw::PreferencesPage::builder()
            .name(PHONE_PAGE)
            .title("Phone")
            .icon_name("phone-symbolic")
            .build();
        page.add(&access_group);
        page.add(&connection);
        let this = Self {
            page,
            access,
            tailscale,
            command,
            address,
            updating: Rc::default(),
        };
        let shown = this.clone();
        this.page.connect_map(move |_| shown.look_up_tailscale());
        this
    }

    /// Mirrors the saved choice without treating it as a user edit.
    fn show_access(&self, enabled: bool) {
        self.updating.set(true);
        self.access.set_active(enabled);
        self.updating.set(false);
    }

    /// Shows how this computer is on the tailnet, which can change at any time.
    fn look_up_tailscale(&self) {
        let page = self.clone();
        glib::spawn_future_local(async move {
            let Ok(found) = gio::spawn_blocking(tailscale).await else {
                return;
            };
            let (status, address) = match found {
                Tailscale::NotInstalled => ("Not installed".to_owned(), None),
                Tailscale::Off(reason) => (reason, None),
                Tailscale::On { login, address } => {
                    (format!("Connected as {login}"), Some(address))
                }
            };
            page.tailscale
                .set_subtitle(&glib::markup_escape_text(&status));
            page.address.set_visible(address.is_some());
            if let Some(address) = address {
                page.address.set_subtitle(&format!("https://{address}"));
            }
        });
    }
}

fn add_copy_button(row: &adw::ActionRow) {
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    row.add_suffix(&copy);
    let row = row.downgrade();
    copy.connect_clicked(move |button| {
        if let Some(text) = row.upgrade().and_then(|row| row.subtitle()) {
            button.clipboard().set_text(&text);
        }
    });
}

impl Workspace {
    pub(super) fn connect_phone_page(&self) {
        let page = self.preferences.phone.clone();
        page.show_access(self.phone.server.borrow().is_some());
        let socket = self.paths.web_socket();
        // Tailscale lets only root serve a Unix socket, also when this user may
        // run its other commands.
        let command = format!("sudo tailscale serve --bg unix:{}", socket.display());
        page.command.set_subtitle(&command);
        let workspace = self.clone();
        page.access.clone().connect_active_notify(move |row| {
            if !page.updating.get() {
                workspace.set_phone_access(row.is_active());
            }
        });
    }

    fn set_phone_access(&self, enabled: bool) {
        self.load_phone_access(enabled);
        let is_on = self.phone.server.borrow().is_some();
        self.save_preference(PHONE_PREFERENCE, serde_json::json!(is_on));
    }

    /// Starts or stops the page for the phone.
    pub(super) fn load_phone_access(&self, enabled: bool) {
        if enabled && self.phone.server.borrow().is_none() {
            self.start_web_server();
        } else if !enabled {
            drop(self.phone.server.take());
        }
        let is_on = self.phone.server.borrow().is_some();
        for window in self.all_windows() {
            window.preferences.phone.show_access(is_on);
        }
    }

    fn start_web_server(&self) {
        let started = WebServer::start(
            &self.paths.web_socket(),
            DiscoveryRoots::from_environment().claude_config_dir,
            owner_login,
        );
        let (server, mut requests) = match started {
            Ok(started) => started,
            Err(error) => {
                self.show_error(&format!("Could not start phone access: {error}"));
                return;
            }
        };
        self.phone.server.replace(Some(server));
        let workspace = self.clone();
        // Ends with the server, which holds the other side.
        glib::spawn_future_local(async move {
            while let Ok(request) = requests.recv().await {
                let window = workspace.control_window_for(None);
                let reply = window.answer_web(&request.command);
                request.reply(reply);
            }
        });
    }

    fn answer_web(&self, command: &WebCommand) -> Result<WebReply, Refusal> {
        match command {
            WebCommand::Queue => Ok(WebReply::Queue(self.web_queue())),
            WebCommand::Session(id) => self
                .web_session(id)
                .map(|session| WebReply::Session(Box::new(session))),
            WebCommand::MarkRead(id) => {
                self.phone_record(id)?;
                self.mark_viewed(id);
                Ok(WebReply::Done)
            }
            WebCommand::Message { session, text, key } => {
                self.send_from_phone(session, text, key)?;
                Ok(WebReply::Done)
            }
            WebCommand::Answer {
                session,
                ask,
                picked,
                text,
            } => {
                self.phone_record(session)?;
                self.answer_from_phone(session, ask, picked.as_deref(), text)
                    .map(WebReply::Answered)
            }
        }
    }

    /// A session that the phone shows: not one on the shelf.
    fn phone_record(&self, id: &str) -> Result<SessionRecord, Refusal> {
        self.record_of(id)
            .filter(|record| !self.record_is_shelved(record))
            .ok_or(Refusal::Gone)
    }

    /// The queue as on the computer. Focus mode is for a window, so the phone
    /// also has what that hides.
    fn web_queue(&self) -> WebQueue {
        let facts = self.queue_facts();
        let groups = self.queue_groups_without(&facts, |record| self.record_is_shelved(record));
        let sessions = self.sessions.borrow();
        let item = |group: queue_ui::QueueGroup, item: &QueueItem| {
            let (QueueItem::Session(id) | QueueItem::Ask(id, _)) = item;
            let session = sessions.get(id)?;
            let record = &session.record;
            let facts = facts.get(id).copied().unwrap_or_default();
            let state = state_word(record.state);
            if let QueueItem::Ask(_, ask_id) = item {
                let ask = record.asks.iter().find(|ask| ask.id == *ask_id)?;
                return Some(WebItem {
                    session: id.clone(),
                    ask: Some(ask.id.clone()),
                    title: ask.title.clone(),
                    caption: asks_ui::ask_caption(record),
                    reason: None,
                    state,
                    since: Some(ask.at),
                    is_unread: false,
                });
            }
            let place = session.listed_place(facts);
            Some(WebItem {
                session: id.clone(),
                ask: None,
                title: record.name.clone(),
                caption: phone_caption(record),
                reason: queue_ui::row_reason(record, group, facts),
                state,
                since: group.shows_age().then_some(place.since),
                is_unread: group == queue_ui::QueueGroup::NothingToDo && !place.is_read,
            })
        };
        WebQueue {
            now: crate::persist::now_millis(),
            groups: groups
                .iter()
                .map(|(group, items)| WebGroup {
                    name: group.name(),
                    title: group.title(),
                    shows_count: group.shows_count(),
                    items: items.iter().filter_map(|own| item(*group, own)).collect(),
                })
                .collect(),
        }
    }

    fn web_session(&self, id: &str) -> Result<WebSession, Refusal> {
        let record = self.phone_record(id)?;
        let facts = self.queue_facts().remove(id).unwrap_or_default();
        let sessions = self.sessions.borrow();
        let session = sessions.get(id).ok_or(Refusal::Gone)?;
        let takes_message = status_ui::is_agent(record.kind) && takes_answer(session);
        let conversation = record
            .conversation_id
            .clone()
            .filter(|_| record.kind == SessionKind::Claude);
        // A dialog is only in the terminal.
        let shows_screen = conversation.is_none() || record.state == SessionState::Waiting;
        Ok(WebSession {
            id: record.id.clone(),
            name: record.name.clone(),
            caption: phone_caption(&record),
            state: state_word(record.state),
            status: phone_status(&record, takes_message),
            takes_message,
            asks: asks_ui::panel_asks(&record, facts).cloned().collect(),
            conversation,
            base_dir: record.worktree_path.clone().or(record.cwd.clone()),
            screen: shows_screen.then(|| {
                let screen = status_ui::screen_text(&session.terminal);
                bounded_terminal_text(&screen, MAX_SCREEN_LINES).text
            }),
        })
    }

    fn send_from_phone(&self, id: &str, text: &str, key: &str) -> Result<(), Refusal> {
        let record = self.phone_record(id)?;
        let text = text.trim();
        if text.is_empty() || key.is_empty() {
            return Err(Refusal::Because("This message is empty".to_owned()));
        }
        // The phone lost the connection before it heard that this one went.
        if self.phone.sent.borrow().iter().any(|sent| sent == key) {
            return Ok(());
        }
        let takes_message = status_ui::is_agent(record.kind)
            && self.sessions.borrow().get(id).is_some_and(takes_answer);
        if !takes_message {
            let reason = phone_status(&record, false);
            let reason = reason.unwrap_or_else(|| "This session takes no messages".to_owned());
            return Err(Refusal::Because(reason));
        }
        self.send_session_input(id, text, true, PromptSender::User)
            .ok_or(Refusal::Gone)?;
        let mut sent = self.phone.sent.borrow_mut();
        sent.push_back(key.to_owned());
        if sent.len() > REMEMBERED_MESSAGES {
            sent.pop_front();
        }
        Ok(())
    }
}

/// The state as the page names it.
fn state_word(state: SessionState) -> &'static str {
    let class = status_ui::session_state_css_class(state);
    class.strip_prefix("state-").unwrap_or(class)
}

/// The project, and the worktree when that is another folder.
fn phone_caption(record: &SessionRecord) -> String {
    let name = |path: &Option<PathBuf>| {
        let name = path.as_deref()?.file_name()?.to_str()?;
        Some(name.to_owned())
    };
    let project = name(&record.project_root);
    let place = name(&record.worktree_path)
        .or_else(|| name(&record.cwd))
        .filter(|place| Some(place) != project.as_ref());
    [project, place]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// What the page says above the message box.
fn phone_status(record: &SessionRecord, takes_message: bool) -> Option<String> {
    let name = crate::text::capitalized(record.kind.as_str());
    if record.is_parked() {
        return Some("This session is parked. Bring it back on the computer.".to_owned());
    }
    match record.state {
        SessionState::Busy => Some(format!("{name} is working")),
        SessionState::Waiting => Some(format!(
            "{name} waits for a choice in its terminal. Make it on the computer."
        )),
        SessionState::Exited => Some("This session has exited".to_owned()),
        SessionState::Reconnecting => Some("agtk is connecting to this session".to_owned()),
        _ if !takes_message && status_ui::is_agent(record.kind) => Some(format!(
            "{name} does not show its message box. Look at its terminal on the computer."
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(state: SessionState) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state,
            ..SessionRecord::discovered("s1", PathBuf::new())
        }
    }

    #[test]
    fn the_caption_names_a_worktree_only_when_it_adds_something() {
        let mut record = record(SessionState::Idle);
        record.cwd = None;
        assert_eq!(phone_caption(&record), "");
        record.project_root = Some("/w/shop".into());
        record.worktree_path = Some("/w/shop".into());
        assert_eq!(phone_caption(&record), "shop");
        record.worktree_path = Some("/w/trees/prices".into());
        assert_eq!(phone_caption(&record), "shop · prices");
    }

    #[test]
    fn the_page_says_why_a_session_takes_no_message() {
        let status = |state, takes_message| phone_status(&record(state), takes_message);
        assert_eq!(status(SessionState::Idle, true), None);
        assert_eq!(
            status(SessionState::Busy, true).as_deref(),
            Some("Claude is working")
        );
        for state in [
            SessionState::Idle,
            SessionState::Waiting,
            SessionState::Exited,
            SessionState::Reconnecting,
        ] {
            assert!(status(state, false).is_some(), "{state:?}");
        }
    }
}
