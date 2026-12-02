//! Manages periodic auto-saving of file-backed documents.
//!
//! Encapsulates the auto-save timer and settings that were previously in `App`.

use std::collections::HashSet;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use rust_pad_core::document::{Document, ExistingSave};

use super::live_monitor::changed_on_disk;
use super::App;
use crate::io_worker::PendingSave;
use crate::problem_log::{info_problem, warn_problem};
use crate::tabs::TabManager;

/// Owns auto-save state for the application.
pub struct AutoSaveController {
    /// Whether auto-save is enabled.
    pub enabled: bool,
    /// Interval in seconds between auto-saves (minimum 5).
    pub interval_secs: u64,
    /// Last time auto-save ran.
    last_save: Instant,
    /// Ids of the documents whose save failed in the last pass that ran.
    failing: HashSet<u64>,
}

impl AutoSaveController {
    /// Creates a new controller from config values.
    pub fn new(enabled: bool, interval_secs: u64) -> Self {
        Self {
            enabled,
            interval_secs,
            last_save: Instant::now(),
            failing: HashSet::new(),
        }
    }

    /// Checks if it's time to auto-save and saves the modified file-backed
    /// documents it may write, into the files already at their paths: it
    /// never creates a file.
    ///
    /// A document is left unwritten while a question about its file is
    /// pending (changed or gone), while a save of its path is in
    /// `pending_saves`, when its file on disk is newer than the time the
    /// document last recorded for it, other than from the app's own recent
    /// write, or when nothing is at its path. A document whose save fails is
    /// retried at every pass: the first failure of such a streak is recorded
    /// in Help > Problems and the rest only in the log, and the first save
    /// that works again ends the streak and says so there. Turning auto-save
    /// off ends every streak.
    ///
    /// Returns `true` if auto-save ran.
    pub fn tick(&mut self, tabs: &mut TabManager, pending_saves: &[PendingSave]) -> bool {
        self.tick_with(tabs, pending_saves, Document::save_existing)
    }

    /// [`Self::tick`], with `save` writing one document into its file.
    fn tick_with(
        &mut self,
        tabs: &mut TabManager,
        pending_saves: &[PendingSave],
        mut save: impl FnMut(&mut Document) -> anyhow::Result<ExistingSave>,
    ) -> bool {
        if !self.enabled {
            // Nothing is retried while auto-save is off, so no streak goes on.
            self.failing.clear();
            return false;
        }
        if self.last_save.elapsed() < Duration::from_secs(self.interval_secs) {
            return false;
        }
        let was_failing = std::mem::take(&mut self.failing);
        let started = Instant::now();
        let mut tried = 0_usize;
        let mut missing = 0_usize;
        for doc in &mut tabs.documents {
            let Some(path) = doc.file_path.clone() else {
                continue;
            };
            if !doc.modified {
                continue;
            }
            let on_disk = modified_time(&path);
            if must_wait(doc, &path, on_disk, pending_saves) {
                continue;
            }
            tried += 1;
            match save(doc) {
                Ok(ExistingSave::Missing) => {
                    missing += 1;
                    tracing::debug!(file = %doc.title, reason = "missing", "Auto-save skipped");
                }
                Ok(ExistingSave::Saved) if was_failing.contains(&doc.id) => {
                    info_problem(&format!("Auto-save of '{}' works again.", doc.title));
                }
                Ok(ExistingSave::Saved) => {}
                Err(e) => {
                    take_time_left_by_failed_save(doc, &path, on_disk);
                    if was_failing.contains(&doc.id) {
                        tracing::warn!(
                            file = %doc.title,
                            error = %format!("{e:#}"),
                            "Auto-save failed (still failing)"
                        );
                    } else {
                        warn_problem(&format!(
                            "Auto-save failed for '{}': {e:#}. rust-pad keeps trying while the tab \
                             has unsaved changes and says here when it works again.",
                            doc.title
                        ));
                    }
                    self.failing.insert(doc.id);
                }
            }
        }
        if tried > 0 {
            let failed = self.failing.len();
            let save_ms = started.elapsed().as_secs_f64() * 1000.0;
            tracing::debug!(
                saved = tried - failed - missing,
                failed,
                missing,
                save_ms,
                "Auto-save ran"
            );
        }
        self.last_save = Instant::now();
        true
    }

    /// Returns the auto-save interval for repaint scheduling.
    pub fn repaint_interval(&self) -> Option<Duration> {
        if self.enabled {
            Some(Duration::from_secs(self.interval_secs))
        } else {
            None
        }
    }
}

/// The modification time of the file at `path`, or `None` when it can't be
/// read.
fn modified_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Whether auto-save leaves `doc`, whose file is at `path`, unwritten this
/// pass: a question about its file (changed or gone) is not answered yet, a
/// save of `path` is in `pending_saves`, or the file's time now, `on_disk`,
/// shows a change made since the document last recorded the file's time.
fn must_wait(
    doc: &Document,
    path: &Path,
    on_disk: Option<SystemTime>,
    pending_saves: &[PendingSave],
) -> bool {
    if doc.external_change.is_some() {
        tracing::trace!(file = %doc.title, reason = "flagged", "Auto-save skipped");
        return true;
    }
    if pending_saves.iter().any(|s| s.path.as_path() == path) {
        tracing::trace!(file = %doc.title, reason = "save_in_flight", "Auto-save skipped");
        return true;
    }
    if changed_on_disk(doc, on_disk) {
        let mtime_delta_ms = on_disk
            .zip(doc.last_known_mtime)
            .and_then(|(now, known)| now.duration_since(known).ok())
            .map(|delta| delta.as_millis() as u64);
        let elapsed_since_self_write_ms =
            doc.last_self_write.map(|t| t.elapsed().as_millis() as u64);
        tracing::debug!(
            file = %doc.title,
            reason = "changed_on_disk",
            mtime_delta_ms,
            elapsed_since_self_write_ms,
            "Auto-save skipped"
        );
        return true;
    }
    false
}

/// After the app's own failed save of `doc` to `path`, records the file's
/// time as the document's baseline when the save moved it from `on_disk`. A
/// write that fails after it started replacing the file leaves a newer time,
/// which would otherwise read as another program's change at the next pass.
fn take_time_left_by_failed_save(doc: &mut Document, path: &Path, on_disk: Option<SystemTime>) {
    // An unreadable time, or one the failed save didn't move, leaves the
    // baseline as it was.
    if let Some(after) = modified_time(path).filter(|after| Some(*after) != on_disk) {
        doc.last_known_mtime = Some(after);
    }
}

impl App {
    /// Auto-saves the modified file-backed documents once the auto-save
    /// interval has passed. Then, while auto-save is on, asks for a pass of
    /// the root viewport within one interval, so auto-save also runs while
    /// the window is minimized and shows no UI.
    pub(crate) fn auto_save_tick(&mut self, ctx: &egui::Context) {
        self.auto_save
            .tick(&mut self.tabs, &self.io_activity.pending_saves);
        // A full interval, never the time left until the next save: egui takes
        // the predicted frame time off every delay, so a remainder shorter
        // than a frame would ask for a pass at once, pass after pass. The root
        // viewport is named because a pass without UI has no current viewport.
        if let Some(interval) = self.auto_save.repaint_interval() {
            ctx.request_repaint_after_for(interval, egui::ViewportId::ROOT);
        }
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::ViewportId;

    use super::*;
    use rust_pad_core::document::ExternalChange;

    use crate::app::flush_tick::tests::{
        repaint_requests_from_minimized_logic, run_minimized_logic,
    };
    use crate::app::settings_persist::tests::launched_in;
    use crate::test_support::{edited_file, logged_count};

    /// A controller with auto-save on whose every tick is due.
    fn due_controller() -> AutoSaveController {
        AutoSaveController::new(true, 0)
    }

    /// A tab manager whose active tab is modified and saves to a path in
    /// `dir` that holds a folder, so every save of it fails.
    fn unsavable_doc(dir: &Path, title: &str) -> TabManager {
        let mut tabs = TabManager::new();
        let doc = tabs.active_doc_mut();
        doc.title = title.to_string();
        let path = dir.join(title);
        std::fs::create_dir(&path).unwrap();
        doc.file_path = Some(path);
        doc.insert_text("unsaved");
        tabs
    }

    fn content(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn file_time(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    // ── new() ───────────────────────────────────────────────────────

    #[test]
    fn test_new_stores_fields() {
        let ctrl = AutoSaveController::new(true, 60);
        assert!(ctrl.enabled);
        assert_eq!(ctrl.interval_secs, 60);
    }

    #[test]
    fn test_new_disabled() {
        let ctrl = AutoSaveController::new(false, 30);
        assert!(!ctrl.enabled);
    }

    // ── repaint_interval() ──────────────────────────────────────────

    #[test]
    fn test_repaint_interval_when_enabled() {
        let ctrl = AutoSaveController::new(true, 45);
        assert_eq!(ctrl.repaint_interval(), Some(Duration::from_secs(45)));
    }

    #[test]
    fn test_repaint_interval_when_disabled() {
        let ctrl = AutoSaveController::new(false, 45);
        assert_eq!(ctrl.repaint_interval(), None);
    }

    // ── tick() ──────────────────────────────────────────────────────

    #[test]
    fn test_tick_returns_false_when_disabled() {
        let mut ctrl = AutoSaveController::new(false, 0);
        let mut tabs = TabManager::new();
        assert!(!ctrl.tick(&mut tabs, &[]));
    }

    #[test]
    fn test_tick_returns_false_before_interval_elapsed() {
        let mut ctrl = AutoSaveController::new(true, 3600);
        let mut tabs = TabManager::new();
        // Interval is 1 hour: tick should return false immediately
        assert!(!ctrl.tick(&mut tabs, &[]));
    }

    #[test]
    fn test_tick_returns_true_when_interval_elapsed() {
        let mut ctrl = AutoSaveController::new(true, 0);
        let mut tabs = TabManager::new();
        // interval_secs=0 means the interval has already elapsed
        assert!(ctrl.tick(&mut tabs, &[]));
    }

    #[test]
    fn test_tick_saves_modified_file_backed_doc() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "original").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        let doc = tabs.active_doc_mut();
        doc.insert_text(" modified");
        assert!(doc.modified);

        let mut ctrl = AutoSaveController::new(true, 0);
        let saved = ctrl.tick(&mut tabs, &[]);
        assert!(saved);
        // Document should no longer be marked as modified after save
        assert!(!tabs.active_doc().modified);
    }

    #[test]
    fn test_tick_skips_unmodified_doc() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "content").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        assert!(!tabs.active_doc().modified);

        let mut ctrl = AutoSaveController::new(true, 0);
        let saved = ctrl.tick(&mut tabs, &[]);
        // tick returns true (it ran), but nothing was actually saved
        assert!(saved);
        assert!(!tabs.active_doc().modified);
    }

    #[test]
    fn test_tick_skips_unsaved_doc_without_filepath() {
        let mut tabs = TabManager::new();
        tabs.active_doc_mut().insert_text("unsaved content");
        tabs.active_doc_mut().modified = true;

        let mut ctrl = AutoSaveController::new(true, 0);
        ctrl.tick(&mut tabs, &[]);
        // Doc has no file_path, so it should still be modified
        assert!(tabs.active_doc().modified);
    }

    #[test]
    fn test_tick_resets_timer() {
        let mut ctrl = AutoSaveController::new(true, 0);
        let mut tabs = TabManager::new();
        // First tick succeeds (interval=0 means always elapsed)
        assert!(ctrl.tick(&mut tabs, &[]));
        // Second tick with interval_secs=3600 should fail (timer just reset)
        ctrl.interval_secs = 3600;
        assert!(!ctrl.tick(&mut tabs, &[]));
    }

    // ── what auto-save may write ────────────────────────────────────

    #[test]
    fn tick_leaves_a_file_changed_on_disk_unwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "changed.txt");
        std::fs::write(&path, "another program").unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));

        due_controller().tick(&mut tabs, &[]);

        assert_eq!(content(&path), "another program");
    }

    #[test]
    fn tick_leaves_a_flagged_document_unwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "flagged.txt");
        tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);

        due_controller().tick(&mut tabs, &[]);

        assert_eq!(content(&path), "on disk");
    }

    #[test]
    fn tick_leaves_a_document_whose_save_is_in_flight_unwritten() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "in-flight.txt");
        let pending = [PendingSave {
            path: path.clone(),
            content_version: 0,
        }];

        due_controller().tick(&mut tabs, &pending);

        assert_eq!(content(&path), "on disk");
    }

    #[test]
    fn tick_saves_when_the_later_time_is_its_own_recent_write() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "own-write.txt");
        let doc = tabs.active_doc_mut();
        doc.last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));
        doc.last_self_write = Some(Instant::now());

        due_controller().tick(&mut tabs, &[]);

        assert_eq!(content(&path), "edited on disk");
    }

    #[test]
    fn tick_saves_a_document_with_no_recorded_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "no-time.txt");
        tabs.active_doc_mut().last_known_mtime = None;

        due_controller().tick(&mut tabs, &[]);

        assert_eq!(content(&path), "edited on disk");
    }

    #[test]
    fn an_auto_save_that_fails_after_changing_the_file_retries_at_the_next_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "partial.txt");
        let moved = tabs.active_doc().last_known_mtime.unwrap() + Duration::from_secs(10);
        let mut ctrl = due_controller();
        ctrl.tick_with(&mut tabs, &[], |_| {
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(moved).unwrap();
            Err(anyhow::anyhow!("disk full"))
        });
        assert_eq!(file_time(&path), moved);

        ctrl.tick(&mut tabs, &[]);

        assert_eq!(content(&path), "edited on disk");
    }

    #[test]
    fn a_failed_save_that_left_the_file_alone_keeps_the_recorded_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "untouched.txt");
        let recorded = file_time(&path) - Duration::from_secs(10);
        let doc = tabs.active_doc_mut();
        doc.last_known_mtime = Some(recorded);
        doc.last_self_write = Some(Instant::now());

        due_controller().tick_with(&mut tabs, &[], |_| Err(anyhow::anyhow!("access denied")));

        assert_eq!(tabs.active_doc().last_known_mtime, Some(recorded));
    }

    // ── a file gone from disk ───────────────────────────────────────

    #[test]
    fn auto_save_never_recreates_a_deleted_file() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "auto-save-deleted.txt");
        std::fs::remove_file(&path).unwrap();
        let baseline = crate::problem_log::snapshot_record_count();

        due_controller().tick(&mut tabs, &[]);

        assert!(!path.exists());
        assert!(tabs.active_doc().modified);
        assert_eq!(logged_count(baseline, "auto-save-deleted.txt"), 0);
    }

    #[test]
    fn auto_save_skips_a_file_whose_folder_is_gone_without_a_record() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("gone");
        std::fs::create_dir(&folder).unwrap();
        let (mut tabs, path) = edited_file(&folder, "auto-save-folder-gone.txt");
        std::fs::remove_dir_all(&folder).unwrap();
        let baseline = crate::problem_log::snapshot_record_count();

        due_controller().tick(&mut tabs, &[]);

        assert!(!folder.exists());
        assert!(!path.exists());
        assert!(tabs.active_doc().modified);
        assert_eq!(logged_count(baseline, "auto-save-folder-gone.txt"), 0);
    }

    #[test]
    fn a_file_that_vanishes_at_the_write_is_skipped_not_failed() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = unsavable_doc(dir.path(), "auto-save-vanished.txt");
        let mut ctrl = due_controller();
        let baseline = crate::problem_log::snapshot_record_count();
        ctrl.tick(&mut tabs, &[]);
        ctrl.tick_with(&mut tabs, &[], |_| Ok(ExistingSave::Missing));

        ctrl.tick(&mut tabs, &[]);

        assert!(tabs.active_doc().modified);
        assert_eq!(
            logged_count(baseline, "Auto-save failed for 'auto-save-vanished.txt'"),
            2
        );
    }

    // ── failing streaks ─────────────────────────────────────────────

    #[test]
    fn a_failing_auto_save_is_reported_once_while_it_keeps_failing() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = unsavable_doc(dir.path(), "auto-save-streak.txt");
        let mut ctrl = due_controller();
        let baseline = crate::problem_log::snapshot_record_count();

        ctrl.tick(&mut tabs, &[]);
        ctrl.tick(&mut tabs, &[]);

        assert_eq!(
            logged_count(baseline, "Auto-save failed for 'auto-save-streak.txt'"),
            1
        );
    }

    #[test]
    fn an_auto_save_that_works_again_reports_recovery() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = unsavable_doc(dir.path(), "auto-save-recovery.txt");
        let mut ctrl = due_controller();
        let baseline = crate::problem_log::snapshot_record_count();
        ctrl.tick(&mut tabs, &[]);
        let path = dir.path().join("auto-save-recovery.txt");
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "").unwrap();

        ctrl.tick(&mut tabs, &[]);

        assert_eq!(
            logged_count(
                baseline,
                "Auto-save of 'auto-save-recovery.txt' works again."
            ),
            1
        );
    }

    #[test]
    fn a_failing_document_skipped_for_a_pass_reports_its_next_failure_again() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = unsavable_doc(dir.path(), "auto-save-skipped.txt");
        let mut ctrl = due_controller();
        let baseline = crate::problem_log::snapshot_record_count();
        ctrl.tick(&mut tabs, &[]);
        tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);
        ctrl.tick(&mut tabs, &[]);
        tabs.active_doc_mut().external_change = None;

        ctrl.tick(&mut tabs, &[]);

        assert_eq!(
            logged_count(baseline, "Auto-save failed for 'auto-save-skipped.txt'"),
            2
        );
    }

    #[test]
    fn turning_auto_save_off_ends_a_failing_streak() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut tabs = unsavable_doc(dir.path(), "auto-save-off.txt");
        let mut ctrl = due_controller();
        let baseline = crate::problem_log::snapshot_record_count();
        ctrl.tick(&mut tabs, &[]);
        ctrl.enabled = false;
        ctrl.tick(&mut tabs, &[]);
        ctrl.enabled = true;

        ctrl.tick(&mut tabs, &[]);

        assert_eq!(
            logged_count(baseline, "Auto-save failed for 'auto-save-off.txt'"),
            2
        );
    }

    // ── App::logic ──────────────────────────────────────────────────

    #[test]
    fn logic_auto_saves_a_modified_file_while_the_window_is_minimized() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = launched_in(dir.path());
        let path = dir.path().join("minimized.txt");
        std::fs::write(&path, "on disk").unwrap();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text("edited ");
        app.auto_save = due_controller();

        run_minimized_logic(&mut app, &egui::Context::default());

        assert_eq!(content(&path), "edited on disk");
    }

    const AUTO_SAVE_INTERVAL: Duration = Duration::from_secs(5);

    /// Whether `requests` holds one for the root viewport with a delay above
    /// zero and no longer than [`AUTO_SAVE_INTERVAL`].
    fn has_root_request_within_the_interval(requests: &[egui::RequestRepaintInfo]) -> bool {
        requests.iter().any(|request| {
            request.viewport_id == ViewportId::ROOT
                && request.delay > Duration::ZERO
                && request.delay <= AUTO_SAVE_INTERVAL
        })
    }

    /// An app with auto-save on every [`AUTO_SAVE_INTERVAL`], its last save at
    /// `last_save`, and the flush not due.
    fn auto_saving_app(dir: &Path, last_save: Instant) -> App {
        let mut app = launched_in(dir);
        app.auto_save = AutoSaveController::new(true, AUTO_SAVE_INTERVAL.as_secs());
        app.auto_save.last_save = last_save;
        app.last_flush = Instant::now();
        app
    }

    #[test]
    fn logic_asks_for_a_root_pass_within_the_auto_save_interval() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = auto_saving_app(dir.path(), Instant::now());

        let requests = repaint_requests_from_minimized_logic(&mut app);

        assert!(
            has_root_request_within_the_interval(&requests),
            "{requests:?}"
        );
    }

    #[test]
    fn logic_asks_for_a_full_interval_when_the_auto_save_is_due_within_a_frame() {
        let dir = tempfile::tempdir().unwrap();
        let last_save = Instant::now()
            .checked_sub(AUTO_SAVE_INTERVAL - Duration::from_millis(500))
            .unwrap();
        let mut app = auto_saving_app(dir.path(), last_save);

        let requests = repaint_requests_from_minimized_logic(&mut app);

        assert!(
            has_root_request_within_the_interval(&requests),
            "{requests:?}"
        );
    }
}
