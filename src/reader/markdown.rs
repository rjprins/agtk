//! Turns Claude's markdown into blocks of Pango markup that GTK labels show.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    /// A paragraph, or a heading when `level` is set.
    Text {
        markup: String,
        heading: Option<u8>,
    },
    /// One list item; `depth` counts from 0 and `marker` is "•" or "3.".
    Item {
        depth: usize,
        marker: String,
        markup: String,
    },
    Quote {
        markup: String,
    },
    Code {
        language: String,
        text: String,
    },
    Table {
        header: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

/// A table being read: header, finished rows, the row being read, and
/// whether the header is still being read.
type TableParts = (Vec<String>, Vec<Vec<String>>, Vec<String>, bool);

#[derive(Default)]
struct Builder {
    blocks: Vec<MdBlock>,
    /// Inline markup collected for the block being built.
    markup: String,
    heading: Option<u8>,
    /// One entry per open list: the next number, or None when unordered.
    lists: Vec<Option<u64>>,
    /// The marker of the item whose text is being collected.
    item_marker: Option<String>,
    quote_depth: usize,
    code: Option<(String, String)>,
    table: Option<TableParts>,
}

impl Builder {
    fn flush(&mut self) {
        let markup = std::mem::take(&mut self.markup);
        let markup = markup.trim().to_owned();
        if markup.is_empty() {
            return;
        }
        if let Some(marker) = self.item_marker.take() {
            self.blocks.push(MdBlock::Item {
                depth: self.lists.len().saturating_sub(1),
                marker,
                markup,
            });
        } else if !self.lists.is_empty() {
            // A further paragraph inside a list item.
            self.blocks.push(MdBlock::Item {
                depth: self.lists.len().saturating_sub(1),
                marker: String::new(),
                markup,
            });
        } else if self.quote_depth > 0 {
            self.blocks.push(MdBlock::Quote { markup });
        } else {
            self.blocks.push(MdBlock::Text {
                markup,
                heading: self.heading.take(),
            });
        }
    }
}

pub fn parse(markdown: &str) -> Vec<MdBlock> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder::default();
    for event in Parser::new_ext(markdown, options) {
        if let Some((_, text)) = builder.code.as_mut() {
            match event {
                Event::Text(chunk) => text.push_str(&chunk),
                Event::End(TagEnd::CodeBlock) => {
                    let (language, mut text) = builder.code.take().unwrap_or_default();
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    builder.blocks.push(MdBlock::Code { language, text });
                }
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    builder.flush();
                    builder.heading = Some(heading_level(level));
                }
                Tag::BlockQuote(_) => {
                    builder.flush();
                    builder.quote_depth += 1;
                }
                Tag::CodeBlock(kind) => {
                    builder.flush();
                    let language = match kind {
                        CodeBlockKind::Fenced(info) => info
                            .split_whitespace()
                            .next()
                            .unwrap_or_default()
                            .to_owned(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    builder.code = Some((language, String::new()));
                }
                Tag::List(start) => {
                    builder.flush();
                    builder.lists.push(start);
                }
                Tag::Item => {
                    builder.flush();
                    let marker = match builder.lists.last_mut() {
                        Some(Some(number)) => {
                            let marker = format!("{number}.");
                            *number += 1;
                            marker
                        }
                        _ => "•".to_owned(),
                    };
                    builder.item_marker = Some(marker);
                }
                Tag::Table(_) => {
                    builder.flush();
                    builder.table = Some((Vec::new(), Vec::new(), Vec::new(), true));
                }
                Tag::TableHead | Tag::TableRow | Tag::TableCell => {}
                Tag::Emphasis => builder.markup.push_str("<i>"),
                Tag::Strong => builder.markup.push_str("<b>"),
                Tag::Strikethrough => builder.markup.push_str("<s>"),
                Tag::Link { dest_url, .. } => builder.markup.push_str(&format!(
                    "<a href=\"{}\">",
                    glib::markup_escape_text(&dest_url)
                )),
                Tag::Image { .. } => builder.markup.push_str("<i>[image: "),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) => builder.flush(),
                TagEnd::BlockQuote(_) => {
                    builder.flush();
                    builder.quote_depth = builder.quote_depth.saturating_sub(1);
                }
                TagEnd::List(_) => {
                    builder.flush();
                    builder.lists.pop();
                }
                TagEnd::Item => builder.flush(),
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut builder.markup).trim().to_owned();
                    if let Some((_, _, row, _)) = builder.table.as_mut() {
                        row.push(cell);
                    }
                }
                TagEnd::TableHead => {
                    if let Some((header, _, row, in_head)) = builder.table.as_mut() {
                        *header = std::mem::take(row);
                        *in_head = false;
                    }
                }
                TagEnd::TableRow => {
                    if let Some((_, rows, row, _)) = builder.table.as_mut() {
                        rows.push(std::mem::take(row));
                    }
                }
                TagEnd::Table => {
                    if let Some((header, rows, _, _)) = builder.table.take() {
                        builder.blocks.push(MdBlock::Table { header, rows });
                    }
                }
                TagEnd::Emphasis => builder.markup.push_str("</i>"),
                TagEnd::Strong => builder.markup.push_str("</b>"),
                TagEnd::Strikethrough => builder.markup.push_str("</s>"),
                TagEnd::Link => builder.markup.push_str("</a>"),
                TagEnd::Image => builder.markup.push_str("]</i>"),
                _ => {}
            },
            Event::Text(text) => builder.markup.push_str(&glib::markup_escape_text(&text)),
            Event::Code(code) => builder.markup.push_str(&inline_code(&code)),
            Event::SoftBreak => builder.markup.push(' '),
            Event::HardBreak => builder.markup.push('\n'),
            Event::Rule => {
                builder.flush();
                builder.blocks.push(MdBlock::Rule);
            }
            Event::TaskListMarker(done) => {
                builder.markup.push_str(if done { "☑ " } else { "☐ " });
            }
            Event::Html(html) | Event::InlineHtml(html) => {
                builder.markup.push_str(&glib::markup_escape_text(&html));
            }
            _ => {}
        }
    }
    builder.flush();
    if let Some((language, text)) = builder.code.take() {
        builder.blocks.push(MdBlock::Code { language, text });
    }
    builder.blocks
}

pub fn inline_code(code: &str) -> String {
    format!(
        "<span font_family=\"monospace\" size=\"92%\" bgcolor=\"#808080\" bgalpha=\"14%\">{}</span>",
        glib::markup_escape_text(code)
    )
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_styles_become_pango_markup() {
        let blocks = parse("Some **bold**, *it* and `a<b>` [link](https://x.y?a=1&b=2).");
        let [
            MdBlock::Text {
                markup,
                heading: None,
            },
        ] = blocks.as_slice()
        else {
            panic!("{blocks:?}");
        };
        assert!(markup.contains("<b>bold</b>"));
        assert!(markup.contains("<i>it</i>"));
        assert!(markup.contains("a&lt;b&gt;"));
        assert!(markup.contains("<a href=\"https://x.y?a=1&amp;b=2\">link</a>"));
    }

    #[test]
    fn lists_headings_code_and_tables() {
        let blocks = parse(
            "# Title\n\n1. one\n2. two\n   - nested\n\n```rust\nfn x() {}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
        );
        assert_eq!(
            blocks,
            vec![
                MdBlock::Text {
                    markup: "Title".to_owned(),
                    heading: Some(1)
                },
                MdBlock::Item {
                    depth: 0,
                    marker: "1.".to_owned(),
                    markup: "one".to_owned()
                },
                MdBlock::Item {
                    depth: 0,
                    marker: "2.".to_owned(),
                    markup: "two".to_owned()
                },
                MdBlock::Item {
                    depth: 1,
                    marker: "•".to_owned(),
                    markup: "nested".to_owned()
                },
                MdBlock::Code {
                    language: "rust".to_owned(),
                    text: "fn x() {}".to_owned()
                },
                MdBlock::Table {
                    header: vec!["a".to_owned(), "b".to_owned()],
                    rows: vec![vec!["1".to_owned(), "2".to_owned()]]
                },
            ]
        );
    }

    #[test]
    fn an_unclosed_code_fence_still_shows_its_code() {
        assert_eq!(
            parse("```\nstill streaming"),
            vec![MdBlock::Code {
                language: String::new(),
                text: "still streaming".to_owned()
            }]
        );
    }
}
