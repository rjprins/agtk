//! Text operations shared by paths and agent previews.

/// Keeps at most `max_chars` Unicode scalar values, appending an ellipsis
/// only when more text follows.
pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    let Some((end, _)) = text.char_indices().nth(max_chars) else {
        return text.to_owned();
    };
    let mut value = text[..end].to_owned();
    value.push('…');
    value
}

/// The text with its first letter in upper case.
pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// The text as a Markdown quote, so it stands apart in a prompt.
pub(crate) fn quote_comment(content: &str) -> String {
    content
        .trim()
        .lines()
        .map(|line| format!("> {line}").trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Pasted into a terminal, so nothing but newlines may steer it.
pub(crate) fn strip_control_characters(prompt: &str) -> String {
    prompt.replace(
        |character: char| character.is_control() && character != '\n',
        " ",
    )
}

/// How long the control sequence at the start of `input` is, such as `ESC [ 2 m`.
pub(crate) fn escape_sequence_len(input: &str) -> usize {
    input
        .as_bytes()
        .iter()
        .skip(2)
        .position(|byte| (0x40..=0x7e).contains(byte))
        .map_or(input.len(), |index| index + 3)
}

/// The terminal's answers to an agent's queries reach us like typing, such as
/// `ESC P >|VTE(8401) ESC \` at every startup. They run up to a terminator.
pub(crate) fn string_sequence_len(input: &str) -> Option<usize> {
    let body = input
        .strip_prefix('\u{1b}')?
        .strip_prefix([']', 'P', 'X', '^', '_'])?;
    let end = ["\u{1b}\\", "\u{7}"]
        .into_iter()
        .filter_map(|end| body.find(end).map(|index| index + end.len()))
        .min()
        .unwrap_or(body.len());
    Some(input.len() - body.len() + end)
}

/// Removes the sequences that give text color in a terminal or move its cursor.
/// Elsewhere they show as boxes with numbers.
pub(crate) fn strip_escape_sequences(text: &str) -> String {
    const ESCAPE: char = '\u{1b}';
    let mut kept = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(ESCAPE) {
        kept.push_str(&rest[..start]);
        rest = &rest[start..];
        let len = if rest.starts_with("\u{1b}[") {
            escape_sequence_len(rest)
        } else if let Some(len) = string_sequence_len(rest) {
            // One without an end would take the rest of the text along.
            let has_end = rest[..len].ends_with(['\u{7}', '\\']);
            if has_end { len } else { 1 }
        } else {
            // Such as `ESC ( B`, which picks a character set.
            let between = rest[1..]
                .bytes()
                .take_while(|byte| (0x20..=0x2f).contains(byte));
            let end = 1 + between.count();
            end + rest[end..].chars().next().map_or(0, char::len_utf8)
        };
        rest = &rest[len..];
    }
    kept.push_str(rest);
    kept
}

/// Removes the `<pasted_content id="…">` markers Claude Code logs around pasted
/// text, keeping the text. Only a pair with the same id counts, so a marker
/// that is itself part of a prompt stays.
pub(crate) fn unwrap_pasted_content(text: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    let mut rest = text;
    let mut kept = String::new();
    while let Some(start) = rest.find(OPEN) {
        let after_open = &rest[start + OPEN.len()..];
        let pasted = after_open.split_once("\">").and_then(|(id, body)| {
            let is_id = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
            is_id
                .then(|| body.split_once(&format!("</pasted_content id=\"{id}\">")))
                .flatten()
        });
        if let Some((body, after)) = pasted {
            kept.push_str(&rest[..start]);
            let body = body.strip_prefix('\n').unwrap_or(body);
            kept.push_str(body.strip_suffix('\n').unwrap_or(body));
            rest = after;
        } else {
            kept.push_str(&rest[..start + OPEN.len()]);
            rest = after_open;
        }
    }
    kept.push_str(rest);
    kept
}

/// Decodes the escapes XML and HTML use for their own characters.
pub(crate) fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&") // Last, so it never creates another escape.
}

/// The text of an HTML fragment, with a line per paragraph and list item.
pub(crate) fn html_to_text(html: &str) -> String {
    let mut text = String::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        push_words(&mut text, &rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            rest = &rest[start..];
            break;
        };
        let tag = &rest[start + 1..start + end];
        let name = tag
            .trim_start_matches('/')
            .split(|character: char| !character.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let ends_line = matches!(
            name.as_str(),
            "p" | "div"
                | "br"
                | "li"
                | "ul"
                | "ol"
                | "tr"
                | "table"
                | "pre"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
        );
        if ends_line && !text.is_empty() && !text.ends_with('\n') {
            text.truncate(text.trim_end().len());
            text.push('\n');
        }
        if name == "li" && !tag.starts_with('/') {
            text.push_str("• ");
        } else if matches!(name.as_str(), "td" | "th") && tag.starts_with('/') {
            text.push_str("  ");
        }
        rest = &rest[start + end + 1..];
    }
    push_words(&mut text, rest);
    text.trim().to_owned()
}

/// Adds text from HTML, where any run of white space is one space.
fn push_words(text: &mut String, html: &str) {
    let words = unescape_xml(&html.replace("&nbsp;", " "));
    for character in words.chars() {
        if !character.is_whitespace() {
            text.push(character);
        } else if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            text.push(' ');
        }
    }
}

/// Decodes percent escapes without assuming the result is UTF-8. A plus is
/// literal here: these are URL paths, not form data.
pub(crate) fn percent_decode(value: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut input = value.as_bytes().iter().copied();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = hex(input.next()?)?;
            let low = hex(input.next()?)?;
            bytes.push(high * 16 + low);
        } else {
            bytes.push(byte);
        }
    }
    Some(bytes)
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        html_to_text, percent_decode, strip_escape_sequences, truncate_chars, unwrap_pasted_content,
    };

    #[test]
    fn html_becomes_a_line_per_paragraph_and_list_item() {
        assert_eq!(
            html_to_text(
                "<div><h3>Why </h3><p>It&nbsp;is\n  <b>slow</b> &amp; old.<br></p><ul><li>One </li><li>Two</li></ul></div>"
            ),
            "Why\nIt is slow & old.\n• One\n• Two"
        );
        assert_eq!(html_to_text("Plain a < b"), "Plain a < b");
        assert_eq!(html_to_text(""), "");
    }

    #[test]
    fn terminal_colors_are_left_out_of_text() {
        let strip = strip_escape_sequences;
        assert_eq!(
            strip("\u{1b}[2mCompacted (ctrl+x o)\u{1b}[22m"),
            "Compacted (ctrl+x o)"
        );
        assert_eq!(strip("a\u{1b}[1;38;5;12mé\u{1b}(B\u{1b}[m\nb"), "aé\nb");
        let link = "\u{1b}]8;;https://example.org\u{1b}\\here\u{1b}]8;;\u{7}!";
        assert_eq!(strip(link), "here!");
        // What is cut off or no sequence at all takes no text along.
        assert_eq!(strip("\u{1b}]8;;https"), "]8;;https");
        assert_eq!(strip("end\u{1b}"), "end");
        assert_eq!(strip("end\u{1b}["), "end");
        assert_eq!(strip("[2m stays"), "[2m stays");
    }

    #[test]
    fn truncation_handles_unicode_and_exact_limits() {
        assert_eq!(truncate_chars("é🦀界", 2), "é🦀…");
        assert_eq!(truncate_chars("é🦀界", 3), "é🦀界");
        assert_eq!(truncate_chars("é🦀界", 0), "…");
        assert_eq!(truncate_chars("", 0), "");
        assert_eq!(truncate_chars("é🦀界", usize::MAX), "é🦀界");
    }

    #[test]
    fn pasted_content_loses_its_markers_but_not_its_text() {
        assert_eq!(
            unwrap_pasted_content(
                "see\n\n<pasted_content id=\"1f74\">\none\n\ntwo\n</pasted_content id=\"1f74\">\n\nand <pasted_content id=\"1f74\">\nthree\n</pasted_content id=\"1f74\">"
            ),
            "see\n\none\n\ntwo\n\nand three"
        );
        for unpaired in [
            "why <pasted_content id=\"1f74\">?",
            "<pasted_content id=\"1f74\">\nx\n</pasted_content id=\"9f24\">",
            "<pasted_content id=\"",
            "<pasted_content>x</pasted_content>",
        ] {
            assert_eq!(unwrap_pasted_content(unpaired), unpaired);
        }
    }

    #[test]
    fn decoding_keeps_literal_pluses_and_non_utf8_path_bytes() {
        assert_eq!(
            percent_decode("a+b%20%C3%A9%ff"),
            Some(b"a+b \xc3\xa9\xff".to_vec())
        );
        for invalid in ["%", "%2", "%zz", "%+1"] {
            assert_eq!(percent_decode(invalid), None);
        }
    }
}
