//! Sessions that another session's agent started, such as the ones a manager
//! hands work to: the link to the session that started them.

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

impl Workspace {
    /// `record` just started in the place of `replaced`. Keeps the links
    /// between a session and the ones it started, whichever of them restarts
    /// first when they restart together.
    pub(super) fn follow_relaunch(&self, record: &mut SessionRecord, replaced: Option<&str>) {
        if let Some(replaced) = replaced {
            self.relaunched_sessions
                .borrow_mut()
                .insert(replaced.to_owned(), record.id.clone());
        }
        let relaunched = self.relaunched_sessions.borrow();
        let mut moved = Vec::new();
        if relink(record, &relaunched) {
            moved.push(record.clone());
        }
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

/// Points the record at its starter's current id. Returns whether that changed it.
fn relink(record: &mut SessionRecord, relaunched: &HashMap<String, String>) -> bool {
    let Some(started_by) = record.started_by.as_deref() else {
        return false;
    };
    let current = current_starter(started_by, relaunched);
    if current == started_by {
        return false;
    }
    record.started_by = Some(current.to_owned());
    true
}

#[cfg(test)]
mod tests {
    use super::relink;
    use crate::persist::SessionRecord;
    use std::collections::HashMap;
    use std::path::PathBuf;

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
