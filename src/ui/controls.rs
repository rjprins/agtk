use super::turn_end_ui::PromptSender;
use super::*;

impl Workspace {
    pub(super) fn start_control_server(&self) {
        let socket_path = self.paths.control_socket();
        let (server, requests) = match ControlServer::bind(&socket_path) {
            Ok(bound) => bound,
            Err(error) => {
                self.show_error(&format!("Could not start control socket: {error}"));
                return;
            }
        };
        self.control_server.borrow_mut().replace(server);

        let workspace = self.clone();
        // GLib documents timeout_add_local as scheduling on the default main loop.
        // Source: https://gtk-rs.org/gtk-rs-core/stable/latest/docs/glib/source/fn.timeout_add_local.html
        glib::timeout_add_local(Duration::from_millis(10), move || {
            for pending in requests.try_iter() {
                let origin = pending.request.origin_session_id.as_deref();
                workspace
                    .control_window_for(origin)
                    .handle_control_request(pending);
            }
            glib::ControlFlow::Continue
        });
    }

    /// Types `text` into a running session, and submits it with Enter when
    /// `append_enter`. Returns the bytes written, or `None` when the session is gone.
    pub(super) fn send_session_input(
        &self,
        session_id: &str,
        text: &str,
        append_enter: bool,
        sender: PromptSender,
    ) -> Option<usize> {
        let (terminal, is_agent, tracker) = self
            .sessions
            .borrow()
            .get(session_id)
            .filter(|session| session.record.state != SessionState::Exited)
            .map(|session| {
                (
                    session.terminal.clone(),
                    status_ui::is_agent(session.record.kind),
                    session.input_tracker.clone(),
                )
            })?;
        // VTE sends these bytes directly to the attached child PTY.
        // Source: https://gnome.pages.gitlab.gnome.org/vte/gtk4/method.Terminal.feed_child.html
        let submitted = self.send_as(session_id, sender, || {
            if !append_enter {
                let submitted = tracker.borrow_mut().push(text);
                terminal.feed_child(text.as_bytes());
                return submitted;
            }
            // Agents only submit on a carriage return, and only keep a
            // multi-line message together when it arrives as a paste.
            if is_agent && !text.is_empty() {
                terminal.paste_text(text);
            } else {
                tracker.borrow_mut().push(text);
                terminal.feed_child(text.as_bytes());
            }
            terminal.feed_child(b"\r");
            tracker.borrow_mut().push("\r")
        });
        if let Some(input) = submitted {
            self.record_typed_input(session_id, input, sender);
        }
        if append_enter {
            self.mark_agent_busy(session_id);
        }
        Some(text.len() + usize::from(append_enter))
    }

    pub(super) fn handle_control_request(&self, pending: PendingRequest) {
        if matches!(&pending.request.command, ControlCommand::UiOpenDiff(_)) {
            self.open_diff_control(pending);
            return;
        }
        if matches!(&pending.request.command, ControlCommand::UiOpenFile(_)) {
            self.open_file_control(pending);
            return;
        }
        if let ControlCommand::UiOpenBoard(params) = &pending.request.command {
            self.open_board_control(params.clone(), pending);
            return;
        }
        if let ControlCommand::SessionCreate(params) = &pending.request.command {
            self.launch_controlled_session(params.clone(), pending);
            return;
        }
        if matches!(&pending.request.command, ControlCommand::UiCapture) {
            capture::capture_controlled(self.clone(), pending);
            return;
        }
        if let ControlCommand::AppearanceSet(params) = &pending.request.command {
            self.set_appearance(params.clone(), Some(pending));
            return;
        }
        if let ControlCommand::ShortcutSet(params) = &pending.request.command {
            self.set_shortcut(params.clone(), Some(pending));
            return;
        }
        if let ControlCommand::StateHookSet(params) = &pending.request.command {
            self.set_state_hook(params.clone(), pending);
            return;
        }
        if let ControlCommand::ProjectSet(params) = &pending.request.command {
            self.set_project_preferences(
                params.root.to_string_lossy().to_string(),
                params.is_pinned,
                params.is_collapsed,
                Some(pending),
            );
            return;
        }
        if let ControlCommand::ProjectRemove(params) = &pending.request.command {
            let root = params.root.to_string_lossy().to_string();
            self.remove_project(&root, Some(pending));
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::ProjectShelve(_) | ControlCommand::ProjectUnshelve(_)
        ) {
            self.handle_shelf_control(pending);
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::FocusEnter(_) | ControlCommand::FocusExit
        ) {
            self.handle_focus_control(pending);
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::WorktreeList(_)
                | ControlCommand::WorktreeCreate(_)
                | ControlCommand::WorktreeReap(_)
        ) {
            self.handle_worktree_control(pending);
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::ClaudePresetsSet(_) | ControlCommand::ClaudePresetApply(_)
        ) {
            self.handle_claude_control(pending);
            return;
        }
        if matches!(&pending.request.command, ControlCommand::BriefPost(_)) {
            self.handle_brief_control(pending);
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::SessionPin(_) | ControlCommand::SessionUnpin
        ) {
            self.handle_pin_control(pending);
            return;
        }
        if matches!(&pending.request.command, ControlCommand::SessionVisits(_)) {
            self.handle_visits_control(pending);
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::PrList(_)
                | ControlCommand::PrAcknowledge(_)
                | ControlCommand::PrSetAutoReview(_)
                | ControlCommand::PrLaunchReview(_)
        ) {
            self.handle_pr_control(pending);
            return;
        }
        let emacs_action = match &pending.request.command {
            ControlCommand::SessionOpenMagit(params) => {
                Some((params.session_id.clone(), crate::emacs::EmacsAction::Magit))
            }
            ControlCommand::SessionOpenBranchReview(params) => Some((
                params.session_id.clone(),
                crate::emacs::EmacsAction::BranchReview,
            )),
            _ => None,
        };
        if let Some((session_id, action)) = emacs_action {
            if self.sessions.borrow().contains_key(&session_id) {
                self.open_session_in_emacs(&session_id, action, Some(pending));
            } else {
                let id = pending.request.id.clone();
                let _ = pending.respond(session_not_found(id, &session_id));
            }
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::AgentList(_)
                | ControlCommand::AgentPreview(_)
                | ControlCommand::AgentRestore(_)
                | ControlCommand::SessionSetState(_)
                | ControlCommand::SessionSetWaitingOnOthers(_)
                | ControlCommand::SessionReportTurnEnd(_)
                | ControlCommand::SessionAskUser(_)
                | ControlCommand::SessionCloseAsks(_)
                | ControlCommand::SessionNotifyWhenDone(_)
                | ControlCommand::SessionMessageManager(_)
        ) {
            self.handle_agent_control(pending);
            return;
        }
        if let ControlCommand::SessionClose(params) = &pending.request.command
            && self.sessions.borrow().contains_key(&params.session_id)
        {
            let session_id = params.session_id.clone();
            self.forget_closed_by(&session_id, &pending);
            self.stop_session(&session_id, Some(pending));
            return;
        }
        if let ControlCommand::SessionRestart(params) = &pending.request.command
            && self.sessions.borrow().contains_key(&params.session_id)
        {
            self.restart_agent(&params.session_id.clone(), Some(pending));
            return;
        }
        if let ControlCommand::SessionFork(params) = &pending.request.command
            && self.sessions.borrow().contains_key(&params.session_id)
        {
            self.fork_agent(&params.session_id.clone(), Some(pending));
            return;
        }
        if matches!(
            &pending.request.command,
            ControlCommand::SessionPark(_) | ControlCommand::SessionUnpark(_)
        ) {
            self.handle_park_control(pending);
            return;
        }
        if let ControlCommand::SessionSetAlwaysOn(params) = &pending.request.command
            && self.set_always_on(&params.session_id, params.always_on)
        {
            let session_id = params.session_id.clone();
            self.respond_session_summary(pending, session_id, "Could not report the session");
            return;
        }
        let rename = match &pending.request.command {
            ControlCommand::SessionRename(params) => Some(params.clone()),
            _ => None,
        };
        if let Some(params) = rename
            && self.sessions.borrow().contains_key(&params.session_id)
        {
            self.rename_over_control(params, pending);
            return;
        }
        if let ControlCommand::SessionSetWorktree(params) = &pending.request.command
            && self.sessions.borrow().contains_key(&params.session_id)
        {
            let (session_id, path) = (params.session_id.clone(), params.worktree_path.clone());
            self.set_session_worktree(&session_id, path, Some(pending));
            return;
        }

        let id = pending.request.id.clone();
        let response = match &pending.request.command {
            ControlCommand::AppGetState => match serde_json::to_value(self.app_state()) {
                Ok(state) => ControlResponse::success(id, state),
                Err(error) => ControlResponse::failure(
                    id,
                    ErrorCode::InternalError,
                    "Could not serialize application state",
                    Some(serde_json::json!({ "reason": error.to_string() })),
                ),
            },
            ControlCommand::UiInspect => match serde_json::to_value(self.ui_inspection()) {
                Ok(inspection) => ControlResponse::success(id, inspection),
                Err(error) => ControlResponse::failure(
                    id,
                    ErrorCode::InternalError,
                    "Could not serialize UI inspection",
                    Some(serde_json::json!({ "reason": error.to_string() })),
                ),
            },
            ControlCommand::UiCapture => unreachable!("capture is frame-delayed above"),
            ControlCommand::UiShow(params) => {
                let shown = match params.surface {
                    UiSurface::Launch => {
                        self.prepare_launch_panel();
                        self.launch.modal.present();
                        true
                    }
                    UiSurface::Appearance => {
                        self.preferences.open(preferences_ui::APPEARANCE_PAGE);
                        true
                    }
                    UiSurface::Phone => {
                        self.preferences.open(phone_ui::PHONE_PAGE);
                        true
                    }
                    UiSurface::Shortcuts => {
                        self.preferences.open(preferences_ui::SHORTCUTS_PAGE);
                        true
                    }
                    UiSurface::Search if self.search_button.is_sensitive() => {
                        self.open_search();
                        true
                    }
                    UiSurface::Search => false,
                    UiSurface::Changes
                    | UiSurface::Files
                    | UiSurface::Brief
                    | UiSurface::Updates => {
                        let already_open = self.changes.split.shows_sidebar();
                        self.changes
                            .pages
                            .set_visible_child_name(match params.surface {
                                UiSurface::Files => explorer_ui::FILES_PAGE,
                                UiSurface::Brief => brief_ui::BRIEF_PAGE,
                                UiSurface::Updates => updates_ui::UPDATES_PAGE,
                                _ => explorer_ui::CHANGES_PAGE,
                            });
                        self.changes.split.set_show_sidebar(true);
                        self.changes.toggle.set_active(true);
                        if already_open {
                            self.refresh_changes();
                        }
                        true
                    }
                    UiSurface::Worktrees => {
                        if let Some(root) = self.preferred_project_root() {
                            self.open_worktrees_for_project(&root);
                            true
                        } else {
                            false
                        }
                    }
                    UiSurface::Agents => {
                        self.agents.modal.present();
                        true
                    }
                    UiSurface::ReviewSettings => {
                        self.show_review_settings();
                        true
                    }
                    UiSurface::PullRequests => {
                        if let Some(root) = self.preferred_project_root() {
                            self.prs.root.set_text(&root);
                            self.prs.modal.present();
                            true
                        } else {
                            false
                        }
                    }
                    UiSurface::ClaudeModels if self.status_bar.model_button.is_sensitive() => {
                        self.claude_model_window.present();
                        true
                    }
                    UiSurface::ClaudeModels => false,
                    UiSurface::CloseSession => self
                        .selected_session_id()
                        .is_some_and(|id| self.offer_worktree_removal(&id)),
                    UiSurface::Focus => self.show_focus_dialog(),
                    UiSurface::Reader => {
                        let id = self.selected_session_id();
                        let has_reader = id.as_ref().is_some_and(|id| {
                            self.sessions
                                .borrow()
                                .get(id)
                                .is_some_and(|session| session.reader.is_some())
                        });
                        if has_reader {
                            self.show_reader(id.as_deref(), true);
                        }
                        has_reader
                    }
                };
                ControlResponse::success(
                    id,
                    serde_json::json!({ "surface": params.surface, "shown": shown }),
                )
            }
            ControlCommand::SessionGetText(params) => {
                let sessions = self.sessions.borrow();
                match sessions.get(&params.session_id) {
                    Some(session) => {
                        // VTE exposes the visible screen and in-memory scrollback as plain text.
                        // Source: https://gnome.pages.gitlab.gnome.org/vte/gtk4/method.Terminal.get_text_format.html
                        // It finds those rows by pixel, so a hidden page reports just one.
                        let text = if session.terminal.is_mapped() {
                            session
                                .terminal
                                .text_format(vte::Format::Text)
                                .unwrap_or_default()
                                .to_string()
                        } else {
                            status_ui::screen_text(&session.terminal)
                        };
                        let bounded = bounded_terminal_text(&text, params.lines as usize);
                        let snapshot = TextSnapshot {
                            session_id: params.session_id.clone(),
                            text: bounded.text,
                            lines: bounded.lines,
                            is_truncated: bounded.is_truncated,
                        };
                        match serde_json::to_value(snapshot) {
                            Ok(snapshot) => ControlResponse::success(id, snapshot),
                            Err(error) => ControlResponse::failure(
                                id,
                                ErrorCode::InternalError,
                                "Could not serialize terminal text",
                                Some(serde_json::json!({ "reason": error.to_string() })),
                            ),
                        }
                    }
                    None => ControlResponse::failure(
                        id,
                        ErrorCode::SessionNotFound,
                        "No session exists with that ID",
                        Some(serde_json::json!({ "sessionId": params.session_id })),
                    ),
                }
            }
            ControlCommand::NudgePost(params) => {
                if self.post_nudge(&params.text) {
                    ControlResponse::success(
                        id,
                        serde_json::json!({ "nudge": self.changes.pinned.nudge() }),
                    )
                } else {
                    ControlResponse::failure(
                        id,
                        ErrorCode::OperationRefused,
                        "No session is pinned to the side panel, so there is no place for a nudge",
                        None,
                    )
                }
            }
            ControlCommand::NudgeClear => {
                self.changes.pinned.set_nudge(None);
                ControlResponse::success(id, serde_json::json!({ "nudge": null }))
            }
            ControlCommand::SessionSelect(params) => {
                if self.hides(&params.session_id) {
                    self.hidden_session_refusal(id, &params.session_id)
                } else if self.is_pinned(&params.session_id) {
                    // It is in view already; the main area keeps its selection.
                    self.focus_pinned_session();
                    ControlResponse::success(
                        id,
                        serde_json::json!({
                            "selectedSessionId": self.selected_session_id(),
                            "pinnedSessionId": params.session_id,
                        }),
                    )
                } else if self.show_session(&params.session_id) {
                    ControlResponse::success(
                        id,
                        serde_json::json!({ "selectedSessionId": params.session_id }),
                    )
                } else {
                    session_not_found(id, &params.session_id)
                }
            }
            ControlCommand::SessionSendInput(params) => {
                match self.send_session_input(
                    &params.session_id,
                    &params.text,
                    params.append_enter,
                    PromptSender::Control,
                ) {
                    Some(bytes_written) => ControlResponse::success(
                        id,
                        serde_json::json!({ "bytesWritten": bytes_written }),
                    ),
                    None => session_not_found(id, &params.session_id),
                }
            }
            ControlCommand::SessionRename(params) => session_not_found(id, &params.session_id),
            ControlCommand::SessionSetWorktree(params) => session_not_found(id, &params.session_id),
            ControlCommand::SessionSetAlwaysOn(params) => session_not_found(id, &params.session_id),
            ControlCommand::SessionRestart(params) => session_not_found(id, &params.session_id),
            ControlCommand::SessionFork(params) => session_not_found(id, &params.session_id),
            ControlCommand::SessionClose(params) => {
                if params.allow_missing {
                    ControlResponse::success(
                        id,
                        serde_json::json!({"closedSessionId":params.session_id}),
                    )
                } else {
                    session_not_found(id, &params.session_id)
                }
            }
            ControlCommand::StateHookGet => ControlResponse::success(id, self.state_hook_summary()),
            ControlCommand::ClaudePresetsGet => ControlResponse::success(
                id,
                serde_json::json!({ "presets": self.claude_presets.borrow().presets }),
            ),
            ControlCommand::BriefGet => ControlResponse::success(id, self.brief.borrow().summary()),
            ControlCommand::SessionCreate(_)
            | ControlCommand::SessionPin(_)
            | ControlCommand::SessionUnpin
            | ControlCommand::SessionPark(_)
            | ControlCommand::SessionUnpark(_)
            | ControlCommand::FocusEnter(_)
            | ControlCommand::FocusExit
            | ControlCommand::SessionVisits(_)
            | ControlCommand::UiOpenDiff(_)
            | ControlCommand::UiOpenFile(_)
            | ControlCommand::UiOpenBoard(_)
            | ControlCommand::AppearanceSet(_)
            | ControlCommand::ShortcutSet(_)
            | ControlCommand::StateHookSet(_)
            | ControlCommand::ProjectSet(_)
            | ControlCommand::ProjectRemove(_)
            | ControlCommand::ProjectShelve(_)
            | ControlCommand::ProjectUnshelve(_)
            | ControlCommand::WorktreeList(_)
            | ControlCommand::WorktreeCreate(_)
            | ControlCommand::WorktreeReap(_)
            | ControlCommand::PrList(_)
            | ControlCommand::PrAcknowledge(_)
            | ControlCommand::PrSetAutoReview(_)
            | ControlCommand::PrLaunchReview(_)
            | ControlCommand::ClaudePresetsSet(_)
            | ControlCommand::ClaudePresetApply(_)
            | ControlCommand::BriefPost(_)
            | ControlCommand::AgentList(_)
            | ControlCommand::AgentPreview(_)
            | ControlCommand::AgentRestore(_)
            | ControlCommand::SessionSetState(_)
            | ControlCommand::SessionSetWaitingOnOthers(_)
            | ControlCommand::SessionReportTurnEnd(_)
            | ControlCommand::SessionAskUser(_)
            | ControlCommand::SessionCloseAsks(_)
            | ControlCommand::SessionNotifyWhenDone(_)
            | ControlCommand::SessionMessageManager(_)
            | ControlCommand::SessionOpenMagit(_)
            | ControlCommand::SessionOpenBranchReview(_) => {
                unreachable!("asynchronous command handled above")
            }
        };
        let _ = pending.respond(response);
    }
}
