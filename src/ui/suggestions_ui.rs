//! The row under a Claude or Codex session: two buttons with suggested replies
//! to the agent's last message, and a mark once its work is done.

use std::time::Instant;

use super::turn_end_ui::{DoneMark, PromptSender};
use super::*;
use crate::providers::AgentProvider;
use crate::reply_suggestions::{self, REPLY_COUNT};

/// Whether agents' answers get suggested replies; on unless turned off.
pub(super) const SUGGEST_REPLIES_PREFERENCE: &str = "suggestReplies";
/// How often to look for Ollama while it is not there.
const CHECK_INTERVAL: Duration = Duration::from_secs(60);
/// The agent can finish its turn a moment before its last message is in the log.
const MAX_READS: u8 = 4;

/// What every window shares: one model, asked for one session at a time.
pub(super) struct SuggestionState {
    enabled: Cell<bool>,
    available: Cell<bool>,
    checked_at: Cell<Option<Instant>>,
    /// A check or a request runs on a worker thread.
    in_flight: Cell<bool>,
}

impl Default for SuggestionState {
    fn default() -> Self {
        Self {
            enabled: Cell::new(true),
            available: Cell::default(),
            checked_at: Cell::default(),
            in_flight: Cell::default(),
        }
    }
}

impl SuggestionState {
    pub(super) fn is_enabled(&self) -> bool {
        self.enabled.get()
    }
}

/// The row at the bottom of one session's page.
#[derive(Clone)]
pub(super) struct Suggestions(Rc<Inner>);

struct Inner {
    root: adw::Clamp,
    /// Says that the work is done, with a button that closes the session.
    done: gtk::Box,
    done_label: gtk::Label,
    mark: Cell<DoneMark>,
    /// The model takes the agent's last message for the end of its work.
    looks_done: Cell<bool>,
    /// A model is there to suggest replies, so the row keeps its room.
    has_model: Cell<bool>,
    /// Switches between the buttons and nothing, at the same height: the
    /// terminal above must not resize each time the agent finishes.
    stack: gtk::Stack,
    buttons: [(gtk::Button, gtk::Label); REPLY_COUNT],
    replies: RefCell<Vec<String>>,
    /// The conversation whose last turn has been dealt with.
    asked: RefCell<Option<String>>,
    reads: Cell<u8>,
    /// Bumped when the agent starts again, so late replies are dropped.
    generation: Cell<u64>,
    typed_in_terminal: Cell<bool>,
    typed_in_reader: Cell<bool>,
    /// The panel of an ask is open and has answers of its own.
    covered: Cell<bool>,
}

impl Suggestions {
    fn new() -> Self {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.set_homogeneous(true);
        let buttons = std::array::from_fn(|_| {
            let label = gtk::Label::new(None);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            let button = gtk::Button::builder()
                .child(&label)
                // The keyboard stays where the user types.
                .focus_on_click(false)
                .build();
            button.add_css_class("suggested-reply");
            row.append(&button);
            (button, label)
        });
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(
            &gtk::Box::new(gtk::Orientation::Horizontal, 0),
            Some("none"),
        );
        stack.add_named(&row, Some("replies"));
        stack.set_hexpand(true);
        let done = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        done.set_visible(false);
        let contents = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        contents.append(&done);
        contents.append(&stack);
        let root = adw::Clamp::builder()
            .child(&contents)
            .visible(false)
            .build();
        root.add_css_class("suggested-replies");
        Self(Rc::new(Inner {
            root,
            done,
            done_label: gtk::Label::new(None),
            mark: Cell::default(),
            looks_done: Cell::default(),
            has_model: Cell::default(),
            stack,
            buttons,
            replies: RefCell::default(),
            asked: RefCell::default(),
            reads: Cell::default(),
            generation: Cell::default(),
            typed_in_terminal: Cell::default(),
            typed_in_reader: Cell::default(),
            covered: Cell::default(),
        }))
    }

    /// Keeps the row as wide as the reader above it, at the reader's text size.
    pub(super) fn set_text_size(&self, size: u8) {
        reader_ui::fit_column(&self.0.root, size);
    }

    /// Fills in the mark for finished work.
    fn build_done_mark(&self, close: impl Fn() + 'static) {
        self.0.done_label.add_css_class("done-mark");
        let button = gtk::Button::builder()
            .label("Close")
            .tooltip_text("Close this session; Resume Session brings its conversation back")
            .focus_on_click(false)
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("suggested-reply");
        button.update_property(&[gtk::accessible::Property::Label(
            "Close this finished session",
        )]);
        button.connect_clicked(move |_| close());
        self.0.done.append(&self.0.done_label);
        self.0.done.append(&button);
    }

    /// Shows or hides the mark. Without a model the row is only there for it.
    pub(super) fn set_done(&self, mark: DoneMark) {
        if self.0.mark.replace(mark) != mark {
            self.sync_done();
        }
    }

    fn set_looks_done(&self, looks_done: bool) {
        if self.0.looks_done.replace(looks_done) != looks_done {
            self.sync_done();
        }
    }

    fn sync_done(&self) {
        let shown = match self.0.mark.get() {
            DoneMark::Reported => Some(("✓ Done", "The agent reported that its work is done")),
            DoneMark::Possible if self.0.looks_done.get() => Some((
                "~ Looks done",
                "A guess from the agent's last message; the agent did not report it",
            )),
            DoneMark::Possible | DoneMark::No => None,
        };
        if let Some((text, tooltip)) = shown {
            self.0.done_label.set_text(text);
            self.0.done_label.set_tooltip_text(Some(tooltip));
            if self.0.mark.get() == DoneMark::Reported {
                self.0.done_label.remove_css_class("done-guess");
            } else {
                self.0.done_label.add_css_class("done-guess");
            }
        }
        self.0.done.set_visible(shown.is_some());
        self.sync_room();
    }

    fn set_has_model(&self, has_model: bool) {
        self.0.has_model.set(has_model);
        self.sync_room();
    }

    fn sync_room(&self) {
        let has_use = self.0.has_model.get() || self.0.done.get_visible();
        self.0.root.set_visible(has_use && !self.0.covered.get());
    }

    /// Gives the row the background of the reader while that is what shows.
    fn blend_with(&self, reader_page: &gtk::Stack) {
        let root = self.0.root.downgrade();
        let blend = move |page: &gtk::Stack| {
            let Some(root) = root.upgrade() else {
                return;
            };
            if page.visible_child_name().as_deref() == Some("reader") {
                root.add_css_class("under-reader");
            } else {
                root.remove_css_class("under-reader");
            }
        };
        blend(reader_page);
        reader_page.connect_visible_child_name_notify(blend);
    }

    /// Forgets the replies to the turn before.
    fn clear(&self) {
        self.0.generation.set(self.0.generation.get() + 1);
        self.0.replies.borrow_mut().clear();
        self.0.asked.replace(None);
        self.0.reads.set(0);
        self.0.typed_in_terminal.set(false);
        self.set_looks_done(false);
        self.sync();
    }

    fn set_replies(&self, replies: Vec<String>) {
        for (index, (button, label)) in self.0.buttons.iter().enumerate() {
            let reply = replies.get(index);
            button.set_visible(reply.is_some());
            if let Some(reply) = reply {
                label.set_text(reply);
                button.set_tooltip_text(Some(&format!(
                    "{reply}\n\nClick to send, Ctrl+click to edit first"
                )));
                button.update_property(&[gtk::accessible::Property::Label(&format!(
                    "Reply: {reply}"
                ))]);
            }
        }
        self.0.replies.replace(replies);
        self.sync();
    }

    /// The replies make way for what the user types.
    fn sync(&self) {
        let shown = !self.0.replies.borrow().is_empty()
            && !self.0.typed_in_terminal.get()
            && !self.0.typed_in_reader.get();
        self.0
            .stack
            .set_visible_child_name(if shown { "replies" } else { "none" });
    }

    pub(super) fn set_typed_in_terminal(&self, typed: bool) {
        if self.0.typed_in_terminal.replace(typed) != typed {
            self.sync();
        }
    }

    /// Takes the row away, and gives it back. The panel comes and goes with it,
    /// so the terminal resizes only once.
    pub(super) fn set_covered(&self, covered: bool) {
        if self.0.covered.replace(covered) != covered {
            self.sync_room();
        }
    }

    pub(super) fn set_state(&self, state: SessionState) {
        if !awaits_reply(state) {
            self.clear();
        }
    }
}

/// Whether the user holds Ctrl, such as during a click.
pub(super) fn is_control_held(widget: &impl IsA<gtk::Widget>) -> bool {
    let seat = widget.display().default_seat();
    seat.and_then(|seat| seat.keyboard())
        .is_some_and(|keyboard| {
            keyboard
                .modifier_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
        })
}

fn awaits_reply(state: SessionState) -> bool {
    matches!(state, SessionState::Ready | SessionState::Idle)
}

impl Workspace {
    /// Puts a row for suggested replies under an agent session's page.
    pub(super) fn page_with_suggestions(
        &self,
        page: &gtk::Widget,
        reader: Option<&reader_ui::Reader>,
        id: &str,
    ) -> (gtk::Widget, Suggestions) {
        let suggestions = Suggestions::new();
        suggestions.set_text_size(self.appearance.borrow().reader_size());
        for (index, (button, _)) in suggestions.0.buttons.iter().enumerate() {
            let workspace = self.clone();
            let id = id.to_owned();
            button.connect_clicked(move |button| {
                workspace.use_suggestion(&id, index, is_control_held(button));
            });
        }
        if let Some(reader) = reader {
            suggestions.blend_with(reader.page());
            let typed = Rc::downgrade(&suggestions.0);
            reader.composer().buffer().connect_changed(move |buffer| {
                if let Some(inner) = typed.upgrade() {
                    inner.typed_in_reader.set(buffer.char_count() > 0);
                    Suggestions(inner).sync();
                }
            });
        }
        let with_row = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.set_vexpand(true);
        with_row.append(page);
        with_row.append(&suggestions.0.root);
        let workspace = self.clone();
        let close_id = id.to_owned();
        suggestions.build_done_mark(move || workspace.close_session(&close_id));
        suggestions
            .set_has_model(self.suggestions.enabled.get() && self.suggestions.available.get());
        (with_row.upcast(), suggestions)
    }

    /// Sends a suggested reply, or types it for the user to change first.
    fn use_suggestion(&self, id: &str, index: usize, edit: bool) {
        let found = self.sessions.borrow().get(id).and_then(|session| {
            let suggestions = session.suggestions.as_ref()?;
            let reply = suggestions.0.replies.borrow().get(index).cloned()?;
            // Only a waiting prompt takes a reply: a menu would act on the keys.
            awaits_reply(session.record.state).then(|| (reply, session.terminal.clone()))
        });
        let Some((reply, terminal)) = found else {
            return;
        };
        if !edit {
            self.send_session_input(id, &reply, true, PromptSender::User);
            return;
        }
        match reader_ui::visible_input(&terminal) {
            Some(input) => input.buffer().insert_at_cursor(&reply),
            None => terminal.paste_text(&reply),
        }
        reader_ui::focus_session_input(&terminal);
    }

    pub(super) fn load_suggest_replies(&self, enabled: bool) {
        self.suggestions.enabled.set(enabled);
        self.sync_suggestion_rows();
    }

    pub(super) fn set_suggest_replies(&self, enabled: bool) {
        if self.suggestions.enabled.get() == enabled {
            return;
        }
        // Look for Ollama right away, so the choice has a visible effect.
        self.suggestions.checked_at.set(None);
        self.load_suggest_replies(enabled);
        self.save_preference(SUGGEST_REPLIES_PREFERENCE, serde_json::json!(enabled));
    }

    /// The rows take up room only while there is a model to fill them.
    fn sync_suggestion_rows(&self) {
        let enabled = self.suggestions.enabled.get();
        let shown = enabled && self.suggestions.available.get();
        for session in self.sessions.borrow().values() {
            if let Some(suggestions) = &session.suggestions {
                suggestions.set_has_model(shown);
                if !shown {
                    suggestions.clear();
                }
            }
        }
        for window in self.all_windows() {
            window.preferences.show_suggest_replies(enabled);
        }
    }

    /// Asks for replies to the finished turn of a session that is on screen.
    pub(super) fn refresh_suggestions(&self) {
        let state = &self.suggestions;
        if !state.enabled.get() || state.in_flight.get() {
            return;
        }
        if !state.available.get() {
            self.look_for_suggestion_model();
            return;
        }
        let next = self.sessions.borrow().values().find_map(|session| {
            let suggestions = session.suggestions.as_ref()?;
            let provider = AgentProvider::from_kind(session.record.kind)?;
            let conversation = session.record.conversation_id.clone()?;
            (awaits_reply(session.record.state)
                && suggestions.0.stack.is_mapped()
                && !suggestions.0.covered.get()
                && suggestions.0.asked.borrow().as_ref() != Some(&conversation))
            .then(|| (suggestions.clone(), provider, conversation))
        });
        let Some((suggestions, provider, conversation)) = next else {
            return;
        };
        // The conversation can change without a turn, as after /clear.
        suggestions.set_replies(Vec::new());
        suggestions.set_looks_done(false);
        // No guess where the agent told, or where agtk knows better.
        let can_guess = suggestions.0.mark.get() == DoneMark::Possible;
        state.in_flight.set(true);
        let generation = suggestions.0.generation.get();
        let discovery = self.provider_discovery();
        let id = conversation.clone();
        let work = gio::spawn_blocking(move || {
            let turn = discovery.last_turn(provider, &id).ok().flatten()?;
            let replies = reply_suggestions::suggest(&turn).map_err(|error| error.to_string());
            Some((turn, replies))
        });
        let workspace = self.clone();
        glib::spawn_future_local(async move {
            let result = work.await;
            let inner = &suggestions.0;
            let mut answered = None;
            match result {
                // The agent went on meanwhile.
                _ if inner.generation.get() != generation => {}
                Ok(None) if inner.reads.get() + 1 < MAX_READS => {
                    inner.reads.set(inner.reads.get() + 1);
                }
                Ok(Some((turn, Ok(replies)))) => {
                    inner.asked.replace(Some(conversation));
                    inner.reads.set(0);
                    suggestions.set_replies(replies);
                    answered = can_guess.then_some(turn);
                }
                Ok(Some((_, Err(error)))) => {
                    eprintln!("agtk: no suggested replies: {error}");
                    inner.asked.replace(Some(conversation));
                    // Ollama may have stopped; a check tells.
                    workspace.suggestions.checked_at.set(None);
                    workspace.look_for_suggestion_model();
                    return;
                }
                Ok(None) | Err(_) => {
                    inner.asked.replace(Some(conversation));
                    inner.reads.set(0);
                }
            }
            // After the replies, which should not wait for it.
            if let Some(turn) = answered {
                let looks_done = gio::spawn_blocking(move || {
                    reply_suggestions::looks_done(&turn).unwrap_or(false)
                })
                .await
                .unwrap_or(false);
                if inner.generation.get() == generation {
                    suggestions.set_looks_done(looks_done);
                }
            }
            workspace.suggestions.in_flight.set(false);
        });
    }

    fn look_for_suggestion_model(&self) {
        let state = &self.suggestions;
        if state
            .checked_at
            .get()
            .is_some_and(|at| at.elapsed() < CHECK_INTERVAL)
        {
            return;
        }
        state.checked_at.set(Some(Instant::now()));
        state.in_flight.set(true);
        let workspace = self.clone();
        glib::spawn_future_local(async move {
            let available = gio::spawn_blocking(reply_suggestions::is_available)
                .await
                .unwrap_or(false);
            workspace.suggestions.in_flight.set(false);
            if workspace.suggestions.available.replace(available) != available {
                workspace.sync_suggestion_rows();
            }
        });
    }
}
