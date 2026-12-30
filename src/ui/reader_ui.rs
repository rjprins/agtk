//! The reader view of a Claude session: its transcript as prose in the UI
//! font, your prompts set apart, and tool work folded away. The Claude TUI
//! keeps running underneath; the composer types into it.

use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gdk_pixbuf, pango};
use serde_json::Value;
use vte::prelude::*;

use super::rewind_ui::{Edited, ResendError};
use super::turn_end_ui::PromptSender;
use super::{SessionState, Workspace, emacs_keys, widget_bounds};
use crate::control::{CreateSessionParams, SessionKind, UiNode};
use crate::file_links::{self, FileLink};
use crate::providers::DiscoveryRoots;
use crate::reader::markdown::{self, Alignment, FileHref, MdBlock, MdItem};
use crate::reader::rewind::Target;
use crate::reader::transcript::{self, Block, Image, Step, ToolCall, Transcript, block_of_ask};
use crate::reader::{find_claude_transcript, prompt_history};

const POLL_INTERVAL: Duration = Duration::from_millis(400);
/// How often to look for a transcript that does not exist yet.
const LOOKUP_INTERVAL: Duration = Duration::from_secs(2);
/// Blocks rendered when a conversation opens; older ones wait behind a button.
const INITIAL_BLOCKS: usize = 120;
/// The room left above a prompt brought to the top of the view.
const PROMPT_ROOM: f64 = 20.0;
/// How long a copy button shows its check mark.
const COPIED_FEEDBACK: Duration = Duration::from_millis(1500);
const MAX_OUTPUT_LINES: usize = 120;
const MAX_OUTPUT_CHARS: usize = 8_000;
/// The largest an image in a prompt shows, in logical pixels.
const PROMPT_IMAGE_SIZE: (i32, i32) = (420, 300);
/// The largest a pasted image shows in the composer.
const ATTACHMENT_SIZE: (i32, i32) = (140, 80);
const READER_STACK_NAME: &str = "agtk-reader-stack";
/// The room for text in the reader's column, per point of the reader's text
/// size: about 110 characters. The column gets there in a window with room to
/// spare, and starts to keep margins from the second width on.
const LINE_WIDTH: f64 = 820.0 / 14.0;
const TIGHT_LINE_WIDTH: f64 = 600.0 / 14.0;
/// What the style sheet pads the column with, left and right together.
const COLUMN_PADDING: f64 = 40.0;
/// Claude sessions show their reader rather than their terminal, in every window.
pub(super) const READER_VIEW_PREFERENCE: &str = "readerView";

thread_local! {
    /// Every reader, so code that focuses a session's terminal can find the box
    /// to focus instead.
    static READERS: RefCell<Vec<Weak<Inner>>> = const { RefCell::new(Vec::new()) };
    /// Whether tool activity is hidden entirely; shared by every reader.
    static HIDE_ACTIVITY: Cell<bool> = const { Cell::new(false) };
}

/// Makes a column as wide as the reader's at this text size, so larger text
/// takes from the margins rather than from the characters on a line.
pub(super) fn fit_column(clamp: &adw::Clamp, reader_size: u8) {
    let (maximum, threshold) = column_widths(reader_size);
    clamp.set_maximum_size(maximum);
    clamp.set_tightening_threshold(threshold);
}

/// The widest the reader's column gets, and the width up to which it takes all
/// there is.
fn column_widths(reader_size: u8) -> (i32, i32) {
    let width = |line: f64| (line * f64::from(reader_size) + COLUMN_PADDING).round() as i32;
    (width(LINE_WIDTH), width(TIGHT_LINE_WIDTH))
}

/// The box to type in of the reader that shows in place of `terminal`, if one
/// does: its composer, or the box of the ask that covers it.
pub(super) fn visible_input(terminal: &vte::Terminal) -> Option<gtk::TextView> {
    terminal
        .ancestor(gtk::Stack::static_type())
        .and_downcast::<gtk::Stack>()
        .filter(|stack| {
            stack.widget_name() == READER_STACK_NAME
                && stack.visible_child_name().as_deref() == Some("reader")
        })
        .and_then(|stack| {
            READERS.with_borrow_mut(|readers| {
                readers.retain(|reader| reader.strong_count() > 0);
                readers
                    .iter()
                    .filter_map(Weak::upgrade)
                    .find(|reader| reader.stack == stack)
            })
        })
        .map(|reader| match reader.cover.borrow().as_ref() {
            Some(cover) => cover.answer.clone(),
            None => reader.composer.clone(),
        })
}

/// Focuses where you type into a session: the reader's box while the reader
/// shows, else the terminal.
pub(super) fn focus_session_input(terminal: &vte::Terminal) {
    match visible_input(terminal) {
        Some(input) => {
            input.grab_focus();
        }
        None => {
            terminal.grab_focus();
        }
    }
}

type Callback = Box<dyn Fn()>;
type TextCallback = Box<dyn Fn(&str)>;
/// Takes a link's href, and whether Ctrl was held.
type LinkCallback = Box<dyn Fn(&str, bool)>;
/// Makes the links in a label work; kept by the parts that are built when unfolded.
type LabelLinks = Rc<dyn Fn(&gtk::Label)>;

#[derive(Default)]
struct Callbacks {
    conversation: Option<Box<dyn Fn() -> Option<String>>>,
    /// The directory Claude was started in, which its prompt history goes by.
    project: Option<Box<dyn Fn() -> Option<PathBuf>>>,
    submit: Option<TextCallback>,
    resend: Option<Box<dyn Fn(Edited)>>,
    run_command: Option<TextCallback>,
    /// Where paths in the conversation are looked up.
    file_bases: Option<Box<dyn Fn() -> Vec<PathBuf>>>,
    /// Follows a clicked link; files go to Emacs when the flag is set.
    open_link: Option<LinkCallback>,
    show_error: Option<TextCallback>,
    paste_image: Option<Callback>,
    interrupt: Option<Callback>,
    new_conversation: Option<Callback>,
    show_terminal: Option<Callback>,
}

#[derive(Default)]
struct Follow {
    conversation_id: Option<String>,
    path: Option<PathBuf>,
    looked_up_at: Option<Instant>,
    offset: u64,
    /// None while a read runs on a worker thread.
    transcript: Option<Transcript>,
    /// Bumped when the conversation changes, so a read for the old one is dropped.
    generation: u64,
}

/// An earlier prompt that is being edited in the composer.
struct Edit {
    id: String,
    images: Vec<Image>,
    /// What the composer held before.
    draft: String,
    /// Claude is going back to it.
    sending: bool,
}

/// Earlier prompts brought back into the composer with Up and Down.
struct Recall {
    /// Newest first.
    prompts: Vec<String>,
    /// How far back the composer is: 1 shows the newest prompt.
    back: usize,
    /// What the composer held before.
    draft: String,
}

struct Rendered {
    block: Block,
    widget: gtk::Widget,
    activity: Option<Activity>,
}

#[derive(Clone)]
struct Activity {
    expander: gtk::Expander,
    summary: gtk::Label,
    list: gtk::Box,
    steps: Rc<RefCell<Vec<Step>>>,
}

/// What an open ask puts in the place of the composer.
#[derive(Clone)]
struct Cover {
    answer: gtk::TextView,
    /// Gives the composer its place back.
    fold: gtk::Button,
}

struct Inner {
    stack: gtk::Stack,
    root: gtk::Box,
    /// The conversation with the button that returns to its end.
    body: gtk::Overlay,
    scrolled: gtk::ScrolledWindow,
    to_bottom: gtk::Button,
    to_bottom_reveal: gtk::Revealer,
    previous_prompt: gtk::Button,
    next_prompt: gtk::Button,
    column: gtk::Box,
    /// What keeps the conversation and the message box to the column's width.
    clamps: [adw::Clamp; 2],
    earlier: gtk::Button,
    empty: adw::StatusPage,
    status: gtk::Box,
    status_spinner: adw::Spinner,
    status_label: gtk::Label,
    status_terminal: gtk::Button,
    /// Messages that Claude has not taken yet, above the composer.
    queue: gtk::Box,
    /// Right above the composer, for the panel of an ask.
    ask_slot: gtk::Box,
    /// The composer with the buttons next to it.
    input_row: gtk::Box,
    cover: RefCell<Option<Cover>>,
    composer: gtk::TextView,
    /// The pasted images that go with the next message.
    attachments: gtk::Box,
    edit_banner: gtk::Box,
    edit_label: gtk::Label,
    edit_cancel: gtk::Button,
    edit: RefCell<Option<Edit>>,
    recall: RefCell<Option<Recall>>,
    /// Keeps the end of a prompt brought back with Down in view while the
    /// composer resizes to it; any key ends it.
    composer_to_end: Cell<bool>,
    state: Cell<SessionState>,
    new_conversation: gtk::Button,
    hide_activity: gtk::ToggleButton,
    base_dir: Option<PathBuf>,
    claude_config_dir: PathBuf,
    callbacks: RefCell<Callbacks>,
    follow: RefCell<Follow>,
    rendered: RefCell<Vec<Rendered>>,
    /// Index of the first block shown; earlier ones are behind `earlier`.
    first_shown: Cell<usize>,
    /// Whether the view keeps up with what Claude adds: it is at the end, or
    /// held where your latest message reaches the top.
    keeping_up: Cell<bool>,
    /// Keeping up put the view at your latest message, and you have not
    /// scrolled since, so it stays with that message as the layout shifts.
    held: Cell<bool>,
    /// The reader came into view while keeping up, so what came in meanwhile
    /// opens at your latest message rather than at the end. Your own
    /// scrolling, or a look at the transcript that finds nothing new, ends it.
    arrived: Cell<bool>,
    /// Whether the view is moving itself, rather than being scrolled by you.
    scrolling_itself: Cell<bool>,
    scroll_queued: Cell<bool>,
    /// Whether the prompt buttons are due to be brought up to date.
    nav_queued: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    /// Whether Ctrl was held at the last click in the conversation.
    ctrl_click: Cell<bool>,
    /// Whether GTK followed a link at the last click.
    link_followed: Cell<bool>,
}

/// Whether Claude takes a command now, rather than after its turn or a dialog.
fn idle(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Running | SessionState::Ready | SessionState::Idle
    )
}

/// Whether the end is in view, give or take a line or two.
fn at_bottom(adjustment: &gtk::Adjustment) -> bool {
    adjustment.value() + adjustment.page_size() >= adjustment.upper() - 48.0
}

/// Where the view goes to keep up with what Claude adds, and whether it is
/// held there: towards the end, but no further than `reply_stop`, which shows
/// your latest message with the start of the reply. A view you took past that
/// stop yourself goes on to the end, unless `hold` keeps it at the stop: you
/// just arrived, or it was held there and only the layout moved.
fn catch_up_target(value: f64, end: f64, reply_stop: Option<f64>, hold: bool) -> (f64, bool) {
    match reply_stop {
        Some(stop) if hold || value <= stop + 1.0 => (stop.min(end), true),
        _ => (end, false),
    }
}

/// The scroll position that brings a message at `top` to the top of the view.
/// One taller than half the view shows its end halfway down instead, so the
/// start of the reply below it still comes into view.
fn message_stop(top: f64, height: f64, page: f64) -> f64 {
    (top - PROMPT_ROOM).max(top + height - page / 2.0)
}

/// A Claude session's page: its terminal and the reader, one showing at a time.
#[derive(Clone)]
pub(super) struct Reader(Rc<Inner>);

impl Reader {
    pub(super) fn new(terminal_page: &gtk::Widget, base_dir: Option<PathBuf>, show: bool) -> Self {
        let stack = gtk::Stack::new();
        stack.set_widget_name(READER_STACK_NAME);
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.add_named(terminal_page, Some("terminal"));

        let column = gtk::Box::new(gtk::Orientation::Vertical, 14);
        column.add_css_class("reader-column");
        let earlier = gtk::Button::with_label("Show earlier messages");
        earlier.add_css_class("flat");
        earlier.set_halign(gtk::Align::Center);
        earlier.set_visible(false);
        column.append(&earlier);
        let clamp = adw::Clamp::builder().child(&column).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        scrolled.add_css_class("reader-scroll");
        // In the right margin: back and forth between your prompts, and back
        // to the end. Clicking them leaves the keyboard focus in the composer.
        let nav_button = |icon: &str, tooltip: &str| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .focus_on_click(false)
                .build();
            button.add_css_class("circular");
            button.add_css_class("reader-nav-button");
            button
        };
        let previous_prompt = nav_button("go-up-symbolic", "Go to your previous prompt");
        let next_prompt = nav_button("go-down-symbolic", "Go to your next prompt, or the end");
        let to_bottom = nav_button("go-bottom-symbolic", "Scroll to the end");
        // It keeps its place while hidden, so the buttons above never move
        // under the pointer.
        let to_bottom_reveal = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::Crossfade)
            .child(&to_bottom)
            .build();
        let nav = gtk::Box::new(gtk::Orientation::Vertical, 8);
        nav.add_css_class("reader-nav");
        nav.set_halign(gtk::Align::End);
        nav.set_valign(gtk::Align::End);
        nav.append(&previous_prompt);
        nav.append(&next_prompt);
        nav.append(&to_bottom_reveal);
        let body = gtk::Overlay::builder().child(&scrolled).build();
        body.add_overlay(&nav);

        let empty = adw::StatusPage::builder()
            .icon_name("view-paged-symbolic")
            .title("No conversation yet")
            .description("The transcript appears here once Claude starts the conversation. Anything Claude asks before that shows in the terminal.")
            .vexpand(true)
            .build();
        let empty_terminal = gtk::Button::with_label("Show Terminal");
        empty_terminal.add_css_class("pill");
        empty_terminal.set_halign(gtk::Align::Center);
        empty.set_child(Some(&empty_terminal));

        let status = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        status.add_css_class("reader-status");
        let status_spinner = adw::Spinner::new();
        let status_label = gtk::Label::new(None);
        status_label.set_xalign(0.0);
        status_label.set_hexpand(true);
        status_label.set_ellipsize(pango::EllipsizeMode::End);
        let status_terminal = gtk::Button::with_label("Open Terminal");
        status_terminal.add_css_class("suggested-action");
        status_terminal.add_css_class("pill");
        status.append(&status_spinner);
        status.append(&status_label);
        status.append(&status_terminal);
        status.set_visible(false);

        let composer = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(10)
            .bottom_margin(10)
            .left_margin(12)
            .right_margin(12)
            .build();
        composer.add_css_class("reader-composer");
        let placeholder = gtk::Label::new(Some(
            "Message Claude: Enter sends, Shift+Enter adds a line, Esc interrupts",
        ));
        placeholder.add_css_class("dim-label");
        placeholder.set_halign(gtk::Align::Start);
        placeholder.set_valign(gtk::Align::Start);
        placeholder.set_margin_start(14);
        placeholder.set_margin_top(10);
        placeholder.set_can_target(false);
        let composer_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(220)
            .child(&composer)
            .build();
        let composer_overlay = gtk::Overlay::new();
        composer_overlay.set_child(Some(&composer_scroll));
        composer_overlay.add_overlay(&placeholder);
        let attachments = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        attachments.add_css_class("reader-attachments");
        attachments.set_visible(false);
        let composer_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
        composer_frame.add_css_class("reader-composer-frame");
        composer_frame.set_hexpand(true);
        let edit_banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        edit_banner.add_css_class("reader-edit-banner");
        edit_banner.set_visible(false);
        let edit_label = gtk::Label::new(None);
        edit_label.set_hexpand(true);
        edit_label.set_xalign(0.0);
        edit_label.set_wrap(true);
        let edit_cancel = gtk::Button::with_label("Cancel");
        edit_cancel.add_css_class("flat");
        edit_cancel.set_valign(gtk::Align::Center);
        edit_banner.append(&edit_label);
        edit_banner.append(&edit_cancel);
        composer_frame.append(&edit_banner);
        composer_frame.append(&attachments);
        composer_frame.append(&composer_overlay);
        let buffer = composer.buffer();
        buffer.connect_changed(move |buffer| placeholder.set_visible(buffer.char_count() == 0));

        // Clicking it leaves the keyboard focus in the composer, for the first message.
        let new_conversation = gtk::Button::builder()
            .icon_name("document-new-symbolic")
            .tooltip_text("New conversation (/clear)")
            .valign(gtk::Align::End)
            .focus_on_click(false)
            .build();
        new_conversation.add_css_class("flat");
        let hide_activity = gtk::ToggleButton::builder()
            .icon_name("view-conceal-symbolic")
            .tooltip_text("Hide tool activity")
            .valign(gtk::Align::End)
            .active(HIDE_ACTIVITY.get())
            .build();
        hide_activity.add_css_class("flat");
        let input_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        input_row.add_css_class("reader-input-row");
        input_row.append(&composer_frame);
        input_row.append(&new_conversation);
        input_row.append(&hide_activity);
        let queue = gtk::Box::new(gtk::Orientation::Vertical, 6);
        queue.add_css_class("reader-queue");
        queue.set_visible(false);
        let input = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let ask_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        input.append(&queue);
        input.append(&ask_slot);
        input.append(&input_row);
        let input_clamp = adw::Clamp::builder().child(&input).build();

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("reader");
        root.append(&body);
        root.append(&empty);
        root.append(&status);
        root.append(&input_clamp);
        body.set_visible(false);
        stack.add_named(&root, Some("reader"));
        stack.set_visible_child_name(if show { "reader" } else { "terminal" });

        let reader = Self(Rc::new(Inner {
            stack,
            root,
            body,
            scrolled,
            to_bottom,
            to_bottom_reveal,
            previous_prompt,
            next_prompt,
            column,
            clamps: [clamp, input_clamp],
            earlier,
            empty,
            status,
            status_spinner,
            status_label,
            status_terminal,
            queue,
            ask_slot,
            input_row,
            cover: RefCell::default(),
            composer,
            attachments,
            edit_banner,
            edit_label,
            edit_cancel,
            edit: RefCell::default(),
            recall: RefCell::default(),
            composer_to_end: Cell::new(false),
            state: Cell::new(SessionState::Running),
            new_conversation,
            hide_activity,
            base_dir,
            claude_config_dir: DiscoveryRoots::from_environment().claude_config_dir,
            callbacks: RefCell::default(),
            follow: RefCell::new(Follow {
                transcript: Some(Transcript::default()),
                ..Follow::default()
            }),
            rendered: RefCell::default(),
            first_shown: Cell::new(0),
            keeping_up: Cell::new(true),
            held: Cell::new(false),
            arrived: Cell::new(false),
            scrolling_itself: Cell::new(false),
            scroll_queued: Cell::new(false),
            nav_queued: Cell::new(false),
            timer: RefCell::default(),
            ctrl_click: Cell::new(false),
            link_followed: Cell::new(false),
        }));
        READERS.with_borrow_mut(|readers| readers.push(Rc::downgrade(&reader.0)));
        reader.connect_signals(&empty_terminal);
        reader
    }

    /// Fits the column to the text size, which the style sheet sets.
    pub(super) fn set_text_size(&self, size: u8) {
        for clamp in &self.0.clamps {
            fit_column(clamp, size);
        }
    }

    fn connect_signals(&self, empty_terminal: &gtk::Button) {
        let weak = Rc::downgrade(&self.0);
        let show_terminal = move || {
            if let Some(inner) = weak.upgrade()
                && let Some(callback) = inner.callbacks.borrow().show_terminal.as_ref()
            {
                callback();
            }
        };
        let show = show_terminal.clone();
        empty_terminal.connect_clicked(move |_| show());
        self.0
            .status_terminal
            .connect_clicked(move |_| show_terminal());

        self.connect_link_clicks();

        // Follow the transcript only while the reader is on screen.
        let weak = Rc::downgrade(&self.0);
        self.0.root.connect_map(move |_| {
            if let Some(inner) = weak.upgrade() {
                inner.arrived.set(inner.keeping_up.get());
                Reader(inner).start_following();
            }
        });
        let weak = Rc::downgrade(&self.0);
        self.0.root.connect_unmap(move |_| {
            if let Some(inner) = weak.upgrade()
                && let Some(timer) = inner.timer.borrow_mut().take()
            {
                timer.remove();
            }
        });

        let adjustment = self.0.scrolled.vadjustment();
        let weak = Rc::downgrade(&self.0);
        adjustment.connect_value_changed(move |adjustment| {
            if let Some(inner) = weak.upgrade() {
                // You scrolled: where you left the view decides what comes next.
                if !inner.scrolling_itself.get() {
                    inner.arrived.set(false);
                    inner.held.set(false);
                }
                inner
                    .keeping_up
                    .set(inner.held.get() || at_bottom(adjustment));
                Reader(inner).queue_prompt_nav();
            }
        });
        let weak = Rc::downgrade(&self.0);
        // The adjustment changes while GTK lays the view out; moving it then
        // leaves the viewport where it was, so scroll once layout is done.
        adjustment.connect_changed(move |adjustment| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            Reader(inner.clone()).queue_prompt_nav();
            // Folding something away can bring the end into view without a scroll.
            if at_bottom(adjustment) {
                inner.keeping_up.set(true);
            }
            if !inner.keeping_up.get() || inner.scroll_queued.replace(true) {
                return;
            }
            let weak = Rc::downgrade(&inner);
            glib::idle_add_local_once(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.scroll_queued.set(false);
                    if inner.keeping_up.get() {
                        Reader(inner).catch_up();
                    }
                }
            });
        });

        let weak = Rc::downgrade(&self.0);
        self.0.to_bottom.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).scroll_to_bottom();
            }
        });
        let weak = Rc::downgrade(&self.0);
        self.0.previous_prompt.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).go_to_prompt(true);
            }
        });
        let weak = Rc::downgrade(&self.0);
        self.0.next_prompt.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).go_to_prompt(false);
            }
        });

        let weak = Rc::downgrade(&self.0);
        self.0.earlier.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).show_all_blocks();
            }
        });

        let weak = Rc::downgrade(&self.0);
        self.0.new_conversation.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).start_new_conversation();
            }
        });

        let weak = Rc::downgrade(&self.0);
        self.0.hide_activity.connect_toggled(move |toggle| {
            HIDE_ACTIVITY.set(toggle.is_active());
            if let Some(inner) = weak.upgrade() {
                Reader(inner).apply_activity_visibility();
            }
        });

        // An input method uses Enter and Escape itself while it composes.
        let composing = Rc::new(Cell::new(false));
        let preedit = composing.clone();
        self.0
            .composer
            .connect_preedit_changed(move |_, text| preedit.set(!text.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.0);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(inner) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            if composing.get() {
                return glib::Propagation::Proceed;
            }
            inner.composer_to_end.set(false);
            let plain = !modifiers.intersects(gtk::accelerator_get_default_mod_mask());
            match key {
                gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter if plain => {
                    Reader(inner).submit();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Escape if plain && inner.edit.borrow().is_some() => {
                    Reader(inner).cancel_edit();
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Escape if plain => {
                    if let Some(callback) = inner.callbacks.borrow().interrupt.as_ref() {
                        callback();
                    }
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Up | gtk::gdk::Key::KP_Up
                    if plain && Reader(inner.clone()).recall(true) =>
                {
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Down | gtk::gdk::Key::KP_Down
                    if plain && Reader(inner.clone()).recall(false) =>
                {
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        self.0.composer.add_controller(keys);
        emacs_keys::install(&self.0.composer);

        // The composer grows to a prompt brought back only after the text view
        // has laid it out, so the end is scrolled to as its size changes.
        if let Some(adjustment) = self.0.composer.vadjustment() {
            let weak = Rc::downgrade(&self.0);
            adjustment.connect_changed(move |adjustment| {
                if weak
                    .upgrade()
                    .is_some_and(|inner| inner.composer_to_end.get())
                {
                    adjustment.set_value(adjustment.upper() - adjustment.page_size());
                }
            });
        }

        let weak = Rc::downgrade(&self.0);
        self.0.edit_cancel.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).cancel_edit();
            }
        });

        // A text view pastes only text.
        let weak = Rc::downgrade(&self.0);
        self.0.composer.connect_paste_clipboard(move |composer| {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let formats = composer.clipboard().formats();
            let has = |kind: &str| {
                formats
                    .mime_types()
                    .iter()
                    .any(|mime_type| mime_type.starts_with(kind))
            };
            if has("image/") && !has("text/plain") {
                composer.stop_signal_emission_by_name("paste-clipboard");
                Reader(inner).paste_image();
            }
        });
    }

    /// Has Claude's terminal take the image from the clipboard, and shows it
    /// above the message it will go with.
    fn paste_image(&self) {
        let inner = &self.0;
        // Going back uses the terminal's input, so an edit keeps its images here
        // until then.
        let editing = inner.edit.borrow().as_ref().map(|edit| edit.id.clone());
        if editing.is_none()
            && let Some(callback) = inner.callbacks.borrow().paste_image.as_ref()
        {
            callback();
        }
        let slot = self.add_attachment();
        if editing.is_none() {
            slot.set_tooltip_text(Some(
                "Goes with your next message. To remove it, open the terminal.",
            ));
        }
        let weak = Rc::downgrade(inner);
        inner
            .composer
            .clipboard()
            .read_texture_async(None::<&gio::Cancellable>, move |texture| {
                let Some(texture) = texture.ok().flatten() else {
                    return;
                };
                slot.set_child(Some(&thumbnail(&texture, ATTACHMENT_SIZE)));
                if let Some(inner) = weak.upgrade()
                    && let Some(edit) = inner.edit.borrow_mut().as_mut()
                    && editing.as_ref() == Some(&edit.id)
                {
                    edit.images
                        .push(Image::from(&texture.save_to_png_bytes()[..]));
                }
            });
    }

    /// A place for an image above the composer, with an icon until it is read.
    fn add_attachment(&self) -> adw::Bin {
        let slot = adw::Bin::new();
        slot.set_child(Some(&gtk::Image::from_icon_name(
            "image-x-generic-symbolic",
        )));
        self.0.attachments.append(&slot);
        self.0.attachments.set_visible(true);
        slot
    }

    fn show_error(&self, message: &str) {
        if let Some(callback) = self.0.callbacks.borrow().show_error.as_ref() {
            callback(message);
        }
    }

    fn composer_text(&self) -> String {
        let buffer = self.0.composer.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .into()
    }

    /// Brings back the prompt before the one in the composer, or with `older`
    /// false the one after it, as Up and Down do in Claude's terminal. They
    /// do so only from the composer's first or last line, so they still move
    /// within a longer message. The prompts are Claude's history for the
    /// project, this conversation's first; past the newest is the draft.
    /// Returns whether the composer changed.
    fn recall(&self, older: bool) -> bool {
        let inner = &self.0;
        if inner.edit.borrow().is_some() {
            return false;
        }
        let composer = &inner.composer;
        let buffer = composer.buffer();
        let cursor = buffer.iter_at_mark(&buffer.get_insert());
        let edge = if older {
            buffer.start_iter()
        } else {
            buffer.end_iter()
        };
        // Characters on one display line share the top of their rectangle.
        if composer.iter_location(&cursor).y() != composer.iter_location(&edge).y() {
            return false;
        }
        let mut recall = inner.recall.borrow_mut();
        if recall.is_none() && older {
            *recall = Some(Recall {
                prompts: self.prompt_history(),
                back: 0,
                draft: self.composer_text(),
            });
        }
        let Some(state) = recall.as_mut() else {
            return false;
        };
        let back = if older {
            state.back + 1
        } else {
            state.back.saturating_sub(1)
        };
        let text = match back {
            0 => Some(state.draft.clone()),
            back => state.prompts.get(back - 1).cloned(),
        };
        // There is no older prompt.
        let Some(text) = text else {
            if state.back == 0 {
                *recall = None;
            }
            return false;
        };
        state.back = back;
        if back == 0 {
            *recall = None;
        }
        drop(recall);
        buffer.set_text(&text);
        // Up leaves the cursor at the top and Down at the bottom, so holding
        // either goes on through the prompts.
        let place = if older {
            buffer.start_iter()
        } else {
            buffer.end_iter()
        };
        buffer.place_cursor(&place);
        inner.composer_to_end.set(!older);
        true
    }

    /// The prompts sent in this session's project, newest first, this
    /// conversation's before the rest.
    fn prompt_history(&self) -> Vec<String> {
        let inner = &self.0;
        let project = inner
            .callbacks
            .borrow()
            .project
            .as_ref()
            .and_then(|project| project());
        let mut projects = project.into_iter().collect::<Vec<_>>();
        // Claude goes by the directory as the system names it.
        if let Some(real) = projects
            .first()
            .and_then(|project| project.canonicalize().ok())
            .filter(|real| !projects.contains(real))
        {
            projects.push(real);
        }
        let conversation = inner.follow.borrow().conversation_id.clone();
        prompt_history::load(&inner.claude_config_dir, &projects, conversation.as_deref())
    }

    /// Puts an earlier prompt in the composer. Claude only goes back to it once
    /// the edited prompt is sent.
    fn start_edit(&self, id: &str, text: &str, images: &[Image]) {
        let inner = &self.0;
        let sending = inner
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.sending);
        if sending {
            return;
        }
        // Another edit may be open; its draft is the one to return to.
        let edit = inner.edit.take();
        if edit.is_some() {
            self.clear_attachments();
        } else if inner.attachments.first_child().is_some() {
            self.show_error("Send the pasted image before you edit an earlier message");
            return;
        }
        let draft = edit.map_or_else(|| self.composer_text(), |edit| edit.draft);
        inner.recall.take();
        for image in images {
            let slot = self.add_attachment();
            if let Some(picture) = picture(image, ATTACHMENT_SIZE) {
                slot.set_child(Some(&picture));
            }
        }
        inner.edit.replace(Some(Edit {
            id: id.to_owned(),
            images: images.to_vec(),
            draft,
            sending: false,
        }));
        inner.composer.buffer().set_text(text);
        inner.edit_label.set_text(
            "Editing an earlier message. Sending it replaces the conversation from there. Files stay as they are.",
        );
        inner.edit_cancel.set_visible(true);
        inner.edit_banner.set_visible(true);
        let cover = inner.cover.borrow().clone();
        if let Some(cover) = cover {
            cover.fold.emit_clicked();
        }
        inner.composer.grab_focus();
    }

    /// Clears Claude's conversation, as `/clear` in the terminal does.
    fn start_new_conversation(&self) {
        if !idle(self.0.state.get()) {
            return;
        }
        self.cancel_edit();
        if self.0.edit.borrow().is_some() {
            return;
        }
        // A pasted image already sits in Claude's input, where `/clear` would join it.
        if self.0.attachments.first_child().is_some() {
            self.show_error("Send the pasted image before you start a new conversation");
            return;
        }
        if let Some(callback) = self.0.callbacks.borrow().new_conversation.as_ref() {
            callback();
        }
        self.0.composer.grab_focus();
    }

    fn cancel_edit(&self) {
        let sending = self
            .0
            .edit
            .borrow()
            .as_ref()
            .is_some_and(|edit| edit.sending);
        if sending {
            return;
        }
        if let Some(edit) = self.end_edit() {
            self.0.composer.buffer().set_text(&edit.draft);
            self.0.composer.grab_focus();
        }
    }

    /// Returns the composer to new messages, leaving its text.
    fn end_edit(&self) -> Option<Edit> {
        let edit = self.0.edit.take()?;
        self.clear_attachments();
        self.0.edit_banner.set_visible(false);
        self.0.composer.set_sensitive(true);
        Some(edit)
    }

    /// Hands the edited prompt over to be sent in place of the original.
    fn submit_edit(&self, text: &str) {
        let inner = &self.0;
        if !idle(inner.state.get()) {
            self.show_error("Claude has to be idle before it can go back to an earlier message");
            return;
        }
        let blocks = inner
            .follow
            .borrow()
            .transcript
            .as_ref()
            .map(Transcript::blocks);
        let (edited, label) = {
            let mut edit = inner.edit.borrow_mut();
            let (Some(edit), Some(blocks)) = (edit.as_mut(), blocks) else {
                return;
            };
            if edit.sending {
                return;
            }
            let mut prompts = blocks
                .into_iter()
                .filter_map(|block| match block {
                    Block::Prompt { id, text, .. } => Some((id, text)),
                    _ => None,
                })
                .skip_while(|(id, _)| *id != edit.id)
                .map(|(_, text)| text);
            let Some(original) = prompts.next() else {
                drop(prompts);
                return;
            };
            edit.sending = true;
            let edited = Edited {
                text: text.to_owned(),
                images: edit.images.clone(),
                original: Target {
                    text: original,
                    later: prompts.collect(),
                },
            };
            (edited, "Taking Claude back to that message")
        };
        inner.edit_label.set_text(label);
        inner.edit_cancel.set_visible(false);
        inner.composer.set_sensitive(false);
        if let Some(callback) = inner.callbacks.borrow().resend.as_ref() {
            callback(edited);
        }
    }

    /// The edited prompt was sent.
    fn edit_sent(&self) {
        self.end_edit();
        self.0.composer.buffer().set_text("");
        self.0.composer.grab_focus();
        self.scroll_to_bottom();
    }

    /// The edited prompt could not be sent. Its text stays in the composer, as
    /// an edit unless Claude already went back.
    fn edit_failed(&self, error: &ResendError) {
        self.show_error(&error.message);
        if error.went_back {
            self.end_edit();
            self.0.composer.grab_focus();
            return;
        }
        if let Some(edit) = self.0.edit.borrow_mut().as_mut() {
            edit.sending = false;
        }
        self.0
            .edit_label
            .set_text("Editing an earlier message. It was not sent.");
        self.0.edit_cancel.set_visible(true);
        self.0.composer.set_sensitive(true);
        self.0.composer.grab_focus();
    }

    /// A message went out from the terminal, with the images pasted so far.
    pub(super) fn message_sent(&self) {
        if self.0.edit.borrow().is_none() {
            self.clear_attachments();
        }
    }

    fn clear_attachments(&self) {
        let attachments = &self.0.attachments;
        while let Some(attachment) = attachments.first_child() {
            attachments.remove(&attachment);
        }
        attachments.set_visible(false);
    }

    /// Holds the reader as "reader" and the terminal as "terminal".
    pub(super) fn page(&self) -> &gtk::Stack {
        &self.0.stack
    }

    /// The reader itself, without the terminal it shares the page with.
    pub(super) fn view(&self) -> &gtk::Box {
        &self.0.root
    }

    pub(super) fn show(&self, reader: bool) {
        self.0
            .stack
            .set_visible_child_name(if reader { "reader" } else { "terminal" });
    }

    pub(super) fn composer(&self) -> &gtk::TextView {
        &self.0.composer
    }

    /// Whether the reader shows, and not the terminal.
    pub(super) fn is_shown(&self) -> bool {
        self.0.stack.visible_child_name().as_deref() == Some("reader")
    }

    /// Whether the user has begun a message, or edits an earlier one.
    pub(super) fn has_draft(&self) -> bool {
        self.0.composer.buffer().char_count() > 0
            || self.0.attachments.first_child().is_some()
            || self.0.edit.borrow().is_some()
    }

    pub(super) fn conversation(&self) -> &gtk::Overlay {
        &self.0.body
    }

    pub(super) fn ask_slot(&self) -> &gtk::Box {
        &self.0.ask_slot
    }

    /// Puts the box of an ask in the place of the composer. `fold` closes it.
    pub(super) fn cover_composer(&self, answer: &gtk::TextView, fold: &gtk::Button) {
        self.0.cover.replace(Some(Cover {
            answer: answer.clone(),
            fold: fold.clone(),
        }));
        self.0.input_row.set_visible(false);
    }

    /// Takes the box of an ask away again, unless that of another window has
    /// taken its place.
    pub(super) fn uncover_composer(&self, answer: &gtk::TextView) {
        let is_covered = |cover: &Cover| cover.answer == *answer;
        if self.0.cover.borrow().as_ref().is_some_and(is_covered) {
            self.0.cover.take();
            self.0.input_row.set_visible(true);
        }
    }

    /// Shows what the session is doing above the composer.
    pub(super) fn set_state(&self, state: SessionState) {
        let inner = &self.0;
        inner.state.set(state);
        let (text, spinning, needs_terminal) = match state {
            SessionState::Busy => ("Claude is working", true, false),
            SessionState::Waiting => ("Claude is waiting for you in the terminal", false, true),
            SessionState::Exited => ("This session has exited", false, false),
            SessionState::Reconnecting => ("Reconnecting", true, false),
            SessionState::Running | SessionState::Ready | SessionState::Idle => ("", false, false),
        };
        inner.new_conversation.set_sensitive(idle(state));
        inner.status.set_visible(!text.is_empty());
        inner.status_label.set_text(text);
        inner.status_spinner.set_visible(spinning);
        inner.status_terminal.set_visible(needs_terminal);
        if needs_terminal {
            inner.status.add_css_class("needs-you");
        } else {
            inner.status.remove_css_class("needs-you");
        }
    }

    fn submit(&self) {
        let buffer = self.0.composer.buffer();
        let text = self.composer_text();
        if text.trim().is_empty() && self.0.attachments.first_child().is_none() {
            return;
        }
        if self.0.edit.borrow().is_some() {
            self.submit_edit(text.trim_end());
            return;
        }
        if let Some(callback) = self.0.callbacks.borrow().submit.as_ref() {
            callback(text.trim_end());
        }
        self.0.recall.take();
        buffer.set_text("");
        self.clear_attachments();
        // Your own message always brings the view to the end.
        self.scroll_to_bottom();
    }

    /// Brings the message in which the agent asked this to the top of the view.
    /// The last message is where the view opens anyway.
    pub(super) fn show_ask(&self, title: &str) {
        let inner = &self.0;
        let stop = {
            let rendered = inner.rendered.borrow();
            let blocks = rendered
                .iter()
                .map(|rendered| rendered.block.clone())
                .collect::<Vec<_>>();
            let Some(index) = block_of_ask(&blocks, title) else {
                return;
            };
            let is_last = !blocks[index + 1..]
                .iter()
                .any(|block| matches!(block, Block::Prose { .. }));
            if is_last {
                return;
            }
            let origin = gtk::graphene::Point::new(0.0, 0.0);
            let Some(point) = rendered[index].widget.compute_point(&inner.column, &origin) else {
                return;
            };
            (f64::from(point.y()) - PROMPT_ROOM).max(0.0)
        };
        inner.scrolled.vadjustment().set_value(stop);
    }

    /// Goes to the end, and keeps up with it from there.
    pub(super) fn scroll_to_bottom(&self) {
        self.0.arrived.set(false);
        self.0.held.set(false);
        self.0.keeping_up.set(true);
        let adjustment = self.0.scrolled.vadjustment();
        adjustment.set_value(adjustment.upper() - adjustment.page_size());
    }

    /// Keeps up with what Claude added, once it is laid out. The view stops
    /// where your latest message reaches the top, so you read Claude's reply
    /// from its start, and stays there as the reply grows.
    fn catch_up(&self) {
        let inner = &self.0;
        let adjustment = inner.scrolled.vadjustment();
        let (target, held) = catch_up_target(
            adjustment.value(),
            adjustment.upper() - adjustment.page_size(),
            self.reply_stop(),
            inner.arrived.get() || inner.held.get(),
        );
        inner.held.set(held);
        inner.scrolling_itself.set(true);
        adjustment.set_value(target);
        inner.scrolling_itself.set(false);
    }

    /// The scroll position that shows your latest message, prompt or slash
    /// command, with the start of Claude's reply below it.
    fn reply_stop(&self) -> Option<f64> {
        let inner = &self.0;
        let rendered = inner.rendered.borrow();
        let message = rendered.iter().rev().find(|rendered| {
            matches!(rendered.block, Block::Prompt { .. } | Block::Command { .. })
        })?;
        let origin = gtk::graphene::Point::new(0.0, 0.0);
        let top = message.widget.compute_point(&inner.column, &origin)?.y();
        let stop = message_stop(
            f64::from(top),
            f64::from(message.widget.height()),
            inner.scrolled.vadjustment().page_size(),
        );
        Some(stop.max(0.0))
    }

    /// Scrolls your previous prompt, or with `earlier` false your next one,
    /// to the top of the view. After the last prompt, the next stop is the end.
    fn go_to_prompt(&self, earlier: bool) {
        if let Some(stop) = self.prompt_stop(earlier) {
            self.0.scrolled.vadjustment().set_value(stop);
        }
    }

    /// Where the view goes for your previous or next prompt, if anywhere.
    fn prompt_stop(&self, earlier: bool) -> Option<f64> {
        let value = self.0.scrolled.vadjustment().value();
        let stops = self.prompt_stops().into_iter();
        // A prompt near the end cannot come all the way up; one already
        // there is not a stop either.
        if earlier {
            stops.filter(|stop| *stop < value - 1.0).reduce(f64::max)
        } else {
            stops.filter(|stop| *stop > value + 1.0).reduce(f64::min)
        }
    }

    /// The scroll positions that bring each of your prompts to the top of the
    /// view, with a little of what came before it. The end is one, so going
    /// on past the last prompt leads back to it. While earlier messages wait
    /// behind their button, the top of the conversation is one too.
    fn prompt_stops(&self) -> Vec<f64> {
        let inner = &self.0;
        let adjustment = inner.scrolled.vadjustment();
        let last = (adjustment.upper() - adjustment.page_size()).max(0.0);
        let mut stops = vec![last];
        if inner.first_shown.get() > 0 {
            stops.push(0.0);
        }
        let origin = gtk::graphene::Point::new(0.0, 0.0);
        for rendered in inner.rendered.borrow().iter() {
            if !matches!(rendered.block, Block::Prompt { .. }) {
                continue;
            }
            // The column moves with the scroll, so this holds wherever the view is.
            if let Some(point) = rendered.widget.compute_point(&inner.column, &origin) {
                stops.push((f64::from(point.y()) - PROMPT_ROOM).clamp(0.0, last));
            }
        }
        stops
    }

    /// Dims the prompt buttons that have nowhere to go, and shows the button
    /// to the end while the end is out of view, once layout is done.
    fn queue_prompt_nav(&self) {
        if self.0.nav_queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(&self.0);
        glib::idle_add_local_once(move || {
            if let Some(inner) = weak.upgrade() {
                inner.nav_queued.set(false);
                let reader = Reader(inner);
                let inner = &reader.0;
                inner
                    .previous_prompt
                    .set_sensitive(reader.prompt_stop(true).is_some());
                inner
                    .next_prompt
                    .set_sensitive(reader.prompt_stop(false).is_some());
                inner
                    .to_bottom_reveal
                    .set_reveal_child(!at_bottom(&inner.scrolled.vadjustment()));
            }
        });
    }

    fn start_following(&self) {
        if self.0.timer.borrow().is_some() {
            return;
        }
        self.poll();
        let weak = Rc::downgrade(&self.0);
        let timer = glib::timeout_add_local(POLL_INTERVAL, move || match weak.upgrade() {
            Some(inner) => {
                Reader(inner).poll();
                glib::ControlFlow::Continue
            }
            None => glib::ControlFlow::Break,
        });
        self.0.timer.replace(Some(timer));
    }

    /// Picks up the session's current conversation and anything appended to it.
    fn poll(&self) {
        let conversation_id = self
            .0
            .callbacks
            .borrow()
            .conversation
            .as_ref()
            .and_then(|conversation| conversation());
        let mut follow = self.0.follow.borrow_mut();
        if follow.conversation_id != conversation_id {
            *follow = Follow {
                conversation_id,
                transcript: Some(Transcript::default()),
                generation: follow.generation + 1,
                ..Follow::default()
            };
            drop(follow);
            self.clear();
            follow = self.0.follow.borrow_mut();
        }
        let Some(conversation_id) = follow.conversation_id.clone() else {
            return;
        };
        if follow.path.is_none() {
            if follow
                .looked_up_at
                .is_some_and(|at| at.elapsed() < LOOKUP_INTERVAL)
            {
                return;
            }
            follow.looked_up_at = Some(Instant::now());
            follow.path = find_claude_transcript(&self.0.claude_config_dir, &conversation_id);
        }
        let Some(path) = follow.path.clone() else {
            return;
        };
        let Ok(length) = std::fs::metadata(&path).map(|metadata| metadata.len()) else {
            return;
        };
        if length == follow.offset {
            // Nothing came in while you were away: the view stays where you left it.
            self.0.arrived.set(false);
            return;
        }
        // A read is still running.
        let Some(mut transcript) = follow.transcript.take() else {
            return;
        };
        let mut offset = follow.offset;
        if length < offset {
            transcript = Transcript::default();
            offset = 0;
        }
        let generation = follow.generation;
        drop(follow);
        let weak = Rc::downgrade(&self.0);
        let read = gio::spawn_blocking(move || {
            let changed = read_from(&path, offset, &mut transcript);
            let shown = changed
                .1
                .then(|| (transcript.blocks(), transcript.queued()));
            (transcript, changed.0, shown)
        });
        glib::spawn_future_local(async move {
            let Ok((transcript, offset, shown)) = read.await else {
                return;
            };
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let reader = Reader(inner);
            {
                let mut follow = reader.0.follow.borrow_mut();
                if follow.generation != generation {
                    return;
                }
                follow.transcript = Some(transcript);
                follow.offset = offset;
            }
            if let Some((blocks, queued)) = shown {
                reader.render(blocks);
                reader.render_queue(&queued);
            }
        });
    }

    fn clear(&self) {
        for rendered in self.0.rendered.borrow_mut().drain(..) {
            self.0.column.remove(&rendered.widget);
        }
        self.0.first_shown.set(0);
        self.0.earlier.set_visible(false);
        self.0.keeping_up.set(true);
        self.0.held.set(false);
        self.0.body.set_visible(false);
        self.0.empty.set_visible(true);
        self.render_queue(&[]);
        // The message being edited is not in the new conversation.
        self.end_edit();
    }

    fn render_queue(&self, queued: &[String]) {
        let queue = &self.0.queue;
        while let Some(child) = queue.first_child() {
            queue.remove(&child);
        }
        queue.set_visible(!queued.is_empty());
        if queued.is_empty() {
            return;
        }
        let title = gtk::Label::new(Some("Queued until Claude can take it"));
        title.add_css_class("reader-queue-title");
        title.set_halign(gtk::Align::End);
        queue.append(&title);
        for text in queued {
            let label = gtk::Label::new(Some(text));
            label.add_css_class("reader-queued");
            label.set_halign(gtk::Align::End);
            label.set_xalign(0.0);
            label.set_wrap(true);
            label.set_wrap_mode(pango::WrapMode::WordChar);
            label.set_lines(2);
            label.set_ellipsize(pango::EllipsizeMode::End);
            label.set_max_width_chars(72);
            label.set_tooltip_text(Some(text));
            queue.append(&label);
        }
    }

    /// Brings the widgets in line with `blocks`, rebuilding only from the first
    /// block that changed.
    fn render(&self, blocks: Vec<Block>) {
        let inner = &self.0;
        let has_blocks = !blocks.is_empty();
        inner.body.set_visible(has_blocks);
        inner.empty.set_visible(!has_blocks);
        let mut rendered = inner.rendered.borrow_mut();
        if rendered.is_empty() {
            inner
                .first_shown
                .set(blocks.len().saturating_sub(INITIAL_BLOCKS));
        }
        let first = inner.first_shown.get().min(blocks.len());
        inner.first_shown.set(first);
        inner.earlier.set_visible(first > 0);
        let shown = &blocks[first..];
        let unchanged = rendered
            .iter()
            .zip(shown)
            .take_while(|(rendered, block)| &rendered.block == *block)
            .count();
        let mut keep = unchanged;
        // A growing run of tool calls updates in place, keeping what is unfolded.
        if let (Some(old), Some(Block::Activity { steps })) =
            (rendered.get_mut(unchanged), shown.get(unchanged))
            && let Some(activity) = old.activity.as_ref()
        {
            self.update_activity(activity, steps);
            old.block = shown[unchanged].clone();
            keep += 1;
        }
        for stale in rendered.drain(keep..) {
            inner.column.remove(&stale.widget);
        }
        for block in &shown[keep.min(shown.len())..] {
            let (widget, activity) = self.block_widget(block);
            inner.column.append(&widget);
            rendered.push(Rendered {
                block: block.clone(),
                widget,
                activity,
            });
        }
    }

    fn show_all_blocks(&self) {
        let blocks = {
            let follow = self.0.follow.borrow();
            follow.transcript.as_ref().map(Transcript::blocks)
        };
        let Some(blocks) = blocks else {
            return;
        };
        for rendered in self.0.rendered.borrow_mut().drain(..) {
            self.0.column.remove(&rendered.widget);
        }
        self.0.first_shown.set(0);
        self.0.keeping_up.set(false);
        self.0.held.set(false);
        // Keep the reader's place: rendering earlier blocks must not jump to the end.
        let adjustment = self.0.scrolled.vadjustment();
        let from_end = adjustment.upper() - adjustment.value();
        self.render(blocks);
        let weak = Rc::downgrade(&self.0);
        glib::idle_add_local_once(move || {
            if let Some(inner) = weak.upgrade() {
                let adjustment = inner.scrolled.vadjustment();
                adjustment.set_value(adjustment.upper() - from_end);
            }
        });
    }

    fn apply_activity_visibility(&self) {
        let hidden = HIDE_ACTIVITY.get();
        for rendered in self.0.rendered.borrow().iter() {
            if rendered.activity.is_some() {
                rendered.widget.set_visible(!hidden);
            }
        }
    }

    fn block_widget(&self, block: &Block) -> (gtk::Widget, Option<Activity>) {
        match block {
            Block::Prompt { id, text, images } => (self.prompt_widget(id, text, images), None),
            Block::Command { name, args, output } => {
                let widget = command_widget(name, args, output, &self.label_links());
                (widget, None)
            }
            Block::Prose { markdown } => (self.prose_widget(markdown), None),
            Block::Activity { steps } => {
                let activity = self.activity_widget(steps);
                let widget = activity.expander.clone().upcast();
                (widget, Some(activity))
            }
            Block::Notice { text } => {
                let label = gtk::Label::new(Some(text));
                label.add_css_class("reader-notice");
                label.set_wrap(true);
                label.set_wrap_mode(pango::WrapMode::WordChar);
                label.set_justify(gtk::Justification::Center);
                label.set_halign(gtk::Align::Center);
                (label.upcast(), None)
            }
            Block::TurnEnd { duration_ms } => (turn_end_widget(*duration_ms), None),
        }
    }

    fn prose_widget(&self, markdown: &str) -> gtk::Widget {
        let file_href = self.file_href();
        let add_run_button =
            |code_block: &gtk::Overlay, command| self.add_run_button(code_block, command);
        let view = MarkdownView {
            spacing: 10,
            file_href: &file_href,
            links: &self.label_links(),
            add_run_button: Some(&add_run_button),
        };
        let column = view.column(&markdown::parse(markdown, &file_href));
        column.add_css_class("reader-prose");
        column.upcast()
    }

    /// Turns a path in the conversation into a link to the file it names, when
    /// that file is where the session works, as the terminal finds it.
    fn file_href(&self) -> impl Fn(&FileLink) -> Option<String> + use<> {
        let bases = self
            .0
            .callbacks
            .borrow()
            .file_bases
            .as_ref()
            .map(|bases| bases())
            .unwrap_or_default();
        let home = glib::home_dir();
        move |link: &FileLink| {
            let path = file_links::resolve(&link.path, &bases, &home)?;
            Some(path_href(path.to_str()?, link.line, link.column))
        }
    }

    /// Follows the links in a label through the workspace, rather than
    /// handing them to whatever program claims their scheme.
    fn label_links(&self) -> LabelLinks {
        let weak = Rc::downgrade(&self.0);
        Rc::new(move |label| {
            let weak = weak.clone();
            label.connect_activate_link(move |_, href| {
                if let Some(inner) = weak.upgrade() {
                    inner.link_followed.set(true);
                    Reader(inner).follow_link(href);
                }
                glib::Propagation::Stop
            });
        })
    }

    fn follow_link(&self, href: &str) {
        if let Some(callback) = self.0.callbacks.borrow().open_link.as_ref() {
            callback(href, self.0.ctrl_click.get());
        }
    }

    /// A click on a link opens it, Ctrl+click a file in Emacs as in the
    /// terminal. GTK follows a link in a selectable label only when the
    /// pointer stays on one character and nothing was selected before, so a
    /// click that GTK passes over opens the link it leaves the cursor in.
    /// This runs ahead of the comment box, which takes a selection on release.
    fn connect_link_clicks(&self) {
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&self.0);
        let pressed_at = Cell::new(None::<(f64, f64)>);
        events.connect_event(move |controller, event| {
            let is_primary = event
                .downcast_ref::<gdk::ButtonEvent>()
                .is_some_and(|button| button.button() == gdk::BUTTON_PRIMARY);
            let (Some(inner), Some(stack)) = (weak.upgrade(), controller.widget()) else {
                return glib::Propagation::Proceed;
            };
            let Some(position) = super::sessions::widget_position(&stack, event) else {
                return glib::Propagation::Proceed;
            };
            if !is_primary {
                return glib::Propagation::Proceed;
            }
            match event.event_type() {
                gdk::EventType::ButtonPress => {
                    let ctrl = event
                        .modifier_state()
                        .contains(gdk::ModifierType::CONTROL_MASK);
                    inner.ctrl_click.set(ctrl);
                    inner.link_followed.set(false);
                    pressed_at.set(Some(position));
                }
                gdk::EventType::ButtonRelease => {
                    let clicked = pressed_at
                        .take()
                        .is_some_and(|start| super::sessions::is_click(start, position));
                    let label = stack
                        .pick(position.0, position.1, gtk::PickFlags::DEFAULT)
                        .and_then(|picked| picked.ancestor(gtk::Label::static_type()))
                        .and_downcast::<gtk::Label>()
                        .filter(|label| label.is_ancestor(&inner.column));
                    if let (true, Some(label)) = (clicked, label) {
                        // After the label has had the release.
                        let weak = Rc::downgrade(&inner);
                        glib::idle_add_local_once(move || {
                            if let Some(inner) = weak.upgrade() {
                                Reader(inner).follow_clicked_link(&label);
                            }
                        });
                    }
                }
                _ => {}
            }
            glib::Propagation::Proceed
        });
        self.0.stack.add_controller(events);
    }

    fn follow_clicked_link(&self, label: &gtk::Label) {
        if self.0.link_followed.get() {
            return;
        }
        // A click that slid over a character boundary selected a little; a
        // click on a link is not meant to select.
        let selection = label.selection_bounds();
        if let Some((start, _)) = selection {
            label.select_region(start, start);
        }
        match label.current_uri() {
            Some(href) => self.follow_link(&href),
            None => {
                if let Some((start, end)) = selection {
                    label.select_region(start, end);
                }
            }
        }
    }

    /// Puts a button on a code block that runs its command in a new shell.
    fn add_run_button(&self, code_block: &gtk::Overlay, command: String) {
        let button = gtk::Button::from_icon_name("media-playback-start-symbolic");
        button.add_css_class("reader-run");
        button.set_tooltip_text(Some("Run in a new shell"));
        button.set_halign(gtk::Align::End);
        button.set_valign(gtk::Align::Start);
        button.set_focus_on_click(false);
        let weak = Rc::downgrade(&self.0);
        button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade()
                && let Some(callback) = inner.callbacks.borrow().run_command.as_ref()
            {
                callback(&command);
            }
        });
        code_block.add_css_class("reader-runnable");
        code_block.add_overlay(&button);
    }

    /// A prompt's bubble, with a button to edit it while the pointer is there.
    fn prompt_widget(&self, id: &str, text: &str, images: &[Image]) -> gtk::Widget {
        let button = gtk::Button::from_icon_name("document-edit-symbolic");
        button.add_css_class("flat");
        button.add_css_class("reader-edit");
        button.set_tooltip_text(Some("Edit this message and continue from there"));
        button.set_valign(gtk::Align::Center);
        button.set_focus_on_click(false);
        let weak = Rc::downgrade(&self.0);
        let (id, original, pictures) = (id.to_owned(), text.to_owned(), images.to_vec());
        button.connect_clicked(move |_| {
            if let Some(inner) = weak.upgrade() {
                Reader(inner).start_edit(&id, &original, &pictures);
            }
        });
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        row.add_css_class("reader-prompt-row");
        row.set_halign(gtk::Align::End);
        row.set_margin_start(28);
        row.append(&button);
        let file_href = self.file_href();
        let bubble = prompt_bubble(text, images, &file_href, &self.label_links());
        row.append(&bubble);
        row.upcast()
    }

    fn activity_widget(&self, steps: &[Step]) -> Activity {
        let summary = gtk::Label::new(Some(&transcript::activity_summary(steps)));
        summary.set_xalign(0.0);
        summary.set_ellipsize(pango::EllipsizeMode::End);
        let expander = gtk::Expander::new(None);
        expander.set_label_widget(Some(&summary));
        expander.add_css_class("reader-activity");
        expander.set_visible(!HIDE_ACTIVITY.get());
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.add_css_class("reader-steps");
        expander.set_child(Some(&list));
        let activity = Activity {
            expander,
            summary,
            list,
            steps: Rc::new(RefCell::new(steps.to_vec())),
        };
        // Steps are built when first unfolded: most never are.
        let lazy = activity.clone();
        let base_dir = self.0.base_dir.clone();
        let links = self.label_links();
        activity.expander.connect_expanded_notify(move |expander| {
            if expander.is_expanded() && lazy.list.first_child().is_none() {
                let steps = lazy.steps.borrow();
                fill_steps(&lazy.list, &steps, &[], base_dir.as_deref(), &links);
            }
        });
        activity
    }

    fn update_activity(&self, activity: &Activity, steps: &[Step]) {
        activity
            .summary
            .set_text(&transcript::activity_summary(steps));
        activity.steps.replace(steps.to_vec());
        if activity.list.first_child().is_none() {
            return;
        }
        let mut unfolded = Vec::new();
        while let Some(child) = activity.list.first_child() {
            unfolded.push(
                child
                    .downcast_ref::<gtk::Expander>()
                    .is_some_and(gtk::Expander::is_expanded),
            );
            activity.list.remove(&child);
        }
        fill_steps(
            &activity.list,
            steps,
            &unfolded,
            self.0.base_dir.as_deref(),
            &self.label_links(),
        );
    }
}

/// Reads the log from `offset` on. Returns the new offset and whether the
/// transcript changed.
fn read_from(path: &Path, offset: u64, transcript: &mut Transcript) -> (u64, bool) {
    let Ok(mut file) = File::open(path) else {
        return (offset, false);
    };
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return (offset, false);
    }
    let mut bytes = Vec::new();
    let Ok(read) = file.read_to_end(&mut bytes) else {
        return (offset, false);
    };
    let changed = transcript.push_bytes(&bytes);
    (offset + read as u64, changed)
}

/// `texture` at its own size, or scaled down to fit within `limits`.
fn thumbnail(texture: &impl IsA<gdk::Texture>, limits: (i32, i32)) -> gtk::Widget {
    let texture = texture.upcast_ref::<gdk::Texture>();
    let (width, height) = fit((texture.width(), texture.height()), limits);
    let picture = gtk::Picture::for_paintable(texture);
    picture.add_css_class("reader-image");
    picture.set_overflow(gtk::Overflow::Hidden);
    // A picture may shrink to nothing, and the conversation's viewport gives
    // its content no more than its minimum height.
    picture.set_height_request(height);
    adw::Clamp::builder()
        .maximum_size(width)
        .tightening_threshold(width)
        .child(&picture)
        .build()
        .upcast()
}

/// The size of an image scaled down, never up, to fit within `limits`.
fn fit((width, height): (i32, i32), limits: (i32, i32)) -> (i32, i32) {
    let scale = (f64::from(limits.0) / f64::from(width.max(1)))
        .min(f64::from(limits.1) / f64::from(height.max(1)))
        .min(1.0);
    let scaled = |size: i32| ((f64::from(size) * scale).round() as i32).max(1);
    (scaled(width), scaled(height))
}

/// Decodes an image from the log, keeping no more pixels than the reader shows
/// on a display scaled to 200%.
fn picture(image: &Image, size: (i32, i32)) -> Option<gtk::Widget> {
    let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from(&image[..]));
    let pixbuf = gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>).ok()?;
    let limits = (size.0 * 2, size.1 * 2);
    let (width, height) = fit((pixbuf.width(), pixbuf.height()), limits);
    let pixbuf = pixbuf.scale_simple(width, height, gdk_pixbuf::InterpType::Bilinear)?;
    Some(thumbnail(&gdk::Texture::for_pixbuf(&pixbuf), size))
}

fn prompt_bubble(
    text: &str,
    images: &[Image],
    file_href: FileHref<'_>,
    links: &LabelLinks,
) -> gtk::Widget {
    let bubble = gtk::Box::new(gtk::Orientation::Vertical, 4);
    bubble.add_css_class("reader-prompt");
    for image in images {
        let widget = picture(image, PROMPT_IMAGE_SIZE).unwrap_or_else(|| {
            let note = gtk::Label::new(Some("Image attached"));
            note.add_css_class("dim-label");
            note.upcast()
        });
        widget.set_halign(gtk::Align::Start);
        bubble.append(&widget);
    }
    if !text.is_empty() {
        let label = text_label(text, &markdown::link_text(text, file_href));
        links(&label);
        label.set_max_width_chars(72);
        bubble.append(&label);
    }
    bubble.upcast()
}

fn command_widget(name: &str, args: &str, output: &str, links: &LabelLinks) -> gtk::Widget {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
    column.set_halign(gtk::Align::End);
    let chip = gtk::Label::new(None);
    chip.set_markup(&link_urls(format!("{name} {args}").trim_end()));
    links(&chip);
    chip.add_css_class("reader-command");
    chip.set_halign(gtk::Align::End);
    chip.set_selectable(true);
    column.append(&chip);
    if !output.is_empty() {
        let label = code_label(&truncate_output(output), links);
        label.add_css_class("dim-label");
        column.append(&label);
    }
    column.upcast()
}

/// The shell command in a code block that starts with "! ", the prefix that runs
/// a command from Claude's prompt. Every line can have the prefix.
fn shell_command(code: &str) -> Option<String> {
    let code = code.trim();
    code.strip_prefix("! ")?;
    let lines = code
        .lines()
        .map(|line| line.strip_prefix("! ").unwrap_or(line))
        .collect::<Vec<_>>();
    Some(lines.join("\n").trim().to_owned()).filter(|command| !command.is_empty())
}

/// Whether a widget has the reader's text size: it is part of a reader view, its
/// message box included, or of the ask panel in a session.
pub(super) fn has_reader_size(widget: &gtk::Widget) -> bool {
    std::iter::successors(Some(widget.clone()), gtk::Widget::parent)
        .any(|widget| widget.has_css_class("reader") || widget.has_css_class("ask-panel"))
}

/// The href of a link to a file found in the conversation, in the form
/// `file_links::parse_link` reads back.
pub(super) fn path_href(path: &str, line: Option<u32>, column: Option<u32>) -> String {
    match (line, column) {
        (Some(line), Some(column)) => format!("{path}:{line}:{column}"),
        (Some(line), None) => format!("{path}:{line}"),
        _ => path.to_owned(),
    }
}

/// The file a link in the reader leads to, with a line and column: a path
/// found in the conversation, or one Claude linked, which may end in a
/// GitHub-style `#L12`.
fn link_target(
    href: &str,
    bases: &[PathBuf],
    home: &Path,
) -> Option<(PathBuf, Option<u32>, Option<u32>)> {
    if href.starts_with("file://") {
        let path = gio::File::for_uri(href).path()?;
        return path.is_file().then_some((path, None, None));
    }
    let (rest, fragment) = href.split_once('#').unwrap_or((href, ""));
    let link = file_links::parse_link(rest)?;
    let path = file_links::resolve(&link.path, bases, home)?;
    let line = fragment
        .strip_prefix('L')
        .and_then(|lines| lines.split('-').next()?.parse::<u32>().ok())
        .filter(|line| *line > 0)
        .or(link.line);
    Some((path, line, link.column))
}

/// Where a command from a session runs: the session's directory, or its
/// worktree when the session has moved to one elsewhere.
fn command_dir(cwd: Option<&Path>, worktree: Option<&Path>) -> Option<PathBuf> {
    let cwd = cwd.filter(|path| path.is_dir());
    let worktree = worktree.filter(|path| path.is_dir());
    match (cwd, worktree) {
        (Some(cwd), Some(worktree)) if !cwd.starts_with(worktree) => Some(worktree),
        _ => cwd.or(worktree),
    }
    .map(Path::to_owned)
}

/// An agent's message outside its conversation. `open` gets the web links; the
/// paths in it stay text, as there is no session to look them up for.
pub(super) fn message_widget(message: &str, open: impl Fn(&str) + 'static) -> gtk::Widget {
    let open = Rc::new(open);
    let links: LabelLinks = Rc::new(move |label| {
        let open = open.clone();
        label.connect_activate_link(move |_, href| {
            if href.starts_with("https://") || href.starts_with("http://") {
                open(href);
            }
            glib::Propagation::Stop
        });
    });
    let file_href = |_: &FileLink| None;
    let view = MarkdownView {
        spacing: 8,
        file_href: &file_href,
        links: &links,
        add_run_button: None,
    };
    view.column(&markdown::parse(message, &file_href)).upcast()
}

type AddRunButton<'a> = &'a dyn Fn(&gtk::Overlay, String);

/// Shows parsed markdown as widgets.
struct MarkdownView<'a> {
    /// Between blocks.
    spacing: i32,
    file_href: FileHref<'a>,
    /// Takes each label that can show links.
    links: &'a LabelLinks,
    /// Takes each code block with a command to run, and the command.
    add_run_button: Option<AddRunButton<'a>>,
}

impl MarkdownView<'_> {
    fn column(&self, blocks: &[MdBlock]) -> gtk::Box {
        let column = gtk::Box::new(gtk::Orientation::Vertical, self.spacing);
        for block in blocks {
            column.append(&self.block(block));
        }
        column
    }

    fn label(&self, markup: &str) -> gtk::Label {
        let label = markup_label(markup);
        (self.links)(&label);
        label
    }

    fn block(&self, block: &MdBlock) -> gtk::Widget {
        match block {
            MdBlock::Text { markup, heading } => {
                let label = self.label(markup);
                match heading {
                    Some(1) => label.add_css_class("title-2"),
                    Some(2) => label.add_css_class("title-3"),
                    Some(_) => label.add_css_class("title-4"),
                    None => {}
                }
                label.upcast()
            }
            MdBlock::List(items) => self.list(items).upcast(),
            MdBlock::Quote(blocks) => {
                let quote = self.column(blocks);
                quote.add_css_class("reader-quote");
                quote.upcast()
            }
            MdBlock::Code { text, .. } => {
                let label = text_label(text, &markdown::link_text(text, self.file_href));
                label.set_wrap_mode(pango::WrapMode::Char);
                label.add_css_class("reader-code");
                (self.links)(&label);
                let code_block = code_block(text, &label);
                if let (Some(add), Some(command)) = (self.add_run_button, shell_command(text)) {
                    add(&code_block, command);
                }
                code_block.upcast()
            }
            MdBlock::Table { alignments, rows } => self.table(alignments, rows).upcast(),
            MdBlock::Rule => gtk::Separator::new(gtk::Orientation::Horizontal).upcast(),
        }
    }

    fn list(&self, items: &[MdItem]) -> gtk::Box {
        let list = gtk::Box::new(gtk::Orientation::Vertical, self.spacing);
        // As wide as the longest number, so that the texts line up.
        let widths = items.iter().map(|item| item.marker.chars().count());
        let width = i32::try_from(widths.max().unwrap_or(0)).unwrap_or(0).max(2);
        for item in items {
            let marker = gtk::Label::new(Some(&item.marker));
            marker.add_css_class("dim-label");
            marker.set_valign(gtk::Align::Start);
            marker.set_xalign(1.0);
            marker.set_width_chars(width);
            let content = self.column(&item.blocks);
            content.set_hexpand(true);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.append(&marker);
            row.append(&content);
            list.append(&row);
        }
        list
    }

    fn table(&self, alignments: &[Alignment], rows: &[Vec<String>]) -> gtk::Grid {
        let grid = gtk::Grid::builder()
            .column_spacing(18)
            .row_spacing(6)
            .build();
        grid.add_css_class("reader-table");
        for (row, cells) in rows.iter().enumerate() {
            for (column, cell) in cells.iter().enumerate() {
                let label = match row {
                    0 => self.label(&format!("<b>{cell}</b>")),
                    _ => self.label(cell),
                };
                let (xalign, justify) = match alignments.get(column) {
                    Some(Alignment::Right) => (1.0, gtk::Justification::Right),
                    Some(Alignment::Center) => (0.5, gtk::Justification::Center),
                    _ => (0.0, gtk::Justification::Left),
                };
                label.set_xalign(xalign);
                label.set_justify(justify);
                label.set_yalign(0.0);
                grid.attach(&label, column as i32, row as i32, 1, 1);
            }
        }
        grid
    }
}

fn wrapped_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_wrap(true);
    label.set_wrap_mode(pango::WrapMode::WordChar);
    label.set_xalign(0.0);
    label.set_selectable(true);
    // A selectable label would otherwise take the focus on click and select
    // all of itself when tabbed to.
    label.set_focus_on_click(false);
    label
}

fn markup_label(markup: &str) -> gtk::Label {
    let label = wrapped_label();
    if is_label_markup(markup) {
        label.set_markup(markup);
    } else {
        label.set_text(markup);
    }
    label
}

/// Whether a label can show this markup. Links are markup of GTK's labels that
/// Pango itself rejects, so they are checked as plain spans.
fn is_label_markup(markup: &str) -> bool {
    let mut spans = String::with_capacity(markup.len());
    let mut rest = markup;
    while let Some((before, link)) = rest.split_once("<a href=\"") {
        let Some((_, after)) = link.split_once("\">") else {
            return false;
        };
        spans.push_str(before);
        spans.push_str("<span>");
        rest = after;
    }
    spans.push_str(rest);
    pango::parse_markup(&spans.replace("</a>", "</span>"), '\0').is_ok()
}

/// A label that shows `markup`, made from `text`, or `text` itself when the
/// markup does not hold together.
fn text_label(text: &str, markup: &str) -> gtk::Label {
    let label = wrapped_label();
    if is_label_markup(markup) {
        label.set_markup(markup);
    } else {
        label.set_text(text);
    }
    label
}

/// Escapes text for markup, with links on its URLs only.
fn link_urls(text: &str) -> String {
    markdown::link_text(text, &|_| None)
}

fn code_label(text: &str, links: &LabelLinks) -> gtk::Label {
    let label = text_label(text, &link_urls(text));
    label.set_wrap_mode(pango::WrapMode::Char);
    label.add_css_class("reader-code");
    links(&label);
    label
}

/// Code shown in `label`, with a copy button in its corner, which shows while
/// the pointer is over the block.
fn code_block(text: &str, label: &gtk::Label) -> gtk::Overlay {
    let button = gtk::Button::from_icon_name("edit-copy-symbolic");
    button.add_css_class("reader-copy");
    button.set_tooltip_text(Some("Copy code"));
    button.set_halign(gtk::Align::End);
    button.set_valign(gtk::Align::Start);
    // Keep the focus in the composer, so you can go on typing.
    button.set_focus_on_click(false);
    let code = text.to_owned();
    let copies = Rc::new(Cell::new(0_u32));
    button.connect_clicked(move |button| {
        button.clipboard().set_text(&code);
        button.set_icon_name("object-select-symbolic");
        let copy = copies.get().wrapping_add(1);
        copies.set(copy);
        let button = button.downgrade();
        let copies = copies.clone();
        glib::timeout_add_local_once(COPIED_FEEDBACK, move || {
            // A later click restarted the feedback.
            if copies.get() == copy
                && let Some(button) = button.upgrade()
            {
                button.set_icon_name("edit-copy-symbolic");
            }
        });
    });
    let overlay = gtk::Overlay::new();
    overlay.add_css_class("reader-code-block");
    overlay.set_child(Some(label));
    overlay.add_overlay(&button);
    overlay
}

fn turn_end_widget(duration_ms: u64) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("reader-turn-end");
    let line = gtk::Separator::new(gtk::Orientation::Horizontal);
    line.set_hexpand(true);
    line.set_valign(gtk::Align::Center);
    let label = gtk::Label::new(Some(&format_duration(duration_ms)));
    label.add_css_class("dim-label");
    row.append(&line);
    row.append(&label);
    row.upcast()
}

fn fill_steps(
    list: &gtk::Box,
    steps: &[Step],
    unfolded: &[bool],
    base_dir: Option<&Path>,
    links: &LabelLinks,
) {
    for (index, step) in steps.iter().enumerate() {
        let expander = match step {
            Step::Thinking(text) => thinking_widget(text, links),
            Step::Tool(call) => tool_widget(call, base_dir, links),
        };
        expander.set_expanded(unfolded.get(index).copied().unwrap_or(false));
        list.append(&expander);
    }
}

fn thinking_widget(text: &str, links: &LabelLinks) -> gtk::Expander {
    let title = gtk::Label::new(Some("Thinking"));
    title.add_css_class("reader-step-name");
    let expander = gtk::Expander::new(None);
    expander.set_label_widget(Some(&title));
    expander.add_css_class("reader-step");
    let text = text.to_owned();
    let links = links.clone();
    expander.connect_expanded_notify(move |expander| {
        if expander.is_expanded() && expander.child().is_none() {
            let label = text_label(&text, &link_urls(&text));
            links(&label);
            label.add_css_class("reader-thinking");
            expander.set_child(Some(&label));
        }
    });
    expander
}

fn tool_widget(call: &ToolCall, base_dir: Option<&Path>, links: &LabelLinks) -> gtk::Expander {
    let (name, detail) = transcript::tool_title(&call.name, &call.input);
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let name_label = gtk::Label::new(Some(&name));
    name_label.add_css_class("reader-step-name");
    header.append(&name_label);
    let detail_label = gtk::Label::new(Some(&relative(&detail, base_dir)));
    detail_label.add_css_class("dim-label");
    detail_label.set_xalign(0.0);
    detail_label.set_hexpand(true);
    detail_label.set_ellipsize(pango::EllipsizeMode::End);
    header.append(&detail_label);
    match &call.result {
        None => {
            let running = gtk::Label::new(Some("running"));
            running.add_css_class("dim-label");
            header.append(&running);
        }
        Some(result) if result.is_error => {
            let failed = gtk::Image::from_icon_name("dialog-error-symbolic");
            failed.add_css_class("error");
            failed.set_tooltip_text(Some("Failed"));
            header.append(&failed);
        }
        Some(_) => {}
    }
    let expander = gtk::Expander::new(None);
    expander.set_label_widget(Some(&header));
    expander.add_css_class("reader-step");
    let call = call.clone();
    let links = links.clone();
    expander.connect_expanded_notify(move |expander| {
        if expander.is_expanded() && expander.child().is_none() {
            expander.set_child(Some(&tool_body(&call, &links)));
        }
    });
    expander
}

fn tool_body(call: &ToolCall, links: &LabelLinks) -> gtk::Widget {
    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    body.add_css_class("reader-tool-body");
    if let Some(input) = tool_input_widget(&call.name, &call.input, links) {
        body.append(&input);
    }
    if let Some(result) = &call.result
        && !result.text.trim().is_empty()
    {
        let label = code_label(&truncate_output(&result.text), links);
        label.add_css_class("reader-output");
        if result.is_error {
            label.add_css_class("error");
        }
        body.append(&label);
    }
    body.upcast()
}

fn tool_input_widget(name: &str, input: &Value, links: &LabelLinks) -> Option<gtk::Widget> {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    match name {
        "Bash" => field("command").map(|command| code_label(command, links).upcast()),
        "Edit" => {
            let (old, new) = (field("old_string")?, field("new_string")?);
            Some(diff_label(old, new, links).upcast())
        }
        "MultiEdit" => {
            let edits = input.get("edits")?.as_array()?;
            let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
            for edit in edits {
                let old = edit.get("old_string").and_then(Value::as_str)?;
                let new = edit.get("new_string").and_then(Value::as_str)?;
                column.append(&diff_label(old, new, links));
            }
            Some(column.upcast())
        }
        "Write" => {
            field("content").map(|content| code_label(&truncate_output(content), links).upcast())
        }
        "Read" => None,
        _ => {
            let empty = input.as_object().is_none_or(serde_json::Map::is_empty);
            (!empty).then(|| {
                let pretty = serde_json::to_string_pretty(input).unwrap_or_default();
                code_label(&truncate_output(&pretty), links).upcast()
            })
        }
    }
}

fn diff_label(old: &str, new: &str, links: &LabelLinks) -> gtk::Label {
    let mut markup = String::new();
    let lines = old
        .lines()
        .map(|line| ("diff-removed", '-', line))
        .chain(new.lines().map(|line| ("diff-added", '+', line)))
        .take(MAX_OUTPUT_LINES);
    for (index, (kind, sign, line)) in lines.enumerate() {
        if index > 0 {
            markup.push('\n');
        }
        let color = if kind == "diff-removed" {
            "#e01b24"
        } else {
            "#2ec27e"
        };
        markup.push_str(&format!(
            "<span foreground=\"{color}\">{sign} {}</span>",
            link_urls(line)
        ));
    }
    let label = wrapped_label();
    label.set_wrap_mode(pango::WrapMode::Char);
    label.set_markup(&markup);
    label.add_css_class("reader-code");
    links(&label);
    label
}

fn relative(path: &str, base_dir: Option<&Path>) -> String {
    base_dir
        .and_then(|base| Path::new(path).strip_prefix(base).ok())
        .filter(|relative| !relative.as_os_str().is_empty())
        .map_or_else(
            || path.to_owned(),
            |relative| relative.display().to_string(),
        )
}

fn truncate_output(text: &str) -> String {
    let total = text.lines().count();
    let mut kept = String::new();
    for (index, line) in text.lines().enumerate() {
        if index == MAX_OUTPUT_LINES || kept.len() + line.len() > MAX_OUTPUT_CHARS {
            let left = total - index;
            kept.push_str(&format!(
                "… {left} more line{}",
                if left == 1 { "" } else { "s" }
            ));
            return kept;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept.truncate(kept.trim_end().len());
    kept
}

fn format_duration(duration_ms: u64) -> String {
    let seconds = duration_ms / 1000;
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

impl Workspace {
    /// Wraps a Claude session's terminal page with its reader.
    pub(super) fn build_reader(
        &self,
        id: &str,
        terminal: &vte::Terminal,
        terminal_page: &gtk::Widget,
        base_dir: Option<PathBuf>,
    ) -> Reader {
        let reader = Reader::new(terminal_page, base_dir, self.reader_view.get());
        reader.set_text_size(self.appearance.borrow().reader_size());
        let conversation_workspace = self.clone();
        let conversation_id = id.to_owned();
        let project_workspace = self.clone();
        let project_id = id.to_owned();
        let submit_workspace = self.clone();
        let submit_id = id.to_owned();
        let paste_terminal = terminal.clone();
        let resend_workspace = self.clone();
        let resend_id = id.to_owned();
        let resend_reader = Rc::downgrade(&reader.0);
        let run_workspace = self.clone();
        let run_id = id.to_owned();
        let bases_workspace = self.clone();
        let bases_id = id.to_owned();
        let link_workspace = self.clone();
        let link_id = id.to_owned();
        let error_workspace = self.clone();
        let error_id = id.to_owned();
        let interrupt_terminal = terminal.clone();
        let clear_terminal = terminal.clone();
        let terminal_workspace = self.clone();
        let terminal_id = id.to_owned();
        *reader.0.callbacks.borrow_mut() = Callbacks {
            conversation: Some(Box::new(move || {
                conversation_workspace
                    .sessions
                    .borrow()
                    .get(&conversation_id)
                    .and_then(|session| session.record.conversation_id.clone())
            })),
            project: Some(Box::new(move || {
                project_workspace
                    .sessions
                    .borrow()
                    .get(&project_id)
                    .and_then(|session| session.record.cwd.clone())
            })),
            submit: Some(Box::new(move |text| {
                if submit_workspace
                    .send_session_input(&submit_id, text, true, PromptSender::User)
                    .is_none()
                {
                    submit_workspace
                        .session_window(&submit_id)
                        .show_error("The session is not running");
                } else {
                    submit_workspace.advance_after_input(&submit_id);
                }
            })),
            resend: Some(Box::new(move |edited| {
                let workspace = resend_workspace.clone();
                let id = resend_id.clone();
                let reader = resend_reader.clone();
                glib::spawn_future_local(async move {
                    let sent = workspace.resend_edited(&id, edited).await;
                    let Some(reader) = reader.upgrade().map(Reader) else {
                        return;
                    };
                    match sent {
                        Ok(()) => reader.edit_sent(),
                        Err(error) => reader.edit_failed(&error),
                    }
                });
            })),
            run_command: Some(Box::new(move |command| {
                run_workspace
                    .session_window(&run_id)
                    .run_in_new_shell(&run_id, command);
            })),
            file_bases: Some(Box::new(move || {
                bases_workspace.reader_file_bases(&bases_id)
            })),
            open_link: Some(Box::new(move |href, in_emacs| {
                link_workspace
                    .session_window(&link_id)
                    .open_reader_link(&link_id, href, in_emacs);
            })),
            show_error: Some(Box::new(move |message| {
                error_workspace
                    .session_window(&error_id)
                    .show_error(message);
            })),
            // Claude reads the clipboard itself when it gets Ctrl+V.
            paste_image: Some(Box::new(move || paste_terminal.feed_child(b"\x16"))),
            interrupt: Some(Box::new(move || interrupt_terminal.feed_child(b"\x1b"))),
            // No turn follows, so the session is not marked busy.
            new_conversation: Some(Box::new(move || clear_terminal.feed_child(b"/clear\r"))),
            show_terminal: Some(Box::new(move || {
                terminal_workspace.show_reader(Some(&terminal_id), false);
            })),
        };
        reader
    }

    /// Where paths in a session's reader are looked up: as in its terminal, its
    /// worktree and directory, then the repositories that hold them.
    fn reader_file_bases(&self, id: &str) -> Vec<PathBuf> {
        let mut bases = super::sessions::terminal_file_bases(
            None,
            self.sessions
                .borrow()
                .get(id)
                .map(|session| &session.record),
        );
        for base in bases.clone() {
            if let Some(root) = file_links::repository_root(&base)
                && !bases.contains(&root)
            {
                bases.push(root);
            }
        }
        bases
    }

    /// Follows a link clicked in a session's reader: a file opens in the file
    /// viewer, or in Emacs with `in_emacs`, and a web link in the browser.
    fn open_reader_link(&self, id: &str, href: &str, in_emacs: bool) {
        let is_mail = glib::Uri::peek_scheme(href).is_some_and(|scheme| scheme == "mailto");
        if super::sessions::is_web_link(href) || is_mail {
            let workspace = self.clone();
            gtk::UriLauncher::new(href).launch(
                Some(&self.window),
                None::<&gio::Cancellable>,
                move |result| {
                    if let Err(error) = result {
                        workspace.show_error(&format!("Could not open link: {error}"));
                    }
                },
            );
            return;
        }
        let bases = self.reader_file_bases(id);
        match link_target(href, &bases, &glib::home_dir()) {
            Some((path, line, column)) if in_emacs => self.open_file_in_emacs(path, line, column),
            Some((path, line, column)) => {
                self.open_file_from_session(Some(id.to_owned()), path, line, column);
            }
            None => self.show_error(&format!("Could not open {href}: no such file here")),
        }
    }

    /// Runs a command in a new shell that takes the selection, where session `id` works.
    fn run_in_new_shell(&self, id: &str, command: &str) {
        let Some(record) = self
            .sessions
            .borrow()
            .get(id)
            .map(|session| session.record.clone())
        else {
            return;
        };
        let worktree = record.worktree_path.filter(|path| path.is_dir());
        let Some(cwd) = command_dir(record.cwd.as_deref(), worktree.as_deref()) else {
            self.show_error("The session's directory no longer exists");
            return;
        };
        self.launch_controlled(
            CreateSessionParams {
                kind: SessionKind::Shell,
                command: None,
                args: Vec::new(),
                cwd: Some(cwd),
                name: None,
                project_root: record.project_root.filter(|path| path.is_dir()),
                worktree_path: worktree,
                initial_input: Some(command.to_owned()),
            },
            None,
        );
    }

    /// Shows every Claude session's reader, or its terminal, and remembers the
    /// choice. The session with `focus` takes the keyboard.
    pub(super) fn show_reader(&self, focus: Option<&str>, show: bool) {
        self.reader_view.set(show);
        let (readers, focused) = {
            let sessions = self.sessions.borrow();
            let readers = sessions
                .values()
                .filter_map(|session| session.reader.clone())
                .collect::<Vec<_>>();
            let focused = focus
                .and_then(|id| sessions.get(id))
                .filter(|session| session.reader.is_some())
                .map(|session| session.terminal.clone());
            (readers, focused)
        };
        for reader in readers {
            reader.show(show);
        }
        self.save_preference(READER_VIEW_PREFERENCE, serde_json::json!(show));
        for window in self.all_windows() {
            window.sync_reader_toggle();
            window.refresh_ask_panel();
        }
        if let Some(terminal) = focused {
            focus_session_input(&terminal);
        }
    }

    /// The message box of the selected session's reader, for UI tests.
    pub(super) fn composer_node(&self) -> Option<UiNode> {
        let id = self.selected_session_id()?;
        let reader = self.sessions.borrow().get(&id)?.reader.clone()?;
        let composer = reader.composer();
        Some(UiNode {
            id: "reader-composer".to_owned(),
            role: "textbox".to_owned(),
            label: Some(reader.composer_text()),
            is_visible: composer.is_mapped(),
            is_enabled: composer.is_sensitive(),
            is_selected: composer.is_focus(),
            bounds: widget_bounds(composer, &self.window),
            children: Vec::new(),
        })
    }

    /// Switches Claude sessions between reader and terminal, from the focused one.
    pub(super) fn toggle_reader(&self) {
        let Some(id) = self.focused_session_id() else {
            return;
        };
        let has_reader = self
            .sessions
            .borrow()
            .get(&id)
            .is_some_and(|session| session.reader.is_some());
        if has_reader {
            self.show_reader(Some(&id), !self.reader_view.get());
        }
    }

    /// Shows the status bar's reader toggle for a selected Claude session.
    pub(super) fn sync_reader_toggle(&self) {
        let has_reader = self.selected_session_id().is_some_and(|id| {
            self.sessions
                .borrow()
                .get(&id)
                .is_some_and(|session| session.reader.is_some())
        });
        self.reader_toggle_syncing.set(true);
        let toggle = &self.status_bar.reader_toggle;
        toggle.set_visible(has_reader);
        toggle.set_active(self.reader_view.get());
        self.reader_toggle_syncing.set(false);
    }

    pub(super) fn connect_reader_toggle(&self) {
        let workspace = self.clone();
        self.status_bar
            .reader_toggle
            .connect_toggled(move |toggle| {
                if workspace.reader_toggle_syncing.get() {
                    return;
                }
                let id = workspace.selected_session_id();
                workspace.show_reader(id.as_deref(), toggle.is_active());
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_label_markup() {
        for markdown in [
            "It [rises by **27%**](https://x.y/a.pdf?b=1&c=\"2\") in Liander's area",
            "<a href=\"https://x.y\">one</a> and [two](https://z)",
        ] {
            let blocks = markdown::parse(markdown, &|_| None);
            let [MdBlock::Text { markup, .. }] = blocks.as_slice() else {
                panic!("{blocks:?}");
            };
            assert!(markup.contains("<a href="), "{markup}");
            assert!(is_label_markup(markup), "{markup}");
            assert!(is_label_markup(&format!("<b>{markup}</b>")), "{markup}");
        }
        assert!(!is_label_markup("<a href=\"https://x.y\">open"));
        assert!(!is_label_markup("<b><a href=\"https://x.y\">x</b></a>"));
    }

    #[test]
    fn the_column_grows_with_its_text() {
        use crate::appearance::{MAX_READER_FONT_SIZE, MIN_READER_FONT_SIZE};

        assert_eq!(column_widths(14), (860, 640));
        for size in MIN_READER_FONT_SIZE..=MAX_READER_FONT_SIZE {
            let (maximum, threshold) = column_widths(size);
            let line = (f64::from(maximum) - COLUMN_PADDING) / f64::from(size);
            assert!((line - LINE_WIDTH).abs() < 0.1, "{size}: {line}");
            assert!(threshold < maximum, "{size}");
        }
    }

    #[test]
    fn clicked_paths_open_at_their_line() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "").unwrap();
        let bases = [root.to_path_buf()];
        let file = root.join("src/a.rs");
        let found = path_href(file.to_str().unwrap(), Some(12), Some(3));
        assert_eq!(
            link_target(&found, &bases, root),
            Some((file.clone(), Some(12), Some(3)))
        );
        assert_eq!(
            link_target("src/a.rs#L7-L9", &bases, root),
            Some((file.clone(), Some(7), None))
        );
        assert_eq!(
            link_target("src/a.rs:4", &bases, root),
            Some((file.clone(), Some(4), None))
        );
        let uri = gio::File::for_path(&file).uri();
        assert_eq!(link_target(&uri, &bases, root), Some((file, None, None)));
        assert_eq!(link_target("src/b.rs", &bases, root), None);
        assert_eq!(link_target("src", &bases, root), None);
    }

    #[test]
    fn found_paths_are_label_markup() {
        let markup = markdown::link_text("a <src/a.rs:3> & b", &|link| {
            Some(path_href(&format!("/r/{}", link.path), link.line, None))
        });
        assert_eq!(
            markup,
            "a &lt;<a href=\"/r/src/a.rs:3\">src/a.rs:3</a>&gt; &amp; b"
        );
        assert!(is_label_markup(&markup));
    }

    #[test]
    fn code_that_starts_with_an_exclamation_mark_is_a_command() {
        let command = |code| shell_command(code);
        assert_eq!(
            command("! gcloud auth login\n").as_deref(),
            Some("gcloud auth login")
        );
        assert_eq!(
            command("! cd /tmp\n! ls \\\n  -la").as_deref(),
            Some("cd /tmp\nls \\\n  -la")
        );
        for code in ["gcloud auth login", "!important", "ls\n! ls", "! ", ""] {
            assert_eq!(command(code), None, "{code:?}");
        }
    }

    #[test]
    fn commands_run_in_the_directory_the_session_works_in() {
        let temp = tempfile::tempdir().unwrap();
        let (main, other) = (temp.path().join("main"), temp.path().join("other"));
        let nested = main.join("src");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir(&other).unwrap();
        assert_eq!(
            command_dir(Some(&nested), Some(&main)),
            Some(nested.clone())
        );
        assert_eq!(
            command_dir(Some(&nested), Some(&other)),
            Some(other.clone())
        );
        assert_eq!(
            command_dir(Some(&temp.path().join("gone")), Some(&main)),
            Some(main)
        );
        assert_eq!(command_dir(None, None), None);
    }

    #[test]
    fn images_are_only_scaled_down() {
        assert_eq!(fit((2000, 1000), (400, 300)), (400, 200));
        assert_eq!(fit((100, 3000), (400, 300)), (10, 300));
        assert_eq!(fit((50, 20), (400, 300)), (50, 20));
        assert_eq!(fit((5000, 1), (400, 300)), (400, 1));
    }

    #[test]
    fn keeping_up_stops_where_your_latest_message_reaches_the_top() {
        // A reply that fits shows to its end.
        assert_eq!(
            catch_up_target(100.0, 300.0, Some(400.0), false),
            (300.0, true)
        );
        // A longer one stops at your message, and stays there as it grows.
        assert_eq!(
            catch_up_target(300.0, 900.0, Some(400.0), false),
            (400.0, true)
        );
        assert_eq!(
            catch_up_target(400.0, 1500.0, Some(400.0), false),
            (400.0, true)
        );
        // Past your message yourself, the view follows the end.
        assert_eq!(
            catch_up_target(900.0, 1500.0, Some(400.0), false),
            (1500.0, false)
        );
        // Coming back to the session, or the message moving up while held
        // there, brings the view back to it.
        assert_eq!(
            catch_up_target(900.0, 1500.0, Some(400.0), true),
            (400.0, true)
        );
        // Without a message there is only the end.
        assert_eq!(catch_up_target(0.0, 900.0, None, false), (900.0, false));
    }

    #[test]
    fn a_long_message_still_shows_the_start_of_the_reply() {
        // A short one comes to the top, with a little room above it.
        assert_eq!(message_stop(1000.0, 80.0, 800.0), 1000.0 - PROMPT_ROOM);
        // A tall one ends halfway down the view.
        assert_eq!(message_stop(1000.0, 1200.0, 800.0), 1800.0);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_duration(999), "0s");
        assert_eq!(format_duration(15_599), "15s");
        assert_eq!(format_duration(125_000), "2m 5s");
        assert_eq!(format_duration(3_725_000), "1h 2m");
    }

    #[test]
    fn long_output_is_cut_with_a_count() {
        let text = (0..200)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let cut = truncate_output(&text);
        assert!(cut.ends_with("… 80 more lines"));
        assert_eq!(truncate_output("a\nb\n"), "a\nb");
    }

    #[test]
    fn paths_inside_the_session_directory_are_shown_relative() {
        let base = Path::new("/w/agtk");
        assert_eq!(relative("/w/agtk/src/a.rs", Some(base)), "src/a.rs");
        assert_eq!(relative("/elsewhere/a.rs", Some(base)), "/elsewhere/a.rs");
        assert_eq!(relative("List files", Some(base)), "List files");
    }
}
