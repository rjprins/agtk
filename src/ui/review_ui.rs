//! The review tab: every changed file of one scope, stacked in one scrollable view.

use super::*;
use crate::changes::{ChangesSnapshot, DiffScope};
use crate::workspace_tabs::{ReviewTabKey, WorkspaceTabId, WorkspaceTabs};

/// The most text a review sends to the viewer, before JSON escaping. Files past
/// it show as placeholders, so one huge branch cannot stall the viewer.
const MAX_REVIEW_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// What the viewer shows for the review on screen, so comments find their file.
pub(super) struct ReviewShown {
    key: ReviewTabKey,
    request_id: String,
    /// The worktree-relative path of each file, in the viewer's order.
    paths: Vec<String>,
}

impl Workspace {
    /// Opens the review of every file in `scope` of the selected worktree.
    pub(super) fn open_review(&self, scope: DiffScope) {
        let Some(owner) = self.selected_session_id() else {
            return;
        };
        let Some(snapshot) = self.changes.state.borrow().snapshot.clone() else {
            return;
        };
        let key = ReviewTabKey {
            worktree_root: snapshot.context.root.to_string_lossy().into_owned(),
            scope,
        };
        if self
            .workspace_tabs
            .borrow_mut()
            .open_review(key.clone(), &owner)
            .is_none()
        {
            self.show_error("Could not open a review in the selected worktree");
            return;
        }
        self.render_workspace_tabs();
        self.activate_review_tab(&key);
    }

    pub(super) fn activate_review_tab(&self, key: &ReviewTabKey) {
        let tab = WorkspaceTabId::Review(key.clone());
        if !self.workspace_tabs.borrow_mut().select_tab(&tab) {
            return;
        }
        let title = review_title(&key.scope);
        self.stack.set_visible_child_name("changes-diff");
        self.session_context_bar.set_visible(false);
        self.context_pr.set_visible(false);
        self.search_bar.set_search_mode(false);
        self.diff_heading.set_text(&title);
        self.content_title.set_title(&title);
        self.diff_navigation.set_visible(true);
        self.diff_navigation.set_sensitive(true);
        self.markdown_presentation.set_visible(false);
        self.open_in_emacs_button.set_visible(false);
        self.diff_stale_label.set_visible(false);
        self.diff_reload_button.set_label("Reload review");
        self.diff_reload_button.set_sensitive(true);
        self.diff_stale_banner.set_visible(true);
        self.render_workspace_tabs();
        self.set_diff_actions_enabled(true);
        self.load_review(key.clone());
    }

    /// Reads every file of the review off the GTK thread, then shows them all.
    pub(super) fn load_review(&self, key: ReviewTabKey) {
        let snapshot = self
            .changes
            .state
            .borrow()
            .snapshot
            .clone()
            .filter(|snapshot| snapshot.context.root.to_string_lossy() == key.worktree_root);
        let Some(snapshot) = snapshot else {
            self.show_viewer_placeholder(
                &review_title(&key.scope),
                "Refresh the Changes sidebar before reloading this review",
                None,
                &[],
            );
            return;
        };
        let files = files_in_scope(&snapshot, &key.scope);
        if files.is_empty() {
            self.show_viewer_placeholder(
                &review_title(&key.scope),
                "No files changed in this scope",
                None,
                &[],
            );
            return;
        }
        let request = self.diff_request_sequence.get().wrapping_add(1);
        self.diff_request_sequence.set(request);
        let request_id = format!("{}-{request}", WorkspaceTabs::review_tab_id(&key));
        *self.diff_current_request.borrow_mut() = Some(request_id.clone());
        *self.review_shown.borrow_mut() = None;
        self.diff_placeholder
            .set_text(&format!("Loading {} files…", files.len()));
        self.diff_placeholder.set_visible(true);
        self.diff_viewer_host.set_visible(false);
        let context = snapshot.context.clone();
        let result = self
            .changes_io
            .submit(move || read_review_documents(&context, files));
        let workspace = self.clone();
        glib::spawn_future_local(async move {
            let Ok(documents) = result.await else {
                return;
            };
            let current = workspace.workspace_tabs.borrow().visible_tab()
                == Some(&WorkspaceTabId::Review(key.clone()))
                && workspace.diff_current_request.borrow().as_deref() == Some(request_id.as_str());
            if current {
                workspace.show_review(&key, request_id, documents);
            }
        });
    }

    fn show_review(&self, key: &ReviewTabKey, request_id: String, documents: Vec<ReviewDocument>) {
        let root = Path::new(&key.worktree_root);
        let paths = documents
            .iter()
            .map(|document| document.path.clone())
            .collect::<Vec<_>>();
        let files = documents
            .into_iter()
            .map(|document| review_file_payload(root, document))
            .collect::<Vec<_>>();
        let payload = serde_json::json!({
            "requestId": request_id,
            "tabId": WorkspaceTabs::review_tab_id(key),
            "title": review_title(&key.scope),
            "files": files,
        });
        self.ensure_code_viewer();
        self.refresh_comment_sessions();
        let (theme, font_family, font_size) = self.viewer_appearance();
        let Some(viewer) = self.code_viewer.borrow().clone() else {
            return;
        };
        viewer.set_appearance(theme, &font_family, font_size);
        if let Err(error) = viewer.show_review(&payload) {
            self.show_viewer_placeholder(&review_title(&key.scope), &error, None, &[]);
            return;
        }
        *self.review_shown.borrow_mut() = Some(ReviewShown {
            key: key.clone(),
            request_id,
            paths,
        });
        self.diff_placeholder.set_visible(false);
        self.diff_viewer_host.set_visible(true);
        viewer.focus();
    }

    /// The file and version a comment on the review is about, from its document ID.
    pub(super) fn review_comment_place(
        &self,
        document_id: &str,
    ) -> Option<(String, Option<String>)> {
        let shown = self.review_shown.borrow();
        let shown = shown.as_ref()?;
        if self.workspace_tabs.borrow().visible_tab()
            != Some(&WorkspaceTabId::Review(shown.key.clone()))
        {
            return None;
        }
        let (request_id, index) = document_id.rsplit_once('#')?;
        if request_id != shown.request_id {
            return None;
        }
        let path = shown.paths.get(index.parse::<usize>().ok()?)?.clone();
        Some((path, comment_version(&shown.key.scope)))
    }

    pub(super) fn reload_active_review(&self) {
        if let Some(WorkspaceTabId::Review(key)) =
            self.workspace_tabs.borrow().visible_tab().cloned()
        {
            self.load_review(key);
        }
    }

    pub(super) fn close_review_tab(&self, key: &ReviewTabKey) {
        if self
            .review_shown
            .borrow()
            .as_ref()
            .is_some_and(|shown| &shown.key == key)
        {
            *self.review_shown.borrow_mut() = None;
        }
        let next = self.workspace_tabs.borrow_mut().close_review(key);
        self.render_workspace_tabs();
        self.show_tab_after_close(next);
    }
}

/// One file of a review as read from Git: its diff, or why it shows no text.
pub(super) struct ReviewDocument {
    path: String,
    source_path: Option<PathBuf>,
    result: Result<DiffDocumentResult, String>,
}

fn read_review_documents(
    context: &WorktreeContext,
    files: Vec<ChangedFile>,
) -> Vec<ReviewDocument> {
    let mut budget = MAX_REVIEW_TEXT_BYTES;
    files
        .into_iter()
        .map(|file| {
            let path = crate::changes::display_changed_path(&file);
            let source_path = file.new_path.as_deref().map(|new_path| {
                use std::os::unix::ffi::OsStrExt;
                context.root.join(std::ffi::OsStr::from_bytes(new_path))
            });
            let result = if budget == 0 {
                Err("Left out: the review holds as much text as it can show".to_owned())
            } else {
                crate::changes::read_diff_document(context, &file).map(|result| match result {
                    DiffDocumentResult::Text(document)
                        if document.original.len() + document.modified.len() > budget =>
                    {
                        budget = 0;
                        DiffDocumentResult::Placeholder(crate::changes::DiffPlaceholder {
                            path: document.path,
                            reason: "Left out: the review holds as much text as it can show"
                                .to_owned(),
                            byte_size: None,
                            original_label: document.original_label,
                            modified_label: document.modified_label,
                            metadata: document.metadata,
                            identity: document.identity,
                        })
                    }
                    DiffDocumentResult::Text(document) => {
                        budget -= document.original.len() + document.modified.len();
                        DiffDocumentResult::Text(document)
                    }
                    placeholder => placeholder,
                })
            };
            ReviewDocument {
                path,
                source_path,
                result,
            }
        })
        .collect()
}

fn review_file_payload(root: &Path, document: ReviewDocument) -> serde_json::Value {
    let source_path = document
        .source_path
        .filter(|path| path.starts_with(root))
        .map(|path| path.to_string_lossy().into_owned());
    match document.result {
        Ok(DiffDocumentResult::Text(text))
            if text.original != text.modified || !text.metadata.is_empty() =>
        {
            serde_json::json!({
                "path": text.path,
                "original": text.original,
                "modified": text.modified,
                "originalLabel": text.original_label,
                "modifiedLabel": text.modified_label,
                "language": text.language,
                "metadata": text.metadata,
                "sourcePath": source_path,
            })
        }
        Ok(DiffDocumentResult::Text(text)) => serde_json::json!({
            "path": text.path,
            "placeholder": "No content changes",
            "metadata": text.metadata,
        }),
        Ok(DiffDocumentResult::Placeholder(placeholder)) => {
            let size = placeholder
                .byte_size
                .map(|size| format!(" ({size} bytes)"))
                .unwrap_or_default();
            serde_json::json!({
                "path": placeholder.path,
                "placeholder": format!("{}{size}", placeholder.reason),
                "metadata": placeholder.metadata,
            })
        }
        Err(error) => serde_json::json!({
            "path": document.path,
            "placeholder": format!("Could not load this diff: {error}"),
        }),
    }
}

/// The files of `scope` in the snapshot, each set to that scope.
pub(super) fn files_in_scope(snapshot: &ChangesSnapshot, scope: &DiffScope) -> Vec<ChangedFile> {
    let files = match scope {
        DiffScope::All => &snapshot.all_changes,
        DiffScope::Staged => &snapshot.staged,
        DiffScope::Unstaged => &snapshot.unstaged,
        DiffScope::Untracked => &snapshot.untracked,
        DiffScope::Committed => &snapshot.branch_changes,
        DiffScope::Commit { .. } => return Vec::new(),
    };
    files
        .iter()
        .cloned()
        .map(|mut file| {
            file.scope = scope.clone();
            file
        })
        .collect()
}

pub(super) fn review_title(scope: &DiffScope) -> String {
    let scope = match scope {
        DiffScope::All => "All changes",
        DiffScope::Staged => "Staged",
        DiffScope::Unstaged => "Unstaged",
        DiffScope::Untracked => "Untracked",
        DiffScope::Committed => "Committed on branch",
        DiffScope::Commit { .. } => "Commit",
    };
    format!("Review · {scope}")
}

/// Which version of the file a comment quotes, when it is not the worktree's.
pub(super) fn comment_version(scope: &DiffScope) -> Option<String> {
    match scope {
        DiffScope::Staged => Some("staged version".to_owned()),
        DiffScope::Commit { oid } => Some(format!("as of commit {}", oid.get(..10).unwrap_or(oid))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_names_the_staged_version() {
        assert_eq!(
            comment_version(&DiffScope::Staged).as_deref(),
            Some("staged version")
        );
        assert_eq!(comment_version(&DiffScope::Committed), None);
    }
}
