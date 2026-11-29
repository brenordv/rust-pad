//! Close guard: a window close is held while any tab has changes the next
//! start won't bring back.
//!
//! The session snapshot taken in `on_exit` keeps an untitled tab's text, but
//! only the path of a tab opened from a file. It keeps no untitled text when
//! Restore Files on Startup is off, when the window has no working session
//! store, or when the text is over the session size limit. While a modified tab
//! falls under any of those, a window close is cancelled and each such tab is
//! answered with the Unsaved Changes prompt; the window then closes once no
//! save is in flight. A close can arrive while the window is minimized or
//! occluded; the window is then restored so the question is seen.

use eframe::egui;
use rust_pad_core::document::Document;

use super::file_ops::CloseScope;
use super::{App, DialogState};

/// Most tab titles the exit report names.
const EXIT_REPORT_MAX_TITLES: usize = 5;

/// What the per-frame check of an open exit prompt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExitRecheck {
    /// No exit prompt is open, or its tab is still at risk.
    Unchanged,
    /// The prompt now asks about another tab, or the walk waits for a save.
    /// A choice made in this frame was aimed at the previous tab, so it is
    /// dropped.
    Moved,
    /// No tab is left at risk and no save is in flight; the window may close.
    Finished,
}

/// Whether `doc`'s changes are lost when the window closes: it is modified,
/// and either opened from a file (the session keeps only its path) or
/// untitled and not kept by the session (`untitled_kept` is false, or its
/// text is over the `max_kb` cap).
fn edits_lost_on_exit(doc: &Document, untitled_kept: bool, max_kb: usize) -> bool {
    doc.modified
        && (doc.file_path.is_some()
            || !untitled_kept
            || session_omits_content(doc.buffer.len_bytes(), max_kb))
}

/// Whether the session snapshot leaves out a tab's text of `len_bytes` bytes
/// under a cap of `max_kb` KiB, where 0 means no cap.
pub(super) fn session_omits_content(len_bytes: usize, max_kb: usize) -> bool {
    max_kb > 0 && len_bytes > max_kb * 1024
}

/// The Help > Problems message for an exit that closed without the prompt,
/// naming up to five of `titles` and counting the rest.
fn exit_loss_message(titles: &[&str]) -> String {
    let mut names = titles
        .iter()
        .take(EXIT_REPORT_MAX_TITLES)
        .map(|title| format!("'{title}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let rest = titles.len().saturating_sub(EXIT_REPORT_MAX_TITLES);
    if rest > 0 {
        names.push_str(&format!(", and {rest} more"));
    }
    format!(
        "rust-pad closed without asking about unsaved changes in {names}; those changes weren't \
         kept. Closing the window asks first; quitting from the macOS app menu or the Dock, \
         logging off or shutting down doesn't."
    )
}

impl App {
    /// Cancels a requested window close while any tab has changes the next
    /// start won't bring back, and opens the Unsaved Changes prompt for the
    /// first such tab, in the `Exit` scope, unless another dialog is open.
    ///
    /// Another open dialog keeps its state (a Close All in progress
    /// included), so the user finishes it and the next close attempt asks.
    /// With no tab at risk the close goes through, also while the exit waits
    /// for a save. A hidden window is restored and focused so the user sees
    /// why it didn't close.
    ///
    /// Returns `true` when it cancelled a close.
    pub(crate) fn guard_unpersisted_close(&mut self, ctx: &egui::Context) -> bool {
        let (close_requested, hidden) = ctx.input(|i| {
            let viewport = i.viewport();
            (
                viewport.close_requested(),
                viewport.visible() == Some(false),
            )
        });
        if !close_requested {
            return false;
        }
        let untitled_kept = self.untitled_kept_retrying();
        let at_risk = self.tabs_at_risk(untitled_kept);
        let Some(&first) = at_risk.first() else {
            return false;
        };

        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        let may_prompt = match self.dialog_state {
            DialogState::None | DialogState::ExitWaitingForIo => true,
            DialogState::ConfirmClose { .. }
            | DialogState::ConfirmReload
            | DialogState::ConfirmLargeFile { .. }
            | DialogState::FileOpenError { .. }
            | DialogState::PrintError { .. } => false,
        };
        if may_prompt {
            tracing::info!(
                at_risk = at_risk.len(),
                "Window close held: tabs have changes the next start won't bring back"
            );
            self.prompt_exit_for(first);
        }
        true
    }

    /// Indices of the tabs whose changes the next start won't bring back, in
    /// tab order, pinned tabs included.
    pub(super) fn tabs_at_risk(&self, untitled_kept: bool) -> Vec<usize> {
        self.tabs
            .documents
            .iter()
            .enumerate()
            .filter(|(_, doc)| edits_lost_on_exit(doc, untitled_kept, self.session_content_max_kb))
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Opens the Unsaved Changes prompt for tab `idx` in the `Exit` scope,
    /// with that tab active and the highlight on Cancel.
    pub(super) fn prompt_exit_for(&mut self, idx: usize) {
        self.tabs.switch_to(idx);
        self.dialog_state = DialogState::ConfirmClose {
            idx,
            scope: CloseScope::Exit,
        };
        self.confirm_focus = super::CONFIRM_CLOSE_CHOICES.len() - 1;
    }

    /// Whether the next start brings back modified untitled tabs, after one
    /// retried snapshot when earlier ones failed. Takes no snapshot when no
    /// modified untitled tab is open.
    fn untitled_kept_retrying(&mut self) -> bool {
        let any_untitled = self
            .tabs
            .documents
            .iter()
            .any(|doc| doc.modified && doc.file_path.is_none());
        if !any_untitled {
            return true;
        }
        self.restore_open_files && self.can_keep_unsaved_tabs()
    }

    /// Whether the next start brings back modified untitled tabs, judged
    /// from the last snapshot without taking one.
    pub(super) fn untitled_kept_now(&self) -> bool {
        self.restore_open_files && self.session_snapshots_healthy()
    }

    /// Whether a save to a known path is still being written.
    pub(super) fn save_in_flight(&self) -> bool {
        !self.io_activity.pending_saves.is_empty()
    }

    /// Whether the session snapshot taken at exit will keep the unsaved tabs.
    ///
    /// After earlier snapshot failures it takes one snapshot now, so a failure
    /// that has since cleared doesn't hold the close.
    fn can_keep_unsaved_tabs(&mut self) -> bool {
        if self.session_store.is_none() {
            return false;
        }
        if self.consecutive_snapshot_failures > 0 {
            self.run_session_snapshot(false);
        }
        self.session_snapshots_healthy()
    }

    /// Whether a session store exists and its last snapshot succeeded.
    fn session_snapshots_healthy(&self) -> bool {
        self.session_store.is_some() && self.consecutive_snapshot_failures == 0
    }

    /// Checks an open `Exit` prompt without I/O, each frame it is shown. When
    /// its tab is gone or no longer at risk (saved elsewhere, kept by the
    /// session again, or an earlier tab closed and shifted the index), the
    /// exit walk moves on to the next tab at risk.
    pub(crate) fn recheck_exit_prompt(&mut self) -> ExitRecheck {
        let DialogState::ConfirmClose {
            idx,
            scope: CloseScope::Exit,
        } = self.dialog_state
        else {
            return ExitRecheck::Unchanged;
        };
        let untitled_kept = self.untitled_kept_now();
        let still_at_risk =
            self.tabs.documents.get(idx).is_some_and(|doc| {
                edits_lost_on_exit(doc, untitled_kept, self.session_content_max_kb)
            });
        if still_at_risk {
            ExitRecheck::Unchanged
        } else if self.continue_close(CloseScope::Exit) {
            ExitRecheck::Finished
        } else {
            ExitRecheck::Moved
        }
    }

    /// Returns `chosen`, the Unsaved Changes prompt's choice this frame, or
    /// `None` when the exit prompt `moved` to another tab this frame; then the
    /// highlight also goes back to Cancel, so keys pressed in that frame don't
    /// carry over.
    pub(crate) fn settle_moved_prompt(
        &mut self,
        moved: bool,
        chosen: Option<usize>,
    ) -> Option<usize> {
        if !moved {
            return chosen;
        }
        self.confirm_focus = super::CONFIRM_CLOSE_CHOICES.len() - 1;
        None
    }

    /// Applies the I/O worker's results, then closes the window in the same
    /// frame when they end the save an exit walk waits for.
    pub(crate) fn handle_io_and_finish_exit(&mut self, ctx: &egui::Context) {
        self.handle_io_responses();
        self.finish_exit_after_io(ctx);
    }

    /// Closes the window once an exit walk that waits in `ExitWaitingForIo`
    /// has no save left in flight. Does nothing in any other dialog state.
    fn finish_exit_after_io(&mut self, ctx: &egui::Context) {
        if matches!(self.dialog_state, DialogState::ExitWaitingForIo) && !self.save_in_flight() {
            self.dialog_state = DialogState::None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Records in Help > Problems the tabs whose changes the next start won't
    /// bring back, for an exit that closed without the prompt. The entry
    /// names up to five tab titles, never their text or paths.
    pub(crate) fn report_exit_without_prompt(&self) {
        let titles: Vec<&str> = self
            .tabs_at_risk(self.untitled_kept_now())
            .into_iter()
            .map(|idx| self.tabs.documents[idx].title.as_str())
            .collect();
        if titles.is_empty() {
            return;
        }
        let listed = &titles[..titles.len().min(EXIT_REPORT_MAX_TITLES)];
        tracing::warn!(
            tabs = titles.len(),
            titles = ?listed,
            "Closed without asking about tabs with unsaved changes"
        );
        crate::problem_log::log_problem(&exit_loss_message(&titles));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_app;
    use crate::io_worker::{IoResponse, PendingSave};
    use crate::tabs::TabManager;
    use crate::test_support::{key_press, run_headless_output};
    use eframe::App as _;
    use egui::{ViewportCommand, ViewportId};
    use egui_kittest::kittest::Queryable;
    use rust_pad_config::session::SessionStore;
    use rust_pad_config::test_storage::SharedMemoryStorage;
    use rust_pad_core::encoding::TextEncoding;
    use rust_pad_core::history::{HistoryConfig, PersistenceLayer};
    use std::path::{Path, PathBuf};

    const ON_DISK: &str = "original line\n";
    const TYPED: &str = "EDITED ";
    const SAVE_AND_CLOSE: usize = 0;
    const DISCARD: usize = 1;
    const CANCEL: usize = 2;

    /// A temp data directory holding the session store and the undo-history
    /// database, and a temp directory for the files the tests edit.
    struct Stores {
        data: tempfile::TempDir,
        files: tempfile::TempDir,
    }

    impl Stores {
        fn new() -> Self {
            Self {
                data: tempfile::tempdir().unwrap(),
                files: tempfile::tempdir().unwrap(),
            }
        }

        /// Writes `ON_DISK` to `name` and returns its path.
        fn file(&self, name: &str) -> PathBuf {
            let path = self.files.path().join(name);
            std::fs::write(&path, ON_DISK).unwrap();
            path
        }

        fn app(&self) -> App {
            let config = HistoryConfig {
                hot_capacity: 50,
                max_history_depth: 500,
                group_timeout_ms: 500,
                data_dir: self.data.path().to_path_buf(),
            };
            let mut app = test_app();
            app.tabs = TabManager::with_persistence(
                PersistenceLayer::open(self.data.path()).unwrap(),
                config,
            );
            app.session_store =
                Some(SessionStore::open(&self.data.path().join("session.redb")).unwrap());
            app.config_path = self.data.path().join("rust-pad.json");
            app
        }

        /// A new app on the same stores with the session restored, as the
        /// next start does.
        fn relaunch(&self) -> App {
            let mut app = self.app();
            let max_kb = app.session_content_max_kb;
            App::restore_session(&mut app.tabs, &app.session_store, max_kb);
            app
        }
    }

    /// Lays the Unsaved Changes prompt out in one empty pass, then presses
    /// Enter on `choice`; returns the commands that pass sent.
    fn answer_prompt(app: &mut App, choice: usize) -> Vec<ViewportCommand> {
        let ctx = egui::Context::default();
        render_dialog(app, &ctx, Vec::new());
        app.confirm_focus = choice;
        render_dialog(app, &ctx, vec![key_press(egui::Key::Enter)])
    }

    /// Runs the frame's I/O step, `handle_io_and_finish_exit`, in one pass and
    /// returns the commands it sent.
    fn run_io_frame(app: &mut App) -> Vec<ViewportCommand> {
        let ctx = egui::Context::default();
        let output = ctx.run_logic(&egui::RawInput::default(), |ctx| {
            app.handle_io_and_finish_exit(ctx);
        });
        output
            .viewport_commands
            .get(&ViewportId::ROOT)
            .cloned()
            .unwrap_or_default()
    }

    /// Marks a save of the active tab's text to `path` as in flight, then
    /// answers the open exit prompt with Save & Close.
    fn save_and_close_while_a_save_is_in_flight(app: &mut App, path: &Path) {
        let content_version = app.tabs.active_doc().content_version;
        app.io_activity.pending_saves.push(PendingSave {
            path: path.to_path_buf(),
            content_version,
        });
        answer_prompt(app, SAVE_AND_CLOSE);
    }

    /// An egui_kittest harness rendering `app`'s Unsaved Changes prompt, run
    /// until the prompt settles.
    fn prompt_harness(app: App) -> egui_kittest::Harness<'static, App> {
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(800.0, 600.0))
            .build_ui_state(
                |ui, app: &mut App| app.show_confirm_close_dialog(ui.ctx()),
                app,
            );
        harness.run();
        harness
    }

    /// Queues a primary click at `pos` whose move, press and release all
    /// arrive in the harness's next frame.
    fn queue_click_in_one_frame(harness: &mut egui_kittest::Harness<'_, App>, pos: egui::Pos2) {
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        harness.input_mut().events.extend([
            egui::Event::PointerMoved(pos),
            button(true),
            button(false),
        ]);
    }

    fn problems_since(baseline: usize, needle: &str) -> Vec<String> {
        crate::problem_log::records_since(baseline)
            .into_iter()
            .map(|entry| entry.message)
            .filter(|message| message.contains(needle))
            .collect()
    }

    /// Opens `path` in place of the initial untitled tab and types `TYPED`
    /// at its start.
    fn edit_file_tab(app: &mut App, path: &Path) {
        app.tabs.open_file(path).unwrap();
        app.tabs.close_tab(0);
        app.tabs.active_doc_mut().insert_text(TYPED);
    }

    /// Requests a window close through the per-frame hook `eframe::App::logic`
    /// runs, and returns the viewport commands it sent.
    fn close_window(app: &mut App) -> Vec<ViewportCommand> {
        let ctx = egui::Context::default();
        let output = ctx.run_logic(&close_request(false), |ctx| app.instance_tick(ctx));
        output
            .viewport_commands
            .get(&ViewportId::ROOT)
            .cloned()
            .unwrap_or_default()
    }

    fn close_request(minimized: bool) -> egui::RawInput {
        let mut raw = egui::RawInput::default();
        raw.viewports.insert(
            ViewportId::ROOT,
            egui::ViewportInfo {
                events: vec![egui::ViewportEvent::Close],
                minimized: Some(minimized),
                occluded: Some(false),
                ..Default::default()
            },
        );
        raw
    }

    fn run_guard(app: &mut App, raw: &egui::RawInput) -> Vec<ViewportCommand> {
        let ctx = egui::Context::default();
        let output = ctx.run_logic(raw, |ctx| {
            app.guard_unpersisted_close(ctx);
        });
        output
            .viewport_commands
            .get(&ViewportId::ROOT)
            .cloned()
            .unwrap_or_default()
    }

    fn app_with_unsaved_tab() -> App {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("unsaved");
        app
    }

    fn file_session_store(dir: &tempfile::TempDir) -> SessionStore {
        SessionStore::open(&dir.path().join("session.redb")).unwrap()
    }

    fn render_dialog(
        app: &mut App,
        ctx: &egui::Context,
        events: Vec<egui::Event>,
    ) -> Vec<ViewportCommand> {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(800.0, 600.0),
            )),
            events,
            ..Default::default()
        };
        let output = run_headless_output(ctx, raw, |ui| {
            app.show_confirm_close_dialog(ui.ctx());
        });
        output.viewport_output[&ViewportId::ROOT].commands.clone()
    }

    #[test]
    fn closing_the_window_asks_about_a_modified_file_tab() {
        let stores = Stores::new();
        let file = stores.file("asks.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);

        let commands = close_window(&mut app);

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose { idx: 0, .. }
        ));
        assert_eq!(app.confirm_focus, 2);
    }

    #[test]
    fn the_exit_prompt_uses_the_exit_scope() {
        let stores = Stores::new();
        let file = stores.file("scope.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);

        close_window(&mut app);

        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                scope: CloseScope::Exit,
                ..
            }
        ));
    }

    #[test]
    fn save_on_exit_keeps_the_edits_and_their_undo_history() {
        let stores = Stores::new();
        let file = stores.file("save-on-exit.txt");
        let (commands, next_close) = {
            let mut app = stores.app();
            edit_file_tab(&mut app, &file);
            close_window(&mut app);
            let commands = answer_prompt(&mut app, SAVE_AND_CLOSE);
            let next_close = close_window(&mut app);
            app.on_exit();
            (commands, next_close)
        };

        let app = stores.relaunch();

        assert!(commands.contains(&ViewportCommand::Close));
        assert!(next_close.is_empty());
        let edited = format!("{TYPED}{ON_DISK}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), edited);
        let doc = app.tabs.active_doc();
        assert_eq!(doc.file_path.as_deref(), Some(file.as_path()));
        assert_eq!(doc.buffer.to_string(), edited);
        assert!(!doc.modified);
        assert!(doc.history.can_undo());
    }

    #[test]
    fn discard_on_exit_closes_the_window_and_leaves_the_file() {
        let stores = Stores::new();
        let file = stores.file("discard-on-exit.txt");
        let commands = {
            let mut app = stores.app();
            edit_file_tab(&mut app, &file);
            close_window(&mut app);
            let commands = answer_prompt(&mut app, DISCARD);
            app.on_exit();
            commands
        };

        let app = stores.relaunch();

        assert!(commands.contains(&ViewportCommand::Close));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), ON_DISK);
        assert!(app
            .tabs
            .documents
            .iter()
            .all(|doc| doc.file_path.as_deref() != Some(file.as_path())));
    }

    #[test]
    fn cancel_on_exit_keeps_the_window_and_the_edits() {
        let stores = Stores::new();
        let file = stores.file("cancel-on-exit.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);
        close_window(&mut app);

        let commands = answer_prompt(&mut app, CANCEL);

        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(app.tabs.active_doc().modified);
        assert_eq!(close_window(&mut app), vec![ViewportCommand::CancelClose]);
    }

    #[test]
    fn the_exit_walk_skips_tabs_the_session_keeps() {
        let stores = Stores::new();
        let first = stores.file("walk-first.txt");
        let pinned = stores.file("walk-pinned.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &first);
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("kept by the session");
        app.tabs.open_file(&pinned).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        app.tabs.active_doc_mut().pinned = true;
        close_window(&mut app);
        answer_prompt(&mut app, DISCARD);
        let after_discard = matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 1,
                scope: CloseScope::Exit
            }
        );

        let commands = answer_prompt(&mut app, SAVE_AND_CLOSE);

        assert!(after_discard);
        assert!(commands.contains(&ViewportCommand::Close));
        assert_eq!(app.tabs.tab_count(), 2);
        let untitled = &app.tabs.documents[0];
        assert!(untitled.file_path.is_none());
        assert!(untitled.modified);
        let saved = &app.tabs.documents[1];
        assert_eq!(saved.file_path.as_deref(), Some(pinned.as_path()));
        assert!(!saved.modified);
        assert_eq!(
            std::fs::read_to_string(&pinned).unwrap(),
            format!("{TYPED}{ON_DISK}")
        );
        assert_eq!(std::fs::read_to_string(&first).unwrap(), ON_DISK);
    }

    #[test]
    fn closing_asks_about_untitled_tabs_when_restore_is_off() {
        let stores = Stores::new();
        let mut app = stores.app();
        app.restore_open_files = false;
        app.tabs.active_doc_mut().insert_text(TYPED);

        let commands = close_window(&mut app);

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
    }

    #[test]
    fn a_failed_save_on_exit_keeps_the_window_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let doc = app.tabs.active_doc_mut();
        doc.file_path = Some(dir.path().join("no-such-dir").join("exit-unwritable.txt"));
        doc.title = "exit-unwritable.txt".to_string();
        doc.insert_text("unsaved edit");
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        close_window(&mut app);

        let commands = answer_prompt(&mut app, SAVE_AND_CLOSE);

        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(app.tabs.active_doc().modified);
        let entries = problems_since(baseline, "exit-unwritable.txt");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].contains("The window stays open."));
        assert_eq!(close_window(&mut app), vec![ViewportCommand::CancelClose]);
    }

    #[test]
    fn save_and_close_on_an_untitled_tab_during_exit_keeps_the_window_open() {
        let stores = Stores::new();
        let mut app = stores.app();
        app.restore_open_files = false;
        let doc = app.tabs.active_doc_mut();
        doc.encoding = TextEncoding::Legacy("windows-1252");
        doc.insert_text("\u{1F600}");
        close_window(&mut app);

        let commands = answer_prompt(&mut app, SAVE_AND_CLOSE);

        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(!app.io_activity.dialog_open);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(app.tabs.active_doc().modified);
        assert_eq!(close_window(&mut app), vec![ViewportCommand::CancelClose]);
    }

    #[test]
    fn a_replaced_exit_prompt_keeps_the_window_open() {
        let ctx = egui::Context::default();
        let stores = Stores::new();
        let file = stores.file("replaced.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);
        close_window(&mut app);
        app.io_worker.inject_response(IoResponse::FileTooLarge {
            path: PathBuf::from("too-large.bin"),
            message: "File is too large".to_string(),
        });
        app.handle_io_responses();
        let replaced = matches!(app.dialog_state, DialogState::ConfirmLargeFile { .. });

        let commands = render_dialog(&mut app, &ctx, Vec::new());
        app.handle_escape_shortcut(egui::Key::Escape);

        assert!(replaced);
        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(app.tabs.active_doc().modified);
        assert_eq!(close_window(&mut app), vec![ViewportCommand::CancelClose]);
    }

    #[test]
    fn the_exit_prompt_moves_on_when_its_tab_is_no_longer_at_risk() {
        let ctx = egui::Context::default();
        let stores = Stores::new();
        let file = stores.file("moves-on.txt");
        let mut app = stores.app();
        app.restore_open_files = false;
        app.tabs.active_doc_mut().insert_text(TYPED);
        app.tabs.open_file(&file).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        close_window(&mut app);
        app.restore_open_files = true;

        let moved = render_dialog(&mut app, &ctx, Vec::new());
        let moved_to_the_file_tab = matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 1,
                scope: CloseScope::Exit
            }
        );
        app.tabs.documents[1].save().unwrap();
        let finished = render_dialog(&mut app, &ctx, Vec::new());

        assert!(moved_to_the_file_tab);
        assert!(!moved.contains(&ViewportCommand::Close));
        assert!(finished.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn the_exit_prompt_follows_its_tab_when_an_earlier_tab_closes() {
        let ctx = egui::Context::default();
        let stores = Stores::new();
        let file = stores.file("follows.txt");
        let mut app = stores.app();
        app.tabs.open_file(&file).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        close_window(&mut app);
        app.request_close_tab(0);

        let commands = render_dialog(&mut app, &ctx, Vec::new());

        assert!(!commands.contains(&ViewportCommand::Close));
        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(
            app.tabs.documents[0].file_path.as_deref(),
            Some(file.as_path())
        );
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
    }

    #[test]
    fn edits_lost_on_exit_covers_each_case() {
        let mut clean_file = Document::new();
        clean_file.file_path = Some(PathBuf::from("clean.txt"));
        let mut edited_file = Document::new();
        edited_file.file_path = Some(PathBuf::from("edited.txt"));
        edited_file.insert_text("edit");
        let mut small_untitled = Document::new();
        small_untitled.insert_text(&"x".repeat(1024));
        let mut large_untitled = Document::new();
        large_untitled.insert_text(&"x".repeat(1025));

        assert!(!edits_lost_on_exit(&clean_file, false, 1));
        assert!(edits_lost_on_exit(&edited_file, true, 1));
        assert!(!edits_lost_on_exit(&small_untitled, true, 1));
        assert!(edits_lost_on_exit(&small_untitled, false, 1));
        assert!(edits_lost_on_exit(&large_untitled, true, 1));
        assert!(!edits_lost_on_exit(&large_untitled, true, 0));
        assert!(!edits_lost_on_exit(&Document::new(), false, 1));
    }

    #[test]
    fn an_exit_that_skipped_the_prompt_lists_the_lost_tabs() {
        let stores = Stores::new();
        let alpha = stores.file("exit-report-alpha.txt");
        let beta = stores.file("exit-report-beta.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &alpha);
        app.tabs.open_file(&beta).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        app.on_exit();

        let entries = problems_since(baseline, "exit-report-alpha.txt");
        assert_eq!(entries.len(), 1);
        assert!(entries[0].contains("'exit-report-beta.txt'"));
        assert!(entries[0].contains("Closing the window asks first"));
    }

    #[test]
    fn exit_loss_message_lists_five_titles_and_counts_the_rest() {
        let message = exit_loss_message(&["a", "b", "c", "d", "e", "f", "g"]);

        assert!(message.contains("in 'a', 'b', 'c', 'd', 'e', and 2 more;"));
        assert!(message.contains("quitting from the macOS app menu or the Dock"));
        assert!(!message.contains("'f'"));
    }

    #[test]
    fn a_click_in_the_frame_the_prompt_moves_is_dropped() {
        let stores = Stores::new();
        let file = stores.file("moved-click.txt");
        let mut app = stores.app();
        app.restore_open_files = false;
        app.tabs.active_doc_mut().insert_text(TYPED);
        app.tabs.open_file(&file).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        close_window(&mut app);
        let mut harness = prompt_harness(app);
        let discard = harness.get_by_label("Discard").rect().center();
        harness.state_mut().restore_open_files = true;
        queue_click_in_one_frame(&mut harness, discard);

        harness.step();

        let commands = &harness.output().viewport_output[&ViewportId::ROOT].commands;
        assert!(!commands.contains(&ViewportCommand::Close));
        let app = harness.state();
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 1,
                scope: CloseScope::Exit
            }
        ));
        assert_eq!(app.tabs.tab_count(), 2);
        assert!(app.tabs.documents[1].modified);
    }

    #[test]
    fn keys_pressed_in_the_frame_the_prompt_moves_leave_cancel_highlighted() {
        let ctx = egui::Context::default();
        let stores = Stores::new();
        let file = stores.file("moved-keys.txt");
        let mut app = stores.app();
        app.restore_open_files = false;
        app.tabs.active_doc_mut().insert_text(TYPED);
        app.tabs.open_file(&file).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        close_window(&mut app);
        render_dialog(&mut app, &ctx, Vec::new());
        app.restore_open_files = true;

        render_dialog(&mut app, &ctx, vec![key_press(egui::Key::ArrowLeft)]);

        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 1,
                scope: CloseScope::Exit
            }
        ));
        assert_eq!(app.confirm_focus, CANCEL);
    }

    #[test]
    fn a_click_carried_into_the_next_tabs_prompt_is_ignored() {
        let stores = Stores::new();
        let first = stores.file("carried-click-first.txt");
        let second = stores.file("carried-click-second.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &first);
        app.tabs.open_file(&second).unwrap();
        app.tabs.active_doc_mut().insert_text(TYPED);
        close_window(&mut app);
        let mut harness = prompt_harness(app);
        let discard = harness.get_by_label("Discard").rect().center();
        queue_click_in_one_frame(&mut harness, discard);
        harness.step();
        let first_discarded = harness.state().tabs.tab_count() == 1;
        queue_click_in_one_frame(&mut harness, discard);

        harness.step();

        assert!(first_discarded);
        let commands = &harness.output().viewport_output[&ViewportId::ROOT].commands;
        assert!(!commands.contains(&ViewportCommand::Close));
        let app = harness.state();
        assert_eq!(app.tabs.tab_count(), 1);
        let doc = &app.tabs.documents[0];
        assert_eq!(doc.file_path.as_deref(), Some(second.as_path()));
        assert!(doc.modified);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
    }

    #[test]
    fn the_exit_waits_for_a_save_in_flight_but_not_for_a_read() {
        let stores = Stores::new();
        let file = stores.file("waits.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);
        close_window(&mut app);
        app.io_activity.pending_reads = 1;
        save_and_close_while_a_save_is_in_flight(&mut app, &file);
        let waiting = matches!(app.dialog_state, DialogState::ExitWaitingForIo);

        let while_saving = run_io_frame(&mut app);
        app.io_worker
            .inject_response(IoResponse::FileSaved { path: file.clone() });
        let after_saving = run_io_frame(&mut app);

        assert!(waiting);
        assert!(while_saving.is_empty());
        assert_eq!(after_saving, vec![ViewportCommand::Close]);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(app.io_activity.pending_reads, 1);
    }

    #[test]
    fn a_second_close_while_waiting_closes_the_window() {
        let stores = Stores::new();
        let file = stores.file("second-close.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);
        close_window(&mut app);
        save_and_close_while_a_save_is_in_flight(&mut app, &file);

        let commands = close_window(&mut app);

        assert!(commands.is_empty());
        assert!(matches!(app.dialog_state, DialogState::ExitWaitingForIo));
    }

    #[test]
    fn escape_while_waiting_for_a_save_cancels_the_close() {
        let stores = Stores::new();
        let file = stores.file("escape-wait.txt");
        let mut app = stores.app();
        edit_file_tab(&mut app, &file);
        close_window(&mut app);
        save_and_close_while_a_save_is_in_flight(&mut app, &file);

        let consumed = app.handle_escape_shortcut(egui::Key::Escape);
        app.io_worker
            .inject_response(IoResponse::FileSaved { path: file.clone() });
        let commands = run_io_frame(&mut app);

        assert!(consumed);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(commands.is_empty());
    }

    #[test]
    fn guard_cancels_the_close_and_asks_when_there_is_no_session_store() {
        let mut app = app_with_unsaved_tab();

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
        assert_eq!(app.confirm_focus, 2);
    }

    #[test]
    fn guard_restores_and_focuses_a_minimized_window() {
        let mut app = app_with_unsaved_tab();

        let commands = run_guard(&mut app, &close_request(true));

        assert_eq!(
            commands,
            vec![
                ViewportCommand::CancelClose,
                ViewportCommand::Minimized(false),
                ViewportCommand::Focus,
            ]
        );
    }

    #[test]
    fn guard_ignores_a_frame_without_a_close_request() {
        let mut app = app_with_unsaved_tab();

        let commands = run_guard(&mut app, &egui::RawInput::default());

        assert!(commands.is_empty());
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn guard_lets_the_close_through_without_unsaved_tabs() {
        let mut app = test_app();

        let commands = run_guard(&mut app, &close_request(false));

        assert!(commands.is_empty());
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn guard_lets_the_close_through_with_a_healthy_session_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_unsaved_tab();
        app.session_store = Some(file_session_store(&dir));

        let commands = run_guard(&mut app, &close_request(false));

        assert!(commands.is_empty());
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn guard_lets_the_close_through_when_a_retried_snapshot_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_unsaved_tab();
        app.session_store = Some(file_session_store(&dir));
        app.consecutive_snapshot_failures = 1;

        let commands = run_guard(&mut app, &close_request(false));

        assert!(commands.is_empty());
        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(app.consecutive_snapshot_failures, 0);
    }

    #[test]
    fn guard_cancels_the_close_when_a_retried_snapshot_fails() {
        let storage = SharedMemoryStorage::new();
        let mut app = app_with_unsaved_tab();
        app.session_store =
            Some(SessionStore::from_database(storage.open_database().unwrap()).unwrap());
        app.consecutive_snapshot_failures = 1;
        storage.fail_reads(true);

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
        assert_eq!(app.consecutive_snapshot_failures, 2);
    }

    #[test]
    fn guard_keeps_its_own_open_dialog_and_focus_on_a_repeat_close() {
        let mut app = app_with_unsaved_tab();
        app.dialog_state = DialogState::ConfirmClose {
            idx: 0,
            scope: CloseScope::Exit,
        };
        app.confirm_focus = 0;

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::Exit
            }
        ));
        assert_eq!(app.confirm_focus, 0);
    }

    #[test]
    fn escape_dismisses_the_dialog_without_confirming_the_close() {
        let mut app = app_with_unsaved_tab();
        run_guard(&mut app, &close_request(false));

        let consumed = app.handle_escape_shortcut(egui::Key::Escape);

        assert!(consumed);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(
            run_guard(&mut app, &close_request(false)),
            vec![ViewportCommand::CancelClose]
        );
    }

    #[test]
    fn guard_keeps_an_open_dialog_and_close_all_in_progress() {
        let mut app = app_with_unsaved_tab();
        app.dialog_state = DialogState::ConfirmClose {
            idx: 0,
            scope: CloseScope::All,
        };

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmClose {
                idx: 0,
                scope: CloseScope::All
            }
        ));
    }

    #[test]
    fn discard_closes_the_window_and_the_next_close_goes_through() {
        let ctx = egui::Context::default();
        let mut app = app_with_unsaved_tab();
        run_guard(&mut app, &close_request(false));
        render_dialog(&mut app, &ctx, Vec::new());

        let commands = render_dialog(
            &mut app,
            &ctx,
            vec![key_press(egui::Key::ArrowLeft), key_press(egui::Key::Enter)],
        );

        assert!(commands.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(run_guard(&mut app, &close_request(false)).is_empty());
    }

    #[test]
    fn cancel_keeps_the_window_open_and_the_next_close_asks_again() {
        let ctx = egui::Context::default();
        let mut app = app_with_unsaved_tab();
        run_guard(&mut app, &close_request(false));
        render_dialog(&mut app, &ctx, Vec::new());

        let commands = render_dialog(&mut app, &ctx, vec![key_press(egui::Key::Enter)]);

        assert!(!commands.contains(&ViewportCommand::Close));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(
            run_guard(&mut app, &close_request(false)),
            vec![ViewportCommand::CancelClose]
        );
    }
}
