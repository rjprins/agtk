//! Emacs keys in a text view. GTK 4 has no key themes, so it ignores the desktop's
//! Emacs setting. The same keys as in the code viewer's comment box (comment.js).

use gtk::gdk::{Key, ModifierType};
use gtk::prelude::*;
use gtk::{DeleteType, MovementStep};

use super::shortcuts_ui::SHORTCUT_MODIFIERS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Move(MovementStep, i32),
    Delete(DeleteType, i32),
}

fn command(key: Key, modifiers: ModifierType) -> Option<Command> {
    use Command::{Delete, Move};
    let modifiers = modifiers & SHORTCUT_MODIFIERS;
    // Caps Lock gives the capital.
    let key = key.to_lower();
    if modifiers == ModifierType::CONTROL_MASK {
        Some(match key {
            Key::a => Move(MovementStep::ParagraphEnds, -1),
            Key::e => Move(MovementStep::ParagraphEnds, 1),
            Key::b => Move(MovementStep::LogicalPositions, -1),
            Key::f => Move(MovementStep::LogicalPositions, 1),
            Key::p => Move(MovementStep::DisplayLines, -1),
            Key::n => Move(MovementStep::DisplayLines, 1),
            Key::d => Delete(DeleteType::Chars, 1),
            Key::h => Delete(DeleteType::Chars, -1),
            // At the end of a line, joins the next line, as Emacs does.
            Key::k => Delete(DeleteType::ParagraphEnds, 1),
            _ => return None,
        })
    } else if modifiers == ModifierType::ALT_MASK {
        Some(match key {
            Key::b => Move(MovementStep::Words, -1),
            Key::f => Move(MovementStep::Words, 1),
            Key::d => Delete(DeleteType::WordEnds, 1),
            Key::BackSpace => Delete(DeleteType::WordEnds, -1),
            _ => return None,
        })
    } else {
        None
    }
}

/// Runs the Emacs motion or edit a key asks for. Returns whether there was one.
pub(super) fn handle(view: &gtk::TextView, key: Key, modifiers: ModifierType) -> bool {
    match command(key, modifiers) {
        Some(Command::Move(step, count)) => view.emit_move_cursor(step, count, false),
        Some(Command::Delete(kind, count)) => view.emit_delete_from_cursor(kind, count),
        None => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_emacs_keys() {
        let control = ModifierType::CONTROL_MASK;
        let alt = ModifierType::ALT_MASK;
        let back = Some(Command::Move(MovementStep::LogicalPositions, -1));
        assert_eq!(command(Key::b, control), back);
        assert_eq!(command(Key::B, control | ModifierType::LOCK_MASK), back);
        assert_eq!(
            command(Key::b, alt),
            Some(Command::Move(MovementStep::Words, -1))
        );
        assert_eq!(
            command(Key::BackSpace, alt),
            Some(Command::Delete(DeleteType::WordEnds, -1))
        );
        for (key, modifiers) in [
            (Key::b, ModifierType::empty()),
            (Key::F, control | ModifierType::SHIFT_MASK),
            (Key::f, control | alt),
            (Key::v, control),
            (Key::BackSpace, control),
        ] {
            assert_eq!(command(key, modifiers), None, "{key:?} {modifiers:?}");
        }
    }
}
