//! The menu above the session list that starts or resumes a session in any
//! project, so the Queue view, which has no project rows, can do it too.

use super::*;

/// The list may always be this tall, also when a small window has less room.
const MIN_MAX_HEIGHT: i32 = 560;
/// What the popover needs around the list: its arrow, padding and shadow.
const POPOVER_MARGIN: i32 = 48;
/// Longer project names are cut off; the tooltip has the whole path.
const NAME_WIDTH: i32 = 28;

#[derive(Clone)]
pub(super) struct ProjectMenu {
    pub(super) button: gtk::MenuButton,
    popover: gtk::Popover,
    scroll: gtk::ScrolledWindow,
    rows: gtk::Box,
}

impl ProjectMenu {
    pub(super) fn new() -> Self {
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .max_content_height(MIN_MAX_HEIGHT)
            .child(&rows)
            .build();
        let popover = gtk::Popover::builder().child(&scroll).build();
        let button = gtk::MenuButton::builder()
            .label("Start")
            .popover(&popover)
            .tooltip_text("Start or resume a session in a project")
            .build();
        button.add_css_class("flat");
        Self {
            button,
            popover,
            scroll,
            rows,
        }
    }
}

impl Workspace {
    pub(super) fn install_project_menu(&self) {
        let workspace = self.clone();
        // Runs on every opening, before the popover takes its size.
        self.queue
            .projects
            .button
            .set_create_popup_func(move |_| workspace.fill_project_menu());
    }

    /// Lists every project in the order of the project list: the pinned ones, the
    /// others with sessions, and the inactive ones, with a line between those.
    fn fill_project_menu(&self) {
        self.fit_project_menu();
        let rows = &self.queue.projects.rows;
        while let Some(row) = rows.first_child() {
            rows.remove(&row);
        }
        let projects = self.project_summaries();
        if projects.is_empty() {
            let empty = gtk::Label::new(Some("No projects yet"));
            empty.add_css_class("dim-label");
            rows.append(&empty);
            return;
        }
        let group =
            |project: &crate::control::ProjectSummary| (project.is_pinned, project.is_active);
        for (index, project) in projects.iter().enumerate() {
            if index > 0 && group(&projects[index - 1]) != group(project) {
                let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
                separator.set_margin_top(6);
                separator.set_margin_bottom(6);
                rows.append(&separator);
            }
            rows.append(&self.project_menu_row(project));
        }
    }

    /// Lets the list grow to the bottom of the window before it scrolls.
    fn fit_project_menu(&self) {
        let menu = &self.queue.projects;
        let top = menu
            .button
            .compute_bounds(&self.window)
            .map_or(0.0, |bounds| bounds.y() + bounds.height());
        let room = self.window.height() - top.ceil() as i32 - POPOVER_MARGIN;
        menu.scroll.set_max_content_height(room.max(MIN_MAX_HEIGHT));
    }

    fn project_menu_row(&self, project: &crate::control::ProjectSummary) -> gtk::Box {
        let root = project.root.as_str();
        let label = gtk::Label::new(Some(&project.name));
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_max_width_chars(NAME_WIDTH);
        // Button labels are bold, which would make every project read as a header.
        label.add_css_class("body");
        let open = gtk::Button::builder()
            .child(&label)
            .hexpand(true)
            .tooltip_text(format!("Launch in {root}"))
            .build();
        open.add_css_class("flat");
        let workspace = self.clone();
        let open_root = root.to_owned();
        open.connect_clicked(move |_| workspace.open_launch_for_project(&open_root));

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        let buttons = [
            Some(open),
            self.board_button(root),
            Some(self.quick_claude_button(root)),
            Some(self.launch_button(root)),
            Some(self.resume_button(root)),
        ];
        for button in buttons.into_iter().flatten() {
            let popover = self.queue.projects.popover.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
            });
            row.append(&button);
        }
        row
    }
}
