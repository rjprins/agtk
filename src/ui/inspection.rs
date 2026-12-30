use super::*;
use crate::changes::ChangeStatus;

impl Workspace {
    pub(super) fn app_state(&self) -> AppState {
        let selected_session_id = self.selected_session_id();
        let pinned_session_id = self.pinned_session_id();
        let mut waiting_on_others = self.waiting_on_others_summaries();
        let facts = self.queue_facts();
        let mut sessions = self
            .sessions
            .borrow()
            .iter()
            .map(|(id, session)| SessionSummary {
                id: id.clone(),
                name: session.record.name.clone(),
                kind: session.record.kind,
                state: session.record.state,
                is_selected: selected_session_id.as_deref() == Some(id.as_str()),
                is_pinned: pinned_session_id.as_deref() == Some(id.as_str()),
                cwd: session.record.cwd.clone(),
                project_root: session.record.project_root.clone(),
                worktree_path: session.record.worktree_path.clone(),
                conversation_id: session.record.conversation_id.clone(),
                created_at: session.record.created_at,
                state_changed_at: session.record.state_changed_at,
                position: session.record.position,
                parked_at: session.record.parked_at,
                parked_until: session.record.parked_until,
                is_always_on: session.record.always_on,
                is_shelved: self.record_is_shelved(&session.record),
                waiting_since: session.record.waiting_since,
                started_by: session.record.started_by.clone(),
                waiting_on_others: waiting_on_others.remove(id),
                asks: asks_ui::summaries(
                    &session.record,
                    facts.get(id).copied().unwrap_or_default(),
                ),
                done_at: self.standing_done_at(&session.record),
                notifies_when_done: self.agent_listeners(id),
            })
            .collect::<Vec<_>>();
        sessions.sort_by(|left, right| (left.position, &left.id).cmp(&(right.position, &right.id)));

        AppState {
            instance: self.paths.name().as_str().to_owned(),
            protocol_version: PROTOCOL_VERSION,
            selected_session_id,
            pinned_session_id,
            nudge: self.changes.pinned.nudge(),
            focus_mode: self.focus_summary(),
            appearance: self.appearance_summary(),
            shortcuts: self.shortcut_summaries(),
            window: WindowState {
                width: self.window.width(),
                height: self.window.height(),
                // Every toplevel, so other agtk windows and their dialogs count too.
                is_active: gtk::Window::list_toplevels()
                    .into_iter()
                    .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                    .any(|window| window.is_active()),
            },
            projects: self.project_summaries(),
            worktree_groups: self.worktree_group_summaries(),
            sessions,
            attention: AttentionSummary {
                count: self.your_turn_count(&facts) + self.pr_attention_count(),
            },
        }
    }

    pub(super) fn session_summary(&self, id: &str) -> Result<SessionSummary, String> {
        let selected_session_id = self.selected_session_id();
        let facts = self.queue_facts().remove(id).unwrap_or_default();
        let sessions = self.sessions.borrow();
        let session = sessions
            .get(id)
            .ok_or_else(|| format!("session disappeared before it could be described: {id}"))?;
        Ok(SessionSummary {
            id: id.to_owned(),
            name: session.record.name.clone(),
            kind: session.record.kind,
            state: session.record.state,
            is_selected: selected_session_id.as_deref() == Some(id),
            is_pinned: self.is_pinned(id),
            cwd: session.record.cwd.clone(),
            project_root: session.record.project_root.clone(),
            worktree_path: session.record.worktree_path.clone(),
            conversation_id: session.record.conversation_id.clone(),
            created_at: session.record.created_at,
            state_changed_at: session.record.state_changed_at,
            position: session.record.position,
            parked_at: session.record.parked_at,
            parked_until: session.record.parked_until,
            is_always_on: session.record.always_on,
            is_shelved: self.record_is_shelved(&session.record),
            waiting_since: session.record.waiting_since,
            started_by: session.record.started_by.clone(),
            waiting_on_others: self.waiting_on_others_summaries().remove(id),
            asks: asks_ui::summaries(&session.record, facts),
            done_at: self.standing_done_at(&session.record),
            notifies_when_done: self.agent_listeners(id),
        })
    }

    pub(super) fn ui_inspection(&self) -> UiInspection {
        let selected_session_id = self.selected_session_id();
        let sessions = self.sessions.borrow();
        let mut session_ids = sessions.keys().cloned().collect::<Vec<_>>();
        session_ids.sort();
        let is_truncated = session_ids.len() > MAX_INSPECTED_SESSIONS;

        let session_nodes: Vec<UiNode> = session_ids
            .into_iter()
            .take(MAX_INSPECTED_SESSIONS)
            .filter_map(|id| {
                let session = sessions.get(&id)?;
                let row = session.row(self.window_id)?;
                Some(UiNode {
                    id: format!("session-{id}"),
                    role: "terminal-session".to_owned(),
                    label: Some(session.record.name.clone()),
                    // The rows of its asks can stand for it in the queue.
                    is_visible: row.row.is_visible() && row.row.parent().is_some(),
                    is_enabled: row.row.is_sensitive(),
                    is_selected: selected_session_id.as_deref() == Some(id.as_str()),
                    bounds: widget_bounds(&row.row, &self.window),
                    children: vec![
                        UiNode {
                            id: format!("session-caption-{id}"),
                            role: "label".to_owned(),
                            label: Some(row.worktree_label.text().to_string()),
                            is_visible: row.worktree_label.is_visible(),
                            is_enabled: true,
                            is_selected: false,
                            bounds: widget_bounds(&row.worktree_label, &self.window),
                            children: Vec::new(),
                        },
                        UiNode {
                            id: format!("session-state-{id}"),
                            role: "status".to_owned(),
                            label: Some(format!("{:?}", session.record.state).to_lowercase()),
                            is_visible: row.state_label.is_visible(),
                            is_enabled: true,
                            is_selected: false,
                            bounds: widget_bounds(&row.state_label, &self.window),
                            children: Vec::new(),
                        },
                        UiNode {
                            id: format!("session-park-{id}"),
                            role: "button".to_owned(),
                            label: row.park_button.tooltip_text().map(String::from),
                            is_visible: row.park_button.is_visible(),
                            is_enabled: row.park_button.is_sensitive(),
                            is_selected: false,
                            bounds: widget_bounds(&row.park_button, &self.window),
                            children: Vec::new(),
                        },
                        UiNode {
                            id: format!("session-pr-{id}"),
                            role: "button".to_owned(),
                            label: self
                                .session_pr_cache
                                .borrow()
                                .get(&id)
                                .map(|pull_request| format!("PR #{}", pull_request.id)),
                            is_visible: row.pr_button.is_visible(),
                            is_enabled: row.pr_button.is_sensitive(),
                            is_selected: false,
                            bounds: widget_bounds(&row.pr_button, &self.window),
                            children: vec![
                                UiNode {
                                    id: format!("session-pr-attention-{id}"),
                                    role: "status".to_owned(),
                                    label: Some("New PR comments".to_owned()),
                                    is_visible: row.pr_button.is_visible()
                                        && row.pr_attention_dot.is_visible(),
                                    is_enabled: true,
                                    is_selected: false,
                                    bounds: widget_bounds(&row.pr_attention_dot, &self.window),
                                    children: Vec::new(),
                                },
                                UiNode {
                                    id: format!("session-pr-approved-{id}"),
                                    role: "status".to_owned(),
                                    label: Some("PR approved".to_owned()),
                                    is_visible: row.pr_button.is_visible()
                                        && row.pr_approved_mark.is_visible(),
                                    is_enabled: true,
                                    is_selected: false,
                                    bounds: widget_bounds(&row.pr_approved_mark, &self.window),
                                    children: Vec::new(),
                                },
                                UiNode {
                                    id: format!("session-pr-merged-{id}"),
                                    role: "status".to_owned(),
                                    label: Some("PR merged".to_owned()),
                                    is_visible: row.pr_button.is_visible()
                                        && row.pr_merged_mark.is_visible(),
                                    is_enabled: true,
                                    is_selected: false,
                                    bounds: widget_bounds(&row.pr_merged_mark, &self.window),
                                    children: Vec::new(),
                                },
                            ],
                        },
                    ],
                })
            })
            .collect();

        let launch_children = if self.launch.modal.is_visible() {
            vec![
                UiNode {
                    id: "launch-pr-branch".to_owned(),
                    role: "radio".to_owned(),
                    label: self.launch.pr_branch_row.subtitle().map(String::from),
                    is_visible: self.launch.pr_branch_row.is_visible(),
                    is_enabled: self.launch.pr_branch_radio.is_sensitive(),
                    is_selected: self.launch.pr_branch_radio.is_active(),
                    bounds: widget_bounds(&self.launch.pr_branch_radio, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-review".to_owned(),
                    role: "button".to_owned(),
                    label: Some("Launch review".to_owned()),
                    is_visible: gtk::prelude::WidgetExt::is_visible(&self.launch.review),
                    is_enabled: self.launch.review.is_sensitive(),
                    is_selected: false,
                    bounds: widget_bounds(&self.launch.review, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-existing-worktree".to_owned(),
                    role: "radio".to_owned(),
                    label: Some("Existing worktree".to_owned()),
                    is_visible: self.launch.existing_worktree_mode.is_visible(),
                    is_enabled: self.launch.existing_worktree_radio.is_sensitive(),
                    is_selected: self.launch.existing_worktree_radio.is_active(),
                    bounds: widget_bounds(&self.launch.existing_worktree_radio, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-project-input".to_owned(),
                    role: "textbox".to_owned(),
                    label: Some("Project directory".to_owned()),
                    is_visible: gtk::prelude::WidgetExt::is_visible(&self.launch.project),
                    is_enabled: self.launch.project.is_sensitive(),
                    is_selected: self.launch.project.has_focus(),
                    bounds: widget_bounds(&self.launch.project, &self.window),
                    children: completion_nodes(
                        "launch-project",
                        &self.launch.project_completion_items.borrow(),
                    ),
                },
                UiNode {
                    id: "launch-worktree-input".to_owned(),
                    role: "textbox".to_owned(),
                    label: Some("Worktree".to_owned()),
                    is_visible: self.launch.existing_worktree_mode.is_visible(),
                    is_enabled: self.launch.worktree.is_sensitive(),
                    is_selected: self.launch.worktree.has_focus(),
                    bounds: widget_bounds(&self.launch.worktree, &self.window),
                    children: completion_nodes(
                        "launch-worktree",
                        &self.launch.worktree_completion_items.borrow(),
                    ),
                },
                UiNode {
                    id: "launch-new-worktree".to_owned(),
                    role: "radio".to_owned(),
                    label: Some("New worktree".to_owned()),
                    is_visible: self.launch.new_worktree_mode.is_visible(),
                    is_enabled: self.launch.new_worktree_radio.is_sensitive(),
                    is_selected: self.launch.new_worktree_radio.is_active(),
                    bounds: widget_bounds(&self.launch.new_worktree_radio, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-agent".to_owned(),
                    role: "group".to_owned(),
                    label: Some("Agent provider".to_owned()),
                    is_visible: self
                        .launch
                        .agent_buttons
                        .first()
                        .is_some_and(|(_, button)| button.is_visible()),
                    is_enabled: self
                        .launch
                        .agent_buttons
                        .first()
                        .is_some_and(|(_, button)| button.is_sensitive()),
                    is_selected: false,
                    bounds: self
                        .launch
                        .agent_buttons
                        .first()
                        .map(|(_, button)| widget_bounds(button, &self.window))
                        .unwrap_or_default(),
                    children: self
                        .launch
                        .agent_buttons
                        .iter()
                        .map(|(kind, button)| UiNode {
                            id: format!("launch-agent-{}", kind.as_str()),
                            role: "button".to_owned(),
                            label: button.label().map(|label| label.to_string()),
                            is_visible: button.is_visible(),
                            is_enabled: button.is_sensitive(),
                            is_selected: button.is_active(),
                            bounds: widget_bounds(button, &self.window),
                            children: Vec::new(),
                        })
                        .collect(),
                },
                UiNode {
                    id: "launch-branch".to_owned(),
                    role: "textbox".to_owned(),
                    label: Some("New worktree name".to_owned()),
                    is_visible: self.launch.new_worktree_mode.is_visible(),
                    is_enabled: self.launch.branch.is_sensitive(),
                    is_selected: self.launch.branch.has_focus(),
                    bounds: widget_bounds(&self.launch.branch, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-base-branch".to_owned(),
                    role: "textbox".to_owned(),
                    label: Some("Base branch".to_owned()),
                    is_visible: self.launch.new_worktree_mode.is_visible(),
                    is_enabled: self.launch.base_branch.is_sensitive(),
                    is_selected: self.launch.base_branch.has_focus(),
                    bounds: widget_bounds(&self.launch.base_branch, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-cancel".to_owned(),
                    role: "button".to_owned(),
                    label: Some("Cancel".to_owned()),
                    is_visible: self.launch.cancel.is_visible(),
                    is_enabled: self.launch.cancel.is_sensitive(),
                    is_selected: false,
                    bounds: widget_bounds(&self.launch.cancel, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "launch-submit".to_owned(),
                    role: "button".to_owned(),
                    label: Some("Launch".to_owned()),
                    is_visible: self.launch.submit.is_visible(),
                    is_enabled: self.launch.submit.is_sensitive(),
                    is_selected: false,
                    bounds: widget_bounds(&self.launch.submit, &self.window),
                    children: Vec::new(),
                },
            ]
        } else {
            Vec::new()
        };

        let visible_page = self.stack.visible_child_name().unwrap_or_default();
        let diff_visible = visible_page == "changes-diff";
        let active_tab = self.workspace_tabs.borrow().visible_tab().cloned();
        let tabs_context = self
            .workspace_tabs
            .borrow()
            .active_context()
            .map(str::to_owned);
        let tab_nodes = tabs_context
            .as_deref()
            .map(|context| self.workspace_tabs.borrow().context_tabs(context))
            .unwrap_or_default()
            .into_iter()
            .map(|tab| match &tab {
                crate::workspace_tabs::WorkspaceTabId::Session(id) => UiNode {
                    id: format!("session-tab-{id}"),
                    role: "tab".to_owned(),
                    label: self
                        .sessions
                        .borrow()
                        .get(id)
                        .map(|session| session.record.name.clone()),
                    is_visible: self.center_tabs.is_visible(),
                    is_enabled: self.sessions.borrow().contains_key(id),
                    is_selected: active_tab.as_ref() == Some(&tab),
                    bounds: widget_bounds(&self.center_tabs, &self.window),
                    children: Vec::new(),
                },
                crate::workspace_tabs::WorkspaceTabId::Diff(key) => {
                    let path = crate::changes::display_changed_path(&ChangedFile {
                        old_path: key.old_path.clone(),
                        new_path: key.new_path.clone(),
                        status: ChangeStatus::Unknown,
                        scope: key.scope.clone(),
                        old_mode: None,
                        new_mode: None,
                        old_blob: None,
                        new_blob: None,
                        lines: None,
                    });
                    UiNode {
                        id: crate::workspace_tabs::WorkspaceTabs::diff_tab_id(key),
                        role: "tab".to_owned(),
                        label: Some(format!("{path} ({:?})", key.scope)),
                        is_visible: self.center_tabs.is_visible(),
                        is_enabled: self.diff_tab_data.borrow().contains_key(key),
                        is_selected: active_tab.as_ref() == Some(&tab),
                        bounds: widget_bounds(&self.center_tabs, &self.window),
                        children: Vec::new(),
                    }
                }
                crate::workspace_tabs::WorkspaceTabId::Review(key) => UiNode {
                    id: crate::workspace_tabs::WorkspaceTabs::review_tab_id(key),
                    role: "tab".to_owned(),
                    label: Some(format!("Review ({:?})", key.scope)),
                    is_visible: self.center_tabs.is_visible(),
                    is_enabled: true,
                    is_selected: active_tab.as_ref() == Some(&tab),
                    bounds: widget_bounds(&self.center_tabs, &self.window),
                    children: Vec::new(),
                },
                crate::workspace_tabs::WorkspaceTabId::File(key) => UiNode {
                    id: crate::workspace_tabs::WorkspaceTabs::file_tab_id(key),
                    role: "tab".to_owned(),
                    label: Some(format!("{} (File)", file_tabs_ui::file_tab_title(key))),
                    is_visible: self.center_tabs.is_visible(),
                    is_enabled: self.file_tabs.borrow().contains_key(key),
                    is_selected: active_tab.as_ref() == Some(&tab),
                    bounds: widget_bounds(&self.center_tabs, &self.window),
                    children: Vec::new(),
                },
            })
            .collect::<Vec<_>>();
        let workspace_tabs_node = UiNode {
            id: "workspace-tabs".to_owned(),
            role: "tablist".to_owned(),
            label: Some("Workspace tabs".to_owned()),
            is_visible: self.center_tabs.is_visible(),
            is_enabled: self.center_tabs.is_sensitive(),
            is_selected: !tab_nodes.is_empty(),
            bounds: widget_bounds(&self.center_tabs, &self.window),
            children: tab_nodes,
        };
        let mut changes_children = vec![
            UiNode {
                id: "changes-header".to_owned(),
                role: "tablist".to_owned(),
                label: Some(self.changes.visible_page_title()),
                is_visible: self.changes.switcher.is_visible(),
                is_enabled: self.changes.switcher.is_sensitive(),
                is_selected: false,
                bounds: widget_bounds(&self.changes.switcher, &self.window),
                children: Vec::new(),
            },
            UiNode {
                id: "changes-base".to_owned(),
                role: "combobox".to_owned(),
                label: self
                    .changes
                    .base
                    .selected_item()
                    .and_downcast::<gtk::StringObject>()
                    .map(|item| item.string().to_string()),
                is_visible: self.changes.base.is_visible(),
                is_enabled: self.changes.base.is_sensitive(),
                is_selected: false,
                bounds: widget_bounds(&self.changes.base, &self.window),
                children: Vec::new(),
            },
            UiNode {
                id: "changes-commits-ago".to_owned(),
                role: "spinbutton".to_owned(),
                label: Some(self.changes.comparison_hint.text().to_string()),
                is_visible: self.changes.commits_ago_row.is_visible(),
                is_enabled: self.changes.commits_ago.is_sensitive(),
                is_selected: false,
                bounds: widget_bounds(&self.changes.commits_ago, &self.window),
                children: Vec::new(),
            },
            UiNode {
                id: "changes-refresh".to_owned(),
                role: "button".to_owned(),
                label: Some("Refresh changes".to_owned()),
                is_visible: self.changes.refresh.is_visible(),
                is_enabled: self.changes.refresh.is_sensitive(),
                is_selected: false,
                bounds: widget_bounds(&self.changes.refresh, &self.window),
                children: Vec::new(),
            },
        ];
        changes_children.extend(changes_content_nodes(self));
        changes_children.push(files_page_node(self));
        changes_children.push(brief_page_node(self));
        changes_children.extend(self.task_page_node());
        changes_children.push(UiNode {
            id: "pinned-panel".to_owned(),
            role: "group".to_owned(),
            label: self
                .panel_session_id()
                .map(|_| self.changes.pinned.title.text().to_string()),
            is_visible: self.changes.pinned.root.is_visible() && self.changes.split.shows_sidebar(),
            is_enabled: self.changes.pinned.root.is_sensitive(),
            is_selected: self.pinned_has_focus(),
            bounds: widget_bounds(&self.changes.pinned.root, &self.window),
            children: Vec::new(),
        });
        let nudge = self.changes.pinned.nudge();
        changes_children.push(UiNode {
            id: "pinned-nudge".to_owned(),
            role: "status".to_owned(),
            is_visible: nudge.is_some() && self.changes.split.shows_sidebar(),
            label: nudge,
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(&self.changes.pinned.nudge_bar, &self.window),
            children: Vec::new(),
        });
        let changes_sidebar_node = UiNode {
            id: "changes-sidebar".to_owned(),
            role: "complementary".to_owned(),
            label: Some(self.changes.branch.text().to_string()),
            is_visible: self.changes.split.shows_sidebar(),
            is_enabled: self.changes.root.is_sensitive(),
            is_selected: self.changes.split.shows_sidebar(),
            bounds: widget_bounds(&self.changes.root, &self.window),
            children: changes_children,
        };
        let changes_toggle_node = UiNode {
            id: "changes-toggle".to_owned(),
            role: "toggle-button".to_owned(),
            label: Some("Changes".to_owned()),
            is_visible: self.changes.toggle.is_visible(),
            is_enabled: self.changes.toggle.is_sensitive(),
            is_selected: self.changes.toggle.is_active(),
            bounds: widget_bounds(&self.changes.toggle, &self.window),
            children: Vec::new(),
        };
        let current_diff_request = self.diff_current_request.borrow().clone();
        let rendered_diff = self.diff_rendered.borrow().clone();
        let rendered_file = self.file_rendered.borrow().clone();
        let diff_error = self.diff_error.borrow().clone();
        let diff_rendered = current_diff_request
            .as_ref()
            .and_then(|request| rendered_diff.filter(|(rendered, _, _)| rendered == request));
        let file_rendered = current_diff_request
            .as_ref()
            .and_then(|request| rendered_file.filter(|(rendered, _)| rendered == request));
        let image_rendered = self
            .image_rendered
            .borrow()
            .clone()
            .filter(|(request, _, _)| current_diff_request.as_ref() == Some(request));
        let diff_label = if let Some((_, line_changes, character_changes)) = &diff_rendered {
            format!("rendered: {line_changes} line changes, {character_changes} character changes")
        } else if let Some((_, line_count)) = &file_rendered {
            format!("rendered: {line_count} lines")
        } else if let Some((_, width, height)) = &image_rendered {
            format!("rendered: image {width} × {height}")
        } else if let Some((_, message)) = diff_error
            .filter(|(error_request, _)| current_diff_request.as_ref() == Some(error_request))
        {
            format!("error: {message}")
        } else if current_diff_request.is_some() {
            "rendering".to_owned()
        } else {
            self.diff_placeholder.text().to_string()
        };
        let diff_pane_node = UiNode {
            id: "diff-pane".to_owned(),
            role: "main".to_owned(),
            label: Some(format!(
                "{} · {}",
                self.diff_heading.text(),
                current_diff_scope_label(self)
            )),
            is_visible: diff_visible,
            is_enabled: self.diff_page.is_sensitive(),
            is_selected: diff_visible,
            bounds: widget_bounds(&self.diff_page, &self.window),
            children: vec![
                UiNode {
                    id: "diff-viewer".to_owned(),
                    role: "document".to_owned(),
                    label: Some(diff_label),
                    is_visible: diff_visible,
                    is_enabled: diff_rendered.is_some()
                        || file_rendered.is_some()
                        || image_rendered.is_some(),
                    is_selected: diff_visible,
                    bounds: widget_bounds(&self.diff_viewer_host, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "diff-stale".to_owned(),
                    role: "status".to_owned(),
                    label: Some(self.diff_stale_label.text().to_string()),
                    is_visible: diff_visible && self.diff_stale_label.is_visible(),
                    is_enabled: self.diff_reload_button.is_sensitive(),
                    is_selected: false,
                    bounds: widget_bounds(&self.diff_stale_banner, &self.window),
                    children: Vec::new(),
                },
                UiNode {
                    id: "auto-reload".to_owned(),
                    role: "checkbox".to_owned(),
                    label: Some("Auto reload".to_owned()),
                    is_visible: diff_visible && self.diff_stale_banner.is_visible(),
                    is_enabled: self.auto_reload.is_sensitive(),
                    is_selected: self.auto_reload.is_active(),
                    bounds: widget_bounds(&self.auto_reload, &self.window),
                    children: Vec::new(),
                },
            ],
        };

        let mut inspection = UiInspection {
            root: UiNode {
                id: "main-window".to_owned(),
                role: "window".to_owned(),
                label: Some("agtk".to_owned()),
                is_visible: self.window.is_visible(),
                is_enabled: self.window.is_sensitive(),
                is_selected: false,
                bounds: Bounds {
                    x: 0.0,
                    y: 0.0,
                    width: self.window.width() as f32,
                    height: self.window.height() as f32,
                },
                children: vec![
                    UiNode {
                        id: "sidebar".to_owned(),
                        role: "complementary".to_owned(),
                        label: Some("agtk".to_owned()),
                        is_visible: self.sidebar_panel.is_visible(),
                        is_enabled: self.sidebar_panel.is_sensitive(),
                        is_selected: false,
                        bounds: widget_bounds(&self.sidebar_panel, &self.window),
                        children: vec![
                            UiNode {
                                id: "brand".to_owned(),
                                role: "heading".to_owned(),
                                label: Some("agtk".to_owned()),
                                is_visible: self.sidebar_header.is_visible(),
                                is_enabled: self.sidebar_header.is_sensitive(),
                                is_selected: false,
                                bounds: widget_bounds(&self.sidebar_header, &self.window),
                                children: Vec::new(),
                            },
                            UiNode {
                                id: "sessions".to_owned(),
                                role: "list".to_owned(),
                                label: Some("Sessions".to_owned()),
                                is_visible: self.list.is_visible(),
                                is_enabled: self.list.is_sensitive(),
                                is_selected: false,
                                bounds: widget_bounds(&self.list, &self.window),
                                children: session_nodes
                                    .into_iter()
                                    .chain(self.ask_nodes())
                                    .chain(self.composer_node())
                                    .collect(),
                            },
                            UiNode {
                                id: "sidebar-controls".to_owned(),
                                role: "toolbar".to_owned(),
                                label: Some("Sidebar controls".to_owned()),
                                is_visible: self.sidebar_controls.is_visible(),
                                is_enabled: self.sidebar_controls.is_sensitive(),
                                is_selected: false,
                                bounds: widget_bounds(&self.sidebar_controls, &self.window),
                                children: vec![
                                    UiNode {
                                        id: "shortcuts".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Application shortcuts".to_owned()),
                                        is_visible: self.menus.main_button.is_visible(),
                                        is_enabled: self.menus.shortcuts.is_enabled(),
                                        is_selected: self
                                            .preferences
                                            .is_showing(preferences_ui::SHORTCUTS_PAGE),
                                        bounds: widget_bounds(
                                            &self.menus.main_button,
                                            &self.window,
                                        ),
                                        children: Vec::new(),
                                    },
                                    UiNode {
                                        id: "appearance".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Terminal appearance".to_owned()),
                                        is_visible: self.menus.main_button.is_visible(),
                                        is_enabled: self.menus.preferences.is_enabled(),
                                        is_selected: self
                                            .preferences
                                            .is_showing(preferences_ui::APPEARANCE_PAGE),
                                        bounds: widget_bounds(
                                            &self.menus.main_button,
                                            &self.window,
                                        ),
                                        children: Vec::new(),
                                    },
                                    UiNode {
                                        id: "launch".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("New".to_owned()),
                                        is_visible: self.launch_button.is_visible(),
                                        is_enabled: self.launch_button.is_sensitive(),
                                        is_selected: self.launch.modal.is_visible(),
                                        bounds: widget_bounds(&self.launch_button, &self.window),
                                        children: launch_children,
                                    },
                                    UiNode {
                                        id: "sidebar-toggle".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some(
                                            if self.sidebar_panel.is_visible() {
                                                "Collapse sidebar"
                                            } else {
                                                "Expand sidebar"
                                            }
                                            .to_owned(),
                                        ),
                                        is_visible: self.sidebar_toggle.is_visible(),
                                        is_enabled: self.sidebar_toggle.is_sensitive(),
                                        is_selected: false,
                                        bounds: widget_bounds(&self.sidebar_toggle, &self.window),
                                        children: Vec::new(),
                                    },
                                ],
                            },
                            UiNode {
                                id: "surface-anchors".to_owned(),
                                role: "group".to_owned(),
                                label: Some("Additional surfaces".to_owned()),
                                is_visible: self.surface_anchors.is_visible(),
                                is_enabled: self.surface_anchors.is_sensitive(),
                                is_selected: false,
                                bounds: widget_bounds(&self.surface_anchors, &self.window),
                                children: vec![
                                    UiNode {
                                        id: "worktrees".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Worktrees".to_owned()),
                                        is_visible: self.menus.main_button.is_visible(),
                                        is_enabled: self.menus.worktrees.is_enabled(),
                                        is_selected: self.worktrees.modal.is_visible(),
                                        bounds: widget_bounds(
                                            &self.menus.main_button,
                                            &self.window,
                                        ),
                                        children: Vec::new(),
                                    },
                                    UiNode {
                                        id: "agents".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Recent agent sessions".to_owned()),
                                        is_visible: self.menus.main_button.is_visible(),
                                        is_enabled: self.menus.agents.is_enabled(),
                                        is_selected: self.agents.modal.is_visible(),
                                        bounds: widget_bounds(
                                            &self.menus.main_button,
                                            &self.window,
                                        ),
                                        children: Vec::new(),
                                    },
                                    UiNode {
                                        id: "pull-requests".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Azure pull requests".to_owned()),
                                        is_visible: self.menus.main_button.is_visible(),
                                        is_enabled: self.menus.pull_requests.is_enabled(),
                                        is_selected: self.prs.modal.is_visible(),
                                        bounds: widget_bounds(
                                            &self.menus.main_button,
                                            &self.window,
                                        ),
                                        children: Vec::new(),
                                    },
                                    UiNode {
                                        id: "search".to_owned(),
                                        role: "button".to_owned(),
                                        label: Some("Search terminal".to_owned()),
                                        is_visible: self.search_button.is_visible(),
                                        is_enabled: self.search_button.is_sensitive(),
                                        is_selected: self.search_bar.is_search_mode(),
                                        bounds: widget_bounds(&self.search_button, &self.window),
                                        children: Vec::new(),
                                    },
                                ],
                            },
                            UiNode {
                                id: "focus-banner".to_owned(),
                                role: "status".to_owned(),
                                label: Some(self.focus_banner.title().to_string()),
                                is_visible: self.focus_banner.is_revealed(),
                                is_enabled: true,
                                is_selected: false,
                                bounds: widget_bounds(&self.focus_banner, &self.window),
                                children: Vec::new(),
                            },
                        ],
                    },
                    UiNode {
                        id: "terminal-pane".to_owned(),
                        role: "main".to_owned(),
                        label: Some("Terminal".to_owned()),
                        is_visible: self.selected_session_id().as_deref()
                            == Some(visible_page.as_str()),
                        is_enabled: self.stack.is_sensitive(),
                        is_selected: self.selected_session_id().as_deref()
                            == Some(visible_page.as_str()),
                        bounds: widget_bounds(&self.stack, &self.window),
                        children: {
                            let mut children = vec![UiNode {
                                id: "session-context".to_owned(),
                                role: "toolbar".to_owned(),
                                label: Some("Last input".to_owned()),
                                is_visible: self.session_context_bar.is_visible(),
                                is_enabled: self.session_context_bar.is_sensitive(),
                                is_selected: false,
                                bounds: widget_bounds(&self.session_context_bar, &self.window),
                                children: vec![
                                    UiNode {
                                        id: "context-input".to_owned(),
                                        role: "group".to_owned(),
                                        label: Some("Last input".to_owned()),
                                        is_visible: self.context_input.is_visible(),
                                        is_enabled: self.context_input.is_sensitive(),
                                        is_selected: false,
                                        bounds: widget_bounds(&self.context_input, &self.window),
                                        children: vec![UiNode {
                                            id: "last-input".to_owned(),
                                            role: "label".to_owned(),
                                            label: Some(self.context_last_input.text().to_string()),
                                            is_visible: self.context_last_input.is_visible(),
                                            is_enabled: true,
                                            is_selected: false,
                                            bounds: widget_bounds(
                                                &self.context_last_input,
                                                &self.window,
                                            ),
                                            children: Vec::new(),
                                        }],
                                    },
                                    UiNode {
                                        id: "pr-context".to_owned(),
                                        role: "status".to_owned(),
                                        label: self.selected_pr.borrow().as_ref().map(|context| {
                                            let merged = if context.pull_request.is_merged() {
                                                " merged"
                                            } else {
                                                ""
                                            };
                                            format!(
                                                "PR #{}{merged}: {}",
                                                context.pull_request.id, context.pull_request.title
                                            )
                                        }),
                                        is_visible: self.context_pr.is_visible(),
                                        is_enabled: true,
                                        is_selected: false,
                                        bounds: widget_bounds(&self.context_pr, &self.window),
                                        children: {
                                            let mut nodes = Vec::new();
                                            let mut child = self.context_pr_pbis.first_child();
                                            while let Some(widget) = child {
                                                child = widget.next_sibling();
                                                if let Ok(button) = widget.downcast::<gtk::Button>()
                                                {
                                                    nodes.push(UiNode {
                                                        id: button.widget_name().to_string(),
                                                        role: "link".to_owned(),
                                                        label: button
                                                            .label()
                                                            .map(|text| text.to_string()),
                                                        is_visible: button.is_visible(),
                                                        is_enabled: button.is_sensitive(),
                                                        is_selected: false,
                                                        bounds: widget_bounds(
                                                            &button,
                                                            &self.window,
                                                        ),
                                                        children: Vec::new(),
                                                    });
                                                }
                                            }
                                            nodes
                                        },
                                    },
                                ],
                            }];
                            children.extend([
                                workspace_tabs_node,
                                changes_toggle_node,
                                diff_pane_node,
                                changes_sidebar_node,
                            ]);
                            children.extend(self.board_control_nodes());
                            children
                        },
                    },
                ],
            },
            is_truncated,
        };
        if let Some(root) = self.visible_board() {
            inspection.root.children.push(UiNode {
                id: "board".to_owned(),
                role: "main".to_owned(),
                label: Some(root),
                is_visible: true,
                is_enabled: true,
                is_selected: true,
                bounds: widget_bounds(&self.stack, &self.window),
                children: self.board_nodes(),
            });
        }
        inspection.root.children.push(UiNode {
            id: "status-bar".to_owned(),
            role: "status".to_owned(),
            label: Some("Usage".to_owned()),
            is_visible: self.status_bar.root.is_visible(),
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(&self.status_bar.root, &self.window),
            children: [
                ("account-usage", &self.status_bar.account),
                ("session-usage", &self.status_bar.session),
                ("system-usage", &self.status_bar.system),
            ]
            .into_iter()
            .map(|(id, segment)| UiNode {
                id: id.to_owned(),
                role: "button".to_owned(),
                label: Some(segment.label.text().to_string()),
                is_visible: segment.button.is_visible(),
                is_enabled: true,
                is_selected: false,
                bounds: widget_bounds(&segment.button, &self.window),
                children: Vec::new(),
            })
            .chain(
                [
                    (
                        "claude-model",
                        "Claude model",
                        &self.status_bar.model_button,
                    ),
                    (
                        "claude-effort",
                        "Claude effort",
                        &self.status_bar.effort_button,
                    ),
                ]
                .into_iter()
                .map(|(id, label, button)| UiNode {
                    id: id.to_owned(),
                    role: "button".to_owned(),
                    label: Some(label.to_owned()),
                    is_visible: button.is_visible(),
                    is_enabled: button.is_sensitive(),
                    is_selected: button.is_active(),
                    bounds: widget_bounds(button, &self.window),
                    children: Vec::new(),
                }),
            )
            .chain(std::iter::once({
                let label = self.status_bar.context_label();
                UiNode {
                    id: "context-usage".to_owned(),
                    role: "status".to_owned(),
                    label: Some(label.text().to_string()),
                    is_visible: label.is_visible(),
                    is_enabled: true,
                    is_selected: false,
                    bounds: widget_bounds(label, &self.window),
                    children: Vec::new(),
                }
            }))
            .chain(std::iter::once({
                let toggle = &self.status_bar.reader_toggle;
                UiNode {
                    id: "reader-toggle".to_owned(),
                    role: "button".to_owned(),
                    label: Some("Reader view".to_owned()),
                    is_visible: toggle.is_visible(),
                    is_enabled: toggle.is_sensitive(),
                    is_selected: toggle.is_active(),
                    bounds: widget_bounds(toggle, &self.window),
                    children: Vec::new(),
                }
            }))
            .chain(std::iter::once({
                let button = &self.status_bar.share_clipboard_button;
                UiNode {
                    id: "share-clipboard".to_owned(),
                    role: "button".to_owned(),
                    label: Some("Share clipboard".to_owned()),
                    is_visible: button.is_visible(),
                    is_enabled: button.is_sensitive(),
                    is_selected: false,
                    bounds: widget_bounds(button, &self.window),
                    children: Vec::new(),
                }
            }))
            .collect(),
        });
        if let Some(prompt) = self.resume_prompt.borrow().as_ref() {
            inspection
                .root
                .children
                .push(prompt.inspection_node(&self.window));
        }
        if let Some(prompt) = self.close_prompt.borrow().as_ref() {
            inspection
                .root
                .children
                .push(prompt.inspection_node(&self.window));
        }
        inspection
    }
}

fn current_diff_scope_label(workspace: &Workspace) -> &'static str {
    match workspace.workspace_tabs.borrow().visible_tab() {
        Some(crate::workspace_tabs::WorkspaceTabId::Diff(key)) => match &key.scope {
            crate::changes::DiffScope::All => "All changes",
            crate::changes::DiffScope::Staged => "Staged",
            crate::changes::DiffScope::Unstaged => "Unstaged",
            crate::changes::DiffScope::Untracked => "Untracked",
            crate::changes::DiffScope::Committed => "Committed on branch",
            crate::changes::DiffScope::Commit { .. } => "Commit",
        },
        Some(crate::workspace_tabs::WorkspaceTabId::File(_)) => "File",
        _ => "No diff",
    }
}

/// The Files page: its filter, the rows on show and any message instead of a tree.
/// One group per section, selected while expanded, then the hidden group.
/// An item's child is its open comment box, or else its pending comment.
fn brief_page_node(workspace: &Workspace) -> UiNode {
    let page = &workspace.changes.brief;
    let page_visible = workspace.changes.split.shows_sidebar()
        && workspace.changes.pages.visible_child_name().as_deref() == Some(brief_ui::BRIEF_PAGE);
    let brief = workspace.brief.borrow();
    let rows = [&page.rows, &page.hidden]
        .into_iter()
        .flat_map(|rows| std::iter::successors(rows.first_child(), |row| row.next_sibling()))
        .collect::<Vec<_>>();
    let drafts = workspace.brief_comment_drafts.borrow();
    let item_node = |item: &crate::brief::BriefItem, visible: bool| {
        let row = rows
            .iter()
            .find(|row| row.widget_name() == item.id.as_str());
        let draft = drafts.get(&item.id);
        let comment = draft
            .map(|draft| ("textbox", draft.text.as_str()))
            .or_else(|| item.comment.as_deref().map(|comment| ("note", comment)));
        let comment_node = comment.map(|(role, text)| {
            let widget = row.and_then(|row| row.last_child());
            UiNode {
                id: format!("brief-comment:{}", item.id),
                role: role.to_owned(),
                label: Some(text.to_owned()),
                is_visible: visible,
                is_enabled: true,
                is_selected: widget.as_ref().is_some_and(|widget| {
                    GtkWindowExt::focus(&workspace.window)
                        .is_some_and(|focus| focus.is_ancestor(widget))
                }),
                bounds: widget.map_or_else(Bounds::default, |widget| {
                    widget_bounds(&widget, &workspace.window)
                }),
                children: Vec::new(),
            }
        });
        UiNode {
            id: format!("brief-item:{}", item.id),
            role: "listitem".to_owned(),
            label: Some(format!(
                "{}: {}{}{}",
                item.section,
                item.text,
                item.timestamp_label()
                    .map(|timestamp| format!(" ({timestamp})"))
                    .unwrap_or_default(),
                if item.done { " (done)" } else { "" }
            )),
            is_visible: visible,
            is_enabled: true,
            is_selected: false,
            bounds: row.map_or_else(Bounds::default, |row| widget_bounds(row, &workspace.window)),
            children: comment_node.into_iter().collect(),
        }
    };
    let links = std::iter::successors(page.links.first_child(), |link| link.next_sibling())
        .collect::<Vec<_>>();
    let mut children = brief
        .links
        .iter()
        .enumerate()
        .map(|(index, link)| UiNode {
            id: format!("brief-link:{index}"),
            role: "link".to_owned(),
            label: Some(format!(
                "{} ({})",
                link.label,
                link.domain().unwrap_or_default()
            )),
            is_visible: page_visible,
            is_enabled: true,
            is_selected: false,
            bounds: links.get(index).map_or_else(Bounds::default, |link| {
                widget_bounds(link, &workspace.window)
            }),
            children: Vec::new(),
        })
        .collect::<Vec<_>>();
    let collapsed = workspace.brief_collapsed_sections.borrow();
    children.extend(
        brief
            .visible_sections()
            .into_iter()
            .map(|(section, items)| {
                let expanded = !collapsed.contains(section);
                let waiting = items.iter().filter(|item| item.comment.is_some()).count();
                let header = brief_ui::section_widget_name(section);
                UiNode {
                    id: format!("brief-section:{section}"),
                    role: "group".to_owned(),
                    label: Some(if waiting > 0 {
                        format!("{section} {}, {waiting} waiting", items.len())
                    } else {
                        format!("{section} {}", items.len())
                    }),
                    is_visible: page_visible,
                    is_enabled: true,
                    is_selected: expanded,
                    bounds: rows
                        .iter()
                        .find(|row| row.widget_name() == header.as_str())
                        .map_or_else(Bounds::default, |row| widget_bounds(row, &workspace.window)),
                    children: items
                        .into_iter()
                        .map(|item| item_node(item, page_visible && expanded))
                        .collect(),
                }
            }),
    );
    let hidden = brief.hidden_items();
    if !hidden.is_empty() {
        let expanded = workspace.brief_hidden_expanded.get();
        children.push(UiNode {
            id: "brief-hidden".to_owned(),
            role: "group".to_owned(),
            label: Some(format!("Hidden {}", hidden.len())),
            is_visible: page_visible,
            is_enabled: true,
            is_selected: expanded,
            bounds: widget_bounds(&page.hidden, &workspace.window),
            children: hidden
                .into_iter()
                .map(|item| item_node(item, page_visible && expanded))
                .collect(),
        });
    }
    UiNode {
        id: "brief-page".to_owned(),
        role: "tabpanel".to_owned(),
        label: None,
        is_visible: page_visible,
        is_enabled: page.root.is_sensitive(),
        is_selected: page_visible,
        bounds: widget_bounds(&page.root, &workspace.window),
        children,
    }
}

fn files_page_node(workspace: &Workspace) -> UiNode {
    let explorer = &workspace.changes.explorer;
    let sidebar_visible = workspace.changes.split.shows_sidebar();
    let page_visible = sidebar_visible
        && workspace.changes.pages.visible_child_name().as_deref() == Some(explorer_ui::FILES_PAGE);
    let view = explorer
        .views
        .visible_child_name()
        .map(|name| name.to_string())
        .unwrap_or_default();
    UiNode {
        id: "files-page".to_owned(),
        role: "tabpanel".to_owned(),
        label: Some(explorer.footer.text().to_string()),
        is_visible: page_visible,
        is_enabled: explorer.root.is_sensitive(),
        is_selected: page_visible,
        bounds: widget_bounds(&explorer.root, &workspace.window),
        children: vec![
            UiNode {
                id: "files-filter".to_owned(),
                role: "searchbox".to_owned(),
                label: Some(explorer.filter.text().to_string()),
                is_visible: page_visible,
                is_enabled: explorer.filter.is_sensitive(),
                is_selected: false,
                bounds: widget_bounds(&explorer.filter, &workspace.window),
                children: Vec::new(),
            },
            UiNode {
                id: "files-recent-first".to_owned(),
                role: "togglebutton".to_owned(),
                label: Some("Most recently edited first".to_owned()),
                is_visible: page_visible,
                is_enabled: explorer.recent_first.is_sensitive(),
                is_selected: explorer.recent_first.is_active(),
                bounds: widget_bounds(&explorer.recent_first, &workspace.window),
                children: Vec::new(),
            },
            UiNode {
                id: "files-tree".to_owned(),
                role: "tree".to_owned(),
                label: Some(format!(
                    "{view}: {} rows, expanded: {}",
                    explorer.visible_row_count(),
                    explorer.expanded_paths().join(", ")
                )),
                is_visible: page_visible && view != "message",
                is_enabled: true,
                is_selected: false,
                bounds: widget_bounds(&explorer.views, &workspace.window),
                children: Vec::new(),
            },
            UiNode {
                id: "files-message".to_owned(),
                role: "status".to_owned(),
                label: Some(explorer.message.text().to_string()),
                is_visible: page_visible && view == "message",
                is_enabled: true,
                is_selected: false,
                bounds: widget_bounds(&explorer.message, &workspace.window),
                children: Vec::new(),
            },
        ],
    }
}

/// Suggestions only render while typing, so expose them for inspection.
fn completion_nodes(prefix: &str, items: &[(String, String)]) -> Vec<UiNode> {
    items
        .iter()
        .enumerate()
        .map(|(index, (label, _))| UiNode {
            id: format!("{prefix}-option-{index}"),
            role: "option".to_owned(),
            label: Some(label.clone()),
            is_visible: false,
            is_enabled: true,
            is_selected: false,
            bounds: Bounds::default(),
            children: Vec::new(),
        })
        .collect()
}

fn changes_content_nodes(workspace: &Workspace) -> Vec<UiNode> {
    let visible = workspace.changes.split.shows_sidebar();
    let Some(snapshot) = workspace.changes.state.borrow().snapshot.clone() else {
        return Vec::new();
    };
    let groups = [
        ("all", "All changes", &snapshot.all_changes),
        ("staged", "Staged", &snapshot.staged),
        ("unstaged", "Unstaged", &snapshot.unstaged),
        ("untracked", "Untracked", &snapshot.untracked),
        ("conflicts", "Conflicts", &snapshot.conflicts),
        ("committed", "Committed on branch", &snapshot.branch_changes),
    ];
    let mut nodes = groups
        .into_iter()
        .map(|(key, label, files)| UiNode {
            id: format!("changes-{key}"),
            role: "group".to_owned(),
            label: Some(format!("{label} ({})", files.len())),
            is_visible: visible,
            is_enabled: true,
            is_selected: false,
            bounds: widget_bounds(&workspace.changes.rows, &workspace.window),
            children: files
                .iter()
                .enumerate()
                .map(|(index, file)| {
                    changed_file_node(
                        &format!("changes-{key}-file"),
                        index,
                        file,
                        visible,
                        widget_bounds(&workspace.changes.rows, &workspace.window),
                    )
                })
                .collect(),
        })
        .collect::<Vec<_>>();

    let loaded_commits = workspace.changes.state.borrow().loaded_commits.clone();
    nodes.push(UiNode {
        id: "changes-commits".to_owned(),
        role: "list".to_owned(),
        label: Some(format!("Commits ({})", snapshot.commits.len())),
        is_visible: visible,
        is_enabled: true,
        is_selected: false,
        bounds: widget_bounds(&workspace.changes.rows, &workspace.window),
        children: snapshot
            .commits
            .iter()
            .map(|commit| {
                let files = loaded_commits.get(&commit.oid);
                UiNode {
                    id: format!("changes-commit-{}", commit.oid),
                    role: "treeitem".to_owned(),
                    label: Some(commit.subject.clone()),
                    is_visible: visible,
                    is_enabled: true,
                    is_selected: false,
                    bounds: widget_bounds(&workspace.changes.rows, &workspace.window),
                    children: files
                        .into_iter()
                        .flatten()
                        .enumerate()
                        .map(|(index, file)| {
                            changed_file_node(
                                &format!("commit-{}-file", commit.oid),
                                index,
                                file,
                                visible,
                                widget_bounds(&workspace.changes.rows, &workspace.window),
                            )
                        })
                        .collect(),
                }
            })
            .collect(),
    });
    nodes
}

fn changed_file_node(
    prefix: &str,
    index: usize,
    file: &crate::changes::ChangedFile,
    visible: bool,
    bounds: Bounds,
) -> UiNode {
    // Line counts change with every edit, so they stay out of the node identity.
    let identity = crate::changes::ChangedFile {
        lines: None,
        ..file.clone()
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&identity, &mut hasher);
    UiNode {
        id: format!(
            "{prefix}-{index}-{:016x}",
            std::hash::Hasher::finish(&hasher)
        ),
        role: "button".to_owned(),
        label: Some(crate::changes::display_changed_path(file)),
        is_visible: visible,
        is_enabled: true,
        is_selected: false,
        bounds,
        children: Vec::new(),
    }
}
