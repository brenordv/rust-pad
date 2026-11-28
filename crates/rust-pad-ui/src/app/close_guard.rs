//! Close guard for a window that can't keep its unsaved tabs.
//!
//! Unsaved tabs normally survive a window close through the session snapshot
//! taken in `on_exit`. A window with no session store, or whose snapshots keep
//! failing, would drop them, so its close is cancelled and the user is asked
//! first. A close can arrive while the window is minimized or occluded; the
//! window is then restored so the question is seen.

use eframe::egui;

use super::{confirm_dialog, App, DialogState};

/// Choices in the close-anyway dialog, in display order. Keyboard focus
/// defaults to the last one (Cancel), the non-destructive choice.
const CONFIRM_CLOSE_UNPERSISTED_CHOICES: [&str; 2] = ["Close Anyway", "Cancel"];

impl App {
    /// Cancels a requested window close when unsaved tabs would be dropped,
    /// and opens the close-anyway dialog unless another dialog is open.
    ///
    /// An open dialog keeps its state (a Close All in progress included), so
    /// the user finishes it and the next close attempt asks. A hidden window
    /// is restored and focused so the user sees why it didn't close.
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
        if !close_requested || self.close_confirmed {
            return false;
        }
        let unsaved = self.unsaved_tab_count();
        if unsaved == 0 || self.can_keep_unsaved_tabs() {
            return false;
        }

        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        if hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if matches!(self.dialog_state, DialogState::None) {
            tracing::info!(
                unsaved_tabs = unsaved,
                "Window close held: this window can't keep its unsaved tabs"
            );
            self.dialog_state = DialogState::ConfirmCloseUnpersisted;
            self.confirm_focus = CONFIRM_CLOSE_UNPERSISTED_CHOICES.len() - 1;
        }
        true
    }

    /// Number of open tabs with unsaved changes.
    fn unsaved_tab_count(&self) -> usize {
        self.tabs.documents.iter().filter(|d| d.modified).count()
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

    /// Shows the dialog asking whether to close a window whose unsaved tabs
    /// can't be kept. "Close Anyway" closes the window without asking again.
    ///
    /// The dialog closes by itself once nothing is at risk: every tab was
    /// saved, or the session snapshots work again.
    pub(crate) fn show_confirm_close_unpersisted(&mut self, ctx: &egui::Context) {
        if !matches!(self.dialog_state, DialogState::ConfirmCloseUnpersisted) {
            return;
        }
        let unsaved = self.unsaved_tab_count();
        if unsaved == 0 || self.session_snapshots_healthy() {
            self.dialog_state = DialogState::None;
            return;
        }

        let tabs = if unsaved == 1 { "tab" } else { "tabs" };
        let chrome = self.theme_ctrl.chrome.clone();
        let mut open = true;
        let mut chosen = None;
        egui::Window::new("Close Window")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(format!(
                    "rust-pad can't keep this window's {unsaved} unsaved {tabs} for next time. \
                     Close anyway?"
                ));
                ui.add_space(4.0);
                chosen = confirm_dialog::render_choice_row(
                    ui,
                    &CONFIRM_CLOSE_UNPERSISTED_CHOICES,
                    &mut self.confirm_focus,
                    &chrome,
                );
            });

        match chosen {
            Some(0) => {
                self.dialog_state = DialogState::None;
                self.close_confirmed = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(1) => self.dialog_state = DialogState::None,
            _ => {}
        }
        if !open {
            self.dialog_state = DialogState::None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::test_app;
    use crate::test_support::run_headless_output;
    use egui::{ViewportCommand, ViewportId};
    use rust_pad_config::session::SessionStore;
    use rust_pad_config::test_storage::SharedMemoryStorage;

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

    fn key_press(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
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
            app.show_confirm_close_unpersisted(ui.ctx());
        });
        output.viewport_output[&ViewportId::ROOT].commands.clone()
    }

    #[test]
    fn guard_cancels_the_close_and_asks_when_there_is_no_session_store() {
        let mut app = app_with_unsaved_tab();

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmCloseUnpersisted
        ));
        assert_eq!(app.confirm_focus, 1);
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
            DialogState::ConfirmCloseUnpersisted
        ));
        assert_eq!(app.consecutive_snapshot_failures, 2);
    }

    #[test]
    fn guard_keeps_its_own_open_dialog_and_focus_on_a_repeat_close() {
        let mut app = app_with_unsaved_tab();
        app.dialog_state = DialogState::ConfirmCloseUnpersisted;
        app.confirm_focus = 0;

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(
            app.dialog_state,
            DialogState::ConfirmCloseUnpersisted
        ));
        assert_eq!(app.confirm_focus, 0);
    }

    #[test]
    fn dialog_closes_itself_once_every_tab_is_saved() {
        let ctx = egui::Context::default();
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmCloseUnpersisted;

        let commands = render_dialog(&mut app, &ctx, Vec::new());

        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(!commands.contains(&ViewportCommand::Close));
    }

    #[test]
    fn dialog_closes_itself_once_session_snapshots_work_again() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_with_unsaved_tab();
        app.session_store = Some(file_session_store(&dir));
        app.dialog_state = DialogState::ConfirmCloseUnpersisted;

        let commands = render_dialog(&mut app, &ctx, Vec::new());

        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(!commands.contains(&ViewportCommand::Close));
    }

    #[test]
    fn escape_dismisses_the_dialog_without_confirming_the_close() {
        let mut app = app_with_unsaved_tab();
        run_guard(&mut app, &close_request(false));

        let consumed = app.handle_escape_shortcut(egui::Key::Escape);

        assert!(consumed);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(!app.close_confirmed);
    }

    #[test]
    fn guard_keeps_an_open_dialog_and_close_all_in_progress() {
        let mut app = app_with_unsaved_tab();
        app.dialog_state = DialogState::ConfirmClose(0);
        app.closing_all = true;

        let commands = run_guard(&mut app, &close_request(false));

        assert_eq!(commands, vec![ViewportCommand::CancelClose]);
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(0)));
        assert!(app.closing_all);
    }

    #[test]
    fn close_anyway_closes_the_window_and_the_next_close_goes_through() {
        let ctx = egui::Context::default();
        let mut app = app_with_unsaved_tab();
        run_guard(&mut app, &close_request(false));
        render_dialog(&mut app, &ctx, Vec::new());

        let commands = render_dialog(
            &mut app,
            &ctx,
            vec![key_press(egui::Key::Home), key_press(egui::Key::Enter)],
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
