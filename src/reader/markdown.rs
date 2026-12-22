//! Turns Claude's markdown into blocks of Pango markup that GTK labels show.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::file_links::{self, FileLink};
use crate::text::unescape_xml;

/// The href of a link to the file a path in prose names, or None when there
/// is no such file.
pub type FileHref<'a> = &'a dyn Fn(&FileLink) -> Option<String>;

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

/// Inline markup that is open in the block being built.
struct OpenTag {
    close: &'static str,
    /// Set when the tag was written as HTML, not as markdown.
    html: Option<HtmlTag>,
}

struct HtmlTag {
    name: String,
    source: String,
    /// Where its opening markup sits in `Builder::markup`.
    range: Range<usize>,
}

#[derive(Default)]
struct Builder<'a> {
    blocks: Vec<MdBlock>,
    /// Inline markup collected for the block being built.
    markup: String,
    /// Text that has not gone into `markup` yet, because the parser can hand
    /// over one run of text, and so one path, in pieces.
    text: String,
    file_href: Option<FileHref<'a>>,
    open_tags: Vec<OpenTag>,
    heading: Option<u8>,
    /// One entry per open list: the next number, or None when unordered.
    lists: Vec<Option<u64>>,
    /// The marker of the item whose text is being collected.
    item_marker: Option<String>,
    quote_depth: usize,
    code: Option<(String, String)>,
    table: Option<TableParts>,
}

impl Builder<'_> {
    fn open(&mut self, open: &str, close: &'static str) {
        self.markup.push_str(open);
        self.open_tags.push(OpenTag { close, html: None });
    }

    fn in_link(&self) -> bool {
        self.open_tags.iter().any(|tag| tag.close == "</a>")
    }

    /// Writes the text collected so far, with links on URLs and the paths of
    /// files that exist, unless it already sits in a link.
    fn flush_text(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.text);
        match self.file_href {
            Some(file_href) if !self.in_link() => {
                self.markup.push_str(&link_text(&text, file_href));
            }
            _ => self.markup.push_str(&glib::markup_escape_text(&text)),
        }
    }

    fn inline_code(&mut self, code: &str) {
        match self.file_href {
            Some(file_href) if !self.in_link() => {
                self.markup.push_str(CODE_START);
                self.markup.push_str(&link_text(code, file_href));
                self.markup.push_str("</span>");
            }
            _ => self.markup.push_str(&inline_code(code)),
        }
    }

    /// Ends the innermost markdown tag.
    fn close(&mut self) {
        self.abandon_html();
        if let Some(tag) = self.open_tags.pop() {
            self.markup.push_str(tag.close);
        }
    }

    /// Shows HTML tags that were never closed as the text they were written as.
    /// GTK shows nothing at all for a label whose markup is not well nested.
    fn abandon_html(&mut self) {
        while let Some(html) = self.open_tags.pop_if(|tag| tag.html.is_some()) {
            if let Some(html) = html.html {
                self.markup
                    .replace_range(html.range, &glib::markup_escape_text(&html.source));
            }
        }
    }

    /// Applies the simple inline HTML Claude sometimes writes, such as links
    /// and line breaks. Everything else shows as text.
    fn inline_html(&mut self, source: &str) {
        let inner = source.trim_start_matches('<').trim_end_matches('>');
        let (is_end, inner) = match inner.strip_prefix('/') {
            Some(inner) => (true, inner),
            None => (false, inner),
        };
        let name = inner
            .split(|character: char| character.is_whitespace() || character == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name == "br" {
            self.markup.push('\n');
            return;
        }
        if is_end {
            let matches = |tag: &mut OpenTag| tag.html.as_ref().is_some_and(|h| h.name == name);
            if let Some(tag) = self.open_tags.pop_if(matches) {
                self.markup.push_str(tag.close);
                return;
            }
        } else if let Some((open, close)) = html_markup(&name, inner) {
            let start = self.markup.len();
            self.markup.push_str(&open);
            self.open_tags.push(OpenTag {
                close,
                html: Some(HtmlTag {
                    name,
                    source: source.to_owned(),
                    range: start..self.markup.len(),
                }),
            });
            return;
        }
        self.markup.push_str(&glib::markup_escape_text(source));
    }

    /// The finished inline markup, always well nested.
    fn take_markup(&mut self) -> String {
        self.abandon_html();
        std::mem::take(&mut self.markup).trim().to_owned()
    }

    fn flush(&mut self) {
        let markup = self.take_markup();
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

/// Parses Claude's markdown. URLs and the paths of files that `file_href` knows
/// become links.
pub fn parse(markdown: &str, file_href: FileHref<'_>) -> Vec<MdBlock> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder {
        file_href: Some(file_href),
        ..Builder::default()
    };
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
        if !matches!(event, Event::Text(_)) {
            builder.flush_text();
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
                Tag::Emphasis => builder.open("<i>", "</i>"),
                Tag::Strong => builder.open("<b>", "</b>"),
                Tag::Strikethrough => builder.open("<s>", "</s>"),
                Tag::Link { dest_url, .. } => builder.open(&link_start(&dest_url), "</a>"),
                Tag::Image { .. } => builder.open("<i>[image: ", "]</i>"),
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
                    let cell = builder.take_markup();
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
                TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image => builder.close(),
                _ => {}
            },
            Event::Text(text) => builder.text.push_str(&text),
            Event::Code(code) => builder.inline_code(&code),
            Event::SoftBreak => builder.markup.push(' '),
            Event::HardBreak => builder.markup.push('\n'),
            Event::Rule => {
                builder.flush();
                builder.blocks.push(MdBlock::Rule);
            }
            Event::TaskListMarker(done) => {
                builder.markup.push_str(if done { "☑ " } else { "☐ " });
            }
            Event::InlineHtml(html) => builder.inline_html(&html),
            Event::Html(html) => {
                builder.markup.push_str(&glib::markup_escape_text(&html));
            }
            _ => {}
        }
    }
    builder.flush_text();
    builder.flush();
    if let Some((language, text)) = builder.code.take() {
        builder.blocks.push(MdBlock::Code { language, text });
    }
    builder.blocks
}

const CODE_START: &str =
    "<span font_family=\"monospace\" size=\"92%\" bgcolor=\"#808080\" bgalpha=\"14%\">";

pub fn inline_code(code: &str) -> String {
    format!("{CODE_START}{}</span>", glib::markup_escape_text(code))
}

/// Escapes text for markup, with links on URLs and the paths of files that exist.
pub fn link_text(text: &str, file_href: FileHref<'_>) -> String {
    let urls = file_links::find_urls(text)
        .into_iter()
        .map(|range| (range.clone(), text[range].to_owned()));
    let files = file_links::find_paths(text)
        .into_iter()
        .filter_map(|(range, link)| Some((range, file_href(&link)?)));
    let mut links = urls.chain(files).collect::<Vec<_>>();
    links.sort_by_key(|(range, _)| range.start);
    let mut markup = String::with_capacity(text.len());
    let mut written = 0;
    for (range, href) in links {
        markup.push_str(&glib::markup_escape_text(&text[written..range.start]));
        markup.push_str(&link_start(&href));
        markup.push_str(&glib::markup_escape_text(&text[range.clone()]));
        markup.push_str("</a>");
        written = range.end;
    }
    markup.push_str(&glib::markup_escape_text(&text[written..]));
    markup
}

fn link_start(url: &str) -> String {
    format!("<a href=\"{}\">", glib::markup_escape_text(url))
}

/// The Pango markup for an opening HTML tag, or None when the reader has none.
fn html_markup(name: &str, tag: &str) -> Option<(String, &'static str)> {
    let (open, close) = match name {
        "a" => return Some((link_start(&href(tag)?), "</a>")),
        "b" | "strong" => ("<b>", "</b>"),
        "i" | "em" => ("<i>", "</i>"),
        "s" | "del" => ("<s>", "</s>"),
        "u" => ("<u>", "</u>"),
        "sub" => ("<sub>", "</sub>"),
        "sup" => ("<sup>", "</sup>"),
        "code" | "kbd" => (CODE_START, "</span>"),
        _ => return None,
    };
    Some((open.to_owned(), close))
}

/// The quoted `href` of an `<a>` tag.
fn href(tag: &str) -> Option<String> {
    let value = tag.split_once("href=")?.1;
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    Some(unescape_xml(value[1..].split_once(quote)?.0))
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

    fn parse_text(markdown: &str) -> Vec<MdBlock> {
        parse(markdown, &|_| None)
    }

    #[test]
    fn inline_styles_become_pango_markup() {
        let blocks = parse_text("Some **bold**, *it* and `a<b>` [link](https://x.y?a=1&b=2).");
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

    fn paragraph(markdown: &str) -> String {
        match parse_text(markdown).as_slice() {
            [MdBlock::Text { markup, .. }] => markup.clone(),
            blocks => panic!("{blocks:?}"),
        }
    }

    #[test]
    fn simple_inline_html_is_rendered() {
        assert_eq!(
            paragraph(
                "Sources: <a href=\"https://x.y?a=1&amp;b=2\">one</a>, <a class='c' href='https://z'>**two**</a> (seen)"
            ),
            "Sources: <a href=\"https://x.y?a=1&amp;b=2\">one</a>, <a href=\"https://z\"><b>two</b></a> (seen)"
        );
        assert_eq!(
            paragraph("a<br>b<br/>c <em>d</em> <strong>e</strong>"),
            "a\nb\nc <i>d</i> <b>e</b>"
        );
    }

    #[test]
    fn html_that_cannot_be_rendered_shows_as_text() {
        for (markdown, markup) in [
            ("run <name> now", "run &lt;name&gt; now"),
            ("a <b> c", "a &lt;b&gt; c"),
            ("a </b> c", "a &lt;/b&gt; c"),
            ("**a <i>b** c</i>", "<b>a &lt;i&gt;b</b> c&lt;/i&gt;"),
            (
                "<a name=\"x\">y</a>",
                "&lt;a name=&quot;x&quot;&gt;y&lt;/a&gt;",
            ),
            ("x <b><i>y</b></i>", "x &lt;b&gt;<i>y&lt;/b&gt;</i>"),
        ] {
            assert_eq!(paragraph(markdown), markup);
        }
    }

    #[test]
    fn lists_headings_code_and_tables() {
        let blocks = parse_text(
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
    fn paths_of_files_that_exist_become_links() {
        let file_href = |link: &FileLink| {
            (link.path == "src/a.rs" || link.path == "Cargo.toml")
                .then(|| format!("/repo/{}:{}", link.path, link.line.unwrap_or(1)))
        };
        let markup = |markdown| match parse(markdown, &file_href).as_slice() {
            [MdBlock::Text { markup, .. }] => markup.clone(),
            blocks => panic!("{blocks:?}"),
        };
        assert_eq!(
            markup("See src/a.rs:12, not src/b.rs & `Cargo.toml`."),
            format!(
                "See <a href=\"/repo/src/a.rs:12\">src/a.rs:12</a>, not src/b.rs &amp; \
                 {CODE_START}<a href=\"/repo/Cargo.toml:1\">Cargo.toml</a></span>."
            )
        );
        // Links are not nested.
        assert_eq!(
            markup("[the file src/a.rs](https://x.y) and [`src/a.rs`](src/a.rs#L3)"),
            format!(
                "<a href=\"https://x.y\">the file src/a.rs</a> and \
                 <a href=\"src/a.rs#L3\">{CODE_START}src/a.rs</span></a>"
            )
        );
        assert!(markup("in **src/a.rs**").contains("<b><a href=\"/repo/src/a.rs:1\">"));
    }

    #[test]
    fn urls_become_links() {
        assert_eq!(
            paragraph("See https://x.y/a_b_c?d=1&e=2. Or `http://localhost:80`, <https://z.y>."),
            format!(
                "See <a href=\"https://x.y/a_b_c?d=1&amp;e=2\">https://x.y/a_b_c?d=1&amp;e=2</a>. \
                 Or {CODE_START}<a href=\"http://localhost:80\">http://localhost:80</a></span>, \
                 <a href=\"https://z.y\">https://z.y</a>."
            )
        );
        // Links are not nested.
        assert_eq!(
            paragraph("[https://x.y](https://x.y/long)"),
            "<a href=\"https://x.y/long\">https://x.y</a>"
        );
        assert_eq!(
            link_text("src/a.rs on https://x.y/src/a.rs", &|link| Some(
                link.path.clone()
            )),
            "<a href=\"src/a.rs\">src/a.rs</a> on \
             <a href=\"https://x.y/src/a.rs\">https://x.y/src/a.rs</a>"
        );
    }

    #[test]
    fn an_unclosed_code_fence_still_shows_its_code() {
        assert_eq!(
            parse_text("```\nstill streaming"),
            vec![MdBlock::Code {
                language: String::new(),
                text: "still streaming".to_owned()
            }]
        );
    }
}
