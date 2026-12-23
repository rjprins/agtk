//! When a session that waits on others comes back to the user because nothing
//! will end the wait any more. See docs/decisions/0012-turn-reports.md.

use super::*;
use crate::persist::TurnMark;

/// What ends a wait at a time usually starts a turn itself, such as a timer of
/// the agent, so it gets a moment for that.
const TIME_GRACE_MILLIS: u64 = 5 * 60 * 1_000;
/// How long a wait without a known end stays quiet before the user should look.
const QUIET_MILLIS: u64 = 3 * 24 * 60 * 60 * 1_000;

/// Why a wait on others is the user's to look at again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaitOver {
    /// The time the agent gave has passed, and no turn came of it.
    TimePassed,
    /// The session it waits for is closed, parked or exited.
    SessionStopped,
    /// Nothing happened for days, and agtk knows of nothing that will.
    Quiet,
}

impl WaitOver {
    /// `awaited` is the session the agent waits for, `None` when it is closed.
    /// `is_watched` says that agtk itself will notice when the wait ends: the
    /// session's pull request is open, or an agent it started works.
    pub(super) fn of(
        mark: &TurnMark,
        awaited: Option<&SessionRecord>,
        is_watched: bool,
        now: u64,
    ) -> Option<Self> {
        if !mark.on_others {
            return None;
        }
        let report = mark.report.as_ref();
        let waits_for_session = report.is_some_and(|report| report.session_id.is_some());
        if waits_for_session
            && awaited
                .is_none_or(|record| record.is_parked() || record.state == SessionState::Exited)
        {
            return Some(Self::SessionStopped);
        }
        if let Some(until) = report.and_then(|report| report.until) {
            return (now > until.saturating_add(TIME_GRACE_MILLIS)).then_some(Self::TimePassed);
        }
        (!is_watched && now.saturating_sub(mark.at) > QUIET_MILLIS).then_some(Self::Quiet)
    }

    /// What the session's row says, with what it waited for.
    pub(super) fn describe(self, reason: Option<&str>) -> String {
        let why = match self {
            Self::TimePassed => "The time it waited for has passed",
            Self::SessionStopped => "The session it waits for has stopped",
            Self::Quiet => "Nothing happened for 3 days",
        };
        reason.map_or_else(|| why.to_owned(), |reason| format!("{why}: {reason}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::persist::WaitReport;

    const HOUR: u64 = 60 * 60 * 1_000;

    fn mark(until: Option<u64>, session_id: Option<&str>) -> TurnMark {
        TurnMark {
            on_others: true,
            at: HOUR,
            pr_id: None,
            report: Some(WaitReport {
                until,
                session_id: session_id.map(str::to_owned),
                ..WaitReport::default()
            }),
            reason: None,
        }
    }

    fn session(state: SessionState) -> SessionRecord {
        SessionRecord {
            state,
            ..SessionRecord::discovered("manager", PathBuf::from("/unused"))
        }
    }

    #[test]
    fn a_wait_until_a_time_is_over_a_moment_after_it() {
        let mark = mark(Some(200 * HOUR), None);
        // However long that takes, and also without anything agtk can watch.
        assert_eq!(WaitOver::of(&mark, None, false, 200 * HOUR), None);
        assert_eq!(WaitOver::of(&mark, None, false, 200 * HOUR + 60_000), None);
        assert_eq!(
            WaitOver::of(&mark, None, true, 201 * HOUR),
            Some(WaitOver::TimePassed)
        );
    }

    #[test]
    fn a_wait_for_a_session_is_over_once_that_one_stopped() {
        let mark = mark(Some(200 * HOUR), Some("manager"));
        let at = |record: Option<&SessionRecord>| WaitOver::of(&mark, record, false, 2 * HOUR);
        assert_eq!(at(Some(&session(SessionState::Idle))), None);
        let mut parked = session(SessionState::Exited);
        parked.parked_at = Some(1);
        for stopped in [None, Some(&parked), Some(&session(SessionState::Exited))] {
            assert_eq!(at(stopped), Some(WaitOver::SessionStopped));
        }
    }

    #[test]
    fn a_wait_without_an_end_comes_back_after_quiet_days() {
        let by_agent = mark(None, None);
        let by_user = TurnMark {
            report: None,
            ..by_agent.clone()
        };
        for mark in [by_agent, by_user] {
            let at = |watched, now| WaitOver::of(&mark, None, watched, now);
            assert_eq!(at(false, 70 * HOUR), None);
            assert_eq!(at(false, 74 * HOUR), Some(WaitOver::Quiet));
            assert_eq!(at(true, 740 * HOUR), None);
        }
        let taken_back = TurnMark {
            on_others: false,
            ..mark(None, None)
        };
        assert_eq!(WaitOver::of(&taken_back, None, false, 740 * HOUR), None);
    }

    #[test]
    fn the_row_says_why_it_came_back_and_what_it_waited_for() {
        assert_eq!(
            WaitOver::TimePassed.describe(Some("deploy to DEV")),
            "The time it waited for has passed: deploy to DEV"
        );
        assert_eq!(
            WaitOver::Quiet.describe(None),
            "Nothing happened for 3 days"
        );
    }
}
