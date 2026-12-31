//! The board: the tasks of a project's ticket system in that system's columns,
//! in the main area in place of a session.

use super::*;
use crate::ask::Ask;
use crate::azure::PrAttention;
use crate::board::github::{self, PrClue};
use crate::board::{
    self, Board, Card, ColumnKind, EpicChoice, Move, PrLink, PrStage, SessionTask, Stage, Standing,
    TicketSystem, shorten,
};
use crate::persist::now_millis;
use crate::providers::{AgentProvider, ProviderSession};
use crate::workspace_tabs::WorkspaceTabId;
use queue_ui::{QueueFacts, QueueGroup};

pub(super) const BOARD_PAGE: &str = "board";

/// A column shows this many cards until the user asks for the rest.
const FIRST_CARDS: usize = 40;
const COLUMN_WIDTH: i32 = 190;
/// The page of the right sidebar with the opened card.
pub(super) const TASK_PAGE: &str = "task";
const DETAIL_MARGIN: i32 = 14;
/// How often a board in view reads the ticket system again.
const RELOAD_SECONDS: u64 = 60;
/// The same for the ticket above a session, which is only there to glance at.
const TICKET_RELOAD_SECONDS: u64 = 300;
/// Where the sessions are the tasks, one that was closed longer ago does not show.
const DONE_SESSION_MS: u64 = 14 * 24 * 60 * 60 * 1_000;
/// An opened card shows this much of what a session's agent said last.
const LAST_MESSAGE_CHARS: usize = 1_500;
/// The agents' logs change less that matters here, and there are many.
const PAST_RELOAD_SECONDS: u64 = 600;
/// How old the pull requests from GitHub get before a board in view asks again.
const GITHUB_RELOAD_SECONDS: u64 = 120;
/// The epics the user chose per project, by the project's root.
const CHOSEN_EPICS_PREFERENCE: &str = "boardEpics";
type ChosenEpics = HashMap<String, Vec<String>>;
/// The project whose board was opened last.
const LAST_BOARD_PREFERENCE: &str = "lastBoard";
/// Whether the finished tasks are folded away, on every board.
const DONE_FOLDED_PREFERENCE: &str = "boardDoneFolded";
const TOGGLE_DONE_ACTION: &str = "board-toggle-done";
/// The line on a ticket above its session; an agent's question can be long.
const TICKET_LINE_CHARS: i32 = 60;
/// The list of epics to choose from scrolls when it gets higher.
const EPIC_LIST_HEIGHT: i32 = 420;
/// Longer epic names would push the filters off the page.
const EPIC_NAME_CHARS: usize = 44;
/// A longer title is cut on its card; the opened card has all of it.
const CARD_TITLE_LINES: i32 = 3;
/// What a card's title leaves free for its close button.
const CARD_CLOSE_WIDTH: i32 = 18;
/// The tasks after the opened one that it lists by name.
const LISTED_AFTER: usize = 5;
/// The name and the line of a session without a card; the tooltip has all of it.
const LOOSE_SESSION_CHARS: i32 = 44;

/// The cards the filter buttons keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Filter {
    Yours,
    CanStart,
    Working,
    Waiting,
}

impl Filter {
    const ALL: [Self; 4] = [Self::Yours, Self::CanStart, Self::Working, Self::Waiting];

    const fn label(self) -> &'static str {
        match self {
            Self::Yours => "Your turn",
            Self::CanStart => "Can start",
            Self::Working => "Working",
            Self::Waiting => "Waiting",
        }
    }

    const fn css_class(self) -> &'static str {
        match self {
            Self::Yours => "board-yours",
            Self::CanStart => "board-can-start",
            Self::Working => "board-working",
            Self::Waiting => "board-waiting",
        }
    }

    const fn of(whose_move: &Move) -> Option<Self> {
        match whose_move {
            Move::Yours(_) => Some(Self::Yours),
            Move::CanStart => Some(Self::CanStart),
            Move::Working => Some(Self::Working),
            Move::Waiting(_) => Some(Self::Waiting),
            Move::Done => None,
        }
    }
}

/// Where a card stands to the opened one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Opened,
    Before,
    After,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CardView {
    card: Card,
    is_session: bool,
    /// It is a session that is still open.
    can_close: bool,
    relation: Option<Relation>,
    pull_requests: Vec<PrLink>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ColumnView {
    status: String,
    title: String,
    /// How many cards it has, also when it does not show them.
    total: usize,
    cards: Vec<CardView>,
    /// Cards past the first ones, behind a button.
    hidden: usize,
    /// It has the button that starts a session.
    starts_sessions: bool,
    /// Whether it is folded to a strip; None when it cannot fold.
    is_folded: Option<bool>,
}

/// A session that asks something without belonging to a task.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LooseQuestion {
    session_id: String,
    ask_id: String,
    name: String,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskSession {
    id: String,
    name: String,
    standing: Standing,
    is_parked: bool,
    pull_request: Option<PrLink>,
}

/// A running session that has no card, such as a manager.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LooseSession {
    session: TaskSession,
    /// The user keeps it going, or it started other agents.
    is_manager: bool,
    /// How the agents it started stand.
    started: Option<String>,
}

/// What an agent asks about a task.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskAsk {
    session_id: String,
    name: String,
    ask: Ask,
}

/// What is going on with the tasks of a project.
struct BoardStandings {
    sessions: HashMap<String, Vec<TaskSession>>,
    /// By task, the oldest first. One ask can be about several.
    asks: HashMap<String, Vec<TaskAsk>>,
    questions: Vec<LooseQuestion>,
    /// The managers first.
    loose_sessions: Vec<LooseSession>,
    /// Those of the sessions and the pull requests, by task.
    standings: HashMap<String, Vec<Standing>>,
    /// Those of the sessions and the open ones of the ticket, by task.
    pull_requests: HashMap<String, Vec<PrLink>>,
}

/// A closed conversation about a task.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PastSession {
    provider: AgentProvider,
    conversation_id: String,
    name: String,
    last_seen_at: u64,
    /// Read only where the sessions are the tasks.
    first_prompt: String,
    last_message: String,
}

/// A task that has to be done before the opened one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Before {
    id: String,
    title: String,
    is_open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DetailView {
    id: String,
    title: String,
    /// It is a session itself, in a project without a ticket system.
    is_session: bool,
    caption: String,
    description: String,
    notes: String,
    whose_move: Move,
    /// Its page in the browser, and what to call that.
    link: Option<(String, String)>,
    pull_requests: Vec<PrLink>,
    before: Vec<Before>,
    after: Vec<(String, String)>,
    /// The other tasks that wait for this one, also through others.
    further: usize,
    asks: Vec<TaskAsk>,
    sessions: Vec<TaskSession>,
    past: Vec<PastSession>,
    can_start: bool,
}

/// All a board shows, so an unchanged one is not drawn again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct View {
    /// The tasks are the project's sessions.
    is_sessions: bool,
    columns: Vec<ColumnView>,
    counts: Vec<usize>,
    filter: Option<usize>,
    questions: Vec<LooseQuestion>,
    loose_sessions: Vec<LooseSession>,
    detail: Option<DetailView>,
}

/// What was read of a project's ticket system, for the board and for the
/// tickets above the sessions, in every window.
pub(super) struct ReadBoard {
    /// None when the project's own sessions are its tasks.
    system: Option<TicketSystem>,
    board: Option<Board>,
    error: Option<String>,
    is_loading: bool,
    /// What is being read is not what the board has to show any more.
    is_outdated: bool,
    loaded_at: Option<std::time::Instant>,
    /// The epics that the tasks were read for.
    chosen: Vec<String>,
    /// By task. Where the sessions are the tasks it has every conversation of
    /// the project, by its own ID.
    past: HashMap<String, Vec<PastSession>>,
    past_loaded_at: Option<std::time::Instant>,
    /// The pull requests on GitHub, by conversation.
    github: HashMap<String, PrLink>,
    github_loaded_at: Option<std::time::Instant>,
}

impl ReadBoard {
    fn new(system: Option<TicketSystem>) -> Self {
        Self {
            system,
            board: None,
            error: None,
            is_loading: false,
            is_outdated: false,
            loaded_at: None,
            chosen: Vec::new(),
            past: HashMap::new(),
            past_loaded_at: None,
            github: HashMap::new(),
            github_loaded_at: None,
        }
    }
}

/// By the project's root.
pub(super) type ReadBoards = Rc<RefCell<HashMap<String, ReadBoard>>>;

/// What one window shows of a board.
#[derive(Default)]
struct BoardState {
    /// The project it was opened for.
    root: String,
    /// The tab whose place the board took.
    came_from: Option<WorkspaceTabId>,
    /// The session whose card has to open, until the tasks are read.
    follows: Option<String>,
    epic: Option<String>,
    filter: Option<Filter>,
    opened: Option<String>,
    /// It was opened from elsewhere than its card, which may be out of sight.
    is_lifted: bool,
    /// The card of the last click, for when a second click follows.
    clicked: Option<String>,
    /// The columns that show all their cards.
    unfolded: BTreeSet<String>,
    drawn: Option<View>,
}

/// What the right sidebar was like before a card opened in it.
struct SidebarBefore {
    page: String,
    was_shown: bool,
}

/// The ticket of the session in view.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ticket {
    id: String,
    title: String,
    /// The title of its column.
    state: String,
    whose_move: Move,
    holds_up: usize,
}

/// The bar above a session with its ticket.
#[derive(Clone)]
struct TicketBar {
    bar: gtk::Box,
    button: gtk::Button,
    dot: gtk::Box,
    id: gtk::Label,
    title: gtk::Label,
    state: gtk::Label,
    line: gtk::Label,
    holds_up: gtk::Label,
    drawn: Rc<RefCell<Option<Ticket>>>,
}

impl TicketBar {
    fn new() -> Self {
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("board-dot");
        dot.set_valign(gtk::Align::Center);
        let id = gtk::Label::new(None);
        id.add_css_class("dim-label");
        let title = gtk::Label::new(None);
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let state = gtk::Label::new(None);
        state.add_css_class("board-system");
        state.set_valign(gtk::Align::Center);
        let line = gtk::Label::new(None);
        line.add_css_class("board-move");
        line.set_ellipsize(gtk::pango::EllipsizeMode::End);
        line.set_max_width_chars(TICKET_LINE_CHARS);
        let holds_up = gtk::Label::new(None);
        holds_up.add_css_class("dim-label");
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&dot);
        for label in [&id, &title, &state, &line, &holds_up] {
            content.append(label);
        }
        let button = gtk::Button::builder().child(&content).build();
        button.add_css_class("flat");
        button.add_css_class("board-link");
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        bar.add_css_class("toolbar");
        bar.append(&button);
        bar.set_visible(false);
        Self {
            bar,
            button,
            dot,
            id,
            title,
            state,
            line,
            holds_up,
            drawn: Rc::default(),
        }
    }

    fn show(&self, ticket: Option<Ticket>) {
        if *self.drawn.borrow() == ticket {
            return;
        }
        if let Some(ticket) = &ticket {
            let color = Filter::of(&ticket.whose_move).map(Filter::css_class);
            for filter in Filter::ALL {
                let class = filter.css_class();
                set_class(&self.button, class, color == Some(class));
            }
            self.dot.set_visible(color.is_some());
            self.id.set_text(&ticket.id);
            self.title.set_text(&ticket.title);
            self.state.set_text(&ticket.state);
            let line = move_line(&ticket.whose_move);
            self.line.set_text(line.as_deref().unwrap_or_default());
            self.line.set_visible(line.is_some());
            self.holds_up.set_text(&holds_up_line(ticket.holds_up));
            self.holds_up.set_visible(ticket.holds_up > 0);
            self.button.set_tooltip_text(Some(&format!(
                "{}\n{}\nOpen it on the board",
                ticket.title,
                line.unwrap_or_else(|| ticket.state.clone())
            )));
        }
        self.bar.set_visible(ticket.is_some());
        self.drawn.replace(ticket);
    }
}

#[derive(Clone)]
pub(super) struct BoardPage {
    pub(super) page: gtk::Box,
    /// In the header above every session: shows the board, and leaves it again.
    pub(super) toggle: gtk::ToggleButton,
    ticket: TicketBar,
    /// Where the button goes from a session whose project has no board.
    last: Rc<RefCell<Option<String>>>,
    /// The same in every window.
    is_done_folded: Rc<Cell<bool>>,
    /// The project's name, which opens the list of projects with a board.
    projects: gtk::MenuButton,
    title: gtk::Label,
    system: gtk::Label,
    new_session: gtk::Button,
    refresh: gtk::Button,
    spinner: adw::Spinner,
    epics: gtk::DropDown,
    epic_ids: Rc<RefCell<Vec<Option<String>>>>,
    /// Set while the epics are filled in, so that is no choice of the user.
    epics_syncing: Rc<Cell<bool>>,
    choose_epics: gtk::MenuButton,
    epic_choices: gtk::Box,
    filters: Rc<Vec<(Filter, gtk::ToggleButton, gtk::Label)>>,
    questions: gtk::Box,
    loose_sessions: adw::WrapBox,
    views: gtk::Stack,
    message: adw::StatusPage,
    columns: gtk::Box,
    /// The opened card, as a page of the right sidebar.
    pub(super) detail: gtk::ScrolledWindow,
    detail_content: gtk::Box,
    /// Set while the sidebar has the page of a card.
    sidebar_before: Rc<RefCell<Option<SidebarBefore>>>,
    state: Rc<RefCell<BoardState>>,
}

impl BoardPage {
    pub(super) fn new() -> Self {
        let title = gtk::Label::new(None);
        title.add_css_class("title-2");
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let projects = gtk::MenuButton::builder()
            .child(&title)
            .tooltip_text("Show the board of another project")
            .valign(gtk::Align::Center)
            .build();
        projects.add_css_class("flat");
        let toggle_content = adw::ButtonContent::builder()
            .icon_name("view-dual-symbolic")
            .label("Board")
            .build();
        let toggle = gtk::ToggleButton::builder()
            .child(&toggle_content)
            .visible(false)
            .build();
        let system = gtk::Label::new(None);
        system.add_css_class("board-system");
        system.set_valign(gtk::Align::Center);
        let new_session = gtk::Button::builder()
            .child(
                &adw::ButtonContent::builder()
                    .icon_name("list-add-symbolic")
                    .label("New Session")
                    .build(),
            )
            .tooltip_text("Start a session in this project")
            .valign(gtk::Align::Center)
            .build();
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Read the tasks again")
            .valign(gtk::Align::Center)
            .build();
        refresh.add_css_class("flat");
        let spinner = adw::Spinner::new();
        spinner.set_visible(false);
        let epics = gtk::DropDown::from_strings(&["All epics"]);
        epics.set_tooltip_text(Some("Show the tasks of one epic"));
        epics.set_valign(gtk::Align::Center);
        let epic_choices = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let choices_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .max_content_height(EPIC_LIST_HEIGHT)
            .child(&epic_choices)
            .build();
        let choose_epics = gtk::MenuButton::builder()
            .label("Choose Epics")
            .popover(&gtk::Popover::builder().child(&choices_scroll).build())
            .tooltip_text("Choose which epics the board shows")
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        let filters = Filter::ALL.map(|filter| {
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("board-dot");
            dot.add_css_class(filter.css_class());
            dot.set_valign(gtk::Align::Center);
            let count = gtk::Label::new(None);
            count.add_css_class("numeric");
            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&dot);
            content.append(&gtk::Label::new(Some(filter.label())));
            content.append(&count);
            let button = gtk::ToggleButton::builder()
                .child(&content)
                .tooltip_text(format!("Show only: {}", filter.label()))
                .valign(gtk::Align::Center)
                .build();
            button.add_css_class("board-filter");
            (filter, button, count)
        });

        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        heading.append(&projects);
        heading.append(&system);
        heading.append(&refresh);
        heading.append(&spinner);
        let filter_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for (_, button, _) in &filters {
            filter_row.append(button);
        }
        let controls = adw::WrapBox::builder()
            .child_spacing(12)
            .line_spacing(8)
            .build();
        controls.append(&heading);
        controls.append(&new_session);
        controls.append(&epics);
        controls.append(&choose_epics);
        controls.append(&filter_row);
        let questions = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let loose_sessions = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(6)
            .visible(false)
            .build();
        let columns = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let columns_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .child(&columns)
            .vexpand(true)
            .hexpand(true)
            .build();
        let message = adw::StatusPage::new();
        let views = gtk::Stack::new();
        views.add_named(&columns_scroll, Some("columns"));
        views.add_named(&message, Some("message"));
        let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
        body.set_hexpand(true);
        body.set_margin_top(12);
        body.set_margin_bottom(12);
        body.set_margin_start(12);
        body.set_margin_end(12);
        body.append(&controls);
        body.append(&questions);
        body.append(&loose_sessions);
        body.append(&views);

        let detail_content = gtk::Box::new(gtk::Orientation::Vertical, 14);
        detail_content.set_margin_top(12);
        detail_content.set_margin_bottom(12);
        detail_content.set_margin_start(DETAIL_MARGIN);
        detail_content.set_margin_end(DETAIL_MARGIN);
        let detail = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&detail_content)
            .vexpand(true)
            .build();
        let page = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        page.add_css_class("board");
        page.append(&body);
        Self {
            page,
            toggle,
            ticket: TicketBar::new(),
            last: Rc::default(),
            is_done_folded: Rc::default(),
            projects,
            title,
            system,
            new_session,
            refresh,
            spinner,
            epics,
            epic_ids: Rc::new(RefCell::new(vec![None])),
            epics_syncing: Rc::default(),
            choose_epics,
            epic_choices,
            filters: Rc::new(filters.into_iter().collect()),
            questions,
            loose_sessions,
            views,
            message,
            columns,
            detail,
            detail_content,
            sidebar_before: Rc::default(),
            state: Rc::default(),
        }
    }

    /// What scrolls the columns sideways.
    fn viewport(&self) -> Option<gtk::Viewport> {
        self.columns.parent().and_downcast()
    }

    /// The bar with the ticket of the session in view.
    pub(super) fn ticket_bar(&self) -> &gtk::Box {
        &self.ticket.bar
    }
}

impl Workspace {
    pub(super) fn install_board(&self) {
        let board = &self.board;
        let workspace = self.clone();
        board
            .toggle
            .connect_clicked(move |_| workspace.toggle_board());
        let workspace = self.clone();
        board
            .ticket
            .button
            .connect_clicked(move |_| workspace.toggle_board());
        let workspace = self.clone();
        board.projects.set_create_popup_func(move |button| {
            button.set_menu_model(Some(&workspace.boards_menu()))
        });
        let workspace = self.clone();
        self.stack.connect_visible_child_name_notify(move |_| {
            // The page changes halfway through other work, but before the next
            // frame the controls have to be right.
            let workspace = workspace.clone();
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                workspace.refresh_board_controls();
                glib::ControlFlow::Break
            });
        });
        let workspace = self.clone();
        board.new_session.connect_clicked(move |_| {
            let root = workspace.board.state.borrow().root.clone();
            workspace.open_launch_for_project(&root);
        });
        let workspace = self.clone();
        board.refresh.connect_clicked(move |_| {
            let root = workspace.board.state.borrow().root.clone();
            if let Some(read) = workspace.read_boards.borrow_mut().get_mut(&root) {
                read.past_loaded_at = None;
                read.github_loaded_at = None;
            }
            workspace.load_board(&root);
        });
        let workspace = self.clone();
        board.epics.connect_selected_notify(move |epics| {
            let board = &workspace.board;
            if board.epics_syncing.get() {
                return;
            }
            let epic = board
                .epic_ids
                .borrow()
                .get(epics.selected() as usize)
                .cloned()
                .flatten();
            board.state.borrow_mut().epic = epic;
            workspace.render_board();
        });
        let workspace = self.clone();
        board
            .choose_epics
            .set_create_popup_func(move |_| workspace.load_epic_choices());
        for (filter, button, _) in board.filters.iter() {
            let workspace = self.clone();
            let filter = *filter;
            // Clicked, not toggled: drawing the board sets the buttons too.
            button.connect_clicked(move |_| {
                {
                    let mut state = workspace.board.state.borrow_mut();
                    state.filter = (state.filter != Some(filter)).then_some(filter);
                    // The button toggled itself, so it has to be set again.
                    state.drawn = None;
                }
                workspace.render_board();
            });
        }
        let toggle_done = gio::SimpleAction::new(TOGGLE_DONE_ACTION, None);
        let workspace = self.clone();
        toggle_done.connect_activate(move |_, _| {
            // Leave the click first: drawing the board replaces its button.
            let workspace = workspace.clone();
            glib::idle_add_local_once(move || workspace.toggle_done_column());
        });
        self.window.add_action(&toggle_done);
        for part in [
            board.page.upcast_ref::<gtk::Widget>(),
            board.detail.upcast_ref(),
        ] {
            let keys = gtk::EventControllerKey::new();
            let workspace = self.clone();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape
                    && workspace.board.state.borrow_mut().opened.take().is_some()
                {
                    workspace.render_board();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            part.add_controller(keys);
        }
        // The first click opens the sidebar, which moves the cards or lies over
        // them. So the second one counts for the card of the first, wherever it
        // lands, and is noticed on what holds both the board and the sidebar.
        let clicks = gtk::GestureClick::builder()
            .button(gtk::gdk::BUTTON_PRIMARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        let workspace = self.clone();
        clicks.connect_pressed(move |clicks, n_press, _, _| {
            let clicked = workspace.board.state.borrow_mut().clicked.take();
            if n_press == 2
                && workspace.board_is_visible()
                && let Some(id) = clicked
            {
                clicks.set_state(gtk::EventSequenceState::Claimed);
                let workspace = workspace.clone();
                glib::idle_add_local_once(move || workspace.go_to_card_session(&id));
            }
        });
        self.changes.split.add_controller(clicks);
        // Who closes the sidebar on a card is done with the card.
        let workspace = self.clone();
        self.changes
            .split
            .connect_show_sidebar_notify(move |split| {
                if !split.shows_sidebar()
                    && workspace.has_task_page_selected()
                    && workspace.board.sidebar_before.borrow().is_some()
                {
                    workspace.open_card(None, false);
                }
            });
        // Sessions change without the board hearing of it.
        let workspace = self.clone();
        glib::timeout_add_local(Duration::from_secs(2), move || {
            if !workspace.is_open() {
                return glib::ControlFlow::Break;
            }
            if workspace.window.is_active() {
                if let Some(root) = workspace.visible_board() {
                    workspace.load_old_board(&root, RELOAD_SECONDS);
                    workspace.render_board();
                    workspace.refresh_board_controls();
                } else {
                    workspace.load_ticket();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    pub(super) fn board_is_visible(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some(BOARD_PAGE)
    }

    /// The project whose board is in view.
    pub(super) fn visible_board(&self) -> Option<String> {
        self.board_is_visible()
            .then(|| self.board.state.borrow().root.clone())
    }

    /// The project of the session that is selected.
    fn selected_project(&self) -> Option<String> {
        let id = self.selected_session_id()?;
        let sessions = self.sessions.borrow();
        let root = sessions.get(&id)?.record.project_root.as_ref()?;
        Some(root.to_string_lossy().into_owned())
    }

    /// The projects to choose a board from, in the order of the sidebar. Without
    /// a ticket system an inactive one has little to show.
    fn board_projects(&self) -> Vec<crate::control::ProjectSummary> {
        let mut projects = self.projects_off_shelf();
        projects.retain(|project| project.is_active || has_ticket_system(&project.root));
        projects
    }

    /// Every project has a board, and so has a directory with a ticket system.
    /// The board of a shelved project comes back with the project.
    fn has_board(&self, root: &str) -> bool {
        if self.projects.borrow().is_shelved(Path::new(root)) {
            return false;
        }
        let projects = self.project_summaries();
        projects.iter().any(|project| project.root == root) || has_ticket_system(root)
    }

    /// The menu of the board's title, with the board of each project.
    fn boards_menu(&self) -> gio::Menu {
        let menu = gio::Menu::new();
        for project in self.board_projects() {
            let name = project.name.replace('_', "__");
            menu.append_item(&menus::targeted_item(
                &name,
                "win.project-board",
                &project.root,
            ));
        }
        menu
    }

    /// The project whose board the button in the header shows: that of the
    /// selected session, or else the one looked at last.
    fn board_target(&self) -> Option<String> {
        self.selected_project()
            .or_else(|| {
                let last = self.board.last.borrow().clone();
                last.filter(|root| self.has_board(root))
            })
            .or_else(|| Some(self.board_projects().into_iter().next()?.root))
    }

    /// Shows the board with the card of the selected session, or leaves it.
    pub(super) fn toggle_board(&self) {
        if self.board_is_visible() {
            self.leave_board();
        } else if let Some(root) = self.board_target() {
            let is_own = self.selected_project().as_deref() == Some(&*root);
            self.show_board(&root, self.selected_session_id().filter(|_| is_own));
        } else {
            self.show_error("Start a session in a project to see its board");
        }
        // The click set the button already, also when nothing happened.
        self.refresh_board_controls();
    }

    /// Goes back to the tab whose place the board took.
    pub(super) fn leave_board(&self) {
        let before = self.board.state.borrow_mut().came_from.take();
        let before = before.filter(|tab| {
            let tabs = self.workspace_tabs.borrow();
            tabs.active_context()
                .is_some_and(|context| tabs.context_tabs(context).contains(tab))
        });
        let selected = || self.selected_session_id().map(WorkspaceTabId::Session);
        self.show_tab_after_close(before.or_else(selected));
        // The session's row stands out again.
        self.window_rebuild_sidebar();
    }

    /// Follows what the main area shows: the button in the header, and the
    /// ticket of the session in view.
    pub(super) fn refresh_board_controls(&self) {
        let toggle = &self.board.toggle;
        let is_open = self.board_is_visible();
        toggle.set_active(is_open);
        let target = self.visible_board().or_else(|| self.board_target());
        toggle.set_visible(target.is_some());
        if let Some(root) = target {
            let key = shortcuts_ui::accelerator_label(
                self.shortcuts.borrow().binding(ShortcutAction::ShowBoard),
            );
            let what = if is_open { "Leave" } else { "Show" };
            toggle.set_tooltip_text(Some(&format!(
                "{what} the board of {} ({key})",
                project_name(&root)
            )));
        }
        self.board.ticket.show(self.ticket_in_view());
        self.sync_task_page();
    }

    fn has_task_page_selected(&self) -> bool {
        self.changes.pages.visible_child_name().as_deref() == Some(TASK_PAGE)
    }

    /// Whether the user can see the opened card.
    fn task_page_is_in_view(&self) -> bool {
        self.changes.split.shows_sidebar() && self.has_task_page_selected()
    }

    /// Whether the board is in view with a card open.
    fn has_opened_card(&self) -> bool {
        let state = self.board.state.borrow();
        let drawn = state.drawn.as_ref();
        self.board_is_visible() && drawn.is_some_and(|view| view.detail.is_some())
    }

    /// Gives the right sidebar a page for the opened card, and takes it away
    /// when the card closes or something else takes the board's place.
    fn sync_task_page(&self) {
        let has_card = self.has_opened_card();
        if self.changes.pages.page(&self.board.detail).is_visible() == has_card {
            return;
        }
        if has_card {
            self.show_task_page();
        } else {
            self.remove_task_page();
        }
    }

    fn show_task_page(&self) {
        if !self.task_page_is_in_view() {
            let before = SidebarBefore {
                page: self.page_besides_task(),
                was_shown: self.changes.split.shows_sidebar(),
            };
            self.board.sidebar_before.replace(Some(before));
        }
        self.changes
            .pages
            .page(&self.board.detail)
            .set_visible(true);
        self.changes.restore_page(TASK_PAGE);
        self.changes.split.set_show_sidebar(true);
    }

    /// Leaves the sidebar as it was before the card opened.
    fn remove_task_page(&self) {
        let page = self.page_besides_task();
        let before = self.board.sidebar_before.take();
        if self.has_task_page_selected() {
            self.changes.restore_page(&page);
        }
        self.changes
            .pages
            .page(&self.board.detail)
            .set_visible(false);
        if before.is_some_and(|before| !before.was_shown) {
            self.changes.split.set_show_sidebar(false);
        }
    }

    /// The page the sidebar shows, or goes back to once the card closes.
    pub(super) fn page_besides_task(&self) -> String {
        let pages = &self.changes.pages;
        let shown = pages.visible_child_name().map(String::from);
        let before = self.board.sidebar_before.borrow();
        shown
            .filter(|page| page != TASK_PAGE)
            .or_else(|| Some(before.as_ref()?.page.clone()))
            // The Updates page can be gone by now.
            .filter(|page| {
                let child = pages.child_by_name(page);
                child.is_some_and(|child| pages.page(&child).is_visible())
            })
            .unwrap_or_else(|| explorer_ui::CHANGES_PAGE.to_owned())
    }

    /// Whether the sidebar is only open because of a card.
    pub(super) fn is_sidebar_open_for_task(&self) -> bool {
        let before = self.board.sidebar_before.borrow();
        before.as_ref().is_some_and(|before| !before.was_shown)
    }

    /// The sidebar opened for a card but shows something else now, so it stays
    /// when the card closes.
    pub(super) fn keep_sidebar_open(&self) {
        if self.is_sidebar_open_for_task() {
            if let Some(before) = self.board.sidebar_before.borrow_mut().as_mut() {
                before.was_shown = true;
            }
            self.save_preference(changes_ui::SIDEBAR_OPEN_PREFERENCE, serde_json::json!(true));
        }
    }

    /// Reads the tasks for the ticket above the session that is in view.
    pub(super) fn load_ticket(&self) {
        if let Some(root) = self.selected_project()
            && has_ticket_system(&root)
        {
            self.load_old_board(&root, TICKET_RELOAD_SECONDS);
        }
        self.refresh_board_controls();
    }

    fn ticket_in_view(&self) -> Option<Ticket> {
        let id = self
            .selected_session_id()
            .filter(|id| self.stack.visible_child_name().as_deref() == Some(id))?;
        let root = self.selected_project()?;
        let boards = self.read_boards.borrow();
        // A session that is its own ticket has nothing to add about itself.
        let read = boards.get(&root).filter(|read| read.system.is_some())?;
        let board = read.board.as_ref()?;
        let sessions = self.sessions.borrow();
        let task = board.task(task_of_session(board, &sessions.get(&id)?.record)?)?;
        let standings = self.board_standings(board, &root).standings;
        let own = standings.get(&task.id).map_or(&[][..], Vec::as_slice);
        Some(Ticket {
            id: task.id.clone(),
            title: task.title.clone(),
            state: column_title(board, task).clone(),
            whose_move: board.whose_move(task, own),
            holds_up: board.holds_up(&task.id),
        })
    }

    /// Reads which board the button goes to when a session has none, and whether
    /// the finished tasks are folded away.
    pub(super) fn load_board_preferences(&self) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        self.run_io(
            move || {
                Ok((
                    store.preference(LAST_BOARD_PREFERENCE)?,
                    store.preference_or_default::<bool>(DONE_FOLDED_PREFERENCE)?,
                ))
            },
            |workspace, result| {
                // Without them the button goes to the first project with a board,
                // and every column shows its cards.
                let (last, is_done_folded) = result.unwrap_or_default();
                let last = last.and_then(|root| root.as_str().map(str::to_owned));
                if workspace.board.last.borrow().is_none() {
                    workspace.board.last.replace(last);
                }
                workspace.board.is_done_folded.set(is_done_folded);
                if workspace.board_is_visible() {
                    workspace.render_board();
                }
                workspace.refresh_board_controls();
            },
        );
    }

    /// Shows that a session closed behind the board, or from it.
    pub(super) fn update_board_after_close(&self, root: &str) {
        self.render_board();
        let is_sessions = {
            let boards = self.read_boards.borrow();
            boards.get(root).is_some_and(|read| read.system.is_none())
        };
        if is_sessions {
            // It is under Done now, by the name it had.
            self.load_board(root);
        }
    }

    /// Folds the finished tasks away or shows them again, on every board.
    fn toggle_done_column(&self) {
        let is_folded = !self.board.is_done_folded.get();
        for window in self.all_windows() {
            window.board.is_done_folded.set(is_folded);
            if window.board_is_visible() {
                window.render_board();
            }
        }
        self.save_preference(DONE_FOLDED_PREFERENCE, serde_json::json!(is_folded));
    }

    /// Shows the project's board in the main area.
    pub(super) fn open_board(&self, root: &str) {
        self.show_board(root, None);
    }

    /// The card of `session` opens with it. A session without a task closes
    /// the card that was open.
    fn show_board(&self, root: &str, session: Option<String>) {
        let system = TicketSystem::of_project(Path::new(root));
        if self.stack.visible_child_name().as_deref() == Some("changes-diff")
            && let Some(viewer) = self.code_viewer.borrow().as_ref()
        {
            viewer.save_view_state();
            viewer.clear();
        }
        let came_from = if self.board_is_visible() {
            self.board.state.borrow_mut().came_from.take()
        } else {
            self.workspace_tabs.borrow().visible_tab().cloned()
        };
        // The project can get a ticket system while agtk runs.
        let has_new_system = {
            let mut boards = self.read_boards.borrow_mut();
            let is_new = |read: &mut ReadBoard| read.system != system;
            boards.get_mut(root).is_some_and(is_new) && boards.remove(root).is_some()
        };
        if has_new_system || self.board.state.borrow().root != root {
            self.board.title.set_text(&project_name(root));
            let has_others = self.board_projects().len() > 1;
            self.board.projects.set_always_show_arrow(has_others);
            self.board.projects.set_can_target(has_others);
            self.board.projects.set_focusable(has_others);
            let (name, tooltip) = match &system {
                Some(system) => (system.name(), "The ticket system these tasks come from"),
                None => (
                    "sessions",
                    "This project has no ticket system, so its sessions are the tasks",
                ),
            };
            self.board.system.set_text(name);
            self.board.system.set_tooltip_text(Some(tooltip));
            self.board.choose_epics.popdown();
            self.board
                .choose_epics
                .set_visible(system.as_ref().is_some_and(TicketSystem::has_epic_choice));
            self.board.state.replace(BoardState {
                root: root.to_owned(),
                ..BoardState::default()
            });
            // How far the last board was scrolled says nothing about this one.
            let sideways = self.board.viewport().and_then(|view| view.hadjustment());
            if let Some(sideways) = sideways {
                sideways.set_value(0.0);
            }
        }
        {
            let mut state = self.board.state.borrow_mut();
            state.came_from = came_from;
            state.follows = session;
        }
        self.read_boards
            .borrow_mut()
            .entry(root.to_owned())
            .or_insert_with(|| ReadBoard::new(system));
        let last = Some(root.to_owned());
        if self.board.last.replace(last.clone()) != last {
            self.save_preference(LAST_BOARD_PREFERENCE, serde_json::json!(root));
        }
        self.stack.set_visible_child_name(BOARD_PAGE);
        self.workspace_tabs.borrow_mut().show_no_tab();
        self.session_context_bar.set_visible(false);
        self.context_pr.set_visible(false);
        self.search_bar.set_search_mode(false);
        self.set_diff_actions_enabled(true);
        self.search_button.set_sensitive(false);
        self.content_title.set_title(&project_name(root));
        self.render_last_prompt(None);
        self.render_workspace_tabs();
        // No session is in view, so no row stands out.
        self.list.unselect_all();
        self.window_rebuild_sidebar();
        self.make_session_tasks(root);
        self.show_epics();
        self.open_followed_card();
        self.render_board();
        self.board.refresh.grab_focus();
        self.load_board(root);
    }

    /// Opens the card of the session the user came from, once the tasks are read.
    fn open_followed_card(&self) {
        let task = {
            let state = self.board.state.borrow();
            let boards = self.read_boards.borrow();
            let board = boards.get(&state.root).and_then(|read| read.board.as_ref());
            let (Some(session), Some(board)) = (&state.follows, board) else {
                return;
            };
            let sessions = self.sessions.borrow();
            sessions
                .get(session)
                .and_then(|session| task_of_session(board, &session.record))
                .map(str::to_owned)
        };
        let mut state = self.board.state.borrow_mut();
        state.follows = None;
        state.is_lifted = task.is_some();
        if state.opened != task {
            state.opened = task;
            self.board.detail.vadjustment().set_value(0.0);
        }
    }

    pub(super) fn open_board_control(
        &self,
        params: crate::control::UiOpenBoardParams,
        pending: PendingRequest,
    ) {
        if self.projects.borrow().is_shelved(&params.project_root) {
            self.report_failure(
                Some(pending),
                ErrorCode::OperationRefused,
                "Could not open the board",
                shelf_ui::ShelvedProject::new(&params.project_root).to_string(),
            );
            return;
        }
        if !self.has_board(&params.project_root.to_string_lossy()) {
            self.report_failure(
                Some(pending),
                ErrorCode::InvalidParams,
                "agtk has no project at this path",
                params.project_root.to_string_lossy().into_owned(),
            );
            return;
        }
        self.open_board(&params.project_root.to_string_lossy());
        if params.task_id.is_some() {
            // Before the tasks are read this only remembers the card.
            self.open_card(params.task_id, true);
        }
        let id = pending.request.id.clone();
        let _ = pending.respond(ControlResponse::success(
            id,
            serde_json::json!({ "projectRoot": params.project_root }),
        ));
    }

    /// The button and the ticket above a session, as UI inspection lists them.
    pub(super) fn board_control_nodes(&self) -> Vec<UiNode> {
        let toggle = &self.board.toggle;
        let ticket = &self.board.ticket;
        let label = ticket.drawn.borrow().as_ref().map(|ticket| {
            let line = move_line(&ticket.whose_move).unwrap_or_default();
            format!(
                "{} {} | {} | {line} | {}",
                ticket.id, ticket.title, ticket.state, ticket.holds_up
            )
        });
        let node = |id: &str, button: &gtk::Button, label, is_selected| UiNode {
            id: id.to_owned(),
            role: "button".to_owned(),
            label,
            is_visible: button.is_visible(),
            is_enabled: button.is_sensitive(),
            is_selected,
            bounds: widget_bounds(button, &self.window),
            children: Vec::new(),
        };
        let tooltip = toggle.tooltip_text().map(String::from);
        let mut nodes = vec![node(
            "board-toggle",
            toggle.upcast_ref(),
            tooltip,
            toggle.is_active(),
        )];
        if label.is_some() {
            nodes.push(node("ticket", &ticket.button, label, false));
        }
        nodes
    }

    /// The board as UI inspection lists it: a node per column with its cards.
    pub(super) fn board_nodes(&self) -> Vec<UiNode> {
        let state = self.board.state.borrow();
        let Some(view) = state.drawn.as_ref().filter(|_| self.board_is_visible()) else {
            return Vec::new();
        };
        let node = |id: String, role: &str, label: String, children| UiNode {
            id,
            role: role.to_owned(),
            label: Some(label),
            is_visible: true,
            is_enabled: true,
            is_selected: false,
            bounds: Bounds::default(),
            children,
        };
        let mut nodes = view
            .questions
            .iter()
            .map(|question| {
                let label = format!("{}: {}", question.name, question.text);
                node(
                    format!("board-question-{}", question.session_id),
                    "status",
                    label,
                    Vec::new(),
                )
            })
            .collect::<Vec<_>>();
        let links = |links: &[PrLink]| {
            let links = links.iter().map(|link| {
                let label = format!("{} | {}", link.label(), link.url);
                node(format!("board-pr-{}", link.id), "link", label, Vec::new())
            });
            links.collect::<Vec<_>>()
        };
        nodes.extend(view.loose_sessions.iter().map(|loose| {
            node(
                format!("board-loose-{}", loose.session.id),
                "button",
                format!("{} | {}", loose.session.name, loose_session_line(loose)),
                links(loose.session.pull_request.as_slice()),
            )
        }));
        let widgets = children(self.board.columns.upcast_ref());
        for (column, widget) in view.columns.iter().zip(widgets) {
            let widgets = card_widgets(&widget);
            let cards = column
                .cards
                .iter()
                .zip(widgets)
                .map(|(card, widget)| {
                    let line = move_line(&card.card.whose_move).unwrap_or_default();
                    UiNode {
                        is_selected: card.relation == Some(Relation::Opened),
                        bounds: widget_bounds(&widget, &self.window),
                        ..node(
                            format!("board-card-{}", card.card.id),
                            "button",
                            format!("{} | {line} | {}", card.card.title, card.card.holds_up),
                            links(&card.pull_requests),
                        )
                    }
                })
                .collect();
            nodes.push(node(
                format!("board-column-{}", column.status),
                "list",
                format!("{} {}", column.title, column.total),
                cards,
            ));
        }
        nodes
    }

    /// The opened card in the right sidebar, as UI inspection lists it.
    pub(super) fn task_page_node(&self) -> Option<UiNode> {
        let state = self.board.state.borrow();
        let view = state.drawn.as_ref().filter(|_| self.board_is_visible())?;
        let detail = view.detail.as_ref()?;
        let is_visible = self.task_page_is_in_view();
        let row = |id: &str, label: String| UiNode {
            id: format!("board-session-{id}"),
            role: "listitem".to_owned(),
            label: Some(label),
            is_visible,
            is_enabled: true,
            is_selected: false,
            bounds: Bounds::default(),
            children: Vec::new(),
        };
        let sessions = detail.sessions.iter().map(|session| {
            let label = format!("{}, {}", session.name, standing_line(session));
            row(&session.id, label)
        });
        let past = detail
            .past
            .iter()
            .map(|past| row(&past.conversation_id, format!("{}, closed", past.name)));
        Some(UiNode {
            id: "board-detail".to_owned(),
            role: "group".to_owned(),
            label: Some(detail.title.clone()),
            is_visible,
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(&self.board.detail, &self.window),
            children: sessions.chain(past).collect(),
        })
    }

    /// Reads a project's tasks when that is this long ago or never happened.
    fn load_old_board(&self, root: &str, seconds: u64) {
        let is_old = self
            .read_boards
            .borrow()
            .get(root)
            .and_then(|read| read.loaded_at)
            .is_none_or(|at| at.elapsed().as_secs() >= seconds);
        if is_old {
            self.load_board(root);
        }
    }

    /// Reads the project's ticket system, or its closed sessions when it has
    /// none, off the GTK thread.
    fn load_board(&self, root: &str) {
        let system = {
            let mut boards = self.read_boards.borrow_mut();
            let read = boards
                .entry(root.to_owned())
                .or_insert_with(|| ReadBoard::new(TicketSystem::of_project(Path::new(root))));
            if read.is_loading {
                return;
            }
            read.is_loading = true;
            read.system.clone()
        };
        self.board
            .spinner
            .set_visible(self.board.state.borrow().root == root);
        let Some(system) = system else {
            self.read_closed_sessions(root);
            return;
        };
        let store = self.store.borrow().clone();
        let root = root.to_owned();
        let read_root = root.clone();
        self.run_on(
            &self.board_io,
            move || {
                let mut chosen = match store {
                    Some(store) => {
                        store.preference_or_default::<ChosenEpics>(CHOSEN_EPICS_PREFERENCE)?
                    }
                    None => ChosenEpics::default(),
                };
                let chosen = chosen.remove(&read_root).unwrap_or_default();
                let board = system.read(&chosen)?;
                Ok((board, chosen))
            },
            move |workspace, result| {
                {
                    let mut boards = workspace.read_boards.borrow_mut();
                    let Some(read) = boards.get_mut(&root) else {
                        return;
                    };
                    read.is_loading = false;
                    if std::mem::take(&mut read.is_outdated) {
                        drop(boards);
                        workspace.load_board(&root);
                        return;
                    }
                    read.loaded_at = Some(std::time::Instant::now());
                    match result {
                        Ok((board, chosen)) => {
                            read.error = None;
                            read.board = Some(board);
                            read.chosen = chosen;
                        }
                        Err(error) => read.error = Some(error.to_string()),
                    }
                }
                for window in workspace.all_windows() {
                    if window.visible_board().as_ref() == Some(&root) {
                        window.show_epics();
                        window.open_followed_card();
                        window.render_board();
                        window.load_past_sessions(&root);
                        window.load_github_pull_requests(&root);
                    }
                    window.refresh_board_controls();
                }
            },
        );
    }

    /// Finds the project's conversations of the last weeks in the agents' logs:
    /// the closed ones are its finished tasks.
    fn read_closed_sessions(&self, root: &str) {
        self.load_agent_preferences();
        let discovery = self.provider_discovery();
        let known_project_roots = self
            .project_summaries()
            .into_iter()
            .map(|project| PathBuf::from(project.root))
            .collect::<Vec<_>>();
        let manager = crate::worktrees::WorktreeManager::new(self.paths.attic_dir());
        let project = PathBuf::from(root);
        let root = root.to_owned();
        self.run_slow(
            move || {
                let now = now_millis();
                let mut sessions = discovery.discover(now, &BTreeSet::new())?;
                sessions.retain(|session| {
                    session.prompt_count > 0
                        && now.saturating_sub(session.last_seen_at) < DONE_SESSION_MS
                });
                let sessions =
                    agents_ui::classify_agent_sessions(sessions, &known_project_roots, &manager)
                        .into_iter()
                        .filter(|item| item.project_root.as_ref() == Some(&project))
                        .map(|item| item.session)
                        .collect::<Vec<_>>();
                let keys = sessions
                    .iter()
                    .map(|session| (session.provider, session.provider_session_id.clone()))
                    .collect::<Vec<_>>();
                let messages = discovery.last_agent_messages(&keys, LAST_MESSAGE_CHARS)?;
                Ok((sessions, messages))
            },
            move |workspace, result| {
                {
                    let mut boards = workspace.read_boards.borrow_mut();
                    let Some(read) = boards.get_mut(&root) else {
                        return;
                    };
                    read.is_loading = false;
                    read.loaded_at = Some(std::time::Instant::now());
                    match result {
                        Ok((sessions, mut messages)) => {
                            read.error = None;
                            read.past = sessions
                                .into_iter()
                                .filter(|session| !workspace.is_hidden_conversation(session))
                                .map(|session| {
                                    let id = session.provider_session_id.clone();
                                    let message = messages.remove(&(session.provider, id.clone()));
                                    let past = PastSession {
                                        provider: session.provider,
                                        conversation_id: id.clone(),
                                        name: workspace.agent_title(&session),
                                        last_seen_at: session.last_seen_at,
                                        first_prompt: session.first_prompt.unwrap_or_default(),
                                        last_message: message
                                            .map(|message| message.text)
                                            .unwrap_or_default(),
                                    };
                                    (id, vec![past])
                                })
                                .collect();
                        }
                        Err(error) => read.error = Some(error.to_string()),
                    }
                }
                for window in workspace.all_windows() {
                    if window.visible_board().as_ref() == Some(&root) {
                        window.render_board();
                        window.load_github_pull_requests(&root);
                    }
                }
            },
        );
    }

    /// Finds the pull requests on GitHub of the sessions on the board. The ones
    /// in Azure DevOps agtk follows already.
    fn load_github_pull_requests(&self, root: &str) {
        let conversations = {
            let mut boards = self.read_boards.borrow_mut();
            let Some(read) = boards.get_mut(root) else {
                return;
            };
            let is_recent = read
                .github_loaded_at
                .is_some_and(|at| at.elapsed().as_secs() < GITHUB_RELOAD_SECONDS);
            if is_recent {
                return;
            }
            read.github_loaded_at = Some(std::time::Instant::now());
            let sessions = self.sessions.borrow();
            let open = project_agents(&sessions, root)
                .into_iter()
                .filter_map(|record| record.conversation_id.clone());
            // Only where the sessions are the tasks does a closed one have a card.
            let closed = read.past.keys().filter(|_| read.system.is_none()).cloned();
            open.chain(closed).collect::<HashSet<_>>()
        };
        let discovery = self.provider_discovery();
        let project = PathBuf::from(root);
        let root = root.to_owned();
        self.run_on(
            &self.board_io,
            move || {
                let clues = discovery
                    .discover(now_millis(), &BTreeSet::new())?
                    .into_iter()
                    .filter(|session| conversations.contains(&session.provider_session_id))
                    .map(|session| {
                        let clue = PrClue {
                            url: session.pull_request,
                            branch: session.branch,
                        };
                        (session.provider_session_id, clue)
                    })
                    .collect();
                github::pull_requests(&project, &clues)
            },
            move |workspace, result| {
                match result {
                    Ok(found) => {
                        if let Some(read) = workspace.read_boards.borrow_mut().get_mut(&root) {
                            read.github = found;
                        }
                    }
                    // The board works without them, and what it had may still be right.
                    Err(error) => {
                        eprintln!("agtk: no pull requests from GitHub for {root}: {error}");
                        return;
                    }
                }
                for window in workspace.all_windows() {
                    if window.visible_board().as_ref() == Some(&root) {
                        window.render_board();
                    }
                }
            },
        );
    }

    /// Makes the board of a project whose sessions are its tasks from how they
    /// are now. Other boards stay as they were read.
    fn make_session_tasks(&self, root: &str) {
        let board = {
            let boards = self.read_boards.borrow();
            let Some(read) = boards.get(root).filter(|read| read.system.is_none()) else {
                return;
            };
            let facts = self.queue_facts();
            let sessions = self.sessions.borrow();
            let name_of = |id: &String| Some(sessions.get(id)?.record.name.clone());
            let open = project_agents(&sessions, root).into_iter().map(|record| {
                let facts = facts.get(&record.id).copied().unwrap_or_default();
                let conversation = record.conversation_id.as_ref();
                let past = conversation.and_then(|id| read.past.get(id)?.first());
                let worktree = worktree_name(record).map(std::borrow::Cow::into_owned);
                let starter = record.started_by.as_ref().and_then(name_of);
                SessionTask {
                    id: record.id.clone(),
                    title: record.name.clone(),
                    first_prompt: past
                        .map(|past| past.first_prompt.clone())
                        .unwrap_or_default(),
                    last_message: past
                        .map(|past| past.last_message.clone())
                        .unwrap_or_default(),
                    facts: worktree
                        .into_iter()
                        .chain(starter.map(|name| format!("started by {name}")))
                        .collect(),
                    stage: if record.is_parked() && !park_ui::is_back(record, facts) {
                        Stage::Parked
                    } else {
                        Stage::InProgress
                    },
                    waits_for: awaited_session(record, facts).into_iter().collect(),
                }
            });
            let known = known_conversations(&sessions);
            let closed = read.past.values().flatten();
            let closed = closed
                .filter(|past| !known.contains(&past.conversation_id))
                .map(|past| SessionTask {
                    id: past.conversation_id.clone(),
                    title: past.name.clone(),
                    first_prompt: past.first_prompt.clone(),
                    last_message: past.last_message.clone(),
                    facts: Vec::new(),
                    stage: Stage::Done(past.last_seen_at),
                    waits_for: Vec::new(),
                });
            board::of_sessions(open.chain(closed).collect())
        };
        if let Some(read) = self.read_boards.borrow_mut().get_mut(root) {
            read.board = Some(board);
        }
    }

    /// Fills the list of epics to choose from, each time it opens.
    fn load_epic_choices(&self) {
        let root = self.board.state.borrow().root.clone();
        let Some((system, chosen)) = self
            .read_boards
            .borrow()
            .get(&root)
            .and_then(|read| Some((read.system.clone()?, read.chosen.clone())))
        else {
            return;
        };
        let list = &self.board.epic_choices;
        clear(list);
        list.append(&epic_note("Reading the epics…"));
        self.run_on(
            &self.board_io,
            move || Ok((system.epic_choices(&chosen)?, chosen)),
            move |workspace, result| {
                if workspace.board.state.borrow().root != root {
                    return;
                }
                let list = &workspace.board.epic_choices;
                clear(list);
                match result {
                    Ok((choices, _)) if choices.is_empty() => {
                        list.append(&epic_note("No epic has open tasks"));
                    }
                    Ok((choices, chosen)) => workspace.fill_epic_choices(&choices, &chosen),
                    Err(error) => list.append(&epic_note(&error.to_string())),
                }
            },
        );
    }

    fn fill_epic_choices(&self, choices: &[EpicChoice], chosen: &[String]) {
        let list = &self.board.epic_choices;
        list.append(&epic_note(
            "All tasks of these epics. Your tasks outside them are under Other work.",
        ));
        for choice in choices {
            let title = gtk::Label::new(Some(&choice.title));
            title.set_xalign(0.0);
            title.set_ellipsize(gtk::pango::EllipsizeMode::End);
            title.set_max_width_chars(EPIC_NAME_CHARS as i32);
            let count =
                gtk::Label::new(Some(&format!("{} open, {} yours", choice.open, choice.own)));
            count.set_xalign(0.0);
            count.add_css_class("caption");
            count.add_css_class("dim-label");
            let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
            text.append(&title);
            text.append(&count);
            let check = gtk::CheckButton::builder()
                .child(&text)
                .active(chosen.contains(&choice.id))
                .build();
            let workspace = self.clone();
            let id = choice.id.clone();
            check.connect_toggled(move |check| workspace.choose_epic(&id, check.is_active()));
            list.append(&check);
        }
    }

    /// Adds an epic to the board or takes it off, and reads the tasks again.
    fn choose_epic(&self, id: &str, is_chosen: bool) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let root = self.board.state.borrow().root.clone();
        let saved_root = root.clone();
        let id = id.to_owned();
        self.run_io(
            move || {
                let mut all =
                    store.preference_or_default::<ChosenEpics>(CHOSEN_EPICS_PREFERENCE)?;
                let chosen = all.entry(saved_root).or_default();
                chosen.retain(|chosen| *chosen != id);
                if is_chosen {
                    chosen.push(id);
                }
                store.set_preference(CHOSEN_EPICS_PREFERENCE, &serde_json::to_value(all)?)
            },
            move |workspace, result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not save the choice of epics: {error}"));
                    return;
                }
                if let Some(read) = workspace.read_boards.borrow_mut().get_mut(&root) {
                    // The tasks being read now are those of the choice before.
                    read.is_outdated = read.is_loading;
                }
                workspace.load_board(&root);
            },
        );
    }

    /// Finds the closed sessions about the tasks in the agents' logs.
    fn load_past_sessions(&self, root: &str) {
        {
            let mut boards = self.read_boards.borrow_mut();
            let Some(read) = boards.get_mut(root) else {
                return;
            };
            let is_recent = read
                .past_loaded_at
                .is_some_and(|at| at.elapsed().as_secs() < PAST_RELOAD_SECONDS);
            // Where the sessions are the tasks, those were read with the board.
            if read.board.is_none() || read.system.is_none() || is_recent {
                return;
            }
            read.past_loaded_at = Some(std::time::Instant::now());
        }
        let discovery = self.provider_discovery();
        let root = root.to_owned();
        self.run_slow(
            move || discovery.discover(now_millis(), &BTreeSet::new()),
            move |workspace, result| {
                // The board works without them, and Resume Session shows the error.
                let Ok(sessions) = result else { return };
                {
                    let mut boards = workspace.read_boards.borrow_mut();
                    let Some(read) = boards.get_mut(&root) else {
                        return;
                    };
                    let Some(board) = &read.board else { return };
                    let mut past = HashMap::<String, Vec<PastSession>>::new();
                    for session in sessions {
                        let name = workspace.agent_title(&session);
                        if let Some(task) = task_of_past(board, &name, &session) {
                            past.entry(task.to_owned()).or_default().push(PastSession {
                                provider: session.provider,
                                conversation_id: session.provider_session_id,
                                name,
                                last_seen_at: session.last_seen_at,
                                first_prompt: String::new(),
                                last_message: String::new(),
                            });
                        }
                    }
                    for sessions in past.values_mut() {
                        sessions.sort_by_key(|session| std::cmp::Reverse(session.last_seen_at));
                    }
                    read.past = past;
                }
                for window in workspace.all_windows() {
                    if window.visible_board().as_ref() == Some(&root) {
                        window.render_board();
                    }
                }
            },
        );
    }

    /// Fills the epic choice of the board that was read, and keeps the chosen one.
    fn show_epics(&self) {
        let board = &self.board;
        let (names, ids, selected) = {
            let mut state = board.state.borrow_mut();
            let boards = self.read_boards.borrow();
            let read = boards.get(&state.root).and_then(|read| read.board.as_ref());
            let mut names = vec!["All epics".to_owned()];
            let mut ids = vec![None];
            let finished = match read {
                Some(board) if board.has_testing() => "built",
                _ => "done",
            };
            for epic in read.iter().flat_map(|board| &board.epics) {
                names.push(format!(
                    "{} ({} of {} {finished})",
                    shorten(&epic.title, EPIC_NAME_CHARS),
                    epic.done,
                    epic.total
                ));
                ids.push(Some(epic.id.clone()));
            }
            let selected = ids.iter().position(|id| *id == state.epic).unwrap_or(0);
            if read.is_some() && selected == 0 {
                state.epic = None;
            }
            (names, ids, selected)
        };
        board.epics.set_visible(ids.len() > 1);
        board.epics_syncing.set(true);
        let names = names.iter().map(String::as_str).collect::<Vec<_>>();
        board.epics.set_model(Some(&gtk::StringList::new(&names)));
        board.epic_ids.replace(ids);
        board.epics.set_selected(selected as u32);
        board.epics_syncing.set(false);
    }

    /// Draws the board when anything on it changed.
    fn render_board(&self) {
        let root = self.board.state.borrow().root.clone();
        self.make_session_tasks(&root);
        self.render_tasks();
        self.sync_task_page();
    }

    fn render_tasks(&self) {
        let (view, warning) = {
            let state = self.board.state.borrow();
            let boards = self.read_boards.borrow();
            let read = boards.get(&state.root);
            self.board
                .spinner
                .set_visible(read.is_some_and(|read| read.is_loading));
            let error = read.and_then(|read| read.error.as_ref());
            let Some((read, board)) = read.and_then(|read| Some((read, read.board.as_ref()?)))
            else {
                let (title, description) = match error {
                    Some(error) => ("Could Not Read the Tasks", error.clone()),
                    None => ("Reading Tasks…", String::new()),
                };
                self.board.message.set_title(title);
                self.board
                    .message
                    .set_description(Some(&glib::markup_escape_text(&description)));
                self.board.views.set_visible_child_name("message");
                clear(&self.board.questions);
                self.board.loose_sessions.set_visible(false);
                return;
            };
            // An old board is better than none, but it has to say that it is old.
            let warning = error.map(|error| format!("Read the tasks again\n{error}"));
            (self.board_view(read, board, &state), warning)
        };
        set_class(&self.board.refresh, "error", warning.is_some());
        self.board
            .refresh
            .set_tooltip_text(Some(warning.as_deref().unwrap_or("Read the tasks again")));
        self.board.views.set_visible_child_name("columns");
        if self.board.state.borrow().drawn.as_ref() == Some(&view) {
            return;
        }
        self.draw_board(&view);
        self.board.state.borrow_mut().drawn = Some(view);
    }

    fn board_view(&self, read: &ReadBoard, board: &Board, state: &BoardState) -> View {
        let BoardStandings {
            sessions,
            mut asks,
            questions,
            loose_sessions,
            standings,
            mut pull_requests,
        } = self.board_standings(board, &state.root);
        let opened = state.opened.as_deref().and_then(|id| board.task(id));
        // Without neighbours there is nothing to tell apart.
        let has_linked = opened.is_some_and(|opened| {
            !board.directly_after(&opened.id).is_empty()
                || opened.needs.iter().any(|need| board.task(need).is_some())
        });
        let mut counts = vec![0; Filter::ALL.len()];
        let mut columns = Vec::<ColumnView>::new();
        for (column, cards) in board.cards(state.epic.as_deref(), &standings) {
            for card in &cards {
                if let Some(filter) = Filter::of(&card.whose_move) {
                    counts[filter as usize] += 1;
                }
            }
            let mut cards = cards
                .into_iter()
                .filter(|card| {
                    state
                        .filter
                        .is_none_or(|filter| Filter::of(&card.whose_move) == Some(filter))
                })
                .map(|card| CardView {
                    relation: opened
                        .map(|opened| relation(board, opened, &card.id))
                        .filter(|relation| has_linked || *relation == Relation::Opened),
                    pull_requests: pull_requests.get(&card.id).cloned().unwrap_or_default(),
                    card,
                    is_session: read.system.is_none(),
                    can_close: read.system.is_none() && column.kind != ColumnKind::Done,
                })
                .collect::<Vec<_>>();
            // Bring what belongs to the opened card in sight, but leave the
            // column it was clicked in as it is.
            if opened.is_some_and(|opened| opened.status != column.status) {
                cards.sort_by_key(|card| {
                    !matches!(card.relation, Some(Relation::Before | Relation::After))
                });
            } else if state.is_lifted {
                cards.sort_by_key(|card| card.relation != Some(Relation::Opened));
            }
            let total = cards.len();
            let is_folded =
                (column.kind == ColumnKind::Done).then(|| self.board.is_done_folded.get());
            let hidden = if is_folded == Some(true) {
                cards.clear();
                0
            } else if state.unfolded.contains(&column.status) {
                0
            } else {
                total.saturating_sub(FIRST_CARDS)
            };
            cards.truncate(total - hidden);
            // A ticket system can have several states for work that has started.
            let starts_sessions = column.kind == ColumnKind::Started
                && !columns.iter().any(|column| column.starts_sessions);
            columns.push(ColumnView {
                status: column.status.clone(),
                title: column.title.clone(),
                total,
                cards,
                hidden,
                starts_sessions,
                is_folded,
            });
        }
        let detail = opened.map(|task| {
            let own = sessions.get(&task.id).cloned().unwrap_or_default();
            let whose_move =
                board.whose_move(task, standings.get(&task.id).map_or(&[][..], Vec::as_slice));
            let known = known_conversations(&self.sessions.borrow());
            let past = read
                .past
                .get(&task.id)
                .into_iter()
                .flatten()
                .filter(|past| !known.contains(&past.conversation_id))
                .cloned()
                .collect::<Vec<_>>();
            let after = board.directly_after(&task.id);
            DetailView {
                id: task.id.clone(),
                title: task.title.clone(),
                is_session: read.system.is_none(),
                caption: read
                    .system
                    .as_ref()
                    // The ID of a session tells a reader nothing.
                    .map(|_| &task.id)
                    .into_iter()
                    .chain([column_title(board, task)])
                    .chain(&task.facts)
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(" · "),
                link: read.system.as_ref().and_then(|system| {
                    Some((system.url(&task.id)?, format!("Open in {}", system.name())))
                }),
                pull_requests: pull_requests.remove(&task.id).unwrap_or_default(),
                description: task.description.trim().to_owned(),
                notes: task.notes.trim().to_owned(),
                before: task
                    .needs
                    .iter()
                    .filter(|need| board.title(need) != need.as_str())
                    .map(|need| {
                        let title = board.title(need);
                        Before {
                            id: need.clone(),
                            // What is built may still have to pass its test.
                            title: match board.task(need) {
                                Some(before) if board.is_in_testing(before) => {
                                    format!("{title} ({})", column_title(board, before))
                                }
                                _ => title.to_owned(),
                            },
                            is_open: board.open_needs(&task.id).contains(&need.as_str()),
                        }
                    })
                    .collect(),
                further: board
                    .holds_up(&task.id)
                    .saturating_sub(after.len().min(LISTED_AFTER)),
                after: after
                    .into_iter()
                    .take(LISTED_AFTER)
                    .map(|id| (id.to_owned(), board.title(id).to_owned()))
                    .collect(),
                // What an agent did before is a better start than a new one.
                can_start: own.is_empty()
                    && !board.is_with_others(task)
                    && board.open_needs(&task.id).is_empty()
                    && whose_move != Move::Done
                    && (whose_move == Move::CanStart || past.is_empty()),
                past,
                asks: asks.remove(&task.id).unwrap_or_default(),
                sessions: own,
                whose_move,
            }
        });
        View {
            is_sessions: read.system.is_none(),
            columns,
            counts,
            filter: state.filter.map(|filter| filter as usize),
            questions,
            loose_sessions,
            detail,
        }
    }

    /// What the project's sessions and pull requests say about its tasks.
    fn board_standings(&self, board: &Board, root: &str) -> BoardStandings {
        let facts = self.queue_facts();
        let sessions = self.sessions.borrow();
        let mut by_task = HashMap::<String, Vec<TaskSession>>::new();
        let mut questions = Vec::new();
        let mut loose_sessions = Vec::new();
        let mut asks = HashMap::<String, Vec<TaskAsk>>::new();
        let mut standings = HashMap::<String, Vec<Standing>>::new();
        let mut pull_requests = HashMap::<String, Vec<PrLink>>::new();
        let boards = self.read_boards.borrow();
        let on_github = boards.get(root).map(|read| &read.github);
        let in_azure = self.session_pr_cache.borrow();
        let facts_of = |record: &SessionRecord| facts.get(&record.id).copied().unwrap_or_default();
        for record in project_agents(&sessions, root) {
            let facts = facts_of(record);
            let own_task = task_of_session(board, record);
            for ask in board_asks(record, facts) {
                let mut tasks = tasks_of_ask(board, ask).collect::<BTreeSet<_>>();
                if tasks.is_empty() {
                    tasks.extend(own_task);
                }
                if tasks.is_empty() {
                    questions.push(LooseQuestion {
                        session_id: record.id.clone(),
                        ask_id: ask.id.clone(),
                        name: record.name.clone(),
                        text: ask.title.clone(),
                    });
                }
                for task in tasks {
                    asks.entry(task.to_owned()).or_default().push(TaskAsk {
                        session_id: record.id.clone(),
                        name: record.name.clone(),
                        ask: ask.clone(),
                    });
                }
            }
            let session = TaskSession {
                id: record.id.clone(),
                name: record.name.clone(),
                standing: standing(record, facts),
                is_parked: record.is_parked(),
                pull_request: in_azure.get(&record.id).map(PrLink::from).or_else(|| {
                    let conversation = record.conversation_id.as_ref()?;
                    on_github?.get(conversation).cloned()
                }),
            };
            if let Some(task) = own_task {
                pull_requests
                    .entry(task.to_owned())
                    .or_default()
                    .extend(session.pull_request.clone());
                standings
                    .entry(task.to_owned())
                    .or_default()
                    .push(standing_besides_asks(record, facts));
                by_task.entry(task.to_owned()).or_default().push(session);
            } else if !record.is_parked() {
                let started = sessions
                    .values()
                    .map(|session| &session.record)
                    .filter(|other| other.started_by.as_ref() == Some(&record.id))
                    .map(|started| QueueGroup::of(started, facts_of(started)))
                    .collect::<Vec<_>>();
                loose_sessions.push(LooseSession {
                    session,
                    is_manager: record.always_on || !started.is_empty(),
                    started: started_ui::started_summary(started),
                });
            }
        }
        loose_sessions.sort_by_key(|loose| !loose.is_manager);
        for asks in asks.values_mut() {
            asks.sort_by_key(|ask| ask.ask.at);
        }
        for (task, asks) in &asks {
            // The first one stands on the card, with how many more there are.
            let Some(first) = asks.first() else {
                continue;
            };
            let title = &first.ask.title;
            let standing = Standing::Asks(match asks.len() {
                1 => title.clone(),
                count => format!("{title} (and {} more)", count - 1),
            });
            let standings = standings.entry(task.clone()).or_default();
            standings.insert(0, standing);
        }
        for (task, standing) in self.pull_request_standings(board, root) {
            standings.entry(task).or_default().push(standing);
        }
        for (task, link) in self.ticket_pull_requests(board, root) {
            pull_requests.entry(task).or_default().push(link);
        }
        // The card of a closed session has the ID of its conversation.
        for (conversation, link) in on_github.into_iter().flatten() {
            if board.task(conversation).is_some() {
                pull_requests
                    .entry(conversation.clone())
                    .or_default()
                    .push(link.clone());
            }
        }
        for links in pull_requests.values_mut() {
            tidy_pull_requests(links);
        }
        BoardStandings {
            sessions: by_task,
            questions,
            loose_sessions,
            asks,
            standings,
            pull_requests,
        }
    }

    /// The open pull requests that the ticket system ties to a task, also when
    /// no session works on it any more.
    fn ticket_pull_requests(&self, board: &Board, root: &str) -> Vec<(String, PrLink)> {
        let cache = self.pr_context_cache.borrow();
        cache
            .get(&azure_ui::pr_cache_key(Path::new(root)))
            .into_iter()
            .flat_map(|context| &context.pull_requests)
            .flat_map(|item| {
                let link = PrLink::from(&item.pull_request);
                board
                    .tasks_of_pull_request(link.id)
                    .map(move |task| (task.to_owned(), link.clone()))
            })
            .collect()
    }

    /// What the user's own open pull requests say about the tasks they are for.
    fn pull_request_standings(&self, board: &Board, root: &str) -> Vec<(String, Standing)> {
        let cache = self.pr_context_cache.borrow();
        let root = Path::new(root);
        let Some(context) = cache.get(&azure_ui::pr_cache_key(root)) else {
            return Vec::new();
        };
        let mut standings = Vec::new();
        for item in &context.pull_requests {
            let pull_request = &item.pull_request;
            let has_unseen_review =
                self.pr_attention(root, pull_request.id) == Some(PrAttention::Review);
            let Some(standing) = pull_request_standing(pull_request, has_unseen_review) else {
                continue;
            };
            for task in board.tasks_of_pull_request(pull_request.id) {
                standings.push((task.to_owned(), standing.clone()));
            }
        }
        standings
    }

    fn draw_board(&self, view: &View) {
        let board = &self.board;
        for (index, (filter, button, count)) in board.filters.iter().enumerate() {
            count.set_text(&view.counts[index].to_string());
            button.set_active(view.filter == Some(index));
            // A session exists once it has started.
            button.set_visible(!view.is_sessions || *filter != Filter::CanStart);
        }
        clear(&board.questions);
        for question in &view.questions {
            board.questions.append(&self.board_question(question));
        }
        self.fill_loose_sessions(&view.loose_sessions);
        let opened = view.detail.as_ref().map(|detail| detail.id.as_str());
        // Only when the card opens: after that the user scrolls.
        let is_new = {
            let state = board.state.borrow();
            let before = state.drawn.as_ref().and_then(|view| view.detail.as_ref());
            opened != before.map(|detail| detail.id.as_str())
        };
        let scrolled = scroll_positions(&board.columns);
        clear(&board.columns);
        for column in &view.columns {
            let widget = self.board_column(column);
            let position = scrolled.get(&column.status).copied();
            if let (Some(position), Some(scroll)) = (position, column_scroll(&widget)) {
                // The new cards have no height before the next frame.
                glib::idle_add_local_once(move || scroll.vadjustment().set_value(position));
            }
            board.columns.append(&widget);
            let has_opened = || {
                let mut cards = column.cards.iter();
                cards.any(|card| Some(card.card.id.as_str()) == opened)
            };
            if is_new && has_opened() {
                let viewport = board.viewport();
                glib::idle_add_local_once(move || {
                    if let Some(viewport) = viewport {
                        viewport.scroll_to(&widget, None);
                    }
                });
            }
        }
        clear(&board.detail_content);
        if let Some(detail) = &view.detail {
            self.fill_board_detail(detail);
        }
    }

    fn board_question(&self, question: &LooseQuestion) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class("board-question");
        let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text.set_hexpand(true);
        text.append(&wrapped(&question.text, &[]));
        text.append(&wrapped(
            &format!("{} asks", question.name),
            &["caption", "dim-label"],
        ));
        row.append(&text);
        row.append(&self.answer_button(&question.session_id, &question.ask_id));
        row
    }

    /// Shows the running sessions that have no card, above the columns.
    fn fill_loose_sessions(&self, sessions: &[LooseSession]) {
        let row = &self.board.loose_sessions;
        while let Some(child) = row.first_child() {
            row.remove(&child);
        }
        row.set_visible(!sessions.is_empty());
        if sessions.is_empty() {
            return;
        }
        let heading = gtk::Label::new(Some("Without a task"));
        heading.add_css_class("heading");
        heading.add_css_class("dim-label");
        row.append(&heading);
        for loose in sessions {
            row.append(&self.loose_session_button(loose));
        }
    }

    /// A session without a card. It goes to the session, as there is no card to open.
    fn loose_session_button(&self, loose: &LooseSession) -> gtk::Widget {
        let line = loose_session_line(loose);
        let lines = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (text, classes) in [
            (&loose.session.name, &["body"][..]),
            (&line, &["caption", "board-move"]),
        ] {
            let label = gtk::Label::new(Some(text));
            label.set_xalign(0.0);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.set_max_width_chars(LOOSE_SESSION_CHARS);
            label.set_css_classes(classes);
            lines.append(&label);
        }
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        content.append(&lines);
        let button = gtk::Button::builder()
            .child(&content)
            .tooltip_text(format!(
                "{}\n{line}\nGo to this session",
                loose.session.name
            ))
            .build();
        button.add_css_class("board-card");
        button.add_css_class(standing_color(&loose.session.standing).css_class());
        let workspace = self.clone();
        let id = loose.session.id.clone();
        button.connect_clicked(move |_| {
            workspace.show_session(&id);
        });
        let Some(link) = &loose.session.pull_request else {
            return button.upcast();
        };
        let frame = gtk::Overlay::builder().child(&button).build();
        self.lay_pull_requests_over(&frame, &content, std::slice::from_ref(link), false);
        frame.upcast()
    }

    /// Puts the links of a card on top of it, as a button cannot hold another
    /// one. They come after what is in `content`, which keeps room for them.
    fn lay_pull_requests_over(
        &self,
        card: &gtk::Overlay,
        content: &gtk::Box,
        links: &[PrLink],
        is_dimmed: bool,
    ) {
        let list = gtk::Box::new(gtk::Orientation::Vertical, 4);
        for link in links {
            let button = self.pull_request_button(link);
            for class in ["flat", "accent", "caption", "board-pr"] {
                button.add_css_class(class);
            }
            button.add_css_class(if link.is_own {
                "pr-own"
            } else {
                "pr-of-others"
            });
            set_class(&button, "pr-in-review", link.stage == PrStage::InReview);
            set_class(&button, "board-dimmed", is_dimmed);
            list.append(&button);
        }
        let room = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&room);
        let size = gtk::SizeGroup::new(gtk::SizeGroupMode::Both);
        size.add_widget(&room);
        size.add_widget(&list);
        // The padding of the card, which must not count for the room in it.
        let place = gtk::Box::new(gtk::Orientation::Vertical, 0);
        place.add_css_class("board-pr-place");
        place.append(&list);
        if content.orientation() == gtk::Orientation::Vertical {
            place.set_halign(gtk::Align::Start);
            place.set_valign(gtk::Align::End);
        } else {
            place.set_halign(gtk::Align::End);
            place.set_valign(gtk::Align::Center);
        }
        card.add_overlay(&place);
    }

    /// Opens a pull request in the browser.
    fn pull_request_button(&self, link: &PrLink) -> gtk::Button {
        let button = gtk::Button::builder()
            .label(link.label())
            .tooltip_text(format!("Open {}: {}", link.label(), link.title))
            .halign(gtk::Align::Start)
            .build();
        let workspace = self.clone();
        let (id, url) = (link.id, link.url.clone());
        button.connect_clicked(move |_| {
            let root = workspace.board.state.borrow().root.clone();
            workspace.open_pull_request(Path::new(&root), id, &url);
        });
        button
    }

    /// Goes to an ask in its session.
    fn answer_button(&self, session_id: &str, ask_id: &str) -> gtk::Button {
        let button = gtk::Button::builder()
            .label("Answer")
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("suggested-action");
        let workspace = self.clone();
        let (session_id, ask_id) = (session_id.to_owned(), ask_id.to_owned());
        button.connect_clicked(move |_| workspace.show_ask(&session_id, &ask_id));
        button
    }

    /// An ask about the opened task, with its context.
    fn task_ask(&self, asks: &TaskAsk) -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
        row.add_css_class("board-question");
        row.add_css_class(Filter::Yours.css_class());
        row.append(&wrapped(&asks.ask.title, &["board-move"]));
        row.append(&wrapped(
            &format!("{} asks", asks.name),
            &["caption", "dim-label"],
        ));
        for part in self.ask_context_widgets(&asks.session_id, &asks.ask) {
            row.append(&part);
        }
        let answer = self.answer_button(&asks.session_id, &asks.ask.id);
        answer.set_halign(gtk::Align::Start);
        row.append(&answer);
        row
    }

    /// Goes to a session, which takes the board's place.
    fn session_button(&self, label: &str, session_id: &str, is_suggested: bool) -> gtk::Button {
        let button = gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build();
        if is_suggested {
            button.add_css_class("suggested-action");
        }
        let workspace = self.clone();
        let session_id = session_id.to_owned();
        button.connect_clicked(move |_| {
            workspace.show_session(&session_id);
        });
        button
    }

    /// Closes a session, with the same questions first as everywhere else.
    fn connect_close(&self, button: &gtk::Button, session_id: &str) {
        let workspace = self.clone();
        let session_id = session_id.to_owned();
        button.connect_clicked(move |_| workspace.close_session(&session_id));
    }

    fn board_column(&self, column: &ColumnView) -> gtk::Box {
        if column.is_folded == Some(true) {
            return folded_column(column);
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.set_widget_name(&column.status);
        content.set_size_request(COLUMN_WIDTH, -1);
        content.set_hexpand(true);
        content.add_css_class("board-column");
        let heading = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        heading.add_css_class("board-heading");
        heading.append(&wrapped(
            &format!("{} {}", column.title, column.total),
            &["heading", "dim-label"],
        ));
        if column.starts_sessions {
            let start = self.launch_button(&self.board.state.borrow().root);
            start.set_tooltip_text(Some("Start a session in this project"));
            heading.append(&start);
        }
        if column.is_folded.is_some() {
            let fold = gtk::Button::builder()
                .icon_name("pan-end-symbolic")
                .tooltip_text(format!("Hide {}", column.title))
                .valign(gtk::Align::Center)
                .action_name(format!("win.{TOGGLE_DONE_ACTION}"))
                .build();
            fold.add_css_class("flat");
            heading.append(&fold);
        }
        content.append(&heading);
        let cards = gtk::Box::new(gtk::Orientation::Vertical, 6);
        for card in &column.cards {
            cards.append(&self.board_card(card));
        }
        if column.hidden > 0 {
            let more = gtk::Button::with_label(&format!("Show {} more", column.hidden));
            more.add_css_class("flat");
            let workspace = self.clone();
            let status = column.status.clone();
            more.connect_clicked(move |_| {
                workspace
                    .board
                    .state
                    .borrow_mut()
                    .unfolded
                    .insert(status.clone());
                workspace.render_board();
            });
            cards.append(&more);
        }
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&cards)
            .build();
        content.append(&scroll);
        content
    }

    fn board_card(&self, view: &CardView) -> gtk::Widget {
        let card = &view.card;
        let content = gtk::Box::new(gtk::Orientation::Vertical, 3);
        let mark = match view.relation {
            Some(Relation::Before) => Some("Before this"),
            Some(Relation::After) => Some("After this"),
            Some(Relation::Opened | Relation::Other) | None => None,
        };
        if let Some(mark) = mark {
            content.append(&wrapped(mark, &["caption-heading"]));
        }
        let title = wrapped(&card.title, &["body"]);
        title.set_lines(CARD_TITLE_LINES);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        if view.can_close {
            title.set_margin_end(CARD_CLOSE_WIDTH);
        }
        content.append(&title);
        if let Some(line) = move_line(&card.whose_move) {
            content.append(&wrapped(&line, &["caption", "board-move"]));
        }
        if card.holds_up > 0 {
            content.append(&wrapped(
                &holds_up_line(card.holds_up),
                &["caption", "dim-label"],
            ));
        }
        let button = gtk::Button::builder()
            .child(&content)
            .tooltip_text(if view.is_session {
                card.title.clone()
            } else {
                format!("{}\n{}", card.id, card.title)
            })
            .build();
        button.add_css_class("board-card");
        if let Some(filter) = Filter::of(&card.whose_move) {
            button.add_css_class(filter.css_class());
        }
        match view.relation {
            Some(Relation::Other) => button.add_css_class("board-dimmed"),
            Some(_) => button.add_css_class("board-linked"),
            None => {}
        }
        let is_opened = view.relation == Some(Relation::Opened);
        let workspace = self.clone();
        let id = card.id.clone();
        button.connect_clicked(move |_| {
            // With another page in front, the click brings the card back.
            let closes = is_opened && workspace.task_page_is_in_view();
            workspace.board.state.borrow_mut().clicked = Some(id.clone());
            workspace.open_card((!closes).then(|| id.clone()), false);
        });
        if !view.can_close && view.pull_requests.is_empty() {
            return button.upcast();
        }
        let frame = gtk::Overlay::builder().child(&button).build();
        if !view.pull_requests.is_empty() {
            let is_dimmed = view.relation == Some(Relation::Other);
            self.lay_pull_requests_over(&frame, &content, &view.pull_requests, is_dimmed);
        }
        if !view.can_close {
            return frame.upcast();
        }
        // Over the card and not in it, as a button cannot hold another one.
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Close session")
            .halign(gtk::Align::End)
            .valign(gtk::Align::Start)
            .build();
        close.add_css_class("flat");
        close.add_css_class("board-close");
        self.connect_close(&close, &card.id);
        frame.add_css_class("board-session");
        frame.add_overlay(&close);
        frame.upcast()
    }

    /// Opens a card in the right sidebar, or closes the opened one.
    fn open_card(&self, id: Option<String>, is_lifted: bool) {
        let is_opening = id.is_some();
        {
            let mut state = self.board.state.borrow_mut();
            state.opened = id;
            state.is_lifted = is_lifted;
            state.follows = None;
        }
        self.board.detail.vadjustment().set_value(0.0);
        // Leave the card's click before the cards are replaced.
        let workspace = self.clone();
        glib::idle_add_local_once(move || {
            workspace.render_board();
            if is_opening && workspace.has_opened_card() {
                workspace.show_task_page();
            }
        });
    }

    /// Goes to the session on a card. Without one the card is open afterwards,
    /// with what there is to do about it.
    fn go_to_card_session(&self, id: &str) {
        let session = {
            let state = self.board.state.borrow();
            let boards = self.read_boards.borrow();
            let board = boards.get(&state.root).and_then(|read| read.board.as_ref());
            board.and_then(|board| {
                let standings = self.board_standings(board, &state.root);
                Some(session_to_open(standings.sessions.get(id)?)?.id.clone())
            })
        };
        if session.is_some_and(|session| self.show_session(&session)) {
            return;
        }
        let is_open = self.board.state.borrow().opened.as_deref() == Some(id);
        if !is_open || !self.task_page_is_in_view() {
            self.open_card(Some(id.to_owned()), false);
        }
    }

    fn fill_board_detail(&self, detail: &DetailView) {
        let content = &self.board.detail_content;
        let title = wrapped(&detail.title, &["title-4"]);
        title.set_selectable(true);
        let top = gtk::Box::new(gtk::Orientation::Vertical, 2);
        top.append(&title);
        top.append(&wrapped(&detail.caption, &["caption", "dim-label"]));
        let links = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(6)
            .margin_top(4)
            .build();
        if let Some((url, label)) = &detail.link {
            let link = gtk::Button::builder()
                .label(label)
                .tooltip_text(url)
                .build();
            let workspace = self.clone();
            let url = url.clone();
            link.connect_clicked(move |_| workspace.open_pr_link(&url));
            links.append(&link);
        }
        for link in &detail.pull_requests {
            links.append(&self.pull_request_button(link));
        }
        if links.first_child().is_some() {
            top.append(&links);
        }
        content.append(&top);

        for asks in &detail.asks {
            content.append(&self.task_ask(asks));
        }
        // An ask says whose move it is already.
        let line = move_line(&detail.whose_move).filter(|_| detail.asks.is_empty());
        if let Some(line) = line {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 8);
            row.add_css_class("board-question");
            if let Some(filter) = Filter::of(&detail.whose_move) {
                row.add_css_class(filter.css_class());
            }
            row.append(&wrapped(&line, &["board-move"]));
            let asks = detail
                .sessions
                .iter()
                .find(|session| matches!(session.standing, Standing::Asks(_)));
            if let Some(session) = asks {
                let answer = self.session_button("Answer", &session.id, true);
                answer.set_halign(gtk::Align::Start);
                row.append(&answer);
            } else if detail.can_start {
                row.append(&self.start_task_button(detail));
            }
            content.append(&row);
        }

        if !detail.sessions.is_empty() || !detail.past.is_empty() {
            let section = section(if detail.is_session {
                "Session"
            } else {
                "Sessions"
            });
            for session in &detail.sessions {
                let row = session_row(&session.name, &standing_line(session));
                row.append(&self.session_button("Open", &session.id, false));
                let close = gtk::Button::builder()
                    .label("Close")
                    .tooltip_text("Close session")
                    .valign(gtk::Align::Center)
                    .build();
                self.connect_close(&close, &session.id);
                row.append(&close);
                section.append(&row);
            }
            for past in &detail.past {
                section.append(&self.past_session_row(past));
            }
            content.append(&section);
        }
        if !detail.before.is_empty() {
            let section = section("Before this");
            for before in &detail.before {
                section.append(&self.task_link(&before.id, &before.title, !before.is_open));
            }
            content.append(&section);
        }
        let after = detail.after.len() + detail.further;
        if after > 0 {
            let section = section(&format!(
                "After this: {after} {}",
                if after == 1 { "task" } else { "tasks" }
            ));
            for (id, title) in &detail.after {
                section.append(&self.task_link(id, title, false));
            }
            if detail.further > 0 {
                section.append(&wrapped(
                    &format!("and {} more", detail.further),
                    &["caption", "dim-label"],
                ));
            }
            content.append(&section);
        }
        if !detail.notes.is_empty() {
            let section = section(if detail.is_session {
                "Last message"
            } else {
                "Notes"
            });
            if detail.is_session {
                let workspace = self.clone();
                section.append(&reader_ui::message_widget(&detail.notes, move |href| {
                    workspace.open_pr_link(href);
                }));
            } else {
                let text = wrapped(&detail.notes, &[]);
                text.set_selectable(true);
                section.append(&text);
            }
            content.append(&section);
        }
        if !detail.description.is_empty() {
            let section = section(if detail.is_session {
                "First prompt"
            } else {
                "Description"
            });
            let text = wrapped(&detail.description, &[]);
            text.set_selectable(true);
            section.append(&text);
            content.append(&section);
        }
    }

    fn task_link(&self, id: &str, title: &str, is_done: bool) -> gtk::Button {
        let label = wrapped(title, &["body"]);
        label.set_hexpand(true);
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon = gtk::Image::from_icon_name(if is_done {
            "object-select-symbolic"
        } else {
            "radio-symbolic"
        });
        icon.set_valign(gtk::Align::Start);
        icon.add_css_class(if is_done { "success" } else { "dim-label" });
        content.append(&icon);
        content.append(&label);
        let button = gtk::Button::builder()
            .child(&content)
            .tooltip_text(id)
            .build();
        button.add_css_class("flat");
        button.add_css_class("board-link");
        let workspace = self.clone();
        let id = id.to_owned();
        button.connect_clicked(move |_| {
            // An epic has no card, and neither has a task outside the board.
            let (has_card, url) = {
                let state = workspace.board.state.borrow();
                let boards = workspace.read_boards.borrow();
                let Some(read) = boards.get(&state.root) else {
                    return;
                };
                let board = read.board.as_ref();
                (
                    board.is_some_and(|board| board.task(&id).is_some()),
                    read.system.as_ref().and_then(|system| system.url(&id)),
                )
            };
            if has_card {
                workspace.open_card(Some(id.clone()), true);
            } else if let Some(url) = url {
                workspace.open_pr_link(&url);
            }
        });
        button
    }

    fn past_session_row(&self, past: &PastSession) -> gtk::Box {
        let when = agents_ui::local_time(past.last_seen_at)
            .map(|time| agents_ui::format_time(&time, "%-d %B"))
            .unwrap_or_default();
        let row = session_row(&past.name, &format!("closed, last used {when}"));
        let resume = gtk::Button::builder()
            .label("Resume")
            .valign(gtk::Align::Center)
            .build();
        let workspace = self.clone();
        let past = past.clone();
        resume.connect_clicked(move |button| {
            // Reading the log takes a moment, and a second click would start a second one.
            button.set_sensitive(false);
            workspace.restore_conversation(past.provider, past.conversation_id.clone());
        });
        row.append(&resume);
        row
    }

    fn start_task_button(&self, detail: &DetailView) -> gtk::Button {
        let button = gtk::Button::builder()
            .label("Start Agent")
            .tooltip_text("Start Claude on this task with default settings")
            .halign(gtk::Align::Start)
            .build();
        let workspace = self.clone();
        let (id, title) = (detail.id.clone(), detail.title.clone());
        button.connect_clicked(move |button| {
            let (root, prompt) = {
                let state = workspace.board.state.borrow();
                let boards = workspace.read_boards.borrow();
                let read = boards.get(&state.root);
                let Some(system) = read.and_then(|read| read.system.as_ref()) else {
                    return;
                };
                (
                    PathBuf::from(&state.root),
                    start_prompt(system, &id, &title),
                )
            };
            button.set_sensitive(false);
            workspace.launch_controlled(
                CreateSessionParams {
                    kind: SessionKind::Claude,
                    command: None,
                    args: Vec::new(),
                    cwd: Some(root.clone()),
                    // The id in the name is what ties the session to the task.
                    name: Some(format!("{id} {}", shorten(&title, 60))),
                    project_root: Some(root.clone()),
                    worktree_path: Some(root),
                    initial_input: Some(prompt),
                    independent: false,
                },
                None,
            );
        });
        button
    }
}

/// A column as a strip with its name and count, which shows its cards again.
fn folded_column(column: &ColumnView) -> gtk::Box {
    let text = gtk::Box::new(gtk::Orientation::Vertical, 4);
    text.add_css_class("dim-label");
    text.set_valign(gtk::Align::Start);
    text.append(&gtk::Image::from_icon_name("pan-start-symbolic"));
    for line in [&column.title, &column.total.to_string()] {
        let label = gtk::Label::new(Some(line));
        label.add_css_class("heading");
        text.append(&label);
    }
    let button = gtk::Button::builder()
        .child(&text)
        .tooltip_text(format!("Show {}", column.title))
        .vexpand(true)
        .action_name(format!("win.{TOGGLE_DONE_ACTION}"))
        .build();
    button.add_css_class("flat");
    let strip = gtk::Box::new(gtk::Orientation::Vertical, 0);
    strip.set_widget_name(&column.status);
    strip.add_css_class("board-column");
    strip.add_css_class("board-folded");
    strip.append(&button);
    strip
}

/// The first prompt of an agent that is started on a task.
fn start_prompt(system: &TicketSystem, id: &str, title: &str) -> String {
    format!(
        "Work on task {id} of this project: \"{title}\". Read it first with `{}`, and follow the project's own rules for tasks.",
        system.read_command(id)
    )
}

fn relation(board: &Board, opened: &board::Task, id: &str) -> Relation {
    if opened.id == id {
        Relation::Opened
    } else if opened.needs.iter().any(|need| need == id) {
        Relation::Before
    } else if board.directly_after(&opened.id).contains(&id) {
        Relation::After
    } else {
        Relation::Other
    }
}

/// The asks of a session that show on the board. One the user parked is quiet in
/// the queue, but the board is about the task.
fn board_asks(record: &SessionRecord, facts: QueueFacts) -> impl Iterator<Item = &Ask> + '_ {
    let facts = QueueFacts {
        park_over: true,
        ..facts
    };
    asks_ui::user_asks(record, facts)
}

/// The tickets an ask names that are on this board. Agents write an ID as the
/// ticket system shows it, such as `#1234` or `AB#1234`.
fn tasks_of_ask<'a>(board: &'a Board, ask: &'a Ask) -> impl Iterator<Item = &'a str> {
    ask.context.tickets.iter().filter_map(|ticket| {
        let id = ticket.trim_start_matches("AB").trim_start_matches('#');
        [ticket.as_str(), id]
            .into_iter()
            .find_map(|id| board.task(id))
            .map(|task| task.id.as_str())
    })
}

/// How the session stands, with what it asks before what it does.
fn standing(record: &SessionRecord, facts: QueueFacts) -> Standing {
    board_asks(record, facts).next().map_or_else(
        || standing_besides_asks(record, facts),
        |ask| Standing::Asks(ask.title.clone()),
    )
}

/// What the session says about its task, apart from what it asks the user: an
/// ask can be about other tasks.
fn standing_besides_asks(record: &SessionRecord, facts: QueueFacts) -> Standing {
    if let Some(ask) = asks_ui::manager_asks(record, facts).next() {
        return Standing::Waits(Some(format!("its manager, about: {}", ask.title)));
    }
    if record.is_parked() {
        let mark = record.turn_mark.as_ref().filter(|mark| mark.on_others);
        return match mark {
            Some(mark) => Standing::Waits(wait_reason(mark)),
            None if record.done_at.is_some() => Standing::Finished,
            None => Standing::Rests,
        };
    }
    if record.state == SessionState::Waiting {
        return Standing::Asks("answer in its session".to_owned());
    }
    if matches!(
        record.state,
        SessionState::Busy | SessionState::Running | SessionState::Reconnecting
    ) {
        return Standing::Works;
    }
    if QueueGroup::of(record, facts) == QueueGroup::WaitingOnOthers {
        let mark = queue_ui::standing_mark(record, facts);
        return Standing::Waits(mark.and_then(wait_reason));
    }
    if turn_end_ui::is_done(record, facts) {
        Standing::Finished
    } else if record.always_on {
        Standing::AlwaysOn
    } else {
        Standing::Rests
    }
}

/// What an open pull request says about its task. A draft says nothing, as its
/// agent still works on it, and neither does the one of a colleague.
fn pull_request_standing(
    pull_request: &crate::azure::AzurePr,
    has_unseen_review: bool,
) -> Option<Standing> {
    let id = pull_request.id;
    let turn = queue_ui::PrTurn::of(pull_request, has_unseen_review);
    if !turn.is_own || !turn.is_open || pull_request.is_draft {
        return None;
    }
    let failed = pull_request.failed_builds.as_ref();
    Some(if turn.objections > 0 {
        Standing::NeedsUser(format!("a reviewer wants changes in PR {id}"))
    } else if has_unseen_review {
        Standing::NeedsUser(format!("there are new comments on PR {id}"))
    } else if failed.is_some_and(|failed| !failed.is_empty()) {
        Standing::NeedsUser(format!("the build of PR {id} failed"))
    } else if turn.approvals == 0 {
        Standing::Waits(Some(format!("review of PR {id}")))
    } else if pull_request.auto_completes {
        Standing::Waits(Some(format!("PR {id} to complete by itself")))
    } else {
        Standing::NeedsUser(format!("PR {id} is approved"))
    })
}

/// Each pull request once, those that are still open first.
fn tidy_pull_requests(links: &mut Vec<PrLink>) {
    let mut seen = HashSet::new();
    links.retain(|link| seen.insert(link.url.clone()));
    links.sort_by_key(|link| link.stage == PrStage::Merged);
}

fn column_title<'a>(board: &'a Board, task: &'a board::Task) -> &'a String {
    board
        .column(&task.status)
        .map_or(&task.status, |column| &column.title)
}

fn wait_reason(mark: &crate::persist::TurnMark) -> Option<String> {
    mark.report
        .as_ref()
        .and_then(|report| report.reason.clone())
}

fn standing_line(session: &TaskSession) -> String {
    let standing = match &session.standing {
        Standing::Asks(_) => "asks you something".to_owned(),
        Standing::Works => "working".to_owned(),
        // A pull request says this, never a session.
        Standing::NeedsUser(what) => what.clone(),
        Standing::Waits(Some(reason)) => format!("waits: {reason}"),
        Standing::Waits(None) => "waits on others".to_owned(),
        Standing::Finished => "done".to_owned(),
        Standing::Rests => "stopped".to_owned(),
        Standing::AlwaysOn => "always on".to_owned(),
    };
    if session.is_parked {
        format!("parked, {standing}")
    } else {
        standing
    }
}

/// Of the sessions on a task, the one that asks something, or else the first one
/// that is not parked.
fn session_to_open(sessions: &[TaskSession]) -> Option<&TaskSession> {
    sessions.iter().min_by_key(|session| {
        (
            !matches!(session.standing, Standing::Asks(_)),
            session.is_parked,
        )
    })
}

/// How a session without a card stands, and the agents it started. A manager at
/// rest says nothing of itself, as its agents tell more.
fn loose_session_line(loose: &LooseSession) -> String {
    let own = standing_line(&loose.session);
    match (&loose.started, &loose.session.standing) {
        (None, _) => own,
        (Some(started), Standing::Rests | Standing::AlwaysOn) => format!("agents: {started}"),
        (Some(started), _) => format!("{own} · agents: {started}"),
    }
}

/// The color of a session without a card, by whose move it is.
const fn standing_color(standing: &Standing) -> Filter {
    match standing {
        Standing::Asks(_) | Standing::NeedsUser(_) => Filter::Yours,
        Standing::Works => Filter::Working,
        Standing::Waits(_) | Standing::Finished | Standing::Rests | Standing::AlwaysOn => {
            Filter::Waiting
        }
    }
}

/// The line on a card that says whose move it is; a closed task has none.
fn move_line(whose_move: &Move) -> Option<String> {
    match whose_move {
        Move::Yours(what) if what.is_empty() => Some("Your turn".to_owned()),
        Move::Yours(what) => Some(format!("Your turn: {what}")),
        Move::Working => Some("An agent works on it".to_owned()),
        Move::CanStart => Some("Can start".to_owned()),
        Move::Waiting(why) => Some(why.clone()),
        Move::Done => None,
    }
}

/// The task a session works on: itself where the sessions are the tasks, and
/// else the one in its name or in its worktree's.
fn task_of_session<'a>(board: &'a Board, record: &SessionRecord) -> Option<&'a str> {
    if let Some(task) = board.task(&record.id) {
        return Some(&task.id);
    }
    board
        .task_in_name(&record.name)
        .or_else(|| board.task_in_name(&worktree_name(record)?))
}

/// The name of the session's worktree; the project's own checkout has none.
fn worktree_name(record: &SessionRecord) -> Option<std::borrow::Cow<'_, str>> {
    let path = record.worktree_path.as_ref()?;
    let is_own = Some(path) != record.project_root.as_ref();
    Some(path.file_name().filter(|_| is_own)?.to_string_lossy())
}

/// The session that this one waits for, while it does.
fn awaited_session(record: &SessionRecord, facts: QueueFacts) -> Option<String> {
    let mark = if record.is_parked() {
        record.turn_mark.as_ref().filter(|mark| mark.on_others)
    } else if QueueGroup::of(record, facts) == QueueGroup::WaitingOnOthers {
        queue_ui::standing_mark(record, facts)
    } else {
        None
    };
    mark?.report.as_ref()?.session_id.clone()
}

/// The project's agent sessions, in the order of the project list.
fn project_agents<'a>(
    sessions: &'a HashMap<String, SessionView>,
    root: &str,
) -> Vec<&'a SessionRecord> {
    let mut records = sessions
        .values()
        .map(|session| &session.record)
        .filter(|record| status_ui::is_agent(record.kind))
        .filter(|record| {
            let project = record.project_root.as_ref();
            project.is_some_and(|project| project.to_string_lossy() == root)
        })
        .collect::<Vec<_>>();
    records.sort_by_key(|record| record.position);
    records
}

fn known_conversations(sessions: &HashMap<String, SessionView>) -> HashSet<String> {
    sessions
        .values()
        .filter_map(|session| session.record.conversation_id.clone())
        .collect()
}

/// The task a closed conversation was about: the one in its name or title, in
/// its worktree or branch, or else the first one its first prompt names.
fn task_of_past<'a>(board: &'a Board, name: &str, session: &ProviderSession) -> Option<&'a str> {
    let directory = session
        .cwd
        .as_ref()
        .and_then(|cwd| cwd.file_name())
        .map(|name| name.to_string_lossy());
    [
        Some(name),
        session.custom_title.as_deref(),
        session.ai_title.as_deref(),
        directory.as_deref(),
        session.branch.as_deref(),
        session.first_prompt.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(|text| board.task_in_name(text))
}

fn holds_up_line(count: usize) -> String {
    format!("holds up {count}")
}

fn has_ticket_system(root: &str) -> bool {
    TicketSystem::of_project(Path::new(root)).is_some()
}

fn project_name(root: &str) -> String {
    agents_ui::agent_project_name(Path::new(root))
}

fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    // Otherwise a long title asks for a wide column.
    label.set_width_chars(1);
    label.set_max_width_chars(1);
    label.set_hexpand(true);
    label.set_halign(gtk::Align::Fill);
    for class in classes {
        label.add_css_class(class);
    }
    label
}

fn epic_note(text: &str) -> gtk::Label {
    let note = gtk::Label::new(Some(text));
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.set_max_width_chars(EPIC_NAME_CHARS as i32);
    note.add_css_class("dim-label");
    note
}

fn section(title: &str) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 4);
    section.append(&wrapped(title, &["heading", "dim-label"]));
    section
}

fn session_row(name: &str, line: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
    text.set_hexpand(true);
    text.append(&wrapped(name, &["body"]));
    text.append(&wrapped(line, &["caption", "dim-label"]));
    row.append(&text);
    row
}

fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, is_set: bool) {
    if is_set {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

fn children(container: &gtk::Widget) -> impl Iterator<Item = gtk::Widget> + use<> {
    std::iter::successors(container.first_child(), |child| child.next_sibling())
}

fn column_scroll(column: &gtk::Box) -> Option<gtk::ScrolledWindow> {
    column.last_child().and_downcast()
}

/// The cards of a column, in their order. A folded column shows none.
fn card_widgets(column: &gtk::Widget) -> Vec<gtk::Widget> {
    column
        .downcast_ref()
        .and_then(column_scroll)
        .and_then(|scroll| scroll.child().and_downcast::<gtk::Viewport>()?.child())
        .map(|cards| children(&cards).collect())
        .unwrap_or_default()
}

/// How far each column is scrolled, by its state.
fn scroll_positions(columns: &gtk::Box) -> HashMap<String, f64> {
    let mut positions = HashMap::new();
    let mut child = columns.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(column) = widget.downcast_ref::<gtk::Box>()
            && let Some(scroll) = column_scroll(column)
        {
            positions.insert(
                column.widget_name().to_string(),
                scroll.vadjustment().value(),
            );
        }
    }
    positions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_pull_request_waits_for_reviewers_until_it_needs_the_user() {
        let raw = serde_json::json!([{"pullRequestId": 7, "title": "Shop", "status": "active",
            "sourceRefName": "refs/heads/shop", "targetRefName": "refs/heads/main",
            "creationDate": "2026-12-01T10:00:00Z", "isDraft": false,
            "createdBy": {"displayName": "R", "uniqueName": "r@example.com"}, "reviewers": []}]);
        let reference = crate::azure::AzureRepoRef {
            org_url: "https://dev.azure.com/acme".to_owned(),
            project: "Web".to_owned(),
            repository: "shop".to_owned(),
        };
        let mut pr = crate::azure::normalize_active_prs(&reference, raw).remove(0);
        // A colleague's says nothing about the user's move.
        assert_eq!(pull_request_standing(&pr, false), None);
        pr.is_own_author = true;
        let waits = |why: &str| Some(Standing::Waits(Some(why.to_owned())));
        let needs = |what: &str| Some(Standing::NeedsUser(what.to_owned()));
        assert_eq!(pull_request_standing(&pr, false), waits("review of PR 7"));
        assert_eq!(
            pull_request_standing(&pr, true),
            needs("there are new comments on PR 7")
        );
        pr.reviewer_votes = vec![10];
        assert_eq!(pull_request_standing(&pr, false), needs("PR 7 is approved"));
        pr.auto_completes = true;
        assert_eq!(
            pull_request_standing(&pr, false),
            waits("PR 7 to complete by itself")
        );
        pr.reviewer_votes = vec![10, -5];
        assert_eq!(
            pull_request_standing(&pr, false),
            needs("a reviewer wants changes in PR 7")
        );
        pr.is_draft = true;
        assert_eq!(pull_request_standing(&pr, false), None);
    }

    #[test]
    fn a_card_has_each_pull_request_once_and_the_open_ones_first() {
        let link = |id: u64, stage| PrLink {
            id,
            title: String::new(),
            url: format!("https://github.com/me/shop/pull/{id}"),
            is_own: true,
            stage,
        };
        let mut links = vec![
            link(1, PrStage::Merged),
            link(2, PrStage::InReview),
            link(1, PrStage::Merged),
            link(3, PrStage::Draft),
        ];
        tidy_pull_requests(&mut links);
        let labels = links.iter().map(PrLink::label).collect::<Vec<_>>();
        assert_eq!(labels, ["PR 2", "PR 3 draft", "PR 1 merged"]);
    }

    #[test]
    fn a_manager_without_a_card_shows_how_its_agents_stand() {
        let line = |standing, started: Option<&str>| {
            loose_session_line(&LooseSession {
                session: TaskSession {
                    id: "lead".to_owned(),
                    name: "Lead".to_owned(),
                    standing,
                    is_parked: false,
                    pull_request: None,
                },
                is_manager: true,
                started: started.map(str::to_owned),
            })
        };
        assert_eq!(line(Standing::Rests, None), "stopped");
        assert_eq!(
            line(Standing::Rests, Some("2 working · 1 on others")),
            "agents: 2 working · 1 on others"
        );
        assert_eq!(
            line(Standing::Asks("Merge?".to_owned()), Some("2 working")),
            "asks you something · agents: 2 working"
        );
    }

    #[test]
    fn a_card_leads_to_the_session_that_asks_and_else_to_one_that_is_not_parked() {
        let session = |id: &str, standing, is_parked| TaskSession {
            id: id.to_owned(),
            name: id.to_owned(),
            standing,
            is_parked,
            pull_request: None,
        };
        let parked = session("parked", Standing::Rests, true);
        let first = session("first", Standing::Works, false);
        let second = session("second", Standing::Works, false);
        let asking = session("asking", Standing::Asks("Merge?".to_owned()), true);
        let mut sessions = Vec::new();
        let leads_to = |sessions: &[TaskSession]| Some(session_to_open(sessions)?.id.clone());
        assert_eq!(leads_to(&sessions), None);
        for (session, expected) in [
            (parked, "parked"),
            (first, "first"),
            (second, "first"),
            (asking, "asking"),
        ] {
            sessions.push(session);
            assert_eq!(leads_to(&sessions).as_deref(), Some(expected));
        }
    }

    #[test]
    fn the_prompt_names_the_task_and_how_to_read_it() {
        let system = TicketSystem::Beads(PathBuf::from("/work/la"));
        let prompt = start_prompt(&system, "la-gcl.23", "Web version");
        assert!(prompt.contains("bd show la-gcl.23") && prompt.contains("Web version"));
    }
}
