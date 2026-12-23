//! The menu above the session list that starts or resumes a session in any
//! project, so the Queue view, which has no project rows, can do it too.

use super::*;

/// Taller lists scroll.
const MAX_HEIGHT: i32 = 560;
/// Longer project names are cut off; the tooltip has the whole path.
const NAME_WIDTH: i32 = 28;

#[derive(Clone)]
pub(super) struct ProjectMenu {
    pub(super) button: gtk::MenuButton,
    popover: gtk::Popover,
    rows: gtk::Box,
}

impl ProjectMenu {
    pub(super) fn new() -> Self {
        let rows = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .max_content_height(MAX_HEIGHT)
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

    /// Lists every project in the order of the project list, the inactive ones last.
    fn fill_project_menu(&self) {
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
        let (active, inactive): (Vec<_>, Vec<_>) =
            projects.iter().partition(|project| project.is_active);
        for project in &active {
            rows.append(&self.project_menu_row(project));
        }
        if !active.is_empty() && !inactive.is_empty() {
            let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
            separator.set_margin_top(6);
            separator.set_margin_bottom(6);
            rows.append(&separator);
        }
        for project in &inactive {
            rows.append(&self.project_menu_row(project));
        }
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
        for button in [
            open,
            self.quick_claude_button(root),
            self.launch_button(root),
            self.resume_button(root),
        ] {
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
