//! Asks in the window: which ones are the user's, their rows in the Queue view,
//! and the panel in the session with the context of one. See
//! docs/decisions/0014-asks.md.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::Instant;

use super::pr_news_ui::{has_rested, takes_answer};
use super::queue_ui::QueueFacts;
use super::suggestions_ui::is_control_held;
use super::turn_end_ui::PromptSender;
use super::*;
use crate::ask::{self, Ask, AskChange, open_asks, unanswered};
use crate::control::{AskSummary, SessionAskUserParams, SessionCloseAsksParams};
use crate::persist::now_millis;
use crate::providers::AgentProvider;
use crate::web;

mod review;

/// How high the context of an ask gets before it scrolls, until the user drags it.
pub(super) const DEFAULT_CONTEXT_HEIGHT: i32 = 320;
pub(super) const CONTEXT_HEIGHT_PREFERENCE: &str = "askContextHeight";
const MIN_CONTEXT_HEIGHT: i32 = 60;
/// What an open panel leaves of the conversation.
const MIN_VIEW_HEIGHT: i32 = 120;
const MAX_ANSWER_HEIGHT: i32 = 160;
const MAX_WAITING_NAMES: usize = 4;
const ANSWER_HINT: &str = "Answer here: Enter sends, Shift+Enter adds a line";
/// With buttons above it.
const REMARK_HINT: &str = "Or type your own answer, or a remark to send along with a click";
/// After an answer the next ask can have its buttons in the same place, where
/// the second half of a double click would answer it unread.
const UNREAD_TIME: Duration = Duration::from_millis(500);

/// The open asks that can be answered, also while the turn that asked goes on:
/// that can take minutes, and an ask has its context from the start. Only one
/// that agtk found gets it at the end of the turn. One with an answer on its way
/// is back only when the agent has stopped, as nothing brings the answer there
/// then. The comments of a review can be decided all along.
fn asked(record: &SessionRecord) -> impl Iterator<Item = &Ask> {
    let works = matches!(record.state, SessionState::Busy | SessionState::Running);
    let has_stopped = record.state == SessionState::Exited;
    let since = status_ui::state_since(record);
    open_asks(&record.asks)
        .filter(move |ask| ask.answer.is_none() || has_stopped || ask.review.is_some())
        .filter(move |ask| {
            let needs_turn_end = ask.is_found && ask.at >= since || ask.replied_at.is_some();
            !(works && needs_turn_end)
        })
}

const fn is_for_manager(ask: &Ask, facts: QueueFacts) -> bool {
    facts.has_manager && !ask.to_user
}

/// The asks of the session that are in Your Turn, the oldest first.
pub(super) fn user_asks(
    record: &SessionRecord,
    facts: QueueFacts,
) -> impl Iterator<Item = &Ask> + '_ {
    // The user parked it, so it is quiet until its day has come.
    let is_silent = record.is_parked() && !record.parked_by_agent && !facts.park_over;
    // The user handed what was asked before that to others.
    let handed_over = record
        .turn_mark
        .as_ref()
        .filter(|mark| mark.on_others && mark.report.is_none() && queue_ui::mark_holds(mark, facts))
        .map(|mark| mark.at);
    asked(record).filter(move |ask| {
        !is_silent
            && !is_for_manager(ask, facts)
            && !ask.is_put_off(facts.now)
            && handed_over.is_none_or(|at| ask.at > at)
    })
}

/// The asks of the session that the agent that started it has to answer.
pub(super) fn manager_asks(
    record: &SessionRecord,
    facts: QueueFacts,
) -> impl Iterator<Item = &Ask> + '_ {
    asked(record).filter(move |ask| is_for_manager(ask, facts))
}

pub(super) fn summaries(record: &SessionRecord, facts: QueueFacts) -> Vec<AskSummary> {
    open_asks(&record.asks)
        .map(|ask| AskSummary {
            id: ask.id.clone(),
            title: ask.title.clone(),
            since: ask.at,
            is_for_manager: is_for_manager(ask, facts),
            put_off_until: ask.put_off_until.filter(|until| *until > facts.now),
            context: ask.context.clone(),
        })
        .collect()
}

/// An ask by its session and its own ID.
type AskKey = (String, String);

/// Names an ask in a row or a menu item.
fn target_of(session: &str, ask: &str) -> String {
    format!("{session}/{ask}")
}

fn parse_target(target: &str) -> Option<AskKey> {
    let (session, ask) = target.split_once('/')?;
    Some((session.to_owned(), ask.to_owned()))
}

/// How an answer gets to the agent that asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handover {
    Now,
    /// It shows something that would take the answer for a choice.
    Later,
    /// It has stopped, and starts again for the answer.
    AfterStart,
}

impl Handover {
    /// What to tell the user when the agent does not have the answer yet.
    fn note(self, name: &str) -> Option<String> {
        match self {
            Self::Now => None,
            Self::Later => Some(format!("{name} gets your answer as soon as it can take it")),
            Self::AfterStart => Some(format!("Starting {name} again to give it your answer")),
        }
    }
}

const ROW_PREFIX: &str = "ask:";

struct AskRow {
    row: gtk::ListBoxRow,
    age_label: gtk::Label,
    since: u64,
}

/// One window's rows and panel for asks.
#[derive(Clone)]
pub(super) struct AskViews {
    rows: Rc<RefCell<HashMap<AskKey, AskRow>>>,
    /// The ask the user opened last, by its row or in the panel.
    shown: Rc<RefCell<Option<AskKey>>>,
    panel: AskPanel,
}

impl AskViews {
    pub(super) fn new() -> Self {
        Self {
            rows: Rc::default(),
            shown: Rc::default(),
            panel: AskPanel::new(),
        }
    }

    pub(super) fn refresh_ages(&self) {
        for row in self.rows.borrow().values() {
            queue_ui::refresh_age_label(&row.age_label, row.since);
        }
    }
}

/// An ask with its context and the box to answer in, in the session that asked it.
#[derive(Clone)]
struct AskPanel {
    root: gtk::Box,
    /// The strip on the top edge that drags the height.
    handle: gtk::Box,
    fold: gtk::Button,
    title: gtk::Label,
    caption: gtk::Label,
    /// Such as "1 of 2", with the buttons around it.
    pages: gtk::Box,
    page: gtk::Label,
    earlier: gtk::Button,
    later: gtk::Button,
    put_off: gtk::Button,
    answered: gtk::Button,
    scrolled: gtk::ScrolledWindow,
    context: gtk::Box,
    /// By ask, whether only its title shows. One that is not here is open.
    folds: Rc<RefCell<HashMap<String, bool>>>,
    /// Where the panel is.
    place: Rc<RefCell<Option<Place>>>,
    /// Where the user answers: the suggested answers, and the box with its button.
    answer_row: gtk::Box,
    suggested: adw::WrapBox,
    answer: gtk::TextView,
    hint: gtk::Label,
    send: gtk::Button,
    /// Since when the panel says what it does now.
    changed_at: Cell<Option<Instant>>,
    /// What the user typed and did not send, by ask or comment. Those keep their
    /// ID when their session starts again.
    drafts: Rc<RefCell<HashMap<String, String>>>,
    drawn: Rc<RefCell<Option<Face>>>,
    review: Rc<review::ReviewPages>,
}

/// Where the panel is, and what it takes the place of there.
#[derive(Clone)]
struct Place {
    slot: gtk::Box,
    /// The conversation or the terminal above it.
    view: gtk::Widget,
    is_open: bool,
    /// The reader that shows in the session.
    reader: Option<reader_ui::Reader>,
    /// The replies a model suggests, when the ask has answers of its own.
    suggestions: Option<suggestions_ui::Suggestions>,
}

/// All that the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Face {
    session: String,
    ask: Ask,
    index: usize,
    count: usize,
    caption: String,
    /// The sessions that wait for the one that asks.
    waiting: Vec<String>,
    /// Where the user is in the comments of a review.
    review: Option<review::ReviewFace>,
}

impl Face {
    /// What the text in the answer box belongs to: the ask, or the comment of a
    /// review that shows.
    fn draft_key(&self) -> String {
        let index = self.review.as_ref().and_then(|review| review.index);
        let comments = self.ask.review.as_ref().map(|review| &review.comments);
        match index.zip(comments).and_then(|(index, own)| own.get(index)) {
            Some(comment) => target_of(&self.ask.id, &comment.id),
            None => self.ask.id.clone(),
        }
    }
}

impl AskPanel {
    fn new() -> Self {
        let icon_button = |icon: &str, tooltip: &str| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .build();
            button.add_css_class("flat");
            button
        };
        let fold = icon_button("pan-down-symbolic", "");
        fold.set_valign(gtk::Align::Start);
        let title = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .focus_on_click(false)
            .build();
        title.add_css_class("heading");
        title.add_css_class("ask-title");
        let caption = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        caption.add_css_class("caption");
        caption.add_css_class("dim-label");
        let names = gtk::Box::new(gtk::Orientation::Vertical, 2);
        names.set_hexpand(true);
        names.set_valign(gtk::Align::Center);
        names.append(&title);
        names.append(&caption);
        let earlier = icon_button("go-previous-symbolic", "The ask before this one");
        let later = icon_button("go-next-symbolic", "The next ask");
        let page = gtk::Label::new(None);
        page.add_css_class("caption");
        page.add_css_class("numeric");
        let pages = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        pages.set_valign(gtk::Align::Start);
        pages.append(&earlier);
        pages.append(&page);
        pages.append(&later);
        let text_button = |label: &str, tooltip: &str| {
            let button = gtk::Button::builder()
                .label(label)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Start)
                .build();
            button.add_css_class("flat");
            button
        };
        let put_off = text_button("Later…", "Take it out of Your Turn until a day");
        let answered = text_button("Answered", "");
        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.append(&fold);
        header.append(&names);
        header.append(&pages);
        header.append(&put_off);
        header.append(&answered);
        let context = gtk::Box::new(gtk::Orientation::Vertical, 10);
        context.add_css_class("ask-context");
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&context)
            .build();
        // A list can stop between two items there, as if that were all.
        scrolled.add_css_class("undershoot-bottom");
        let (answer_box, answer, hint, send) = answer_box();
        let suggested = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(6)
            .visible(false)
            .build();
        let answer_row = gtk::Box::new(gtk::Orientation::Vertical, 8);
        answer_row.add_css_class("ask-answer");
        answer_row.append(&suggested);
        answer_row.append(&answer_box);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 4);
        root.add_css_class("ask-panel");
        root.set_visible(false);
        let grip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        grip.add_css_class("ask-grip");
        grip.set_halign(gtk::Align::Center);
        grip.set_valign(gtk::Align::Center);
        grip.set_hexpand(true);
        let handle = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        handle.add_css_class("ask-handle");
        handle.set_cursor_from_name(Some("ns-resize"));
        handle.append(&grip);
        root.append(&handle);
        root.append(&header);
        root.append(&scrolled);
        root.append(&answer_row);
        Self {
            root,
            handle,
            fold,
            title,
            caption,
            pages,
            page,
            earlier,
            later,
            put_off,
            answered,
            scrolled,
            context,
            folds: Rc::default(),
            place: Rc::default(),
            answer_row,
            suggested,
            answer,
            hint,
            send,
            changed_at: Cell::default(),
            drafts: Rc::default(),
            drawn: Rc::default(),
            review: Rc::default(),
        }
    }

    fn is_folded(&self, ask_id: &str) -> bool {
        self.folds.borrow().get(ask_id).copied().unwrap_or(false)
    }

    /// Whether the panel has the place of this reader's message box.
    fn covers(&self, reader: &reader_ui::Reader) -> bool {
        self.place.borrow().as_ref().is_some_and(|place| {
            let covered = place.reader.as_ref().filter(|_| place.is_open);
            covered.is_some_and(|covered| covered.view() == reader.view())
        })
    }

    /// Shows the whole ask, or only its title.
    fn set_open(&self, is_open: bool) {
        // Without anything in it, it would still be as high as its scroll bar.
        let has_context = self.context.first_child().is_some();
        self.scrolled.set_visible(is_open && has_context);
        self.handle.set_visible(is_open && has_context);
        self.answer_row.set_visible(is_open);
        let (icon, tooltip) = if is_open {
            (
                "pan-down-symbolic",
                "Collapse this ask, to write something else (Esc)",
            )
        } else {
            ("pan-up-symbolic", "Open this ask again")
        };
        self.fold.set_icon_name(icon);
        self.fold.set_tooltip_text(Some(tooltip));
        if is_open {
            self.root.remove_css_class("folded");
        } else {
            self.root.add_css_class("folded");
        }
    }

    /// The panel says something else since a moment ago, so a click was meant for
    /// what was there before.
    fn is_unread(&self) -> bool {
        let at = self.changed_at.get();
        at.is_some_and(|at| at.elapsed() < UNREAD_TIME)
    }

    fn answer_text(&self) -> String {
        let buffer = self.answer.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .into()
    }

    /// Another ask shows, so what the user typed for that one comes back.
    fn load_draft(&self) {
        let draft = {
            let drawn = self.drawn.borrow();
            let Some(face) = drawn.as_ref() else {
                return;
            };
            let drafts = self.drafts.borrow();
            // The answer to an agent that stopped before it got there.
            let unsent = face.ask.answer.as_ref();
            let unsent = unsent.filter(|_| face.ask.review.is_none());
            drafts.get(&face.draft_key()).or(unsent).cloned()
        };
        self.answer
            .buffer()
            .set_text(draft.as_deref().unwrap_or_default());
        self.answer_row.set_sensitive(true);
    }
}

/// A box to type an answer in, and the button that sends it.
fn answer_box() -> (gtk::Box, gtk::TextView, gtk::Label, gtk::Button) {
    let answer = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(7)
        .bottom_margin(7)
        .left_margin(10)
        .right_margin(10)
        .build();
    answer.add_css_class("reader-composer");
    answer.update_property(&[gtk::accessible::Property::Label("Answer")]);
    emacs_keys::install(&answer);
    let hint = gtk::Label::new(Some(ANSWER_HINT));
    hint.add_css_class("dim-label");
    hint.set_halign(gtk::Align::Start);
    hint.set_valign(gtk::Align::Start);
    hint.set_margin_start(12);
    hint.set_margin_top(7);
    hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
    hint.set_can_target(false);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(MAX_ANSWER_HEIGHT)
        .child(&answer)
        .build();
    let overlay = gtk::Overlay::new();
    overlay.set_child(Some(&scrolled));
    overlay.add_overlay(&hint);
    overlay.set_hexpand(true);
    overlay.add_css_class("reader-composer-frame");
    let send = gtk::Button::builder()
        .label("Send")
        .valign(gtk::Align::End)
        .sensitive(false)
        .build();
    let (can_send, placeholder) = (send.clone(), hint.clone());
    answer.buffer().connect_changed(move |buffer| {
        placeholder.set_visible(buffer.char_count() == 0);
        can_send.set_sensitive(buffer.char_count() > 0);
    });
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.append(&overlay);
    row.append(&send);
    (row, answer, hint, send)
}

/// A named part of the context.
fn section(name: &str, content: &impl IsA<gtk::Widget>) -> gtk::Box {
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.add_css_class("caption-heading");
    label.add_css_class("ask-part");
    let section = gtk::Box::new(gtk::Orientation::Vertical, 2);
    section.append(&label);
    section.append(content);
    section
}

/// When it was asked: the time today, or the day before that.
fn asked_at(at: u64) -> String {
    let now = glib::DateTime::now_local().ok();
    i64::try_from(at / 1_000)
        .ok()
        .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|time| {
            let is_today = now.is_some_and(|now| now.ymd() == time.ymd());
            time.format(if is_today { "%H:%M" } else { "%-e %B, %H:%M" })
                .ok()
        })
        .map_or_else(String::new, |text| text.trim().to_owned())
}

impl Workspace {
    /// The session's record as it is now.
    pub(super) fn record_of(&self, id: &str) -> Option<SessionRecord> {
        let sessions = self.sessions.borrow();
        sessions.get(id).map(|session| session.record.clone())
    }

    pub(super) fn install_asks(&self) {
        let panel = &self.asks.panel;
        for (button, step) in [(&panel.earlier, false), (&panel.later, true)] {
            let workspace = self.clone();
            button.connect_clicked(move |_| workspace.turn_ask_page(step));
        }
        let workspace = self.clone();
        self.stack.connect_visible_child_name_notify(move |_| {
            // The page changes halfway through other work.
            let workspace = workspace.clone();
            // Before the next frame.
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                workspace.highlight_selected_session();
                workspace.refresh_ask_panel();
                glib::ControlFlow::Break
            });
        });
        let workspace = self.clone();
        panel.answered.connect_clicked(move |_| {
            if let Some((session, ask)) = workspace.asks.drawn_key() {
                workspace.close_ask(&session, &ask);
            }
        });
        let workspace = self.clone();
        panel.put_off.connect_clicked(move |button| {
            if let Some((session, ask)) = workspace.asks.drawn_key() {
                workspace.choose_ask_day(button, &session, &ask);
            }
        });
        let workspace = self.clone();
        panel
            .send
            .connect_clicked(move |_| workspace.submit_answer());
        let workspace = self.clone();
        panel.fold.connect_clicked(move |_| workspace.toggle_ask());
        let drag = gtk::GestureDrag::new();
        let workspace = self.clone();
        drag.connect_drag_update(move |_, _, offset| workspace.drag_ask_height(offset));
        let workspace = self.clone();
        drag.connect_drag_end(move |_, _, _| {
            let height = workspace.ask_height.get();
            workspace.save_preference(CONTEXT_HEIGHT_PREFERENCE, serde_json::json!(height));
            for window in workspace.all_windows() {
                window.asks.panel.scrolled.set_max_content_height(height);
            }
        });
        panel.handle.add_controller(drag);
        let (drafts, drawn) = (panel.drafts.clone(), panel.drawn.clone());
        panel.answer.buffer().connect_changed(move |buffer| {
            let drawn = drawn.borrow();
            let Some(face) = drawn.as_ref() else {
                return;
            };
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let mut drafts = drafts.borrow_mut();
            if text.is_empty() {
                drafts.remove(&face.draft_key());
            } else {
                drafts.insert(face.draft_key(), text.into());
            }
        });
        // An input method uses Enter and Escape itself while it composes.
        let composing = Rc::new(Cell::new(false));
        let preedit = composing.clone();
        panel
            .answer
            .connect_preedit_changed(move |_, text| preedit.set(!text.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let is_plain = !modifiers.intersects(gtk::accelerator_get_default_mod_mask());
            if !is_plain || composing.get() {
                return glib::Propagation::Proceed;
            }
            match key {
                gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter => workspace.submit_answer(),
                gtk::gdk::Key::Escape => workspace.toggle_ask(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        panel.answer.add_controller(keys);
        self.add_target_action("ask-answered", |workspace, target| {
            if let Some((session, ask)) = parse_target(target) {
                workspace.close_ask(&session, &ask);
            }
        });
        self.add_target_action("ask-put-off", |workspace, target| {
            let Some(key) = parse_target(target) else {
                return;
            };
            let row = workspace
                .asks
                .rows
                .borrow()
                .get(&key)
                .map(|row| row.row.clone());
            if let Some(row) = row {
                workspace.choose_ask_day(&row, &key.0, &key.1);
            }
        });
    }

    pub(super) fn has_user_asks(&self, id: &str) -> bool {
        let facts = self.queue_facts().remove(id).unwrap_or_default();
        let sessions = self.sessions.borrow();
        sessions
            .get(id)
            .is_some_and(|session| user_asks(&session.record, facts).next().is_some())
    }

    /// Answers `session.ask_user`.
    pub(super) fn ask_user(&self, params: SessionAskUserParams, pending: PendingRequest) {
        let session_id = params.session_id;
        let Some(mut record) = self.record_of(&session_id) else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        let refuse = |pending, reason: String| {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not ask the user",
                reason,
            );
        };
        if !status_ui::is_agent(record.kind) {
            return refuse(
                pending,
                "only an agent's session can ask something".to_owned(),
            );
        }
        if record.state == SessionState::Exited {
            return refuse(pending, "session has exited".to_owned());
        }
        let now = now_millis();
        let to_user = self.is_turn_by_user(&session_id);
        let change = AskChange {
            title: params.title,
            about: params.about,
            advice: params.advice,
            suggested_answers: params.suggested_answers,
            if_yes: params.if_yes,
            if_no: params.if_no,
            links: params.links,
            tickets: params.tickets,
        };
        let ask_id = match params.ask_id {
            Some(ask_id) => {
                if !ask::change(&mut record.asks, &ask_id, change, to_user, now) {
                    let reason = format!(
                        "this session has no ask {ask_id} any more: ask again without askId, with \
                         a title and about"
                    );
                    return refuse(pending, reason);
                }
                ask_id
            }
            None => ask::add(&mut record.asks, change, to_user, now),
        };
        // Work that needs an answer is not finished.
        record.done_at = None;
        record.read_at = None;
        self.save_turn(record);
        self.tell_manager_of_ask(&session_id, &ask_id);
        self.show_park_state(&session_id);
        self.refresh_queue();
        self.respond_with_asks(pending, session_id, Some(ask_id));
    }

    /// Answers `session.close_asks`.
    pub(super) fn close_asks(&self, params: SessionCloseAsksParams, pending: PendingRequest) {
        let session_id = params.session_id;
        let Some(mut record) = self.record_of(&session_id) else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        // One that is closed already is what the agent wants, not a mistake.
        let is_known = |id: &String| record.asks.iter().any(|ask| ask.id == *id);
        if let Some(unknown) = params.ask_ids.iter().find(|id| !is_known(id)) {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not close the ask",
                format!("this session has no ask {unknown}"),
            );
            return;
        }
        ask::close(&mut record.asks, &params.ask_ids, now_millis());
        self.save_turn(record);
        self.show_park_state(&session_id);
        self.refresh_queue();
        self.respond_with_asks(pending, session_id, None);
    }

    /// Answers with the session's open asks. It queues behind the save, so the
    /// caller observes a durable change.
    fn respond_with_asks(&self, pending: PendingRequest, id: String, ask_id: Option<String>) {
        self.run_io(
            || Ok(()),
            move |workspace, _| {
                let facts = workspace.queue_facts().remove(&id).unwrap_or_default();
                let record = workspace.record_of(&id);
                let asks = record.map_or_else(Vec::new, |record| summaries(&record, facts));
                let mut result = serde_json::json!({ "sessionId": id, "asks": asks });
                if let Some(ask_id) = ask_id {
                    result["askId"] = ask_id.into();
                }
                let request = pending.request.id.clone();
                let _ = pending.respond(ControlResponse::success(request, result));
            },
        );
    }

    /// Passes an ask on to the agent that started the session, when it is for
    /// that agent.
    pub(super) fn tell_manager_of_ask(&self, id: &str, ask_id: &str) {
        let facts = self.queue_facts().remove(id).unwrap_or_default();
        let Some(record) = self.record_of(id) else {
            return;
        };
        let Some(ask) = open_asks(&record.asks)
            .find(|ask| ask.id == ask_id)
            .filter(|ask| is_for_manager(ask, facts))
        else {
            return;
        };
        let Some(manager) = record.started_by.as_deref() else {
            return;
        };
        self.agent_news.borrow_mut().send_ask(
            &record.id,
            &record.name,
            manager,
            &ask.id,
            &ask.as_text(),
            now_millis(),
        );
        self.save_agent_news();
    }

    /// Sends what the user typed in the panel as the answer to its ask.
    fn submit_answer(&self) {
        let panel = &self.asks.panel;
        let text = panel.answer_text();
        let text = text.trim();
        if text.is_empty() || !panel.answer_row.is_sensitive() {
            return;
        }
        let Some((session, ask)) = self.asks.drawn_key() else {
            return;
        };
        match self.discuss_review(&session, &ask, text) {
            // Its ask stays, so the box is not emptied by another one. The page
            // has not turned yet.
            Some(prompt) => {
                panel.answer.buffer().set_text("");
                self.answer_ask(&session, &ask, &prompt);
            }
            None => self.answer_ask(&session, &ask, text),
        }
    }

    /// Sends the suggested answer the user clicked, with what is in the box as a
    /// remark. With Ctrl it goes into the box, to change it first.
    fn pick_answer(&self, session: &str, ask_id: &str, picked: &str, edit: bool) {
        let panel = &self.asks.panel;
        if edit {
            panel.answer.buffer().insert_at_cursor(picked);
            panel.answer.grab_focus();
            return;
        }
        if panel.is_unread() || !panel.answer_row.is_sensitive() {
            return;
        }
        let Some((_, ask)) = self.find_ask(session, ask_id) else {
            return;
        };
        let answer = ask.picked_answer(picked, &panel.answer_text());
        self.answer_ask(session, ask_id, &answer);
    }

    /// How the agent can get an answer to its ask now, or why it cannot.
    fn handover_to(&self, id: &str) -> Result<Handover, &'static str> {
        let sessions = self.sessions.borrow();
        let session = sessions.get(id).ok_or("This session is gone")?;
        let record = &session.record;
        if takes_answer(session) {
            Ok(Handover::Now)
        } else if record.state != SessionState::Exited {
            Ok(Handover::Later)
        } else if record.conversation_id.is_some()
            && AgentProvider::from_kind(record.kind).is_some()
        {
            Ok(Handover::AfterStart)
        } else {
            Err("This agent has stopped, and agtk cannot start it again")
        }
    }

    /// Sends the user's answer to the agent that asked, or keeps it until the
    /// agent can take it. One that has stopped is for the caller to start.
    fn hand_over(&self, id: &str, ask_id: &str, text: &str, handover: Handover) {
        self.asks.panel.drafts.borrow_mut().remove(ask_id);
        if handover == Handover::Now {
            self.send_answer(id, ask_id, text);
            return;
        }
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        let Some(ask) = record.asks.iter_mut().find(|ask| ask.id == ask_id) else {
            return;
        };
        let is_review = ask.review.is_some();
        ask.answer = Some(match ask.answer.take().filter(|_| is_review) {
            Some(earlier) => format!("{earlier}\n\n{text}"),
            None => text.to_owned(),
        });
        self.save_turn(record);
    }

    /// Hands the answer from the panel over, and goes on to the next ask. An
    /// agent that cannot take it now gets it later, and one that has stopped
    /// starts again for it. What the user says about a review settles nothing,
    /// so that one stays.
    fn answer_ask(&self, id: &str, ask_id: &str, text: &str) {
        let Some((record, ask)) = self.find_ask(id, ask_id) else {
            return;
        };
        let handover = match self.handover_to(id) {
            Ok(handover) => handover,
            Err(reason) => return self.show_error(reason),
        };
        let is_review = ask.review.is_some();
        // Before the answer, which takes this one out of the list.
        let next = (!is_review)
            .then(|| self.next_panel_ask(id, ask_id))
            .flatten();
        self.hand_over(id, ask_id, text, handover);
        if handover == Handover::Now {
            match next {
                Some((session, ask_id)) => self.show_ask(&session, &ask_id),
                None if is_review => self.refresh_ask_panel(),
                None => self.advance_after_input(id),
            }
            return;
        }
        let has_stopped = handover == Handover::AfterStart;
        // The other asks of a stopped session move on with it.
        let next = next.filter(|(session, _)| !has_stopped || session != id);
        if has_stopped {
            // Until the session that takes its place is there: not twice.
            self.asks.panel.answer_row.set_sensitive(false);
        }
        self.refresh_asks_of(id);
        let stays = next.is_none();
        if let Some((session, ask_id)) = next {
            self.show_ask(&session, &ask_id);
        }
        if has_stopped {
            self.resume_in_its_row(id, stays);
        }
        if let Some(note) = handover.note(&record.name) {
            self.overlay.add_toast(plain_toast(&note));
        }
    }

    /// Hands over an answer that the user gave on the phone. What this window
    /// shows stays as it is.
    pub(super) fn answer_from_phone(
        &self,
        id: &str,
        ask_id: &str,
        picked: Option<&str>,
        text: &str,
    ) -> Result<web::Answered, web::Refusal> {
        let because = |reason: &str| web::Refusal::Because(reason.to_owned());
        let (record, ask) = self.find_ask(id, ask_id).ok_or(web::Refusal::Gone)?;
        // An answer that its agent never got can be given again.
        let is_answered = ask.answer.is_some() && record.state != SessionState::Exited;
        if !ask.is_open() || is_answered {
            return Err(because("This has an answer already"));
        }
        if ask.review.is_some() {
            return Err(because("Decide on review comments on the computer"));
        }
        let answer = match picked {
            Some(picked) => {
                let is_offered = ask.context.answers().iter().any(|own| own.text == picked);
                if !is_offered {
                    return Err(because("The agent changed its question. Read it again."));
                }
                ask.picked_answer(picked, text)
            }
            None if text.trim().is_empty() => return Err(because("This answer is empty")),
            None => text.trim().to_owned(),
        };
        let handover = self.handover_to(id).map_err(because)?;
        let has_stopped = handover == Handover::AfterStart;
        let next = self.ask_after(id, ask_id, |record, ask| {
            // The other asks of a stopped session move on with it.
            !self.record_is_shelved(record)
                && ask.review.is_none()
                && !(has_stopped && record.id == id)
        });
        self.hand_over(id, ask_id, &answer, handover);
        self.refresh_asks_of(id);
        if has_stopped {
            self.resume_in_its_row(id, false);
        }
        Ok(web::Answered {
            note: handover.note(&record.name),
            next: next.map(|(session, ask)| web::AskPlace { session, ask }),
        })
    }

    /// The ask that the panel goes on to once this one has its answer. The pinned
    /// session has no panel for its asks.
    fn next_panel_ask(&self, id: &str, ask_id: &str) -> Option<AskKey> {
        self.ask_after(id, ask_id, |record, _| {
            !self.hides(&record.id) && !self.is_pinned(&record.id)
        })
    }

    /// The ask to go to once this one has its answer, of those that count.
    fn ask_after(
        &self,
        id: &str,
        ask_id: &str,
        counts: impl Fn(&SessionRecord, &Ask) -> bool,
    ) -> Option<AskKey> {
        let facts = self.queue_facts();
        let mut asks = Vec::new();
        for session in self.sessions.borrow().values() {
            let record = &session.record;
            let facts = facts.get(&record.id).copied().unwrap_or_default();
            // One with an answer only waits for its agent to start.
            for ask in user_asks(record, facts)
                .filter(|ask| ask.answer.is_none() || ask.review.is_some())
                .filter(|ask| counts(record, ask))
            {
                let key = (record.id.clone(), ask.id.clone());
                asks.push((ask.at, record.position, key));
            }
        }
        asks.sort();
        let asks = asks.into_iter().map(|(.., key)| key).collect::<Vec<_>>();
        next_ask(&asks, &(id.to_owned(), ask_id.to_owned())).cloned()
    }

    /// Closes the ask and types the answer into its session.
    fn send_answer(&self, id: &str, ask_id: &str, text: &str) {
        let Some((mut record, ask)) = self.find_ask(id, ask_id) else {
            return;
        };
        if ask.review.is_some() {
            let asks = record.asks.iter_mut();
            asks.filter(|own| own.id == ask_id)
                .for_each(|own| own.answer = None);
        } else {
            // Before the agent hears it, so that it is told which one this closed.
            ask::close(&mut record.asks, &[ask_id.to_owned()], now_millis());
        }
        self.save_turn(record);
        self.send_session_input(id, &ask.answer_prompt(text), true, PromptSender::Answer);
        if let Some(session) = self.sessions.borrow().get(id)
            && let Some(reader) = &session.reader
        {
            reader.scroll_to_bottom();
        }
        self.refresh_asks_of(id);
    }

    /// Sends the answers that waited for their agent, one per turn.
    pub(super) fn deliver_answers(&self) {
        let now = now_millis();
        let ready = self
            .sessions
            .borrow()
            .values()
            .filter_map(|session| {
                let record = &session.record;
                let ask = open_asks(&record.asks).find(|ask| ask.answer.is_some())?;
                // One that has just started may not read what is typed yet.
                (has_rested(record, now) && takes_answer(session)).then_some(())?;
                Some((record.id.clone(), ask.id.clone(), ask.answer.clone()?))
            })
            .collect::<Vec<_>>();
        for (id, ask_id, answer) in ready {
            self.send_answer(&id, &ask_id, &answer);
        }
    }

    /// An ask of the session came or went.
    fn refresh_asks_of(&self, id: &str) {
        self.show_park_state(id);
        self.refresh_queue();
    }

    /// Looks up the messages behind the asks that say nothing but their
    /// question, such as those from before agtk kept the context. Also behind the
    /// asks with a part of a message: an older agtk could cut a table in half.
    pub(super) fn backfill_ask_context(&self) {
        let needs_message = |ask: &Ask| {
            let about = ask.context.about.as_deref();
            ask.is_open() && ask.is_found && about.is_none_or(|about| about.starts_with('…'))
        };
        let bare = {
            let sessions = self.sessions.borrow();
            let mut bare = Vec::new();
            for record in sessions.values().map(|session| &session.record) {
                let provider = AgentProvider::from_kind(record.kind);
                let Some((provider, conversation)) = provider.zip(record.conversation_id.as_ref())
                else {
                    continue;
                };
                for ask in record.asks.iter().filter(|ask| needs_message(ask)) {
                    bare.push((
                        record.id.clone(),
                        provider,
                        conversation.clone(),
                        ask.clone(),
                    ));
                }
            }
            bare
        };
        if bare.is_empty() {
            return;
        }
        let discovery = self.provider_discovery();
        self.run_slow(
            move || {
                Ok(bare
                    .into_iter()
                    .filter_map(|(id, provider, conversation, ask)| {
                        let message = discovery
                            .message_that_asked(provider, &conversation, &ask.title, ask.at)
                            .ok()??;
                        Some((id, ask.id, ask::end_of_message(&message)?))
                    })
                    .collect::<Vec<_>>())
            },
            move |workspace, result| {
                for (id, ask_id, about) in result.unwrap_or_default() {
                    let Some(mut record) = workspace.record_of(&id) else {
                        continue;
                    };
                    let mut asks = record.asks.iter_mut();
                    if let Some(ask) = asks.find(|ask| ask.id == ask_id && needs_message(ask)) {
                        ask.context.about = Some(about);
                        workspace.save_turn(record);
                        workspace.refresh_asks_of(&id);
                    }
                }
            },
        );
    }

    /// The user, or an agent that supervises this one, wrote to the agent.
    pub(super) fn note_reply(&self, id: &str) {
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        let answered = match unanswered(&record.asks).collect::<Vec<_>>().as_slice() {
            [ask] => Some(ask.id.clone()),
            _ => None,
        };
        if !ask::note_reply(&mut record.asks, now_millis()) {
            return;
        }
        if let Some(session) = self.sessions.borrow().get(id) {
            session.prompt_watch.note_answered(answered);
        }
        self.save_turn(record);
        self.show_park_state(id);
        self.refresh_queue();
    }

    /// The user settled the ask without a message.
    fn close_ask(&self, id: &str, ask_id: &str) {
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        if ask::close(&mut record.asks, &[ask_id.to_owned()], now_millis()) > 0 {
            self.save_turn(record);
            self.refresh_asks_of(id);
        }
    }

    /// The user settled all that the session asks. Its row in the project list
    /// does not show the asks apart.
    pub(super) fn close_all_asks(&self, id: &str) {
        let Some(record) = self.record_of(id) else {
            return;
        };
        for ask in open_asks(&record.asks) {
            self.close_ask(id, &ask.id);
        }
    }

    fn choose_ask_day(&self, parent: &impl IsA<gtk::Widget>, id: &str, ask_id: &str) {
        let workspace = self.clone();
        let (id, ask_id) = (id.to_owned(), ask_id.to_owned());
        self.choose_day(parent, "Show it again on this day", move |until| {
            let Some(mut record) = workspace.record_of(&id) else {
                return;
            };
            let Some(ask) = record.asks.iter_mut().find(|ask| ask.id == ask_id) else {
                return;
            };
            ask.put_off_until = Some(until);
            workspace.save_turn(record);
            workspace.show_park_state(&id);
            workspace.refresh_queue();
        });
    }

    /// What the row of an ask shows changes its key, so that the list draws it
    /// again.
    pub(super) fn ask_row_digest(&self, id: &str, ask_id: &str) -> u64 {
        let mut hasher = DefaultHasher::new();
        if let Some((record, ask)) = self.find_ask(id, ask_id) {
            (&ask.title, ask.at, &ask.context.about, &record.name).hash(&mut hasher);
            record.project_root.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn find_ask(&self, id: &str, ask_id: &str) -> Option<(SessionRecord, Ask)> {
        let record = self.record_of(id)?;
        let ask = record.asks.iter().find(|ask| ask.id == ask_id)?.clone();
        Some((record, ask))
    }

    /// The row of an ask in the Queue view.
    pub(super) fn ask_row(&self, id: &str, ask_id: &str) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        let Some((record, ask)) = self.find_ask(id, ask_id) else {
            return row;
        };
        let target = target_of(id, ask_id);
        row.set_widget_name(&format!("{ROW_PREFIX}{target}"));
        row.set_focus_on_click(false);
        row.add_css_class("ask-row");
        let tooltip = match &ask.context.about {
            Some(about) => format!("{}\n\n{}", ask.title, truncated(about)),
            None => ask.title.clone(),
        };
        row.set_tooltip_text(Some(&tooltip));
        let kind = provider_icons::session_icon(record.kind, &record.program);
        kind.set_valign(gtk::Align::Center);
        kind.set_margin_end(8);
        let title = gtk::Label::builder()
            .label(&ask.title)
            .xalign(0.0)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title.add_css_class("session-title");
        let caption = gtk::Label::builder()
            .label(ask_caption(&record))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let age_label = gtk::Label::new(None);
        age_label.add_css_class("numeric");
        age_label.set_tooltip_text(Some("How long it has waited"));
        let below = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for label in [&caption, &age_label] {
            label.add_css_class("caption");
            label.add_css_class("dim-label");
            below.append(label);
        }
        queue_ui::refresh_age_label(&age_label, ask.at);
        let lines = gtk::Box::new(gtk::Orientation::Vertical, 2);
        lines.set_valign(gtk::Align::Center);
        lines.append(&title);
        lines.append(&below);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        content.add_css_class("session-row");
        content.append(&kind);
        content.append(&lines);
        let actions = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&ask_menu(id, &target))
            .valign(gtk::Align::Center)
            .tooltip_text("Ask actions")
            .build();
        actions.add_css_class("flat");
        actions.add_css_class("session-actions");
        content.append(&actions);
        row.set_child(Some(&content));
        menus::open_menu_on_right_click(&row, &actions);
        self.enable_session_drag(&row, id);
        self.asks.rows.borrow_mut().insert(
            (id.to_owned(), ask_id.to_owned()),
            AskRow {
                row: row.clone(),
                age_label,
                since: ask.at,
            },
        );
        row
    }

    /// Forgets the rows that this window no longer lists.
    pub(super) fn drop_ask_rows(&self) {
        self.asks
            .rows
            .borrow_mut()
            .retain(|_, row| row.row.parent().is_some());
    }

    /// Follows a click on a row of the list, which is a session's or an ask's.
    pub(super) fn activate_sidebar_row(&self, name: &str) {
        let key = name.strip_prefix(ROW_PREFIX).and_then(parse_target);
        let Some((id, ask_id)) = key else {
            self.asks.shown.take();
            self.activate_session(name);
            return;
        };
        let title = self.find_ask(&id, &ask_id).map(|(_, ask)| ask.title);
        // Also over a message the user has begun: that waits under it.
        let folds = &self.asks.panel.folds;
        folds.borrow_mut().insert(ask_id.clone(), false);
        self.asks.shown.replace(Some((id.clone(), ask_id)));
        self.activate_session(&id);
        self.refresh_ask_panel();
        if let (Some(session), Some(title)) = (self.sessions.borrow().get(&id), title)
            && let Some(reader) = &session.reader
        {
            reader.show_ask(&title);
        }
        // Whoever goes to an ask is there to answer it.
        let panel = &self.asks.panel;
        if panel.root.is_visible() {
            panel.answer.grab_focus();
        }
    }

    /// Goes to an ask in its session, such as from the board.
    pub(super) fn show_ask(&self, id: &str, ask_id: &str) {
        self.activate_sidebar_row(&format!("{ROW_PREFIX}{}", target_of(id, ask_id)));
        self.window_rebuild_sidebar();
    }

    /// The row to highlight for the session: its own, or that of its ask when
    /// the user came by that or it has no other.
    pub(super) fn listed_row_of(&self, id: &str) -> Option<gtk::ListBoxRow> {
        let own = self.session_row(id).map(|row| row.row);
        let rows = self.asks.rows.borrow();
        let shown = self.asks.shown.borrow();
        if let Some(row) = shown
            .as_ref()
            .filter(|(session, _)| session == id)
            .and_then(|key| rows.get(key))
        {
            return Some(row.row.clone());
        }
        if own.as_ref().is_some_and(|row| row.parent().is_some()) {
            return own;
        }
        rows.iter()
            .filter(|((session, _), _)| session == id)
            .min_by_key(|(_, row)| row.since)
            .map(|(_, row)| row.row.clone())
            .or(own)
    }

    fn turn_ask_page(&self, forward: bool) {
        let Some(face) = self.asks.panel.drawn.borrow().clone() else {
            return;
        };
        let facts = self.queue_facts().remove(&face.session).unwrap_or_default();
        let Some(record) = self.record_of(&face.session) else {
            return;
        };
        let ids = panel_asks(&record, facts)
            .map(|ask| ask.id.clone())
            .collect::<Vec<_>>();
        let next = if forward {
            face.index + 1
        } else {
            face.index.saturating_sub(1)
        };
        if let Some(ask_id) = ids.get(next) {
            self.asks
                .shown
                .replace(Some((face.session, ask_id.clone())));
            // Its row stands out in the list too.
            self.window_rebuild_sidebar();
            self.refresh_ask_panel();
        }
    }

    /// Collapses the ask in the panel to its title, so that the session's own
    /// box shows again, or opens it.
    fn toggle_ask(&self) {
        let panel = &self.asks.panel;
        let Some((id, ask_id)) = self.asks.drawn_key() else {
            return;
        };
        let is_folded = !panel.is_folded(&ask_id);
        panel.folds.borrow_mut().insert(ask_id, is_folded);
        self.refresh_ask_panel();
        if is_folded {
            self.focus_input_of(&id);
        } else {
            panel.answer.grab_focus();
        }
    }

    /// Follows the handle on the panel's top edge. That moves along with the edge,
    /// so `offset` is how far the pointer is from where the edge is now.
    fn drag_ask_height(&self, offset: f64) {
        let panel = &self.asks.panel;
        let now = panel.scrolled.height();
        let around = panel.root.height() - now;
        let room = self.stack.height() - around - MIN_VIEW_HEIGHT;
        let height = (now - offset.round() as i32)
            .min(room)
            .max(MIN_CONTEXT_HEIGHT);
        self.ask_height.set(height);
        panel.scrolled.set_max_content_height(height);
    }

    fn focus_input_of(&self, id: &str) {
        if let Some(session) = self.sessions.borrow().get(id) {
            reader_ui::focus_session_input(&session.terminal);
        }
    }

    /// Shows the asks of the session in view where the user types into it, or
    /// takes the panel away.
    pub(super) fn refresh_ask_panel(&self) {
        let face = self.ask_in_view();
        let place = face.as_ref().and_then(|face| self.place_for(face));
        let panel = &self.asks.panel;
        // The keyboard would be nowhere when what has it goes away.
        let focus = gtk::prelude::GtkWindowExt::focus(&self.window);
        let covered = place.as_ref().filter(|place| place.is_open);
        let covered = covered.and_then(|place| place.reader.as_ref());
        let has_keyboard = focus.is_some_and(|focus| {
            focus.is_ancestor(&panel.answer_row)
                || covered.is_some_and(|reader| focus == *reader.composer())
        });
        let is_open = place.as_ref().is_some_and(|place| place.is_open);
        let has_changed = *panel.drawn.borrow() != face;
        if has_changed {
            self.show_ask_face(face);
        }
        let has_moved = self.move_ask_panel(place);
        if !has_keyboard || !(has_changed || has_moved) {
            return;
        }
        if is_open {
            panel.answer.grab_focus();
        } else if let Some(id) = self.selected_session_id() {
            self.focus_input_of(&id);
        }
    }

    /// Where the panel goes: in the reader right above the message box, whose
    /// place it takes while it is open, and else under the terminal, which has an
    /// input of its own.
    fn place_for(&self, face: &Face) -> Option<Place> {
        let panel = &self.asks.panel;
        let sessions = self.sessions.borrow();
        let session = sessions.get(&face.session)?;
        let reader = session.reader.clone().filter(reader_ui::Reader::is_shown);
        // A message the user has begun stays in sight.
        if let Some(reader) = &reader
            && reader.has_draft()
            && !panel.covers(reader)
        {
            let mut folds = panel.folds.borrow_mut();
            folds.entry(face.ask.id.clone()).or_insert(true);
        }
        let is_open = !panel.is_folded(&face.ask.id);
        let has_answers = !face.ask.context.answers().is_empty() || face.review.is_some();
        let (slot, view) = match &reader {
            Some(reader) => (reader.ask_slot(), reader.conversation().clone().upcast()),
            None => (&session.ask_slot, session.ask_slot.prev_sibling()?),
        };
        Some(Place {
            slot: slot.clone(),
            view,
            is_open,
            suggestions: session
                .suggestions
                .clone()
                .filter(|_| is_open && has_answers),
            reader,
        })
    }

    /// Returns whether anything is in another place now.
    fn move_ask_panel(&self, place: Option<Place>) -> bool {
        let panel = &self.asks.panel;
        let before = panel.place.replace(place.clone());
        let slot = place.as_ref().map(|place| &place.slot);
        let has_moved = before.as_ref().map(|place| &place.slot) != slot;
        let is_open = place.as_ref().is_some_and(|place| place.is_open);
        let was_open = before.as_ref().is_some_and(|place| place.is_open);
        // What it covers now gets covered again below, all within a frame.
        if let Some(before) = &before {
            before.view.set_height_request(-1);
            if let Some(reader) = before.reader.as_ref().filter(|_| has_moved || !is_open) {
                reader.uncover_composer(&panel.answer);
            }
            if let Some(suggestions) = &before.suggestions {
                suggestions.set_covered(false);
            }
        }
        if has_moved {
            // Its session can have closed, or moved to another window with it.
            if let Some(slot) = panel.root.parent().and_downcast::<gtk::Box>() {
                slot.remove(&panel.root);
            }
            if let Some(slot) = slot {
                slot.append(&panel.root);
            }
        }
        panel.set_open(is_open);
        let height = self.ask_height.get();
        panel.scrolled.set_max_content_height(height);
        if let Some(place) = &place {
            // Also when the window got lower since the user set the height.
            let least = if is_open { MIN_VIEW_HEIGHT } else { -1 };
            place.view.set_height_request(least);
            if let Some(reader) = place.reader.as_ref().filter(|_| is_open) {
                reader.cover_composer(&panel.answer, &panel.fold);
            }
            if let Some(suggestions) = &place.suggestions {
                suggestions.set_covered(true);
            }
        }
        has_moved || is_open != was_open
    }

    /// Fills the panel with another ask, or with what changed in this one.
    fn show_ask_face(&self, face: Option<Face>) {
        let panel = &self.asks.panel;
        let is_same_ask = {
            let drawn = panel.drawn.borrow();
            let shown = |face: &Face| {
                let page = face.review.as_ref().map(|review| review.index);
                (face.ask.clone(), page)
            };
            drawn.as_ref().map(shown) == face.as_ref().map(shown)
        };
        if !is_same_ask {
            panel.changed_at.set(Some(Instant::now()));
        }
        if let Some(face) = &face {
            self.draw_ask(face);
        }
        panel.root.set_visible(face.is_some());
        let key = |face: &Option<Face>| {
            let face = face.as_ref()?;
            Some((face.session.clone(), face.draft_key()))
        };
        let now = key(&face);
        let before = key(&panel.drawn.replace(face));
        if now != before {
            panel.load_draft();
        }
    }

    fn ask_in_view(&self) -> Option<Face> {
        let id = self
            .selected_session_id()
            .filter(|id| self.stack.visible_child_name().as_deref() == Some(id))?;
        let facts = self.queue_facts().remove(&id).unwrap_or_default();
        let sessions = self.sessions.borrow();
        let record = &sessions.get(&id)?.record;
        let asks = panel_asks(record, facts).collect::<Vec<_>>();
        let shown = self.asks.shown.borrow();
        let index = shown
            .as_ref()
            .filter(|(session, _)| *session == id)
            .and_then(|(_, ask_id)| asks.iter().position(|ask| ask.id == *ask_id))
            .unwrap_or(0);
        let ask = (*asks.get(index)?).clone();
        let waiting = sessions
            .values()
            .filter(|session| {
                let mark = session.record.turn_mark.as_ref();
                let report = mark.and_then(|mark| mark.report.as_ref());
                report.is_some_and(|report| report.session_id.as_deref() == Some(id.as_str()))
            })
            .map(|session| session.record.name.clone())
            .collect::<BTreeSet<_>>();
        let mut caption = format!("{} · asked at {}", ask_caption(record), asked_at(ask.at));
        if is_for_manager(&ask, facts) {
            let manager = record.started_by.as_deref().and_then(|id| sessions.get(id));
            if let Some(manager) = manager {
                caption.push_str(&format!(" · for {}", manager.record.name));
            }
        }
        if let Some(until) = ask.put_off_until.filter(|until| *until > facts.now) {
            caption.push_str(&format!(" · put off until {}", park_ui::day_name(until)));
        }
        let review = self.asks.panel.review.face(&ask);
        Some(Face {
            session: id,
            ask,
            index,
            count: asks.len(),
            caption,
            waiting: waiting.into_iter().collect(),
            review,
        })
    }

    fn draw_ask(&self, face: &Face) {
        let panel = &self.asks.panel;
        let ask = &face.ask;
        panel.title.set_text(&ask.title);
        panel.caption.set_text(&face.caption);
        panel.pages.set_visible(face.count > 1);
        panel
            .page
            .set_text(&format!("{} of {}", face.index + 1, face.count));
        panel.earlier.set_sensitive(face.index > 0);
        panel.later.set_sensitive(face.index + 1 < face.count);
        while let Some(child) = panel.context.first_child() {
            panel.context.remove(&child);
        }
        let parts = match &face.review {
            Some(review) => self.review_widgets(face, review),
            None => self.ask_context_widgets(&face.session, ask),
        };
        for part in parts {
            panel.context.append(&part);
        }
        let (label, tooltip) = if face.review.is_some() {
            ("Close", "Close this review, without posting what is left")
        } else {
            (
                "Answered",
                "Close this ask without a message, such as when you answered it elsewhere",
            )
        };
        panel.answered.set_label(label);
        panel.answered.set_tooltip_text(Some(tooltip));
        panel.send.set_tooltip_text(Some(if face.review.is_some() {
            "Send this to the agent"
        } else {
            "Send this answer to the agent, and close the ask"
        }));
        if !face.waiting.is_empty() {
            let names = gtk::Label::builder()
                .label(name_list(&face.waiting))
                .xalign(0.0)
                .wrap(true)
                .build();
            panel
                .context
                .append(&section("These sessions wait for this one", &names));
        }
        self.draw_suggested_answers(face);
        panel.scrolled.vadjustment().set_value(0.0);
    }

    /// The buttons with the answers the agent suggests.
    fn draw_suggested_answers(&self, face: &Face) {
        let panel = &self.asks.panel;
        while let Some(child) = panel.suggested.first_child() {
            panel.suggested.remove(&child);
        }
        if let Some(review) = &face.review {
            self.draw_review_buttons(face, review);
            return;
        }
        let answers = face.ask.context.answers();
        panel.suggested.set_visible(!answers.is_empty());
        panel.hint.set_text(if answers.is_empty() {
            ANSWER_HINT
        } else {
            REMARK_HINT
        });
        for answer in answers {
            let label = gtk::Label::builder()
                .label(&answer.text)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .build();
            let button = gtk::Button::builder()
                .child(&label)
                // The keyboard stays where the user types.
                .focus_on_click(false)
                .build();
            button.add_css_class("ask-suggested");
            let mut tooltip = String::new();
            if answer.is_advised {
                button.add_css_class("suggested-action");
                tooltip.push_str("The agent advises this. ");
            }
            tooltip.push_str("Click to send, Ctrl+click to edit first");
            button.set_tooltip_text(Some(&tooltip));
            button.update_property(&[gtk::accessible::Property::Label(&format!(
                "Answer: {}",
                answer.text
            ))]);
            let workspace = self.clone();
            let (session, ask_id) = (face.session.clone(), face.ask.id.clone());
            button.connect_clicked(move |button| {
                workspace.pick_answer(&session, &ask_id, &answer.text, is_control_held(button));
            });
            panel.suggested.append(&button);
        }
    }

    /// The parts of an ask's context, for the panel and for a card on the board.
    pub(super) fn ask_context_widgets(&self, session: &str, ask: &Ask) -> Vec<gtk::Widget> {
        let text = |markdown: &str| {
            let workspace = self.clone();
            reader_ui::message_widget(markdown, move |href| workspace.open_pr_link(href))
        };
        let context = &ask.context;
        let mut parts = Vec::<gtk::Widget>::new();
        if ask.is_found && context.about.is_some() {
            let note = gtk::Label::builder()
                .label("The agent wrote no context for this. This is how its message ended:")
                .xalign(0.0)
                .wrap(true)
                .build();
            note.add_css_class("caption");
            note.add_css_class("dim-label");
            parts.push(note.upcast());
        }
        if let Some(about) = &context.about {
            parts.push(text(about));
        }
        if let Some(advice) = &context.advice {
            parts.push(section("Advice", &text(advice)).upcast());
        }
        for answer in context.answers() {
            if let Some(result) = &answer.result {
                let name = format!("If you answer “{}”", answer.text);
                parts.push(section(&name, &text(result)).upcast());
            }
        }
        if !context.links.is_empty() {
            let links = adw::WrapBox::builder()
                .child_spacing(6)
                .line_spacing(4)
                .build();
            for link in &context.links {
                let button = gtk::Button::with_label(&link.label);
                button.add_css_class("flat");
                button.add_css_class("ask-link");
                button.set_tooltip_text(Some(&link.url));
                let workspace = self.clone();
                let (session, url) = (session.to_owned(), link.url.clone());
                button.connect_clicked(move |_| workspace.open_ask_link(&session, &url));
                links.append(&button);
            }
            parts.push(section("Look at", &links).upcast());
        }
        if !context.tickets.is_empty() {
            let tickets = gtk::Label::builder()
                .label(context.tickets.join(", "))
                .xalign(0.0)
                .wrap(true)
                .selectable(true)
                .focus_on_click(false)
                .build();
            parts.push(section("Tickets", &tickets).upcast());
        }
        parts
    }

    fn open_ask_link(&self, session: &str, url: &str) {
        if url.starts_with('/') {
            let path = PathBuf::from(url);
            if path.exists() {
                self.open_file_from_session(Some(session.to_owned()), path, None, None);
            } else {
                self.show_error(&format!("{url} does not exist"));
            }
        } else {
            self.open_pr_link(url);
        }
    }

    /// The rows of asks and the panel, for UI tests.
    pub(super) fn ask_nodes(&self) -> Vec<UiNode> {
        let rows = self.asks.rows.borrow();
        let mut keys = rows.keys().cloned().collect::<Vec<_>>();
        keys.sort();
        let selected = self.list.selected_row();
        let mut nodes = keys
            .iter()
            .filter_map(|key| {
                let row = &rows.get(key)?.row;
                let (record, ask) = self.find_ask(&key.0, &key.1)?;
                Some(UiNode {
                    id: format!("ask-row-{}", target_of(&key.0, &key.1)),
                    role: "listitem".to_owned(),
                    label: Some(format!("{} | {}", ask.title, ask_caption(&record))),
                    is_visible: row.is_mapped(),
                    is_enabled: row.is_sensitive(),
                    is_selected: selected.as_ref() == Some(row),
                    bounds: widget_bounds(row, &self.window),
                    children: Vec::new(),
                })
            })
            .collect::<Vec<_>>();
        let panel = &self.asks.panel;
        let drawn = panel.drawn.borrow();
        let button = |id: &str, button: &gtk::Button| UiNode {
            id: id.to_owned(),
            role: "button".to_owned(),
            label: button.label().map(String::from),
            is_visible: button.is_mapped(),
            is_enabled: button.is_sensitive(),
            is_selected: false,
            bounds: widget_bounds(button, &self.window),
            children: Vec::new(),
        };
        let part = |id: &str, part: &gtk::Widget| UiNode {
            id: id.to_owned(),
            role: "group".to_owned(),
            label: None,
            is_visible: part.is_mapped(),
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(part, &self.window),
            children: Vec::new(),
        };
        let suggested = std::iter::successors(panel.suggested.first_child(), |button| {
            button.next_sibling()
        })
        .filter_map(|button| button.downcast::<gtk::Button>().ok())
        .enumerate()
        .map(|(index, widget)| UiNode {
            label: widget
                .child()
                .and_downcast::<gtk::Label>()
                .map(|label| label.text().into()),
            ..button(&format!("ask-suggested-{}", index + 1), &widget)
        });
        let suggested = suggested.collect::<Vec<_>>();
        nodes.push(UiNode {
            id: "ask-panel".to_owned(),
            role: "region".to_owned(),
            label: drawn.as_ref().map(|face| {
                format!(
                    "{} | {} | {} of {}",
                    face.ask.title,
                    face.caption,
                    face.index + 1,
                    face.count
                )
            }),
            is_visible: panel.root.is_mapped(),
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(&panel.root, &self.window),
            children: vec![
                part("ask-handle", panel.handle.upcast_ref()),
                part("ask-context", panel.scrolled.upcast_ref()),
                button("ask-fold", &panel.fold),
                UiNode {
                    id: "ask-answer".to_owned(),
                    role: "textbox".to_owned(),
                    label: Some(panel.answer_text()),
                    is_visible: panel.answer.is_mapped(),
                    is_enabled: panel.answer.is_sensitive(),
                    is_selected: panel.answer.is_focus(),
                    bounds: widget_bounds(&panel.answer, &self.window),
                    children: Vec::new(),
                },
                button("ask-send", &panel.send),
                button("ask-earlier", &panel.earlier),
                button("ask-later", &panel.later),
                button("ask-put-off", &panel.put_off),
                button("ask-answered", &panel.answered),
            ]
            .into_iter()
            .chain(suggested)
            .chain(self.review_nodes())
            .collect(),
        });
        nodes
    }
}

impl AskViews {
    /// The ask in the panel.
    fn drawn_key(&self) -> Option<AskKey> {
        let drawn = self.panel.drawn.borrow();
        drawn
            .as_ref()
            .map(|face| (face.session.clone(), face.ask.id.clone()))
    }
}

/// The ask that follows `answered` in `asks`, which has the order of Your Turn.
/// Those of the same session go first. After the last it starts over.
fn next_ask<'a>(asks: &'a [AskKey], answered: &AskKey) -> Option<&'a AskKey> {
    let index = asks.iter().position(|ask| ask == answered);
    let (before, after) = asks.split_at(index.map_or(0, |index| index + 1));
    let others = || after.iter().chain(before).filter(|ask| *ask != answered);
    others()
        .find(|(session, _)| *session == answered.0)
        .or_else(|| others().next())
}

/// What the panel goes through: also what is put off or for a manager, as the
/// user went to the session to see how it stands.
pub(super) fn panel_asks(
    record: &SessionRecord,
    facts: QueueFacts,
) -> impl Iterator<Item = &Ask> + '_ {
    let is_first = move |ask: &&Ask| !is_for_manager(ask, facts) && !ask.is_put_off(facts.now);
    asked(record)
        .filter(is_first)
        .chain(asked(record).filter(move |ask| !is_first(ask)))
}

/// The project and the agent, under the title of an ask.
pub(super) fn ask_caption(record: &SessionRecord) -> String {
    let project = record
        .project_root
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str());
    match project.filter(|project| *project != record.name) {
        Some(project) => format!("{project} · {}", record.name),
        None => record.name.clone(),
    }
}

fn ask_menu(id: &str, target: &str) -> gio::Menu {
    let menu = gio::Menu::new();
    let ask = gio::Menu::new();
    ask.append_item(&menus::targeted_item(
        "Mark as Answered",
        "win.ask-answered",
        target,
    ));
    ask.append_item(&menus::targeted_item(
        "Put Off Until…",
        "win.ask-put-off",
        target,
    ));
    menu.append_section(None, &ask);
    let session = gio::Menu::new();
    session.append_item(&menus::targeted_item(
        "Park Session",
        "win.session-park",
        id,
    ));
    session.append_item(&menus::targeted_item(
        "Close Session",
        "win.session-close",
        id,
    ));
    menu.append_section(None, &session);
    menu
}

fn name_list(names: &[String]) -> String {
    if names.len() <= MAX_WAITING_NAMES {
        return names.join(", ");
    }
    format!(
        "{} and {} more",
        names[..MAX_WAITING_NAMES].join(", "),
        names.len() - MAX_WAITING_NAMES
    )
}

fn truncated(text: &str) -> String {
    crate::text::truncate_chars(text, 400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persist::TurnMark;

    fn asking(state: SessionState, titles: &[&str]) -> SessionRecord {
        let mut record = SessionRecord {
            kind: SessionKind::Claude,
            state,
            state_changed_at: 100,
            ..SessionRecord::discovered("claude-1", PathBuf::from("/unused"))
        };
        for (index, title) in titles.iter().enumerate() {
            let change = AskChange {
                title: Some((*title).to_owned()),
                about: Some("Why".to_owned()),
                ..AskChange::default()
            };
            ask::add(&mut record.asks, change, false, 50 + index as u64);
        }
        record
    }

    fn titles(record: &SessionRecord, facts: QueueFacts) -> Vec<&str> {
        user_asks(record, facts)
            .map(|ask| ask.title.as_str())
            .collect()
    }

    #[test]
    fn an_ask_stands_while_the_agent_works_on_something_else() {
        let facts = QueueFacts::default();
        assert_eq!(titles(&asking(SessionState::Busy, &["A?"]), facts), ["A?"]);
        // The turn that asks it goes on.
        let mut record = asking(SessionState::Busy, &["A?", "B?"]);
        record.state_changed_at = 51;
        assert_eq!(titles(&record, facts), ["A?", "B?"]);
        // agtk found it, and its context is there at the end of the turn.
        record.asks[1].is_found = true;
        assert_eq!(titles(&record, facts), ["A?"]);
        // The user has just replied to it.
        record.state_changed_at = 100;
        ask::note_reply(&mut record.asks, 100);
        assert!(titles(&record, facts).is_empty());
        record.state = SessionState::Ready;
        assert_eq!(titles(&record, facts), ["A?", "B?"]);
    }

    #[test]
    fn an_agent_with_a_manager_asks_that_one_unless_the_user_was_there() {
        let mut record = asking(SessionState::Ready, &["A?", "B?"]);
        record.asks[1].to_user = true;
        let managed = QueueFacts {
            has_manager: true,
            ..QueueFacts::default()
        };
        assert_eq!(titles(&record, managed), ["B?"]);
        let for_manager = manager_asks(&record, managed).map(|ask| ask.title.as_str());
        assert_eq!(for_manager.collect::<Vec<_>>(), ["A?"]);
        // The manager is closed or parked.
        assert_eq!(titles(&record, QueueFacts::default()), ["A?", "B?"]);
    }

    #[test]
    fn what_the_user_put_off_parked_or_handed_over_is_quiet() {
        let mut record = asking(SessionState::Idle, &["A?", "B?"]);
        record.asks[0].put_off_until = Some(500);
        let at = |now| QueueFacts {
            now,
            ..QueueFacts::default()
        };
        assert_eq!(titles(&record, at(400)), ["B?"]);
        assert_eq!(titles(&record, at(500)), ["A?", "B?"]);

        record.turn_mark = Some(TurnMark {
            on_others: true,
            at: 50,
            pr_id: None,
            report: None,
            reason: None,
        });
        // Asked after the user handed it over.
        assert_eq!(titles(&record, at(600)), ["B?"]);
        record.turn_mark = None;

        record.parked_at = Some(300);
        record.state = SessionState::Exited;
        assert!(titles(&record, at(600)).is_empty());
        record.parked_by_agent = true;
        assert_eq!(titles(&record, at(600)), ["A?", "B?"]);
    }

    #[test]
    fn an_answered_ask_is_back_only_when_its_agent_stopped_before_it_heard() {
        let facts = QueueFacts::default();
        let mut record = asking(SessionState::Waiting, &["A?", "B?"]);
        record.asks[0].answer = Some("Yes".to_owned());
        assert_eq!(titles(&record, facts), ["B?"]);
        record.state = SessionState::Exited;
        assert_eq!(titles(&record, facts), ["A?", "B?"]);
    }

    #[test]
    fn the_next_ask_is_of_the_same_session_or_else_the_one_below() {
        let key = |session: &str, ask: &str| (session.to_owned(), ask.to_owned());
        let asks = [key("a", "1"), key("b", "1"), key("a", "2"), key("c", "1")];
        for (answered, next) in [
            (key("a", "1"), key("a", "2")),
            (key("a", "2"), key("a", "1")),
            // Not back to the top, which the user may have skipped.
            (key("b", "1"), key("a", "2")),
            (key("c", "1"), key("a", "1")),
            // Put off, so it was not in the list.
            (key("d", "1"), key("a", "1")),
        ] {
            assert_eq!(next_ask(&asks, &answered), Some(&next), "{answered:?}");
        }
        assert_eq!(next_ask(&asks[..1], &asks[0]), None);
        assert_eq!(next_ask(&[], &asks[0]), None);
    }

    #[test]
    fn long_lists_of_names_end_in_a_number() {
        let names = ["a", "b", "c", "d", "e", "f"].map(str::to_owned);
        assert_eq!(name_list(&names[..2]), "a, b");
        assert_eq!(name_list(&names), "a, b, c, d and 2 more");
    }
}
