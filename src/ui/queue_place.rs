//! Where the Queue view lists a session, and the delay before it moves.

use std::time::Instant;

use super::queue_ui::{QueueFacts, QueueGroup, is_read, queue_since};
use super::*;

/// How long a session must belong in another group before it moves there. Agents
/// stop for a moment and go on, or start for a moment on an Enter that gave them
/// no work, and the row should not jump back and forth with that.
const MOVE_DELAY: Duration = Duration::from_secs(4);

/// A session's place in the queue as the user sees it, which trails its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct QueuePlace {
    pub(super) group: QueueGroup,
    /// Since when the session waits there; the queue sorts on it.
    pub(super) since: u64,
    /// In Nothing to Do: the user has read its last turn, so it is below the rest.
    pub(super) is_read: bool,
    /// Only its asks put the session there, and their rows stand for it.
    by_asks: bool,
    /// How many asks it has in Your Turn.
    asks: usize,
    /// Since when the session belongs in another group.
    leaving: Option<Instant>,
}

impl QueuePlace {
    /// Where the session belongs now.
    pub(super) fn of(record: &SessionRecord, facts: QueueFacts) -> Self {
        let (group, by_asks) = QueueGroup::with_reason(record, facts);
        Self {
            group,
            since: queue_since(record, facts),
            is_read: group == QueueGroup::NothingToDo && is_read(record, facts),
            by_asks,
            asks: asks_ui::user_asks(record, facts).count(),
            leaving: None,
        }
    }

    /// Whether the rows of its asks stand for the session.
    pub(super) const fn is_shown_by_asks(self) -> bool {
        self.by_asks && self.asks > 0
    }

    /// The place after `self` for a session that now belongs in `target`.
    fn toward(self, target: Self, now: Instant) -> Self {
        // Without its asks the session would be nowhere, and once they are there
        // it needs no row of its own.
        let changes_rows = self.by_asks && target.asks == 0 || target.by_asks;
        if (self.group, self.is_read) == (target.group, target.is_read)
            || changes_rows
            || !self.group.follows_agent()
            || !target.group.follows_agent()
        {
            return target;
        }
        let leaving = self.leaving.unwrap_or(now);
        if now.duration_since(leaving) >= MOVE_DELAY {
            return target;
        }
        Self {
            leaving: Some(leaving),
            asks: target.asks,
            ..self
        }
    }

    /// The place of a session the user looks at. An unread one stays above the
    /// read ones until they go on to another, so its row does not move while they
    /// read it.
    fn while_shown(self, target: Self) -> Option<Self> {
        (self.group == QueueGroup::NothingToDo && !self.is_read && target.is_read).then_some(self)
    }

    /// The Queue view's order: by group, what is read below what is not, then the
    /// longest waiting first. Parked and read sessions wait on nothing, so there
    /// the last one comes first.
    pub(super) fn rank(self, position: i64) -> (QueueGroup, bool, u64, i64) {
        let order = if self.group == QueueGroup::Parked || self.is_read {
            u64::MAX - self.since
        } else {
            self.since
        };
        (self.group, self.is_read, order, position)
    }
}

impl SessionView {
    /// Where the queue lists the session.
    pub(super) fn listed_place(&self, facts: QueueFacts) -> QueuePlace {
        self.queue_place
            .get()
            .unwrap_or_else(|| QueuePlace::of(&self.record, facts))
    }
}

impl Workspace {
    /// Brings every session's place in the queue up to date, and returns
    /// whether one changed place.
    pub(super) fn update_queue_places(&self, facts: &HashMap<String, QueueFacts>) -> bool {
        let now = Instant::now();
        let shown = self
            .all_windows()
            .iter()
            .filter_map(Workspace::selected_session_id)
            .collect::<Vec<_>>();
        let mut has_moved = false;
        for session in self.sessions.borrow().values() {
            let facts = facts.get(&session.record.id).copied().unwrap_or_default();
            let target = QueuePlace::of(&session.record, facts);
            let previous = session.queue_place.get();
            let is_shown = shown.contains(&session.record.id);
            let place = previous.map_or(target, |place| {
                place
                    .while_shown(target)
                    .filter(|_| is_shown)
                    .unwrap_or_else(|| place.toward(target, now))
            });
            has_moved |= previous.is_some_and(|previous| {
                let shown =
                    |place: QueuePlace| (place.group, place.is_read, place.asks, place.by_asks);
                shown(previous) != shown(place)
            });
            // The state a session has once agtk is connected again is no move.
            session
                .queue_place
                .set((session.record.state != SessionState::Reconnecting).then_some(place));
        }
        has_moved
    }

    /// Moves the sessions whose delay has passed.
    pub(super) fn settle_queue(&self) {
        let facts = self.queue_facts();
        if self.update_queue_places(&facts) {
            self.refresh_queue();
        }
        self.show_done_marks(&facts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(group: QueueGroup, since: u64) -> QueuePlace {
        QueuePlace {
            group,
            since,
            is_read: false,
            by_asks: false,
            asks: 0,
            leaving: None,
        }
    }

    #[test]
    fn a_session_shown_by_its_asks_never_drops_out_of_the_queue() {
        let now = Instant::now();
        let asks = QueuePlace {
            by_asks: true,
            asks: 1,
            ..place(QueueGroup::YourTurn, 100)
        };
        // Answered, so its rows are gone: it needs one of its own at once.
        let work = place(QueueGroup::Working, 200);
        assert_eq!(asks.toward(work, now), work);
        // It works while the ask stays: the usual delay.
        let work = QueuePlace { asks: 1, ..work };
        assert!(asks.toward(work, now).is_shown_by_asks());
        assert_eq!(work.toward(asks, now), asks);
    }

    #[test]
    fn an_unread_session_keeps_its_place_while_the_user_looks_at_it() {
        let unread = place(QueueGroup::NothingToDo, 100);
        let read = QueuePlace {
            is_read: true,
            ..unread
        };
        assert_eq!(unread.while_shown(read), Some(unread));
        for next in [QueueGroup::Working, QueueGroup::YourTurn] {
            assert_eq!(unread.while_shown(place(next, 200)), None);
        }
        // Once they go on to another it moves down, after the usual delay.
        let now = Instant::now();
        let held = unread.toward(read, now);
        assert!(!held.is_read);
        assert_eq!(held.toward(read, now + MOVE_DELAY), read);
    }

    #[test]
    fn a_short_change_leaves_the_session_in_its_place() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let turn = place(QueueGroup::YourTurn, 100);
        let work = place(QueueGroup::Working, 200);

        let held = turn.toward(work, at(0)).toward(work, at(3));
        assert_eq!((held.group, held.since), (QueueGroup::YourTurn, 100));
        // Back in time, so the next change gets the whole delay again.
        let back = held.toward(turn, at(3));
        assert_eq!(back, turn);
        let held = back.toward(work, at(5)).toward(work, at(8));
        assert_eq!(held.group, QueueGroup::YourTurn);
        assert_eq!(held.toward(work, at(9)), work);
    }

    #[test]
    fn a_session_moves_to_where_it_belongs_once_the_delay_is_over() {
        let start = Instant::now();
        let work = place(QueueGroup::Working, 100);
        let others = place(QueueGroup::WaitingOnOthers, 200);
        let held = work
            .toward(place(QueueGroup::YourTurn, 200), start)
            .toward(others, start + Duration::from_secs(2));
        assert_eq!(held.group, QueueGroup::Working);
        assert_eq!(held.toward(others, start + MOVE_DELAY), others);
    }

    #[test]
    fn what_the_user_chose_moves_the_session_at_once() {
        let now = Instant::now();
        let turn = place(QueueGroup::YourTurn, 100);
        for chosen in [QueueGroup::Parked, QueueGroup::AlwaysOn] {
            let chosen = place(chosen, 200);
            assert_eq!(turn.toward(chosen, now), chosen);
            assert_eq!(chosen.toward(turn, now), turn);
        }
    }
}
