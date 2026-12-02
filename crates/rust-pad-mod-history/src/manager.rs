/// Core undo/redo manager with tiered storage.
///
/// Recent edits are kept in memory (hot cache). When the hot cache exceeds
/// capacity, older groups are spilled to disk. On undo past the hot cache,
/// groups are loaded from disk transparently.
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::config::HistoryConfig;
use crate::operation::{EditGroup, EditOperation};
use crate::persistence::{Lease, PersistenceLayer};

/// Leases `doc_id` on `layer`, or returns `None` (and logs) when another live
/// manager already holds it, in which case the caller keeps its history in
/// memory only.
fn lease_or_log(layer: &Arc<PersistenceLayer>, doc_id: &str) -> Option<Lease> {
    let lease = layer.try_lease(doc_id);
    if lease.is_none() {
        tracing::info!(
            doc_id,
            reason = "key_in_use",
            "Keeping undo history in memory only"
        );
    }
    lease
}

/// Manages undo/redo history for a single document.
///
/// Each document gets its own `UndoManager` with an independent history stack.
/// The manager can optionally persist history to disk via a shared
/// `PersistenceLayer`.
pub struct UndoManager {
    /// In-memory undo stack, ordered by seq ascending (oldest first).
    hot_undo: Vec<EditGroup>,
    /// In-memory redo stack, ordered with most-recently-undone on top.
    redo_stack: Vec<EditGroup>,
    /// Next sequence number to assign to new groups.
    next_seq: u64,
    /// Document identifier used as the persistence key.
    doc_id: String,
    /// Whether recording is active (set to false during undo/redo replay).
    recording: bool,
    /// Timestamp of the last recorded edit, used for grouping.
    last_edit_time: Option<Instant>,
    /// Configuration parameters.
    config: HistoryConfig,
    /// Leased disk persistence (None = in-memory only).
    persistence: Option<Lease>,
    /// Whether in-memory state has changed since the last flush.
    dirty: bool,
    /// Number of groups on disk that are NOT in the hot cache.
    cold_count: usize,
    /// One past the seq of the newest group that lives only on disk; 0 when
    /// there is no cold tier. Stored groups below it are the cold tier.
    cold_end_seq: u64,
    /// Whether the last spill attempt failed, so a run of failures warns once.
    spill_failing: bool,
}

impl std::fmt::Debug for UndoManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UndoManager")
            .field("doc_id", &self.doc_id)
            .field("hot_undo_len", &self.hot_undo.len())
            .field("redo_len", &self.redo_stack.len())
            .field("next_seq", &self.next_seq)
            .field("recording", &self.recording)
            .field("dirty", &self.dirty)
            .field("cold_count", &self.cold_count)
            .field("cold_end_seq", &self.cold_end_seq)
            .finish()
    }
}

impl UndoManager {
    /// Creates a new empty UndoManager.
    ///
    /// Pass `persistence: None` for in-memory-only mode (useful in tests
    /// or for documents that don't need disk persistence). When another
    /// live manager on the same layer already holds `doc_id`, this one is
    /// in-memory only too.
    pub fn new(
        doc_id: String,
        config: HistoryConfig,
        persistence: Option<Arc<PersistenceLayer>>,
    ) -> Self {
        let lease = persistence.and_then(|layer| lease_or_log(&layer, &doc_id));
        Self::fresh(doc_id, config, lease)
    }

    /// An empty manager over `persistence` (None = in-memory only).
    fn fresh(doc_id: String, config: HistoryConfig, persistence: Option<Lease>) -> Self {
        Self {
            hot_undo: Vec::new(),
            redo_stack: Vec::new(),
            next_seq: 0,
            doc_id,
            recording: true,
            last_edit_time: None,
            config,
            persistence,
            dirty: false,
            cold_count: 0,
            cold_end_seq: 0,
            spill_failing: false,
        }
    }

    /// Creates an in-memory-only UndoManager with default config.
    ///
    /// Convenience constructor for tests and simple usage.
    pub fn in_memory() -> Self {
        Self::new(String::from("test"), HistoryConfig::default(), None)
    }

    /// Loads stored history for the document whose text fingerprints to
    /// `content_fingerprint`, or creates a fresh manager.
    ///
    /// Stored groups load only when the document's last flush recorded this
    /// same fingerprint and the stored sequence counter it was written with.
    /// Otherwise the stored history describes other text and is ignored
    /// (logged as `content_mismatch`), or can't be verified (`unverified`: no
    /// fingerprint record, as left by a build that predates fingerprints, a
    /// crash between a spill and the next flush, or an older build's writes).
    /// An ignored history is replaced by this manager's first write. When
    /// another live manager on the same layer holds `doc_id`, the manager is
    /// in-memory only and reads nothing.
    ///
    /// # Errors
    ///
    /// Returns an error if the persistence layer fails to read.
    pub fn load_or_new(
        doc_id: String,
        config: HistoryConfig,
        persistence: Option<Arc<PersistenceLayer>>,
        content_fingerprint: u64,
    ) -> Result<Self> {
        let Some(lease) = persistence.and_then(|layer| lease_or_log(&layer, &doc_id)) else {
            return Ok(Self::fresh(doc_id, config, None));
        };
        let layer = lease.layer();
        let stored_seq = layer
            .load_meta(&doc_id)
            .context("Failed to load document metadata")?;
        let stored_fingerprint = layer
            .load_fingerprint(&doc_id)
            .context("Failed to load content fingerprint")?;

        let verified_seq = match (stored_seq, stored_fingerprint) {
            (Some(seq), Some(record)) if record == (seq, content_fingerprint) => Some(seq),
            (None, None) => None,
            (Some(seq), Some((recorded_seq, _))) if recorded_seq == seq => {
                tracing::info!(
                    doc_id = %doc_id,
                    reason = "content_mismatch",
                    "Ignoring stored undo history"
                );
                None
            }
            _ => {
                tracing::info!(
                    doc_id = %doc_id,
                    reason = "unverified",
                    "Ignoring stored undo history"
                );
                None
            }
        };
        let Some(next_seq) = verified_seq else {
            return Ok(Self::fresh(doc_id, config, Some(lease)));
        };

        let all_groups = layer
            .read_groups(&doc_id)
            .context("Failed to load history from disk")?;
        let total = all_groups.len();
        let skip = total.saturating_sub(config.hot_capacity);
        let hot_undo: Vec<EditGroup> = all_groups.into_iter().skip(skip).collect();
        let cold_count = total - hot_undo.len();
        let cold_end_seq = if cold_count > 0 {
            hot_undo.first().map_or(next_seq, |g| g.seq)
        } else {
            0
        };

        Ok(Self {
            hot_undo,
            next_seq,
            cold_count,
            cold_end_seq,
            ..Self::fresh(doc_id, config, Some(lease))
        })
    }

    /// Returns the document ID.
    pub fn doc_id(&self) -> &str {
        &self.doc_id
    }

    /// Records an edit operation.
    ///
    /// Groups with the previous operation if within the grouping timeout.
    /// Clears the redo stack when a new edit is recorded.
    pub fn record(&mut self, op: EditOperation) {
        if !self.recording {
            return;
        }

        let now = Instant::now();
        let timeout = Duration::from_millis(self.config.group_timeout_ms);

        if let Some(last_group) = self.hot_undo.last_mut() {
            if let Some(last_time) = self.last_edit_time {
                if now.duration_since(last_time) < timeout {
                    last_group.operations.push(op);
                    self.last_edit_time = Some(now);
                    self.redo_stack.clear();
                    self.dirty = true;
                    return;
                }
            }
        }

        let group = EditGroup {
            operations: vec![op],
            seq: self.next_seq,
        };
        self.next_seq += 1;
        self.hot_undo.push(group);
        self.last_edit_time = Some(now);
        self.redo_stack.clear();
        self.dirty = true;

        // Enforce capacity limits
        if self.persistence.is_some() {
            if self.hot_undo.len() > self.config.hot_capacity {
                match self.maybe_spill() {
                    Ok(()) => self.spill_failing = false,
                    Err(e) => {
                        // The groups stay in memory and the spill is retried
                        // on later records; warn once per run of failures.
                        if !self.spill_failing {
                            tracing::warn!(
                                doc_id = %self.doc_id,
                                error = %format!("{e:#}"),
                                "Failed to spill or evict history"
                            );
                        }
                        self.spill_failing = true;
                    }
                }
            }
        } else if self.hot_undo.len() > self.config.max_history_depth {
            let excess = self.hot_undo.len() - self.config.max_history_depth;
            self.hot_undo.drain(..excess);
        }
    }

    /// Forces a group break so the next edit starts a new undo group.
    pub fn force_group_break(&mut self) {
        self.last_edit_time = None;
    }

    /// Undoes the most recent group.
    ///
    /// Returns the operations that should be applied in reverse order
    /// to undo the edit. Returns `None` if there's nothing to undo.
    pub fn undo(&mut self) -> Option<Vec<EditOperation>> {
        if self.hot_undo.is_empty() {
            if let Err(e) = self.load_from_cold() {
                tracing::warn!("Failed to load history from disk: {e}");
                return None;
            }
        }

        let group = self.hot_undo.pop()?;
        let ops = group.operations.clone();
        self.redo_stack.push(group);
        self.dirty = true;
        Some(ops)
    }

    /// Redoes the most recently undone group.
    ///
    /// Returns the operations that should be applied in forward order.
    /// Returns `None` if there's nothing to redo.
    pub fn redo(&mut self) -> Option<Vec<EditOperation>> {
        let group = self.redo_stack.pop()?;
        let ops = group.operations.clone();
        self.hot_undo.push(group);
        self.dirty = true;
        Some(ops)
    }

    /// Whether undo is available (in memory or on disk).
    pub fn can_undo(&self) -> bool {
        !self.hot_undo.is_empty() || self.cold_count > 0
    }

    /// Whether redo is available.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Temporarily disables recording (used during undo/redo replay).
    pub fn pause_recording(&mut self) {
        self.recording = false;
    }

    /// Re-enables recording after a pause.
    pub fn resume_recording(&mut self) {
        self.recording = true;
    }

    /// Clears all history from memory and disk.
    ///
    /// # Errors
    ///
    /// Returns an error if disk cleanup fails.
    pub fn clear(&mut self) -> Result<()> {
        self.reset();

        if let Some(lease) = &self.persistence {
            lease
                .layer()
                .delete_document(&self.doc_id)
                .context("Failed to clear history from disk")?;
        }
        Ok(())
    }

    /// Forgets all history in memory and writes nothing.
    ///
    /// Stored history is left as it was: it loads only for the text its
    /// fingerprint describes, and the next write from this manager, which
    /// then starts again at seq 0, replaces it.
    pub fn reset(&mut self) {
        self.hot_undo.clear();
        self.redo_stack.clear();
        self.next_seq = 0;
        self.last_edit_time = None;
        self.dirty = false;
        self.cold_count = 0;
        self.cold_end_seq = 0;
    }

    /// Flushes in-memory history to disk.
    ///
    /// Called periodically, on document save, and on application shutdown.
    /// No-op if the manager is in-memory-only or nothing has changed.
    /// After a flush the stored groups are exactly the cold tier plus the
    /// undo stack, so undone groups are no longer stored, and
    /// `content_fingerprint()`, the fingerprint of the text the undo stack
    /// leads to, is recorded with the sequence counter. The closure runs only
    /// when something is written.
    ///
    /// # Errors
    ///
    /// Returns an error if the disk write fails.
    pub fn flush(&mut self, content_fingerprint: impl FnOnce() -> u64) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }

        if let Some(lease) = &self.persistence {
            lease
                .layer()
                .replace_groups_from(
                    &self.doc_id,
                    self.cold_end_seq,
                    &self.hot_undo,
                    self.next_seq,
                    Some(content_fingerprint()),
                )
                .context("Failed to flush history to disk")?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Deletes all persisted history for this document.
    ///
    /// Called when a tab is explicitly closed (cleanup policy D).
    ///
    /// # Errors
    ///
    /// Returns an error if disk cleanup fails.
    pub fn delete_history(&mut self) -> Result<()> {
        self.clear()
    }

    /// Spills the oldest half of the hot cache to disk.
    ///
    /// The groups leave memory only once they are stored, so a failed write
    /// leaves the hot cache and the cold tier as they were. The spill also
    /// drops the stored content fingerprint: the stored groups may now run
    /// past the last flush, so until the next flush they can't be verified.
    fn maybe_spill(&mut self) -> Result<()> {
        let Some(lease) = &self.persistence else {
            return Ok(());
        };

        let spill_count = self.hot_undo.len() / 2;
        if spill_count == 0 {
            return Ok(());
        }

        let to_spill = &self.hot_undo[..spill_count];
        lease
            .layer()
            .replace_groups_from(
                &self.doc_id,
                self.cold_end_seq,
                to_spill,
                self.next_seq,
                None,
            )
            .context("Failed to spill groups to disk")?;
        let spilled_end = to_spill.last().map_or(self.cold_end_seq, |g| g.seq + 1);
        self.hot_undo.drain(..spill_count);
        self.cold_count += spill_count;
        self.cold_end_seq = spilled_end;

        // Enforce max history depth by evicting oldest from cold.
        // Reserve room for hot_capacity items so that between spills
        // the total (cold + hot) never exceeds max_history_depth.
        let desired_cold = self
            .config
            .max_history_depth
            .saturating_sub(self.config.hot_capacity);
        if self.cold_count > desired_cold {
            let excess = self.cold_count - desired_cold;
            let evicted = lease
                .layer()
                .evict_oldest(&self.doc_id, excess)
                .context("Failed to evict old history")?;
            self.cold_count = self.cold_count.saturating_sub(evicted);
        }
        Ok(())
    }

    /// Loads the cold tier into the hot cache.
    ///
    /// Called when hot cache is empty and the user attempts to undo. Reads
    /// only stored groups below `cold_end_seq`: anything stored above it is
    /// a stale copy of groups that were hot (some since undone), never cold.
    fn load_from_cold(&mut self) -> Result<()> {
        if self.cold_count == 0 {
            return Ok(());
        }

        let Some(lease) = &self.persistence else {
            return Ok(());
        };

        self.hot_undo = lease
            .layer()
            .read_cold_groups(&self.doc_id, self.cold_end_seq)
            .context("Failed to load groups from cold storage")?;
        self.cold_count = 0;
        self.cold_end_seq = 0;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::CursorSnapshot;
    use tempfile::TempDir;

    fn make_op(pos: usize, inserted: &str, deleted: &str) -> EditOperation {
        EditOperation {
            position: pos,
            inserted: inserted.to_string(),
            deleted: deleted.to_string(),
            cursor_before: CursorSnapshot::default(),
            cursor_after: CursorSnapshot::default(),
            multi_cursor: None,
        }
    }

    fn small_config() -> HistoryConfig {
        HistoryConfig {
            hot_capacity: 5,
            max_history_depth: 20,
            group_timeout_ms: 500,
            data_dir: std::path::PathBuf::from("."),
        }
    }

    fn persistent_manager(dir: &std::path::Path) -> (UndoManager, Arc<PersistenceLayer>) {
        let pl = PersistenceLayer::open(dir).expect("open db");
        let config = small_config();
        let mgr = UndoManager::new("test-doc".to_string(), config, Some(Arc::clone(&pl)));
        (mgr, pl)
    }

    // --- Basic undo/redo tests (in-memory) ---

    #[test]
    fn test_undo_redo_basic() {
        let mut mgr = UndoManager::in_memory();
        mgr.force_group_break();
        mgr.record(make_op(0, "a", ""));
        mgr.force_group_break();
        mgr.record(make_op(1, "b", ""));

        assert!(mgr.can_undo());
        let ops = mgr.undo().expect("undo");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].inserted, "b");

        assert!(mgr.can_redo());
        let ops = mgr.redo().expect("redo");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].inserted, "b");
    }

    #[test]
    fn test_redo_cleared_on_new_edit() {
        let mut mgr = UndoManager::in_memory();
        mgr.force_group_break();
        mgr.record(make_op(0, "a", ""));
        mgr.force_group_break();
        mgr.record(make_op(1, "b", ""));

        mgr.undo();
        assert!(mgr.can_redo());

        mgr.record(make_op(1, "c", ""));
        assert!(!mgr.can_redo());
    }

    #[test]
    fn test_empty_history() {
        let mut mgr = UndoManager::in_memory();
        assert!(!mgr.can_undo());
        assert!(!mgr.can_redo());
        assert!(mgr.undo().is_none());
        assert!(mgr.redo().is_none());
    }

    #[test]
    fn test_pause_recording() {
        let mut mgr = UndoManager::in_memory();
        mgr.pause_recording();
        mgr.record(make_op(0, "a", ""));
        assert!(!mgr.can_undo());

        mgr.resume_recording();
        mgr.record(make_op(0, "b", ""));
        assert!(mgr.can_undo());
    }

    #[test]
    fn test_force_group_break() {
        let mut mgr = UndoManager::in_memory();

        // Without break, edits within timeout are grouped
        mgr.record(make_op(0, "a", ""));
        mgr.record(make_op(1, "b", "")); // Grouped with "a"

        // One undo should remove both
        let ops = mgr.undo().expect("undo");
        assert_eq!(ops.len(), 2);
        assert!(!mgr.can_undo());
    }

    #[test]
    fn test_force_group_break_separates_groups() {
        let mut mgr = UndoManager::in_memory();

        mgr.record(make_op(0, "a", ""));
        mgr.force_group_break();
        mgr.record(make_op(1, "b", ""));

        // First undo gets "b" only
        let ops = mgr.undo().expect("undo");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].inserted, "b");

        // Second undo gets "a"
        assert!(mgr.can_undo());
        let ops = mgr.undo().expect("undo");
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].inserted, "a");
    }

    #[test]
    fn test_undo_all_then_redo_all() {
        let mut mgr = UndoManager::in_memory();
        mgr.force_group_break();
        mgr.record(make_op(0, "a", ""));
        mgr.force_group_break();
        mgr.record(make_op(1, "b", ""));
        mgr.force_group_break();
        mgr.record(make_op(2, "c", ""));

        // Undo all
        mgr.undo(); // c
        mgr.undo(); // b
        mgr.undo(); // a
        assert!(!mgr.can_undo());

        // Redo all
        let ops = mgr.redo().expect("redo");
        assert_eq!(ops[0].inserted, "a");
        let ops = mgr.redo().expect("redo");
        assert_eq!(ops[0].inserted, "b");
        let ops = mgr.redo().expect("redo");
        assert_eq!(ops[0].inserted, "c");
        assert!(!mgr.can_redo());
    }

    #[test]
    fn test_clear() {
        let mut mgr = UndoManager::in_memory();
        mgr.record(make_op(0, "a", ""));
        mgr.clear().expect("clear");
        assert!(!mgr.can_undo());
        assert!(!mgr.can_redo());
    }

    #[test]
    fn test_doc_id() {
        let mgr = UndoManager::new("my-doc".to_string(), HistoryConfig::default(), None);
        assert_eq!(mgr.doc_id(), "my-doc");
    }

    // --- In-memory capacity limit ---

    #[test]
    fn test_in_memory_max_depth_enforced() {
        let config = HistoryConfig {
            hot_capacity: 5,
            max_history_depth: 10,
            group_timeout_ms: 500,
            data_dir: std::path::PathBuf::from("."),
        };
        let mut mgr = UndoManager::new("test".to_string(), config, None);

        for i in 0..20 {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("op{i}"), ""));
        }

        // Should be capped at max_history_depth
        assert!(mgr.hot_undo.len() <= 10);
    }

    // --- Persistence tests ---

    #[test]
    fn test_flush_writes_to_disk() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());

        mgr.force_group_break();
        mgr.record(make_op(0, "hello", ""));
        mgr.flush(|| 0).expect("flush");

        let groups = pl.read_groups("test-doc").expect("read");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].operations[0].inserted, "hello");
    }

    #[test]
    fn test_flush_noop_when_not_dirty() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, _pl) = persistent_manager(dir.path());

        // No edits = not dirty
        mgr.flush(|| 0).expect("flush");
        // Should succeed without error
    }

    #[test]
    fn test_spill_to_disk_on_overflow() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());

        // Record more than hot_capacity (5) groups
        for i in 0..8 {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("g{i}"), ""));
        }

        // Some should have spilled to disk
        assert!(mgr.cold_count > 0);
        let on_disk = pl.count_groups("test-doc").expect("count");
        assert!(on_disk > 0);

        // Hot cache should be under capacity
        assert!(mgr.hot_undo.len() <= 5);
    }

    #[test]
    fn test_load_from_cold_on_deep_undo() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, _pl) = persistent_manager(dir.path());

        // Record enough to trigger spill
        for i in 0..8 {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("g{i}"), ""));
        }

        let total_groups = mgr.hot_undo.len() + mgr.cold_count;

        // Undo all; should load from cold when hot is empty
        let mut undo_count = 0;
        while mgr.can_undo() {
            mgr.undo();
            undo_count += 1;
        }

        assert_eq!(undo_count, total_groups);
        assert!(!mgr.can_undo());
    }

    #[test]
    fn test_load_or_new_restores_history() {
        let dir = TempDir::new().expect("create temp dir");

        // Create and populate a manager, then flush
        {
            let pl = PersistenceLayer::open(dir.path()).expect("open");
            let config = small_config();
            let mut mgr =
                UndoManager::new("restore-doc".to_string(), config, Some(Arc::clone(&pl)));

            mgr.force_group_break();
            mgr.record(make_op(0, "first", ""));
            mgr.force_group_break();
            mgr.record(make_op(5, "second", ""));
            mgr.flush(|| 0).expect("flush");
        }

        // Load from disk
        {
            let pl = PersistenceLayer::open(dir.path()).expect("reopen");
            let config = small_config();
            let mut mgr = UndoManager::load_or_new("restore-doc".to_string(), config, Some(pl), 0)
                .expect("load");

            assert!(mgr.can_undo());

            let ops = mgr.undo().expect("undo");
            assert_eq!(ops[0].inserted, "second");

            let ops = mgr.undo().expect("undo");
            assert_eq!(ops[0].inserted, "first");

            assert!(!mgr.can_undo());
        }
    }

    #[test]
    fn test_load_or_new_fresh_document() {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open");
        let config = small_config();

        let mgr =
            UndoManager::load_or_new("new-doc".to_string(), config, Some(pl), 0).expect("load");

        assert!(!mgr.can_undo());
        assert!(!mgr.can_redo());
    }

    #[test]
    fn test_delete_history_clears_disk() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());

        mgr.force_group_break();
        mgr.record(make_op(0, "data", ""));
        mgr.flush(|| 0).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 1);

        mgr.delete_history().expect("delete");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 0);
        assert!(!mgr.can_undo());
    }

    #[test]
    fn test_max_history_depth_eviction() {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open");
        let config = HistoryConfig {
            hot_capacity: 3,
            max_history_depth: 8,
            group_timeout_ms: 500,
            data_dir: dir.path().to_path_buf(),
        };
        let mut mgr = UndoManager::new("evict-doc".to_string(), config, Some(Arc::clone(&pl)));

        // Record 15 groups; should trigger spill and eviction
        for i in 0..15 {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("g{i}"), ""));
        }

        // Total (hot + cold) should not exceed max_history_depth
        let total = mgr.hot_undo.len() + mgr.cold_count;
        assert!(total <= 8, "total {total} exceeds max_history_depth 8");
    }

    #[test]
    fn test_undo_past_cold_with_redo_filtering() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, _pl) = persistent_manager(dir.path());

        // Record enough to spill
        for i in 0..8 {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("g{i}"), ""));
        }

        // Flush so everything is on disk
        mgr.flush(|| 0).expect("flush");

        // Undo the hot groups (moves them to redo)
        let hot_count = mgr.hot_undo.len();
        for _ in 0..hot_count {
            mgr.undo();
        }

        // Now undo should load from cold, filtering redo duplicates
        if mgr.can_undo() {
            let ops = mgr.undo().expect("cold undo");
            assert!(!ops.is_empty());
        }

        // All undone items should be redo-able
        while mgr.can_redo() {
            mgr.redo();
        }

        // Verify we can undo everything again
        let mut count = 0;
        while mgr.can_undo() {
            mgr.undo();
            count += 1;
        }
        assert!(count > 0);
    }

    #[test]
    fn test_multiple_documents_independent() {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open");
        let config = small_config();

        let mut mgr_a =
            UndoManager::new("doc-a".to_string(), config.clone(), Some(Arc::clone(&pl)));
        let mut mgr_b = UndoManager::new("doc-b".to_string(), config, Some(Arc::clone(&pl)));

        mgr_a.force_group_break();
        mgr_a.record(make_op(0, "alpha", ""));
        mgr_b.force_group_break();
        mgr_b.record(make_op(0, "beta", ""));

        mgr_a.flush(|| 0).expect("flush a");
        mgr_b.flush(|| 0).expect("flush b");

        // Delete doc-a, doc-b should be unaffected
        mgr_a.delete_history().expect("delete a");

        assert!(!mgr_a.can_undo());
        assert!(mgr_b.can_undo());
    }

    // --- Stored history integrity ---

    fn record_groups(mgr: &mut UndoManager, prefix: &str, count: usize) {
        for i in 0..count {
            mgr.force_group_break();
            mgr.record(make_op(i, &format!("{prefix}{i}"), ""));
        }
    }

    fn undo_all(mgr: &mut UndoManager) -> Vec<String> {
        std::iter::from_fn(|| mgr.undo())
            .map(|ops| ops[0].inserted.clone())
            .collect()
    }

    #[test]
    fn cold_load_never_returns_an_undone_then_discarded_group() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, _pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 6);
        mgr.flush(|| 0).expect("flush");
        mgr.undo();
        mgr.force_group_break();
        mgr.record(make_op(9, "x", ""));
        for _ in 0..3 {
            mgr.undo();
        }

        let ops = mgr.undo().expect("cold undo");

        assert_eq!(ops[0].inserted, "g2");
    }

    #[test]
    fn two_managers_on_one_key_keep_their_histories_apart() {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open db");
        let mut first =
            UndoManager::new("shared".to_string(), small_config(), Some(Arc::clone(&pl)));
        record_groups(&mut first, "a", 6);
        let mut second = UndoManager::load_or_new(
            "shared".to_string(),
            small_config(),
            Some(Arc::clone(&pl)),
            0,
        )
        .expect("load");
        record_groups(&mut second, "b", 1);
        second.flush(|| 0).expect("flush");

        let undone = undo_all(&mut first);

        assert_eq!(undone, ["a5", "a4", "a3", "a2", "a1", "a0"]);
    }

    #[test]
    fn manager_on_a_leased_key_has_nothing_to_undo() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut holder, pl) = persistent_manager(dir.path());
        record_groups(&mut holder, "g", 8);
        holder.flush(|| 0).expect("flush");

        let second = UndoManager::load_or_new("test-doc".to_string(), small_config(), Some(pl), 0)
            .expect("load");

        assert!(!second.can_undo());
    }

    #[test]
    fn dropping_the_leaseholder_frees_the_key() {
        let dir = TempDir::new().expect("create temp dir");
        let (holder, pl) = persistent_manager(dir.path());
        drop(holder);
        let mut next = UndoManager::new(
            "test-doc".to_string(),
            small_config(),
            Some(Arc::clone(&pl)),
        );
        record_groups(&mut next, "g", 1);

        next.flush(|| 0).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 1);
    }

    #[test]
    fn failed_load_leaves_the_key_leasable() {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open db");
        pl.break_table_for_tests("meta");
        let failed =
            UndoManager::load_or_new("doc".to_string(), small_config(), Some(Arc::clone(&pl)), 0);
        assert!(failed.is_err());

        let lease = pl.try_lease("doc");

        assert!(lease.is_some());
    }

    #[test]
    fn load_with_a_different_fingerprint_starts_fresh() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 2);
        mgr.flush(|| 1).expect("flush");
        drop(mgr);

        let reloaded =
            UndoManager::load_or_new("test-doc".to_string(), small_config(), Some(pl), 2)
                .expect("load");

        assert!(!reloaded.can_undo());
    }

    #[test]
    fn fingerprint_row_from_another_seq_reads_unverified() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 2);
        mgr.flush(|| 5).expect("flush");
        drop(mgr);
        pl.save_meta("test-doc", 3).expect("save meta");

        let reloaded =
            UndoManager::load_or_new("test-doc".to_string(), small_config(), Some(pl), 5)
                .expect("load");

        assert!(!reloaded.can_undo());
    }

    #[test]
    fn fresh_manager_after_a_mismatch_stays_persistent() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "old", 3);
        mgr.flush(|| 1).expect("flush");
        drop(mgr);
        let mut fresh = UndoManager::load_or_new(
            "test-doc".to_string(),
            small_config(),
            Some(Arc::clone(&pl)),
            2,
        )
        .expect("load");
        record_groups(&mut fresh, "new", 1);

        fresh.flush(|| 2).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 1);
    }

    #[test]
    fn flush_after_undo_stores_only_the_undo_stack() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 3);
        mgr.flush(|| 0).expect("flush");
        mgr.undo();

        mgr.flush(|| 0).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 2);
    }

    #[test]
    fn flush_with_everything_undone_stores_no_groups() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 2);
        mgr.flush(|| 0).expect("flush");
        undo_all(&mut mgr);

        mgr.flush(|| 0).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 0);
    }

    #[test]
    fn flush_after_a_split_load_keeps_the_cold_groups() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 8);
        mgr.flush(|| 0).expect("flush");
        drop(mgr);
        let mut reloaded = UndoManager::load_or_new(
            "test-doc".to_string(),
            small_config(),
            Some(Arc::clone(&pl)),
            0,
        )
        .expect("load");
        reloaded.undo();

        reloaded.flush(|| 0).expect("flush");

        assert_eq!(pl.count_groups("test-doc").expect("count"), 7);
    }

    #[test]
    fn spill_removes_the_fingerprint_row() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 3);
        mgr.flush(|| 9).expect("flush");

        record_groups(&mut mgr, "h", 3);

        assert_eq!(pl.load_fingerprint("test-doc").expect("load"), None);
    }

    #[test]
    fn flush_after_a_spill_restores_the_fingerprint_row() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 6);

        mgr.flush(|| 9).expect("flush");

        assert_eq!(pl.load_fingerprint("test-doc").expect("load"), Some((6, 9)));
    }

    #[test]
    fn failed_spill_leaves_history_unchanged() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 5);
        pl.break_table_for_tests("content_fingerprint");

        record_groups(&mut mgr, "h", 1);

        assert_eq!(
            (
                mgr.hot_undo.len(),
                mgr.cold_count,
                pl.count_groups("test-doc").expect("count")
            ),
            (6, 0, 0)
        );
    }

    #[test]
    fn reset_forgets_memory_but_keeps_stored_groups() {
        let dir = TempDir::new().expect("create temp dir");
        let (mut mgr, pl) = persistent_manager(dir.path());
        record_groups(&mut mgr, "g", 2);
        mgr.flush(|| 0).expect("flush");

        mgr.reset();

        assert_eq!(
            (mgr.can_undo(), pl.count_groups("test-doc").expect("count")),
            (false, 2)
        );
    }
}
