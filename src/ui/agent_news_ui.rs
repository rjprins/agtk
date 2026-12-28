//! Tells an agent that another one it follows stopped, and passes on messages
//! to the agent that started a session. See docs/decisions/0011-agent-news.md.

use super::pr_news_ui::{has_rested, takes_news};
use super::queue_ui::{QueueFacts, standing_report, turn_waiting_since};
use super::turn_end_ui::is_done;
use super::*;
use crate::agent_news::{FollowRefusal, SeenSession, Stop, Wait};
use crate::agent_status;
use crate::control::{SessionMessageManagerParams, SessionNotifyWhenDoneParams};
use crate::persist::now_millis;
use std::time::Instant;

pub(super) const AGENT_NEWS_PREFERENCE: &str = "agentNews";

const NOT_AN_AGENT: &str = "only an agent that runs in an agtk session can ask this";

/// How the session's agent came to rest, or `None` while it works or will go
/// on. An agent that waits for one it started itself is not done yet, and a
/// parked or shelved one goes on when the user picks it up again.
fn stop_of(record: &SessionRecord, facts: QueueFacts, now: u64) -> Option<Stop> {
    if record.is_parked() || record.shelved.is_some() || !has_rested(record, now) {
        return None;
    }
    match record.state {
        SessionState::Exited => Some(Stop::Exited),
        SessionState::Waiting => Some(Stop::Asks),
        SessionState::Ready | SessionState::Idle if facts.started_working => None,
        SessionState::Ready | SessionState::Idle => Some(
            if let Some(ask) = asks_ui::user_asks(record, facts).next() {
                Stop::AsksUser(ask.title.clone())
            } else if let Some(ask) = asks_ui::manager_asks(record, facts).next() {
                Stop::AsksManager(ask.title.clone())
            } else if let Some((_, report)) = standing_report(record, facts) {
                Stop::WaitsOnOthers(Wait {
                    reason: report.reason.clone(),
                    session: report.session_id.clone(),
                    names_user: report.reason.as_deref().is_some_and(names_user),
                })
            } else if is_done(record, facts) {
                Stop::Done
            } else {
                Stop::TurnEnded
            },
        ),
        SessionState::Busy | SessionState::Running | SessionState::Reconnecting => None,
    }
}

/// Whether a reason to wait names the user, as an agent that waits for their
/// approval writes it.
fn names_user(reason: &str) -> bool {
    let login = glib::user_name().to_string_lossy().to_lowercase();
    let real_name = glib::real_name().to_string_lossy().to_lowercase();
    let first_name = real_name.split_whitespace().next().unwrap_or_default();
    has_word(reason, &["user", &login, first_name])
}

fn has_word(text: &str, wanted: &[&str]) -> bool {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && wanted.contains(&word))
}

/// Whether the session's agent left work running that goes on without it.
fn has_background_work(session: &SessionView) -> bool {
    agent_status::rules_for(session.record.kind)
        .has_background_work(&status_ui::screen_text(&session.terminal))
}

impl Workspace {
    /// The agent that sent the request, from the session it runs in.
    pub(super) fn asking_agent(&self, pending: &PendingRequest) -> Option<SessionRecord> {
        let origin = pending.request.origin_session_id.as_deref()?;
        self.sessions
            .borrow()
            .get(origin)
            .map(|session| session.record.clone())
            .filter(|record| status_ui::is_agent(record.kind))
    }

    /// Answers `session.notify_when_done`: the calling agent wants to hear each
    /// time the session stops, or no longer.
    pub(super) fn notify_when_done(
        &self,
        params: SessionNotifyWhenDoneParams,
        pending: PendingRequest,
    ) {
        let session_id = params.session_id;
        let record = self
            .sessions
            .borrow()
            .get(&session_id)
            .map(|session| session.record.clone());
        let Some(record) = record else {
            let id = pending.request.id.clone();
            let _ = pending.respond(session_not_found(id, &session_id));
            return;
        };
        let result = match self.asking_agent(&pending) {
            None => Err(NOT_AN_AGENT),
            Some(listener) if !params.notify => {
                self.agent_news
                    .borrow_mut()
                    .unfollow(&session_id, &listener.id);
                Ok(())
            }
            Some(_) if !status_ui::is_agent(record.kind) => {
                Err("only an agent's session ends turns")
            }
            Some(listener) => {
                let works = matches!(record.state, SessionState::Busy | SessionState::Running);
                self.agent_news
                    .borrow_mut()
                    .follow(&session_id, &record.name, &listener.id, works)
                    .map_err(|refusal| match refusal {
                        FollowRefusal::Itself => "an agent cannot follow its own session",
                        FollowRefusal::Circle => {
                            "that session already hears about yours, so you would wake each other \
                             without end"
                        }
                    })
            }
        };
        if let Err(reason) = result {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not follow the session",
                reason.to_owned(),
            );
            return;
        }
        self.save_agent_news();
        self.respond_session_summary(pending, session_id, "Could not follow the session");
    }

    /// Answers `session.message_manager`: passes text on to the agent that
    /// started the calling one.
    pub(super) fn message_manager(
        &self,
        params: SessionMessageManagerParams,
        pending: PendingRequest,
    ) {
        let result = self
            .asking_agent(&pending)
            .ok_or(NOT_AN_AGENT)
            .and_then(|sender| {
                let manager_id = sender
                    .started_by
                    .clone()
                    .ok_or("no agent started this session")?;
                let manager = self
                    .sessions
                    .borrow()
                    .get(&manager_id)
                    .map(|session| session.record.clone())
                    .ok_or("the session that started this one is closed")?;
                if !status_ui::is_agent(manager.kind) {
                    return Err("the session that started this one has no agent");
                }
                let is_kept = self.agent_news.borrow_mut().send(
                    &sender.id,
                    &sender.name,
                    &manager.id,
                    &params.text,
                    now_millis(),
                );
                is_kept
                    .then_some(manager)
                    .ok_or("too many of your messages still wait for that agent")
            });
        let manager = match result {
            Ok(manager) => manager,
            Err(reason) => {
                self.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not send the message",
                    reason.to_owned(),
                );
                return;
            }
        };
        self.save_agent_news();
        let response = serde_json::json!({
            "managerId": manager.id,
            "managerName": manager.name,
            "managerState": manager.state,
        });
        // Queue behind the save, so the caller observes a durable message.
        self.run_io(
            || Ok(()),
            move |_, _| {
                let id = pending.request.id.clone();
                let _ = pending.respond(ControlResponse::success(id, response));
            },
        );
    }

    /// Tells each agent about the ones it follows and the messages for it, once
    /// it rests at its prompt.
    pub(super) fn deliver_agent_news(&self) {
        // Sessions come in together with the saved news.
        if self.agent_news.borrow().is_empty() || self.store.borrow().is_none() {
            return;
        }
        let now = now_millis();
        let facts = self.queue_facts();
        let changed = {
            let sessions = self.sessions.borrow();
            self.agent_news.borrow_mut().observe(now, |id| {
                let session = sessions.get(id)?;
                let record = &session.record;
                let facts = facts.get(id).copied().unwrap_or_default();
                let stop = stop_of(record, facts, now).filter(|_| {
                    session
                        .tracker
                        .is_settled(session.hook_signal, Instant::now())
                });
                Some(SeenSession {
                    name: record.name.clone(),
                    has_background_work: stop == Some(Stop::TurnEnded)
                        && has_background_work(session),
                    stop,
                    rests_since: turn_waiting_since(record),
                })
            })
        };
        if changed {
            self.save_agent_news();
        }
        let ready = {
            let sessions = self.sessions.borrow();
            self.agent_news
                .borrow()
                .listeners_with_news(now)
                .into_iter()
                .filter_map(|id| sessions.get(&id))
                .filter(|session| takes_news(session))
                .map(|session| (session.record.id.clone(), session.record.name.clone()))
                .collect::<Vec<_>>()
        };
        for (id, name) in ready {
            let Some(message) = self.agent_news.borrow().message(&id) else {
                continue;
            };
            let prompt = self.with_turn_notes(&id, &message.prompt);
            if !self.send_agent_prompt(&id, &prompt) {
                continue;
            }
            self.agent_news.borrow_mut().mark_heard(&message);
            self.save_agent_news();
            self.overlay.add_toast(plain_toast(&format!(
                "Sent {name} the news from its agents"
            )));
        }
    }

    /// The sessions whose agents hear when this one stops.
    pub(super) fn agent_listeners(&self, id: &str) -> Vec<String> {
        self.agent_news
            .borrow()
            .listeners(id)
            .map(str::to_owned)
            .collect()
    }

    /// The session's agent got to work, so its next stop is news.
    pub(super) fn note_agent_work(&self, id: &str) {
        let by_user = self
            .sessions
            .borrow()
            .get(id)
            .is_some_and(|session| session.prompt_watch.is_by_user());
        let changed = self.agent_news.borrow_mut().note_work(id, by_user);
        if changed {
            self.save_agent_news();
        }
    }

    /// Another agent typed into the session, so what it does is no longer only
    /// the user's.
    pub(super) fn note_agent_input(&self, id: &str) {
        let changed = self.agent_news.borrow_mut().note_input(id);
        if changed {
            self.save_agent_news();
        }
    }

    /// The agent that closes a session itself does not need to hear it closed.
    pub(super) fn forget_closed_by(&self, session_id: &str, pending: &PendingRequest) {
        let Some(origin) = pending.request.origin_session_id.as_deref() else {
            return;
        };
        let changed = self.agent_news.borrow_mut().unfollow(session_id, origin);
        if changed {
            self.save_agent_news();
        }
    }

    pub(super) fn save_agent_news(&self) {
        if let Ok(value) = serde_json::to_value(&*self.agent_news.borrow()) {
            self.save_preference(AGENT_NEWS_PREFERENCE, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Stop, Wait, has_word, stop_of};
    use crate::persist::{SessionRecord, TurnMark, WaitReport};
    use crate::session::{SessionKind, SessionState};
    use crate::ui::queue_ui::QueueFacts;
    use std::path::PathBuf;

    const NOW: u64 = 1_000_000;

    fn agent(state: SessionState) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state,
            state_changed_at: 1,
            ..SessionRecord::discovered("worker", PathBuf::from("/unused"))
        }
    }

    fn stop(record: &SessionRecord) -> Option<Stop> {
        stop_of(record, QueueFacts::default(), NOW)
    }

    #[test]
    fn only_an_agent_at_rest_has_stopped() {
        for (state, expected) in [
            (SessionState::Busy, None),
            (SessionState::Reconnecting, None),
            (SessionState::Ready, Some(Stop::TurnEnded)),
            (SessionState::Idle, Some(Stop::TurnEnded)),
            (SessionState::Waiting, Some(Stop::Asks)),
            (SessionState::Exited, Some(Stop::Exited)),
        ] {
            assert_eq!(stop(&agent(state)), expected, "{state:?}");
        }
        // It may go on after all.
        let mut just_ended = agent(SessionState::Ready);
        just_ended.state_changed_at = NOW - 1_000;
        assert_eq!(stop(&just_ended), None);
        let mut parked = agent(SessionState::Exited);
        parked.parked_at = Some(1);
        assert_eq!(stop(&parked), None);
    }

    #[test]
    fn an_agent_that_waits_for_its_own_agents_is_not_done() {
        let facts = QueueFacts {
            started_working: true,
            ..QueueFacts::default()
        };
        assert_eq!(stop_of(&agent(SessionState::Ready), facts, NOW), None);
        // A question holds it up all the same.
        assert_eq!(
            stop_of(&agent(SessionState::Waiting), facts, NOW),
            Some(Stop::Asks)
        );
    }

    #[test]
    fn a_reason_names_the_user_only_as_a_word_of_its_own() {
        let names = |reason: &str| has_word(reason, &["user", "sam", ""]);
        assert!(names("Sam's approval for the PR"));
        assert!(names("a decision of the user"));
        assert!(!names("the same deploy, for all users"));
        assert!(!names(""));
    }

    #[test]
    fn a_report_that_it_waits_on_others_goes_along() {
        let mut record = agent(SessionState::Ready);
        record.turn_mark = Some(TurnMark {
            on_others: true,
            at: 2,
            pr_id: None,
            report: Some(WaitReport {
                reason: Some("deploy".to_owned()),
                ..WaitReport::default()
            }),
            reason: None,
        });
        assert_eq!(
            stop(&record),
            Some(Stop::WaitsOnOthers(Wait {
                reason: Some("deploy".to_owned()),
                ..Wait::default()
            }))
        );
    }
}
