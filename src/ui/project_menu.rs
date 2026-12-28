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
    /// others with sessions, the inactive ones and the shelved ones, with a line
    /// between those.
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
        let group = |project: &crate::control::ProjectSummary| {
            let is_shelved = project.shelved_at.is_some();
            (
                project.is_pinned && !is_shelved,
                project.is_active,
                is_shelved,
            )
        };
        for (index, project) in projects.iter().enumerate() {
            if index > 0 && group(&projects[index - 1]) != group(project) {
                let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
                separator.set_margin_top(6);
                separator.set_margin_bottom(6);
                rows.append(&separator);
            }
            rows.append(&if project.shelved_at.is_some() {
                self.shelved_project_menu_row(project)
            } else {
                self.project_menu_row(project)
            });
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

    fn close_project_menu_on_click(&self, button: &gtk::Button) {
        let popover = self.queue.projects.popover.downgrade();
        button.connect_clicked(move |_| {
            if let Some(popover) = popover.upgrade() {
                popover.popdown();
            }
        });
    }

    /// A shelved project has one thing to do: it comes back first.
    fn shelved_project_menu_row(&self, project: &crate::control::ProjectSummary) -> gtk::Box {
        let label = project_menu_label(&project.name);
        label.add_css_class("dim-label");
        label.set_hexpand(true);
        // In line with the names above, which are buttons with padding.
        label.set_margin_start(17);
        label.set_tooltip_text(Some(&format!("Shelved\n{}", project.root)));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        row.append(&label);
        let button = self.bring_back_button(&project.root);
        self.close_project_menu_on_click(&button);
        row.append(&button);
        row
    }

    fn project_menu_row(&self, project: &crate::control::ProjectSummary) -> gtk::Box {
        let root = project.root.as_str();
        let label = project_menu_label(&project.name);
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
            open,
            self.board_button(root),
            self.quick_claude_button(root),
            self.launch_button(root),
            self.resume_button(root),
            self.shelve_button(project),
        ];
        for button in buttons {
            self.close_project_menu_on_click(&button);
            row.append(&button);
        }
        row
    }
}

fn project_menu_label(name: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(name));
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_max_width_chars(NAME_WIDTH);
    // Button labels are bold, which would make every project read as a header.
    label.add_css_class("body");
    label
}
