//! The periodic flush of undo history, the session snapshot, per-file view
//! state and settings.

use std::time::{Duration, Instant};

use eframe::egui;

use super::{App, FLUSH_INTERVAL_SECS};

impl App {
    /// Flushes the undo history, the session snapshot, the per-file view
    /// state and the settings once a flush interval has passed since the last
    /// flush. Then, flush due or not, asks for a pass of the root viewport
    /// within one interval, so the flush also runs while the window is
    /// minimized and shows no UI.
    ///
    /// The session snapshot carries unsaved-buffer content (when it changed),
    /// so a hard abort before the next clean exit loses at most one interval
    /// of edits, instead of everything since the last clean exit.
    pub(crate) fn flush_tick(&mut self, ctx: &egui::Context) {
        let interval = Duration::from_secs(FLUSH_INTERVAL_SECS);
        if self.last_flush.elapsed() >= interval {
            let flush_start = Instant::now();
            self.tabs.flush_all_history();
            self.maybe_autosave_session();
            self.maybe_persist_view_states();
            self.maybe_save_settings();
            self.last_flush = Instant::now();
            let flush_ms = flush_start.elapsed().as_secs_f64() * 1000.0;
            tracing::debug!(flush_ms, "Flush tick ran");
        }
        // A full interval, never the time left until the flush is due: egui
        // takes the predicted frame time off every delay, so a remainder
        // shorter than a frame would ask for a pass at once, pass after pass.
        // The root viewport is named because a pass without UI has no
        // current viewport.
        ctx.request_repaint_after_for(interval, egui::ViewportId::ROOT);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use eframe::egui::{RawInput, RequestRepaintInfo, ViewportId, ViewportInfo};

    use super::*;
    use crate::app::settings_persist::tests::{launched_in, read_saved};
    use crate::test_support::run_headless;

    const PREDICTED_FRAME_SECS: f32 = 1.0;

    fn minimized_window() -> RawInput {
        let mut raw = RawInput::default();
        raw.viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                minimized: Some(true),
                occluded: Some(false),
                ..Default::default()
            },
        );
        raw
    }

    /// Runs `eframe::App::logic` on `app` in one pass of a minimized window,
    /// the pass eframe runs when the window shows no UI.
    pub(crate) fn run_minimized_logic(app: &mut App, ctx: &egui::Context) {
        let _logic_output = ctx.run_logic(&minimized_window(), |ctx| {
            eframe::App::logic(app, ctx, &mut eframe::Frame::_new_kittest());
        });
    }

    /// A context whose last UI pass predicted frames of
    /// `PREDICTED_FRAME_SECS`, with any repaint that pass left pending already
    /// served, so the next repaint request reaches its repaint callback.
    fn settled_context() -> egui::Context {
        let ctx = egui::Context::default();
        let slow_frames = RawInput {
            predicted_dt: PREDICTED_FRAME_SECS,
            ..Default::default()
        };
        run_headless(&ctx, slow_frames, |_ui| {});
        let _logic_output = ctx.run_logic(&RawInput::default(), |_ctx| {});
        ctx
    }

    /// Runs `eframe::App::logic` on `app` in one minimized pass on a settled
    /// context, and returns the repaint requests that pass made.
    pub(crate) fn repaint_requests_from_minimized_logic(app: &mut App) -> Vec<RequestRepaintInfo> {
        let ctx = settled_context();
        let requests: Arc<Mutex<Vec<RequestRepaintInfo>>> = Arc::default();
        let sink = Arc::clone(&requests);
        ctx.set_request_repaint_callback(move |info| sink.lock().unwrap().push(info));
        run_minimized_logic(app, &ctx);
        let captured = requests.lock().unwrap();
        captured.clone()
    }

    /// Exactly one request, for the root viewport, with a delay above zero
    /// and no longer than the flush interval.
    fn is_one_root_request_within_the_interval(requests: &[RequestRepaintInfo]) -> bool {
        matches!(
            requests,
            [request] if request.viewport_id == ViewportId::ROOT
                && request.delay > Duration::ZERO
                && request.delay <= Duration::from_secs(FLUSH_INTERVAL_SECS)
        )
    }

    fn flush_overdue() -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(FLUSH_INTERVAL_SECS + 1))
            .unwrap()
    }

    fn flush_due_in(remaining: Duration) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(FLUSH_INTERVAL_SECS) - remaining)
            .unwrap()
    }

    #[test]
    fn logic_saves_changed_settings_while_the_window_is_minimized() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = launched_in(dir.path());
        app.word_wrap = !app.word_wrap;
        app.last_flush = flush_overdue();

        run_minimized_logic(&mut app, &egui::Context::default());

        assert_eq!(read_saved(&app.config_path).word_wrap, app.word_wrap);
    }

    #[test]
    fn logic_writes_nothing_before_the_flush_interval_has_passed() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = launched_in(dir.path());
        app.word_wrap = !app.word_wrap;
        app.last_flush = Instant::now();

        run_minimized_logic(&mut app, &egui::Context::default());

        assert!(!app.config_path.exists());
    }

    #[test]
    fn logic_asks_for_a_root_pass_within_the_flush_interval_when_no_flush_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = launched_in(dir.path());
        app.last_flush = Instant::now();

        let requests = repaint_requests_from_minimized_logic(&mut app);

        assert!(
            is_one_root_request_within_the_interval(&requests),
            "{requests:?}"
        );
    }

    #[test]
    fn logic_asks_for_a_full_interval_when_the_flush_is_due_within_a_frame() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = launched_in(dir.path());
        app.last_flush = flush_due_in(Duration::from_secs_f32(PREDICTED_FRAME_SECS / 2.0));

        let requests = repaint_requests_from_minimized_logic(&mut app);

        assert!(
            is_one_root_request_within_the_interval(&requests),
            "{requests:?}"
        );
    }
}
