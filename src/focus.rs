//! Focus mode: the session list shows only a chosen set of sessions until the
//! user exits it. Everything else keeps running, out of sight.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PREFERENCE_KEY: &str = "focusMode";

/// The focus set and whether focus mode is on. The set outlives the mode, so
/// the next focus block can start from it again.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FocusMode {
    pub active: bool,
    pub session_ids: BTreeSet<String>,
}

impl FocusMode {
    /// A broken saved value starts with focus mode off rather than failing the load.
    pub fn from_value_lossy(value: Value) -> Self {
        serde_json::from_value(value).unwrap_or_default()
    }

    /// Whether focus mode keeps this session out of the list. A window in
    /// focus mode shows exactly its set; any other window hides the sessions
    /// another window holds in focus.
    pub fn hides(&self, id: &str, held_elsewhere: bool) -> bool {
        if self.active {
            !self.session_ids.contains(id)
        } else {
            held_elsewhere
        }
    }

    /// Whether this focus set is on and holds the session.
    pub fn holds(&self, id: &str) -> bool {
        self.active && self.session_ids.contains(id)
    }

    /// Turns focus mode on with exactly these sessions.
    pub fn enter(&mut self, ids: impl IntoIterator<Item = String>) {
        self.session_ids = ids.into_iter().collect();
        self.active = true;
    }

    /// Turns focus mode off and keeps the set for next time.
    pub fn exit(&mut self) -> bool {
        std::mem::replace(&mut self.active, false)
    }

    /// Another window's focus took these sessions: a session is in at most
    /// one focus set. Focus mode turns off once its set is empty. True when
    /// the set changed.
    pub fn release(&mut self, ids: &BTreeSet<String>) -> bool {
        let before = self.session_ids.len();
        self.session_ids.retain(|id| !ids.contains(id));
        if self.session_ids.len() == before {
            return false;
        }
        if self.session_ids.is_empty() {
            self.active = false;
        }
        true
    }

    /// The user takes a session out of focus: it hides like any other.
    /// Focus mode turns off once its set is empty. True when the set changed.
    pub fn remove(&mut self, id: &str) -> bool {
        if !self.active {
            return false;
        }
        self.release(&BTreeSet::from([id.to_owned()]))
    }

    /// A session that starts while focus mode is on shows: it joins the set.
    /// True when the set changed.
    pub fn join(&mut self, id: &str) -> bool {
        self.active && self.session_ids.insert(id.to_owned())
    }

    /// A closed session leaves the set. True when the set changed.
    pub fn forget(&mut self, id: &str) -> bool {
        self.session_ids.remove(id)
    }

    /// Drops sessions that no longer exist, such as those closed while agtk
    /// was not running. True when the set changed.
    pub fn retain_live(&mut self, is_live: impl Fn(&str) -> bool) -> bool {
        let before = self.session_ids.len();
        self.session_ids.retain(|id| is_live(id));
        self.session_ids.len() != before
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Which of these focus sets a session of some project joins when no window
/// started it: the set in focus mode that holds the most of the project's
/// sessions, the first on a tie. `None` when no set in focus mode holds one.
pub fn project_holder<'a>(
    modes: impl IntoIterator<Item = &'a FocusMode>,
    in_project: impl Fn(&str) -> bool,
) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, mode) in modes.into_iter().enumerate() {
        let held = if mode.active {
            mode.session_ids.iter().filter(|id| in_project(id)).count()
        } else {
            0
        };
        if held > 0 && best.is_none_or(|(_, most)| held > most) {
            best = Some((index, held));
        }
    }
    best.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn focus(ids: &[&str]) -> FocusMode {
        let mut mode = FocusMode::default();
        mode.enter(ids.iter().map(|id| (*id).to_owned()));
        mode
    }

    #[test]
    fn only_sessions_outside_the_set_are_hidden_and_only_while_it_is_on() {
        let mut mode = focus(&["a"]);
        assert!(!mode.hides("a", false));
        assert!(mode.hides("b", false));
        assert!(
            !mode.hides("a", true),
            "a window in focus shows its own set"
        );
        assert!(mode.exit());
        assert!(!mode.hides("b", false));
        assert!(
            mode.hides("b", true),
            "out of focus, another window's set hides"
        );
        assert!(!mode.exit(), "exiting twice changes nothing");
    }

    #[test]
    fn exiting_keeps_the_set_for_the_next_focus_block() {
        let mut mode = focus(&["a", "b"]);
        mode.exit();
        assert_eq!(mode.session_ids.len(), 2);
        mode.enter(["c".to_owned()]);
        assert!(mode.hides("a", false), "entering again replaces the set");
    }

    #[test]
    fn new_sessions_join_only_while_focus_mode_is_on() {
        let mut mode = FocusMode::default();
        assert!(!mode.join("new"));
        assert!(mode.session_ids.is_empty());
        let mut mode = focus(&["a"]);
        assert!(mode.join("new"));
        assert!(!mode.join("new"));
        assert!(!mode.hides("new", false));
    }

    #[test]
    fn closed_sessions_leave_the_set_and_focus_mode_stays_on() {
        let mut mode = focus(&["a", "b"]);
        assert!(mode.forget("a"));
        assert!(!mode.forget("a"));
        assert!(mode.retain_live(|id| id != "b"));
        assert!(mode.session_ids.is_empty());
        assert!(mode.active);
        assert!(mode.hides("c", false));
    }

    #[test]
    fn removing_a_session_hides_it_and_removing_the_last_ends_focus() {
        let mut mode = focus(&["a", "b"]);
        assert!(mode.remove("a"));
        assert!(mode.hides("a", false));
        assert!(!mode.remove("a"), "removing twice changes nothing");
        assert!(mode.remove("b"));
        assert!(!mode.active);
        let mut kept = focus(&["a"]);
        kept.exit();
        assert!(
            !kept.remove("a"),
            "out of focus mode there is nothing to remove"
        );
        assert!(kept.session_ids.contains("a"));
    }

    #[test]
    fn another_focus_steals_sessions_and_an_emptied_focus_turns_off() {
        let mut mode = focus(&["a", "b"]);
        let taken = |ids: &[&str]| ids.iter().map(|id| (*id).to_owned()).collect();
        assert!(!mode.release(&taken(&["c"])));
        assert!(mode.release(&taken(&["a"])));
        assert!(mode.active && mode.holds("b") && !mode.holds("a"));
        assert!(mode.release(&taken(&["b", "c"])));
        assert!(!mode.active);
        let mut kept = focus(&["a", "b"]);
        kept.exit();
        assert!(kept.release(&taken(&["a"])), "a kept set loses it too");
        assert!(!kept.holds("b"), "an inactive set holds nothing");
    }

    #[test]
    fn a_session_no_window_started_joins_the_focus_that_holds_its_project() {
        let flex = |id: &str| id.starts_with("flex");
        let mut kept = focus(&["flex-1", "flex-2", "flex-3"]);
        kept.exit();
        let other = focus(&["agtk-1"]);
        let one = focus(&["flex-1", "agtk-2"]);
        let two = focus(&["flex-2", "flex-3"]);
        assert_eq!(project_holder([&kept, &other], flex), None);
        assert_eq!(
            project_holder([&kept, &other, &one], flex),
            Some(2),
            "a set out of focus mode holds nothing"
        );
        assert_eq!(project_holder([&one, &two], flex), Some(1));
        assert_eq!(
            project_holder([&one, &focus(&["flex-9"])], flex),
            Some(0),
            "the first set wins a tie"
        );
    }

    #[test]
    fn the_saved_value_round_trips_and_a_broken_one_turns_focus_mode_off() {
        let mode = focus(&["a"]);
        assert_eq!(
            mode.to_value(),
            json!({"active": true, "sessionIds": ["a"]})
        );
        assert_eq!(FocusMode::from_value_lossy(mode.to_value()), mode);
        assert_eq!(
            FocusMode::from_value_lossy(json!({"active": "yes"})),
            FocusMode::default()
        );
    }
}
