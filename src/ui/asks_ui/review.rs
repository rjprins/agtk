//! The comments of a review in the panel of its ask: one at a time to approve,
//! change or reject, and then a page to post the approved ones. See
//! docs/decisions/0016-review-comments.md.

use super::*;
use crate::azure::AzureClient;
use crate::review_comments::{self, Code, Comment, Decision, Posting, Refusal, Review};

const EDIT_HEIGHT: i32 = 130;
const MAX_EDIT_HEIGHT: i32 = 220;
/// How often an agent has to write its file again before the user hears of it.
const MAX_REFUSALS: u8 = 2;
/// How long agtk waits for a moment to tell an agent that its file is not right.
const REFUSAL_WAIT: Duration = Duration::from_secs(5 * 60);
const REFUSAL_POLL: Duration = Duration::from_secs(2);
const COMMENT_HINT: &str = "Or say something about this comment to the agent: Enter sends";
const REVIEW_HINT: &str = "Or say something about the review to the agent: Enter sends";

#[derive(Debug, Clone, PartialEq, Eq)]
enum Page {
    /// By its ID, as the agent can add comments and take them away.
    Comment(String),
    Post,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Note {
    text: String,
    /// The user can post after having read this.
    can_post_anyway: bool,
}

/// Where the user is in the reviews of this window.
#[derive(Default)]
pub(super) struct ReviewPages {
    /// By ask.
    pages: RefCell<HashMap<String, Page>>,
    /// By ask and comment, the text the user is changing.
    edits: RefCell<HashMap<AskKey, String>>,
    /// By ask, what came of the last try to post.
    notes: RefCell<HashMap<String, Note>>,
    posting: RefCell<HashSet<String>>,
    /// The box with the text the user is changing, when it shows.
    edit_box: RefCell<Option<gtk::TextView>>,
}

/// What the panel shows of a review besides its ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReviewFace {
    /// The comment that shows. None for the page to post them.
    pub(super) index: Option<usize>,
    is_editing: bool,
    note: Option<Note>,
    is_posting: bool,
}

impl ReviewPages {
    pub(super) fn face(&self, ask: &Ask) -> Option<ReviewFace> {
        let review = ask.review.as_ref()?;
        let comments = &review.comments;
        let has_post = review.approved() > 0;
        let chosen = match self.pages.borrow().get(&ask.id) {
            Some(Page::Post) => has_post.then_some(None),
            Some(Page::Comment(id)) => comments.iter().position(|own| own.id == *id).map(Some),
            None => None,
        };
        let index = chosen.unwrap_or_else(|| {
            let first = comments.iter().position(is_open);
            first.or_else(|| (!has_post && !comments.is_empty()).then_some(0))
        });
        let is_editing = index.is_some_and(|index| {
            let key = (ask.id.clone(), review.comments[index].id.clone());
            self.edits.borrow().contains_key(&key)
        });
        Some(ReviewFace {
            index,
            is_editing,
            note: self.notes.borrow().get(&ask.id).cloned(),
            is_posting: self.posting.borrow().contains(&ask.id),
        })
    }

    /// Goes to the comment at `index`, or to the page to post them.
    fn go_to(&self, ask_id: &str, review: &Review, index: Option<usize>) {
        let comment = index.and_then(|index| review.comments.get(index));
        let page = comment.map_or(Page::Post, |comment| Page::Comment(comment.id.clone()));
        self.pages.borrow_mut().insert(ask_id.to_owned(), page);
    }

    fn edited_text(&self) -> Option<String> {
        let buffer = self.edit_box.borrow().as_ref()?.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        Some(text.trim().to_owned())
    }
}

fn is_open(comment: &Comment) -> bool {
    comment.decision == Decision::Open
}

/// The pull request whose review this is, and the checkout it is in.
fn review_of(record: &SessionRecord) -> Option<(u64, PathBuf)> {
    let checkout = checkout_of(record)?;
    let folder = checkout.file_name().and_then(|name| name.to_str());
    let id = azure_ui::review_pr_id(&record.name)
        .or_else(|| folder?.strip_prefix("pr-")?.parse().ok())?;
    status_ui::is_agent(record.kind).then_some((id, checkout))
}

fn checkout_of(record: &SessionRecord) -> Option<PathBuf> {
    record.worktree_path.clone().or(record.cwd.clone())
}

/// A quiet line of text.
fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .build();
    label.add_css_class("caption");
    label.add_css_class("dim-label");
    label
}

/// What the user decided about a comment, as far as it shows.
fn standing(comment: &Comment) -> Option<&'static str> {
    match comment.decision {
        Decision::Open => None,
        Decision::Approved => Some("Approved"),
        Decision::Rejected => Some("Rejected"),
        Decision::Posted(_) => Some("Posted"),
    }
}

fn code_widget(code: &Code, line: Option<u32>) -> gtk::Widget {
    let own = line.and_then(|line| usize::try_from(line).ok());
    let width = (code.first_line + code.lines.len()).to_string().len();
    let text = code
        .lines
        .iter()
        .enumerate()
        .map(|(index, text)| {
            let number = code.first_line + index;
            let text = glib::markup_escape_text(&text.replace('\t', "    "));
            if own == Some(number) {
                format!("<b>{number:>width$} ▸ {text}</b>")
            } else {
                format!("<span alpha=\"65%\">{number:>width$}   {text}</span>")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let label = gtk::Label::builder()
        .label(text)
        .use_markup(true)
        .xalign(0.0)
        .build();
    label.add_css_class("reader-code");
    gtk::ScrolledWindow::builder()
        .vscrollbar_policy(gtk::PolicyType::Never)
        .child(&label)
        .build()
        .upcast()
}

impl Workspace {
    /// An agent ended its turn. When it reviews a pull request, the comments it
    /// wrote become an ask. Only then agtk looks for a question in its message:
    /// that is mostly whether to post those comments.
    pub(in crate::ui) fn look_for_review(&self, id: &str) {
        let target = self.record_of(id).and_then(|record| {
            let (pull_request, checkout) = review_of(&record)?;
            let asks = record.asks.iter().rev();
            let known = asks
                .filter(|ask| ask::is_review_of(ask, pull_request))
                .find_map(|ask| Some(ask.review.as_ref()?.source.clone()));
            Some((pull_request, checkout, record.created_at, known))
        });
        let Some((pull_request, checkout, since, known)) = target else {
            self.look_for_question(id, 1);
            return;
        };
        let id = id.to_owned();
        self.run_slow(
            move || {
                let known = known.as_deref();
                Ok(review_comments::read(&checkout, pull_request, since, known))
            },
            move |workspace, result| {
                match result {
                    Ok(Ok(Some(review))) => workspace.keep_review(&id, review),
                    Ok(Err(refusal)) => workspace.refuse_review(&id, pull_request, refusal),
                    Ok(Ok(None)) | Err(_) => {}
                }
                workspace.look_for_question(&id, 1);
            },
        );
    }

    fn keep_review(&self, id: &str, review: Review) {
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        if ask::put_review(&mut record.asks, review, now_millis()).is_some() {
            record.done_at = None;
            record.read_at = None;
        }
        self.save_turn(record);
        self.refresh_asks_of(id);
    }

    /// Tells the agent what is wrong with its file, once it rests. When it does
    /// not get it right, the user hears of it.
    fn refuse_review(&self, id: &str, pull_request: u64, refusal: Refusal) {
        let file = review_comments::FILE;
        let count = self
            .sessions
            .borrow()
            .get(id)
            .and_then(|session| session.prompt_watch.note_refusal(&refusal.source));
        let reason = refusal.reason;
        match count {
            None => return,
            Some(count) if count > MAX_REFUSALS => {
                self.show_error(&format!(
                    "agtk cannot show the review comments on PR #{pull_request}: in {file}, {reason}"
                ));
                return;
            }
            Some(_) => {}
        }
        let prompt = format!(
            "agtk cannot show your review comments to the user. In {file}, {reason}. Correct the \
             file. There is no need to repeat your review."
        );
        let workspace = self.clone();
        let id = id.to_owned();
        glib::spawn_future_local(async move {
            let asked_at = Instant::now();
            while asked_at.elapsed() < REFUSAL_WAIT {
                glib::timeout_future(REFUSAL_POLL).await;
                let takes_it = {
                    let sessions = workspace.sessions.borrow();
                    let Some(session) = sessions.get(&id) else {
                        return;
                    };
                    // The end of this turn reads the file again.
                    if session.record.state == SessionState::Busy {
                        return;
                    }
                    pr_news_ui::takes_news(session)
                };
                if takes_it {
                    workspace.send_agent_prompt(&id, &prompt);
                    return;
                }
            }
        });
    }

    /// The parts of the panel above its buttons.
    pub(super) fn review_widgets(&self, face: &Face, view: &ReviewFace) -> Vec<gtk::Widget> {
        self.asks.panel.review.edit_box.take();
        let Some(review) = &face.ask.review else {
            return Vec::new();
        };
        let mut parts = vec![self.review_pager(face, review, view)];
        match view.index.and_then(|index| review.comments.get(index)) {
            Some(comment) => parts.extend(self.comment_widgets(face, comment, view.is_editing)),
            None => parts.extend(self.post_widgets(face, review, view)),
        }
        parts
    }

    /// Which comment shows, with buttons to the others.
    fn review_pager(&self, face: &Face, review: &Review, view: &ReviewFace) -> gtk::Widget {
        let count = review.comments.len();
        let has_post = review.approved() > 0;
        let turn = |icon: &str, tooltip: &str, name: &str, target: Option<Option<usize>>| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .focus_on_click(false)
                .sensitive(target.is_some())
                .build();
            button.add_css_class("flat");
            button.set_widget_name(name);
            let workspace = self.clone();
            let ask = face.ask.clone();
            button.connect_clicked(move |_| {
                if let (Some(index), Some(review)) = (target, &ask.review) {
                    let pages = &workspace.asks.panel.review;
                    pages.go_to(&ask.id, review, index);
                    workspace.refresh_ask_panel();
                }
            });
            button
        };
        let (before, after) = match view.index {
            Some(index) => (
                index.checked_sub(1).map(Some),
                if index + 1 < count {
                    Some(Some(index + 1))
                } else {
                    has_post.then_some(None)
                },
            ),
            None => (count.checked_sub(1).map(Some), None),
        };
        let text = match view.index {
            Some(index) => format!("Comment {} of {count}", index + 1),
            None => "Post the comments".to_owned(),
        };
        let page = gtk::Label::new(Some(&text));
        page.add_css_class("caption-heading");
        page.add_css_class("numeric");
        let row = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(4)
            .build();
        let pager = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        pager.set_margin_start(-8);
        pager.append(&turn(
            "go-previous-symbolic",
            "The comment before this one",
            "review-earlier",
            before,
        ));
        pager.append(&page);
        pager.append(&turn(
            "go-next-symbolic",
            "The next comment",
            "review-later",
            after,
        ));
        row.append(&pager);
        if let Some(comment) = view.index.and_then(|index| review.comments.get(index)) {
            let kind = gtk::Label::new(Some(comment.kind.label()));
            kind.add_css_class("caption-heading");
            kind.add_css_class("review-kind");
            if comment.kind == review_comments::Kind::Blocking {
                kind.add_css_class("blocking");
            }
            kind.set_valign(gtk::Align::Center);
            row.append(&kind);
            row.append(&self.place_widget(&face.session, comment));
            if let Some(standing) = standing(comment) {
                let label = gtk::Label::new(Some(standing));
                label.add_css_class("caption-heading");
                label.add_css_class("ask-part");
                row.append(&label);
            }
        }
        row.upcast()
    }

    /// Where the comment goes, which opens that line.
    fn place_widget(&self, session: &str, comment: &Comment) -> gtk::Widget {
        let place = comment.place();
        let Some(file) = comment.file.clone() else {
            return caption(&place).upcast();
        };
        let label = gtk::Label::builder()
            .label(&place)
            .ellipsize(gtk::pango::EllipsizeMode::Start)
            .build();
        let button = gtk::Button::builder()
            .child(&label)
            .tooltip_text(format!("Open {place}"))
            .focus_on_click(false)
            .build();
        button.add_css_class("flat");
        button.add_css_class("ask-link");
        button.set_widget_name("review-place");
        let workspace = self.clone();
        let (session, line) = (session.to_owned(), comment.line);
        button.connect_clicked(move |_| {
            let record = workspace.record_of(&session);
            let Some(checkout) = record.as_ref().and_then(checkout_of) else {
                return;
            };
            let path = checkout.join(&file);
            if path.is_file() {
                workspace.open_file_from_session(Some(session.clone()), path, line, None);
            } else {
                workspace.show_error(&format!("{file} is not in the checkout"));
            }
        });
        button.upcast()
    }

    fn comment_widgets(&self, face: &Face, comment: &Comment, edits: bool) -> Vec<gtk::Widget> {
        let text = |markdown: &str| {
            let workspace = self.clone();
            reader_ui::message_widget(markdown, move |href| workspace.open_pr_link(href))
        };
        let mut parts = Vec::new();
        if edits {
            parts.push(self.edit_widget(&face.ask.id, comment));
        } else {
            let content = text(comment.text());
            content.add_css_class("review-comment");
            parts.push(content);
        }
        if comment.edited.is_some() && !edits {
            parts.push(caption("You changed the agent's text.").upcast());
        }
        if let Some(remark) = &comment.remark {
            let remark = format!("You wrote to the agent about this: {remark}");
            parts.push(caption(&remark).upcast());
        }
        if let Some(reason) = &comment.reason {
            parts.push(section("Why, only for you", &text(reason)).upcast());
        }
        if let Some(code) = &comment.code {
            parts.push(section("The code", &code_widget(code, comment.line)).upcast());
        }
        parts
    }

    /// The box in which the user changes the text of a comment.
    fn edit_widget(&self, ask_id: &str, comment: &Comment) -> gtk::Widget {
        let pages = &self.asks.panel.review;
        let key = (ask_id.to_owned(), comment.id.clone());
        let edit = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(7)
            .bottom_margin(7)
            .left_margin(10)
            .right_margin(10)
            .build();
        edit.add_css_class("reader-composer");
        edit.update_property(&[gtk::accessible::Property::Label("Comment")]);
        emacs_keys::install(&edit);
        let draft = pages.edits.borrow().get(&key).cloned();
        let buffer = edit.buffer();
        buffer.set_text(&draft.unwrap_or_default());
        buffer.place_cursor(&buffer.start_iter());
        let drafts = pages.clone();
        let draft_key = key.clone();
        buffer.connect_changed(move |buffer| {
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
            let mut edits = drafts.edits.borrow_mut();
            // Not once it was saved or given up.
            if let Some(draft) = edits.get_mut(&draft_key) {
                *draft = text.into();
            }
        });
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let workspace = self.clone();
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let has_control = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
            match key {
                gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter if has_control => {
                    workspace.save_edited_comment();
                }
                gtk::gdk::Key::Escape => workspace.stop_editing_comment(),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        edit.add_controller(keys);
        pages.edit_box.replace(Some(edit.clone()));
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .min_content_height(EDIT_HEIGHT)
            .max_content_height(MAX_EDIT_HEIGHT)
            .child(&edit)
            .build();
        scrolled.add_css_class("reader-composer-frame");
        scrolled.upcast()
    }

    /// What goes out, before the user says so.
    fn post_widgets(&self, face: &Face, review: &Review, view: &ReviewFace) -> Vec<gtk::Widget> {
        let mut parts = Vec::<gtk::Widget>::new();
        if let Some(note) = &view.note {
            let label = caption(&note.text);
            label.remove_css_class("dim-label");
            label.add_css_class("error");
            parts.push(label.upcast());
        }
        let id = review.pull_request;
        let intro = format!("These go on PR #{id}, under your name:");
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let approved = review.comments.iter().enumerate();
        for (index, comment) in approved.filter(|(_, own)| own.decision == Decision::Approved) {
            let label = gtk::Label::builder()
                .label(format!(
                    "{} · {}\n{}",
                    comment.kind.label(),
                    comment.place(),
                    comment.summary()
                ))
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .build();
            let button = gtk::Button::builder()
                .child(&label)
                .tooltip_text("Go back to this comment")
                .focus_on_click(false)
                .build();
            button.add_css_class("flat");
            button.add_css_class("review-approved");
            let workspace = self.clone();
            let ask = face.ask.clone();
            button.connect_clicked(move |_| {
                if let Some(review) = &ask.review {
                    let pages = &workspace.asks.panel.review;
                    pages.go_to(&ask.id, review, Some(index));
                    workspace.refresh_ask_panel();
                }
            });
            list.append(&button);
        }
        parts.push(section(&intro, &list).upcast());
        let open = review.open();
        if open > 0 {
            let comments = if open == 1 {
                "1 comment is".to_owned()
            } else {
                format!("{open} comments are")
            };
            let text = format!("{comments} not decided yet. You can still post those later.");
            parts.push(caption(&text).upcast());
        }
        parts
    }

    /// The buttons under a comment, or under the list of those to post.
    pub(super) fn draw_review_buttons(&self, face: &Face, view: &ReviewFace) {
        let panel = &self.asks.panel;
        let Some(review) = &face.ask.review else {
            return;
        };
        let add = |label: &str, tooltip: &str, is_first: bool| {
            let label = gtk::Label::new(Some(label));
            let button = gtk::Button::builder()
                .child(&label)
                .tooltip_text(tooltip)
                // The keyboard stays where the user types.
                .focus_on_click(false)
                .build();
            button.add_css_class("ask-suggested");
            if is_first {
                button.add_css_class("suggested-action");
            }
            panel.suggested.append(&button);
            button
        };
        let (session, ask_id) = (face.session.clone(), face.ask.id.clone());
        panel.hint.set_text(match view.index {
            Some(_) => COMMENT_HINT,
            None => REVIEW_HINT,
        });
        panel.suggested.set_visible(true);
        let Some(comment) = view.index.and_then(|index| review.comments.get(index)) else {
            let is_warned = view.note.as_ref().is_some_and(|note| note.can_post_anyway);
            let count = review.approved();
            let label = match (view.is_posting, is_warned, count) {
                (true, ..) => "Posting…".to_owned(),
                (_, true, _) => "Post Anyway".to_owned(),
                (_, _, 1) => "Post 1 Comment".to_owned(),
                _ => format!("Post {count} Comments"),
            };
            let tooltip = "Post these comments in Azure DevOps";
            let post = add(&label, tooltip, !is_warned);
            post.set_sensitive(!view.is_posting);
            let workspace = self.clone();
            post.connect_clicked(move |_| {
                if !workspace.asks.panel.is_unread() {
                    workspace.post_review(&session, &ask_id, is_warned);
                }
            });
            return;
        };
        if view.is_editing {
            let workspace = self.clone();
            add("Save and Approve", "Ctrl+Enter", true)
                .connect_clicked(move |_| workspace.save_edited_comment());
            let workspace = self.clone();
            add("Cancel", "Keep the text as it was (Esc)", false)
                .connect_clicked(move |_| workspace.stop_editing_comment());
            return;
        }
        if matches!(comment.decision, Decision::Posted(_)) {
            panel.suggested.set_visible(false);
            return;
        }
        let decide = |button: &gtk::Button, decision: Decision| {
            let workspace = self.clone();
            let (session, ask_id, id) = (session.clone(), ask_id.clone(), comment.id.clone());
            button.connect_clicked(move |_| {
                if !workspace.asks.panel.is_unread() {
                    workspace.decide_comment(&session, &ask_id, &id, decision, None);
                }
            });
        };
        if comment.decision != Decision::Approved {
            let tooltip = "This one can be posted. Nothing goes out before you say so at the end";
            decide(&add("Approve", tooltip, true), Decision::Approved);
        }
        let edit = add("Edit…", "Change the text, and approve it", false);
        let workspace = self.clone();
        let key = (ask_id.clone(), comment.id.clone());
        let text = comment.text().to_owned();
        edit.connect_clicked(move |_| {
            let pages = &workspace.asks.panel.review;
            pages.edits.borrow_mut().insert(key.clone(), text.clone());
            pages
                .pages
                .borrow_mut()
                .insert(key.0.clone(), Page::Comment(key.1.clone()));
            workspace.refresh_ask_panel();
            if let Some(edit) = pages.edit_box.borrow().as_ref() {
                edit.grab_focus();
            }
        });
        if comment.decision != Decision::Rejected {
            let tooltip = "This one is not posted";
            decide(&add("Reject", tooltip, false), Decision::Rejected);
        }
    }

    /// The session, the ask and the comment that show.
    fn comment_in_view(&self) -> Option<(String, String, Comment)> {
        let drawn = self.asks.panel.drawn.borrow();
        let face = drawn.as_ref()?;
        let index = face.review.as_ref()?.index?;
        let comment = face.ask.review.as_ref()?.comments.get(index)?;
        Some((face.session.clone(), face.ask.id.clone(), comment.clone()))
    }

    fn save_edited_comment(&self) {
        let pages = &self.asks.panel.review;
        let Some((session, ask_id, comment)) = self.comment_in_view() else {
            return;
        };
        let Some(text) = pages.edited_text().filter(|text| !text.is_empty()) else {
            return;
        };
        let key = (ask_id.clone(), comment.id.clone());
        pages.edits.borrow_mut().remove(&key);
        let edited = (text != comment.written).then_some(text);
        let decision = Decision::Approved;
        self.decide_comment(&session, &ask_id, &comment.id, decision, Some(edited));
        self.asks.panel.answer.grab_focus();
    }

    fn stop_editing_comment(&self) {
        if let Some((_, ask_id, comment)) = self.comment_in_view() {
            let pages = &self.asks.panel.review;
            pages.edits.borrow_mut().remove(&(ask_id, comment.id));
            self.refresh_ask_panel();
            self.asks.panel.answer.grab_focus();
        }
    }

    /// Keeps what the user decided about a comment, with their text when they
    /// changed it, and goes on to the next one.
    fn decide_comment(
        &self,
        id: &str,
        ask_id: &str,
        comment_id: &str,
        decision: Decision,
        edited: Option<Option<String>>,
    ) {
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        let pages = &self.asks.panel.review;
        let is_there = ask::change_review(&mut record.asks, ask_id, |review| {
            let index = review.comments.iter().position(|own| own.id == comment_id);
            let Some(index) = index else {
                return;
            };
            let comment = &mut review.comments[index];
            // It can have been posted from another window.
            if matches!(comment.decision, Decision::Posted(_)) {
                return;
            }
            comment.decision = decision;
            if let Some(edited) = edited {
                comment.edited = edited;
            }
            pages.go_to(ask_id, review, review.next_open(index));
        });
        if !is_there {
            return;
        }
        pages.notes.borrow_mut().remove(ask_id);
        let toast = plain_toast("No comments to post, so this review is closed");
        toast.set_button_label(Some("Undo"));
        let workspace = self.clone();
        let key = (id.to_owned(), ask_id.to_owned(), comment_id.to_owned());
        toast.connect_button_clicked(move |_| workspace.undo_decision(&key.0, &key.1, &key.2));
        self.save_review(id, record, ask_id, Some(toast));
    }

    /// Opens a review again that closed with this decision.
    fn undo_decision(&self, id: &str, ask_id: &str, comment_id: &str) {
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        if let Some(ask) = record.asks.iter_mut().find(|ask| ask.id == ask_id) {
            ask.closed_at = None;
        }
        let pages = &self.asks.panel.review;
        ask::change_review(&mut record.asks, ask_id, |review| {
            if let Some(comment) = review.comment_mut(comment_id) {
                comment.decision = Decision::Open;
            }
        });
        pages
            .pages
            .borrow_mut()
            .insert(ask_id.to_owned(), Page::Comment(comment_id.to_owned()));
        self.save_turn(record);
        self.refresh_asks_of(id);
        self.show_ask(id, ask_id);
    }

    /// Saves a review that changed. When nothing is left to decide or to post, it
    /// closes its ask, says so with `toast` and goes on to the next ask.
    fn save_review(
        &self,
        id: &str,
        mut record: SessionRecord,
        ask_id: &str,
        toast: Option<adw::Toast>,
    ) {
        let own = record.asks.iter().find(|ask| ask.id == ask_id);
        let review = own.and_then(|ask| ask.review.as_ref());
        if !review.is_some_and(Review::is_settled) {
            self.save_turn(record);
            self.refresh_asks_of(id);
            self.refresh_ask_panel();
            return;
        }
        // Before it closes, which takes this one out of the list. Not when the
        // user has gone elsewhere since they clicked.
        let is_in_view = self.asks.drawn_key() == Some((id.to_owned(), ask_id.to_owned()));
        let next = is_in_view
            .then(|| self.next_panel_ask(id, ask_id))
            .flatten();
        ask::close(&mut record.asks, &[ask_id.to_owned()], now_millis());
        self.save_turn(record);
        self.refresh_asks_of(id);
        if let Some(toast) = toast {
            self.overlay.add_toast(toast);
        }
        if let Some((session, ask_id)) = next {
            self.show_ask(&session, &ask_id);
        }
    }

    /// The prompt with what the user says in the panel about its review. It goes
    /// on to the next comment, as the agent has this one now.
    pub(super) fn discuss_review(&self, id: &str, ask_id: &str, text: &str) -> Option<String> {
        let (mut record, ask) = self.find_ask(id, ask_id)?;
        let review = ask.review.as_ref()?;
        let Some((_, _, comment)) = self.comment_in_view() else {
            return Some(review.discuss_prompt(text));
        };
        let pages = &self.asks.panel.review;
        ask::change_review(&mut record.asks, ask_id, |review| {
            let index = review.comments.iter().position(|own| own.id == comment.id);
            if let Some(index) = index {
                review.comments[index].remark = Some(text.to_owned());
                let next = review.next_open(index).unwrap_or(index);
                pages.go_to(ask_id, review, Some(next));
            }
        });
        self.save_turn(record);
        Some(comment.discuss_prompt(text))
    }

    /// Posts the approved comments under the user's name.
    fn post_review(&self, id: &str, ask_id: &str, anyway: bool) {
        let Some((record, ask)) = self.find_ask(id, ask_id) else {
            return;
        };
        let (Some(review), Some(checkout)) = (ask.review, checkout_of(&record)) else {
            return;
        };
        let pages = self.asks.panel.review.clone();
        if !pages.posting.borrow_mut().insert(ask_id.to_owned()) {
            return;
        }
        pages.notes.borrow_mut().remove(ask_id);
        self.refresh_ask_panel();
        let pull_request = review.pull_request;
        let root = record.project_root.unwrap_or_else(|| checkout.clone());
        let (id, ask_id) = (id.to_owned(), ask_id.to_owned());
        self.run_azure(
            move || {
                let client = AzureClient::from_environment();
                review_comments::post(&client, &root, &checkout, &review, anyway)
            },
            move |workspace, result| {
                pages.posting.borrow_mut().remove(&ask_id);
                match result {
                    Ok(Posting::Tried(tried)) => {
                        workspace.note_posted(&id, &ask_id, pull_request, tried);
                    }
                    Ok(Posting::Held(text)) => {
                        let note = Note {
                            text,
                            can_post_anyway: true,
                        };
                        pages.notes.borrow_mut().insert(ask_id, note);
                    }
                    Err(error) => {
                        pages.note_failure(&ask_id, &error.to_string());
                    }
                }
                workspace.refresh_ask_panel();
            },
        );
    }

    fn note_posted(
        &self,
        id: &str,
        ask_id: &str,
        pull_request: u64,
        tried: Vec<(String, Result<u64, String>)>,
    ) {
        let mut threads = Vec::new();
        for (comment_id, result) in tried {
            match result {
                Ok(thread) => threads.push((comment_id, thread)),
                Err(error) => self.asks.panel.review.note_failure(ask_id, &error),
            }
        }
        if !threads.is_empty() {
            let count = threads.len();
            let comments = if count == 1 { "comment" } else { "comments" };
            let text = format!("{count} {comments} posted on PR #{pull_request}");
            self.overlay.add_toast(plain_toast(&text));
            self.load_selected_pr_comments(true);
        }
        let Some(mut record) = self.record_of(id) else {
            return;
        };
        // The user can have closed it meanwhile.
        let is_there = ask::change_review(&mut record.asks, ask_id, |review| {
            for (comment_id, thread) in threads {
                if let Some(comment) = review.comment_mut(&comment_id) {
                    comment.decision = Decision::Posted(thread);
                }
            }
        });
        if is_there {
            self.save_review(id, record, ask_id, None);
        }
    }

    /// What shows of a review, for UI tests.
    pub(super) fn review_nodes(&self) -> Vec<UiNode> {
        let panel = &self.asks.panel;
        let drawn = panel.drawn.borrow();
        let Some((face, view)) = drawn
            .as_ref()
            .and_then(|face| Some((face, face.review.as_ref()?)))
        else {
            return Vec::new();
        };
        let node = |id: &str, role: &str, label: Option<String>, widget: &gtk::Widget| UiNode {
            id: id.to_owned(),
            role: role.to_owned(),
            label,
            is_visible: widget.is_mapped(),
            is_enabled: widget.is_sensitive(),
            is_selected: widget.is_focus(),
            bounds: widget_bounds(widget, &self.window),
            children: Vec::new(),
        };
        let review = face.ask.review.as_ref();
        let comments = review.map_or(&[][..], |review| &review.comments);
        let label = match view
            .index
            .and_then(|index| Some((index, comments.get(index)?)))
        {
            Some((index, comment)) => format!(
                "{} of {} | {} | {} | {} | {}",
                index + 1,
                comments.len(),
                comment.kind.label(),
                comment.place(),
                standing(comment).unwrap_or("Open"),
                comment.text()
            ),
            None => format!(
                "Post {}{}",
                review.map_or(0, Review::approved),
                view.note
                    .as_ref()
                    .map_or_else(String::new, |note| format!(" | {}", note.text))
            ),
        };
        let mut nodes = vec![node(
            "ask-review",
            "region",
            Some(label),
            panel.context.upcast_ref(),
        )];
        if let Some(edit) = panel.review.edit_box.borrow().as_ref() {
            let text = panel.review.edited_text();
            nodes.push(node("review-edit", "textbox", text, edit.upcast_ref()));
        }
        let row = panel.context.first_child();
        for name in ["review-earlier", "review-later", "review-place"] {
            if let Some(button) = row.as_ref().and_then(|row| find_named(row, name)) {
                nodes.push(node(name, "button", None, &button));
            }
        }
        nodes
    }
}

impl ReviewPages {
    fn note_failure(&self, ask_id: &str, error: &str) {
        let note = Note {
            text: format!("Could not post: {error}"),
            can_post_anyway: false,
        };
        self.notes.borrow_mut().insert(ask_id.to_owned(), note);
    }
}

fn find_named(widget: &gtk::Widget, name: &str) -> Option<gtk::Widget> {
    if widget.widget_name() == name {
        return Some(widget.clone());
    }
    std::iter::successors(widget.first_child(), gtk::prelude::WidgetExt::next_sibling)
        .find_map(|child| find_named(&child, name))
}
