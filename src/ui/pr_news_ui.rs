//! Tells an agent the news on the pull request it works on: failed builds,
//! comments, votes, merge conflicts, and that it merged or was abandoned. See
//! docs/decisions/0004-pr-agent-notifications.md.

use std::collections::{BTreeMap, BTreeSet};

use super::azure_ui::{LoadedPrContext, in_project, pr_cache_key, review_pr_id};
use super::*;
use crate::agent_status;
use crate::azure::PrAttention;
use crate::persist::now_millis;

pub(super) const PR_NEWS_PREFERENCE: &str = "prNews";

/// How long an agent rests before it hears news, so a turn that goes on after
/// all, or an agent that just started, is not cut off.
const REST_BEFORE_NEWS_MILLIS: u64 = 5_000;

/// The one session that hears the news on a PR, of those on its branch: two
/// agents in a worktree must not both start on the same failed build. The one
/// that heard it before goes on. Else it is the first in the list that none of
/// the others started, as a review of the work was. A session whose agent is
/// stopped only counts when no other one runs.
fn news_recipient<'a>(
    candidates: &[&'a SessionRecord],
    current: Option<&str>,
) -> Option<&'a SessionRecord> {
    let runs = |record: &SessionRecord| record.state != SessionState::Exited && !record.is_parked();
    let any_runs = candidates.iter().any(|record| runs(record));
    let pool = candidates
        .iter()
        .copied()
        .filter(|record| !any_runs || runs(record))
        .collect::<Vec<_>>();
    let is_started_by_another = |record: &SessionRecord| {
        pool.iter()
            .any(|other| record.started_by.as_deref() == Some(other.id.as_str()))
    };
    pool.iter()
        .copied()
        .find(|record| Some(record.id.as_str()) == current)
        .or_else(|| {
            pool.iter()
                .copied()
                .min_by_key(|record| (is_started_by_another(record), record.position))
        })
}

/// Whether a session can be the one to hear news: an agent, and not one that
/// agtk started to review the PR.
fn can_hear_news(record: &SessionRecord) -> bool {
    status_ui::is_agent(record.kind) && review_pr_id(&record.name).is_none()
}

impl Workspace {
    /// The PR each session is linked to now, by session id.
    pub(super) fn linked_pr_ids(&self) -> HashMap<String, u64> {
        self.session_pr_cache
            .borrow()
            .iter()
            .map(|(session, pull_request)| (session.clone(), pull_request.id))
            .collect()
    }

    /// Whether an agent runs in a project on Azure DevOps, or in one agtk has
    /// not looked at yet.
    pub(super) fn has_agents_on_azure(&self) -> bool {
        let projects = self.azure_projects.borrow();
        self.sessions.borrow().values().any(|session| {
            can_hear_news(&session.record)
                && session.control.is_some()
                && session.record.state != SessionState::Exited
                && session.record.project_root.as_ref().is_some_and(|root| {
                    projects
                        .get(root.to_string_lossy().as_ref())
                        .is_none_or(Option::is_some)
                })
        })
    }

    /// Takes in what a poll found on the user's own PRs that sessions work on.
    /// `linked_before` is the sessions' PRs before the poll: one that closed has
    /// left its session by now.
    pub(super) fn observe_pr_news(
        &self,
        loaded: &LoadedPrContext,
        linked_before: &HashMap<String, u64>,
    ) {
        let context = &loaded.context;
        let project = pr_cache_key(&context.project_root);
        let records = self
            .sessions
            .borrow()
            .values()
            .map(|session| session.record.clone())
            .filter(|record| can_hear_news(record) && in_project(record, context))
            .collect::<Vec<_>>();
        let linked = self.session_pr_cache.borrow().clone();
        let active = context.pull_requests.iter().map(|item| &item.pull_request);
        let merged = records
            .iter()
            .filter_map(|record| linked.get(&record.id))
            .filter(|pull_request| pull_request.is_merged());
        let mut own = BTreeMap::new();
        for pull_request in active.chain(&loaded.settled.linked).chain(merged) {
            if pull_request.is_own_author {
                own.entry(pull_request.id).or_insert(pull_request);
            }
        }
        let before = serde_json::to_value(&*self.pr_news.borrow()).ok();
        let mut watched = BTreeSet::new();
        for pull_request in own.into_values() {
            let on_pr = |pr_of: &dyn Fn(&str) -> Option<u64>| {
                records
                    .iter()
                    .filter(|record| pr_of(&record.id) == Some(pull_request.id))
                    .collect::<Vec<_>>()
            };
            let mut candidates = on_pr(&|id| linked.get(id).map(|linked| linked.id));
            if candidates.is_empty() && pull_request.status != "active" {
                candidates = on_pr(&|id| linked_before.get(id).copied());
            }
            let mut news = self.pr_news.borrow_mut();
            let Some(recipient) = news_recipient(&candidates, news.session(pull_request)) else {
                continue;
            };
            let is_new = loaded.changed.contains(&pull_request.id)
                && context.pull_requests.iter().any(|item| {
                    item.pull_request.id == pull_request.id
                        && item.attention == Some(PrAttention::New)
                });
            let sent = self.sent_pr_comments.borrow();
            news.observe(
                pull_request,
                &project,
                &recipient.id,
                context.current_user.as_deref(),
                is_new,
                |comment| sent.contains(comment),
            );
            watched.insert(pull_request.url.clone());
        }
        self.pr_news
            .borrow_mut()
            .retain(&project, &watched, |session| {
                records.iter().any(|record| record.id == session)
            });
        if serde_json::to_value(&*self.pr_news.borrow()).ok() != before {
            self.save_pr_news();
        }
        self.deliver_pr_news();
    }

    pub(super) fn save_pr_news(&self) {
        if let Ok(value) = serde_json::to_value(&*self.pr_news.borrow()) {
            self.save_preference(PR_NEWS_PREFERENCE, value);
        }
    }

    /// Sends each agent the news on its PR once it rests at its prompt.
    pub(super) fn deliver_pr_news(&self) {
        let ready = {
            let news = self.pr_news.borrow();
            self.sessions
                .borrow()
                .values()
                .filter(|session| news.has_news(&session.record.id) && takes_news(session))
                .map(|session| (session.record.id.clone(), session.record.name.clone()))
                .collect::<Vec<_>>()
        };
        for (id, name) in ready {
            let turn_ended_at = self
                .sessions
                .borrow()
                .get(&id)
                .and_then(|session| session.prompt_watch.turn_ended_at());
            if let Some(ended_at) = turn_ended_at
                && self.pr_news.borrow_mut().skip_known_merges(&id, ended_at)
            {
                self.save_pr_news();
            }
            let Some(message) = self.pr_news.borrow().message(&id) else {
                continue;
            };
            let prompt = self.with_turn_notes(&id, &message.prompt);
            if !self.send_agent_prompt(&id, &prompt) {
                continue;
            }
            self.pr_news.borrow_mut().mark_heard(&message);
            self.save_pr_news();
            self.remember_sent_pr_comments(message.comments.iter().copied());
            self.overlay.add_toast(plain_toast(&format!(
                "Sent the news on PR #{} to {name}",
                message.pr_id
            )));
        }
    }
}

/// Whether the session's state has lasted, so a turn that goes on after all is
/// no longer likely.
pub(super) fn has_rested(record: &SessionRecord, now: u64) -> bool {
    now.saturating_sub(status_ui::state_since(record)) >= REST_BEFORE_NEWS_MILLIS
}

/// Whether what the user answers to an ask can go to the agent now. One at work
/// takes it along; a dialog would take the text for a choice.
pub(super) fn takes_answer(session: &SessionView) -> bool {
    let record = &session.record;
    let is_there = matches!(
        record.state,
        SessionState::Busy | SessionState::Running | SessionState::Ready | SessionState::Idle
    ) && !record.is_parked()
        && session.control.is_some();
    is_there
        && agent_status::rules_for(record.kind)
            .shows_input(&status_ui::screen_text(&session.terminal))
}

/// Whether the agent rests at its input box, with nothing in it that the user
/// is typing. A suggested prompt in the box looks the same as a draft, so only
/// text the user typed holds the news back.
pub(super) fn takes_news(session: &SessionView) -> bool {
    let record = &session.record;
    let rests = matches!(record.state, SessionState::Ready | SessionState::Idle)
        && has_rested(record, now_millis());
    if !rests || record.is_parked() || session.control.is_none() {
        return false;
    }
    let rules = agent_status::rules_for(record.kind);
    let screen = status_ui::screen_text(&session.terminal);
    let is_drafting =
        session.input_tracker.borrow().has_draft() && rules.composer_has_text(&screen);
    rules.shows_input(&screen) && !is_drafting
}

#[cfg(test)]
mod tests {
    use super::{can_hear_news, news_recipient};
    use crate::persist::SessionRecord;
    use crate::session::{SessionKind, SessionState};
    use std::path::PathBuf;

    fn agent(id: &str, position: i64) -> SessionRecord {
        SessionRecord {
            kind: SessionKind::Claude,
            state: SessionState::Idle,
            position,
            ..SessionRecord::discovered(id, PathBuf::from("/unused"))
        }
    }

    fn hears(candidates: &[&SessionRecord], current: Option<&str>) -> Option<String> {
        news_recipient(candidates, current).map(|record| record.id.clone())
    }

    #[test]
    fn one_session_hears_the_news_on_a_pr() {
        let mut lead = agent("lead", 5);
        let mut review = agent("review", 1);
        review.started_by = Some("lead".to_owned());
        let other = agent("other", 7);
        assert_eq!(hears(&[], None), None);
        // The one that asked for the review, though the review is higher up.
        let all = [&review, &lead, &other];
        assert_eq!(hears(&all, None).as_deref(), Some("lead"));
        // Whoever heard the last news goes on.
        assert_eq!(hears(&all, Some("other")).as_deref(), Some("other"));
        assert_eq!(hears(&all, Some("closed")).as_deref(), Some("lead"));
        // A stopped agent gives way to one that runs, and keeps the news alone.
        lead.parked_at = Some(1);
        assert_eq!(
            hears(&[&review, &lead], Some("lead")).as_deref(),
            Some("review")
        );
        assert_eq!(hears(&[&lead], None).as_deref(), Some("lead"));
    }

    #[test]
    fn shells_and_reviews_hear_no_news() {
        assert!(can_hear_news(&agent("a", 0)));
        let mut review = agent("a", 0);
        review.name = "review: PR #7".to_owned();
        assert!(!can_hear_news(&review));
        let shell = SessionRecord::discovered("s", PathBuf::from("/unused"));
        assert!(!can_hear_news(&shell));
    }
}
