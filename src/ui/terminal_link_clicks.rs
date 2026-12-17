//! A plain click on a link in a terminal opens it in agtk, and the program in
//! the terminal never sees that click. A program that takes the mouse, such as
//! Claude Code's fullscreen TUI, would otherwise open the link as well.
//!
//! The press on a link is held back until it is clear what the user does. A
//! drag, or the next click of a double-click, hands the held events back to the
//! terminal in order, so selecting text that starts on a link still works.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::gdk::{self, EventType};
use gtk::glib::{self, Propagation};

use super::sessions::{is_click, widget_position};

/// Handed-back events that make no progress for this long are given up on, so
/// the terminal never waits for them for good.
const REPLAY_TIMEOUT: Duration = Duration::from_secs(1);

enum Held<L> {
    Nothing,
    /// The button went down on a link.
    Pressed {
        press: gdk::Event,
        at: (f64, f64),
        link: L,
    },
    /// A click on a link, which opens once the double-click time has passed.
    Clicked {
        press: gdk::Event,
        release: gdk::Event,
        at: (f64, f64),
        link: L,
        timer: glib::SourceId,
    },
}

type Open<L> = Rc<dyn Fn(&vte::Terminal, L)>;

struct LinkClicks<L> {
    held: Held<L>,
    /// Events handed back to the display's queue, in order. Until they come
    /// back, the terminal's other button events queue up behind them.
    replaying: VecDeque<gdk::Event>,
    replayed_at: Instant,
    /// The last primary press, to tell the next click of a double or triple
    /// click from a new click.
    last_press: Option<(u32, (f64, f64))>,
}

/// Opens the link under a plain primary click once the double-click time has
/// passed. `find` gives the link at a point in the terminal.
pub(super) fn open_links_on_click<L: 'static>(
    terminal: &vte::Terminal,
    find: impl Fn(&vte::Terminal, f64, f64) -> Option<L> + 'static,
    open: impl Fn(&vte::Terminal, L) + 'static,
) {
    let clicks = Rc::new(RefCell::new(LinkClicks {
        held: Held::Nothing,
        replaying: VecDeque::new(),
        replayed_at: Instant::now(),
        last_press: None,
    }));
    let open: Open<L> = Rc::new(open);
    let events = gtk::EventControllerLegacy::new();
    // Capture, so the terminal's own gestures never see a held event.
    events.set_propagation_phase(gtk::PropagationPhase::Capture);
    events.connect_event(move |controller, event| {
        let Some(terminal) = controller.widget().and_downcast::<vte::Terminal>() else {
            return Propagation::Proceed;
        };
        let (propagation, link) = handle(&clicks, &open, &terminal, event, &find);
        if let Some(link) = link {
            open(&terminal, link);
        }
        propagation
    });
    terminal.add_controller(events);
}

/// What to do with an event, and a link to open now.
fn handle<L: 'static>(
    clicks: &Rc<RefCell<LinkClicks<L>>>,
    open: &Open<L>,
    terminal: &vte::Terminal,
    event: &gdk::Event,
    find: &impl Fn(&vte::Terminal, f64, f64) -> Option<L>,
) -> (Propagation, Option<L>) {
    let kind = event.event_type();
    if !matches!(
        kind,
        EventType::ButtonPress | EventType::ButtonRelease | EventType::MotionNotify
    ) {
        return (Propagation::Proceed, None);
    }
    let display = terminal.display();
    let mut state = clicks.borrow_mut();
    if let Some(propagation) = state.keep_replay_order(&display, event) {
        return (propagation, None);
    }
    let Some(at) = widget_position(terminal, event) else {
        return (Propagation::Proceed, None);
    };
    let primary = event
        .downcast_ref::<gdk::ButtonEvent>()
        .is_some_and(|button| button.button() == gdk::BUTTON_PRIMARY);
    let mut open_now = None;
    match std::mem::replace(&mut state.held, Held::Nothing) {
        Held::Nothing => {}
        Held::Pressed {
            press,
            at: start,
            link,
        } => match kind {
            EventType::MotionNotify if is_click(start, at) => {
                state.held = Held::Pressed {
                    press,
                    at: start,
                    link,
                };
                return (Propagation::Proceed, None);
            }
            // A drag: the press goes to the terminal, and this move is dropped,
            // as the moves after the press give the pointer's place.
            EventType::MotionNotify => {
                state.hand_back(&display, &[press]);
                return (Propagation::Stop, None);
            }
            EventType::ButtonRelease if primary && is_click(start, at) => {
                let timer = open_after_double_click_time(clicks, open, terminal);
                state.held = Held::Clicked {
                    press,
                    release: event.clone(),
                    at: start,
                    link,
                    timer,
                };
                return (Propagation::Stop, None);
            }
            _ => {
                state.hand_back(&display, &[press, event.clone()]);
                return (Propagation::Stop, None);
            }
        },
        Held::Clicked {
            press,
            release,
            at: start,
            link,
            timer,
        } => {
            if kind != EventType::ButtonPress {
                state.held = Held::Clicked {
                    press,
                    release,
                    at: start,
                    link,
                    timer,
                };
                return (Propagation::Proceed, None);
            }
            timer.remove();
            // A double-click selects, so the terminal gets both clicks.
            if primary && near(terminal, start, at) {
                state.last_press = Some((event.time(), at));
                state.hand_back(&display, &[press, release, event.clone()]);
                return (Propagation::Stop, None);
            }
            open_now = Some(link);
        }
    }
    if kind != EventType::ButtonPress || !primary {
        return (Propagation::Proceed, open_now);
    }
    let previous = state.last_press.replace((event.time(), at));
    let next_click = previous.is_some_and(|(time, place)| {
        event.time().wrapping_sub(time) <= double_click_time(terminal) && near(terminal, place, at)
    });
    let plain = !event.modifier_state().intersects(
        gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::SHIFT_MASK
            | gdk::ModifierType::ALT_MASK,
    );
    if next_click || !plain {
        return (Propagation::Proceed, open_now);
    }
    let Some(link) = find(terminal, at.0, at.1) else {
        return (Propagation::Proceed, open_now);
    };
    state.held = Held::Pressed {
        press: event.clone(),
        at,
        link,
    };
    (Propagation::Stop, open_now)
}

impl<L> LinkClicks<L> {
    /// Puts held events back on the display's queue, which hands them to the
    /// terminal once more.
    fn hand_back(&mut self, display: &gdk::Display, events: &[gdk::Event]) {
        for event in events {
            // GTK offers no other way to deliver an event again.
            display.put_event(event);
            self.replaying.push_back(event.clone());
        }
        self.replayed_at = Instant::now();
    }

    /// While handed-back events are on their way, the terminal's later button
    /// events go back on the queue behind them. Moves are dropped, because the
    /// queue merges moves and a merged one would never come back.
    fn keep_replay_order(
        &mut self,
        display: &gdk::Display,
        event: &gdk::Event,
    ) -> Option<Propagation> {
        let front = self.replaying.front()?;
        if same_event(front, event) {
            self.replaying.pop_front();
            self.replayed_at = Instant::now();
            return Some(Propagation::Proceed);
        }
        if self.replayed_at.elapsed() > REPLAY_TIMEOUT {
            self.replaying.clear();
            return None;
        }
        if event.event_type() != EventType::MotionNotify {
            self.hand_back(display, std::slice::from_ref(event));
        }
        Some(Propagation::Stop)
    }
}

fn open_after_double_click_time<L: 'static>(
    clicks: &Rc<RefCell<LinkClicks<L>>>,
    open: &Open<L>,
    terminal: &vte::Terminal,
) -> glib::SourceId {
    let delay = Duration::from_millis(u64::from(double_click_time(terminal)));
    let clicks = Rc::downgrade(clicks);
    let open = open.clone();
    let terminal = terminal.downgrade();
    glib::timeout_add_local_once(delay, move || {
        let (Some(clicks), Some(terminal)) = (clicks.upgrade(), terminal.upgrade()) else {
            return;
        };
        let held = std::mem::replace(&mut clicks.borrow_mut().held, Held::Nothing);
        if let Held::Clicked { link, .. } = held {
            open(&terminal, link);
        }
    })
}

/// Whether an event is the handed-back one, coming back.
fn same_event(left: &gdk::Event, right: &gdk::Event) -> bool {
    left.event_type() == right.event_type()
        && left.time() == right.time()
        && left.position() == right.position()
}

fn double_click_time(terminal: &vte::Terminal) -> u32 {
    u32::try_from(terminal.settings().gtk_double_click_time()).unwrap_or(400)
}

/// Whether two presses are close enough for a double-click.
fn near(terminal: &vte::Terminal, left: (f64, f64), right: (f64, f64)) -> bool {
    let distance = f64::from(terminal.settings().gtk_double_click_distance().max(0));
    (left.0 - right.0).hypot(left.1 - right.1) <= distance
}
