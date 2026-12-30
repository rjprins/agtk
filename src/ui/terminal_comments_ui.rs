//! A comment box under text selected with the mouse in an agent's terminal, or
//! in the reader view of a Claude session. It sends the selection with the
//! comment to that same session. Copying the selection stays as it is.
//!
//! The same box shares the clipboard with the session: on send, agtk writes the
//! clipboard to a file in the project's `rut-notes` folder and gives the
//! session its path with the comment. agtk names the file by the time, so the
//! message also asks the agent for a name that says what the file holds.

use super::turn_end_ui::PromptSender;
use super::*;

const BOX_WIDTH: i32 = 420;
/// Space between the box and the terminal's edges.
const EDGE: i32 = 8;
const MAX_FIELD_HEIGHT: i32 = 160;
/// Longer selections are cut, so a stray select-all stays a sensible message.
const MAX_QUOTE_BYTES: usize = 30 * 1024;
const HINT: &str = "Enter sends, Shift+Enter adds a line, Esc closes";
/// What the message calls the places you can select in.
const TERMINAL: &str = "your terminal";
const CONVERSATION: &str = "our conversation";
/// The folder, in the project's main checkout, that shared clipboards go to.
const NOTES_DIR: &str = "rut-notes";
/// Follows the path of a shared clipboard. The date stays, to show how old the
/// file is.
const RENAME_REQUEST: &str = "First rename this file, in the same folder: replace \"paste\" and \
    the time with a few words that say what it holds. Keep the date and the extension, and do \
    not overwrite another file.";
/// How long after the mouse lets go an agent may still copy its own selection.
const AGENT_COPY_WAIT: Duration = Duration::from_millis(1500);

/// What the clipboard held when the box opened to share it.
enum Clip {
    Text(String),
    Png(glib::Bytes),
}

/// A clipboard waiting to be written to `folder` when the comment is sent, as
/// `stem` with the extension in the box.
struct Paste {
    clip: Clip,
    folder: PathBuf,
    stem: String,
}

/// The box over one session's page.
#[derive(Clone)]
pub(super) struct TerminalComment {
    root: gtk::Box,
    /// Says what the clipboard holds and where it goes; hidden for a selection.
    header: gtk::Box,
    title: gtk::Label,
    /// The file's name up to its extension.
    name: gtk::Label,
    /// The file's extension, as detected or typed over.
    extension: gtk::Entry,
    view: gtk::TextView,
    status: gtk::Label,
    send: gtk::Button,
    /// The selection the comment is about, taken when the mouse let go.
    selection: Rc<RefCell<String>>,
    /// Where the selection was made, as the message names it.
    source: Rc<Cell<&'static str>>,
    /// Set while the box shares the clipboard instead of a selection.
    paste: Rc<RefCell<Option<Paste>>>,
    /// The text selected since the mouse went down. VTE drops its own selection
    /// once the copy below takes the primary selection, before the mouse lets go.
    picked: Rc<RefCell<Option<String>>>,
    /// Where the mouse let go, in the page's coordinates.
    anchor: Rc<Cell<(f64, f64)>>,
    /// While set, a change of the clipboard is an agent copying the text the
    /// mouse just selected in its own fullscreen TUI, which VTE never sees.
    copy_watch: Rc<RefCell<Option<glib::SignalHandlerId>>>,
    /// Counts watches, so an old watch's timeout leaves a newer watch alone.
    copy_watches: Rc<Cell<u64>>,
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
        emacs_keys::install(&view);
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
        let title = gtk::Label::new(None);
        title.set_xalign(0.0);
        let name = gtk::Label::new(None);
        name.set_xalign(0.0);
        name.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        name.add_css_class("dim-label");
        let extension = gtk::Entry::builder()
            .width_chars(6)
            .max_width_chars(8)
            .tooltip_text("The file's extension")
            .build();
        extension.update_property(&[gtk::accessible::Property::Label("File extension")]);
        let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        name_row.append(&name);
        name_row.append(&extension);
        let header = gtk::Box::new(gtk::Orientation::Vertical, 4);
        header.append(&title);
        header.append(&name_row);
        header.set_visible(false);
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("terminal-comment");
        root.append(&header);
        root.append(&field);
        root.append(&footer);
        root.set_visible(false);
        let hint = status.clone();
        view.buffer().connect_changed(move |_| hint.set_text(HINT));
        Self {
            root,
            header,
            title,
            name,
            extension,
            view,
            status,
            send,
            selection: Rc::default(),
            source: Rc::new(Cell::new(TERMINAL)),
            paste: Rc::default(),
            picked: Rc::default(),
            anchor: Rc::default(),
            copy_watch: Rc::default(),
            copy_watches: Rc::default(),
        }
    }

    /// Stops waiting for an agent's copy.
    fn stop_copy_watch(&self) {
        if let Some(handler) = self.copy_watch.take() {
            self.root.clipboard().disconnect(handler);
        }
    }

    /// Shows the box for `selection` made in `source`, under where the mouse let go.
    fn open(&self, selection: String, source: &'static str, position: (f64, f64)) {
        *self.selection.borrow_mut() = selection;
        self.source.set(source);
        self.paste.replace(None);
        self.header.set_visible(false);
        self.send
            .set_tooltip_text(Some("Send the selection with the comment to this session"));
        self.show_at(position);
    }

    /// Shows the box near the bottom of the page, to share `paste`.
    fn open_paste(&self, paste: Paste) {
        self.title.set_text(&paste_size(&paste.clip));
        self.name.set_text(&format!("{NOTES_DIR}/{}.", paste.stem));
        match &paste.clip {
            Clip::Text(text) => {
                self.extension.set_text(text_extension(text));
                self.extension.set_visible(true);
            }
            Clip::Png(_) => {
                self.name
                    .set_text(&format!("{NOTES_DIR}/{}.png", paste.stem));
                self.extension.set_visible(false);
            }
        }
        self.header.set_visible(true);
        self.send.set_tooltip_text(Some(
            "Save the clipboard to this file and send its path with the comment",
        ));
        self.selection.borrow_mut().clear();
        self.paste.replace(Some(paste));
        let (width, height) = self
            .root
            .parent()
            .map_or((0, 0), |overlay| (overlay.width(), overlay.height()));
        self.show_at((f64::from(width) / 2.0, f64::from(height)));
    }

    fn show_at(&self, position: (f64, f64)) {
        self.anchor.set(position);
        self.status.set_text(HINT);
        self.root.set_visible(true);
        self.root.queue_resize();
        self.view.grab_focus();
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
        self.paste.replace(None);
        self.root.set_visible(false);
    }

    /// Hides the box unless a comment was typed in it.
    fn close_if_empty(&self) {
        if self.comment().trim().is_empty() {
            self.close();
        }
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
    /// `content`, which holds the session's terminal and any reader, with a
    /// comment box that opens on text selected in an agent session, and the box
    /// itself.
    pub(super) fn page_with_comments(
        &self,
        content: &gtk::Widget,
        terminal: &vte::Terminal,
        reader: Option<&reader_ui::Reader>,
        id: &str,
    ) -> (gtk::Widget, TerminalComment) {
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(content));
        let comment = TerminalComment::new();
        let page_comment = comment.clone();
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
                    reader_ui::focus_session_input(&key_terminal);
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        });
        // On the box, so Enter and Escape also work in the extension field.
        comment.root.add_controller(keys);
        let workspace = self.clone();
        let send_id = id.to_owned();
        let send_comment = comment.clone();
        let send_terminal = terminal.clone();
        comment.send.connect_clicked(move |_| {
            workspace.send_terminal_comment(&send_id, &send_comment, &send_terminal);
        });

        if let Some(reader) = reader {
            self.connect_reader_comments(reader, &overlay, &comment, id);
        }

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
                comment.stop_copy_watch();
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
        (overlay.upcast(), page_comment)
    }

    /// Copies text selected with the mouse in the reader and opens the box under
    /// it, as in the terminal.
    fn connect_reader_comments(
        &self,
        reader: &reader_ui::Reader,
        overlay: &gtk::Overlay,
        comment: &TerminalComment,
        id: &str,
    ) {
        let events = gtk::EventControllerLegacy::new();
        events.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        let id = id.to_owned();
        let comment = comment.clone();
        let overlay = overlay.downgrade();
        // The label the mouse last went down on: a selection stays within one label.
        let pressed = glib::WeakRef::<gtk::Label>::new();
        let pressed_at = Cell::new(0_u32);
        events.connect_event(move |controller, event| {
            let primary = event
                .downcast_ref::<gtk::gdk::ButtonEvent>()
                .is_some_and(|button| button.button() == gtk::gdk::BUTTON_PRIMARY);
            if primary && event.event_type() == gtk::gdk::EventType::ButtonPress {
                comment.stop_copy_watch();
                let label = controller.widget().and_then(|root| {
                    let (x, y) = sessions::widget_position(&root, event)?;
                    root.pick(x, y, gtk::PickFlags::DEFAULT)?
                        .ancestor(gtk::Label::static_type())
                        .and_downcast::<gtk::Label>()
                });
                // Dragging from selected text would move that text instead of
                // selecting anew. Shift+click extends the selection, and a double
                // or triple click builds on the click before it, so keep those.
                let since = event.time().wrapping_sub(pressed_at.replace(event.time()));
                if let Some(label) = &label
                    && label.selection_bounds().is_some()
                    && since > double_click_time(label)
                    && !event
                        .modifier_state()
                        .contains(gtk::gdk::ModifierType::SHIFT_MASK)
                {
                    label.select_region(0, 0);
                }
                pressed.set(label.as_ref());
            }
            if !primary || event.event_type() != gtk::gdk::EventType::ButtonRelease {
                return glib::Propagation::Proceed;
            }
            let Some(position) = overlay
                .upgrade()
                .and_then(|overlay| sessions::widget_position(&overlay, event))
            else {
                return glib::Propagation::Proceed;
            };
            let label = pressed.upgrade();
            let workspace = workspace.clone();
            let id = id.clone();
            let comment = comment.clone();
            // The label handles this release after us.
            glib::idle_add_local_once(move || {
                let selection = label.as_ref().and_then(selected_text);
                if let Some(selection) = &selection {
                    // The box takes the focus, so Ctrl+C would no longer reach the label.
                    comment.root.clipboard().set_text(selection);
                }
                if !workspace.is_commentable(&id) {
                    return;
                }
                match selection {
                    Some(selection) => comment.open(selection, CONVERSATION, position),
                    None => comment.close_if_empty(),
                }
            });
            glib::Propagation::Proceed
        });
        reader.view().add_controller(events);
    }

    /// Whether the session is an agent that can still take a comment.
    fn is_commentable(&self, id: &str) -> bool {
        self.sessions.borrow().get(id).is_some_and(|session| {
            status_ui::is_agent(session.record.kind) && session.record.state != SessionState::Exited
        })
    }

    /// Shows the status bar's clipboard button for a selected agent session.
    pub(super) fn sync_share_clipboard_button(&self) {
        let is_agent = self.selected_session_id().is_some_and(|id| {
            self.sessions
                .borrow()
                .get(&id)
                .is_some_and(|session| status_ui::is_agent(session.record.kind))
        });
        self.status_bar.share_clipboard_button.set_visible(is_agent);
    }

    /// Opens the box over an agent session's page to share what the
    /// clipboard holds with it, as a file in the project's `rut-notes` folder.
    pub(super) fn share_clipboard(&self, id: &str) {
        let target = self.sessions.borrow().get(id).and_then(|session| {
            let shareable = status_ui::is_agent(session.record.kind)
                && session.record.state != SessionState::Exited;
            shareable.then(|| (session.comment_box.clone(), notes_dir(&session.record)))
        });
        let Some((comment, folder)) = target else {
            self.show_error("Only a running agent session can get the clipboard");
            return;
        };
        let Some(folder) = folder else {
            self.show_error("This session has no project folder for the clipboard");
            return;
        };
        let clipboard = self.window.clipboard();
        let has_image = clipboard
            .formats()
            .mime_types()
            .iter()
            .any(|mime_type| mime_type.starts_with("image/"));
        let workspace = self.clone();
        if has_image {
            clipboard.read_texture_async(None::<&gio::Cancellable>, move |texture| {
                match texture.ok().flatten() {
                    Some(texture) => {
                        let clip = Clip::Png(texture.save_to_png_bytes());
                        workspace.open_paste(&comment, &folder, clip);
                    }
                    None => workspace.show_error("The clipboard image could not be read"),
                }
            });
        } else {
            clipboard.read_text_async(None::<&gio::Cancellable>, move |text| {
                match text.ok().flatten().filter(|text| !text.trim().is_empty()) {
                    Some(text) => workspace.open_paste(&comment, &folder, Clip::Text(text.into())),
                    None => workspace.show_error("The clipboard holds no text or image"),
                }
            });
        }
    }

    fn open_paste(&self, comment: &TerminalComment, folder: &Path, clip: Clip) {
        let stamp = glib::DateTime::now_local()
            .and_then(|now| now.format("%Y-%m-%d-%H%M%S"))
            .map_or_else(|_| "now".to_owned(), String::from);
        comment.open_paste(Paste {
            clip,
            folder: folder.to_owned(),
            stem: format!("paste-{stamp}"),
        });
    }

    /// Opens the box under text just selected in a running agent session.
    /// Without a selection in VTE it closes an empty box, and waits briefly for
    /// the agent to copy a selection of its own: a fullscreen TUI that reports
    /// the mouse selects and copies by itself.
    fn offer_terminal_comment(&self, id: &str, comment: &TerminalComment, position: (f64, f64)) {
        let selection = comment.picked.take();
        if !self.is_commentable(id) {
            return;
        }
        if let Some(selection) = selection {
            comment.open(selection, TERMINAL, position);
            return;
        }
        comment.close_if_empty();
        comment.stop_copy_watch();
        let clipboard = comment.root.clipboard();
        let copied = comment.clone();
        let handler = clipboard.connect_changed(move |clipboard| {
            // wl-copy takes the keyboard for a moment, which first empties the clipboard.
            if !clipboard.formats().contains_type(glib::Type::STRING) {
                return;
            }
            copied.stop_copy_watch();
            let comment = copied.clone();
            clipboard.read_text_async(None::<&gio::Cancellable>, move |text| {
                let text = text.ok().flatten();
                if let Some(selection) = text.as_deref().and_then(copyable_text) {
                    comment.open(selection, TERMINAL, position);
                }
            });
        });
        comment.copy_watch.replace(Some(handler));
        let watch = comment.copy_watches.get() + 1;
        comment.copy_watches.set(watch);
        let expired = comment.clone();
        glib::timeout_add_local_once(AGENT_COPY_WAIT, move || {
            if expired.copy_watches.get() == watch {
                expired.stop_copy_watch();
            }
        });
    }

    fn send_terminal_comment(&self, id: &str, comment: &TerminalComment, terminal: &vte::Terminal) {
        let text = comment.comment();
        let message = if let Some(paste) = comment.paste.borrow().as_ref() {
            let extension = match &paste.clip {
                Clip::Text(_) => clean_extension(&comment.extension.text()),
                Clip::Png(_) => "png".to_owned(),
            };
            let path = free_path(&paste.folder, &paste.stem, &extension);
            if let Err(error) = write_paste(&paste.clip, &path) {
                comment
                    .status
                    .set_text(&format!("Could not save the clipboard: {error}"));
                return;
            }
            paste_message(&path, &text)
        } else {
            if text.trim().is_empty() {
                return;
            }
            code_comments_ui::session_comment_message(
                comment.source.get(),
                &quoted(&comment.selection.borrow()),
                &text,
            )
        };
        if self
            .send_session_input(id, &message, true, PromptSender::User)
            .is_none()
        {
            comment.status.set_text("This session no longer runs");
            return;
        }
        comment.close();
        reader_ui::focus_session_input(terminal);
    }
}

/// The `rut-notes` folder in the main checkout of the session's project.
fn notes_dir(record: &SessionRecord) -> Option<PathBuf> {
    let checkout = record
        .worktree_path
        .as_ref()
        .or(record.cwd.as_ref())
        .or(record.project_root.as_ref())?;
    let main = crate::git::primary_worktree(checkout)
        .or_else(|| record.project_root.clone())
        .unwrap_or_else(|| checkout.clone());
    Some(main.join(NOTES_DIR))
}

/// `folder/stem.extension`, or with a number added when that file exists.
fn free_path(folder: &Path, stem: &str, extension: &str) -> PathBuf {
    (1..)
        .map(|number| {
            let name = if number == 1 {
                format!("{stem}.{extension}")
            } else {
                format!("{stem}-{number}.{extension}")
            };
            folder.join(name)
        })
        .find(|path| !path.exists())
        .expect("some numbered name is free")
}

/// An extension that tells the agent, and editors, what the text is.
fn text_extension(text: &str) -> &'static str {
    let start = text.trim_start();
    if (start.starts_with('{') || start.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(text).is_ok()
    {
        "json"
    } else if start.starts_with("diff --git ")
        || (start.starts_with("--- ") && text.contains("\n+++ "))
    {
        "diff"
    } else if is_delimited(text, '\t') {
        "tsv"
    } else if is_delimited(text, ',') {
        "csv"
    } else {
        "txt"
    }
}

/// True when every record has the same number of `delimiter`-separated
/// fields, at least two, and there is more than a line or two of prose would
/// give. Quoted fields may hold the delimiter, quotes and line breaks.
fn is_delimited(text: &str, delimiter: char) -> bool {
    let mut counts = Vec::new();
    let mut fields = 1;
    let mut quoted = false;
    let mut blank = true;
    for character in text.chars() {
        match character {
            '"' => quoted = !quoted,
            '\n' if !quoted => {
                if !blank {
                    counts.push(fields);
                }
                fields = 1;
                blank = true;
                continue;
            }
            character if character == delimiter && !quoted => fields += 1,
            _ => {}
        }
        if !character.is_whitespace() || character == delimiter {
            blank = false;
        }
    }
    if !blank {
        counts.push(fields);
    }
    let Some(&first) = counts.first() else {
        return false;
    };
    !quoted
        && first >= 2
        && counts.iter().all(|&count| count == first)
        && (counts.len() >= 3 || (counts.len() == 2 && first >= 3))
}

/// What was typed as an extension, without dots or characters that do not
/// belong in a file name; `txt` when nothing is left.
fn clean_extension(typed: &str) -> String {
    let extension: String = typed
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|character| {
            character.is_alphanumeric() || matches!(character, '-' | '_' | '+' | '.')
        })
        .collect();
    let extension = extension.trim_matches('.');
    if extension.is_empty() {
        "txt".to_owned()
    } else {
        extension.to_owned()
    }
}

fn write_paste(clip: &Clip, path: &Path) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    match clip {
        Clip::Text(text) => std::fs::write(path, text),
        Clip::Png(bytes) => std::fs::write(path, bytes),
    }
}

/// The box's line about how much the clipboard holds.
fn paste_size(clip: &Clip) -> String {
    match clip {
        Clip::Text(text) => match text.lines().count() {
            1 => "Clipboard: 1 line".to_owned(),
            lines => format!("Clipboard: {lines} lines"),
        },
        Clip::Png(_) => "Clipboard: an image".to_owned(),
    }
}

/// What the agent gets: the comment, then where the clipboard is and the
/// request to name it.
fn paste_message(path: &Path, comment: &str) -> String {
    let comment = comment.trim();
    let file = format!("Clipboard contents: {}\n{RENAME_REQUEST}", path.display());
    if comment.is_empty() {
        file
    } else {
        format!("{comment}\n\n{file}")
    }
}

/// How many milliseconds after a click another one still counts with it.
fn double_click_time(widget: &impl IsA<gtk::Widget>) -> u32 {
    u32::try_from(widget.settings().gtk_double_click_time()).unwrap_or(400)
}

/// The text selected in `label`, without its markup.
fn selected_text(label: &gtk::Label) -> Option<String> {
    let (start, end) = label.selection_bounds()?;
    let start = usize::try_from(start).ok()?;
    let length = usize::try_from(end).ok()?.checked_sub(start)?;
    let text: String = label.text().chars().skip(start).take(length).collect();
    copyable_text(&text)
}

/// Text an agent copied, without trailing blanks, or nothing when it is blank.
fn copyable_text(text: &str) -> Option<String> {
    let text = text.trim_end();
    (!text.trim().is_empty()).then(|| text.to_owned())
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

    #[test]
    fn names_text_by_what_it_holds() {
        assert_eq!(text_extension("  {\"a\": [1, 2]}\n"), "json");
        assert_eq!(text_extension("[1, 2"), "txt");
        assert_eq!(text_extension("diff --git a/x b/x\n"), "diff");
        assert_eq!(text_extension("--- a/x\n+++ b/x\n@@ -1 +1 @@\n"), "diff");
        assert_eq!(text_extension("--- just a rule"), "txt");
        assert_eq!(text_extension("plain words"), "txt");
        assert_eq!(text_extension("id,name\n1,Ann\n2,\"Bo, Jr\"\n"), "csv");
        assert_eq!(text_extension("id,name,city\r\n1,Ann,Delft\r\n"), "csv");
        assert_eq!(text_extension("a\tb\n1\t2\n3\t4\n"), "tsv");
        assert_eq!(text_extension("id,note\n1,\"two\nlines\"\n2,x\n"), "csv");
        // Prose with a comma or two is not a table.
        assert_eq!(text_extension("Hi, there\nBye, now\n"), "txt");
        assert_eq!(text_extension("one, two\nthree\nfour, five\n"), "txt");
    }

    #[test]
    fn keeps_a_typed_extension_to_file_name_characters() {
        assert_eq!(clean_extension(" .CSV "), "CSV");
        assert_eq!(clean_extension("tar.gz"), "tar.gz");
        assert_eq!(clean_extension("../x/y"), "xy");
        assert_eq!(clean_extension(" . "), "txt");
    }

    #[test]
    fn numbers_a_name_already_taken() {
        let folder = std::env::temp_dir().join(format!("agtk-paste-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let first = free_path(&folder, "paste-x", "txt");
        assert_eq!(first, folder.join("paste-x.txt"));
        std::fs::write(&first, "taken").unwrap();
        assert_eq!(
            free_path(&folder, "paste-x", "txt"),
            folder.join("paste-x-2.txt")
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn puts_the_comment_before_the_path() {
        let path = Path::new("/p/rut-notes/paste-x.txt");
        assert_eq!(
            paste_message(path, "  "),
            format!("Clipboard contents: /p/rut-notes/paste-x.txt\n{RENAME_REQUEST}")
        );
        assert_eq!(
            paste_message(path, "Why does this fail?\n"),
            format!(
                "Why does this fail?\n\nClipboard contents: /p/rut-notes/paste-x.txt\n{RENAME_REQUEST}"
            )
        );
    }
}
