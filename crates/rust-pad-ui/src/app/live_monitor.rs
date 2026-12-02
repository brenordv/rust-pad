//! Monitors open files for external changes and reloads them.
//!
//! Encapsulates the live-monitoring timer that was previously in `App`.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use rust_pad_core::document::{file_is_gone, Document, ExternalChange};

use crate::io_worker::PendingSave;
use crate::problem_log::log_problem;
use crate::tabs::TabManager;

/// How long a document's path must read as missing, across polls, before the
/// document is asked about (keep or discard). A share that answers "not found"
/// for a moment, or a program that deletes a file and writes it again, stays
/// under it.
const MISSING_CONFIRM: Duration = Duration::from_secs(3);

/// Window after the app's own write during which an mtime increase is treated
/// as the OS settling that write rather than an external edit.
///
/// Windows only guarantees a file's last-write time once the writing handle
/// closes, so a poll landing shortly after our save can read a higher mtime
/// than the one recorded right after the write. See
/// <https://learn.microsoft.com/en-us/windows/win32/sysinfo/file-times>.
const SELF_WRITE_GRACE: Duration = Duration::from_secs(2);

/// Whether `doc`'s file changed on disk since the document last recorded the
/// file's modification time: `on_disk`, the file's time now, is later than
/// that baseline, and the app didn't write the file itself within
/// [`SELF_WRITE_GRACE`]. A file whose time couldn't be read (`None`), or a
/// document with no recorded time, counts as unchanged.
pub(crate) fn changed_on_disk(doc: &Document, on_disk: Option<SystemTime>) -> bool {
    let (Some(current), Some(known)) = (on_disk, doc.last_known_mtime) else {
        return false;
    };
    current > known
        && doc
            .last_self_write
            .is_none_or(|written_at| written_at.elapsed() >= SELF_WRITE_GRACE)
}

/// Settles a document whose Deleted question is pending and whose file is at
/// its path again, with modification time `on_disk`: the question becomes
/// Modified unless `on_disk` is exactly the time the document recorded (a
/// document with no recorded time counts as changed), and clears otherwise.
/// Records in Help > Problems that the file is back.
pub(crate) fn settle_file_back(doc: &mut Document, on_disk: SystemTime) {
    doc.external_change = if doc.last_known_mtime == Some(on_disk) {
        None
    } else {
        Some(ExternalChange::Modified)
    };
    let message = format!(
        "'{}' is back on disk, so rust-pad no longer asks whether to keep or discard it.",
        doc.title
    );
    tracing::info!(
        file = %doc.title,
        changed = doc.external_change.is_some(),
        "Open file back on disk"
    );
    log_problem(&message);
}

/// Owns the live file monitoring timer for the application.
pub struct LiveMonitorController {
    /// Last time we checked for file changes.
    last_check: Instant,
    /// Ids of the documents whose path read as missing at the last poll and
    /// that aren't asked about yet, each with the first poll that found it
    /// missing.
    missing_since: HashMap<u64, Instant>,
}

impl LiveMonitorController {
    /// Creates a new controller.
    pub fn new() -> Self {
        Self {
            last_check: Instant::now(),
            missing_since: HashMap::new(),
        }
    }

    /// A controller whose next tick polls at once.
    #[cfg(test)]
    pub(crate) fn due() -> Self {
        let mut ctrl = Self::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl
    }

    /// Whether a document's path is missing and waiting out
    /// [`MISSING_CONFIRM`], so a poll should run soon.
    pub fn wants_poll_soon(&self) -> bool {
        !self.missing_since.is_empty()
    }

    /// Checks all documents with file paths for external changes.
    ///
    /// Live-monitored documents are auto-reloaded (tail behavior) and wait
    /// for a missing file to come back. Other documents get a question in
    /// `external_change`: Modified when the file's time is newer than the
    /// recorded one, Deleted when nothing has been at the path for
    /// [`MISSING_CONFIRM`]. A path that can't be checked (any error other than
    /// "not found") asks nothing.
    ///
    /// A document with an in-flight save in `pending_saves`, or one whose own
    /// write completed within [`SELF_WRITE_GRACE`], is not treated as
    /// externally changed: the app's own save must never trigger the prompt.
    ///
    /// Only runs at most once per second. When `max_file_size_bytes` is `Some`,
    /// files exceeding the limit are skipped during reload. Returns whether a
    /// document's question changed.
    pub fn tick(
        &mut self,
        tabs: &mut TabManager,
        pending_saves: &[PendingSave],
        max_file_size_bytes: Option<u64>,
    ) -> bool {
        self.tick_with(tabs, pending_saves, max_file_size_bytes, |path| {
            std::fs::metadata(path).and_then(|m| m.modified())
        })
    }

    /// [`Self::tick`], with `modified_time` reading the modification time of
    /// the file at a path.
    fn tick_with(
        &mut self,
        tabs: &mut TabManager,
        pending_saves: &[PendingSave],
        max_file_size_bytes: Option<u64>,
        modified_time: impl Fn(&Path) -> std::io::Result<SystemTime>,
    ) -> bool {
        if self.last_check.elapsed() < Duration::from_secs(1) {
            return false;
        }
        let was_missing = std::mem::take(&mut self.missing_since);
        let now = Instant::now();
        let mut changed = false;
        for doc in &mut tabs.documents {
            let path = match &doc.file_path {
                Some(p) => p.clone(),
                None => continue,
            };

            // In-flight guard: while our own write to this path is still being
            // written by the I/O worker, its mtime is already bumped but the
            // baseline has not caught up. Skip the whole document; the deferred
            // `mark_saved` will set the correct baseline.
            if pending_saves.iter().any(|s| s.path == path) {
                continue;
            }

            let missing_since = was_missing.get(&doc.id).copied();
            changed |= match modified_time(&path) {
                Ok(on_disk) => {
                    if let Some(since) = missing_since {
                        tracing::debug!(
                            file = %doc.title,
                            missing_ms = now.duration_since(since).as_millis() as u64,
                            "Open file back before confirm"
                        );
                    }
                    poll_present(doc, &path, on_disk, max_file_size_bytes)
                }
                Err(e) if file_is_gone(&e) => self.poll_missing(doc, &e, missing_since, now),
                Err(e) => {
                    if missing_since.is_some() {
                        tracing::debug!(
                            file = %doc.title,
                            kind = ?e.kind(),
                            os_error = e.raw_os_error(),
                            "Open file can't be checked; confirm timer restarted"
                        );
                    }
                    false
                }
            };
        }
        self.last_check = Instant::now();
        changed
    }

    /// One poll of `doc`, whose path read as missing with `error`; `since` is
    /// the first poll that found it missing, if an earlier one did. Flags the
    /// document Deleted once the path has been missing for
    /// [`MISSING_CONFIRM`]. A live-monitored document is never asked and
    /// waits for its file. Returns whether the document's question changed.
    fn poll_missing(
        &mut self,
        doc: &mut Document,
        error: &std::io::Error,
        since: Option<Instant>,
        now: Instant,
    ) -> bool {
        if doc.live_monitoring {
            return clear_deleted_quietly(doc);
        }
        match doc.external_change {
            Some(ExternalChange::Modified | ExternalChange::Deleted) => false,
            None => {
                let first = since.unwrap_or_else(|| {
                    tracing::debug!(
                        file = %doc.title,
                        kind = ?error.kind(),
                        os_error = error.raw_os_error(),
                        "Open file not found; waiting to confirm"
                    );
                    now
                });
                let missing_for = now.duration_since(first);
                if missing_for < MISSING_CONFIRM {
                    self.missing_since.insert(doc.id, first);
                    return false;
                }
                doc.external_change = Some(ExternalChange::Deleted);
                tracing::warn!(
                    file = %doc.title,
                    kind = ?error.kind(),
                    os_error = error.raw_os_error(),
                    missing_ms = missing_for.as_millis() as u64,
                    "Open file not found on disk"
                );
                log_problem(&format!(
                    "rust-pad can't find '{}' on disk: it was deleted, moved or renamed, or its \
                     drive or network share can't be reached. rust-pad asks whether to keep or \
                     discard it when its tab is active, and Auto-save won't write it back on its \
                     own.",
                    doc.title
                ));
                true
            }
        }
    }
}

/// Clears a pending Deleted question on a live-monitored document, which is
/// never asked. Returns whether it cleared one.
fn clear_deleted_quietly(doc: &mut Document) -> bool {
    match doc.external_change {
        Some(ExternalChange::Deleted) => {
            doc.external_change = None;
            true
        }
        Some(ExternalChange::Modified) | None => false,
    }
}

/// One poll of `doc`, whose file at `path` has modification time `on_disk`.
/// Settles a pending Deleted question (the file is back), then reloads a
/// live-monitored document whose file changed, or asks Modified for another
/// one. Returns whether the document's question changed.
fn poll_present(
    doc: &mut Document,
    path: &Path,
    on_disk: SystemTime,
    max_file_size_bytes: Option<u64>,
) -> bool {
    let mut question_changed = false;
    match doc.external_change {
        Some(ExternalChange::Deleted) if doc.live_monitoring => {
            question_changed = clear_deleted_quietly(doc);
        }
        Some(ExternalChange::Deleted) => {
            settle_file_back(doc, on_disk);
            return true;
        }
        Some(ExternalChange::Modified) | None => {}
    }
    question_changed | poll_time(doc, path, on_disk, max_file_size_bytes)
}

/// Compares `on_disk`, the time of `doc`'s file at `path`, with the recorded
/// one: reloads a live-monitored document whose file changed, and asks
/// Modified for another one unless the change is the app's own recent write.
/// Returns whether the document's question changed.
fn poll_time(
    doc: &mut Document,
    path: &Path,
    current_mtime: SystemTime,
    max_file_size_bytes: Option<u64>,
) -> bool {
    let changed = match doc.last_known_mtime {
        Some(known) => current_mtime > known,
        None => {
            if doc.live_monitoring {
                true
            } else {
                // No baseline for non-monitored docs: record mtime and skip.
                doc.last_known_mtime = Some(current_mtime);
                false
            }
        }
    };
    if !changed {
        return false;
    }

    if doc.live_monitoring {
        if let Err(e) = doc.reload_from_disk(max_file_size_bytes) {
            crate::problem_log::warn_problem(&format!(
                "Live reload failed for '{}': {e:#}",
                doc.title
            ));
        } else {
            // Scroll to the end of the file (tail behavior)
            let last_line = doc.buffer.len_lines().saturating_sub(1);
            doc.scroll_y = last_line as f32;
            doc.cursor.position = rust_pad_core::cursor::Position::new(last_line, 0);
            doc.scroll_to_cursor = true;
        }
        return false;
    }
    if doc.external_change.is_some() {
        return false;
    }
    // Post-save grace guard: an mtime increase shortly after our own
    // write is the OS settling that write, not an external edit.
    // Advance the baseline and stay quiet.
    if let Some(written_at) = doc.last_self_write {
        if written_at.elapsed() < SELF_WRITE_GRACE {
            tracing::debug!(
                path = ?path,
                guard = "grace",
                elapsed_since_self_write_ms = written_at.elapsed().as_millis() as u64,
                "live monitor suppressed self-write mtime bump"
            );
            doc.last_known_mtime = Some(current_mtime);
            return false;
        }
    }

    // Genuine external change: flag for the user prompt.
    let mtime_delta_ms = doc
        .last_known_mtime
        .and_then(|known| current_mtime.duration_since(known).ok())
        .map(|d| d.as_millis() as u64);
    let elapsed_since_self_write_ms = doc.last_self_write.map(|t| t.elapsed().as_millis() as u64);
    tracing::debug!(
        path = ?path,
        mtime_delta_ms,
        elapsed_since_self_write_ms,
        "live monitor flagged external change"
    );
    doc.external_change = Some(ExternalChange::Modified);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AutoSaveController;
    use crate::test_support::{edited_file, logged_count};

    #[test]
    fn test_new_creates_controller() {
        let ctrl = LiveMonitorController::new();
        // Just verify it constructs without panic; last_check is private
        assert!(ctrl.last_check.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn test_tick_skips_non_monitored_docs() {
        let mut ctrl = LiveMonitorController::new();
        // Set last_check far in the past to bypass the 1-second throttle
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        let mut tabs = TabManager::new();
        assert!(!tabs.active_doc().live_monitoring);
        // Should be a no-op: no panic, no changes
        ctrl.tick(&mut tabs, &[], None);
    }

    #[test]
    fn test_tick_skips_doc_without_filepath() {
        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        let mut tabs = TabManager::new();
        tabs.active_doc_mut().live_monitoring = true;
        // No file_path: tick should skip
        ctrl.tick(&mut tabs, &[], None);
    }

    #[test]
    fn test_tick_throttled_within_one_second() {
        let mut ctrl = LiveMonitorController::new();
        // last_check is just now: tick should not run
        let mut tabs = TabManager::new();
        tabs.active_doc_mut().live_monitoring = true;
        ctrl.tick(&mut tabs, &[], None);
        // No crash, and because of throttling, nothing actually ran
    }

    #[test]
    fn test_tick_detects_file_change() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.log");
        std::fs::write(&file, "line1\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        tabs.active_doc_mut().live_monitoring = true;
        // Record the mtime so the controller has a baseline
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(mtime);

        // Wait a moment and modify the file
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file, "line1\nline2\n").unwrap();

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        // The document should have been reloaded with new content
        let content = tabs.active_doc().buffer.to_string();
        assert!(
            content.contains("line2"),
            "Expected reloaded content with 'line2', got: {content}"
        );
    }

    #[test]
    fn test_tick_flags_external_change_for_non_monitored_doc() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("readme.txt");
        std::fs::write(&file, "original\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        // Not live-monitored: should flag, not auto-reload.
        assert!(!tabs.active_doc().live_monitoring);
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(mtime);

        // Modify the file externally.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file, "modified externally\n").unwrap();

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        // Should be flagged for user prompt, NOT auto-reloaded.
        assert!(
            tabs.active_doc().external_change == Some(ExternalChange::Modified),
            "Expected a Modified question"
        );
        let content = tabs.active_doc().buffer.to_string();
        assert!(
            content.contains("original"),
            "Content should NOT have been reloaded: {content}"
        );
    }

    #[test]
    fn test_tick_does_not_reflag_already_pending_change() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("readme.txt");
        std::fs::write(&file, "original\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(mtime);
        // Pre-flag as pending: tick should not re-flag.
        tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);

        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file, "modified again\n").unwrap();

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        // Flag stays true but content unchanged (not reloaded).
        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Modified)
        );
        let content = tabs.active_doc().buffer.to_string();
        assert!(content.contains("original"));
    }

    #[test]
    fn test_tick_records_mtime_baseline_for_non_monitored_without_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("new.txt");
        std::fs::write(&file, "content\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        // Clear the baseline that open_file sets.
        tabs.active_doc_mut().last_known_mtime = None;
        assert!(!tabs.active_doc().live_monitoring);

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        // Should record the baseline, not flag as changed.
        assert_eq!(tabs.active_doc().external_change, None);
        assert!(tabs.active_doc().last_known_mtime.is_some());
    }

    #[test]
    fn test_tick_skips_doc_with_in_flight_save() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.txt");
        std::fs::write(&file, "original\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        let baseline = std::fs::metadata(&file).unwrap().modified().unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(baseline);

        // Our own save (still in flight on the I/O worker) bumps the mtime.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file, "our own save\n").unwrap();

        let pending = vec![PendingSave {
            path: file.clone(),
            content_version: 0,
        }];

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &pending, None);

        assert!(
            tabs.active_doc().external_change.is_none(),
            "an in-flight save must not be flagged as an external change"
        );
        assert_eq!(
            tabs.active_doc().last_known_mtime,
            Some(baseline),
            "the baseline must be left untouched for the pending mark_saved"
        );
    }

    #[test]
    fn test_tick_grace_window_suppresses_and_rebaselines_self_write() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("doc.txt");
        std::fs::write(&file, "content\n").unwrap();

        let mut tabs = TabManager::new();
        tabs.open_file(&file).unwrap();
        let current = std::fs::metadata(&file).unwrap().modified().unwrap();
        {
            let doc = tabs.active_doc_mut();
            // Force `changed == true`: baseline well behind the on-disk mtime,
            // mimicking the OS settling our write to a higher value than the
            // one mark_saved recorded.
            doc.last_known_mtime = Some(current - Duration::from_secs(10));
            // We wrote this file ourselves, just now (within the grace window).
            doc.last_self_write = Some(Instant::now());
        }

        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        assert!(
            tabs.active_doc().external_change.is_none(),
            "a self-write inside the grace window must not be flagged"
        );
        assert_eq!(
            tabs.active_doc().last_known_mtime,
            Some(current),
            "the baseline should advance to the current mtime"
        );
    }

    fn overdue_monitor() -> LiveMonitorController {
        let mut ctrl = LiveMonitorController::new();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl
    }

    #[test]
    fn a_file_auto_save_left_unwritten_is_flagged_by_the_live_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "changed.txt");
        std::fs::write(&path, "another program").unwrap();
        let on_disk = std::fs::metadata(&path).unwrap().modified().unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(on_disk - Duration::from_secs(10));
        AutoSaveController::new(true, 0).tick(&mut tabs, &[]);

        overdue_monitor().tick(&mut tabs, &[], None);

        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Modified)
        );
    }

    #[test]
    fn the_live_monitor_takes_an_earlier_auto_save_for_its_own_write() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = edited_file(dir.path(), "auto-saved.txt");
        AutoSaveController::new(true, 0).tick(&mut tabs, &[]);
        tabs.active_doc_mut().last_self_write = Some(Instant::now() - Duration::from_secs(10));

        overdue_monitor().tick(&mut tabs, &[], None);

        assert_eq!(tabs.active_doc().external_change, None);
    }

    // ── a file gone from disk ───────────────────────────────────────

    /// A monitor whose next tick is due and that has seen the active tab's
    /// path missing since well before [`MISSING_CONFIRM`].
    fn monitor_missing_since_long_ago(tabs: &TabManager) -> LiveMonitorController {
        let mut ctrl = overdue_monitor();
        ctrl.missing_since.insert(
            tabs.active_doc().id,
            Instant::now() - MISSING_CONFIRM - Duration::from_secs(2),
        );
        ctrl
    }

    /// A tab manager whose active tab shows `name` in `dir`, with the file
    /// deleted from disk.
    fn deleted_file(dir: &Path, name: &str) -> (TabManager, std::path::PathBuf) {
        let (tabs, path) = edited_file(dir, name);
        std::fs::remove_file(&path).unwrap();
        (tabs, path)
    }

    fn file_time(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn a_file_missing_at_one_poll_is_not_flagged_and_asks_for_a_poll_soon() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "missing-once.txt");
        let mut ctrl = overdue_monitor();

        let changed = ctrl.tick(&mut tabs, &[], None);

        assert!(!changed);
        assert_eq!(tabs.active_doc().external_change, None);
        assert!(ctrl.wants_poll_soon());
    }

    #[test]
    fn a_file_missing_for_the_confirm_period_is_flagged_deleted_once() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "missing-confirmed.txt");
        let mut ctrl = monitor_missing_since_long_ago(&tabs);
        let baseline = crate::problem_log::snapshot_record_count();

        let changed = ctrl.tick(&mut tabs, &[], None);
        ctrl.last_check = Instant::now() - Duration::from_secs(5);
        ctrl.tick(&mut tabs, &[], None);

        assert!(changed);
        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Deleted)
        );
        assert_eq!(
            logged_count(baseline, "can't find 'missing-confirmed.txt'"),
            1
        );
        assert!(!ctrl.wants_poll_soon());
    }

    #[test]
    fn a_file_back_before_the_confirm_period_is_not_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = deleted_file(dir.path(), "back-quickly.txt");
        let mut ctrl = overdue_monitor();
        ctrl.tick(&mut tabs, &[], None);
        std::fs::write(&path, "written again").unwrap();
        ctrl.last_check = Instant::now() - Duration::from_secs(5);

        ctrl.tick(&mut tabs, &[], None);

        assert_ne!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Deleted)
        );
        assert!(!ctrl.wants_poll_soon());
    }

    #[test]
    fn a_path_that_cant_be_read_is_not_flagged_and_restarts_the_timer() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "cant-tell.txt");
        let mut ctrl = monitor_missing_since_long_ago(&tabs);

        let changed = ctrl.tick_with(&mut tabs, &[], None, |_| {
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut))
        });

        assert!(!changed);
        assert_eq!(tabs.active_doc().external_change, None);
        assert!(!ctrl.wants_poll_soon());
    }

    #[test]
    fn a_deleted_file_back_with_the_recorded_time_clears_the_question() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "back-same-time.txt");
        let doc = tabs.active_doc_mut();
        doc.last_known_mtime = Some(file_time(&path));
        doc.external_change = Some(ExternalChange::Deleted);
        let baseline = crate::problem_log::snapshot_record_count();

        let changed = overdue_monitor().tick(&mut tabs, &[], None);

        assert!(changed);
        assert_eq!(tabs.active_doc().external_change, None);
        assert_eq!(
            logged_count(baseline, "'back-same-time.txt' is back on disk"),
            1
        );
    }

    /// Ticks a due monitor over a tab whose Deleted question is pending, whose
    /// file is back on disk, and whose recorded time is `recorded` given the
    /// file's time now. Returns the tab's question afterwards.
    fn question_after_the_file_is_back(
        name: &str,
        recorded: impl FnOnce(SystemTime) -> Option<SystemTime>,
    ) -> Option<ExternalChange> {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), name);
        let doc = tabs.active_doc_mut();
        doc.last_known_mtime = recorded(file_time(&path));
        doc.external_change = Some(ExternalChange::Deleted);

        overdue_monitor().tick(&mut tabs, &[], None);

        tabs.active_doc().external_change
    }

    #[test]
    fn a_deleted_file_back_with_a_newer_time_asks_whether_it_changed() {
        let question = question_after_the_file_is_back("back-newer.txt", |on_disk| {
            Some(on_disk - Duration::from_secs(10))
        });

        assert_eq!(question, Some(ExternalChange::Modified));
    }

    #[test]
    fn a_deleted_file_back_with_an_older_time_asks_whether_it_changed() {
        let question = question_after_the_file_is_back("back-older.txt", |on_disk| {
            Some(on_disk + Duration::from_secs(10))
        });

        assert_eq!(question, Some(ExternalChange::Modified));
    }

    #[test]
    fn a_deleted_file_back_with_no_recorded_time_asks_whether_it_changed() {
        let question = question_after_the_file_is_back("back-no-time.txt", |_| None);

        assert_eq!(question, Some(ExternalChange::Modified));
    }

    #[test]
    fn a_live_monitored_tab_is_never_asked_about_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "live-missing.log");
        tabs.active_doc_mut().live_monitoring = true;
        let mut ctrl = monitor_missing_since_long_ago(&tabs);

        let changed = ctrl.tick(&mut tabs, &[], None);

        assert!(!changed);
        assert_eq!(tabs.active_doc().external_change, None);
    }

    #[test]
    fn turning_live_monitoring_on_clears_a_deleted_question_without_a_back_record() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "live-turned-on.log");
        let doc = tabs.active_doc_mut();
        doc.external_change = Some(ExternalChange::Deleted);
        doc.live_monitoring = true;
        let baseline = crate::problem_log::snapshot_record_count();

        let changed = overdue_monitor().tick(&mut tabs, &[], None);

        assert!(changed);
        assert_eq!(tabs.active_doc().external_change, None);
        assert_eq!(logged_count(baseline, "live-turned-on.log"), 0);
    }

    #[test]
    fn a_live_monitored_tab_whose_file_is_back_clears_its_question_and_reloads() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = edited_file(dir.path(), "live-back.log");
        std::fs::write(&path, "new line\n").unwrap();
        let doc = tabs.active_doc_mut();
        doc.live_monitoring = true;
        doc.external_change = Some(ExternalChange::Deleted);
        doc.last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));
        let baseline = crate::problem_log::snapshot_record_count();

        let changed = overdue_monitor().tick(&mut tabs, &[], None);

        assert!(changed);
        assert_eq!(tabs.active_doc().external_change, None);
        assert_eq!(tabs.active_doc().buffer.to_string(), "new line\n");
        assert_eq!(logged_count(baseline, "live-back.log"), 0);
    }

    #[test]
    fn a_pending_modified_question_is_not_replaced_when_the_file_goes_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = deleted_file(dir.path(), "modified-then-gone.txt");
        tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);
        let mut ctrl = monitor_missing_since_long_ago(&tabs);

        ctrl.tick(&mut tabs, &[], None);

        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Modified)
        );
    }

    #[test]
    fn a_path_under_a_regular_file_counts_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, _path) = edited_file(dir.path(), "plain-file.txt");
        tabs.active_doc_mut().file_path = Some(dir.path().join("plain-file.txt").join("child.txt"));
        let mut ctrl = monitor_missing_since_long_ago(&tabs);

        ctrl.tick(&mut tabs, &[], None);

        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Deleted)
        );
    }

    #[test]
    fn a_tab_with_a_save_in_flight_is_not_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = deleted_file(dir.path(), "saving-now.txt");
        let mut ctrl = monitor_missing_since_long_ago(&tabs);
        let pending = [PendingSave {
            path,
            content_version: 0,
        }];

        ctrl.tick(&mut tabs, &pending, None);

        assert_eq!(tabs.active_doc().external_change, None);
        assert!(!ctrl.wants_poll_soon());
    }

    #[test]
    fn a_second_disappearance_after_the_file_came_back_records_again() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let (mut tabs, path) = deleted_file(dir.path(), "gone-twice.txt");
        let baseline = crate::problem_log::snapshot_record_count();
        monitor_missing_since_long_ago(&tabs).tick(&mut tabs, &[], None);
        std::fs::write(&path, "back").unwrap();
        tabs.active_doc_mut().last_known_mtime = Some(file_time(&path));
        overdue_monitor().tick(&mut tabs, &[], None);
        std::fs::remove_file(&path).unwrap();

        monitor_missing_since_long_ago(&tabs).tick(&mut tabs, &[], None);

        assert_eq!(
            tabs.active_doc().external_change,
            Some(ExternalChange::Deleted)
        );
        assert_eq!(logged_count(baseline, "can't find 'gone-twice.txt'"), 2);
    }
}
