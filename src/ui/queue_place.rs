//! Where the Queue view lists a session, and the delay before it moves.

use std::time::Instant;

use super::queue_ui::{QueueFacts, QueueGroup, queue_since};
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
    /// Since when the session belongs in another group.
    leaving: Option<Instant>,
}

impl QueuePlace {
    /// Where the session belongs now.
    pub(super) fn of(record: &SessionRecord, facts: QueueFacts) -> Self {
        Self {
            group: QueueGroup::of(record, facts),
            since: queue_since(record, facts),
            leaving: None,
        }
    }

    /// The place after `self` for a session that now belongs in `target`.
    fn toward(self, target: Self, now: Instant) -> Self {
        if self.group == target.group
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
            ..self
        }
    }

    /// The Queue view's order: by group, then the longest waiting first. Parked
    /// sessions wait on nothing, so there the last one parked comes first.
    pub(super) fn rank(self, position: i64) -> (QueueGroup, u64, i64) {
        let order = if self.group == QueueGroup::Parked {
            u64::MAX - self.since
        } else {
            self.since
        };
        (self.group, order, position)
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
    /// whether one changed group.
    pub(super) fn update_queue_places(&self, facts: &HashMap<String, QueueFacts>) -> bool {
        let now = Instant::now();
        let mut has_moved = false;
        for session in self.sessions.borrow().values() {
            let facts = facts.get(&session.record.id).copied().unwrap_or_default();
            let target = QueuePlace::of(&session.record, facts);
            let previous = session.queue_place.get();
            let place = previous.map_or(target, |place| place.toward(target, now));
            has_moved |= previous.is_some_and(|previous| previous.group != place.group);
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
            leaving: None,
        }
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
