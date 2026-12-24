//! What a parked session's row says, and the day it comes back. See
//! docs/decisions/0012-turn-reports.md.

use super::queue_ui::QueueFacts;
use super::turn_end_ui::plain_question;
use super::*;
use crate::ask::{add_found, open_asks};
use crate::persist::TurnMark;
use crate::providers::AgentProvider;
use crate::reply_suggestions::closing_question;

/// Set once agtk has looked for questions in the sessions parked before it kept them.
const QUESTIONS_READ_PREFERENCE: &str = "parkedQuestionsRead";

/// Whether a parked session is the user's to look at again: its day has come, or
/// an agent parked it while it had a question for the user. Only the user can
/// say "not now" to a question.
pub(super) fn is_back(record: &SessionRecord, facts: QueueFacts) -> bool {
    facts.park_over || asks_ui::user_asks(record, facts).next().is_some()
}

/// Since when a parked session is back.
pub(super) fn back_since(record: &SessionRecord, facts: QueueFacts) -> u64 {
    let day = record.parked_until.filter(|_| facts.park_over);
    let ask = asks_ui::user_asks(record, facts).map(|ask| ask.at).min();
    day.or(ask).unwrap_or_default()
}

/// How a parked session stood when its agent stopped, so the user need not open
/// it to know. `None` when nothing tells.
fn standing(record: &SessionRecord) -> Option<String> {
    if let Some(ask) = open_asks(&record.asks).next() {
        return Some(format!("Asks: {}", ask.title));
    }
    if record.parked_at_work {
        return Some("Stopped mid-work".to_owned());
    }
    if record.done_at.is_some() {
        return Some("Done".to_owned());
    }
    record
        .turn_mark
        .as_ref()
        .filter(|mark| mark.on_others)
        .and_then(TurnMark::wait_reason)
        .map(|reason| format!("Waits: {reason}"))
}

/// What the row of a parked session says under its caption.
pub(super) fn describe(record: &SessionRecord, facts: QueueFacts) -> Option<String> {
    let day = record.parked_until.map(|until| {
        if facts.park_over {
            format!("Parked until {}", day_name(until))
        } else {
            format!("Until {}", day_name(until))
        }
    });
    let parts = [day, standing(record)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Such as "1 January", with the year when it is another one.
pub(super) fn day_name(millis: u64) -> String {
    let now = glib::DateTime::now_local().ok();
    i64::try_from(millis / 1_000)
        .ok()
        .and_then(|seconds| glib::DateTime::from_unix_local(seconds).ok())
        .and_then(|day| {
            let is_this_year = now.is_some_and(|now| now.year() == day.year());
            day.format(if is_this_year { "%-e %B" } else { "%-e %B %Y" })
                .ok()
        })
        .map_or_else(String::new, |text| text.trim().to_owned())
}

/// The start of the day `days` after today.
fn days_from_now(days: i32) -> Option<glib::DateTime> {
    let day = glib::DateTime::now_local().ok()?.add_days(days).ok()?;
    glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), 0, 0, 0.0).ok()
}

impl Workspace {
    /// Asks until which day to park the session, next to its row. A parked one
    /// keeps its place and only gets another day.
    pub(super) fn ask_park_until(&self, id: &str) {
        // The row of its ask, when that stands for the session in the list.
        let Some(row) = self.listed_row_of(id) else {
            return;
        };
        let workspace = self.clone();
        let id = id.to_owned();
        self.choose_day(&row, "Park until this day", move |until| {
            if let Err(error) = workspace.park_session(&id, Some(until), false) {
                workspace.show_error(error);
            }
        });
    }

    /// Asks for a day next to `anchor`, and gives the start of it to `on_day`.
    /// `label` says what the button under the calendar does.
    pub(super) fn choose_day(
        &self,
        anchor: &impl IsA<gtk::Widget>,
        label: &str,
        on_day: impl Fn(u64) + 'static,
    ) {
        // The sidebar's panel stays when a rebuild replaces the rows in it.
        let in_sidebar = anchor.is_ancestor(&self.sidebar_panel);
        let parent = if in_sidebar {
            self.sidebar_panel.clone().upcast::<gtk::Widget>()
        } else {
            anchor.clone().upcast()
        };
        let Some(bounds) = anchor.compute_bounds(&parent) else {
            return;
        };
        let workspace = self.clone();
        let choose = Rc::new(move |day: Option<glib::DateTime>| {
            let until = day
                .and_then(|day| u64::try_from(day.to_unix()).ok())
                .map(|seconds| seconds * 1_000)
                .filter(|until| *until > crate::persist::now_millis());
            match until {
                Some(until) => on_day(until),
                None => workspace.show_error("Choose a day after today"),
            }
        });
        let calendar = gtk::Calendar::new();
        if let Some(tomorrow) = days_from_now(1) {
            calendar.set_date(&tomorrow);
        }
        let park = gtk::Button::with_label(label);
        park.add_css_class("suggested-action");
        let quick = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        quick.set_homogeneous(true);
        let contents = gtk::Box::new(gtk::Orientation::Vertical, 8);
        contents.append(&quick);
        contents.append(&calendar);
        contents.append(&park);
        let popover = gtk::Popover::builder().child(&contents).build();
        popover.set_parent(&parent);
        popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            bounds.x() as i32,
            bounds.y() as i32,
            bounds.width() as i32,
            bounds.height() as i32,
        )));

        // Days until next Monday; today does not count.
        let to_monday = glib::DateTime::now_local().map_or(7, |now| 8 - now.day_of_week());
        for (label, days) in [("Tomorrow", 1), ("Monday", to_monday)] {
            let button = gtk::Button::with_label(label);
            let choose = choose.clone();
            let closing = popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popover) = closing.upgrade() {
                    popover.popdown();
                }
                choose(days_from_now(days));
            });
            quick.append(&button);
        }
        let closing = popover.downgrade();
        park.connect_clicked(move |_| {
            if let Some(popover) = closing.upgrade() {
                popover.popdown();
            }
            let day = calendar.date();
            let start =
                glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), 0, 0, 0.0);
            choose(start.ok());
        });
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    }

    /// The user wants the parked session out of the way for good, whoever parked
    /// it and until when.
    pub(super) fn keep_parked(&self, id: &str) {
        let record = {
            let mut sessions = self.sessions.borrow_mut();
            let Some(session) = sessions.get_mut(id) else {
                return;
            };
            session.record.parked_by_agent = false;
            session.record.parked_until = None;
            session.record.clone()
        };
        self.persist_record(record);
        self.show_park_state(id);
        self.refresh_queue();
    }

    /// Finds the question each parked session ended with, for the ones parked
    /// before agtk kept questions. Runs once: a question the user closed since
    /// must not come back.
    pub(super) fn backfill_parked_questions(&self) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let parked = self
            .sessions
            .borrow()
            .values()
            .map(|session| &session.record)
            .filter(|record| record.is_parked() && standing(record).is_none())
            .filter_map(|record| {
                let provider = AgentProvider::from_kind(record.kind)?;
                let conversation = record.conversation_id.clone()?;
                Some((record.id.clone(), provider, conversation))
            })
            .collect::<Vec<_>>();
        let discovery = self.provider_discovery();
        self.run_slow(
            move || {
                if store.preference(QUESTIONS_READ_PREFERENCE)?.is_some() {
                    return Ok(Vec::new());
                }
                let found = parked
                    .into_iter()
                    .filter_map(|(id, provider, conversation)| {
                        let turn = discovery.last_turn(provider, &conversation).ok()??;
                        let question = plain_question(closing_question(&turn.answer)?);
                        Some((id, question, turn.answer))
                    })
                    .collect::<Vec<_>>();
                store.set_preference(QUESTIONS_READ_PREFERENCE, &serde_json::json!(true))?;
                Ok(found)
            },
            |workspace, result| {
                for (id, question, message) in result.unwrap_or_default() {
                    let record = workspace
                        .sessions
                        .borrow()
                        .get(&id)
                        .map(|session| session.record.clone())
                        .filter(|record| record.is_parked() && record.asks.is_empty());
                    if let Some(mut record) = record {
                        let at = record.waiting_since.or(record.parked_at);
                        let at = at.unwrap_or_default();
                        add_found(&mut record.asks, question, Some(&message), false, at);
                        workspace.save_turn(record);
                        workspace.show_park_state(&id);
                    }
                }
                workspace.refresh_queue();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::queue_ui::{QueueGroup, queue_since};
    use super::*;

    fn parked() -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state: SessionState::Exited,
            parked_at: Some(100),
            ..SessionRecord::discovered("claude-1", PathBuf::from("/unused"))
        }
    }

    fn asking() -> SessionRecord {
        let mut record = parked();
        let title = "Go with B?".to_owned();
        add_found(&mut record.asks, title, None, false, 50);
        record
    }

    #[test]
    fn a_question_stays_silent_when_the_user_parked_it_but_not_an_agent() {
        let mut record = asking();
        let group = |record: &SessionRecord| QueueGroup::of(record, QueueFacts::default());
        assert_eq!(group(&record), QueueGroup::Parked);
        record.parked_by_agent = true;
        assert_eq!(group(&record), QueueGroup::YourTurn);
        assert_eq!(queue_since(&record, QueueFacts::default()), 50);
        record.asks.clear();
        assert_eq!(group(&record), QueueGroup::Parked);
    }

    #[test]
    fn a_session_parked_until_a_day_is_back_on_that_day() {
        let record = SessionRecord {
            parked_until: Some(500),
            ..parked()
        };
        let back = QueueFacts {
            park_over: true,
            ..QueueFacts::default()
        };
        assert_eq!(
            QueueGroup::of(&record, QueueFacts::default()),
            QueueGroup::Parked
        );
        assert_eq!(QueueGroup::of(&record, back), QueueGroup::YourTurn);
        assert_eq!(queue_since(&record, back), 500);
    }

    #[test]
    fn a_parked_row_says_how_the_session_stood() {
        let says = |record: SessionRecord| describe(&record, QueueFacts::default());
        assert_eq!(says(parked()), None);
        assert_eq!(says(asking()).as_deref(), Some("Asks: Go with B?"));
        assert_eq!(
            says(SessionRecord {
                parked_at_work: true,
                ..parked()
            })
            .as_deref(),
            Some("Stopped mid-work")
        );
        let done = SessionRecord {
            done_at: Some(60),
            // Noon, so the day is the same in every time zone near it.
            parked_until: Some(4_102_487_999_000),
            ..parked()
        };
        assert_eq!(says(done).as_deref(), Some("Until 1 January 2100 · Done"));
    }
}
