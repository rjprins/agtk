//! A comment box under text selected with the mouse in an agent's terminal. It
//! sends the selection with the comment to that same session. Copying the
//! selection stays as it is.

use super::*;

const BOX_WIDTH: i32 = 420;
/// Space between the box and the terminal's edges.
const EDGE: i32 = 8;
const MAX_FIELD_HEIGHT: i32 = 160;
/// Longer selections are cut, so a stray select-all stays a sensible message.
const MAX_QUOTE_BYTES: usize = 30 * 1024;
const HINT: &str = "Enter sends, Shift+Enter adds a line, Esc closes";

/// The box over one terminal.
#[derive(Clone)]
struct TerminalComment {
    root: gtk::Box,
    view: gtk::TextView,
    status: gtk::Label,
    send: gtk::Button,
    /// The selection the comment is about, taken when the mouse let go.
    selection: Rc<RefCell<String>>,
    /// The text selected since the mouse went down. VTE drops its own selection
    /// once the copy below takes the primary selection, before the mouse lets go.
    picked: Rc<RefCell<Option<String>>>,
    /// Where the mouse let go, in the terminal's coordinates.
    anchor: Rc<Cell<(f64, f64)>>,
}

impl TerminalComment {
    fn new() -> Self {
        let view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(4)
            .bottom_margin(4)
            .left_margin(6)
            .right_margin(6)
            .build();
        view.update_property(&[gtk::accessible::Property::Label("Comment")]);
        let field = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(MAX_FIELD_HEIGHT)
            .child(&view)
            .build();
        field.add_css_class("terminal-comment-field");
        let status = gtk::Label::new(Some(HINT));
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_wrap(true);
        status.add_css_class("caption");
        status.add_css_class("dim-label");
        let send = gtk::Button::with_label("Send");
        send.set_valign(gtk::Align::Center);
        send.set_tooltip_text(Some("Send the selection with the comment to this session"));
        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        footer.append(&status);
        footer.append(&send);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("terminal-comment");
        root.append(&field);
        root.append(&footer);
        root.set_visible(false);
        let hint = status.clone();
        view.buffer().connect_changed(move |_| hint.set_text(HINT));
        Self {
            root,
            view,
            status,
            send,
            selection: Rc::default(),
            picked: Rc::default(),
            anchor: Rc::default(),
        }
    }

    fn comment(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// Drops the comment and hides the box.
    fn close(&self) {
        self.view.buffer().set_text("");
        self.root.set_visible(false);
    }

    /// Where the box goes in an overlay `width` by `height`: under the point the
    /// mouse let go, or above it when there is no room below.
    fn place(&self, width: i32, height: i32, line_height: i32) -> gtk::gdk::Rectangle {
        let box_width = BOX_WIDTH.min(width - 2 * EDGE).max(1);
        let (_, box_height, _, _) = self.root.measure(gtk::Orientation::Vertical, box_width);
        let (x, y) = self.anchor.get();
        let (x, y) = (x as i32, y as i32);
        let left = (x - box_width / 2).clamp(EDGE, (width - box_width - EDGE).max(EDGE));
        let below = y + line_height;
        let above = y - line_height - box_height;
        let top = if below + box_height + EDGE <= height || above < EDGE {
            below
        } else {
            above
        };
        let top = top.clamp(EDGE, (height - box_height - EDGE).max(EDGE));
        gtk::gdk::Rectangle::new(left, top, box_width, box_height)
    }
}

impl Workspace {
    /// The terminal's page, with a comment box that opens on text selected in an
    /// agent session.
    pub(super) fn terminal_page_with_comments(
        &self,
        terminal: &vte::Terminal,
        id: &str,
    ) -> gtk::Widget {
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&sessions::terminal_page(terminal)));
        let comment = TerminalComment::new();
        overlay.add_overlay(&comment.root);
        let placed = comment.clone();
        let line = terminal.clone();
        overlay.connect_get_child_position(move |overlay, child| {
            (child == placed.root.upcast_ref::<gtk::Widget>()).then(|| {
                let line_height = i32::try_from(line.char_height()).unwrap_or(16);
                placed.place(overlay.width(), overlay.height(), line_height)
            })
        });

        // An input method uses Enter and Escape itself while it composes.
        let composing = Rc::new(Cell::new(false));
        let preedit = composing.clone();
        comment
            .view
            .connect_preedit_changed(move |_, text| preedit.set(!text.is_empty()));
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        let key_id = id.to_owned();
        let key_comment = comment.clone();
        let key_terminal = terminal.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            if composing.get() {
                return glib::Propagation::Proceed;
            }
            match key {
                gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter
                    if !modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK) =>
                {
                    workspace.send_terminal_comment(&key_id, &key_comment, &key_terminal);
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::Escape => {
                    key_comment.close();
                    key_terminal.grab_focus();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        comment.view.add_controller(keys);
        let workspace = self.clone();
        let send_id = id.to_owned();
        let send_comment = comment.clone();
        let send_terminal = terminal.clone();
        comment.send.connect_clicked(move |_| {
            workspace.send_terminal_comment(&send_id, &send_comment, &send_terminal);
        });

        let picked = comment.picked.clone();
        terminal.connect_selection_changed(move |terminal| {
            let Some(selection) = terminal.text_selected(vte::Format::Text) else {
                return;
            };
            if let Some(cleaned) = copyable_selection(selection.as_str()) {
                // Keep the normal clipboard for Ctrl+V and the primary
                // selection for Linux middle-click paste in sync.
                terminal.clipboard().set_text(&cleaned);
                terminal.primary_clipboard().set_text(&cleaned);
                picked.replace(Some(cleaned));
            }
        });

        // Raw events, because a gesture would lose the sequence to VTE's own.
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        let offer_id = id.to_owned();
        events.connect_event(move |controller, event| {
            let primary = event
                .downcast_ref::<gtk::gdk::ButtonEvent>()
                .is_some_and(|button| button.button() == gtk::gdk::BUTTON_PRIMARY);
            if primary && event.event_type() == gtk::gdk::EventType::ButtonPress {
                comment.picked.replace(None);
            }
            if !primary || event.event_type() != gtk::gdk::EventType::ButtonRelease {
                return glib::Propagation::Proceed;
            }
            let Some(terminal) = controller.widget().and_downcast::<vte::Terminal>() else {
                return glib::Propagation::Proceed;
            };
            let Some(position) = sessions::widget_position(&terminal, event) else {
                return glib::Propagation::Proceed;
            };
            // VTE handles this release after us.
            let workspace = workspace.clone();
            let id = offer_id.clone();
            let comment = comment.clone();
            glib::idle_add_local_once(move || {
                workspace.offer_terminal_comment(&id, &comment, position);
            });
            glib::Propagation::Proceed
        });
        terminal.add_controller(events);
        overlay.upcast()
    }

    /// Opens the box under text just selected in a running agent session, or
    /// closes an empty one when the click selected nothing.
    fn offer_terminal_comment(&self, id: &str, comment: &TerminalComment, position: (f64, f64)) {
        let selection = comment.picked.take();
        let commentable = self.sessions.borrow().get(id).is_some_and(|session| {
            status_ui::is_agent(session.record.kind) && session.record.state != SessionState::Exited
        });
        let Some(selection) = selection.filter(|_| commentable) else {
            if comment.comment().trim().is_empty() {
                comment.close();
            }
            return;
        };
        *comment.selection.borrow_mut() = selection;
        comment.anchor.set(position);
        comment.status.set_text(HINT);
        comment.root.set_visible(true);
        comment.root.queue_resize();
        comment.view.grab_focus();
    }

    fn send_terminal_comment(&self, id: &str, comment: &TerminalComment, terminal: &vte::Terminal) {
        let text = comment.comment();
        if text.trim().is_empty() {
            return;
        }
        let message =
            code_comments_ui::terminal_comment_message(&quoted(&comment.selection.borrow()), &text);
        if self.send_session_input(id, &message, true).is_none() {
            comment.status.set_text("This session no longer runs");
            return;
        }
        comment.close();
        terminal.grab_focus();
    }
}

/// The selection, cut at a character boundary when it is too long to send whole.
fn quoted(selection: &str) -> String {
    if selection.len() <= MAX_QUOTE_BYTES {
        return selection.to_owned();
    }
    let end = selection.floor_char_boundary(MAX_QUOTE_BYTES);
    format!("{}\n[…]", &selection[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_long_selections_between_characters() {
        let selection = "é".repeat(MAX_QUOTE_BYTES);
        let quote = quoted(&selection);
        assert!(quote.ends_with("\n[…]"));
        assert!(quote.len() <= MAX_QUOTE_BYTES + "\n[…]".len());
        assert_eq!(quoted("short"), "short");
    }
}
