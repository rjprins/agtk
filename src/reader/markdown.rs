//! Turns markdown into blocks of Pango markup that GTK labels show. The parser is
//! pulldown-cmark; this only maps what it finds.

use std::ops::Range;

pub use pulldown_cmark::Alignment;
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::file_links::{self, FileLink};
use crate::text::unescape_xml;

/// What GitHub renders.
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS)
    .union(Options::ENABLE_FOOTNOTES)
    .union(Options::ENABLE_GFM);

/// The href of a link to the file a path in prose names, or None when there
/// is no such file.
pub type FileHref<'a> = &'a dyn Fn(&FileLink) -> Option<String>;

#[derive(Debug, Clone, PartialEq)]
pub enum MdBlock {
    /// A paragraph, or a heading when `heading` has its level.
    Text {
        markup: String,
        heading: Option<u8>,
    },
    List(Vec<MdItem>),
    Quote(Vec<MdBlock>),
    Code {
        language: String,
        text: String,
    },
    /// The first row is the header.
    Table {
        alignments: Vec<Alignment>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

/// A list item. The marker is "•", "3.", a checkbox or the label of a footnote.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MdItem {
    pub marker: String,
    pub blocks: Vec<MdBlock>,
}

/// Inline markup that is open in the text being built.
struct OpenTag {
    close: &'static str,
    /// Set when the tag was written as HTML, not as markdown.
    html: Option<HtmlTag>,
}

struct HtmlTag {
    name: String,
    source: String,
    /// Where its opening markup sits in `Inline::markup`.
    range: Range<usize>,
}

/// The markup of one label.
struct Inline<'a> {
    markup: String,
    /// Text that has not gone into `markup` yet, because the parser can hand
    /// over one run of text, and so one path, in pieces.
    text: String,
    file_href: FileHref<'a>,
    open_tags: Vec<OpenTag>,
}

impl<'a> Inline<'a> {
    fn new(file_href: FileHref<'a>) -> Self {
        Self {
            markup: String::new(),
            text: String::new(),
            file_href,
            open_tags: Vec::new(),
        }
    }

    /// Adds what the event says to the text, or gives the event back when it is
    /// about a block.
    fn add<'e>(&mut self, event: Event<'e>) -> Option<Event<'e>> {
        if let Event::Text(text) = event {
            self.text.push_str(&text);
            return None;
        }
        self.flush_text();
        match event {
            Event::Start(Tag::Emphasis) => self.open("<i>", "</i>"),
            Event::Start(Tag::Strong) => self.open("<b>", "</b>"),
            Event::Start(Tag::Strikethrough) => self.open("<s>", "</s>"),
            Event::Start(Tag::Link { dest_url, .. }) => self.open(&link_start(&dest_url), "</a>"),
            Event::Start(Tag::Image { dest_url, .. }) => {
                if self.in_link() || dest_url.is_empty() {
                    self.open("<i>[image: ", "]</i>");
                } else {
                    let link = link_start(&dest_url);
                    self.open(&format!("{link}<i>[image: "), "]</i></a>");
                }
            }
            Event::End(
                TagEnd::Emphasis
                | TagEnd::Strong
                | TagEnd::Strikethrough
                | TagEnd::Link
                | TagEnd::Image,
            ) => self.close(),
            Event::Code(code) => self.inline_code(&code),
            Event::SoftBreak => self.markup.push(' '),
            Event::HardBreak => self.markup.push('\n'),
            Event::InlineHtml(html) => self.inline_html(&html),
            Event::Html(html) => self.markup.push_str(&glib::markup_escape_text(&html)),
            Event::FootnoteReference(label) => {
                let label = glib::markup_escape_text(&label);
                self.markup.push_str(&format!("<sup>{label}</sup>"));
            }
            event => return Some(event),
        }
        None
    }

    fn open(&mut self, open: &str, close: &'static str) {
        self.markup.push_str(open);
        self.open_tags.push(OpenTag { close, html: None });
    }

    fn in_link(&self) -> bool {
        self.open_tags.iter().any(|tag| tag.close.ends_with("</a>"))
    }

    /// Writes the text collected so far, with links on URLs and the paths of
    /// files that exist, unless it already sits in a link.
    fn flush_text(&mut self) {
        if self.text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.text);
        if self.in_link() {
            self.markup.push_str(&glib::markup_escape_text(&text));
        } else {
            self.markup.push_str(&link_text(&text, self.file_href));
        }
    }

    fn inline_code(&mut self, code: &str) {
        if self.in_link() {
            self.markup.push_str(&inline_code(code));
        } else {
            self.markup.push_str(CODE_START);
            self.markup.push_str(&link_text(code, self.file_href));
            self.markup.push_str("</span>");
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
    fn take(&mut self) -> String {
        self.flush_text();
        self.abandon_html();
        std::mem::take(&mut self.markup).trim().to_owned()
    }
}

/// Reads the parser's events into blocks, each container with the blocks in it.
struct Reader<'a, 'e> {
    events: Parser<'e>,
    file_href: FileHref<'a>,
}

impl Reader<'_, '_> {
    /// The blocks up to the end of the container that is open. Its marker is set
    /// only when it is an item of a task list.
    fn read(&mut self) -> MdItem {
        let mut item = MdItem::default();
        let mut inline = Inline::new(self.file_href);
        let mut heading = None;
        while let Some(event) = self.events.next() {
            let Some(event) = inline.add(event) else {
                continue;
            };
            // Text in a list item can come without a paragraph around it, so any
            // block ends it.
            let markup = inline.take();
            if !markup.is_empty() {
                item.blocks.push(MdBlock::Text { markup, heading });
            }
            heading = None;
            let block = match event {
                Event::Start(Tag::Heading { level, .. }) => {
                    heading = Some(level as u8);
                    continue;
                }
                Event::Start(Tag::Paragraph | Tag::HtmlBlock)
                | Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::HtmlBlock) => {
                    continue;
                }
                Event::TaskListMarker(is_done) => {
                    item.marker = if is_done { "☑" } else { "☐" }.to_owned();
                    continue;
                }
                Event::Start(Tag::BlockQuote(kind)) => {
                    let title = kind.map(|kind| MdBlock::Text {
                        markup: format!("<b>{}</b>", alert_title(kind)),
                        heading: None,
                    });
                    MdBlock::Quote(title.into_iter().chain(self.read().blocks).collect())
                }
                Event::Start(Tag::CodeBlock(kind)) => self.code(&kind),
                Event::Start(Tag::List(first)) => self.list(first),
                Event::Start(Tag::Table(alignments)) => self.table(alignments),
                Event::Start(Tag::FootnoteDefinition(label)) => MdBlock::List(vec![MdItem {
                    marker: label.to_string(),
                    blocks: self.read().blocks,
                }]),
                Event::Rule => MdBlock::Rule,
                _ => break,
            };
            item.blocks.push(block);
        }
        item
    }

    fn code(&mut self, kind: &CodeBlockKind<'_>) -> MdBlock {
        let language = match kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or_default(),
            CodeBlockKind::Indented => "",
        };
        let mut text = String::new();
        while let Some(Event::Text(chunk)) = self.events.next() {
            text.push_str(&chunk);
        }
        if text.ends_with('\n') {
            text.pop();
        }
        MdBlock::Code {
            language: language.to_owned(),
            text,
        }
    }

    fn list(&mut self, first: Option<u64>) -> MdBlock {
        let mut items = Vec::new();
        let mut number = first;
        while let Some(Event::Start(Tag::Item)) = self.events.next() {
            let mut item = self.read();
            if item.marker.is_empty() {
                item.marker = number.map_or("•".to_owned(), |number| format!("{number}."));
            }
            number = number.map(|number| number + 1);
            items.push(item);
        }
        MdBlock::List(items)
    }

    fn table(&mut self, alignments: Vec<Alignment>) -> MdBlock {
        let mut rows = Vec::new();
        let mut row = Vec::new();
        let mut cell = Inline::new(self.file_href);
        for event in self.events.by_ref() {
            match cell.add(event) {
                Some(Event::End(TagEnd::TableCell)) => row.push(cell.take()),
                Some(Event::End(TagEnd::TableHead | TagEnd::TableRow)) => {
                    rows.push(std::mem::take(&mut row));
                }
                Some(Event::End(TagEnd::Table)) => break,
                _ => {}
            }
        }
        MdBlock::Table { alignments, rows }
    }
}

/// What GitHub writes above a quote that starts with, for example, `[!NOTE]`.
fn alert_title(kind: BlockQuoteKind) -> &'static str {
    match kind {
        BlockQuoteKind::Note => "Note",
        BlockQuoteKind::Tip => "Tip",
        BlockQuoteKind::Important => "Important",
        BlockQuoteKind::Warning => "Warning",
        BlockQuoteKind::Caution => "Caution",
    }
}

/// Parses an agent's markdown. URLs and the paths of files that `file_href`
/// knows become links.
pub fn parse(markdown: &str, file_href: FileHref<'_>) -> Vec<MdBlock> {
    let events = Parser::new_ext(markdown, OPTIONS);
    Reader { events, file_href }.read().blocks
}

/// The end of a text that shows at most `room` characters, or None when there is
/// no text. The address of a link does not count, for example. It starts where
/// what is left is still the same markdown: at a block, a list item, a line or a
/// table row, which takes the header of its table along. It starts with "…" when
/// that is halfway a block.
pub fn end_of(markdown: &str, room: usize) -> Option<String> {
    // The indent of the first line counts, as in a list.
    let text = markdown.trim_end().trim_start_matches(['\r', '\n']);
    let shown = |event: &Event<'_>| match event {
        Event::Text(text) | Event::Code(text) | Event::Html(text) | Event::InlineHtml(text) => {
            text.chars().count()
        }
        _ => 0,
    };
    // What shows from the place that the parser is at.
    let mut left = Parser::new_ext(text, OPTIONS)
        .map(|event| shown(&event))
        .sum::<usize>();
    if left <= room {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    // The outermost block, how many tags are open, and how many of those are
    // inline: a line that starts halfway bold text would show its asterisks.
    let (mut block, mut depth, mut inline_depth) = (0..0, 0, 0);
    // Where the table starts, with its header and how much that shows.
    let (mut table, mut header, mut header_shown) = (0, "", 0);
    for (event, range) in Parser::new_ext(text, OPTIONS).into_offset_iter() {
        left -= shown(&event);
        if depth == 0 {
            block = line_start(range.start)..range.end;
        }
        let is_inline = |tag: TagEnd| {
            use TagEnd::{Emphasis, Image, Link, Strikethrough, Strong};
            matches!(tag, Emphasis | Strong | Strikethrough | Link | Image)
        };
        let start = match &event {
            Event::Start(tag) => {
                depth += 1;
                match tag {
                    tag if is_inline(tag.to_end()) => {
                        inline_depth += 1;
                        continue;
                    }
                    Tag::TableHead | Tag::TableCell => continue,
                    Tag::Table(_) => {
                        (table, header, header_shown) = (line_start(range.start), "", left);
                    }
                    Tag::TableRow if header.is_empty() => {
                        header = &text[table..line_start(range.start)];
                        header_shown -= left;
                    }
                    _ => {}
                }
                line_start(range.start)
            }
            Event::End(tag) => {
                depth -= 1;
                inline_depth -= i32::from(is_inline(*tag));
                continue;
            }
            Event::Rule => line_start(range.start),
            Event::SoftBreak | Event::HardBreak if inline_depth == 0 => line_start(range.end),
            _ => continue,
        };
        let (header, header_shown) = match event {
            Event::Start(Tag::TableRow) => (header, header_shown),
            _ => ("", 0),
        };
        if left + header_shown > room {
            continue;
        }
        let mark = if start > block.start { "…\n\n" } else { "" };
        // Moved to the left as a whole: far to the right it would show as code.
        let margin = text[start..].len() - text[start..].trim_start_matches(' ').len();
        let end = block.end.max(start);
        return Some(format!(
            "{mark}{}{}{}",
            outdent(header, margin),
            outdent(&text[start..end], margin),
            &text[end..]
        ));
    }
    // One long paragraph, or code, without a place to start.
    let skipped = text.chars().count().saturating_sub(room);
    let end = text.chars().skip(skipped).collect::<String>();
    Some(format!("…{}", end.trim_start()))
}

/// The lines, moved this many spaces to the left. A line with fewer is outside the
/// list they were in, and what follows moves along with that one. A blank line goes
/// before it: right after a paragraph, a "3." is text and not an item.
fn outdent(lines: &str, mut margin: usize) -> String {
    let mut outdented = String::with_capacity(lines.len());
    for line in lines.split_inclusive('\n') {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent < margin && !line.trim().is_empty() {
            margin = indent;
            if !outdented.ends_with("\n\n") {
                outdented.push('\n');
            }
        }
        outdented.push_str(&line[indent.min(margin)..]);
    }
    outdented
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

    fn text(markup: &str) -> MdBlock {
        MdBlock::Text {
            markup: markup.to_owned(),
            heading: None,
        }
    }

    fn heading(level: u8, markup: &str) -> MdBlock {
        MdBlock::Text {
            markup: markup.to_owned(),
            heading: Some(level),
        }
    }

    fn code(text: &str) -> MdBlock {
        MdBlock::Code {
            language: String::new(),
            text: text.to_owned(),
        }
    }

    fn item(marker: &str, blocks: Vec<MdBlock>) -> MdItem {
        MdItem {
            marker: marker.to_owned(),
            blocks,
        }
    }

    fn table(alignments: &[Alignment], rows: &[&[&str]]) -> MdBlock {
        let row = |cells: &&[&str]| cells.iter().map(|&cell| cell.to_owned()).collect();
        MdBlock::Table {
            alignments: alignments.to_vec(),
            rows: rows.iter().map(row).collect(),
        }
    }

    #[test]
    fn lists_headings_code_and_tables() {
        let blocks = parse_text(
            "# Title\n\n1. one\n2. two\n   - nested\n\n```rust\nfn x() {}\n```\n\n---\n\n\
             | a | b | c |\n|---|--:|:-:|\n| 1 | **2** | x\\|y |\n",
        );
        assert_eq!(
            blocks,
            [
                heading(1, "Title"),
                MdBlock::List(vec![
                    item("1.", vec![text("one")]),
                    item(
                        "2.",
                        vec![
                            text("two"),
                            MdBlock::List(vec![item("•", vec![text("nested")])])
                        ]
                    ),
                ]),
                MdBlock::Code {
                    language: "rust".to_owned(),
                    text: "fn x() {}".to_owned()
                },
                MdBlock::Rule,
                table(
                    &[Alignment::None, Alignment::Right, Alignment::Center],
                    &[&["a", "b", "c"], &["1", "<b>2</b>", "x|y"]]
                ),
            ]
        );
    }

    #[test]
    fn a_list_item_keeps_every_block_in_it() {
        assert_eq!(
            parse_text(
                "7. Run:\n   ```\n   ls\n   ```\n   and look.\n\n   > Careful\n\n\
                 8. ```\n   pwd\n   ```\n9. # Big\n\n   small\n10.\n"
            ),
            [MdBlock::List(vec![
                item(
                    "7.",
                    vec![
                        text("Run:"),
                        code("ls"),
                        text("and look."),
                        MdBlock::Quote(vec![text("Careful")])
                    ]
                ),
                item("8.", vec![code("pwd")]),
                item("9.", vec![heading(1, "Big"), text("small")]),
                item("10.", vec![]),
            ])]
        );
        assert_eq!(
            parse_text("- one\n\n  | a |\n  |---|\n  | 1 |\n"),
            [MdBlock::List(vec![item(
                "•",
                vec![text("one"), table(&[Alignment::None], &[&["a"], &["1"]])]
            )])]
        );
    }

    #[test]
    fn a_task_has_a_checkbox_for_a_marker() {
        // Without and with a paragraph around the text.
        for markdown in ["- [x] done\n- [ ] to do", "- [x] done\n\n- [ ] to do"] {
            assert_eq!(
                parse_text(markdown),
                [MdBlock::List(vec![
                    item("☑", vec![text("done")]),
                    item("☐", vec![text("to do")]),
                ])]
            );
        }
    }

    #[test]
    fn a_quote_keeps_every_block_in_it() {
        assert_eq!(
            parse_text("> Dear all,\n>\n> 1. one\n> 2. two\n>\n> > earlier\n\nSend it?"),
            [
                MdBlock::Quote(vec![
                    text("Dear all,"),
                    MdBlock::List(vec![
                        item("1.", vec![text("one")]),
                        item("2.", vec![text("two")]),
                    ]),
                    MdBlock::Quote(vec![text("earlier")]),
                ]),
                text("Send it?"),
            ]
        );
        assert_eq!(
            parse_text("> [!WARNING]\n> It deletes."),
            [MdBlock::Quote(vec![
                text("<b>Warning</b>"),
                text("It deletes.")
            ])]
        );
    }

    #[test]
    fn footnotes_images_and_html_blocks() {
        assert_eq!(
            parse_text("Sure[^1], not [^2].\n\n[^1]: The source."),
            [
                text("Sure<sup>1</sup>, not [^2]."),
                MdBlock::List(vec![item("1", vec![text("The source.")])]),
            ]
        );
        assert_eq!(
            paragraph("![a plan](https://x.y/p.png) [![b](c.png)](https://z)"),
            "<a href=\"https://x.y/p.png\"><i>[image: a plan]</i></a> \
             <a href=\"https://z\"><i>[image: b]</i></a>"
        );
        // The text after it is a paragraph of its own.
        assert_eq!(
            parse_text("<details>\n\nInside\n\n</details>\n\nAfter"),
            [
                text("&lt;details&gt;"),
                text("Inside"),
                text("&lt;/details&gt;"),
                text("After"),
            ]
        );
    }

    #[test]
    fn the_end_of_a_text_starts_at_a_block() {
        assert_eq!(end_of(" \n", 10), None);
        assert_eq!(end_of("  - a\n  - b\n", 20).unwrap(), "  - a\n  - b");
        assert_eq!(
            end_of("One.\n\n## Two\n\nThree?", 9).unwrap(),
            "## Two\n\nThree?"
        );
        // A line does not start halfway bold text.
        assert_eq!(end_of("one\ntwo\nthree", 8).unwrap(), "…\n\ntwo\nthree");
        assert_eq!(
            end_of("one **two\nthree** four\nfive", 15).unwrap(),
            "…\n\nfive"
        );
        // Half a code block would show as text, whatever its fence.
        let code = "~~~~\n```\nx\n\nmore\n~~~~\n\nRun it?";
        assert_eq!(end_of(code, 15).unwrap(), "Run it?");
    }

    #[test]
    fn the_end_of_a_list_starts_at_an_item() {
        let list = "Choices:\n\n1. one\n\n   - a\n     more\n   - b\n\n2. two";
        let end = end_of(list, 10).unwrap();
        assert_eq!(end, "…\n\n- a\n  more\n- b\n\n2. two");
        let nested = |blocks: &[MdBlock]| blocks.iter().any(|b| matches!(b, MdBlock::Code { .. }));
        assert!(!nested(&parse_text(&end)));
        assert_eq!(end_of(list, 3).unwrap(), "…\n\n2. two");
        assert_eq!(
            end_of("2. two two\n   - a\n\n   then\n3. three\n   - b", 11).unwrap(),
            "…\n\n- a\n\nthen\n\n3. three\n   - b"
        );
        // Code after the list keeps its indent.
        assert_eq!(
            end_of("- one one one\n  - two\n\nthen\n\n      x", 10).unwrap(),
            "…\n\n- two\n\nthen\n\n      x"
        );
    }

    #[test]
    fn the_end_of_a_table_keeps_its_header() {
        let rows = (1..=9)
            .map(|n| format!("| [Moderna {n}](https://x.y/{n}) | € {n} |"))
            .collect::<Vec<_>>();
        let message = format!(
            "Prices:\n\n| Fabric | Price |\n|---|--:|\n{}\n\nWhich one?",
            rows.join("\n")
        );
        let end = end_of(&message, 50).unwrap();
        let blocks = parse_text(&end);
        let [mark, MdBlock::Table { alignments, rows }, question] = blocks.as_slice() else {
            panic!("{blocks:?}");
        };
        assert_eq!((mark, question), (&text("…"), &text("Which one?")));
        assert_eq!(alignments, &[Alignment::None, Alignment::Right]);
        assert_eq!(rows.first().unwrap(), &["Fabric", "Price"]);
        assert_eq!(rows.last().unwrap()[1], "€ 9");
        assert_eq!(rows.len(), 3);
        // The header alone, or without one row, says nothing.
        assert_eq!(end_of(&message, 30).unwrap(), "Which one?");
        // In a list the header moves to the left with its rows.
        let item = "- Prices:\n\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n  | 3 | 4 |";
        assert_eq!(
            end_of(item, 5).unwrap(),
            "…\n\n| a | b |\n|---|---|\n| 3 | 4 |"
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
