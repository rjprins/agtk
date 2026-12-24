//! An ask: one thing an agent needs from the user, or from the agent that
//! started it. It belongs to a session but has a life of its own, so a session
//! can have several and each is settled apart. See docs/decisions/0014-asks.md.

use serde::{Deserialize, Deserializer, Serialize};

pub const MAX_TITLE_CHARS: usize = 200;
pub const MAX_ABOUT_CHARS: usize = 4_000;
pub const MAX_ADVICE_CHARS: usize = 2_000;
pub const MAX_RESULT_CHARS: usize = 600;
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

    /// The ask as text for another agent.
    pub fn as_text(&self) -> String {
        let context = &self.context;
        let mut parts = vec![self.title.clone()];
        for (name, text) in [
            ("About", &context.about),
            ("Advice", &context.advice),
            ("If yes", &context.if_yes),
            ("If no", &context.if_no),
        ] {
            if let Some(text) = text {
                parts.push(format!("{name}: {text}"));
            }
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
            closed += 1;
        }
    }
    drop_old(asks);
    closed
}

/// The user, or the agent that supervises this one, wrote to the agent. One
/// open ask is answered by that. With more of them only the agent can tell
/// which. Returns whether that changed anything.
pub fn note_reply(asks: &mut Vec<Ask>, now: u64) -> bool {
    let open = open_asks(asks)
        .map(|ask| ask.id.clone())
        .collect::<Vec<_>>();
    match open.as_slice() {
        [] => false,
        [_] => close(asks, &open, now) > 0,
        _ => {
            for ask in asks.iter_mut().filter(|ask| ask.is_open()) {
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

/// The last paragraphs of a message, as many as fit.
pub fn end_of_message(message: &str) -> Option<String> {
    let message = message.trim();
    let mut start = message.len();
    let mut chars = 0;
    for (index, paragraph) in paragraphs(message).into_iter().rev() {
        chars += paragraph.chars().count() + 2;
        if chars > FOUND_ABOUT_CHARS && start < message.len() {
            break;
        }
        start = index;
    }
    let end = message[start..].trim();
    if end.chars().count() <= FOUND_ABOUT_CHARS {
        return (!end.is_empty()).then(|| end.to_owned());
    }
    // One long paragraph, whose end has the question.
    let skipped = end.chars().count() - FOUND_ABOUT_CHARS;
    Some(format!(
        "…{}",
        end.chars().skip(skipped).collect::<String>().trim_start()
    ))
}

/// Each paragraph with where it starts. A blank line in a code block does not
/// end one, as half a block would show as text.
fn paragraphs(message: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    let mut in_code = false;
    let mut offset = 0;
    for line in message.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
        }
        if line.trim().is_empty() && !in_code {
            if let Some(from) = start.take() {
                found.push((from, message[from..offset].trim_end()));
            }
        } else {
            start.get_or_insert(offset);
        }
        offset += line.len();
    }
    if let Some(from) = start {
        found.push((from, message[from..].trim_end()));
    }
    found
}

fn ask_id(number: u64) -> String {
    format!("ask-{number}")
}

/// Forgets the oldest closed asks.
fn drop_old(asks: &mut Vec<Ask>) {
    let mut closed = asks
        .iter()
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
                ..titled("Merge it?")
            },
            false,
            1,
        );
        assert_eq!(
            asks[0].as_text(),
            "Merge it?\n\nAbout: Why it matters\n\nPR 7: https://example.org/7\n\nTickets: 12, 13"
        );
    }
}
