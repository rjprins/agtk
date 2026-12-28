//! Sessions that another session's agent started, such as the ones a manager
//! hands work to: the link to the session that started them.

use super::queue_ui::QueueGroup;
use super::*;

/// The session that `started_by` names now: a relaunch gives a session a new
/// id, and `relaunched` maps each old id to the one after it.
fn current_starter<'a>(started_by: &'a str, relaunched: &'a HashMap<String, String>) -> &'a str {
    let mut id = started_by;
    // Every relaunch makes a new id, so the chain ends.
    while let Some(next) = relaunched.get(id) {
        id = next;
    }
    id
}

/// The agent whose work the session is part of: the one that started it, or
/// that started its starter, as long as they work in the same project. An
/// assistant that starts a session elsewhere does not manage it.
pub(super) fn manager_of<'a>(
    record: &'a SessionRecord,
    find: impl Fn(&str) -> Option<&'a SessionRecord>,
) -> Option<&'a SessionRecord> {
    let mut seen = vec![record.id.as_str()];
    let mut manager = None;
    let mut current = record;
    while let Some(starter) = current.started_by.as_deref().and_then(&find)
        && status_ui::is_agent(starter.kind)
        && starter.project_root.is_some()
        && starter.project_root == record.project_root
        && !seen.contains(&starter.id.as_str())
    {
        seen.push(&starter.id);
        manager = Some(starter);
        current = starter;
    }
    manager
}

/// The agent that started the session, while it can still answer it: it works
/// in the same project, and is neither parked nor exited.
pub(super) fn live_starter_of<'a>(
    record: &'a SessionRecord,
    find: impl Fn(&str) -> Option<&'a SessionRecord>,
) -> Option<&'a SessionRecord> {
    let starter = record.started_by.as_deref().and_then(find)?;
    let can_answer = starter.id != record.id
        && status_ui::is_agent(starter.kind)
        && starter.project_root.is_some()
        && starter.project_root == record.project_root
        && !starter.is_parked()
        && starter.state != SessionState::Exited;
    can_answer.then_some(starter)
}

/// How the agents an always-on session started stand, such as "5 your turn · 3
/// working". `None` when none is left. Parked sessions wait on nothing.
pub(super) fn started_summary(groups: impl IntoIterator<Item = QueueGroup>) -> Option<String> {
    let (mut your_turn, mut working, mut on_others) = (0, 0, 0);
    for group in groups {
        match group {
            QueueGroup::YourTurn => your_turn += 1,
            QueueGroup::Working => working += 1,
            QueueGroup::WaitingOnOthers => on_others += 1,
            QueueGroup::AlwaysOn
            | QueueGroup::ToRead
            | QueueGroup::Idle
            | QueueGroup::Terminals
            | QueueGroup::Parked => {}
        }
    }
    let parts = [
        (your_turn, "your turn"),
        (working, "working"),
        (on_others, "on others"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, what)| format!("{count} {what}"))
    .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl Workspace {
    /// `record` just started in the place of `replaced`. Keeps the links
    /// between a session and the ones it started, whichever of them restarts
    /// first when they restart together.
    pub(super) fn follow_relaunch(&self, record: &mut SessionRecord, replaced: Option<&str>) {
        if let Some(replaced) = replaced {
            self.move_news(replaced, &record.id);
        }
        if relink(record, &self.relaunched_sessions.borrow()) {
            self.persist_record(record.clone());
        }
        self.relink_sessions();
    }

    /// `closed` is gone, and `copy` has the same conversation. So `copy` now
    /// manages the sessions that `closed` started, and hears their news.
    pub(super) fn hand_over_links(&self, closed: &str, copy: &str) {
        if !self.sessions.borrow().contains_key(copy) {
            return;
        }
        self.move_news(closed, copy);
        self.relink_sessions();
        self.refresh_queue();
    }

    /// From now on `to` stands for `from`, also in the news they wait for.
    fn move_news(&self, from: &str, to: &str) {
        self.relaunched_sessions
            .borrow_mut()
            .insert(from.to_owned(), to.to_owned());
        self.pr_news.borrow_mut().move_session(from, to);
        self.save_pr_news();
        self.agent_news.borrow_mut().move_session(from, to);
        self.save_agent_news();
    }

    fn relink_sessions(&self) {
        let relaunched = self.relaunched_sessions.borrow();
        let mut moved = Vec::new();
        for session in self.sessions.borrow_mut().values_mut() {
            if relink(&mut session.record, &relaunched) {
                moved.push(session.record.clone());
            }
        }
        drop(relaunched);
        for record in moved {
            self.persist_record(record);
        }
    }
}

/// Points the record at the current id of its starter, and of the session it
/// waits for. Returns whether that changed it.
fn relink(record: &mut SessionRecord, relaunched: &HashMap<String, String>) -> bool {
    let awaited = record
        .turn_mark
        .as_mut()
        .and_then(|mark| mark.report.as_mut()?.session_id.as_mut());
    [record.started_by.as_mut(), awaited]
        .into_iter()
        .flatten()
        .fold(false, |changed, id| {
            let current = current_starter(id, relaunched).to_owned();
            let is_new = current != *id;
            *id = current;
            changed || is_new
        })
}

#[cfg(test)]
mod tests {
    use super::{QueueGroup, manager_of, relink, started_summary};
    use crate::persist::SessionRecord;
    use crate::session::SessionKind;
    use std::collections::HashMap;
    use std::path::PathBuf;

    fn agent(id: &str, project: &str, started_by: Option<&str>) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            project_root: Some(PathBuf::from(project)),
            started_by: started_by.map(str::to_owned),
            ..SessionRecord::discovered(id, PathBuf::from("/unused"))
        }
    }

    #[test]
    fn a_wait_for_a_session_follows_it_through_a_restart() {
        let mut record = agent("task", "/flex", None);
        record.turn_mark = Some(crate::persist::TurnMark {
            on_others: true,
            at: 1,
            pr_id: None,
            report: Some(crate::persist::WaitReport {
                session_id: Some("lead".to_owned()),
                ..crate::persist::WaitReport::default()
            }),
            reason: None,
        });
        let relaunched = HashMap::from([("lead".to_owned(), "lead-2".to_owned())]);
        assert!(relink(&mut record, &relaunched));
        assert!(!relink(&mut record, &relaunched));
        let report = record.turn_mark.unwrap().report.unwrap();
        assert_eq!(report.session_id.as_deref(), Some("lead-2"));
        assert_eq!(record.started_by, None);
    }

    #[test]
    fn a_session_is_part_of_the_topmost_starter_in_its_own_project() {
        let records = [
            agent("assistant", "/assistant", None),
            agent("lead", "/flex", Some("assistant")),
            agent("task", "/flex", Some("lead")),
            agent("review", "/flex", Some("task")),
            agent("budget", "/personal", Some("assistant")),
            agent("orphan", "/flex", Some("closed")),
            agent("loop-a", "/flex", Some("loop-b")),
            agent("loop-b", "/flex", Some("loop-a")),
        ];
        let find = |id: &str| records.iter().find(|record| record.id == id);
        let manager = |id: &str| manager_of(find(id).unwrap(), find).map(|m| m.id.as_str());
        assert_eq!(manager("task"), Some("lead"));
        assert_eq!(manager("review"), Some("lead"));
        assert_eq!(manager("lead"), None);
        assert_eq!(manager("budget"), None);
        assert_eq!(manager("orphan"), None);
        assert_eq!(manager("loop-a"), Some("loop-b"));
    }

    #[test]
    fn the_summary_counts_what_still_runs() {
        let groups = [
            QueueGroup::Working,
            QueueGroup::YourTurn,
            QueueGroup::Parked,
            QueueGroup::YourTurn,
        ];
        assert_eq!(
            started_summary(groups).as_deref(),
            Some("2 your turn · 1 working")
        );
        assert_eq!(
            started_summary([QueueGroup::WaitingOnOthers]).as_deref(),
            Some("1 on others")
        );
        assert_eq!(started_summary([QueueGroup::Parked]), None);
    }

    #[test]
    fn a_started_session_follows_every_relaunch_of_its_starter() {
        let mut record = SessionRecord::discovered("task", PathBuf::from("/unused"));
        let relaunched = HashMap::from([
            ("lead-1".to_owned(), "lead-2".to_owned()),
            ("lead-2".to_owned(), "lead-3".to_owned()),
        ]);
        assert!(!relink(&mut record, &relaunched));

        record.started_by = Some("lead-1".to_owned());
        assert!(relink(&mut record, &relaunched));
        assert_eq!(record.started_by.as_deref(), Some("lead-3"));
        assert!(!relink(&mut record, &relaunched));

        record.started_by = Some("other".to_owned());
        assert!(!relink(&mut record, &relaunched));
    }
}
