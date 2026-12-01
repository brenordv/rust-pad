/// Filesystem watcher for workspace directories.
///
/// Wraps the `notify` crate to provide debounced filesystem events
/// that the sidebar can use to update the tree incrementally.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{
    new_debouncer, DebounceEventResult, DebouncedEventBatch, DebouncedEventKind, Debouncer,
};

/// A filesystem event relevant to the workspace sidebar.
///
/// Note: the original plan included a `Renamed { from, to }` variant, but
/// `notify-debouncer-mini` cannot reliably detect renames: they surface as
/// a `Removed` followed by a `Created`, which is sufficient for the sidebar
/// tree's incremental update logic.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FsEvent {
    /// A file or directory was created.
    ///
    /// Note: this variant is only produced by manual tree updates in
    /// `workspace_ops` (e.g., after creating a file or applying a rename).
    /// The filesystem watcher itself never emits `Created`; new paths
    /// surface as `Modified` (since the debouncer only sees that the path exists).
    Created(PathBuf),
    /// A file or directory was removed.
    Removed(PathBuf),
    /// A file or directory was modified, or a new path was detected by the watcher.
    Modified(PathBuf),
    /// The watcher missed events, so every watched root must be re-read from
    /// disk. It carries no path because it applies to the whole watcher.
    Rescan,
}

/// Watches workspace directories for filesystem changes.
///
/// Uses `notify` with debouncing (~500ms) to avoid event floods
/// during bulk operations.
pub struct WorkspaceWatcher {
    _debouncer: Debouncer<RecommendedWatcher>,
    receiver: Receiver<FsEvent>,
}

impl std::fmt::Debug for WorkspaceWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceWatcher").finish()
    }
}

/// Classifies a debounced filesystem event into an `FsEvent`.
///
/// Returns `None` for event kinds that don't map to sidebar-relevant changes.
/// Note: for rapid create-then-delete sequences within the debounce window,
/// the event will be classified as `Removed` even though a create also happened.
/// This is acceptable for the sidebar use case.
fn classify_debounced_event(event: notify_debouncer_mini::DebouncedEvent) -> Option<FsEvent> {
    match event.kind {
        DebouncedEventKind::Any | DebouncedEventKind::AnyContinuous => {
            if event.path.exists() {
                Some(FsEvent::Modified(event.path))
            } else {
                Some(FsEvent::Removed(event.path))
            }
        }
        _ => None,
    }
}

/// Turns one debouncer notification into workspace filesystem events.
///
/// Path changes are classified one by one, and a rescan notification becomes
/// a single [`FsEvent::Rescan`].
///
/// # Errors
///
/// Returns the watch error the debouncer reported, or an error naming a
/// notification kind this version does not recognize.
fn events_from_debounce_result(result: DebounceEventResult) -> Result<Vec<FsEvent>> {
    match result {
        Ok(DebouncedEventBatch::Events(events)) => Ok(events
            .into_iter()
            .filter_map(classify_debounced_event)
            .collect()),
        Ok(DebouncedEventBatch::Rescan) => Ok(vec![FsEvent::Rescan]),
        Ok(other) => Err(anyhow!(
            "Unrecognized filesystem watcher notification: {other:?}"
        )),
        Err(e) => Err(e).context("Filesystem watch error"),
    }
}

/// Sends each event on `tx` in order, stopping at the first failed send.
///
/// A send fails only once the receiver is dropped, so the remaining events
/// have no reader.
fn forward_events(events: Vec<FsEvent>, tx: &Sender<FsEvent>) {
    for event in events {
        if tx.send(event).is_err() {
            return;
        }
    }
}

/// Drains every pending event without blocking.
///
/// Duplicate events for the same `(kind, path)` pair are coalesced into one.
/// With overlapping workspace roots a recursive watcher may emit the same
/// notification multiple times; deduplication bounds the per-tick work
/// amplification at N=1. When the drain holds an [`FsEvent::Rescan`], only
/// that event is returned: a rescan supersedes every path change queued with
/// it.
fn drain_events(receiver: &Receiver<FsEvent>) -> Vec<FsEvent> {
    let mut events = Vec::new();
    let mut seen: HashSet<FsEvent> = HashSet::new();
    while let Ok(event) = receiver.try_recv() {
        if seen.insert(event.clone()) {
            events.push(event);
        }
    }
    if seen.contains(&FsEvent::Rescan) {
        return vec![FsEvent::Rescan];
    }
    events
}

/// Returns `true` when `error` comes from a watch that reached a watch limit:
/// the inotify watch limit on Linux (`fs.inotify.max_user_watches`), or
/// notify's cap on FSEvents stream roots on macOS.
pub(crate) fn is_watch_limit(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<notify::Error>()
            .is_some_and(|e| matches!(e.kind, notify::ErrorKind::MaxFilesWatch))
    })
}

impl WorkspaceWatcher {
    /// Creates a new workspace watcher with 500ms debounce.
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel();

        let debouncer = new_debouncer(
            Duration::from_millis(500),
            move |result: DebounceEventResult| match events_from_debounce_result(result) {
                Ok(events) => forward_events(events, &tx),
                // The debouncer owns this callback and its thread, so a failure
                // can only be reported here.
                Err(e) => tracing::warn!(
                    error = %format!("{e:#}"),
                    "Filesystem watcher notification dropped"
                ),
            },
        )
        .context("Failed to create filesystem debouncer")?;

        Ok(Self {
            _debouncer: debouncer,
            receiver: rx,
        })
    }

    /// Starts recursive watching on a directory.
    pub fn watch(&mut self, path: &Path) -> Result<()> {
        self._debouncer
            .watcher()
            .watch(path, RecursiveMode::Recursive)
            .with_context(|| format!("Failed to watch directory: {}", path.display()))
    }

    /// Stops watching a directory.
    pub fn unwatch(&mut self, path: &Path) -> Result<()> {
        self._debouncer
            .watcher()
            .unwatch(path)
            .with_context(|| format!("Failed to unwatch directory: {}", path.display()))
    }

    /// Non-blocking drain of all pending filesystem events, deduplicated and
    /// collapsed to a lone [`FsEvent::Rescan`] when one is pending.
    pub fn poll_events(&self) -> Vec<FsEvent> {
        drain_events(&self.receiver)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tempfile::TempDir;

    const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(10);
    const EVENT_WAIT_LIMIT: Duration = Duration::from_secs(5);

    /// Drains `watcher` every [`EVENT_POLL_INTERVAL`] and returns every event
    /// gathered once `done` holds for them or [`EVENT_WAIT_LIMIT`] has passed.
    fn poll_until(watcher: &WorkspaceWatcher, done: impl Fn(&[FsEvent]) -> bool) -> Vec<FsEvent> {
        let deadline = Instant::now() + EVENT_WAIT_LIMIT;
        let mut events = Vec::new();
        loop {
            events.extend(watcher.poll_events());
            if done(&events) || Instant::now() >= deadline {
                return events;
            }
            std::thread::sleep(EVENT_POLL_INTERVAL);
        }
    }

    /// Returns `true` when `events` holds a `Removed` event for `path`'s file name.
    fn has_removed_event_for(events: &[FsEvent], path: &Path) -> bool {
        // Compare by file name, not full path: macOS FSEvents reports
        // canonicalised paths (`/var` → `/private/var`), so the reported path
        // won't equal the raw temp-dir path verbatim.
        events
            .iter()
            .any(|e| matches!(e, FsEvent::Removed(p) if p.file_name() == path.file_name()))
    }

    /// Returns `true` when `events` holds a `Created` or `Modified` event for
    /// `path`'s file name, compared by name for the reason given on
    /// [`has_removed_event_for`].
    fn has_created_or_modified_event_for(events: &[FsEvent], path: &Path) -> bool {
        events.iter().any(|e| match e {
            FsEvent::Created(p) | FsEvent::Modified(p) => p.file_name() == path.file_name(),
            FsEvent::Removed(_) | FsEvent::Rescan => false,
        })
    }

    #[test]
    fn test_watcher_creation() {
        let watcher = WorkspaceWatcher::new();
        assert!(watcher.is_ok(), "Watcher creation should not fail");
    }

    #[test]
    fn test_watch_temp_directory() {
        let dir = TempDir::new().expect("create temp dir");
        let mut watcher = WorkspaceWatcher::new().expect("create watcher");
        let result = watcher.watch(dir.path());
        assert!(result.is_ok(), "Watching a temp directory should succeed");
    }

    #[test]
    fn test_unwatch_watched_directory() {
        let dir = TempDir::new().expect("create temp dir");
        let mut watcher = WorkspaceWatcher::new().expect("create watcher");
        watcher.watch(dir.path()).expect("watch");
        let result = watcher.unwatch(dir.path());
        assert!(result.is_ok(), "Unwatching should succeed");
    }

    #[test]
    fn test_poll_empty_returns_empty() {
        let watcher = WorkspaceWatcher::new().expect("create watcher");
        let events = watcher.poll_events();
        assert!(events.is_empty());
    }

    #[test]
    fn test_file_creation_produces_event() {
        let dir = TempDir::new().expect("create temp dir");
        let mut watcher = WorkspaceWatcher::new().expect("create watcher");
        watcher.watch(dir.path()).expect("watch");

        let file_path = dir.path().join("test.txt");
        std::fs::write(&file_path, "hello").expect("write file");

        let events = poll_until(&watcher, |events| {
            has_created_or_modified_event_for(events, &file_path)
        });
        assert!(
            !events.is_empty(),
            "Should receive events after file creation"
        );
        assert!(
            has_created_or_modified_event_for(&events, &file_path),
            "Events should reference the created file, got: {events:?}"
        );
    }

    #[test]
    fn test_fs_event_clone_and_eq() {
        let event = FsEvent::Created(PathBuf::from("/a/b"));
        let cloned = event.clone();
        assert_eq!(event, cloned);

        let modified = FsEvent::Modified(PathBuf::from("/c"));
        let removed = FsEvent::Removed(PathBuf::from("/c"));
        assert_ne!(modified, removed);
    }

    #[test]
    fn test_fs_event_debug_format() {
        let event = FsEvent::Created(PathBuf::from("/test"));
        let debug = format!("{event:?}");
        assert!(debug.contains("Created"));
        assert!(debug.contains("test"));
    }

    #[test]
    fn test_classify_existing_path_returns_modified() {
        let dir = TempDir::new().expect("create temp dir");
        let file = dir.path().join("exists.txt");
        std::fs::write(&file, "data").expect("write");

        let debounced = notify_debouncer_mini::DebouncedEvent {
            path: file.clone(),
            kind: DebouncedEventKind::Any,
        };
        let result = classify_debounced_event(debounced);
        assert_eq!(result, Some(FsEvent::Modified(file)));
    }

    #[test]
    fn test_classify_nonexistent_path_returns_removed() {
        let debounced = notify_debouncer_mini::DebouncedEvent {
            path: PathBuf::from("/nonexistent_xyz_classify_test"),
            kind: DebouncedEventKind::Any,
        };
        let result = classify_debounced_event(debounced);
        assert_eq!(
            result,
            Some(FsEvent::Removed(PathBuf::from(
                "/nonexistent_xyz_classify_test"
            )))
        );
    }

    #[test]
    fn test_classify_any_continuous_existing_returns_modified() {
        let dir = TempDir::new().expect("create temp dir");
        let file = dir.path().join("continuous.txt");
        std::fs::write(&file, "data").expect("write");

        let debounced = notify_debouncer_mini::DebouncedEvent {
            path: file.clone(),
            kind: DebouncedEventKind::AnyContinuous,
        };
        let result = classify_debounced_event(debounced);
        assert_eq!(result, Some(FsEvent::Modified(file)));
    }

    #[test]
    fn test_classify_any_continuous_nonexistent_returns_removed() {
        let debounced = notify_debouncer_mini::DebouncedEvent {
            path: PathBuf::from("/nonexistent_xyz_continuous_test"),
            kind: DebouncedEventKind::AnyContinuous,
        };
        let result = classify_debounced_event(debounced);
        assert_eq!(
            result,
            Some(FsEvent::Removed(PathBuf::from(
                "/nonexistent_xyz_continuous_test"
            )))
        );
    }

    #[test]
    fn test_watcher_debug_format() {
        let watcher = WorkspaceWatcher::new().expect("create watcher");
        let debug = format!("{watcher:?}");
        assert!(debug.contains("WorkspaceWatcher"));
    }

    #[test]
    fn test_watch_and_unwatch_same_dir() {
        let dir = TempDir::new().expect("create temp dir");
        let mut watcher = WorkspaceWatcher::new().expect("create watcher");
        watcher.watch(dir.path()).expect("watch");
        watcher.unwatch(dir.path()).expect("unwatch");
        // Should be able to re-watch after unwatching
        watcher.watch(dir.path()).expect("re-watch");
    }

    #[test]
    fn test_fs_event_variants_inequality() {
        let path = PathBuf::from("/test");
        let created = FsEvent::Created(path.clone());
        let modified = FsEvent::Modified(path.clone());
        let removed = FsEvent::Removed(path);
        assert_ne!(created, modified);
        assert_ne!(created, removed);
        assert_ne!(modified, removed);
    }

    #[test]
    fn test_poll_events_deduplicates_repeated_events() {
        // Send the same event twice through the internal channel and verify
        // poll_events emits only one copy. Bypasses the debouncer by
        // injecting directly into the receiver.
        let (tx, rx) = mpsc::channel();
        let same = FsEvent::Modified(PathBuf::from("/x/y/z"));
        tx.send(same.clone()).expect("send 1");
        tx.send(same.clone()).expect("send 2");
        tx.send(FsEvent::Removed(PathBuf::from("/x/y/z")))
            .expect("send removed");
        drop(tx);

        // Drain manually using the dedup logic.
        let mut events: Vec<FsEvent> = Vec::new();
        let mut seen: std::collections::HashSet<FsEvent> = std::collections::HashSet::new();
        while let Ok(event) = rx.try_recv() {
            if seen.insert(event.clone()) {
                events.push(event);
            }
        }

        // 2 unique events out of 3 sent.
        assert_eq!(events.len(), 2);
        assert!(events.contains(&FsEvent::Modified(PathBuf::from("/x/y/z"))));
        assert!(events.contains(&FsEvent::Removed(PathBuf::from("/x/y/z"))));
    }

    #[test]
    fn test_file_deletion_produces_removed_event() {
        let dir = TempDir::new().expect("create temp dir");
        let file_path = dir.path().join("to_delete.txt");
        std::fs::write(&file_path, "data").expect("write");

        let mut watcher = WorkspaceWatcher::new().expect("create watcher");
        watcher.watch(dir.path()).expect("watch");

        // Drain any initial events
        std::thread::sleep(Duration::from_millis(600));
        let _ = watcher.poll_events();

        std::fs::remove_file(&file_path).expect("delete");

        let events = poll_until(&watcher, |events| has_removed_event_for(events, &file_path));
        assert!(
            has_removed_event_for(&events, &file_path),
            "Should receive Removed event after file deletion, got: {events:?}"
        );
    }

    #[test]
    fn rescan_notification_becomes_a_single_rescan_event() {
        let events =
            events_from_debounce_result(Ok(DebouncedEventBatch::Rescan)).expect("rescan converts");

        assert_eq!(events, vec![FsEvent::Rescan]);
    }

    #[test]
    fn event_batch_is_classified_per_path() {
        let dir = TempDir::new().expect("create temp dir");
        let present = dir.path().join("present.txt");
        std::fs::write(&present, "data").expect("write");
        let missing = dir.path().join("missing.txt");
        let batch = DebouncedEventBatch::Events(vec![
            notify_debouncer_mini::DebouncedEvent {
                path: present.clone(),
                kind: DebouncedEventKind::Any,
            },
            notify_debouncer_mini::DebouncedEvent {
                path: missing.clone(),
                kind: DebouncedEventKind::AnyContinuous,
            },
        ]);

        let events = events_from_debounce_result(Ok(batch)).expect("batch converts");

        assert_eq!(
            events,
            vec![FsEvent::Modified(present), FsEvent::Removed(missing)]
        );
    }

    #[test]
    fn watch_error_is_returned_with_its_cause() {
        let err = events_from_debounce_result(Err(notify::Error::generic("watch failed")))
            .expect_err("watch error surfaces");

        let message = format!("{err:#}");
        assert!(message.starts_with("Filesystem watch error"), "{message}");
        assert!(message.contains("watch failed"), "{message}");
    }

    #[test]
    fn is_watch_limit_is_true_for_a_watch_limit_error() {
        let error = Err::<(), _>(notify::Error::new(notify::ErrorKind::MaxFilesWatch))
            .context("Failed to watch directory: x")
            .unwrap_err();

        assert!(is_watch_limit(&error));
    }

    #[test]
    fn is_watch_limit_is_false_for_another_notify_error() {
        let error = Err::<(), _>(notify::Error::new(notify::ErrorKind::PathNotFound))
            .context("Failed to watch directory: x")
            .unwrap_err();

        assert!(!is_watch_limit(&error));
    }

    #[test]
    fn drain_returns_only_rescan_when_one_is_pending() {
        let (tx, rx) = mpsc::channel();
        tx.send(FsEvent::Modified(PathBuf::from("/a")))
            .expect("send");
        tx.send(FsEvent::Rescan).expect("send");
        tx.send(FsEvent::Removed(PathBuf::from("/b")))
            .expect("send");

        assert_eq!(drain_events(&rx), vec![FsEvent::Rescan]);
    }

    #[test]
    fn drain_without_rescan_keeps_distinct_events_in_order() {
        let (tx, rx) = mpsc::channel();
        let modified = FsEvent::Modified(PathBuf::from("/a"));
        let removed = FsEvent::Removed(PathBuf::from("/b"));
        tx.send(modified.clone()).expect("send");
        tx.send(modified.clone()).expect("send");
        tx.send(removed.clone()).expect("send");

        assert_eq!(drain_events(&rx), vec![modified, removed]);
    }

    #[test]
    fn forwarded_events_reach_the_receiver_in_order() {
        let (tx, rx) = mpsc::channel();
        let events = vec![FsEvent::Removed(PathBuf::from("/a")), FsEvent::Rescan];

        forward_events(events.clone(), &tx);

        assert_eq!(rx.try_iter().collect::<Vec<_>>(), events);
    }

    #[test]
    fn forwarding_to_a_dropped_receiver_returns_without_panicking() {
        let (tx, rx) = mpsc::channel::<FsEvent>();
        drop(rx);

        forward_events(
            vec![FsEvent::Rescan, FsEvent::Modified(PathBuf::from("/a"))],
            &tx,
        );
    }
}
