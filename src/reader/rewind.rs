//! Reads the screens of Claude Code's `/rewind` menu. Claude offers no other
//! way to go back to an earlier message of a running session, so the reader
//! works that menu for you, and checks each screen before it presses a key.

/// What Claude's terminal shows, as far as rewinding needs to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    /// The input box, with the text in it.
    Input(String),
    /// The list of your prompts, with the line the cursor is on.
    Prompts {
        cursor: String,
    },
    /// What to restore, with the line the cursor is on.
    Actions {
        cursor: String,
    },
    Other,
}

/// The prompt to go back to.
#[derive(Debug, Clone)]
pub struct Target {
    pub text: String,
    /// The prompts after it, as the menu may show several alike.
    pub later: Vec<String>,
}

pub fn read_screen(text: &str) -> Screen {
    let text = text.replace('\u{a0}', " ");
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let Some(last) = lines.iter().rposition(|line| !line.is_empty()) else {
        return Screen::Other;
    };
    // The menus end the screen with their keys. The same words further up are
    // part of the conversation.
    let is_prompts = lines[last].contains("enter to continue");
    if is_prompts || lines[last].contains("enter to confirm") {
        let Some(title) = lines.iter().rposition(|line| *line == "Rewind") else {
            return Screen::Other;
        };
        let cursor = lines[title..]
            .iter()
            .find_map(|line| line.strip_prefix('❯'))
            .unwrap_or_default()
            .trim()
            .to_owned();
        return if is_prompts {
            Screen::Prompts { cursor }
        } else {
            Screen::Actions { cursor }
        };
    }
    let is_rule = |line: &&str| line.starts_with('─');
    let Some(start) = (1..=last)
        .rev()
        .find(|&index| lines[index].starts_with('❯') && is_rule(&lines[index - 1]))
    else {
        return Screen::Other;
    };
    let mut input = Vec::new();
    for line in &lines[start..] {
        if is_rule(line) {
            return Screen::Input(input.join("\n").trim_start_matches('❯').trim().to_owned());
        }
        input.push(*line);
    }
    Screen::Other
}

impl Target {
    /// How many prompts that look the same in the menu come after this one, or
    /// None when `label` is another prompt.
    pub fn same_after(&self, label: &str) -> Option<usize> {
        is_label_of(label, &self.text).then(|| {
            self.later
                .iter()
                .filter(|text| is_label_of(label, text))
                .count()
        })
    }
}

/// Whether the menu shows `prompt` as `label`: its first line, cut off with an
/// ellipsis when there is more.
fn is_label_of(label: &str, prompt: &str) -> bool {
    let words = |text: &str| {
        super::transcript::strip_image_markers(text.trim())
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let prompt = words(prompt);
    match label.strip_suffix('…') {
        Some(start) => prompt.starts_with(&words(start)),
        None => prompt == words(label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROMPTS: &str = "● three
▔▔▔▔▔▔▔▔
  Rewind

  Restore the code and/or conversation to the point before…

    Reply with only: one
    No code changes

  ❯ First line of several…
    a.txt +1

    (current)

  ↑/↓ to navigate · enter to continue · esc to cancel

";

    const ACTIONS: &str = "▔▔▔▔▔▔▔▔
  Rewind

  Restore to the point before you sent this message:

  │ Reply with only: two
  │ (33s ago)

    1. Restore code and conversation
  ❯ 2. Restore conversation
    3. Restore code

  ⚠ Restored files go back whole.

  enter to confirm · esc to go back";

    #[test]
    fn the_menu_screens_are_told_apart() {
        assert_eq!(
            read_screen(PROMPTS),
            Screen::Prompts {
                cursor: "First line of several…".to_owned()
            }
        );
        assert_eq!(
            read_screen(ACTIONS),
            Screen::Actions {
                cursor: "2. Restore conversation".to_owned()
            }
        );
        assert_eq!(read_screen("$ ls\na.txt\n"), Screen::Other);
        assert_eq!(read_screen(""), Screen::Other);
    }

    #[test]
    fn the_input_is_read_even_below_a_conversation_about_the_menu() {
        let screen = |input: &str| {
            format!(
                "❯ old prompt\n{PROMPTS}{ACTIONS}\n\n──────\n{input}\n── name ──\n  ⏵⏵ auto mode on\n"
            )
        };
        assert_eq!(
            read_screen(&screen("❯\u{a0}/rewind")),
            Screen::Input("/rewind".to_owned())
        );
        assert_eq!(
            read_screen(&screen("❯ two\n  lines")),
            Screen::Input("two\nlines".to_owned())
        );
        assert_eq!(read_screen(&screen("❯ ")), Screen::Input(String::new()));
    }

    #[test]
    fn prompts_are_recognised_by_their_menu_line() {
        let target = Target {
            text: "Fix  the bug\nin a.rs".to_owned(),
            later: vec![
                "Fix the bug in b.rs".to_owned(),
                "Fix the bug".to_owned(),
                "thanks".to_owned(),
            ],
        };
        assert_eq!(target.same_after("Fix the bug…"), Some(2));
        assert_eq!(target.same_after("Fix the bug in a…"), Some(0));
        assert_eq!(target.same_after("Fix the bug"), None);
        assert_eq!(target.same_after("(current)"), None);
        let image = Target {
            text: "what is this?".to_owned(),
            later: Vec::new(),
        };
        assert_eq!(image.same_after("[Image #3]what is this?"), Some(0));
    }
}
