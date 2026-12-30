//! An ask: one thing an agent needs from the user, or from the agent that
//! started it. It belongs to a session but has a life of its own, so a session
//! can have several and each is settled apart. See docs/decisions/0014-asks.md.

use serde::{Deserialize, Deserializer, Serialize};

use crate::reader::markdown;
use crate::review_comments::Review;
use crate::text::unwrap_pasted_content;

pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_ABOUT_CHARS: usize = 4_000;
pub const MAX_ADVICE_CHARS: usize = 2_000;
pub const MAX_RESULT_CHARS: usize = 600;
pub const MAX_ANSWERS: usize = 4;
pub const MAX_ANSWER_CHARS: usize = 80;
pub const MAX_LINKS: usize = 8;
pub const MAX_LINK_LABEL_CHARS: usize = 80;
pub const MAX_TICKETS: usize = 20;
/// Closed asks a session keeps, so that its agent can open one again.
const KEPT_CLOSED: usize = 5;
/// How much of a message goes along with a question agtk found in it.
const FOUND_ABOUT_CHARS: usize = 1_200;

/// Something to look at before deciding: a web page or a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AskLink {
    pub label: String,
    /// An http(s) address or an absolute path.
    pub url: String,
}

/// An answer the agent suggests, which the user can give with one click.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SuggestedAnswer {
    /// The answer itself, as the user would say it.
    pub text: String,
    /// What happens then. Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// The one the agent would pick.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_advised: bool,
}

/// What the user needs to know to decide without reading the conversation
/// back. Markdown, in the agent's words.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// What the agent would do, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advice: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_answers: Vec<SuggestedAnswer>,
    /// What a yes and a no lead to, from an agent that started before there
    /// were suggested answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_yes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_no: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<AskLink>,
    /// The tickets it is about, by their ID in the ticket system.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tickets: Vec<String>,
}

impl AskContext {
    /// The answers the user can pick from. One that only says what a yes or a
    /// no leads to has those two.
    pub fn answers(&self) -> Vec<SuggestedAnswer> {
        if !self.suggested_answers.is_empty() || (self.if_yes.is_none() && self.if_no.is_none()) {
            return self.suggested_answers.clone();
        }
        [("Yes", &self.if_yes), ("No", &self.if_no)]
            .map(|(text, result)| SuggestedAnswer {
                text: text.to_owned(),
                result: result.clone(),
                is_advised: false,
            })
            .into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    /// Names it for the agent, also after it was closed.
    pub id: String,
    /// What it asks, in one line.
    pub title: String,
    /// Since when it is open, in Unix milliseconds.
    pub at: u64,
    #[serde(flatten)]
    pub context: AskContext,
    /// agtk took it from the agent's message: nobody wrote the context for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_found: bool,
    /// The user started the turn it came from, so it is for them, also when
    /// another agent started the session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub to_user: bool,
    /// The user wants to see it again at this time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub put_off_until: Option<u64>,
    /// The user wrote to the agent while this and others were open. Which one
    /// that answered is for the agent to say, by the end of the turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replied_at: Option<u64>,
    /// What the user answered in the ask's own box, until the agent can take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The comments of a review, for the user to go through one by one. agtk made
    /// this ask itself, from the file that the agent wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<u64>,
}

impl Ask {
    pub const fn is_open(&self) -> bool {
        self.closed_at.is_none()
    }

    /// Whether the user has put it off past `now`.
    pub fn is_put_off(&self, now: u64) -> bool {
        self.put_off_until.is_some_and(|until| until > now)
    }

    /// The prompt that answers this ask. It repeats the question, as the agent
    /// can have asked it long ago or have more of them open. That also keeps an
    /// answer that starts with a slash from running as a command.
    pub fn answer_prompt(&self, answer: &str) -> String {
        // What the user says about a review quotes the comment it is about.
        if self.review.is_some() {
            return answer.to_owned();
        }
        format!("{}\n\n{answer}", self.quote())
    }

    /// The answer the user picked, with what they typed in the box as a remark.
    /// The box can hold their earlier answer, which this one replaces.
    pub fn picked_answer(&self, picked: &str, typed: &str) -> String {
        let typed = typed.trim();
        let is_remark =
            !typed.is_empty() && typed != picked && self.answer.as_deref() != Some(typed);
        if is_remark {
            format!("{picked}\n\n{typed}")
        } else {
            picked.to_owned()
        }
    }

    fn quote(&self) -> String {
        format!("> {}", self.title)
    }

    /// The ask as text for another agent.
    pub fn as_text(&self) -> String {
        let context = &self.context;
        let mut parts = vec![self.title.clone()];
        for (name, text) in [("About", &context.about), ("Advice", &context.advice)] {
            if let Some(text) = text {
                parts.push(format!("{name}: {text}"));
            }
        }
        for answer in context.answers() {
            let name = if answer.is_advised {
                "Advised answer"
            } else {
                "Possible answer"
            };
            let result = answer.result.map(|result| format!("\nThen: {result}"));
            parts.push(format!(
                "{name}: {}{}",
                answer.text,
                result.unwrap_or_default()
            ));
        }
        for link in &context.links {
            parts.push(format!("{}: {}", link.label, link.url));
        }
        if !context.tickets.is_empty() {
            parts.push(format!("Tickets: {}", context.tickets.join(", ")));
        }
        parts.join("\n\n")
    }
}

/// What an agent gives for a new ask, or to change one. Fields it leaves out
/// stay as they were.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskChange {
    pub title: Option<String>,
    pub about: Option<String>,
    pub advice: Option<String>,
    pub suggested_answers: Option<Vec<SuggestedAnswer>>,
    pub if_yes: Option<String>,
    pub if_no: Option<String>,
    pub links: Option<Vec<AskLink>>,
    pub tickets: Option<Vec<String>>,
}

impl AskChange {
    fn apply(self, ask: &mut Ask) {
        let context = &mut ask.context;
        if let Some(title) = self.title {
            ask.title = title;
        }
        for (field, change) in [
            (&mut context.about, self.about),
            (&mut context.advice, self.advice),
            (&mut context.if_yes, self.if_yes),
            (&mut context.if_no, self.if_no),
        ] {
            if change.is_some() {
                *field = change;
            }
        }
        if let Some(answers) = self.suggested_answers {
            context.suggested_answers = answers;
        }
        if let Some(links) = self.links {
            context.links = links;
        }
        if let Some(tickets) = self.tickets {
            context.tickets = tickets;
        }
    }
}

pub fn open_asks(asks: &[Ask]) -> impl Iterator<Item = &Ask> {
    asks.iter().filter(|ask| ask.is_open())
}

/// The open asks that a message to the agent can answer: those without an answer
/// on its way. The comments of a review are settled one by one, and what the user
/// says about them meanwhile settles nothing.
pub fn unanswered(asks: &[Ask]) -> impl Iterator<Item = &Ask> {
    open_asks(asks).filter(|ask| ask.answer.is_none() && ask.review.is_none())
}

/// Puts the comments of a review among the asks, or in the ask that has them
/// already, with what the user decided there. Returns its ID when it is open.
pub fn put_review(asks: &mut Vec<Ask>, review: Review, now: u64) -> Option<String> {
    let known = asks
        .iter()
        .rposition(|ask| is_review_of(ask, review.pull_request));
    let review = match known.and_then(|index| asks[index].review.as_ref()) {
        Some(before) => review.with_decisions_of(before),
        None => review,
    };
    let is_settled = review.is_settled();
    let change = review_change(&review);
    let id = match known {
        Some(index) => {
            let ask = &mut asks[index];
            change.apply(ask);
            // The agent wrote something new, so it is back when it was put off.
            ask.put_off_until = None;
            if is_settled {
                ask.closed_at.get_or_insert(now);
            } else if ask.closed_at.take().is_some() {
                ask.at = now;
            }
            ask.id.clone()
        }
        None if is_settled => return None,
        None => add(asks, change, true, now),
    };
    asks.iter_mut().find(|ask| ask.id == id)?.review = Some(review);
    (!is_settled).then_some(id)
}

/// Whether the ask has the comments on this pull request.
pub fn is_review_of(ask: &Ask, pull_request: u64) -> bool {
    let review = ask.review.as_ref();
    review.is_some_and(|review| review.pull_request == pull_request)
}

/// What an ask says about its review, which changes with each decision.
fn review_change(review: &Review) -> AskChange {
    AskChange {
        title: Some(review.title()),
        about: Some(review.about()),
        ..AskChange::default()
    }
}

/// Changes the review in the open ask with this ID, and what the ask says.
/// Returns false when it is not there any more.
pub fn change_review(asks: &mut [Ask], id: &str, change: impl FnOnce(&mut Review)) -> bool {
    let Some(ask) = asks.iter_mut().find(|ask| ask.id == id && ask.is_open()) else {
        return false;
    };
    let Some(review) = &mut ask.review else {
        return false;
    };
    change(review);
    review_change(review).apply(ask);
    true
}

/// The closed ask that this prompt answers, when it came from the ask's own box.
pub fn answered_by<'a>(asks: &'a [Ask], prompt: &str) -> Option<&'a Ask> {
    let prompt = unwrap_pasted_content(prompt);
    let first = prompt.trim_start().lines().next()?.trim_end();
    asks.iter()
        .rev()
        .find(|ask| !ask.is_open() && ask.quote().trim_end() == first)
}

/// Adds an ask and returns its ID.
pub fn add(asks: &mut Vec<Ask>, change: AskChange, to_user: bool, now: u64) -> String {
    let mut number = now;
    while asks.iter().any(|ask| ask.id == ask_id(number)) {
        number += 1;
    }
    let mut ask = Ask {
        id: ask_id(number),
        title: String::new(),
        at: now,
        context: AskContext::default(),
        is_found: false,
        to_user,
        put_off_until: None,
        replied_at: None,
        answer: None,
        review: None,
        closed_at: None,
    };
    change.apply(&mut ask);
    let id = ask.id.clone();
    asks.push(ask);
    drop_old(asks);
    id
}

/// Changes the ask with this ID, and opens it again when it was closed.
/// Returns false when there is none.
pub fn change(asks: &mut [Ask], id: &str, change: AskChange, to_user: bool, now: u64) -> bool {
    let Some(ask) = asks.iter_mut().find(|ask| ask.id == id) else {
        return false;
    };
    let is_new = change != AskChange::default() || !ask.is_open();
    change.apply(ask);
    if ask.closed_at.take().is_some() {
        ask.at = now;
    }
    if is_new {
        // It says something else now, so the user sees it again.
        ask.put_off_until = None;
    }
    ask.replied_at = None;
    ask.is_found = false;
    ask.to_user |= to_user;
    true
}

/// Closes the open asks with these IDs and returns how many there were.
pub fn close(asks: &mut Vec<Ask>, ids: &[String], now: u64) -> usize {
    let mut closed = 0;
    for ask in asks.iter_mut() {
        if ask.is_open() && ids.contains(&ask.id) {
            ask.closed_at = Some(now);
            ask.replied_at = None;
            ask.answer = None;
            closed += 1;
        }
    }
    drop_old(asks);
    closed
}

/// The user, or the agent that supervises this one, wrote to the agent. One
/// open ask is answered by that. With more of them only the agent can tell
/// which. One with an answer on its way waits for that. Returns whether that
/// changed anything.
pub fn note_reply(asks: &mut Vec<Ask>, now: u64) -> bool {
    let open = unanswered(asks)
        .map(|ask| ask.id.clone())
        .collect::<Vec<_>>();
    match open.as_slice() {
        [] => false,
        [_] => close(asks, &open, now) > 0,
        _ => {
            for ask in asks.iter_mut().filter(|ask| open.contains(&ask.id)) {
                ask.replied_at = Some(now);
            }
            true
        }
    }
}

/// The turn after a reply is over: what the agent did not close still stands.
/// Returns whether that changed anything.
pub fn end_reply(asks: &mut [Ask]) -> bool {
    asks.iter_mut()
        .filter_map(|ask| ask.replied_at.take())
        .count()
        > 0
}

/// Puts a question agtk found at the end of `message` among the asks, or one
/// that an agent reported without any context.
pub fn add_found(
    asks: &mut Vec<Ask>,
    title: String,
    message: Option<&str>,
    to_user: bool,
    at: u64,
) -> String {
    let change = AskChange {
        title: Some(title),
        about: message.and_then(end_of_message),
        ..AskChange::default()
    };
    let id = add(asks, change, to_user, at);
    if let Some(ask) = asks.iter_mut().find(|ask| ask.id == id) {
        ask.is_found = true;
    }
    id
}

/// The end of a message, as much as fits: the question is there.
pub fn end_of_message(message: &str) -> Option<String> {
    markdown::end_of(message, FOUND_ABOUT_CHARS)
}

fn ask_id(number: u64) -> String {
    format!("ask-{number}")
}

/// Forgets the oldest closed asks. A review keeps what the user decided, as its
/// file is still there to read again.
fn drop_old(asks: &mut Vec<Ask>) {
    let mut closed = asks
        .iter()
        .filter(|ask| ask.review.is_none())
        .filter_map(|ask| Some((ask.closed_at?, ask.id.clone())))
        .collect::<Vec<_>>();
    closed.sort();
    let surplus = closed.len().saturating_sub(KEPT_CLOSED);
    asks.retain(|ask| !closed[..surplus].iter().any(|(_, id)| *id == ask.id));
}

/// Reads the saved asks of a session. Before there were asks a session had at
/// most one question, as `{"text":…,"at":…}`.
pub fn read_saved<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Ask>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Asks(Vec<Ask>),
        Question { text: String, at: u64 },
    }
    Ok(match Saved::deserialize(deserializer)? {
        Saved::Asks(asks) => asks,
        Saved::Question { text, at } => {
            let mut asks = Vec::new();
            // It stood with the user, and no manager was ever told of it.
            add_found(&mut asks, text, None, true, at);
            asks
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review_comments::Decision;

    fn titled(title: &str) -> AskChange {
        AskChange {
            title: Some(title.to_owned()),
            about: Some("Why it matters".to_owned()),
            ..AskChange::default()
        }
    }

    fn open_titles(asks: &[Ask]) -> Vec<&str> {
        open_asks(asks).map(|ask| ask.title.as_str()).collect()
    }

    #[test]
    fn each_ask_is_settled_apart() {
        let mut asks = Vec::new();
        let first = add(&mut asks, titled("Open the PRs?"), false, 100);
        let second = add(&mut asks, titled("Did the message go out?"), false, 100);
        assert_ne!(first, second);
        assert_eq!(close(&mut asks, std::slice::from_ref(&first), 200), 1);
        assert_eq!(open_titles(&asks), ["Did the message go out?"]);
        // Closing it again does nothing.
        assert_eq!(close(&mut asks, &[first], 300), 0);
    }

    #[test]
    fn a_reply_answers_the_only_ask_and_leaves_several_to_the_agent() {
        let mut asks = Vec::new();
        assert!(!note_reply(&mut asks, 50));
        add(&mut asks, titled("One?"), false, 100);
        assert!(note_reply(&mut asks, 150));
        assert!(open_titles(&asks).is_empty());

        add(&mut asks, titled("Two?"), false, 200);
        add(&mut asks, titled("Three?"), false, 201);
        assert!(note_reply(&mut asks, 250));
        assert_eq!(open_titles(&asks), ["Two?", "Three?"]);
        assert!(open_asks(&asks).all(|ask| ask.replied_at == Some(250)));
        assert!(end_reply(&mut asks));
        assert!(!end_reply(&mut asks));
        assert_eq!(open_titles(&asks), ["Two?", "Three?"]);
    }

    #[test]
    fn an_answer_on_its_way_is_not_settled_by_another_message() {
        let mut asks = Vec::new();
        let first = add(&mut asks, titled("One?"), false, 100);
        let second = add(&mut asks, titled("Two?"), false, 200);
        asks[0].answer = Some("Yes".to_owned());
        assert!(note_reply(&mut asks, 300));
        assert_eq!(open_titles(&asks), ["One?"]);
        assert!(!note_reply(&mut asks, 300));
        close(&mut asks, &[first, second], 400);
        assert!(asks.iter().all(|ask| ask.answer.is_none()));
    }

    #[test]
    fn a_prompt_tells_which_ask_it_answers() {
        let mut asks = Vec::new();
        let id = add(&mut asks, titled("Merge it?"), false, 100);
        add(&mut asks, titled("Merge it now?"), false, 200);
        let prompt = asks[0].answer_prompt("/ship is fine");
        assert_eq!(prompt, "> Merge it?\n\n/ship is fine");
        // It is closed as it goes out.
        assert_eq!(answered_by(&asks, &prompt), None);
        close(&mut asks, std::slice::from_ref(&id), 300);
        assert_eq!(answered_by(&asks, &prompt).unwrap().id, id);
        assert_eq!(answered_by(&asks, "Merge it?"), None);
        assert_eq!(answered_by(&asks, ""), None);
    }

    #[test]
    fn a_picked_answer_takes_what_was_typed_along() {
        let mut asks = Vec::new();
        add(&mut asks, titled("Merge it?"), false, 100);
        let ask = &mut asks[0];
        assert_eq!(ask.picked_answer("Yes", " \n"), "Yes");
        assert_eq!(
            ask.picked_answer("Yes", "but wait for Dino\n"),
            "Yes\n\nbut wait for Dino"
        );
        assert_eq!(ask.picked_answer("Yes", "Yes"), "Yes");
        // The agent stopped before it heard this, so it is in the box again.
        ask.answer = Some("Yes, today".to_owned());
        assert_eq!(ask.picked_answer("No", "Yes, today"), "No");
    }

    #[test]
    fn a_yes_or_no_from_before_has_two_answers() {
        let mut context = AskContext::default();
        assert!(context.answers().is_empty());
        context.if_yes = Some("It merges".to_owned());
        let answers = context.answers();
        let texts = answers.iter().map(|answer| answer.text.as_str());
        assert_eq!(texts.collect::<Vec<_>>(), ["Yes", "No"]);
        assert_eq!(answers[0].result.as_deref(), Some("It merges"));
        assert_eq!(answers[1].result, None);
        // What the agent suggests itself goes first.
        context.suggested_answers = vec![SuggestedAnswer {
            text: "Merge it".to_owned(),
            result: None,
            is_advised: true,
        }];
        assert_eq!(context.answers(), context.suggested_answers);
    }

    #[test]
    fn a_closed_ask_opens_again_with_what_it_said() {
        let mut asks = Vec::new();
        let id = add(&mut asks, titled("Merge it?"), false, 100);
        note_reply(&mut asks, 200);
        assert!(change(&mut asks, &id, AskChange::default(), false, 300));
        let ask = open_asks(&asks).next().unwrap();
        assert_eq!((ask.title.as_str(), ask.at), ("Merge it?", 300));
        assert_eq!(ask.context.about.as_deref(), Some("Why it matters"));
        assert!(!change(
            &mut asks,
            "ask-9",
            AskChange::default(),
            false,
            300
        ));
    }

    #[test]
    fn a_changed_ask_keeps_its_age_and_is_no_longer_put_off() {
        let mut asks = Vec::new();
        let id = add(&mut asks, titled("Two PRs?"), false, 100);
        asks[0].put_off_until = Some(900);
        assert!(change(&mut asks, &id, titled("Five PRs?"), true, 300));
        assert_eq!(asks[0].title, "Five PRs?");
        assert_eq!((asks[0].at, asks[0].put_off_until), (100, None));
        assert!(asks[0].to_user);
    }

    #[test]
    fn only_the_newest_closed_asks_are_kept() {
        let mut asks = Vec::new();
        for number in 0..8 {
            let id = add(&mut asks, titled("Again?"), false, number);
            close(&mut asks, &[id], 100 + number);
        }
        assert_eq!(asks.len(), KEPT_CLOSED);
        assert_eq!(asks[0].closed_at, Some(103));
    }

    #[test]
    fn a_question_saved_before_there_were_asks_is_one_now() {
        #[derive(Deserialize)]
        struct Record {
            #[serde(default, alias = "openQuestion", deserialize_with = "read_saved")]
            asks: Vec<Ask>,
        }
        let read = |json: &str| serde_json::from_str::<Record>(json).unwrap().asks;
        let asks = read(r#"{"openQuestion":{"text":"Merge it?","at":50}}"#);
        assert_eq!(open_titles(&asks), ["Merge it?"]);
        assert_eq!((asks[0].at, asks[0].is_found), (50, true));
        assert!(asks[0].to_user);
        assert!(read("{}").is_empty());
        let saved = serde_json::json!({"asks": asks}).to_string();
        assert_eq!(read(&saved), asks);
    }

    #[test]
    fn a_found_question_comes_with_the_end_of_its_message() {
        assert_eq!(end_of_message("  \n"), None);
        let short = "It is done.\n\nShall I merge?";
        assert_eq!(end_of_message(short).as_deref(), Some(short));
        let long = format!(
            "{}\n\nThe last part.\n\nShall I merge?",
            "word ".repeat(300)
        );
        assert_eq!(
            end_of_message(&long).as_deref(),
            Some("The last part.\n\nShall I merge?")
        );
        let one = format!("{}Shall I merge?", "word ".repeat(400));
        let end = end_of_message(&one).unwrap();
        assert!(end.starts_with('…') && end.ends_with("Shall I merge?"));
        // The last paragraph alone is too long.
        let after = format!("Intro.\n\n{one}");
        assert_eq!(end_of_message(&after).as_deref(), Some(end.as_str()));
        // The question is in a list that is too long.
        let list = format!(
            "Decisions:\n{}   - Pay for a check?\n     It costs 150.\n\nYou can answer here.",
            "   - Something else that is settled.\n".repeat(60)
        );
        let end = end_of_message(&list).unwrap();
        assert!(end.starts_with("…\n\n- Something else"), "{end}");
        assert!(
            end.ends_with("\n- Pay for a check?\n  It costs 150.\n\nYou can answer here."),
            "{end}"
        );
        // Half a code block would show as text.
        let code = format!(
            "Intro.\n\n```\n{}\n\nmore\n```\n\nRun it?",
            "x\n".repeat(700)
        );
        assert_eq!(end_of_message(&code).as_deref(), Some("Run it?"));
    }

    #[test]
    fn an_ask_reads_as_text_for_another_agent() {
        let mut asks = Vec::new();
        add(
            &mut asks,
            AskChange {
                links: Some(vec![AskLink {
                    label: "PR 7".to_owned(),
                    url: "https://example.org/7".to_owned(),
                }]),
                tickets: Some(vec!["12".to_owned(), "13".to_owned()]),
                suggested_answers: Some(vec![
                    SuggestedAnswer {
                        text: "Yes".to_owned(),
                        result: Some("It merges today.".to_owned()),
                        is_advised: true,
                    },
                    SuggestedAnswer {
                        text: "Not yet".to_owned(),
                        result: None,
                        is_advised: false,
                    },
                ]),
                ..titled("Merge it?")
            },
            false,
            1,
        );
        assert_eq!(
            asks[0].as_text(),
            "Merge it?\n\nAbout: Why it matters\n\nAdvised answer: Yes\nThen: It merges today.\n\n\
             Possible answer: Not yet\n\nPR 7: https://example.org/7\n\nTickets: 12, 13"
        );
    }

    fn review(content: &str) -> Review {
        crate::review_comments::parse(content, 7, None).unwrap()
    }

    #[test]
    fn a_message_to_the_agent_settles_no_review() {
        let mut asks = Vec::new();
        let content = r#"{"comments":[{"id":1,"comment":"One."},{"id":2,"comment":"Two."}]}"#;
        let id = put_review(&mut asks, review(content), 100).unwrap();
        assert!(asks[0].to_user);
        assert!(!note_reply(&mut asks, 200));
        assert_eq!(unanswered(&asks).count(), 0);
        assert_eq!(open_titles(&asks), ["PR #7: 2 review comments to decide"]);
        // A question next to it is still answered by the message.
        add(&mut asks, titled("Which one?"), true, 300);
        assert!(note_reply(&mut asks, 400));
        assert_eq!(open_titles(&asks), ["PR #7: 2 review comments to decide"]);

        let decide = |review: &mut Review| review.comments[0].decision = Decision::Approved;
        assert!(change_review(&mut asks, &id, decide));
        assert_eq!(
            open_titles(&asks),
            ["PR #7: 1 of 2 review comments to decide"]
        );
        assert!(!change_review(&mut asks, "ask-9", |_| {}));
    }

    #[test]
    fn a_review_keeps_its_ask_when_the_agent_writes_it_again() {
        let mut asks = Vec::new();
        assert_eq!(
            put_review(&mut asks, review(r#"{"comments":[]}"#), 50),
            None
        );
        assert!(asks.is_empty());
        let one = r#"{"comments":[{"id":1,"comment":"One."}]}"#;
        let id = put_review(&mut asks, review(one), 100).unwrap();
        change_review(&mut asks, &id, |review| {
            review.comments[0].decision = Decision::Posted(31);
        });
        close(&mut asks, std::slice::from_ref(&id), 200);

        // Only the comment that was not there yet has to be decided.
        let two = r#"{"comments":[{"id":1,"comment":"One."},{"id":2,"comment":"Two."}]}"#;
        assert_eq!(put_review(&mut asks, review(two), 300), Some(id));
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].at, 300);
        assert_eq!(
            open_titles(&asks),
            ["PR #7: 1 of 2 review comments to decide"]
        );
        // The agent took it back.
        assert_eq!(put_review(&mut asks, review(one), 400), None);
        assert!(open_titles(&asks).is_empty());
    }
}
