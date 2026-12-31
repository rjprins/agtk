//! What the page shows of a conversation and an ask, as JSON with safe HTML in
//! it. The text comes from agents, who read web pages and other people's code,
//! so nothing of it may reach the page as markup of its own.

use std::path::Path;

use pulldown_cmark::Alignment;
use serde_json::{Value, json};

use crate::ask::{Ask, AskLink};
use crate::reader::markdown::{self, MdBlock, MdItem};
use crate::reader::transcript::{Block, Step, activity_summary, tool_title};
use crate::reader::{format_duration, relative};
use crate::text::truncate_chars;

const MAX_OUTPUT_CHARS: usize = 4_000;
const MAX_DETAIL_CHARS: usize = 300;

pub(super) fn block(block: &Block, base_dir: Option<&Path>) -> Value {
    match block {
        Block::Prompt { text, images, .. } => {
            json!({"kind": "prompt", "text": text, "images": images.len()})
        }
        Block::Command { name, args, output } => json!({
            "kind": "command",
            "text": format!("{name} {args}").trim_end(),
            "output": truncate_chars(output, MAX_OUTPUT_CHARS),
        }),
        Block::Prose {
            markdown,
            is_summary,
        } => json!({"kind": "prose", "html": html(markdown), "isSummary": is_summary}),
        Block::Activity { steps } => json!({
            "kind": "activity",
            "summary": activity_summary(steps),
            "steps": steps.iter().map(|step| activity_step(step, base_dir)).collect::<Vec<_>>(),
        }),
        Block::Notice { text } => json!({"kind": "notice", "text": text}),
        Block::TurnEnd { duration_ms } => {
            json!({"kind": "turnEnd", "text": format_duration(*duration_ms)})
        }
    }
}

fn activity_step(step: &Step, base_dir: Option<&Path>) -> Value {
    match step {
        Step::Thinking(text) => {
            json!({"title": "Thought", "detail": truncate_chars(text, MAX_OUTPUT_CHARS)})
        }
        Step::Tool(call) => {
            let (title, detail) = tool_title(&call.name, &call.input);
            json!({
                "title": title,
                "detail": truncate_chars(&relative(&detail, base_dir), MAX_DETAIL_CHARS),
                "failed": call.result.as_ref().is_some_and(|result| result.is_error),
            })
        }
    }
}

pub(super) fn ask(ask: &Ask) -> Value {
    let context = &ask.context;
    let html_of = |text: &Option<String>| text.as_deref().map(html);
    let answers = context.answers().into_iter().map(|answer| {
        json!({
            "text": answer.text,
            "result": html_of(&answer.result),
            "isAdvised": answer.is_advised,
        })
    });
    json!({
        "id": ask.id,
        "title": ask.title,
        "at": ask.at,
        "about": html_of(&context.about),
        "advice": html_of(&context.advice),
        "answers": answers.collect::<Vec<_>>(),
        "links": context.links.iter().map(link).collect::<Vec<_>>(),
        "isReview": ask.review.is_some(),
    })
}

fn link(link: &AskLink) -> Value {
    json!({
        "label": link.label,
        // A file is only on the computer.
        "url": is_web_address(&link.url).then_some(&link.url),
        "path": (!is_web_address(&link.url)).then_some(&link.url),
    })
}

fn is_web_address(url: &str) -> bool {
    let is = |scheme: &str| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    is("https://") || is("http://") || is("mailto:")
}

pub(super) fn html(markdown: &str) -> String {
    let mut html = String::new();
    // The phone cannot open the files that the text names.
    add_blocks(&mut html, &markdown::parse(markdown, &|_| None));
    html
}

fn add_blocks(html: &mut String, blocks: &[MdBlock]) {
    for block in blocks {
        add_block(html, block);
    }
}

fn add_block(html: &mut String, block: &MdBlock) {
    match block {
        MdBlock::Text { markup, heading } => {
            let tag = heading.map_or_else(|| "p".to_owned(), |level| format!("h{level}"));
            html.push_str(&format!("<{tag}>{}</{tag}>", inline(markup)));
        }
        MdBlock::List(items) => {
            html.push_str("<ul>");
            for MdItem { marker, blocks } in items {
                html.push_str(&format!(
                    "<li><span class=\"marker\">{}</span><div>",
                    escaped(marker)
                ));
                add_blocks(html, blocks);
                html.push_str("</div></li>");
            }
            html.push_str("</ul>");
        }
        MdBlock::Quote(blocks) => {
            html.push_str("<blockquote>");
            add_blocks(html, blocks);
            html.push_str("</blockquote>");
        }
        MdBlock::Code { text, .. } => {
            html.push_str(&format!("<pre><code>{}</code></pre>", escaped(text)));
        }
        MdBlock::Table { alignments, rows } => add_table(html, alignments, rows),
        MdBlock::Rule => html.push_str("<hr>"),
    }
}

fn add_table(html: &mut String, alignments: &[Alignment], rows: &[Vec<String>]) {
    html.push_str("<div class=\"table\"><table>");
    for (index, row) in rows.iter().enumerate() {
        let tag = if index == 0 { "th" } else { "td" };
        html.push_str("<tr>");
        for (column, cell) in row.iter().enumerate() {
            let class = match alignments.get(column) {
                Some(Alignment::Right) => " class=\"right\"",
                Some(Alignment::Center) => " class=\"center\"",
                _ => "",
            };
            html.push_str(&format!("<{tag}{class}>{}</{tag}>", inline(cell)));
        }
        html.push_str("</tr>");
    }
    html.push_str("</table></div>");
}

/// The HTML for the reader's Pango markup. Only the tags named here come
/// through, and only links to the web.
fn inline(markup: &str) -> String {
    let mut html = String::with_capacity(markup.len());
    let mut rest = markup;
    let mut in_link = false;
    while let Some(start) = rest.find('<') {
        html.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>').map(|end| start + end) else {
            // Never written by the reader.
            return html;
        };
        match &rest[start + 1..end] {
            tag @ ("b" | "/b" | "i" | "/i" | "s" | "/s" | "u" | "/u" | "sub" | "/sub" | "sup"
            | "/sup") => html.push_str(&format!("<{tag}>")),
            // The reader has spans for code only.
            "/span" => html.push_str("</code>"),
            "/a" if in_link => {
                html.push_str("</a>");
                in_link = false;
            }
            tag if tag.starts_with("span ") => html.push_str("<code>"),
            tag => {
                // The address is escaped in the markup already.
                let url = tag
                    .strip_prefix("a href=\"")
                    .and_then(|tag| tag.strip_suffix('"'))
                    .filter(|url| is_web_address(url));
                if let Some(url) = url {
                    html.push_str(&format!(
                        "<a href=\"{url}\" target=\"_blank\" rel=\"noopener noreferrer\">"
                    ));
                    in_link = true;
                }
            }
        }
        rest = &rest[end + 1..];
    }
    html.push_str(rest);
    html
}

fn escaped(text: &str) -> String {
    glib::markup_escape_text(text).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_becomes_html() {
        assert_eq!(
            html("# Title\n\nSome **bold** and `a < b`."),
            "<h1>Title</h1><p>Some <b>bold</b> and <code>a &lt; b</code>.</p>"
        );
        assert_eq!(
            html("- one\n- two"),
            "<ul><li><span class=\"marker\">•</span><div><p>one</p></div></li>\
             <li><span class=\"marker\">•</span><div><p>two</p></div></li></ul>"
        );
        assert_eq!(
            html("```rust\nif a < b {}\n```"),
            "<pre><code>if a &lt; b {}</code></pre>"
        );
        assert_eq!(
            html("|a|b|\n|-|-:|\n|1|2|"),
            "<div class=\"table\"><table><tr><th>a</th><th class=\"right\">b</th></tr>\
             <tr><td>1</td><td class=\"right\">2</td></tr></table></div>"
        );
    }

    #[test]
    fn only_links_to_the_web_can_be_followed() {
        assert_eq!(
            html("[PR](https://x.y/?a=1&b=2)"),
            "<p><a href=\"https://x.y/?a=1&amp;b=2\" target=\"_blank\" \
             rel=\"noopener noreferrer\">PR</a></p>"
        );
        for address in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,x",
            "/etc/passwd",
            "src/a.rs",
        ] {
            assert_eq!(html(&format!("[x]({address})")), "<p>x</p>", "{address}");
        }
    }

    #[test]
    fn html_of_an_agent_shows_as_text() {
        for source in [
            "<script>alert(1)</script>",
            "a <img src=x onerror=alert(1)> b",
            "a <a href=\"https://x.y\" onclick=\"alert(1)\">b</a>",
            "<b onmouseover=alert(1)>b</b>",
            "[x](https://x.y/\"onclick=\"alert(1))",
            "```\n</code><script>alert(1)</script>\n```",
            "| <script>alert(1)</script> |\n|-|\n| <iframe src=x> |",
        ] {
            let html = html(source);
            // What is left of the tags once the known ones are gone.
            let mut rest = html.as_str();
            while let Some(start) = rest.find('<') {
                let end = start + rest[start..].find('>').expect("an open tag");
                let tag = &rest[start + 1..end];
                let name = tag
                    .trim_start_matches('/')
                    .split(' ')
                    .next()
                    .unwrap_or_default();
                assert!(
                    [
                        "p", "a", "b", "pre", "code", "div", "table", "tr", "th", "td"
                    ]
                    .contains(&name),
                    "{source} gives {html}"
                );
                let quotes = tag.matches('"').count();
                let expected = match name {
                    "a" if !tag.starts_with('/') => 6,
                    "div" if !tag.starts_with('/') => 2,
                    _ => 0,
                };
                assert_eq!(quotes, expected, "{source} gives {html}");
                rest = &rest[end + 1..];
            }
        }
    }

    #[test]
    fn a_file_in_an_ask_is_named_but_not_linked() {
        let link = |url: &str| {
            link(&AskLink {
                label: "Look".to_owned(),
                url: url.to_owned(),
            })
        };
        assert_eq!(link("https://x.y")["url"], "https://x.y");
        assert_eq!(link("/tmp/a.md")["url"], Value::Null);
        assert_eq!(link("/tmp/a.md")["path"], "/tmp/a.md");
    }
}
