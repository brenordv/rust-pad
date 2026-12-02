//! File I/O operations for the editor application.
//!
//! Handles opening files, saving (including save-as), creating new tabs,
//! session cleanup, and closing tabs with unsaved-change prompts.
//!
//! File dialogs and file reads run on background threads via the
//! [`IoWorker`](crate::io_worker::IoWorker) to keep the UI responsive.
//! Saves to known paths also run in the background. Results are polled
//! each frame in [`App::handle_io_responses`](super::App::handle_io_responses).

use crate::io_worker::{IoRequest, PendingSave, SaveAsContext};
use rust_pad_config::session::generate_session_id;
use rust_pad_core::document::ExternalChange;

use super::{App, DialogState};

/// What answering an Unsaved Changes prompt continues.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseScope {
    /// One tab's close; answering the prompt ends there.
    Tab,
    /// A Close All step; Save & Close or Discard prompts for the next
    /// modified, unpinned tab.
    All,
    /// Asked while the window closes, for a tab whose changes the next start
    /// won't bring back. A save keeps the tab open; the window closes once no
    /// such tab is left and no save is in flight.
    Exit,
}

impl App {
    /// Opens a file dialog on a background thread.
    ///
    /// The dialog and file read happen off the UI thread. The result is
    /// handled in [`handle_io_responses`](App::handle_io_responses).
    pub(crate) fn open_file_dialog(&mut self) {
        if self.io_activity.dialog_open {
            return;
        }

        self.io_activity.dialog_open = true;
        self.io_worker.send(IoRequest::OpenDialog {
            start_dir: self.file_dialog.resolve_directory(),
            max_file_size_bytes: self.max_file_size_bytes,
        });
    }

    /// Opens a file from a known path on a background thread.
    ///
    /// Used by the recent files menu. If the file is already open,
    /// switches to the existing tab immediately without I/O.
    pub(crate) fn open_file_path(&mut self, path: &std::path::Path) {
        // Check for duplicate synchronously to avoid unnecessary reads
        if let Some(idx) = self
            .tabs
            .documents
            .iter()
            .position(|d| d.file_path.as_deref() == Some(path))
        {
            self.tabs.switch_to(idx);
            return;
        }

        self.io_activity.pending_reads += 1;
        self.io_worker.send(IoRequest::ReadFile {
            path: path.to_path_buf(),
            max_file_size_bytes: self.max_file_size_bytes,
        });
    }

    /// Saves the active document.
    ///
    /// For file-backed documents, encodes content on the UI thread and
    /// writes on a background thread. For untitled documents, opens a
    /// save-as dialog. A document whose file is gone from disk, with its
    /// question pending, is kept instead
    /// ([`keep_deleted_file`](App::keep_deleted_file)): written back only when
    /// nothing at all is at its path. A document whose file another program
    /// changed, with its question pending, answers it with Keep My Version
    /// ([`keep_my_version_for_save`](App::keep_my_version_for_save)) once its
    /// text is encoded, then saves.
    pub(crate) fn save_active(&mut self) {
        let active = self.tabs.active;
        let question = self.tabs.active_doc().external_change;
        let answers_file_changed = match question {
            Some(ExternalChange::Deleted) => {
                self.keep_deleted_file(active, "keep_ctrl_s");
                return;
            }
            Some(ExternalChange::Modified) => true,
            None => false,
        };
        let doc = self.tabs.active_doc();
        if let Some(path) = doc.file_path.clone() {
            let content = match doc.encode_for_save() {
                Ok(bytes) => bytes,
                Err(e) => {
                    let msg = format!("Failed to encode document: {e:#}");
                    tracing::error!("{msg}");
                    crate::problem_log::log_problem(&msg);
                    return;
                }
            };
            let version = doc.content_version;
            // Before the worker request: the worker may write the file as
            // soon as it is sent, and Keep My Version records the other
            // program's file.
            if answers_file_changed {
                // Cmd+S and File > Save run this same save, so the Ctrl+S
                // label covers them too.
                self.keep_my_version_for_save(active, "keep_mine_ctrl_s");
            }

            // Record our own write up front so the live-file monitor does not
            // mistake this in-flight save for an external change before the
            // async `FileSaved` ack refreshes the mtime baseline.
            self.tabs.active_doc_mut().last_self_write = Some(std::time::Instant::now());

            self.io_activity.pending_saves.push(PendingSave {
                path: path.clone(),
                content_version: version,
            });
            self.io_worker.send(IoRequest::SaveFile { path, content });
        } else {
            self.save_as_dialog();
        }
    }

    /// Opens a save-as dialog on a background thread.
    ///
    /// Encodes the document content on the UI thread, then sends both
    /// the content and dialog parameters to the background thread.
    pub(crate) fn save_as_dialog(&mut self) {
        self.save_as_dialog_impl(false);
    }

    /// Creates a new empty tab and assigns it a session ID.
    pub(crate) fn new_tab(&mut self) {
        self.tabs.new_tab();
        self.tabs.documents.last_mut().unwrap().session_id = Some(generate_session_id());
    }

    /// Cleans up persisted session content for a tab being closed.
    pub(crate) fn cleanup_session_for_tab(&self, idx: usize) {
        if let Some(session_id) = &self.tabs.documents[idx].session_id {
            if let Some(store) = &self.session_store {
                let _ = store.delete_content(session_id);
            }
        }
    }

    /// Requests closing a tab, prompting for unsaved changes if modified.
    ///
    /// A request for the tab an open Unsaved Changes prompt is asking about
    /// does nothing, so the prompt keeps its tab and scope.
    pub(crate) fn request_close_tab(&mut self, idx: usize) {
        if matches!(self.dialog_state, DialogState::ConfirmClose { idx: open, .. } if open == idx) {
            return;
        }
        if idx < self.tabs.tab_count() && self.tabs.documents[idx].modified {
            self.dialog_state = DialogState::ConfirmClose {
                idx,
                scope: CloseScope::Tab,
            };
            self.confirm_focus = super::CONFIRM_CLOSE_CHOICES.len() - 1;
        } else if idx < self.tabs.tab_count() {
            // Persist scroll + cursor before the tab leaves memory, so
            // re-opening the file later restores the user's last position.
            if let Some(doc) = self.tabs.documents.get(idx) {
                self.persist_view_state(doc);
            }
            self.cleanup_session_for_tab(idx);
            self.tabs.close_tab(idx);
        }
    }

    /// Handles the Save & Close choice of the Unsaved Changes prompt.
    ///
    /// A file-backed tab is saved and closed, or kept open in the `Exit`
    /// scope; when the save fails it stays open with its changes, the failure
    /// is recorded in Help > Problems, and a Close All or exit walk in
    /// progress ends. An untitled tab is sent to the Save As flow and kept
    /// open, which also ends a walk. `scope` is the answered prompt's scope.
    ///
    /// Returns what [`continue_close`](App::continue_close) returns: `true`
    /// when the window may close now.
    pub(crate) fn confirm_close_save(&mut self, idx: usize, scope: CloseScope) -> bool {
        if idx >= self.tabs.tab_count() {
            self.dialog_state = DialogState::None;
            return self.continue_close(scope);
        }
        if self.tabs.documents[idx].file_path.is_some() {
            match self.tabs.documents[idx].save() {
                Ok(()) => {
                    match scope {
                        CloseScope::Tab | CloseScope::All => {
                            self.cleanup_session_for_tab(idx);
                            self.tabs.close_tab(idx);
                        }
                        CloseScope::Exit => {}
                    }
                    self.dialog_state = DialogState::None;
                    self.continue_close(scope)
                }
                Err(e) => {
                    let title = self.tabs.documents[idx].title.as_str();
                    tracing::warn!(
                        file = %title,
                        scope = ?scope,
                        error = %format!("{e:#}"),
                        "Save & Close failed; tab kept open"
                    );
                    let stopped = match scope {
                        CloseScope::Tab => "",
                        CloseScope::All => ". Close All stopped at this tab.",
                        CloseScope::Exit => ". The window stays open.",
                    };
                    crate::problem_log::log_problem(&format!(
                        "Save & Close couldn't save '{title}', so the tab stays open with its changes: {e:#}{stopped}"
                    ));
                    self.dialog_state = DialogState::None;
                    false
                }
            }
        } else {
            self.tabs.switch_to(idx);
            self.dialog_state = DialogState::None;
            self.save_as_dialog();
            false
        }
    }

    /// Handles the Discard choice of the Unsaved Changes prompt: closes the
    /// tab without saving, then continues `scope`, the answered prompt's
    /// scope.
    ///
    /// Returns what [`continue_close`](App::continue_close) returns: `true`
    /// when the window may close now.
    pub(crate) fn confirm_close_discard(&mut self, idx: usize, scope: CloseScope) -> bool {
        if idx < self.tabs.tab_count() {
            self.cleanup_session_for_tab(idx);
            self.tabs.close_tab(idx);
        }
        self.dialog_state = DialogState::None;
        self.continue_close(scope)
    }

    /// Requests a reload of the active document from disk.
    ///
    /// If the document is modified, prompts for confirmation first.
    /// If unmodified (or untitled), reloads immediately.
    pub(crate) fn request_reload_from_disk(&mut self) {
        let doc = self.tabs.active_doc();
        if doc.file_path.is_none() {
            return;
        }
        if doc.modified {
            self.dialog_state = DialogState::ConfirmReload;
            self.confirm_focus = super::CONFIRM_RELOAD_CHOICES.len() - 1;
        } else {
            self.do_reload_from_disk();
        }
    }

    /// Performs the actual reload from disk on the active document.
    pub(crate) fn do_reload_from_disk(&mut self) {
        let doc = self.tabs.active_doc_mut();
        if let Err(e) = doc.reload_from_disk(self.max_file_size_bytes) {
            let msg = format!("Failed to reload from disk: {e:#}");
            tracing::error!("{msg}");
            crate::problem_log::log_problem(&msg);
        }
    }

    /// Opens a save-a-copy dialog: saves content to a new path without
    /// changing the active document's path, title, or modified state.
    pub(crate) fn save_copy_dialog(&mut self) {
        self.save_as_dialog_impl(true);
    }

    /// Shared implementation for save-as and save-a-copy dialogs.
    ///
    /// When `is_copy` is true, the document state is not updated after
    /// the file is written (title, path, and modified flag remain unchanged).
    fn save_as_dialog_impl(&mut self, is_copy: bool) {
        if self.io_activity.dialog_open {
            return;
        }

        let doc = self.tabs.active_doc();
        let content = match doc.encode_for_save() {
            Ok(bytes) => bytes,
            Err(e) => {
                let msg = format!("Failed to encode document: {e:#}");
                tracing::error!("{msg}");
                crate::problem_log::log_problem(&msg);
                return;
            }
        };

        self.io_activity.dialog_open = true;
        self.io_activity.save_as_context = Some(SaveAsContext {
            content_version: doc.content_version,
            session_id: doc.session_id.clone(),
            original_path: doc.file_path.clone(),
            is_copy,
        });

        self.io_worker.send(IoRequest::SaveAsDialog {
            content,
            suggested_name: doc.title.clone(),
            start_dir: self.file_dialog.resolve_directory(),
        });
    }

    /// Closes all tabs that have no unsaved changes.
    ///
    /// Pinned tabs are always skipped, even if unchanged; the user explicitly
    /// asked the editor to keep them around. Iterates in reverse to keep
    /// indices stable.
    pub(crate) fn close_unchanged_tabs(&mut self) {
        let mut i = self.tabs.tab_count();
        while i > 0 {
            i -= 1;
            let doc = &self.tabs.documents[i];
            if !doc.modified && !doc.pinned {
                self.cleanup_session_for_tab(i);
                self.tabs.close_tab(i);
            }
        }
    }

    /// Closes all tabs except the active one.
    ///
    /// Pinned tabs other than the active one are skipped. Modified tabs are
    /// closed without prompting (same as existing "Close Others").
    ///
    /// Iterates in reverse so removals don't shift indices we still need
    /// to visit. The active tab is identified by comparing against the
    /// live `self.tabs.active`, which `TabManager::close_tab` keeps in
    /// sync after each removal, so the originally-active document remains
    /// active throughout.
    pub(crate) fn close_all_but_active(&mut self) {
        let mut i = self.tabs.tab_count();
        while i > 0 {
            i -= 1;
            if i == self.tabs.active {
                continue;
            }
            if self.tabs.documents[i].pinned {
                continue;
            }
            self.cleanup_session_for_tab(i);
            self.tabs.close_tab(i);
        }
    }

    /// Closes all tabs: first closes unmodified ones silently, then
    /// prompts sequentially for each remaining modified tab. Pinned tabs
    /// are always skipped.
    pub(crate) fn close_all_tabs(&mut self) {
        // First pass: close all unmodified, unpinned tabs silently
        let mut i = self.tabs.tab_count();
        while i > 0 {
            i -= 1;
            let doc = &self.tabs.documents[i];
            if !doc.modified && !doc.pinned {
                self.cleanup_session_for_tab(i);
                self.tabs.close_tab(i);
            }
        }

        self.continue_close(CloseScope::All);
    }

    /// Prompts for the next tab the resolved prompt's scope continues to: for
    /// `All`, the next modified, unpinned tab; for `Exit`, the first tab whose
    /// changes the next start won't bring back. With no such tab, `All` leaves
    /// the prompt as it is, and `Exit` closes the prompt, or waits in
    /// `ExitWaitingForIo` while a save is in flight.
    ///
    /// Returns `true` when an exit walk has no tab left to ask about and no
    /// save in flight, so the window may close now.
    pub(crate) fn continue_close(&mut self, scope: CloseScope) -> bool {
        match scope {
            CloseScope::Tab => false,
            CloseScope::All => {
                if let Some(idx) = self
                    .tabs
                    .documents
                    .iter()
                    .position(|d| d.modified && !d.pinned)
                {
                    self.tabs.switch_to(idx);
                    self.dialog_state = DialogState::ConfirmClose {
                        idx,
                        scope: CloseScope::All,
                    };
                    self.confirm_focus = super::CONFIRM_CLOSE_CHOICES.len() - 1;
                }
                false
            }
            CloseScope::Exit => {
                if let Some(&idx) = self.tabs_at_risk(self.untitled_kept_now()).first() {
                    self.prompt_exit_for(idx);
                    false
                } else if self.save_in_flight() {
                    self.dialog_state = DialogState::ExitWaitingForIo;
                    tracing::debug!("Exit waiting for a save to finish");
                    false
                } else {
                    self.dialog_state = DialogState::None;
                    tracing::info!("Every tab with unsaved changes answered; closing the window");
                    true
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_app;
    use crate::io_worker::IoResponse;
    use crate::test_support::{key_press, run_headless};
    use rust_pad_core::encoding::TextEncoding;
    use std::path::{Path, PathBuf};

    fn render_close_prompt(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        run_headless(ctx, raw, |ui| app.show_confirm_close_dialog(ui.ctx()));
    }

    /// Lays the Unsaved Changes prompt out in one empty pass, then presses
    /// Enter on its highlighted choice.
    fn choose_highlighted_close_choice(app: &mut App) {
        let ctx = egui::Context::default();
        render_close_prompt(app, &ctx, Vec::new());
        render_close_prompt(app, &ctx, vec![key_press(egui::Key::Enter)]);
    }

    /// Points the active tab at `name` under a directory that doesn't exist,
    /// so saving it fails, and types into it.
    fn edit_unwritable_tab(app: &mut App, dir: &Path, name: &str) -> PathBuf {
        let path = dir.join("no-such-dir").join(name);
        let doc = app.tabs.active_doc_mut();
        doc.file_path = Some(path.clone());
        doc.title = name.to_string();
        doc.insert_text("unsaved edit");
        path
    }

    /// Writes "original" to `name`, opens it in a new tab and types into it.
    /// Returns the tab's index and the file's path.
    fn open_edited_file(app: &mut App, dir: &Path, name: &str) -> (usize, PathBuf) {
        let path = dir.join(name);
        std::fs::write(&path, "original").unwrap();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text("edited ");
        (app.tabs.active, path)
    }

    /// Marks a file dialog as open, so a Save As request returns before it
    /// starts a native dialog.
    fn hold_file_dialog_open(app: &mut App) {
        app.io_activity.dialog_open = true;
    }

    fn problem_since(baseline: usize, needle: &str) -> Option<String> {
        crate::problem_log::records_since(baseline)
            .into_iter()
            .map(|entry| entry.message)
            .find(|message| message.contains(needle))
    }

    /// Returns an app with two untitled tabs holding "first" and "second",
    /// both modified.
    fn app_with_two_modified_tabs() -> App {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("first");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("second");
        app
    }

    #[test]
    fn save_and_close_keeps_the_tab_when_the_file_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let path = edit_unwritable_tab(&mut app, dir.path(), "save-close-unwritable.txt");
        app.dialog_state = DialogState::ConfirmClose {
            idx: 0,
            scope: CloseScope::Tab,
        };
        app.confirm_focus = 0;
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        choose_highlighted_close_choice(&mut app);

        assert_eq!(app.tabs.tab_count(), 1);
        let doc = &app.tabs.documents[0];
        assert_eq!(doc.file_path.as_deref(), Some(path.as_path()));
        assert_eq!(doc.title, "save-close-unwritable.txt");
        assert_eq!(doc.buffer.to_string(), "unsaved edit");
        assert!(doc.modified);
        assert!(matches!(app.dialog_state, DialogState::None));
        let message = problem_since(baseline, "save-close-unwritable.txt").unwrap();
        assert!(message.contains("failed to write file"));
        assert!(!message.contains("Close All stopped at this tab."));
    }

    #[test]
    fn save_and_close_keeps_the_tab_when_the_encoding_cannot_hold_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("save-close-legacy.txt");
        std::fs::write(&path, "original").unwrap();
        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        let idx = app.tabs.active;
        let doc = app.tabs.active_doc_mut();
        doc.encoding = TextEncoding::Legacy("windows-1252");
        doc.insert_text("\u{1F600}");
        app.dialog_state = DialogState::ConfirmClose {
            idx,
            scope: CloseScope::Tab,
        };

        app.confirm_close_save(idx, CloseScope::Tab);

        let doc = &app.tabs.documents[idx];
        assert_eq!(doc.file_path.as_deref(), Some(path.as_path()));
        assert!(doc.modified);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "original");
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn close_all_stops_at_a_tab_whose_save_fails() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let unwritable = edit_unwritable_tab(&mut app, dir.path(), "close-all-unwritable.txt");
        let (_, writable) = open_edited_file(&mut app, dir.path(), "close-all-writable.txt");
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        app.close_all_tabs();
        let DialogState::ConfirmClose {
            idx: prompted,
            scope,
        } = app.dialog_state
        else {
            panic!("Close All didn't prompt for a modified tab");
        };

        app.confirm_close_save(prompted, scope);

        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(
            app.tabs.documents[0].file_path.as_deref(),
            Some(unwritable.as_path())
        );
        assert_eq!(
            app.tabs.documents[1].file_path.as_deref(),
            Some(writable.as_path())
        );
        assert!(app.tabs.documents.iter().all(|doc| doc.modified));
        assert_eq!(std::fs::read_to_string(&writable).unwrap(), "original");
        let message = problem_since(baseline, "close-all-unwritable.txt").unwrap();
        assert!(message.contains("Close All stopped at this tab."));
    }

    #[test]
    fn save_and_close_on_an_untitled_tab_keeps_it_and_ends_close_all() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("untitled edit");
        open_edited_file(&mut app, dir.path(), "untitled-sibling.txt");
        hold_file_dialog_open(&mut app);
        app.dialog_state = DialogState::ConfirmClose {
            idx: 0,
            scope: CloseScope::All,
        };

        app.confirm_close_save(0, CloseScope::All);

        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(app.tabs.active, 0);
        let doc = &app.tabs.documents[0];
        assert!(doc.file_path.is_none());
        assert_eq!(doc.buffer.to_string(), "untitled edit");
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn save_and_close_writes_the_file_and_closes_the_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, path) = open_edited_file(&mut app, dir.path(), "save-close-ok.txt");
        app.dialog_state = DialogState::ConfirmClose {
            idx,
            scope: CloseScope::Tab,
        };

        app.confirm_close_save(idx, CloseScope::Tab);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited original");
        assert!(app
            .tabs
            .documents
            .iter()
            .all(|doc| doc.file_path.as_deref() != Some(path.as_path())));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn close_all_prompts_for_the_next_tab_after_a_successful_save() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (_, first) = open_edited_file(&mut app, dir.path(), "close-all-first.txt");
        let (_, second) = open_edited_file(&mut app, dir.path(), "close-all-second.txt");
        app.close_all_tabs();
        let DialogState::ConfirmClose {
            idx: prompted,
            scope,
        } = app.dialog_state
        else {
            panic!("Close All didn't prompt for a modified tab");
        };

        app.confirm_close_save(prompted, scope);

        assert_eq!(std::fs::read_to_string(&first).unwrap(), "edited original");
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(
            app.tabs.documents[0].file_path.as_deref(),
            Some(second.as_path())
        );
    }

    #[test]
    fn close_all_ends_when_another_dialog_replaces_its_prompt() {
        let mut app = app_with_two_modified_tabs();
        app.close_all_tabs();
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
        app.io_worker.inject_response(IoResponse::FileTooLarge {
            path: PathBuf::from("too-large.bin"),
            message: "File is too large".to_string(),
        });
        app.handle_io_responses();
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmLargeFile { .. }
        ));
        app.handle_escape_shortcut(egui::Key::Escape);
        app.request_close_tab(0);
        app.confirm_focus = 1;

        choose_highlighted_close_choice(&mut app);

        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.documents[0].buffer.to_string(), "second");
        assert!(app.tabs.documents[0].modified);
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn a_close_for_another_tab_during_close_all_does_not_continue_it() {
        let mut app = app_with_two_modified_tabs();
        app.close_all_tabs();
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
        app.request_close_tab(1);
        app.confirm_focus = 1;

        choose_highlighted_close_choice(&mut app);

        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.documents[0].buffer.to_string(), "first");
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn a_close_for_the_prompted_tab_leaves_the_close_all_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        open_edited_file(&mut app, dir.path(), "prompted.txt");
        open_edited_file(&mut app, dir.path(), "next.txt");
        app.close_all_tabs();
        app.tabs.documents[0].save().unwrap();

        app.request_close_tab(0);

        assert_eq!(app.tabs.tab_count(), 2);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
    }

    #[test]
    fn a_close_for_the_modified_prompted_tab_keeps_the_close_all_scope() {
        let mut app = app_with_two_modified_tabs();
        app.close_all_tabs();

        app.request_close_tab(0);

        assert_eq!(app.tabs.tab_count(), 2);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
    }

    #[test]
    fn test_close_all_cancel_stops_chain() {
        let mut app = app_with_two_modified_tabs();
        app.close_all_tabs();
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));

        choose_highlighted_close_choice(&mut app);

        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(app.tabs.tab_count(), 2);
    }
}
