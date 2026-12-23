//! Short replies to an agent's last message, and a guess whether its work is
//! done, by a small model that Ollama runs on this machine. Nothing leaves the
//! machine.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

use crate::AppResult;
use crate::providers::Turn;

pub const MODEL: &str = "qwen3:4b";
pub const REPLY_COUNT: usize = 2;

const OLLAMA: ([u8; 4], u16) = ([127, 0, 0, 1], 11434);
/// An application firewall can hold the first connection of a new build for
/// seconds. Without Ollama the connection is refused at once.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Loading the model from disk takes several seconds.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;
/// How long Ollama keeps the model in memory after a request.
const KEEP_ALIVE: &str = "30m";

/// Of a long answer the model reads the start and, above all, the end.
const ANSWER_HEAD_CHARS: usize = 500;
const ANSWER_TAIL_CHARS: usize = 2_000;
const PROMPT_TAIL_CHARS: usize = 600;
/// How far from the end a question still counts as the one to answer.
const QUESTION_TAIL_CHARS: usize = 700;
/// A shorter answer that asks nothing, such as "Done.", gives nothing to reply to.
const MIN_ANSWER_CHARS: usize = 80;
const MAX_REPLY_CHARS: usize = 120;

const INSTRUCTIONS: &str = "You suggest replies for a user who is chatting with a coding agent. \
Given the agent's last message, write two different replies that the user could send back to the agent.

- Write in the user's voice: short instructions, decisions or questions to the agent, at most 10 words each.
- Be specific to this message: name the thing you mean. Never suggest something the agent already did.
- When the agent asks something, every reply is about that question: reply 1 says yes or picks an option, \
reply 2 says no or picks another.
- When the agent asks nothing, each reply gives a sensible next step that follows from a detail in the message, \
such as an open point, a risk or something untested.
- Use the language the user writes in.";

const DONE_INSTRUCTIONS: &str = "You read the last message of a coding agent and decide if its work is \
finished, so that the user can close the session.

finished is true only when all of this holds:
- The agent did what the user asked, and says so.
- It is not waiting for anything: no review, approval, merge, deploy, test run, date or other person.
- The user has nothing left to do, answer, approve, decide, send, try out or check for this work. \
A request without a question mark counts too, such as \"reply OK\", \"waiting for your answer\" or \
\"you can do A now, or wait for B\".

finished is false when the agent is in the middle of the work, announces what it will do next, only \
explains or answers something in a longer talk, or names a step that still has to happen.
Optional ideas, remarks about unrelated problems and leftovers that can be cleaned up do not make it unfinished.

First write in open, in at most 12 words, which step still has to happen, or \"nothing\".";

/// Without the ones that ask for a decision in a plain sentence, the model
/// called half of such messages finished.
const DONE_EXAMPLES: [(Option<&str>, &str, &str, bool); 7] = [
    (
        Some("Fix the export and push it"),
        "The export works again and I pushed it to main. All tests pass. The old branch can be removed.",
        "nothing",
        true,
    ),
    (
        Some("Open the PR"),
        "PR 88 is open and the build is green. It needs an approval from a colleague before I merge it.",
        "approval and merge of PR 88",
        false,
    ),
    (
        None,
        "I found the cause. Next I change the query and run the tests.",
        "changing the query and running the tests",
        false,
    ),
    (
        Some("Write the mail to Tom"),
        "The draft is ready in Gmail, not sent. Check the amount in the second line first.",
        "user checks and sends the draft",
        false,
    ),
    (
        None,
        "The plan is written and set to review. It has four decisions, each with my recommendation. \
To start, reply \"OK\" or name your changes.",
        "user answers the four decisions",
        false,
    ),
    (
        Some("Where are we?"),
        "Version 2 is released. Two points from last week are still open: the name of the option, and \
the first example in the README. You can push the fixes now, or wait until the last one is in.",
        "user decides two points and when to push",
        false,
    ),
    (
        Some("Add a dark theme"),
        "The dark theme is live in the app. I did not test it on a very small screen. If the blue is too \
bright, it is one value in `theme.css`.",
        "nothing",
        true,
    ),
];

/// A worked example. A small model copies from examples that do not fit, so it
/// only sees the one for the case at hand.
struct Example {
    prompt: &'static str,
    answer: &'static str,
    replies: [&'static str; REPLY_COUNT],
}

const QUESTION_EXAMPLE: Example = Example {
    prompt: "Why is the import slow?",
    answer: "The import is slow because every row opens its own database connection. Reusing one \
connection brings it from 40 s to 3 s.\n\nShould I also batch the inserts? That needs a small change \
to the error report.",
    replies: [
        "Yes, batch the inserts too",
        "No, only reuse the connection",
    ],
};

const STATEMENT_EXAMPLE: Example = Example {
    prompt: "Add a CSV export",
    answer: "The CSV export works and its tests pass. I have not tried it on the large file from March. \
The `vat` column stays empty when an invoice has no rate.",
    replies: [
        "Try it on the large March file",
        "Fill vat with 0 when the rate is missing",
    ],
};

/// Whether Ollama runs here and has the model.
pub fn is_available() -> bool {
    request("GET", "/api/tags", None, CONNECT_TIMEOUT).is_ok_and(|tags| {
        tags["models"]
            .as_array()
            .is_some_and(|models| models.iter().any(|model| model["name"] == MODEL))
    })
}

/// Replies the user could send after `turn`. Empty when it gives nothing to reply to.
pub fn suggest(turn: &Turn) -> AppResult<Vec<String>> {
    let question = closing_question(&turn.answer);
    if question.is_none() && turn.answer.chars().count() < MIN_ANSWER_CHARS {
        return Ok(Vec::new());
    }
    let response = request(
        "POST",
        "/api/chat",
        Some(&chat_request(turn, question)),
        ANSWER_TIMEOUT,
    )?;
    let content = response["message"]["content"]
        .as_str()
        .ok_or("Ollama sent no message")?;
    Ok(usable_replies(&serde_json::from_str(content)?))
}

/// Whether the agent's work seems finished after `turn`. Only a hint: the model
/// is wrong now and then. A question, of the agent or the user, means they are
/// still talking, so then it is not asked.
pub fn looks_done(turn: &Turn) -> AppResult<bool> {
    if closing_question(&turn.answer).is_some()
        || turn.prompt.as_deref().and_then(closing_question).is_some()
        || turn.answer.chars().count() < MIN_ANSWER_CHARS
    {
        return Ok(false);
    }
    let response = request(
        "POST",
        "/api/chat",
        Some(&done_request(turn)),
        ANSWER_TIMEOUT,
    )?;
    let content = response["message"]["content"]
        .as_str()
        .ok_or("Ollama sent no message")?;
    Ok(serde_json::from_str::<Value>(content)?["finished"] == true)
}

fn done_request(turn: &Turn) -> Value {
    let mut messages = vec![json!({ "role": "system", "content": DONE_INSTRUCTIONS })];
    for (prompt, answer, open, finished) in DONE_EXAMPLES {
        messages.push(json!({ "role": "user", "content": describe_turn(prompt, answer) }));
        messages.push(json!({
            "role": "assistant",
            "content": json!({ "open": open, "finished": finished }).to_string(),
        }));
    }
    messages.push(json!({
        "role": "user",
        "content": describe_turn(turn.prompt.as_deref(), &turn.answer),
    }));
    json!({
        "model": MODEL,
        "stream": false,
        "think": false,
        "keep_alive": KEEP_ALIVE,
        "format": {
            "type": "object",
            // In this order: naming what is open first makes the verdict better.
            "properties": {
                "open": { "type": "string" },
                "finished": { "type": "boolean" },
            },
            "required": ["open", "finished"],
        },
        "options": { "num_ctx": 4096, "num_predict": 80, "temperature": 0 },
        "messages": messages,
    })
}

fn chat_request(turn: &Turn, question: Option<&str>) -> Value {
    let example = if question.is_some() {
        &QUESTION_EXAMPLE
    } else {
        &STATEMENT_EXAMPLE
    };
    json!({
        "model": MODEL,
        "stream": false,
        "think": false,
        "keep_alive": KEEP_ALIVE,
        // A schema, as plain "json" sometimes runs on until the token limit.
        "format": {
            "type": "object",
            "properties": {
                "replies": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": REPLY_COUNT,
                    "maxItems": REPLY_COUNT,
                },
            },
            "required": ["replies"],
        },
        // Ollama's default context takes far more memory than this needs.
        "options": { "num_ctx": 4096, "num_predict": 120, "temperature": 0.3 },
        "messages": [
            { "role": "system", "content": INSTRUCTIONS },
            {
                "role": "user",
                "content": describe(
                    Some(example.prompt),
                    example.answer,
                    closing_question(example.answer),
                ),
            },
            {
                "role": "assistant",
                "content": json!({ "replies": example.replies }).to_string(),
            },
            {
                "role": "user",
                "content": describe(turn.prompt.as_deref(), &turn.answer, question),
            },
        ],
    })
}

fn describe(prompt: Option<&str>, answer: &str, question: Option<&str>) -> String {
    // Named apart, as the model otherwise overlooks the question.
    let question = question.map_or_else(
        || "The agent asks nothing.".to_owned(),
        |question| format!("The agent asks: {question}"),
    );
    format!("{}\n\n{question}", describe_turn(prompt, answer))
}

fn describe_turn(prompt: Option<&str>, answer: &str) -> String {
    let prompt = prompt.map_or_else(String::new, |prompt| {
        format!(
            "The user's last message:\n{}\n\n",
            tail(prompt, PROMPT_TAIL_CHARS)
        )
    });
    format!("{prompt}The agent's last message:\n{}", shorten(answer))
}

fn tail(text: &str, max_chars: usize) -> &str {
    let skipped = text.chars().count().saturating_sub(max_chars);
    text.char_indices()
        .nth(skipped)
        .map_or("", |(start, _)| &text[start..])
}

fn shorten(answer: &str) -> String {
    if answer.chars().count() <= ANSWER_HEAD_CHARS + ANSWER_TAIL_CHARS {
        return answer.to_owned();
    }
    let head = answer.chars().take(ANSWER_HEAD_CHARS).collect::<String>();
    format!("{head}\n[…]\n{}", tail(answer, ANSWER_TAIL_CHARS))
}

/// The last question near the end of an agent's message.
pub fn closing_question(answer: &str) -> Option<&str> {
    tail(answer, QUESTION_TAIL_CHARS)
        .lines()
        .rev()
        .find_map(|line| {
            // Not the ? in a link or a pattern.
            let end = line.rmatch_indices('?').map(|(at, _)| at).find(|at| {
                line[at + 1..].chars().next().is_none_or(|next| {
                    next.is_whitespace() || matches!(next, '*' | '_' | ')' | '"')
                })
            })?;
            let sentence = &line[..=end];
            let start = [". ", "! ", "? "]
                .iter()
                .filter_map(|stop| sentence.rfind(stop).map(|at| at + stop.len()))
                .max()
                .unwrap_or(0);
            let question = sentence[start..].trim_start_matches([' ', '*', '_', '-', '#', '>']);
            (question.len() > 1).then_some(question)
        })
}

/// The replies that are safe to send with one click.
fn usable_replies(answer: &Value) -> Vec<String> {
    let mut replies = Vec::<String>::new();
    for reply in answer["replies"].as_array().into_iter().flatten() {
        let Some(reply) = reply.as_str().map(str::trim) else {
            continue;
        };
        // Agents run a line with one of these in front as a command, or save it to memory.
        let is_command = reply.starts_with(['/', '!', '#', '$', '@']);
        if reply.is_empty()
            || is_command
            || reply.chars().count() > MAX_REPLY_CHARS
            || reply.chars().any(char::is_control)
            || replies.iter().any(|known| known == reply)
        {
            continue;
        }
        replies.push(reply.to_owned());
    }
    replies.truncate(REPLY_COUNT);
    replies
}

fn request(method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> AppResult<Value> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(OLLAMA), CONNECT_TIMEOUT)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    let body = body.map(Value::to_string).unwrap_or_default();
    // HTTP/1.0, so the body is neither chunked nor followed by another response.
    write!(
        stream,
        "{method} {path} HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )?;
    let mut response = Vec::new();
    stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut response)?;
    parse_response(&response)
}

fn parse_response(response: &[u8]) -> AppResult<Value> {
    let split = response
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .ok_or("Ollama sent no response")?;
    let head = String::from_utf8_lossy(&response[..split]);
    let status = head.lines().next().unwrap_or_default();
    if status.split(' ').nth(1) != Some("200") {
        return Err(format!("Ollama answered {status}").into());
    }
    Ok(serde_json::from_slice(&response[split + 4..])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_closing_question_is_found_near_the_end() {
        assert_eq!(
            closing_question("All tests pass. **Shall I push it?**"),
            Some("Shall I push it?")
        );
        assert_eq!(
            closing_question("Want me to book C05?\n\nThe code is in `scripts/`."),
            Some("Want me to book C05?")
        );
        assert_eq!(
            closing_question("Two options. Keep it? Or drop it? Both are cheap."),
            Some("Or drop it?")
        );
        assert_eq!(closing_question("See https://example.com/?page=2"), None);
        // What comes before a colon says what the question is about.
        assert_eq!(
            closing_question("One left. Should \"no autoplay: it always ends\" be a rule?"),
            Some("Should \"no autoplay: it always ends\" be a rule?")
        );
        assert_eq!(closing_question("All done."), None);
        let early = format!("Why was it slow?\n{}", "It reused nothing. ".repeat(60));
        assert_eq!(closing_question(&early), None);
    }

    #[test]
    fn a_long_answer_keeps_its_start_and_end() {
        let answer = format!("start{}end", "é".repeat(5_000));
        let short = shorten(&answer);
        assert!(short.starts_with("start") && short.ends_with("end"));
        assert!(short.chars().count() < 2_600);
        assert_eq!(shorten("short"), "short");
    }

    #[test]
    fn the_model_only_sees_the_example_that_fits() {
        let turn = |answer: &str| Turn {
            prompt: None,
            answer: answer.to_owned(),
        };
        let asks = chat_request(&turn("Shall I push?"), Some("Shall I push?")).to_string();
        assert!(asks.contains("batch the inserts") && !asks.contains("March"));
        assert!(asks.contains("The agent asks: Shall I push?"));
        let states = chat_request(&turn("It is pushed."), None).to_string();
        assert!(states.contains("March") && !states.contains("batch the inserts"));
    }

    #[test]
    fn replies_that_would_run_as_a_command_are_left_out() {
        let answer =
            json!({"replies": ["! rm -rf x", "/clear", " Push it ", "Push it", "a\nb", "Wait"]});
        assert_eq!(usable_replies(&answer), ["Push it", "Wait"]);
        assert!(usable_replies(&json!({})).is_empty());
    }

    #[test]
    fn a_short_answer_without_a_question_needs_no_model() {
        let turn = Turn {
            prompt: None,
            answer: "No new mail.".to_owned(),
        };
        assert!(suggest(&turn).unwrap().is_empty());
    }

    #[test]
    fn only_a_successful_response_counts() {
        assert_eq!(
            parse_response(b"HTTP/1.0 200 OK\r\nA: b\r\n\r\n{\"x\":1}").unwrap(),
            json!({"x": 1})
        );
        assert!(parse_response(b"HTTP/1.0 404 Not Found\r\n\r\n{}").is_err());
        assert!(parse_response(b"").is_err());
    }

    #[test]
    fn a_question_on_either_side_is_no_finished_work() {
        let turn = |prompt: &str, answer: &str| Turn {
            prompt: Some(prompt.to_owned()),
            answer: answer.to_owned(),
        };
        // Answered without the model, which these tests do not have.
        let done = "The export works again, all tests pass, and it is pushed to main. ".repeat(2);
        assert!(!looks_done(&turn("Fix it", &format!("{done}Shall I tag it?"))).unwrap());
        assert!(!looks_done(&turn("What does the export do?", &done)).unwrap());
        assert!(!looks_done(&turn("Fix it", "Fixed.")).unwrap());
    }

    #[test]
    #[ignore = "requires Ollama with the model"]
    fn finished_work_is_told_from_a_decision_that_is_open() {
        let looks_done = |prompt: &str, answer: &str| {
            looks_done(&Turn {
                prompt: Some(prompt.to_owned()),
                answer: answer.to_owned(),
            })
            .unwrap()
        };
        assert!(looks_done(
            "Add a close button to each row",
            "I added a close button to each session row. It shows when you point at the row. The \
             tests pass, and the change is committed on main and pushed.",
        ));
        assert!(!looks_done(
            "Write down how we test the prototype",
            "The memo is written and committed. It has six decisions for you, each with my \
             recommendation. To start the first round, reply \"OK D1-D6\", or OK it with changes.",
        ));
    }

    #[test]
    #[ignore = "requires Ollama with the model"]
    fn a_question_gets_two_replies() {
        assert!(is_available());
        let turn = Turn {
            prompt: Some("Fix the login test".to_owned()),
            answer: "The login test passes again. Want me to commit it and push the branch?"
                .to_owned(),
        };
        let replies = suggest(&turn).unwrap();
        println!("{replies:?}");
        assert_eq!(replies.len(), REPLY_COUNT);
    }
}
