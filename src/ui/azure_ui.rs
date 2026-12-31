use super::model_picker::ModelPicker;
use super::turn_end_ui::PromptSender;
use super::*;
use crate::agent_models::AgentModels;
use crate::azure::{
    AzureClient, AzurePrList, PrAttention, PrContext, PrItem, PrProjectState,
    acknowledge_attention, reconcile_attention,
};
use crate::control::{
    PrAcknowledgeParams, PrLaunchReviewParams, PrListParams, PrSetAutoReviewParams,
};
use crate::persist::now_millis;
use crate::providers::{AgentProvider, ProviderDiscovery, recent_mutated_paths};
use crate::worktrees::{PorcelainWorktree, WorktreeLayout, WorktreeManager};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug)]
pub(super) struct LoadedPrContext {
    root_key: String,
    state: PrProjectState,
    pub(super) context: PrContext,
    pub(super) changed: Vec<u64>,
    pub(super) settled: SettledPrs,
}

/// What a poll found out about the PRs that are no longer active, for the
/// sessions that worked on them.
#[derive(Debug, Default)]
pub(super) struct SettledPrs {
    /// The linked PRs that left the active list, merged or abandoned. One that
    /// Azure could not describe is missing.
    pub(super) linked: Vec<AzurePr>,
    /// The checkouts still on the branch of a merged PR.
    merged_checkouts: Vec<(PathBuf, AzurePr)>,
}

struct PreloadedPrContext {
    session_id: String,
    selected: Option<SelectedPrContext>,
    context: PrContext,
}

/// The PR comments sent to an agent, so the comments list can tell them apart.
pub(super) const SENT_PR_COMMENTS_PREFERENCE: &str = "sentPrComments";
/// Enough sent comments for the open PRs; the oldest PRs' fall off first.
const MAX_SENT_PR_COMMENTS: usize = 1000;

/// The background a comment gets in the comments list: new, sent to the
/// agent, or in a resolved thread.
fn pr_comment_class(resolved: bool, sent: bool) -> &'static str {
    if resolved {
        "pr-comment-resolved"
    } else if sent {
        "pr-comment-sent"
    } else {
        "pr-comment-new"
    }
}

/// How often agtk looks for new activity on PRs.
const PR_POLL_INTERVAL: Duration = Duration::from_secs(120);
/// The same while the user is elsewhere and only agents wait for news. A poll
/// runs az a few times for each open PR.
const AWAY_PR_POLL_INTERVAL: Duration = Duration::from_secs(240);
/// How far back the Updates page lists merged and abandoned PRs.
const CLOSED_PR_WINDOW_MILLIS: u64 = 7 * 24 * 60 * 60 * 1000;

/// How often to poll, or `None` for not at all: nobody would see or hear it.
const fn pr_poll_interval(focused: bool, has_agents: bool) -> Option<Duration> {
    if focused {
        Some(PR_POLL_INTERVAL)
    } else if has_agents {
        Some(AWAY_PR_POLL_INTERVAL)
    } else {
        None
    }
}

/// Widest the PR list grows inside the dialog.
const PR_CONTENT_WIDTH: i32 = 1660;

/// Keep the header and every PR aligned, including rows with status badges.
struct PrColumns {
    number: gtk::SizeGroup,
    pbis: gtk::SizeGroup,
    author: gtk::SizeGroup,
    created: gtk::SizeGroup,
    updated: gtk::SizeGroup,
    comments: gtk::SizeGroup,
    actions: gtk::SizeGroup,
}

impl PrColumns {
    fn new() -> Self {
        Self {
            number: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            pbis: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            author: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            created: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            updated: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            comments: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
            actions: gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal),
        }
    }

    fn header(&self) -> adw::ActionRow {
        let row = adw::ActionRow::builder().title("Pull request").build();
        row.add_css_class("dim-label");
        let number = gtk::Label::new(Some("PR"));
        self.number.add_widget(&number);
        row.add_prefix(&number);
        row.add_suffix(&Self::label("PBI", &self.pbis, 0.5));
        row.add_suffix(&Self::label("Author", &self.author, 0.0));
        row.add_suffix(&Self::label("Created", &self.created, 0.0));
        row.add_suffix(&Self::label("Updated", &self.updated, 0.0));
        row.add_suffix(&Self::label(
            "Comments\nresolved/total",
            &self.comments,
            0.5,
        ));
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        self.actions.add_widget(&actions);
        row.add_suffix(&actions);
        row
    }

    fn label(text: &str, group: &gtk::SizeGroup, xalign: f32) -> gtk::Label {
        let label = gtk::Label::builder()
            .label(text)
            .xalign(xalign)
            .valign(gtk::Align::Center)
            .margin_start(12)
            .margin_end(12)
            .build();
        group.add_widget(&label);
        label
    }

    /// A cell with a date, and the full date and age in its tooltip.
    fn date(name: &str, at: Option<u64>, group: &gtk::SizeGroup) -> gtk::Label {
        let now = agents_ui::local_time(now_millis());
        let date = at.and_then(|at| Some((at, agents_ui::local_time(at)?)));
        let (text, description) = match (date, now) {
            (Some((at, then)), Some(now)) => (
                pr_date(&now, &then),
                format!(
                    "{name} {} ({})",
                    agents_ui::format_time(&then, "%A, %B %-d, %Y at %H:%M"),
                    ago(at)
                ),
            ),
            _ => ("—".to_owned(), format!("{name}: date unavailable")),
        };
        let label = Self::label(&text, group, 0.0);
        label.add_css_class("numeric");
        label.set_tooltip_text(Some(&description));
        label.update_property(&[gtk::accessible::Property::Label(&description)]);
        label
    }
}

/// A date in the PR list. The time matters for a recent one, the year for an
/// old one.
fn pr_date(now: &glib::DateTime, then: &glib::DateTime) -> String {
    let format = if then.year() == now.year() {
        "%b %-d, %H:%M"
    } else {
        "%b %-d, %Y"
    };
    agents_ui::format_time(then, format)
}

/// How long ago something happened, such as "3h ago".
fn ago(at: u64) -> String {
    match status_ui::elapsed_since(at) {
        elapsed if elapsed == "now" => elapsed,
        elapsed => format!("{elapsed} ago"),
    }
}

/// The pull request dialog for one Azure DevOps project.
#[derive(Clone)]
pub(super) struct PrDialog {
    pub(super) modal: modal::Modal,
    pub(super) root: adw::EntryRow,
    pub(super) auto_review: adw::SwitchRow,
    pub(super) list: gtk::ListBox,
    pub(super) loading: gtk::Box,
    pub(super) updating_toggle: Rc<Cell<bool>>,
    refresh: gtk::Button,
    settings: gtk::Button,
    pub(super) review_settings: Rc<RefCell<Option<modal::Modal>>>,
}

impl PrDialog {
    pub(super) fn build(parent: &adw::ApplicationWindow) -> Self {
        let root = adw::EntryRow::builder()
            .title("Project Root")
            .show_apply_button(true)
            .build();
        let auto_review = adw::SwitchRow::builder()
            .title("Auto-Review New Attention")
            .subtitle("Launch a review when a colleague's PR needs attention")
            .build();
        let project = adw::PreferencesGroup::new();
        project.add(&root);
        project.add(&auto_review);

        let loading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        loading.append(&adw::Spinner::new());
        let loading_label = gtk::Label::new(Some("Loading active pull requests…"));
        loading_label.add_css_class("dim-label");
        loading.append(&loading_label);
        loading.set_visible(false);
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let active = adw::PreferencesGroup::builder()
            .title("Active Pull Requests")
            .build();
        active.set_header_suffix(Some(&loading));
        active.add(&list);

        // A preferences page caps its content at 600px, which wraps the PR titles.
        let groups = gtk::Box::new(gtk::Orientation::Vertical, 24);
        groups.append(&project);
        groups.append(&active);
        let clamp = adw::Clamp::builder()
            .maximum_size(PR_CONTENT_WIDTH)
            .tightening_threshold(PR_CONTENT_WIDTH)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .child(&groups)
            .build();
        let page = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&clamp)
            .build();
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text("Refresh active pull requests")
            .build();
        let settings = gtk::Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("PR review settings")
            .build();
        let modal = modal::Modal::new(parent, "Pull Requests", 1460, 720, &page);
        modal.header().pack_end(&settings);
        modal.header().pack_start(&refresh);
        Self {
            modal,
            root,
            auto_review,
            list,
            loading,
            updating_toggle: Rc::new(Cell::new(false)),
            refresh,
            settings,
            review_settings: Rc::default(),
        }
    }
}

impl Workspace {
    pub(super) fn connect_prs(&self) {
        let workspace = self.clone();
        self.prs
            .settings
            .connect_clicked(move |_| workspace.show_review_settings());
        let workspace = self.clone();
        // Tick faster than the interval so a poll is never a whole round late.
        glib::timeout_add_local(PR_POLL_INTERVAL / 4, move || {
            workspace.poll_pull_requests_if_due();
            glib::ControlFlow::Continue
        });
        // Catch up when the user comes back after the polls were paused.
        let workspace = self.clone();
        self.window
            .connect_is_active_notify(move |_| workspace.poll_pull_requests_if_due());
        let workspace = self.clone();
        self.prs
            .refresh
            .connect_clicked(move |_| workspace.refresh_pr_panel(None));
        let workspace = self.clone();
        self.prs
            .root
            .connect_apply(move |_| workspace.refresh_pr_panel(None));
        let workspace = self.clone();
        self.prs
            .modal
            .connect_show(move || workspace.prepare_pr_panel());
        let workspace = self.clone();
        self.prs.auto_review.connect_active_notify(move |row| {
            if workspace.prs.updating_toggle.get() {
                return;
            }
            let root = workspace.prs.root.text().trim().to_owned();
            if root.is_empty() {
                workspace.show_error("Select a project before changing auto-review");
                return;
            }
            workspace.set_auto_review(
                crate::control::PrSetAutoReviewParams {
                    project_root: PathBuf::from(root),
                    enabled: row.is_active(),
                },
                None,
            );
        });
    }
}

impl Workspace {
    pub(super) fn show_review_settings(&self) {
        if let Some(dialog) = self.prs.review_settings.borrow().as_ref()
            && dialog.is_visible()
        {
            dialog.window().present();
            return;
        }
        if let Some(previous) = self.prs.review_settings.borrow_mut().take() {
            previous.window().destroy();
        }
        let current = self.pr_preferences.borrow().review.clone();
        let group = adw::PreferencesGroup::builder()
            .title("PR Reviews")
            .description("Applies to automatic reviews and reviews launched through agtkctl or MCP. The Launch dialog uses its selected agent and options.")
            .build();
        let agent_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        agent_box.add_css_class("linked");
        agent_box.set_valign(gtk::Align::Center);
        let mut agent_buttons: Vec<(SessionKind, gtk::ToggleButton)> = Vec::new();
        for kind in crate::azure::PrReviewSettings::AGENTS {
            let button = gtk::ToggleButton::with_label(match kind {
                SessionKind::Claude => "Claude",
                _ => "Codex",
            });
            if let Some((_, first)) = agent_buttons.first() {
                button.set_group(Some(first));
            }
            button.set_active(kind == current.agent);
            agent_box.append(&button);
            agent_buttons.push((kind, button));
        }
        let agent_row = adw::ActionRow::builder().title("Agent").build();
        agent_row.add_suffix(&agent_box);
        group.add(&agent_row);
        let models = ModelPicker::new();
        group.add(&models.model_row);
        group.add(&models.effort_row);
        // Keeps the saved choice until the agent's models load.
        models.set_model(&current.model);
        models.set_effort(&current.effort);
        let agent = Rc::new(Cell::new(current.agent));
        let loaded: Rc<RefCell<AgentModels>> = Rc::default();
        {
            let (models, agent, loaded) = (models.clone(), agent.clone(), loaded.clone());
            self.load_model_options(
                crate::azure::PrReviewSettings::AGENTS.to_vec(),
                move |_, options| {
                    let shown = options
                        .iter()
                        .find(|(kind, _)| *kind == agent.get())
                        .map(|(_, options)| options.clone());
                    *loaded.borrow_mut() = options;
                    if let Some(options) = shown {
                        models.set_options(options);
                    }
                },
            );
        }
        fn choice(
            group: &adw::PreferencesGroup,
            title: &str,
            values: &[&str],
            selected: &str,
        ) -> adw::ComboRow {
            let labels: Vec<&str> = values
                .iter()
                .map(|value| {
                    if value.is_empty() {
                        "Agent default"
                    } else {
                        value
                    }
                })
                .collect();
            let row = adw::ComboRow::builder()
                .title(title)
                .model(&gtk::StringList::new(&labels))
                .selected(
                    values
                        .iter()
                        .position(|value| *value == selected)
                        .unwrap_or(0) as u32,
                )
                .build();
            group.add(&row);
            row
        }
        const APPROVALS: &[&str] = &["", "on-request", "never"];
        const SANDBOXES: &[&str] = &["", "read-only", "workspace-write", "danger-full-access"];
        const PERMISSION_MODES: &[&str] = &[
            "",
            "manual",
            "acceptEdits",
            "auto",
            "dontAsk",
            "bypassPermissions",
        ];
        let approval = choice(&group, "Approval policy", APPROVALS, &current.approval);
        approval.set_subtitle(
            "never prevents approval prompts; commands outside the sandbox will fail.",
        );
        let sandbox = choice(&group, "Sandbox permissions", SANDBOXES, &current.sandbox);
        sandbox.set_subtitle("danger-full-access allows commands without sandbox restrictions.");
        let permission_mode = choice(
            &group,
            "Permission mode",
            PERMISSION_MODES,
            &current.permission_mode,
        );
        permission_mode.set_subtitle("A background review waits for any prompt it raises.");
        let show_agent_options = {
            let (approval, sandbox, permission_mode) =
                (approval.clone(), sandbox.clone(), permission_mode.clone());
            move |kind: SessionKind| {
                approval.set_visible(kind == SessionKind::Codex);
                sandbox.set_visible(kind == SessionKind::Codex);
                permission_mode.set_visible(kind == SessionKind::Claude);
            }
        };
        show_agent_options(current.agent);
        for (kind, button) in &agent_buttons {
            let (kind, agent, models, loaded, show_agent_options) = (
                *kind,
                agent.clone(),
                models.clone(),
                loaded.clone(),
                show_agent_options.clone(),
            );
            button.connect_toggled(move |button| {
                if !button.is_active() || agent.get() == kind {
                    return;
                }
                // The model belongs to one agent, but an effort such as high suits both.
                let effort = models.effort();
                agent.set(kind);
                models.set_model("");
                let options = loaded
                    .borrow()
                    .iter()
                    .find(|(loaded, _)| *loaded == kind)
                    .map(|(_, options)| options.clone())
                    .unwrap_or_default();
                models.set_options(options);
                models.set_effort(&effort);
                show_agent_options(kind);
            });
        }
        let prompt_group = adw::PreferencesGroup::builder()
            .title("Review Prompt")
            .description("Use {pr_id} for the PR number. Default: /review-pr {pr_id}")
            .build();
        let prompt = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(12)
            .right_margin(12)
            .accessible_role(gtk::AccessibleRole::TextBox)
            .build();
        prompt.update_property(&[gtk::accessible::Property::Label("Review prompt")]);
        prompt.buffer().set_text(&current.prompt);
        let prompt_scroll = gtk::ScrolledWindow::builder()
            .min_content_height(140)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&prompt)
            .build();
        prompt_scroll.add_css_class("card");
        prompt_group.add(&prompt_scroll);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 24);
        page.set_margin_top(24);
        page.set_margin_bottom(24);
        page.set_margin_start(24);
        page.set_margin_end(24);
        page.append(&group);
        page.append(&prompt_group);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&page)
            .build();
        let dialog = modal::Modal::new(&self.window, "PR Review Settings", 680, 640, &scroll);
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        dialog.header().pack_end(&save);
        let workspace = self.clone();
        let closing = dialog.window().downgrade();
        save.connect_clicked(move |save| {
            let buffer = prompt.buffer();
            let text = buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), false)
                .to_string();
            if text.trim().is_empty() {
                workspace.show_error("Review prompt cannot be empty");
                return;
            }
            let Some(store) = workspace.store.borrow().clone() else {
                workspace.show_error("Workspace is loading");
                return;
            };
            let agent = agent.get();
            let settings = crate::azure::PrReviewSettings {
                agent,
                model: models.model(),
                effort: models.effort(),
                approval: APPROVALS[approval.selected() as usize].to_owned(),
                sandbox: SANDBOXES[sandbox.selected() as usize].to_owned(),
                permission_mode: PERMISSION_MODES[permission_mode.selected() as usize].to_owned(),
                prompt: text,
            };
            let mut preferences = workspace.pr_preferences.borrow().clone();
            preferences.review = settings.clone();
            let value = match serde_json::to_value(&preferences) {
                Ok(value) => value,
                Err(error) => {
                    workspace.show_error(&error.to_string());
                    return;
                }
            };
            save.set_sensitive(false);
            let save = save.clone();
            let closing = closing.clone();
            workspace.run_io(
                move || store.set_preference("pullRequests", &value),
                move |workspace, result| {
                    save.set_sensitive(true);
                    match result {
                        Ok(()) => {
                            workspace.pr_preferences.borrow_mut().review = settings;
                            if let Some(window) = closing.upgrade() {
                                window.set_visible(false);
                            }
                        }
                        Err(error) => workspace
                            .show_error(&format!("Could not save review settings: {error}")),
                    }
                },
            );
        });
        *self.prs.review_settings.borrow_mut() = Some(dialog.clone());
        dialog.present();
    }

    pub(super) fn refresh_selected_pr_context(&self, session_id: &str) {
        self.clear_selected_pr_context();
        let Some((project_root, worktree_path, kind, conversation_id, cwd, name)) =
            self.sessions.borrow().get(session_id).and_then(|session| {
                Some((
                    session.record.project_root.clone(),
                    session
                        .record
                        .worktree_path
                        .clone()
                        .or(session.record.cwd.clone())?,
                    session.record.kind,
                    session.record.conversation_id.clone(),
                    session.record.cwd.clone(),
                    session.record.name.clone(),
                ))
            })
        else {
            return;
        };
        let cached = self.session_pr_cache.borrow().get(session_id).cloned();
        if let Some(pull_request) = cached {
            self.render_selected_pr_context(SelectedPrContext {
                session_id: session_id.to_owned(),
                pull_request,
            });
        }
        let session_id = session_id.to_owned();
        let attic = self.paths.attic_dir();
        let preferences = self.pr_preferences.borrow().clone();
        let generation = self.pr_context_generation.clone();
        let requested = generation.load(Ordering::Relaxed);
        self.run_azure(
            move || {
                if generation.load(Ordering::Relaxed) != requested {
                    return Err("a newer session was selected".into());
                }
                let manager = WorktreeManager::new(attic);
                let project_root = match project_root {
                    Some(project_root) => project_root,
                    None => manager.repository_root(&worktree_path)?,
                };
                let branch = manager.branch_for_worktree(&worktree_path)?;
                let Some(list) = AzureClient::from_environment().list_active(&project_root)? else {
                    return Err("project origin is not an Azure DevOps repository".into());
                };
                let root_key = project_root.to_string_lossy().to_string();
                let state = preferences.project(&root_key);
                let worktrees = manager.linked_worktrees(&project_root).unwrap_or_default();
                let layout = manager.layout(&project_root).ok();
                let context =
                    pr_context_from_list(project_root, list, &state, &worktrees, layout.as_ref());
                // A review runs in its own detached pr-<id> checkout, so its
                // name is what links it to the PR.
                let reviewed = review_pr_id(&name).and_then(|id| {
                    context
                        .pull_requests
                        .iter()
                        .find(|item| item.pull_request.id == id)
                });
                let on_branch = branch
                    .as_deref()
                    .and_then(|branch| pr_for_local_branch(&context, &worktrees, branch));
                let mut selected = reviewed.or(on_branch).map(|item| SelectedPrContext {
                    session_id: session_id.clone(),
                    pull_request: item.pull_request.clone(),
                });

                if selected.is_none()
                    && let Some(provider) = AgentProvider::from_kind(kind)
                {
                    let discovered = ProviderDiscovery::from_environment()
                        .discover(now_millis(), &BTreeSet::new())?;
                    let agent_session = discovered.into_iter().find(|candidate| {
                        candidate.provider == provider
                            && conversation_id.as_ref().map_or_else(
                                || paths_match(candidate.cwd.as_deref(), cwd.as_deref()),
                                |conversation_id| candidate.provider_session_id == *conversation_id,
                            )
                    });
                    if let Some(agent_session) = agent_session {
                        for path in recent_mutated_paths(&agent_session.log_path, 20)? {
                            let Some(edit_branch) =
                                manager.branch_for_path_in_repo(&context.project_root, &path)?
                            else {
                                continue;
                            };
                            if let Some(item) = context
                                .pull_requests
                                .iter()
                                .find(|item| item.pull_request.source_branch == edit_branch)
                            {
                                selected = Some(SelectedPrContext {
                                    session_id: session_id.clone(),
                                    pull_request: item.pull_request.clone(),
                                });
                                break;
                            }
                        }
                    }
                }
                Ok(PreloadedPrContext {
                    session_id,
                    selected,
                    context,
                })
            },
            move |workspace, result| {
                if workspace.pr_context_generation.load(Ordering::Relaxed) != requested {
                    return;
                }
                let Ok(loaded) = result else {
                    return;
                };
                if workspace.selected_session_id().as_deref() != Some(loaded.session_id.as_str()) {
                    return;
                }
                workspace.cache_pr_context(&loaded.context);
                if workspace.prs.modal.is_visible()
                    && pr_cache_key(Path::new(workspace.prs.root.text().trim()))
                        == pr_cache_key(&loaded.context.project_root)
                {
                    workspace.render_pr_context(&loaded.context);
                }
                // Only the poll can tell what became of a PR that is not active.
                let closed = workspace
                    .session_pr_cache
                    .borrow()
                    .get(&loaded.session_id)
                    .filter(|cached| active_pr(&loaded.context, cached.id).is_none())
                    .map(|cached| SelectedPrContext {
                        session_id: loaded.session_id.clone(),
                        pull_request: cached.clone(),
                    });
                if let Some(selected) = loaded.selected.or(closed) {
                    workspace
                        .session_pr_cache
                        .borrow_mut()
                        .insert(selected.session_id.clone(), selected.pull_request.clone());
                    workspace.render_selected_pr_context(selected);
                } else {
                    workspace
                        .session_pr_cache
                        .borrow_mut()
                        .remove(&loaded.session_id);
                    workspace.clear_selected_pr_context();
                }
                workspace.save_session_pr_cache();
                workspace.refresh_session_pr_button(&loaded.session_id);
                workspace.refresh_queue();
            },
        );
    }

    pub(super) fn clear_selected_pr_context(&self) {
        self.pr_context_generation.fetch_add(1, Ordering::Relaxed);
        self.selected_pr.borrow_mut().take();
        self.context_pr.set_visible(false);
    }

    pub(super) fn save_session_pr_cache(&self) {
        if let Ok(value) = serde_json::to_value(&*self.session_pr_cache.borrow()) {
            self.save_preference("sessionPullRequests", value);
        }
    }

    /// Links every session of the project to its PR, so the sidebar shows a
    /// PR button without the session ever being selected.
    fn match_sessions_to_prs(&self, context: &PrContext, settled: &SettledPrs) {
        let records = self
            .sessions
            .borrow()
            .values()
            .map(|session| session.record.clone())
            .collect::<Vec<_>>();
        let mut changed = Vec::new();
        for record in records {
            if !in_project(&record, context) {
                continue;
            }
            let mut cache = self.session_pr_cache.borrow_mut();
            let cached = cache.get(&record.id);
            let linked = linked_session_pr(&record, cached, context, settled);
            if linked.as_ref() == cached {
                continue;
            }
            match linked {
                Some(pull_request) => cache.insert(record.id.clone(), pull_request),
                None => cache.remove(&record.id),
            };
            changed.push(record.id);
        }
        if changed.is_empty() {
            return;
        }
        self.save_session_pr_cache();
        let selected = self.selected_session_id();
        for id in &changed {
            self.refresh_session_pr_button(id);
            if selected.as_deref() == Some(id.as_str()) {
                self.refresh_selected_pr_context(id);
            }
        }
        // A PR going out for review, or coming back, moves its session in the queue.
        self.refresh_queue();
    }

    /// Shows the row's PR button when the session has a PR, matching it from
    /// the project's PR list if it was not linked yet.
    pub(super) fn refresh_session_pr_button(&self, id: &str) {
        let Some((record, rows)) = self.sessions.borrow().get(id).map(|session| {
            (
                session.record.clone(),
                session.all_rows().cloned().collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        let mut pull_request = self.session_pr_cache.borrow().get(id).cloned();
        if pull_request.is_none()
            && let Some(project) = record.project_root.as_deref()
            && let Some(context) = self.pr_context_cache.borrow().get(&pr_cache_key(project))
            && let Some(found) = session_pr_from_context(&record, context)
        {
            self.session_pr_cache
                .borrow_mut()
                .insert(id.to_owned(), found.clone());
            self.save_session_pr_cache();
            pull_request = Some(found);
        }
        if let Some(pull_request) = &pull_request {
            self.link_wait_report_to_pr(id, pull_request);
        }
        for row in &rows {
            let (caption, button, dot, approved, merged) = (
                &row.worktree_label,
                &row.pr_button,
                &row.pr_attention_dot,
                &row.pr_approved_mark,
                &row.pr_merged_mark,
            );
            match pull_request.as_ref() {
                Some(pull_request) => {
                    let has_new_comments = record
                        .project_root
                        .as_deref()
                        .and_then(|root| self.pr_attention(root, pull_request.id))
                        == Some(PrAttention::Review);
                    // People recall a PR by who wrote it and what it is about, not its number.
                    caption.set_text(&pr_caption(pull_request));
                    caption.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    let worktree = record.worktree_path.as_ref().or(record.cwd.as_ref());
                    let tooltip = match worktree {
                        Some(path) => format!("{}\n{}", pull_request.title, path.display()),
                        None => pull_request.title.clone(),
                    };
                    caption.set_tooltip_text(Some(&tooltip));
                    caption.set_visible(true);
                    let is_merged = pull_request.is_merged();
                    let kind = if is_merged {
                        "merged PR"
                    } else if pull_request.is_draft {
                        "draft PR"
                    } else {
                        "PR"
                    };
                    let mut description =
                        format!("Open {kind} #{}: {}", pull_request.id, pull_request.title);
                    let approvals = pull_request.approvals();
                    if approvals > 0 {
                        let plural = if approvals == 1 { "" } else { "s" };
                        description
                            .push_str(&format!("\nApproved by {approvals} reviewer{plural}"));
                    }
                    if has_new_comments {
                        description.push_str("\nNew review comments; open to mark viewed");
                    }
                    button.set_tooltip_text(Some(&description));
                    button.update_property(&[gtk::accessible::Property::Label(&description)]);
                    dot.set_visible(has_new_comments);
                    approved.set_visible(approvals > 0 && !is_merged);
                    merged.set_visible(is_merged);
                    show_pr_style(button, pull_request);
                    button.set_visible(true);
                }
                None => {
                    sessions::show_worktree_caption(caption, &record);
                    dot.set_visible(false);
                    approved.set_visible(false);
                    merged.set_visible(false);
                    button.set_visible(false);
                }
            }
        }
    }

    pub(super) fn open_session_pr(&self, id: &str) {
        let pull_request = self.session_pr_cache.borrow().get(id).cloned();
        match pull_request {
            Some(pull_request) => {
                let project_root = self
                    .sessions
                    .borrow()
                    .get(id)
                    .and_then(|session| session.record.project_root.clone());
                match project_root {
                    Some(root) => {
                        self.open_pull_request(&root, pull_request.id, &pull_request.url);
                    }
                    None => self.open_pr_link(&pull_request.url),
                }
            }
            None => self
                .overlay
                .add_toast(adw::Toast::new("No pull request is linked to this session")),
        }
    }

    /// Opens a pull request of the project at `root` in the browser, so the user
    /// has seen its news.
    pub(super) fn open_pull_request(&self, root: &Path, id: u64, url: &str) {
        self.open_pr_link(url);
        if let Some(marker) = self.pr_attention(root, id) {
            self.acknowledge_pr(
                PrAcknowledgeParams {
                    project_root: PathBuf::from(pr_cache_key(root)),
                    pull_request_id: id,
                    marker,
                },
                None,
            );
        }
    }

    fn render_selected_pr_context(&self, context: SelectedPrContext) {
        let pull_request = &context.pull_request;
        let is_merged = pull_request.is_merged();
        self.context_pr_number.set_label(&if is_merged {
            format!("PR #{} merged", pull_request.id)
        } else {
            format!("PR #{}", pull_request.id)
        });
        show_pr_style(&self.context_pr_number, pull_request);
        while let Some(child) = self.context_pr_pbis.first_child() {
            self.context_pr_pbis.remove(&child);
        }
        for pbi in &pull_request.linked_pbis {
            let button = gtk::Button::with_label(&format!("PBI #{}", pbi.id));
            button.add_css_class("flat");
            button.add_css_class("accent");
            button.set_tooltip_text(Some(&pbi.title));
            button.set_widget_name(&format!("pbi-{}", pbi.id));
            let workspace = self.clone();
            let url = pbi.url.clone();
            button.connect_clicked(move |_| workspace.open_pr_link(&url));
            self.context_pr_pbis.append(&button);
        }
        self.context_pr_pbis
            .set_visible(!pull_request.linked_pbis.is_empty());
        self.context_pr_title.set_text(&pull_request.title);
        self.context_pr_title
            .set_tooltip_text(Some(&pull_request.title));
        self.context_pr_author
            .set_text(&format!("by {}", pull_request.author));
        self.context_pr_threads
            .set_text(&format!("● {} unresolved", pull_request.unresolved_threads));
        *self.selected_pr.borrow_mut() = Some(context);
        self.context_pr.set_visible(true);
    }

    /// Wrapped comments ask for little width, so the popover takes its size
    /// from the window: wide enough to read, and most of its height.
    pub(super) fn size_pr_comments(&self) {
        let width = (self.window.width() - 96).clamp(320, 760);
        let height = (self.window.height() - 160).max(240);
        self.context_pr_comments_scroll.set_size_request(width, -1);
        self.context_pr_comments_scroll
            .set_max_content_height(height);
    }

    /// Fetches the selected PR's comment threads when the user opens them.
    /// Where the session works, for az to find the repository's Azure origin.
    fn session_checkout(&self, session_id: &str) -> Option<PathBuf> {
        self.sessions.borrow().get(session_id).and_then(|session| {
            session
                .record
                .project_root
                .clone()
                .or(session.record.worktree_path.clone())
                .or(session.record.cwd.clone())
        })
    }

    /// Shows the threads the last PR poll fetched at once, then refreshes them in
    /// the background. A reload, after posting a reply, always shows the result.
    pub(super) fn load_selected_pr_comments(&self, reload: bool) {
        let Some(context) = self.selected_pr.borrow().clone() else {
            return;
        };
        let Some(root) = self.session_checkout(&context.session_id) else {
            return;
        };
        let shown = if reload {
            None
        } else {
            context.pull_request.threads.clone()
        };
        match &shown {
            Some(threads) => self.render_pr_comments(&context, threads.clone()),
            None if !reload => self.show_pr_comments_message("Loading comments…"),
            None => {}
        }
        let id = context.pull_request.id;
        self.run_azure(
            move || AzureClient::from_environment().threads(&root, id),
            move |workspace, result| {
                let current = workspace.selected_pr.borrow().clone();
                let Some(mut current) = current.filter(|current| {
                    current.session_id == context.session_id && current.pull_request.id == id
                }) else {
                    return;
                };
                let threads = match result {
                    Ok(threads) => threads,
                    // Stale comments beat an error over them.
                    Err(_) if shown.is_some() => return,
                    Err(error) => {
                        workspace
                            .show_pr_comments_message(&format!("Could not load comments: {error}"));
                        return;
                    }
                };
                current.pull_request.threads = Some(threads.clone());
                if let Some(cached) = workspace
                    .session_pr_cache
                    .borrow_mut()
                    .get_mut(&current.session_id)
                    .filter(|cached| cached.id == id)
                {
                    cached.threads = Some(threads.clone());
                }
                if let Some(selected) = workspace.selected_pr.borrow_mut().as_mut() {
                    selected.pull_request.threads = Some(threads.clone());
                }
                // Rebuilding the list would throw away a reply being written.
                if !reload && (shown.as_ref() == Some(&threads) || workspace.writing_pr_reply()) {
                    return;
                }
                workspace.render_pr_comments(&current, threads);
            },
        );
    }

    fn writing_pr_reply(&self) -> bool {
        fn visible_composer(widget: &gtk::Widget) -> bool {
            if widget.widget_name() == "pr-reply-composer" {
                return widget.is_visible();
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if visible_composer(&current) {
                    return true;
                }
                child = current.next_sibling();
            }
            false
        }
        visible_composer(self.context_pr_comments.upcast_ref())
    }

    fn show_pr_comments_message(&self, text: &str) {
        while let Some(child) = self.context_pr_comments.first_child() {
            self.context_pr_comments.remove(&child);
        }
        let label = gtk::Label::new(Some(text));
        label.add_css_class("dim-label");
        label.set_wrap(true);
        label.set_margin_top(12);
        label.set_margin_bottom(12);
        self.context_pr_comments.append(&label);
    }

    fn render_pr_comments(
        &self,
        context: &SelectedPrContext,
        mut threads: Vec<crate::azure::PrThread>,
    ) {
        if threads.is_empty() {
            self.show_pr_comments_message("No comments yet");
            return;
        }
        while let Some(child) = self.context_pr_comments.first_child() {
            self.context_pr_comments.remove(&child);
        }
        let is_agent = self
            .sessions
            .borrow()
            .get(&context.session_id)
            .is_some_and(|session| status_ui::is_agent(session.record.kind));
        // Open threads first; within each group, the order Azure DevOps uses.
        threads.sort_by_key(|thread| !thread.is_unresolved());
        // The comments of the open threads, to mark sent when all go at once.
        let unresolved_comments: Rc<RefCell<Vec<(gtk::Box, gtk::Button)>>> = Rc::default();
        if is_agent {
            self.append_send_unresolved_bar(context, &threads, &unresolved_comments);
        }
        for (index, thread) in threads.into_iter().enumerate() {
            if index > 0 {
                self.context_pr_comments
                    .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            }
            let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let location = match (&thread.file_path, thread.line) {
                (Some(path), Some(line)) => format!("{}:{line}", path.trim_start_matches('/')),
                (Some(path), None) => path.trim_start_matches('/').to_owned(),
                (None, _) => "General".to_owned(),
            };
            let mut status = thread.status.clone();
            if let Some(first) = status.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            let header = gtk::Label::new(Some(&format!("{location} · {status}")));
            header.add_css_class("caption");
            header.add_css_class(if thread.is_unresolved() {
                "warning"
            } else {
                "dim-label"
            });
            header.set_xalign(0.0);
            header.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            header.set_tooltip_text(Some(&location));
            section.append(&header);
            let resolved = thread.is_resolved();
            for comment in &thread.comments {
                let item = gtk::Box::new(gtk::Orientation::Vertical, 2);
                let sent_key = (context.pull_request.id, thread.id, comment.id);
                let sent = self.sent_pr_comments.borrow().contains(&sent_key);
                item.add_css_class("pr-comment");
                item.add_css_class(pr_comment_class(resolved, sent));
                let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let author = gtk::Label::new(Some(&comment.author));
                author.add_css_class("heading");
                author.set_xalign(0.0);
                author.set_ellipsize(gtk::pango::EllipsizeMode::End);
                top.append(&author);
                if comment.updated_at > 0 {
                    let age = gtk::Label::new(Some(&ago(comment.updated_at)));
                    age.add_css_class("caption");
                    age.add_css_class("dim-label");
                    top.append(&age);
                }
                let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                top.append(&spacer);
                if is_agent {
                    let send = gtk::Button::from_icon_name("mail-send-symbolic");
                    send.add_css_class("flat");
                    let description = "Ask the agent to look into this comment";
                    send.set_tooltip_text(Some(description));
                    send.update_property(&[gtk::accessible::Property::Label(description)]);
                    let prompt =
                        crate::azure::comment_prompt(&context.pull_request, &thread, comment);
                    let session_id = context.session_id.clone();
                    if sent {
                        send.set_icon_name("object-select-symbolic");
                        send.set_tooltip_text(Some("Sent to the agent; click to send it again"));
                    }
                    let workspace = self.clone();
                    let sent_item = item.clone();
                    send.connect_clicked(move |button| {
                        let sent = workspace.send_agent_prompt(&session_id, &prompt);
                        let message = if sent {
                            button.set_icon_name("object-select-symbolic");
                            button.set_tooltip_text(Some("Sent the comment to the agent"));
                            if !resolved {
                                sent_item.remove_css_class("pr-comment-new");
                                sent_item.add_css_class("pr-comment-sent");
                            }
                            workspace.remember_sent_pr_comments([sent_key]);
                            "Sent the comment to the agent"
                        } else {
                            "The agent is not connected, so the comment was not sent"
                        };
                        workspace.overlay.add_toast(adw::Toast::new(message));
                    });
                    if thread.is_unresolved() {
                        unresolved_comments
                            .borrow_mut()
                            .push((item.clone(), send.clone()));
                    }
                    top.append(&send);
                }
                item.append(&top);
                let content = gtk::Label::new(Some(&comment.content));
                content.set_xalign(0.0);
                content.set_wrap(true);
                content.set_wrap_mode(gtk::pango::WrapMode::WordChar);
                content.set_selectable(true);
                item.append(&content);
                if thread.id > 0 && comment.id > 0 {
                    let reply = gtk::Button::from_icon_name("mail-reply-sender-symbolic");
                    reply.add_css_class("flat");
                    let description = "Reply in Azure DevOps";
                    reply.set_tooltip_text(Some(description));
                    reply.update_property(&[gtk::accessible::Property::Label(description)]);
                    let (composer, text) = self.reply_composer(context, thread.id, comment.id);
                    let shown = composer.clone();
                    reply.connect_clicked(move |_| {
                        shown.set_visible(true);
                        text.grab_focus();
                    });
                    top.insert_child_after(&reply, Some(&spacer));
                    item.append(&composer);
                }
                section.append(&item);
            }
            self.context_pr_comments.append(&section);
        }
    }

    /// A bar over the comments that sends every unresolved thread to the
    /// agent in one prompt. Left out when no thread is open.
    fn append_send_unresolved_bar(
        &self,
        context: &SelectedPrContext,
        threads: &[crate::azure::PrThread],
        unresolved_comments: &Rc<RefCell<Vec<(gtk::Box, gtk::Button)>>>,
    ) {
        let open: Vec<&crate::azure::PrThread> = threads
            .iter()
            .filter(|thread| thread.is_unresolved() && !thread.comments.is_empty())
            .collect();
        if open.is_empty() {
            return;
        }
        let keys: Vec<(u64, u64, u64)> = open
            .iter()
            .flat_map(|thread| {
                thread
                    .comments
                    .iter()
                    .map(|comment| (context.pull_request.id, thread.id, comment.id))
            })
            .collect();
        let all_sent = {
            let sent = self.sent_pr_comments.borrow();
            keys.iter().all(|key| sent.contains(key))
        };
        let count = match open.len() {
            1 => "1 unresolved thread".to_owned(),
            count => format!("{count} unresolved threads"),
        };
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let label = gtk::Label::new(Some(&count));
        label.add_css_class("dim-label");
        label.set_xalign(0.0);
        label.set_hexpand(true);
        bar.append(&label);
        let content = adw::ButtonContent::builder()
            .icon_name(if all_sent {
                "object-select-symbolic"
            } else {
                "mail-send-symbolic"
            })
            .label("Send all unresolved")
            .build();
        let send = gtk::Button::builder().child(&content).build();
        send.add_css_class("flat");
        send.set_widget_name("pr-send-unresolved");
        send.set_tooltip_text(Some(if all_sent {
            "Sent to the agent; click to send them again"
        } else {
            "Ask the agent to look into all unresolved threads in one prompt"
        }));
        let prompt = crate::azure::unresolved_threads_prompt(&context.pull_request, threads);
        let session_id = context.session_id.clone();
        let workspace = self.clone();
        let comments = unresolved_comments.clone();
        let threads_sent = count.clone();
        send.connect_clicked(move |button| {
            if !workspace.send_agent_prompt(&session_id, &prompt) {
                workspace.overlay.add_toast(adw::Toast::new(
                    "The agent is not connected, so the comments were not sent",
                ));
                return;
            }
            content.set_icon_name("object-select-symbolic");
            button.set_tooltip_text(Some("Sent to the agent; click to send them again"));
            for (item, send) in comments.borrow().iter() {
                item.remove_css_class("pr-comment-new");
                item.add_css_class("pr-comment-sent");
                send.set_icon_name("object-select-symbolic");
                send.set_tooltip_text(Some("Sent to the agent; click to send it again"));
            }
            workspace.remember_sent_pr_comments(keys.iter().copied());
            workspace.overlay.add_toast(adw::Toast::new(&format!(
                "Sent {threads_sent} to the agent"
            )));
        });
        bar.append(&send);
        self.context_pr_comments.append(&bar);
        self.context_pr_comments
            .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    }

    pub(super) fn remember_sent_pr_comments(
        &self,
        keys: impl IntoIterator<Item = (u64, u64, u64)>,
    ) {
        let value = {
            let mut sent = self.sent_pr_comments.borrow_mut();
            let mut added = false;
            for key in keys {
                added |= sent.insert(key);
            }
            if !added {
                return;
            }
            while sent.len() > MAX_SENT_PR_COMMENTS {
                sent.pop_first();
            }
            serde_json::to_value(&*sent)
        };
        if let Ok(value) = value {
            self.save_preference(SENT_PR_COMMENTS_PREFERENCE, value);
        }
    }

    /// A hidden box to write a reply in. Ctrl+Enter posts it and Escape closes it.
    fn reply_composer(
        &self,
        context: &SelectedPrContext,
        thread_id: u64,
        comment_id: u64,
    ) -> (gtk::Box, gtk::TextView) {
        let composer = gtk::Box::new(gtk::Orientation::Vertical, 6);
        composer.set_margin_top(4);
        composer.set_widget_name("pr-reply-composer");
        composer.set_visible(false);
        let text = gtk::TextView::new();
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        text.set_accepts_tab(false);
        text.set_top_margin(6);
        text.set_bottom_margin(6);
        text.set_left_margin(6);
        text.set_right_margin(6);
        text.set_size_request(-1, 72);
        text.update_property(&[gtk::accessible::Property::Label("Reply")]);
        let frame = gtk::Frame::new(None);
        frame.set_child(Some(&text));
        composer.append(&frame);
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let status = gtk::Label::new(None);
        status.add_css_class("caption");
        status.add_css_class("error");
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_wrap(true);
        buttons.append(&status);
        let cancel = gtk::Button::with_label("Cancel");
        let post = gtk::Button::with_label("Reply");
        post.add_css_class("suggested-action");
        post.set_tooltip_text(Some("Post this reply in Azure DevOps (Ctrl+Enter)"));
        post.set_sensitive(false);
        buttons.append(&cancel);
        buttons.append(&post);
        composer.append(&buttons);

        let buffer = text.buffer();
        let empty_post = post.clone();
        buffer.connect_changed(move |buffer| {
            let (start, end) = buffer.bounds();
            empty_post.set_sensitive(!buffer.text(&start, &end, false).trim().is_empty());
        });
        let close = {
            let composer = composer.clone();
            let buffer = buffer.clone();
            let status = status.clone();
            move || {
                buffer.set_text("");
                status.set_text("");
                composer.set_visible(false);
            }
        };
        let cancel_close = close.clone();
        cancel.connect_clicked(move |_| cancel_close());

        let workspace = self.clone();
        let session_id = context.session_id.clone();
        let pr_id = context.pull_request.id;
        let submit = {
            let composer = composer.clone();
            let post = post.clone();
            let cancel = cancel.clone();
            let text = text.clone();
            let status = status.clone();
            move || {
                let (start, end) = buffer.bounds();
                let content = buffer.text(&start, &end, false).trim().to_owned();
                if content.is_empty() || !post.is_sensitive() {
                    return;
                }
                let Some(root) = workspace.session_checkout(&session_id) else {
                    return;
                };
                for widget in [
                    post.upcast_ref::<gtk::Widget>(),
                    cancel.upcast_ref(),
                    text.upcast_ref(),
                ] {
                    widget.set_sensitive(false);
                }
                status.set_text("");
                post.set_label("Posting…");
                let (composer, buffer, post, cancel, text, status) = (
                    composer.clone(),
                    buffer.clone(),
                    post.clone(),
                    cancel.clone(),
                    text.clone(),
                    status.clone(),
                );
                workspace.run_azure(
                    move || {
                        AzureClient::from_environment()
                            .reply(&root, pr_id, thread_id, comment_id, &content)
                    },
                    move |workspace, result| {
                        post.set_label("Reply");
                        for widget in [
                            post.upcast_ref::<gtk::Widget>(),
                            cancel.upcast_ref(),
                            text.upcast_ref(),
                        ] {
                            widget.set_sensitive(true);
                        }
                        match result {
                            Ok(()) => {
                                buffer.set_text("");
                                composer.set_visible(false);
                                workspace.overlay.add_toast(adw::Toast::new("Reply posted"));
                                workspace.load_selected_pr_comments(true);
                            }
                            // Keep the text, so a failed post loses nothing.
                            Err(error) => status.set_text(&format!("Could not post: {error}")),
                        }
                    },
                );
            }
        };
        let post_submit = submit.clone();
        post.connect_clicked(move |_| post_submit());
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(move |_, key, _, state| {
            if matches!(key, gtk::gdk::Key::Return | gtk::gdk::Key::KP_Enter)
                && state.contains(gtk::gdk::ModifierType::CONTROL_MASK)
            {
                submit();
                return glib::Propagation::Stop;
            }
            // Escape closes the reply, not the whole popover.
            if key == gtk::gdk::Key::Escape {
                close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        text.add_controller(keys);
        emacs_keys::install(&text);
        (composer, text)
    }

    pub(super) fn open_selected_pr_context(&self) {
        let Some(context) = self.selected_pr.borrow().clone() else {
            return;
        };
        self.open_pr_link(&context.pull_request.url);
    }

    pub(super) fn open_pr_link(&self, url: &str) {
        let launcher = gtk::UriLauncher::new(url);
        let workspace = self.clone();
        launcher.launch(
            Some(&self.window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Err(error) = result {
                    workspace.show_error(&format!("Could not open the link: {error}"));
                }
            },
        );
    }

    pub(super) fn open_pr_for_project(&self, root: &str) {
        self.prs.root.set_text(root);
        self.render_cached_pr_context(root);
        if self.prs.modal.is_visible() {
            self.refresh_pr_panel(None);
        } else {
            self.prs.modal.present();
        }
    }

    pub(super) fn prepare_pr_panel(&self) {
        if self.prs.root.text().trim().is_empty()
            && let Some(root) = self.preferred_project_root()
        {
            self.prs.root.set_text(&root);
        }
        self.render_cached_pr_context(self.prs.root.text().trim());
        self.refresh_pr_panel(None);
    }

    pub(super) fn handle_pr_control(&self, pending: PendingRequest) {
        match pending.request.command.clone() {
            ControlCommand::PrList(params) => self.list_prs(params, Some(pending), false),
            ControlCommand::PrAcknowledge(params) => self.acknowledge_pr(params, Some(pending)),
            ControlCommand::PrSetAutoReview(params) => {
                self.set_auto_review(params, Some(pending));
            }
            ControlCommand::PrLaunchReview(params) => self.launch_review_control(params, pending),
            _ => unreachable!("caller filters PR commands"),
        }
    }

    pub(super) fn refresh_pr_panel(&self, pending: Option<PendingRequest>) {
        let root = self.prs.root.text().trim().to_owned();
        if root.is_empty() {
            self.render_pr_message("SELECT A PROJECT WITH AN AZURE DEVOPS ORIGIN");
            if let Some(pending) = pending {
                respond_failure(
                    pending,
                    ErrorCode::InvalidParams,
                    "Project root is required",
                    None,
                );
            }
            return;
        }
        self.list_prs(
            PrListParams {
                project_root: PathBuf::from(root),
            },
            pending,
            false,
        );
    }

    /// A poll runs in the background: it stays silent and leaves the dialog's spinner alone.
    fn list_prs(&self, params: PrListParams, pending: Option<PendingRequest>, poll: bool) {
        let Some(store) = self.store.borrow().clone() else {
            self.report_failure(
                pending,
                ErrorCode::InternalError,
                "Workspace is loading",
                "PR state is not available yet".to_owned(),
            );
            return;
        };
        let preferences = self.pr_preferences.borrow().clone();
        let attic = self.paths.attic_dir();
        let requested_key = pr_cache_key(&params.project_root);
        let had_cached = self.pr_context_cache.borrow().contains_key(&requested_key);
        let known_closed = self
            .pr_context_cache
            .borrow()
            .get(&requested_key)
            .map(|context| context.closed_pull_requests.clone())
            .unwrap_or_default();
        // A merged PR stays merged; the others may have closed since.
        let linked = self
            .sessions
            .borrow()
            .values()
            .filter(|session| {
                session
                    .record
                    .project_root
                    .as_deref()
                    .is_some_and(|root| pr_cache_key(root) == requested_key)
            })
            .filter_map(|session| {
                self.session_pr_cache
                    .borrow()
                    .get(&session.record.id)
                    .cloned()
            })
            .filter(|pull_request| !pull_request.is_merged())
            .map(|pull_request| (pull_request.id, pull_request))
            .collect::<BTreeMap<_, _>>();
        if !poll {
            self.prs.loading.set_visible(!had_cached);
        }
        let finish = move |workspace: &Self, result: PersistResult<LoadedPrContext>| match result {
            Ok(loaded) => {
                if !poll {
                    workspace.prs.loading.set_visible(false);
                }
                workspace.update_pr_indicator();
                workspace.cache_pr_context(&loaded.context);
                let linked_before = workspace.linked_pr_ids();
                workspace.match_sessions_to_prs(&loaded.context, &loaded.settled);
                workspace.observe_pr_news(&loaded, &linked_before);
                let is_shelved = workspace.is_shelved_checkout(&loaded.context.project_root);
                if is_shelved {
                    // Its row on the shelf counts what came in.
                    workspace.rebuild_sidebar();
                } else {
                    workspace.remove_merged_reviews(&loaded.context);
                }
                if pr_cache_key(Path::new(workspace.prs.root.text().trim()))
                    == pr_cache_key(&loaded.context.project_root)
                {
                    workspace.prs.updating_toggle.set(true);
                    workspace
                        .prs
                        .auto_review
                        .set_active(loaded.context.auto_review);
                    workspace.prs.updating_toggle.set(false);
                    workspace.render_pr_context(&loaded.context);
                }

                if let Some(pending) = pending {
                    let id = pending.request.id.clone();
                    match serde_json::to_value(&loaded.context) {
                        Ok(value) => {
                            let _ = pending.respond(ControlResponse::success(id, value));
                        }
                        Err(error) => workspace.report_launch_failure(
                            Some(pending),
                            "Could not describe pull requests",
                            error.to_string(),
                        ),
                    }
                }

                if loaded.context.auto_review && !is_shelved {
                    for item in loaded.context.pull_requests.iter().filter(|item| {
                        loaded.changed.contains(&item.pull_request.id)
                            && item
                                .attention
                                .is_some_and(PrAttention::launches_auto_review)
                            && !item.pull_request.is_draft
                            && !item.pull_request.is_own_author
                    }) {
                        workspace.launch_pr_review(
                            &loaded.context.project_root,
                            item,
                            super::sessions::Placement::unattended(),
                            None,
                        );
                    }
                }
            }
            Err(_) if poll => {}
            Err(error) => {
                workspace.prs.loading.set_visible(false);
                if !had_cached
                    && pr_cache_key(Path::new(workspace.prs.root.text().trim())) == requested_key
                {
                    workspace.render_pr_message(&format!("ERROR  {error}"));
                }
                workspace.report_failure(
                    pending,
                    ErrorCode::OperationRefused,
                    "Could not list pull requests",
                    error.to_string(),
                );
            }
        };
        let finish = move |workspace: &Self, result: PersistResult<LoadedPrContext>| {
            finish(workspace, result);
            if poll {
                workspace
                    .pr_polls
                    .set(workspace.pr_polls.get().saturating_sub(1));
            }
        };
        let worker = if poll {
            &self.pr_poll_io
        } else {
            &self.azure_io
        };
        self.run_on(
            worker,
            move || {
                let project_root = params.project_root.canonicalize()?;
                let root_key = project_root.to_string_lossy().to_string();
                let Some(list) = AzureClient::from_environment().list_active(&project_root)? else {
                    return Err("project origin is not an Azure DevOps repository".into());
                };
                // A failed fetch keeps the closed PRs from before, so they do not
                // drop off the Updates page for a poll.
                let closed_pull_requests = AzureClient::from_environment()
                    .recent_closed(
                        &project_root,
                        now_millis().saturating_sub(CLOSED_PR_WINDOW_MILLIS),
                        &known_closed,
                        list.current_user.as_deref(),
                    )
                    .unwrap_or(known_closed);
                let previous = preferences.projects.get(&root_key);
                let reconciliation = reconcile_attention(previous, &list.pull_requests);
                let changed = reconciliation.changed.iter().copied().collect::<Vec<_>>();

                let manager = WorktreeManager::new(attic);
                let worktrees = manager.linked_worktrees(&project_root).unwrap_or_default();
                let layout = manager.layout(&project_root).ok();
                let settled = SettledPrs {
                    merged_checkouts: merged_checkouts(
                        &worktrees,
                        &list.pull_requests,
                        &closed_pull_requests,
                    ),
                    linked: settle_linked_prs(
                        &project_root,
                        linked,
                        &list.pull_requests,
                        &closed_pull_requests,
                    ),
                };
                let pull_requests = list
                    .pull_requests
                    .into_iter()
                    .map(|pull_request| {
                        let worktree_path =
                            worktree_for_branch(&worktrees, &pull_request.source_branch);
                        let attention = reconciliation
                            .state
                            .attention
                            .get(&pull_request.id)
                            .copied();
                        let review_path = review_path(layout.as_ref(), pull_request.id);
                        PrItem {
                            pull_request,
                            attention,
                            worktree_path,
                            review_path,
                        }
                    })
                    .collect();
                Ok(LoadedPrContext {
                    root_key,
                    context: PrContext {
                        project_root,
                        repository: list.repository,
                        current_user: list.current_user,
                        auto_review: reconciliation.state.auto_review,
                        pull_requests,
                        closed_pull_requests,
                    },
                    changed,
                    settled,
                    state: reconciliation.state,
                })
            },
            move |workspace, result| {
                let mut loaded = match result {
                    Ok(loaded) => loaded,
                    Err(error) => return finish(workspace, Err(error)),
                };
                // Merge into the current state: other projects, or the toggle, may have
                // changed while Azure was answering.
                let mut preferences = workspace.pr_preferences.borrow().clone();
                loaded.state.auto_review = preferences.project(&loaded.root_key).auto_review;
                loaded.context.auto_review = loaded.state.auto_review;
                preferences.set_project(loaded.root_key.clone(), loaded.state.clone());
                let value = match serde_json::to_value(&preferences) {
                    Ok(value) => value,
                    Err(error) => return finish(workspace, Err(error.into())),
                };
                *workspace.pr_preferences.borrow_mut() = preferences;
                // The preference write stays on the durable queue with the other writes.
                workspace.run_io(
                    move || {
                        store
                            .set_preference("pullRequests", &value)
                            .map(|()| loaded)
                    },
                    finish,
                );
            },
        );
    }

    fn render_pr_message(&self, text: &str) {
        while let Some(child) = self.prs.list.first_child() {
            self.prs.list.remove(&child);
        }
        let row = adw::ActionRow::builder()
            .title(text)
            .use_markup(false)
            .build();
        row.add_css_class("dim-label");
        self.prs.list.append(&row);
    }

    fn render_pr_context(&self, context: &PrContext) {
        while let Some(child) = self.prs.list.first_child() {
            self.prs.list.remove(&child);
        }
        if context.pull_requests.is_empty() {
            self.render_pr_message("No active pull requests");
            return;
        }
        let columns = PrColumns::new();
        self.prs.list.append(&columns.header());
        for item in &context.pull_requests {
            self.prs.list.append(&self.pr_row(context, item, &columns));
        }
    }

    /// Keeps the project's PRs for the Updates page and shows them there. A
    /// context loaded for a selected session has no closed PRs, so it keeps
    /// the ones the last poll found.
    fn cache_pr_context(&self, context: &PrContext) {
        let key = pr_cache_key(&context.project_root);
        let mut context = context.clone();
        if context.closed_pull_requests.is_empty()
            && let Some(previous) = self.pr_context_cache.borrow().get(&key)
        {
            context.closed_pull_requests = previous.closed_pull_requests.clone();
        }
        self.pr_context_cache.borrow_mut().insert(key, context);
        self.render_pr_updates();
    }

    fn render_cached_pr_context(&self, root: &str) -> bool {
        let key = pr_cache_key(Path::new(root));
        let context = self.pr_context_cache.borrow().get(&key).cloned();
        let Some(context) = context else {
            return false;
        };
        self.prs.updating_toggle.set(true);
        self.prs.auto_review.set_active(context.auto_review);
        self.prs.updating_toggle.set(false);
        self.render_pr_context(&context);
        true
    }

    fn pr_row(&self, context: &PrContext, item: &PrItem, columns: &PrColumns) -> adw::ActionRow {
        let pull_request = &item.pull_request;
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&pull_request.title))
            .subtitle(glib::markup_escape_text(&format!(
                "{} → {}",
                pull_request.source_branch, pull_request.target_branch
            )))
            .subtitle_lines(1)
            .build();
        row.set_tooltip_text(Some(&match &item.review_path {
            Some(location) => format!(
                "{}\nReview runs in {}",
                pull_request.title,
                location.display()
            ),
            None => pull_request.title.clone(),
        }));

        let open = {
            let workspace = self.clone();
            let url = pull_request.url.clone();
            let project_root = context.project_root.clone();
            let pull_request_id = pull_request.id;
            let attention = item.attention;
            move || {
                let launcher = gtk::UriLauncher::new(&url);
                let launch_workspace = workspace.clone();
                launcher.launch(
                    Some(&workspace.window),
                    None::<&gio::Cancellable>,
                    move |result| {
                        if let Err(error) = result {
                            launch_workspace.show_error(&format!("Could not open PR: {error}"));
                        }
                    },
                );
                if let Some(marker) = attention {
                    workspace.acknowledge_pr(
                        PrAcknowledgeParams {
                            project_root: project_root.clone(),
                            pull_request_id,
                            marker,
                        },
                        None,
                    );
                }
            }
        };
        let number = gtk::Button::with_label(&format!("#{}", pull_request.id));
        number.add_css_class("flat");
        number.add_css_class("accent");
        show_pr_owner(&number, pull_request);
        number.set_valign(gtk::Align::Center);
        number.set_tooltip_text(Some(
            "Open in Azure DevOps and mark current attention viewed",
        ));
        let open_number = open.clone();
        number.connect_clicked(move |_| open_number());
        columns.number.add_widget(&number);
        row.add_prefix(&number);

        let pbis = gtk::Box::new(gtk::Orientation::Vertical, 0);
        pbis.set_valign(gtk::Align::Center);
        pbis.set_margin_start(12);
        pbis.set_margin_end(12);
        if pull_request.linked_pbis.is_empty() {
            let empty = gtk::Label::new(Some("—"));
            empty.set_tooltip_text(Some("No linked PBIs"));
            pbis.append(&empty);
        }
        for pbi in &pull_request.linked_pbis {
            let button = gtk::Button::with_label(&format!("#{}", pbi.id));
            button.add_css_class("flat");
            button.add_css_class("accent");
            let description = format!("Open PBI #{}: {}", pbi.id, pbi.title);
            button.set_tooltip_text(Some(&description));
            button.update_property(&[gtk::accessible::Property::Label(&description)]);
            let workspace = self.clone();
            let url = pbi.url.clone();
            button.connect_clicked(move |_| workspace.open_pr_link(&url));
            pbis.append(&button);
        }
        columns.pbis.add_widget(&pbis);
        row.add_suffix(&pbis);

        let author = PrColumns::label(&pull_request.author, &columns.author, 0.0);
        author.set_width_chars(18);
        author.set_max_width_chars(18);
        author.set_ellipsize(gtk::pango::EllipsizeMode::End);
        author.set_tooltip_text(Some(&pull_request.author));
        row.add_suffix(&author);
        row.add_suffix(&PrColumns::date(
            "Created",
            Some(pull_request.created_at),
            &columns.created,
        ));
        // Without its threads, a PR's last activity is not known.
        let updated_at = pull_request
            .total_threads
            .is_some()
            .then_some(pull_request.updated_at);
        row.add_suffix(&PrColumns::date("Updated", updated_at, &columns.updated));
        let (count, description) = match pull_request.total_threads {
            Some(total) => (
                format!("{}/{total}", pull_request.resolved_threads),
                format!(
                    "{} of {total} comment threads resolved",
                    pull_request.resolved_threads
                ),
            ),
            None => ("—".to_owned(), "Comment counts unavailable".to_owned()),
        };
        let comments = PrColumns::label(&count, &columns.comments, 0.5);
        comments.set_tooltip_text(Some(&description));
        comments.update_property(&[gtk::accessible::Property::Label(&description)]);
        row.add_suffix(&comments);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_hexpand(false);
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        actions.append(&spacer);
        if let Some(attention) = item.attention {
            actions.append(&badge(attention_name(attention), "accent"));
        }
        if pull_request.is_draft {
            actions.append(&badge("draft", "dim-label"));
        }
        let view = gtk::Button::builder()
            .icon_name("adw-external-link-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("Open in the browser and mark current attention viewed")
            .build();
        view.add_css_class("flat");
        view.connect_clicked(move |_| open());
        actions.append(&view);
        let launch = gtk::Button::builder()
            .label("Launch")
            .valign(gtk::Align::Center)
            .tooltip_text("Launch an agent or review for this pull request")
            .build();
        let launch_workspace = self.clone();
        let launch_root = context.project_root.clone();
        let launch_item = item.clone();
        launch.connect_clicked(move |_| {
            launch_workspace.open_launch_for_pr(&launch_root, &launch_item)
        });
        actions.append(&launch);
        columns.actions.add_widget(&actions);
        row.add_suffix(&actions);
        row
    }

    fn acknowledge_pr(&self, params: PrAcknowledgeParams, pending: Option<PendingRequest>) {
        let Some(store) = self.store.borrow().clone() else {
            self.report_failure(
                pending,
                ErrorCode::InternalError,
                "Workspace is loading",
                "PR state is not available yet".to_owned(),
            );
            return;
        };
        let root = params.project_root.to_string_lossy().to_string();
        let mut preferences = self.pr_preferences.borrow().clone();
        let current = preferences.project(&root);
        let acknowledged = current.attention.get(&params.pull_request_id) == Some(&params.marker);
        let updated = acknowledge_attention(&current, &[(params.pull_request_id, params.marker)]);
        preferences.set_project(root, updated);
        let value = match serde_json::to_value(&preferences) {
            Ok(value) => value,
            Err(error) => {
                self.report_launch_failure(pending, "Could not encode PR state", error.to_string());
                return;
            }
        };
        self.run_io(
            move || store.set_preference("pullRequests", &value),
            move |workspace, result| match result {
                Ok(()) => {
                    *workspace.pr_preferences.borrow_mut() = preferences;
                    workspace.update_pr_indicator();
                    if let Some(pending) = pending {
                        let id = pending.request.id.clone();
                        let _ = pending.respond(ControlResponse::success(
                            id,
                            serde_json::json!({ "acknowledged": acknowledged }),
                        ));
                    } else if workspace.prs.modal.is_visible() {
                        workspace.refresh_pr_panel(None);
                    }
                }
                Err(error) => workspace.report_launch_failure(
                    pending,
                    "Could not save PR state",
                    error.to_string(),
                ),
            },
        );
    }

    pub(super) fn set_auto_review(
        &self,
        params: PrSetAutoReviewParams,
        pending: Option<PendingRequest>,
    ) {
        let Some(store) = self.store.borrow().clone() else {
            self.report_failure(
                pending,
                ErrorCode::InternalError,
                "Workspace is loading",
                "PR state is not available yet".to_owned(),
            );
            return;
        };
        let root = params.project_root.to_string_lossy().to_string();
        let mut preferences = self.pr_preferences.borrow().clone();
        let mut state = preferences.project(&root);
        state.auto_review = params.enabled;
        preferences.set_project(root, state);
        let value = match serde_json::to_value(&preferences) {
            Ok(value) => value,
            Err(error) => {
                self.report_launch_failure(
                    pending,
                    "Could not encode PR settings",
                    error.to_string(),
                );
                return;
            }
        };
        self.run_io(
            move || store.set_preference("pullRequests", &value),
            move |workspace, result| match result {
                Ok(()) => {
                    *workspace.pr_preferences.borrow_mut() = preferences;
                    workspace.update_pr_indicator();
                    if let Some(pending) = pending {
                        let id = pending.request.id.clone();
                        let _ = pending.respond(ControlResponse::success(
                            id,
                            serde_json::json!({ "enabled": params.enabled }),
                        ));
                    }
                }
                Err(error) => workspace.report_launch_failure(
                    pending,
                    "Could not save PR settings",
                    error.to_string(),
                ),
            },
        );
    }

    fn launch_review_control(&self, params: PrLaunchReviewParams, pending: PendingRequest) {
        let project_root = params.project_root;
        let load_root = project_root.clone();
        let pull_request_id = params.pull_request_id;
        let attic = self.paths.attic_dir();
        self.run_azure(
            move || {
                let Some(list) = AzureClient::from_environment().list_active(&load_root)? else {
                    return Err("project origin is not an Azure DevOps repository".into());
                };
                let pull_request = list
                    .pull_requests
                    .into_iter()
                    .find(|pull_request| pull_request.id == pull_request_id)
                    .ok_or("active pull request was not found")?;
                let worktrees = WorktreeManager::new(attic)
                    .linked_worktrees(&load_root)
                    .unwrap_or_default();
                let worktree_path = worktree_for_branch(&worktrees, &pull_request.source_branch);
                Ok(PrItem {
                    pull_request,
                    attention: None,
                    worktree_path,
                    review_path: None,
                })
            },
            move |workspace, result| match result {
                Ok(item) => workspace.launch_pr_review(
                    &project_root,
                    &item,
                    super::sessions::Placement::in_background(),
                    Some(pending),
                ),
                Err(error) => workspace.report_failure(
                    Some(pending),
                    ErrorCode::OperationRefused,
                    "Could not launch PR review",
                    error.to_string(),
                ),
            },
        );
    }

    fn launch_pr_review(
        &self,
        project_root: &Path,
        item: &PrItem,
        placement: super::sessions::Placement,
        pending: Option<PendingRequest>,
    ) {
        let settings = self.pr_preferences.borrow().review.clone();
        self.launch_pr_review_with_params(
            project_root,
            item,
            CreateSessionParams {
                kind: settings.agent,
                command: None,
                args: settings.args(),
                cwd: None,
                name: None,
                project_root: None,
                worktree_path: None,
                initial_input: Some(settings.prompt(item.pull_request.id)),
                independent: false,
            },
            placement,
            pending,
        );
    }

    /// A review never takes the selection: it can start while the user is
    /// typing elsewhere.
    pub(super) fn launch_pr_review_with_params(
        &self,
        project_root: &Path,
        item: &PrItem,
        mut params: CreateSessionParams,
        placement: super::sessions::Placement,
        pending: Option<PendingRequest>,
    ) {
        // Before the review gets a checkout.
        if self.is_shelved_checkout(project_root) {
            self.report_failure(
                pending,
                ErrorCode::OperationRefused,
                "Could not start the review",
                shelf_ui::ShelvedProject::new(project_root).to_string(),
            );
            return;
        }
        let project_root = project_root.to_path_buf();
        let pull_request = item.pull_request.clone();
        let attic = self.paths.attic_dir();
        let checkout_root = project_root.clone();
        params.project_root = Some(project_root);
        params
            .name
            .get_or_insert_with(|| format!("review: PR #{}", pull_request.id));
        if status_ui::is_agent(params.kind) {
            let CreateSessionParams {
                kind,
                args,
                initial_input,
                ..
            } = &mut params;
            crate::review_comments::add_instructions(*kind, args, initial_input);
        }
        // Each review gets its own detached checkout, so it never runs in a
        // worktree the user is editing and a repeat review reuses it.
        self.run_slow(
            move || {
                WorktreeManager::new(attic).review_checkout(
                    &checkout_root,
                    pull_request.id,
                    &pull_request.source_branch,
                )
            },
            move |workspace, result| match result {
                Ok(worktree_path) => {
                    params.cwd = Some(worktree_path.clone());
                    params.worktree_path = Some(worktree_path);
                    workspace.launch_session(params, None, Some(placement), pending);
                }
                Err(error) => workspace.report_failure(
                    pending,
                    ErrorCode::OperationRefused,
                    "Could not prepare the PR review checkout",
                    error.to_string(),
                ),
            },
        );
    }

    pub(super) fn pr_attention_count(&self) -> usize {
        self.pr_preferences
            .borrow()
            .projects
            .iter()
            .filter(|(root, _)| !self.is_shelved_checkout(Path::new(root)))
            .map(|(_, state)| state.attention.len())
            .sum()
    }

    pub(super) fn update_pr_indicator(&self) {
        let count = self.pr_attention_count();
        self.menus.set_pull_request_attention(count);
        let session_ids = self.sessions.borrow().keys().cloned().collect::<Vec<_>>();
        for id in session_ids {
            self.refresh_session_pr_button(&id);
        }
        // The project headers also carry the attention dot.
        self.rebuild_sidebar();
    }

    pub(super) fn pr_attention(&self, root: &Path, id: u64) -> Option<PrAttention> {
        self.pr_preferences
            .borrow()
            .projects
            .get(&pr_cache_key(root))?
            .attention
            .get(&id)
            .copied()
    }

    /// `None` for a project without Azure DevOps, else how many PRs have unseen activity.
    pub(super) fn project_pr_attention(&self, root: &str) -> Option<usize> {
        let projects = self.azure_projects.borrow();
        let key = projects.get(root)?.as_ref()?;
        Some(
            self.pr_preferences
                .borrow()
                .projects
                .get(key)
                .map_or(0, |state| state.attention.len()),
        )
    }

    pub(super) fn has_unchecked_projects(&self, roots: &[String]) -> bool {
        let projects = self.azure_projects.borrow();
        roots.iter().any(|root| !projects.contains_key(root))
    }

    /// Polls while an agtk window has focus, so the PR state is current when
    /// seen, and less often while agents may wait for news on their PR.
    fn poll_pull_requests_if_due(&self) {
        let focused = self
            .application
            .windows()
            .iter()
            .any(|window| window.is_active());
        let Some(interval) = pr_poll_interval(focused, self.has_agents_on_azure()) else {
            return;
        };
        let due = self
            .pr_polled_at
            .get()
            .is_none_or(|polled_at| polled_at.elapsed() >= interval);
        if due {
            self.poll_pull_requests();
        }
    }

    /// Types a prompt into an agent and submits it right away. The agent CLI queues
    /// it if a turn is running. A draft is kept: the prompt goes after it.
    /// Returns false when the session has no live terminal to type into.
    pub(super) fn send_agent_prompt(&self, session_id: &str, prompt: &str) -> bool {
        let target = self
            .sessions
            .borrow()
            .get(session_id)
            .filter(|session| session.control.is_some())
            .map(|session| {
                let has_text = crate::agent_status::rules_for(session.record.kind)
                    .composer_has_text(&status_ui::screen_text(&session.terminal));
                (
                    session.terminal.clone(),
                    session.input_tracker.clone(),
                    has_text,
                )
            });
        let Some((terminal, tracker, has_text)) = target else {
            return false;
        };
        // Terminal input can re-enter session callbacks: all session borrows are released.
        self.note_own_prompt(session_id);
        self.mark_agent_busy(session_id);
        let separator = if has_text { "\n\n" } else { "" };
        let submitted = self.send_as(session_id, PromptSender::Agtk, || {
            terminal.paste_text(&format!("{separator}{prompt}"));
            terminal.feed_child(b"\r");
            tracker.borrow_mut().push("\r")
        });
        if let Some(input) = submitted {
            self.record_typed_input(session_id, input, PromptSender::Agtk);
        }
        true
    }

    /// Finds the Azure DevOps projects in the sidebar and refreshes their PR attention.
    /// Inactive projects show no PR button, so they are not polled. The row of a
    /// shelved one counts the updates on the user's own PRs.
    pub(super) fn poll_pull_requests(&self) {
        if self.store.borrow().is_none() || self.pr_polls.get() > 0 {
            return;
        }
        self.pr_polled_at.set(Some(std::time::Instant::now()));
        let roots = self
            .project_summaries()
            .into_iter()
            .filter(|project| project.is_active || project.shelved_at.is_some())
            .map(|project| project.root)
            .collect::<Vec<_>>();
        if roots.is_empty() {
            return;
        }
        {
            let mut projects = self.azure_projects.borrow_mut();
            for root in &roots {
                projects.entry(root.clone()).or_insert(None);
            }
        }
        self.pr_polls.set(1);
        self.run_on(
            &self.pr_poll_io,
            move || {
                let client = AzureClient::from_environment();
                Ok(roots
                    .into_iter()
                    .map(|root| {
                        let path = Path::new(&root);
                        let key = client
                            .repository(path)
                            .ok()
                            .flatten()
                            .and_then(|_| path.canonicalize().ok())
                            .map(|path| path.to_string_lossy().to_string());
                        (root, key)
                    })
                    .collect::<Vec<_>>())
            },
            |workspace, result| {
                let checked = result.unwrap_or_default();
                let azure = checked
                    .iter()
                    .filter(|(_, key)| key.is_some())
                    .map(|(root, _)| PathBuf::from(root))
                    .collect::<Vec<_>>();
                workspace.azure_projects.borrow_mut().extend(checked);
                workspace.pr_polls.set(azure.len());
                workspace.rebuild_sidebar();
                for project_root in azure {
                    workspace.list_prs(PrListParams { project_root }, None, true);
                }
            },
        );
    }
}

fn paths_match(left: Option<&Path>, right: Option<&Path>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            left.canonicalize().unwrap_or_else(|_| left.to_path_buf())
                == right.canonicalize().unwrap_or_else(|_| right.to_path_buf())
        }
        _ => false,
    }
}

fn pr_context_from_list(
    project_root: PathBuf,
    list: AzurePrList,
    state: &PrProjectState,
    worktrees: &[PorcelainWorktree],
    layout: Option<&WorktreeLayout>,
) -> PrContext {
    let pull_requests = list
        .pull_requests
        .into_iter()
        .map(|pull_request| {
            let worktree_path = worktree_for_branch(worktrees, &pull_request.source_branch);
            PrItem {
                attention: state.attention.get(&pull_request.id).copied(),
                review_path: review_path(layout, pull_request.id),
                pull_request,
                worktree_path,
            }
        })
        .collect();
    PrContext {
        project_root,
        repository: list.repository,
        current_user: list.current_user,
        auto_review: state.auto_review,
        pull_requests,
        closed_pull_requests: Vec::new(),
    }
}

/// Where `WorktreeManager::review_checkout` puts the review of one PR.
fn review_path(layout: Option<&WorktreeLayout>, pull_request_id: u64) -> Option<PathBuf> {
    layout?.review_path(pull_request_id).ok()
}

/// The checkout working on PR source branch `branch`: one whose local branch
/// has that name, else one whose branch tracks it under another local name.
fn worktree_for_branch(worktrees: &[PorcelainWorktree], branch: &str) -> Option<PathBuf> {
    worktrees
        .iter()
        .find(|worktree| worktree.branch.as_deref() == Some(branch))
        .or_else(|| worktrees.iter().find(|worktree| worktree.works_on(branch)))
        .map(|worktree| worktree.path.clone())
}

/// The PR whose source branch is local branch `branch`, or the remote branch it tracks.
fn pr_for_local_branch<'a>(
    context: &'a PrContext,
    worktrees: &[PorcelainWorktree],
    branch: &str,
) -> Option<&'a PrItem> {
    let upstream = worktrees
        .iter()
        .find(|worktree| worktree.branch.as_deref() == Some(branch))
        .and_then(|worktree| worktree.upstream.as_deref());
    let find = |name: &str| {
        context
            .pull_requests
            .iter()
            .find(|item| item.pull_request.source_branch == name)
    };
    find(branch).or_else(|| upstream.and_then(find))
}

pub(super) fn pr_cache_key(root: &Path) -> String {
    root.canonicalize()
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// The PR number in the name of a session that `launch_pr_review` started.
pub(super) fn review_pr_id(name: &str) -> Option<u64> {
    name.strip_prefix("review: PR #")?.trim().parse().ok()
}

pub(super) fn in_project(record: &SessionRecord, context: &PrContext) -> bool {
    record
        .project_root
        .as_deref()
        .is_some_and(|root| pr_cache_key(root) == pr_cache_key(&context.project_root))
}

/// The PR a session works on: the one it reviews, else the one whose branch
/// its worktree has checked out.
fn session_pr_from_context(record: &SessionRecord, context: &PrContext) -> Option<AzurePr> {
    if !in_project(record, context) {
        return None;
    }
    if let Some(id) = review_pr_id(&record.name)
        && let Some(item) = context
            .pull_requests
            .iter()
            .find(|item| item.pull_request.id == id)
    {
        return Some(item.pull_request.clone());
    }
    let worktree = pr_cache_key(record.worktree_path.as_deref().or(record.cwd.as_deref())?);
    context
        .pull_requests
        .iter()
        .find(|item| {
            item.worktree_path
                .iter()
                .chain(item.review_path.iter())
                .any(|path| pr_cache_key(path) == worktree)
        })
        .map(|item| item.pull_request.clone())
}

fn active_pr(context: &PrContext, id: u64) -> Option<&AzurePr> {
    context
        .pull_requests
        .iter()
        .map(|item| &item.pull_request)
        .find(|pull_request| pull_request.id == id)
}

/// The PR of a session in the project after a poll. An active one comes first.
/// A merged one stays with the session until it works on another PR; an
/// abandoned one leaves it.
fn linked_session_pr(
    record: &SessionRecord,
    cached: Option<&AzurePr>,
    context: &PrContext,
    settled: &SettledPrs,
) -> Option<AzurePr> {
    if let Some(active) = session_pr_from_context(record, context) {
        return Some(active);
    }
    let mut merged = None;
    if let Some(cached) = cached {
        // A PR matched from the agent's edits stays while it is active.
        if let Some(active) = active_pr(context, cached.id) {
            return Some(active.clone());
        }
        let now = if cached.is_merged() {
            Some(cached)
        } else {
            settled.linked.iter().find(|linked| linked.id == cached.id)
        };
        match now {
            Some(now) if now.is_merged() => merged = Some(now),
            Some(_) => {}
            // Azure did not say what became of it: ask again on the next poll.
            None => return Some(cached.clone()),
        }
    }
    let checkout = record
        .worktree_path
        .as_deref()
        .or(record.cwd.as_deref())
        .map(pr_cache_key);
    let on_branch = settled
        .merged_checkouts
        .iter()
        .find(|(path, _)| checkout.as_deref() == Some(pr_cache_key(path).as_str()))
        .map(|(_, pull_request)| pull_request);
    match (merged, on_branch) {
        // The session went on to a later PR that agtk never saw open.
        (Some(merged), Some(later)) if later.closed_at > merged.closed_at => Some(later.clone()),
        (merged, on_branch) => merged.or(on_branch).cloned(),
    }
}

/// The last merged PR of each checkout that is still on its source branch. A
/// branch that PRs merge into, such as main, is not one PR's own.
fn merged_checkouts(
    worktrees: &[PorcelainWorktree],
    active: &[AzurePr],
    closed: &[AzurePr],
) -> Vec<(PathBuf, AzurePr)> {
    let targets = active
        .iter()
        .chain(closed)
        .map(|pull_request| pull_request.target_branch.as_str())
        .collect::<BTreeSet<_>>();
    worktrees
        .iter()
        .filter_map(|worktree| {
            closed
                .iter()
                .filter(|pull_request| {
                    pull_request.is_merged()
                        && !targets.contains(pull_request.source_branch.as_str())
                        && worktree.works_on(&pull_request.source_branch)
                })
                .max_by_key(|pull_request| pull_request.closed_at)
                .map(|pull_request| (worktree.path.clone(), pull_request.clone()))
        })
        .collect()
}

/// What became of the linked PRs that are no longer active. The list of closed
/// PRs is short, so one that is not in it is looked up.
fn settle_linked_prs(
    project_root: &Path,
    linked: BTreeMap<u64, AzurePr>,
    active: &[AzurePr],
    closed: &[AzurePr],
) -> Vec<AzurePr> {
    let client = AzureClient::from_environment();
    linked
        .into_values()
        .filter(|linked| !active.iter().any(|active| active.id == linked.id))
        .filter_map(
            |linked| match closed.iter().find(|closed| closed.id == linked.id) {
                Some(closed) => Some(closed.clone()),
                None => client.with_current_status(project_root, &linked).ok(),
            },
        )
        .collect()
}

/// Fills a PR button while the PR is out for review, in the color of its owner.
fn show_pr_style(button: &gtk::Button, pull_request: &AzurePr) {
    show_pr_owner(button, pull_request);
    if pull_request.is_in_review() {
        button.add_css_class("pr-in-review");
    } else {
        button.remove_css_class("pr-in-review");
    }
}

/// Gives a PR button the color that says whether the user wrote the PR.
fn show_pr_owner(button: &gtk::Button, pull_request: &AzurePr) {
    let (class, other) = if pull_request.is_own_author {
        ("pr-own", "pr-of-others")
    } else {
        ("pr-of-others", "pr-own")
    };
    button.add_css_class(class);
    button.remove_css_class(other);
}

/// The sidebar caption for a session's PR: the subject, led by the author unless it is yours.
fn pr_caption(pull_request: &AzurePr) -> String {
    if pull_request.is_own_author || pull_request.author.is_empty() {
        pull_request.title.clone()
    } else {
        format!("{} · {}", pull_request.author, pull_request.title)
    }
}

const fn attention_name(attention: PrAttention) -> &'static str {
    match attention {
        PrAttention::New => "new",
        PrAttention::Published => "published",
        PrAttention::Review => "review",
    }
}

fn badge(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("caption-heading");
    label.add_css_class(class);
    label.set_valign(gtk::Align::Center);
    label
}

#[cfg(test)]
mod tests {
    use super::{
        AWAY_PR_POLL_INTERVAL, PR_POLL_INTERVAL, SettledPrs, linked_session_pr, merged_checkouts,
        pr_caption, pr_date, pr_poll_interval, review_pr_id, session_pr_from_context,
        worktree_for_branch,
    };
    use crate::azure::{AzurePr, AzureRepoRef, PrContext, PrItem};
    use crate::persist::SessionRecord;
    use crate::worktrees::PorcelainWorktree;
    use std::path::PathBuf;

    fn pull_request(id: u64, branch: &str) -> AzurePr {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": format!("Review {branch}"), "author": "Colleague",
            "isOwnAuthor": false, "isDraft": false, "sourceBranch": branch,
            "targetBranch": "main", "createdAt": 0, "updatedAt": 0, "latestReviewAt": 0,
            "mergeStatus": "succeeded", "reviewerVotes": [], "unresolvedThreads": 0,
            "url": format!("https://dev.azure.com/org/project/_git/repo/pullrequest/{id}")
        }))
        .unwrap()
    }

    fn context(project: &std::path::Path) -> PrContext {
        PrContext {
            project_root: project.to_owned(),
            repository: AzureRepoRef {
                org_url: "https://dev.azure.com/org".to_owned(),
                project: "project".to_owned(),
                repository: "repo".to_owned(),
            },
            current_user: None,
            auto_review: false,
            pull_requests: vec![
                PrItem {
                    pull_request: pull_request(42, "feature"),
                    attention: None,
                    worktree_path: Some(project.join("wt/feature")),
                    review_path: None,
                },
                PrItem {
                    pull_request: pull_request(44, "later"),
                    attention: None,
                    worktree_path: None,
                    review_path: Some(project.join("wt/pr-44")),
                },
            ],
            closed_pull_requests: Vec::new(),
        }
    }

    fn record(name: &str, project: &std::path::Path, cwd: &std::path::Path) -> SessionRecord {
        let mut record = SessionRecord::discovered("codex-1", PathBuf::from("/tmp/a.sock"));
        record.name = name.to_owned();
        record.project_root = Some(project.to_owned());
        record.cwd = Some(cwd.to_owned());
        record
    }

    #[test]
    fn polls_go_on_without_focus_while_agents_wait_for_news() {
        assert_eq!(pr_poll_interval(true, false), Some(PR_POLL_INTERVAL));
        assert_eq!(pr_poll_interval(false, true), Some(AWAY_PR_POLL_INTERVAL));
        assert_eq!(pr_poll_interval(false, false), None);
    }

    #[test]
    fn only_a_review_session_name_carries_a_pr_number() {
        assert_eq!(review_pr_id("review: PR #42"), Some(42));
        assert_eq!(review_pr_id("review: PR #x"), None);
        assert_eq!(review_pr_id("PR #42"), None);
    }

    #[test]
    fn a_pr_date_has_the_time_this_year_and_the_year_before_that() {
        let time =
            |year, month, day| glib::DateTime::from_local(year, month, day, 9, 5, 0.0).unwrap();
        let now = time(2026, 12, 23);

        assert!(pr_date(&now, &time(2026, 1, 2)).ends_with(" 2, 09:05"));
        assert!(pr_date(&now, &time(2025, 12, 30)).ends_with(" 30, 2025"));
    }

    #[test]
    fn a_pr_caption_names_the_author_unless_it_is_you() {
        let mut pull_request = pull_request(42, "feature");
        assert_eq!(pr_caption(&pull_request), "Colleague · Review feature");
        pull_request.is_own_author = true;
        assert_eq!(pr_caption(&pull_request), "Review feature");
    }

    #[test]
    fn a_review_links_by_name_even_from_the_main_checkout() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path();
        let context = context(project);
        let review = record("review: PR #44", project, project);
        assert_eq!(
            session_pr_from_context(&review, &context).map(|pr| pr.id),
            Some(44)
        );
    }

    #[test]
    fn a_review_with_a_custom_session_name_links_through_its_checkout() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path();
        let context = context(project);
        let review = record("My review", project, &project.join("wt/pr-44"));
        assert_eq!(
            session_pr_from_context(&review, &context).map(|pr| pr.id),
            Some(44)
        );
    }

    #[test]
    fn other_sessions_link_through_their_worktree() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path();
        std::fs::create_dir_all(project.join("wt/feature")).unwrap();
        let context = context(project);
        let on_branch = record("Codex 3", project, &project.join("wt/feature"));
        assert_eq!(
            session_pr_from_context(&on_branch, &context).map(|pr| pr.id),
            Some(42)
        );
        let elsewhere = record("Codex 4", project, project);
        assert_eq!(session_pr_from_context(&elsewhere, &context), None);
        let other_project = record(
            "Codex 5",
            &project.join("other"),
            &project.join("wt/feature"),
        );
        assert_eq!(session_pr_from_context(&other_project, &context), None);
    }

    fn checkout(path: &str, branch: &str, upstream: Option<&str>) -> PorcelainWorktree {
        PorcelainWorktree {
            path: PathBuf::from(path),
            head: None,
            branch: Some(branch.to_owned()),
            upstream: upstream.map(str::to_owned),
            detached: false,
            locked: false,
            prunable: false,
        }
    }

    fn closed(id: u64, branch: &str, status: &str, closed_at: u64) -> AzurePr {
        AzurePr {
            status: status.to_owned(),
            closed_at: Some(closed_at),
            ..pull_request(id, branch)
        }
    }

    #[test]
    fn a_merged_pr_stays_with_its_session_until_the_next_pr() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path();
        std::fs::create_dir_all(project.join("wt/feature")).unwrap();
        let context = context(project);
        let session = record("Codex 3", project, project);
        let cached = pull_request(7, "old");
        let link = |cached: &AzurePr, settled: &SettledPrs| {
            linked_session_pr(&session, Some(cached), &context, settled)
                .map(|pr| (pr.id, pr.status))
        };
        let settled = |status: &str| SettledPrs {
            linked: vec![closed(7, "old", status, 5)],
            ..SettledPrs::default()
        };
        let merged = Some((7, "completed".to_owned()));
        assert_eq!(link(&cached, &settled("completed")), merged);
        assert_eq!(link(&cached, &settled("abandoned")), None);
        // Azure could not describe it, so nothing is known to have changed.
        let unknown = SettledPrs::default();
        assert_eq!(link(&cached, &unknown), Some((7, "active".to_owned())));
        // Later polls do not look a merged PR up again.
        let cached = closed(7, "old", "completed", 5);
        assert_eq!(link(&cached, &unknown), merged);
        let moved_on = record("Codex 3", project, &project.join("wt/feature"));
        assert_eq!(
            linked_session_pr(&moved_on, Some(&cached), &context, &unknown).map(|pr| pr.id),
            Some(42)
        );
    }

    #[test]
    fn a_session_links_to_the_last_merged_pr_of_its_branch() {
        let fixture = tempfile::tempdir().unwrap();
        let project = fixture.path();
        let context = context(project);
        let done = project.join("wt/done");
        std::fs::create_dir_all(&done).unwrap();
        let worktrees = [
            checkout(project.to_str().unwrap(), "main", Some("main")),
            checkout(done.to_str().unwrap(), "done", None),
        ];
        let mut release = closed(4, "main", "completed", 40);
        release.target_branch = "production".to_owned();
        let settled = SettledPrs {
            linked: Vec::new(),
            merged_checkouts: merged_checkouts(
                &worktrees,
                &[],
                &[
                    release,
                    closed(3, "done", "abandoned", 30),
                    closed(2, "done", "completed", 20),
                    closed(1, "done", "completed", 10),
                ],
            ),
        };
        let link = |cwd: &std::path::Path, cached: Option<&AzurePr>| {
            linked_session_pr(&record("Codex", project, cwd), cached, &context, &settled)
                .map(|pr| pr.id)
        };
        assert_eq!(link(&done, None), Some(2));
        // Of two merged PRs, the later one is the session's.
        assert_eq!(link(&done, Some(&closed(9, "x", "completed", 5))), Some(2));
        assert_eq!(link(&done, Some(&closed(9, "x", "completed", 50))), Some(9));
        // A release PR from main does not mark every session in the main checkout.
        assert_eq!(link(project, None), None);
    }

    #[test]
    fn a_pr_links_to_the_worktree_with_its_branch_name() {
        let worktrees = [
            checkout("/wt/main", "main", Some("main")),
            checkout("/wt/feature", "feat/x", Some("feat/x")),
        ];
        assert_eq!(
            worktree_for_branch(&worktrees, "feat/x"),
            Some(PathBuf::from("/wt/feature"))
        );
    }

    #[test]
    fn a_pr_links_to_a_worktree_whose_branch_tracks_it_under_another_name() {
        let worktrees = [
            checkout("/wt/main", "main", Some("main")),
            checkout(
                "/wt/trade-data",
                "sample-app-trade-data",
                Some("feat/20261124_246982_trade_data_to_dmp"),
            ),
        ];
        assert_eq!(
            worktree_for_branch(&worktrees, "feat/20261124_246982_trade_data_to_dmp"),
            Some(PathBuf::from("/wt/trade-data"))
        );
    }

    #[test]
    fn the_local_branch_name_wins_over_a_tracking_branch() {
        let worktrees = [
            checkout("/wt/tracker", "other-name", Some("feat/x")),
            checkout("/wt/exact", "feat/x", None),
        ];
        assert_eq!(
            worktree_for_branch(&worktrees, "feat/x"),
            Some(PathBuf::from("/wt/exact"))
        );
    }

    #[test]
    fn a_branch_without_upstream_links_only_by_name() {
        let worktrees = [checkout("/wt/local", "local-only", None)];
        assert_eq!(worktree_for_branch(&worktrees, "feat/x"), None);
        assert_eq!(
            worktree_for_branch(&worktrees, "local-only"),
            Some(PathBuf::from("/wt/local"))
        );
    }
}
