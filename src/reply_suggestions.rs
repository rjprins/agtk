//! Short replies to an agent's last message, written by a small model that
//! Ollama runs on this machine. Nothing leaves the machine.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

use crate::AppResult;
use crate::providers::Turn;

pub const MODEL: &str = "qwen3:4b";
pub const REPLY_COUNT: usize = 3;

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
Given the agent's last message, write three different replies that the user could send back to the agent.

- Write in the user's voice: short instructions, decisions or questions to the agent, at most 10 words each.
- Be specific to this message: name the thing you mean. Never suggest something the agent already did.
- When the agent asks something, every reply is about that question: reply 1 says yes or picks an option, \
reply 2 says no or picks another, reply 3 asks about it.
- When the agent asks nothing, each reply gives a sensible next step that follows from a detail in the message, \
such as an open point, a risk or something untested.
- Use the language the user writes in.";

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
        "What changes in the error report?",
    ],
};

const STATEMENT_EXAMPLE: Example = Example {
    prompt: "Add a CSV export",
    answer: "The CSV export works and its tests pass. I have not tried it on the large file from March. \
The `vat` column stays empty when an invoice has no rate.",
    replies: [
        "Try it on the large March file",
        "Fill vat with 0 when the rate is missing",
        "Which invoices have no rate?",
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
    let prompt = prompt.map_or_else(String::new, |prompt| {
        format!(
            "The user's last message:\n{}\n\n",
            tail(prompt, PROMPT_TAIL_CHARS)
        )
    });
    // Named apart, as the model otherwise overlooks the question.
    let question = question.map_or_else(
        || "The agent asks nothing.".to_owned(),
        |question| format!("The agent asks: {question}"),
    );
    format!(
        "{prompt}The agent's last message:\n{}\n\n{question}",
        shorten(answer)
    )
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
fn closing_question(answer: &str) -> Option<&str> {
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
            let start = [". ", "! ", "? ", ": "]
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
    #[ignore = "requires Ollama with the model"]
    fn a_question_gets_three_replies() {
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
