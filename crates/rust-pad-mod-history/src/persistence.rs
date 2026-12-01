/// Disk persistence layer backed by redb.
///
/// Uses a single redb database file with three tables:
/// - `history`: stores serialized `EditGroup` entries keyed by `"{doc_id}#{seq:020}"`
/// - `meta`: stores per-document metadata keyed by `doc_id`
/// - `content_fingerprint`: stores `(next_seq, fingerprint)` of the last flush, keyed by `doc_id`
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use bincode::Options;
use redb::{Database, Range, ReadableDatabase, ReadableTable, TableDefinition};

use crate::operation::EditGroup;

/// Maximum size in bytes for deserializing a single `EditGroup` from the database.
/// 50 MB is generous for undo history; anything larger is likely corrupt data.
const MAX_EDIT_GROUP_BYTES: u64 = 50 * 1024 * 1024;

/// Maximum size in bytes for deserializing document metadata.
/// Metadata is tiny (a single u64), so 1 KB is more than enough.
const MAX_META_BYTES: u64 = 1024;

/// History table: composite string key → bincode-serialized EditGroup.
const HISTORY_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("history");

/// Metadata table: doc_id → bincode-serialized DocumentMeta.
const META_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

/// Content fingerprint table: doc_id → `(next_seq, fingerprint)` written by
/// the last flush. A row is only meaningful while its `next_seq` equals the
/// document's meta record.
const FINGERPRINT_TABLE: TableDefinition<&str, (u64, u64)> =
    TableDefinition::new("content_fingerprint");

/// Per-document metadata persisted alongside history.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct DocumentMeta {
    next_seq: u64,
}

/// Formats a history table key from doc_id and sequence number.
///
/// The sequence number is zero-padded to 20 digits to ensure correct
/// lexicographic ordering in the B-tree.
fn history_key(doc_id: &str, seq: u64) -> String {
    format!("{doc_id}#{seq:020}")
}

/// Returns the exclusive range bounds for all history entries of a document.
///
/// Uses `#` as separator and `$` (one ASCII codepoint above `#`) as the
/// exclusive upper bound, so the range captures exactly the entries
/// for the given doc_id. Keys compare by bytes, so a doc_id that extends
/// another (`unsaved-10` after `unsaved-1`) continues with a digit, which
/// sorts above `$` and stays outside the shorter id's range. A doc_id must
/// not contain `#`.
fn doc_range(doc_id: &str) -> (String, String) {
    let start = format!("{doc_id}#");
    let end = format!("{doc_id}$");
    (start, end)
}

/// Collects the keys of the first `count` entries of `range`, in order.
///
/// Returns an error if any of those entries can't be read.
fn oldest_keys(range: Range<'_, &'static str, &'static [u8]>, count: usize) -> Result<Vec<String>> {
    range
        .take(count)
        .map(|entry| entry.map(|(key, _)| key.value().to_string()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("Failed to read history entry for eviction")
}

/// Persistence layer for undo/redo history backed by redb.
///
/// Thread-safe: redb supports concurrent readers and serialized writers.
/// Shared across documents via `Arc<PersistenceLayer>`.
pub struct PersistenceLayer {
    db: Database,
    /// Document ids currently held by a [`Lease`].
    leases: Mutex<HashSet<String>>,
}

/// Exclusive claim on one document id's stored history within a
/// [`PersistenceLayer`].
///
/// At most one lease per id exists at a time; dropping it frees the id.
pub(crate) struct Lease {
    layer: Arc<PersistenceLayer>,
    doc_id: String,
}

impl Lease {
    /// The layer whose stored history this lease covers.
    pub(crate) fn layer(&self) -> &PersistenceLayer {
        &self.layer
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.layer.leases().remove(&self.doc_id);
    }
}

impl std::fmt::Debug for PersistenceLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistenceLayer").finish()
    }
}

impl PersistenceLayer {
    /// Opens or creates the history database in the given directory.
    ///
    /// Creates the directory and database file if they don't exist.
    /// Initializes tables on first use.
    ///
    /// # Errors
    ///
    /// Returns an error if the directory cannot be created or the database
    /// cannot be opened.
    pub fn open(data_dir: &Path) -> Result<Arc<Self>> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("Failed to create data directory: {}", data_dir.display()))?;
        rust_pad_config::set_owner_only_dir_permissions(data_dir);

        let db_path = data_dir.join("history.redb");
        let db = rust_pad_config::create_database(&db_path)
            .with_context(|| format!("Failed to open history database: {}", db_path.display()))?;
        rust_pad_config::set_owner_only_file_permissions(&db_path);

        // Ensure tables exist
        let write_txn = db
            .begin_write()
            .context("Failed to begin initial write transaction")?;
        {
            let _ = write_txn
                .open_table(HISTORY_TABLE)
                .context("Failed to create history table")?;
            let _ = write_txn
                .open_table(META_TABLE)
                .context("Failed to create meta table")?;
            let _ = write_txn
                .open_table(FINGERPRINT_TABLE)
                .context("Failed to create content fingerprint table")?;
        }
        write_txn
            .commit()
            .context("Failed to commit initial transaction")?;

        Ok(Arc::new(Self {
            db,
            leases: Mutex::new(HashSet::new()),
        }))
    }

    /// Claims `doc_id` for the caller, or returns `None` when a live lease
    /// already holds it.
    pub(crate) fn try_lease(self: &Arc<Self>, doc_id: &str) -> Option<Lease> {
        if !self.leases().insert(doc_id.to_string()) {
            return None;
        }
        Some(Lease {
            layer: Arc::clone(self),
            doc_id: doc_id.to_string(),
        })
    }

    /// Locks the lease set. A poisoned lock is recovered: every operation
    /// under the lock is a single insert or remove, so a panic elsewhere
    /// while it was held cannot leave the set half-updated.
    fn leases(&self) -> MutexGuard<'_, HashSet<String>> {
        self.leases.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes edit groups to disk for a document.
    ///
    /// Uses upsert semantics: existing entries with the same key are overwritten.
    /// Leaves the content fingerprint untouched.
    ///
    /// # Errors
    ///
    /// Returns an error if the write transaction fails.
    #[cfg(test)]
    pub fn write_groups(&self, doc_id: &str, groups: &[EditGroup]) -> Result<()> {
        if groups.is_empty() {
            return Ok(());
        }

        let write_txn = self
            .db
            .begin_write()
            .context("Failed to begin write transaction")?;
        {
            let mut table = write_txn
                .open_table(HISTORY_TABLE)
                .context("Failed to open history table")?;
            for group in groups {
                let key = history_key(doc_id, group.seq);
                let bytes = bincode::serialize(group).context("Failed to serialize edit group")?;
                table
                    .insert(key.as_str(), bytes.as_slice())
                    .context("Failed to insert edit group")?;
            }
        }
        write_txn
            .commit()
            .context("Failed to commit write transaction")?;
        Ok(())
    }

    /// Replaces a document's stored groups from `from_seq` upward with
    /// `groups`, and records `next_seq`, in one transaction.
    ///
    /// Stored groups below `from_seq` are kept; every stored group at or
    /// above it is removed before `groups` are inserted. `fingerprint` is
    /// stored as `(next_seq, fingerprint)` when `Some` and removed when `None`.
    /// Every group in `groups` must have a seq at or above `from_seq`.
    ///
    /// # Errors
    ///
    /// Returns an error if the transaction fails; nothing is changed then.
    pub fn replace_groups_from(
        &self,
        doc_id: &str,
        from_seq: u64,
        groups: &[EditGroup],
        next_seq: u64,
        fingerprint: Option<u64>,
    ) -> Result<()> {
        debug_assert!(
            groups.iter().all(|g| g.seq >= from_seq),
            "replacement groups must not reach below from_seq"
        );
        let meta_bytes = bincode::serialize(&DocumentMeta { next_seq })
            .context("Failed to serialize document metadata")?;

        let write_txn = self
            .db
            .begin_write()
            .context("Failed to begin write transaction")?;
        {
            let mut history = write_txn
                .open_table(HISTORY_TABLE)
                .context("Failed to open history table")?;
            let mut meta = write_txn
                .open_table(META_TABLE)
                .context("Failed to open meta table")?;
            let mut fingerprints = write_txn
                .open_table(FINGERPRINT_TABLE)
                .context("Failed to open content fingerprint table")?;

            let start = history_key(doc_id, from_seq);
            let (_, end) = doc_range(doc_id);
            let replaced: Vec<String> = history
                .range(start.as_str()..end.as_str())
                .context("Failed to range query history table")?
                .map(|entry| entry.map(|(key, _)| key.value().to_string()))
                .collect::<std::result::Result<_, _>>()
                .context("Failed to read history entry")?;
            for key in &replaced {
                history
                    .remove(key.as_str())
                    .context("Failed to remove replaced edit group")?;
            }
            for group in groups {
                let key = history_key(doc_id, group.seq);
                let bytes = bincode::serialize(group).context("Failed to serialize edit group")?;
                history
                    .insert(key.as_str(), bytes.as_slice())
                    .context("Failed to insert edit group")?;
            }
            meta.insert(doc_id, meta_bytes.as_slice())
                .context("Failed to insert metadata")?;
            match fingerprint {
                Some(fp) => {
                    fingerprints
                        .insert(doc_id, (next_seq, fp))
                        .context("Failed to insert content fingerprint")?;
                }
                None => {
                    fingerprints
                        .remove(doc_id)
                        .context("Failed to remove content fingerprint")?;
                }
            }
        }
        write_txn
            .commit()
            .context("Failed to commit history replacement")?;
        Ok(())
    }

    /// Reads a document's stored edit groups, ordered by sequence number.
    ///
    /// Stops at the newest undecodable entry: see [`Self::read_cold_groups`].
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction fails.
    pub fn read_groups(&self, doc_id: &str) -> Result<Vec<EditGroup>> {
        let (start, end) = doc_range(doc_id);
        self.read_groups_in(&start, &end)
    }

    /// Reads a document's stored edit groups with seq below `end_seq`,
    /// ordered by sequence number.
    ///
    /// An entry that fails to decode cuts the run: only groups newer than
    /// the newest undecodable entry are returned, so undo stops at the hole
    /// instead of applying older groups to text that still holds the
    /// missing edit.
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction fails.
    pub fn read_cold_groups(&self, doc_id: &str, end_seq: u64) -> Result<Vec<EditGroup>> {
        let (start, _) = doc_range(doc_id);
        let end = history_key(doc_id, end_seq);
        self.read_groups_in(&start, &end)
    }

    /// Reads the edit groups whose keys fall in `start..end`, ascending,
    /// keeping only the unbroken run above the newest undecodable entry.
    fn read_groups_in(&self, start: &str, end: &str) -> Result<Vec<EditGroup>> {
        let read_txn = self
            .db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let table = read_txn
            .open_table(HISTORY_TABLE)
            .context("Failed to open history table")?;

        let mut groups = Vec::new();
        let deserializer = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .allow_trailing_bytes()
            .with_limit(MAX_EDIT_GROUP_BYTES);

        for entry in table
            .range(start..end)
            .context("Failed to range query history table")?
        {
            let (key_guard, value_guard) = entry.context("Failed to read history entry")?;
            match deserializer.deserialize::<EditGroup>(value_guard.value()) {
                Ok(group) => groups.push(group),
                Err(e) => {
                    tracing::warn!(
                        key = key_guard.value(),
                        error = %e,
                        "Undecodable history entry; older groups are not loaded",
                    );
                    groups.clear();
                }
            }
        }

        Ok(groups)
    }

    /// Counts the number of edit groups stored for a document.
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction fails.
    pub fn count_groups(&self, doc_id: &str) -> Result<usize> {
        let read_txn = self
            .db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let table = read_txn
            .open_table(HISTORY_TABLE)
            .context("Failed to open history table")?;

        let (start, end) = doc_range(doc_id);
        let mut count = 0;
        for entry in table
            .range(start.as_str()..end.as_str())
            .context("Failed to range query for count")?
        {
            entry.context("Failed to read history entry")?;
            count += 1;
        }

        Ok(count)
    }

    /// Removes the `count` oldest groups for a document.
    ///
    /// # Errors
    ///
    /// Returns an error if the write transaction fails.
    pub fn evict_oldest(&self, doc_id: &str, count: usize) -> Result<usize> {
        if count == 0 {
            return Ok(0);
        }

        let write_txn = self
            .db
            .begin_write()
            .context("Failed to begin write transaction")?;
        let mut evicted = 0;
        {
            let mut table = write_txn
                .open_table(HISTORY_TABLE)
                .context("Failed to open history table")?;

            let (start, end) = doc_range(doc_id);
            let range = table
                .range(start.as_str()..end.as_str())
                .context("Failed to range query for eviction")?;
            let keys_to_remove = oldest_keys(range, count)?;

            for key in &keys_to_remove {
                table
                    .remove(key.as_str())
                    .context("Failed to remove evicted entry")?;
                evicted += 1;
            }
        }
        write_txn.commit().context("Failed to commit eviction")?;
        Ok(evicted)
    }

    /// Removes all history and metadata for a document.
    ///
    /// # Errors
    ///
    /// Returns an error if the write transaction fails.
    pub fn delete_document(&self, doc_id: &str) -> Result<()> {
        let write_txn = self
            .db
            .begin_write()
            .context("Failed to begin write transaction")?;
        {
            let mut table = write_txn
                .open_table(HISTORY_TABLE)
                .context("Failed to open history table")?;

            let (start, end) = doc_range(doc_id);
            let keys_to_remove: Vec<String> = table
                .range(start.as_str()..end.as_str())
                .context("Failed to range query for deletion")?
                .map(|entry| entry.map(|(k, _)| k.value().to_string()))
                .collect::<std::result::Result<_, _>>()
                .context("Failed to read history entry")?;

            for key in &keys_to_remove {
                table
                    .remove(key.as_str())
                    .context("Failed to remove entry")?;
            }
        }
        {
            let mut meta_table = write_txn
                .open_table(META_TABLE)
                .context("Failed to open meta table")?;
            let _ = meta_table.remove(doc_id);
        }
        {
            let mut fingerprints = write_txn
                .open_table(FINGERPRINT_TABLE)
                .context("Failed to open content fingerprint table")?;
            fingerprints
                .remove(doc_id)
                .context("Failed to remove content fingerprint")?;
        }
        write_txn.commit().context("Failed to commit deletion")?;
        Ok(())
    }

    /// Saves the next sequence number for a document.
    ///
    /// Leaves the content fingerprint untouched.
    ///
    /// # Errors
    ///
    /// Returns an error if the write transaction fails.
    #[cfg(test)]
    pub fn save_meta(&self, doc_id: &str, next_seq: u64) -> Result<()> {
        let meta = DocumentMeta { next_seq };
        let bytes = bincode::serialize(&meta).context("Failed to serialize document metadata")?;

        let write_txn = self
            .db
            .begin_write()
            .context("Failed to begin write transaction")?;
        {
            let mut table = write_txn
                .open_table(META_TABLE)
                .context("Failed to open meta table")?;
            table
                .insert(doc_id, bytes.as_slice())
                .context("Failed to insert metadata")?;
        }
        write_txn.commit().context("Failed to commit metadata")?;
        Ok(())
    }

    /// Loads the next sequence number for a document.
    ///
    /// Returns `None` if no history exists for this document.
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction or deserialization fails.
    pub fn load_meta(&self, doc_id: &str) -> Result<Option<u64>> {
        let read_txn = self
            .db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let table = read_txn
            .open_table(META_TABLE)
            .context("Failed to open meta table")?;

        let next_seq = match table.get(doc_id).context("Failed to read metadata")? {
            Some(guard) => {
                match bincode::DefaultOptions::new()
                    .with_fixint_encoding()
                    .allow_trailing_bytes()
                    .with_limit(MAX_META_BYTES)
                    .deserialize::<DocumentMeta>(guard.value())
                {
                    Ok(meta) => Some(meta.next_seq),
                    Err(e) => {
                        tracing::warn!(
                            "Corrupted metadata for '{doc_id}', resetting history state: {e}"
                        );
                        None
                    }
                }
            }
            None => None,
        };
        Ok(next_seq)
    }

    /// Loads the `(next_seq, fingerprint)` record written by a document's
    /// last flush, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction fails.
    pub fn load_fingerprint(&self, doc_id: &str) -> Result<Option<(u64, u64)>> {
        let read_txn = self
            .db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let table = read_txn
            .open_table(FINGERPRINT_TABLE)
            .context("Failed to open content fingerprint table")?;
        let record = table
            .get(doc_id)
            .context("Failed to read content fingerprint")?;
        Ok(record.map(|guard| guard.value()))
    }

    /// Re-creates `table` with a value type no reader expects, so the next
    /// open of it fails with `TableTypeMismatch`.
    #[cfg(test)]
    pub(crate) fn break_table_for_tests(&self, table: &str) {
        let write_txn = self.db.begin_write().expect("begin write");
        write_txn
            .delete_table(TableDefinition::<&str, u8>::new(table))
            .expect("delete table");
        write_txn
            .open_table(TableDefinition::<&str, u8>::new(table))
            .expect("re-create table");
        write_txn.commit().expect("commit");
    }

    /// Lists all document IDs that have stored metadata.
    ///
    /// # Errors
    ///
    /// Returns an error if the read transaction fails.
    pub fn list_documents(&self) -> Result<Vec<String>> {
        let read_txn = self
            .db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let table = read_txn
            .open_table(META_TABLE)
            .context("Failed to open meta table")?;

        let mut doc_ids = Vec::new();
        for entry in table.iter().context("Failed to iterate meta table")? {
            let (key_guard, _) = entry.context("Failed to read meta entry")?;
            doc_ids.push(key_guard.value().to_string());
        }
        Ok(doc_ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::{CursorSnapshot, EditOperation};
    use rust_pad_config::test_storage::SharedMemoryStorage;
    use tempfile::TempDir;

    fn make_group(seq: u64, text: &str) -> EditGroup {
        EditGroup {
            operations: vec![EditOperation {
                position: 0,
                inserted: text.to_string(),
                deleted: String::new(),
                cursor_before: CursorSnapshot::default(),
                cursor_after: CursorSnapshot::default(),
                multi_cursor: None,
            }],
            seq,
        }
    }

    #[test]
    fn test_bincode_format_compat() {
        use bincode::Options;
        let group = make_group(0, "a");
        let bytes_legacy = bincode::serialize(&group).unwrap();
        let bytes_options = bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .allow_trailing_bytes()
            .serialize(&group)
            .unwrap();
        assert_eq!(
            bytes_legacy.len(),
            bytes_options.len(),
            "legacy={} bytes, options={} bytes",
            bytes_legacy.len(),
            bytes_options.len()
        );
        assert_eq!(bytes_legacy, bytes_options);
    }

    fn open_test_db() -> (Arc<PersistenceLayer>, TempDir) {
        let dir = TempDir::new().expect("create temp dir");
        let pl = PersistenceLayer::open(dir.path()).expect("open db");
        (pl, dir)
    }

    #[test]
    fn test_open_creates_database() {
        let (pl, _dir) = open_test_db();
        let docs = pl.list_documents().expect("list docs");
        assert!(docs.is_empty());
    }

    #[test]
    fn test_write_and_read_groups() {
        let (pl, _dir) = open_test_db();
        let doc_id = "test-doc-1";

        let groups = vec![make_group(0, "a"), make_group(1, "b"), make_group(2, "c")];
        pl.write_groups(doc_id, &groups).expect("write");

        let loaded = pl.read_groups(doc_id).expect("read");
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].seq, 0);
        assert_eq!(loaded[1].seq, 1);
        assert_eq!(loaded[2].seq, 2);
        assert_eq!(loaded[0].operations[0].inserted, "a");
    }

    #[test]
    fn test_write_empty_groups_is_noop() {
        let (pl, _dir) = open_test_db();
        pl.write_groups("doc", &[]).expect("write empty");
        let loaded = pl.read_groups("doc").expect("read");
        assert!(loaded.is_empty());
    }

    #[test]
    fn test_upsert_overwrites_existing() {
        let (pl, _dir) = open_test_db();
        let doc_id = "test-doc";

        pl.write_groups(doc_id, &[make_group(0, "original")])
            .expect("write");
        pl.write_groups(doc_id, &[make_group(0, "updated")])
            .expect("overwrite");

        let loaded = pl.read_groups(doc_id).expect("read");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].operations[0].inserted, "updated");
    }

    #[test]
    fn test_count_groups() {
        let (pl, _dir) = open_test_db();
        let doc_id = "count-doc";

        assert_eq!(pl.count_groups(doc_id).expect("count"), 0);

        let groups: Vec<EditGroup> = (0..5).map(|i| make_group(i, "x")).collect();
        pl.write_groups(doc_id, &groups).expect("write");

        assert_eq!(pl.count_groups(doc_id).expect("count"), 5);
    }

    #[test]
    fn test_evict_oldest() {
        let (pl, _dir) = open_test_db();
        let doc_id = "evict-doc";

        let groups: Vec<EditGroup> = (0..10).map(|i| make_group(i, &format!("g{i}"))).collect();
        pl.write_groups(doc_id, &groups).expect("write");

        let evicted = pl.evict_oldest(doc_id, 3).expect("evict");
        assert_eq!(evicted, 3);

        let remaining = pl.read_groups(doc_id).expect("read");
        assert_eq!(remaining.len(), 7);
        assert_eq!(remaining[0].seq, 3);
    }

    #[test]
    fn oldest_keys_fails_when_the_storage_read_fails() {
        let storage = SharedMemoryStorage::new();
        let db = storage.open_database().unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(HISTORY_TABLE).unwrap();
            for seq in 0..5 {
                table
                    .insert(history_key("doc", seq).as_str(), &b"group"[..])
                    .unwrap();
            }
        }
        txn.commit().unwrap();
        let txn = db.begin_write().unwrap();
        let table = txn.open_table(HISTORY_TABLE).unwrap();
        let (start, end) = doc_range("doc");
        let range = table.range(start.as_str()..end.as_str()).unwrap();

        storage.fail_reads(true);
        let result = oldest_keys(range, 3);

        assert!(result.is_err());
    }

    #[test]
    fn test_evict_more_than_exists() {
        let (pl, _dir) = open_test_db();
        let doc_id = "evict-all";

        let groups: Vec<EditGroup> = (0..3).map(|i| make_group(i, "x")).collect();
        pl.write_groups(doc_id, &groups).expect("write");

        let evicted = pl.evict_oldest(doc_id, 100).expect("evict");
        assert_eq!(evicted, 3);

        let remaining = pl.read_groups(doc_id).expect("read");
        assert!(remaining.is_empty());
    }

    #[test]
    fn test_delete_document() {
        let (pl, _dir) = open_test_db();
        let doc_id = "delete-doc";

        pl.write_groups(doc_id, &[make_group(0, "a")])
            .expect("write");
        pl.save_meta(doc_id, 1).expect("save meta");

        pl.delete_document(doc_id).expect("delete");

        assert!(pl.read_groups(doc_id).expect("read").is_empty());
        assert!(pl.load_meta(doc_id).expect("meta").is_none());
    }

    #[test]
    fn test_save_and_load_meta() {
        let (pl, _dir) = open_test_db();
        let doc_id = "meta-doc";

        assert!(pl.load_meta(doc_id).expect("load").is_none());

        pl.save_meta(doc_id, 42).expect("save");
        let next_seq = pl.load_meta(doc_id).expect("load").expect("exists");
        assert_eq!(next_seq, 42);

        pl.save_meta(doc_id, 100).expect("update");
        let next_seq = pl.load_meta(doc_id).expect("load").expect("exists");
        assert_eq!(next_seq, 100);
    }

    #[test]
    fn test_multi_document_isolation() {
        let (pl, _dir) = open_test_db();

        pl.write_groups("doc-a", &[make_group(0, "a1"), make_group(1, "a2")])
            .expect("write a");
        pl.write_groups("doc-b", &[make_group(0, "b1")])
            .expect("write b");

        let a_groups = pl.read_groups("doc-a").expect("read a");
        let b_groups = pl.read_groups("doc-b").expect("read b");
        assert_eq!(a_groups.len(), 2);
        assert_eq!(b_groups.len(), 1);
        assert_eq!(b_groups[0].operations[0].inserted, "b1");

        pl.delete_document("doc-a").expect("delete a");
        assert!(pl.read_groups("doc-a").expect("read a").is_empty());
        assert_eq!(pl.read_groups("doc-b").expect("read b").len(), 1);
    }

    #[test]
    fn test_list_documents() {
        let (pl, _dir) = open_test_db();

        pl.save_meta("doc-x", 1).expect("save");
        pl.save_meta("doc-y", 2).expect("save");

        let mut docs = pl.list_documents().expect("list");
        docs.sort();
        assert_eq!(docs, vec!["doc-x", "doc-y"]);
    }

    #[test]
    fn test_reopen_database_preserves_data() {
        let dir = TempDir::new().expect("create temp dir");

        // Write data
        {
            let pl = PersistenceLayer::open(dir.path()).expect("open");
            pl.write_groups("doc", &[make_group(0, "persistent")])
                .expect("write");
            pl.save_meta("doc", 1).expect("save meta");
        }

        // Reopen and verify
        {
            let pl = PersistenceLayer::open(dir.path()).expect("reopen");
            let groups = pl.read_groups("doc").expect("read");
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].operations[0].inserted, "persistent");
            assert_eq!(pl.load_meta("doc").expect("meta").expect("exists"), 1);
        }
    }

    // ── Deserialization size limits ──────────────────────────────────

    #[test]
    fn test_read_groups_skips_corrupted_entry() {
        let (pl, _dir) = open_test_db();
        let doc_id = "corrupt-doc";

        // Write valid groups
        pl.write_groups(doc_id, &[make_group(0, "good"), make_group(1, "also good")])
            .expect("write");

        // Manually corrupt entry at seq=0 by writing garbage bytes
        let write_txn = pl.db.begin_write().expect("txn");
        {
            let mut table = write_txn.open_table(HISTORY_TABLE).expect("table");
            let key = history_key(doc_id, 0);
            // Write invalid bincode data
            table
                .insert(key.as_str(), &[0xFF, 0xFF, 0xFF][..])
                .expect("insert");
        }
        write_txn.commit().expect("commit");

        // read_groups should skip the corrupted entry and return the valid one
        let groups = pl.read_groups(doc_id).expect("read");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].operations[0].inserted, "also good");
    }

    #[test]
    fn test_load_meta_returns_none_on_corrupt_data() {
        let (pl, _dir) = open_test_db();
        let doc_id = "corrupt-meta";

        // Write valid metadata first
        pl.save_meta(doc_id, 42).expect("save");
        assert_eq!(pl.load_meta(doc_id).expect("load").expect("exists"), 42);

        // Corrupt the metadata
        let write_txn = pl.db.begin_write().expect("txn");
        {
            let mut table = write_txn.open_table(META_TABLE).expect("table");
            table
                .insert(doc_id, &[0xFF, 0xFF, 0xFF][..])
                .expect("insert");
        }
        write_txn.commit().expect("commit");

        // Should return None instead of erroring
        let result = pl.load_meta(doc_id).expect("should not error");
        assert!(
            result.is_none(),
            "Should return None for corrupted metadata"
        );
    }

    // ── Fingerprints, range replacement, cut-point reads, leases ─────

    fn stored_seqs(pl: &PersistenceLayer, doc_id: &str) -> Vec<u64> {
        pl.read_groups(doc_id)
            .expect("read")
            .iter()
            .map(|g| g.seq)
            .collect()
    }

    fn corrupt_entry(pl: &PersistenceLayer, doc_id: &str, seq: u64) {
        let write_txn = pl.db.begin_write().expect("txn");
        {
            let mut table = write_txn.open_table(HISTORY_TABLE).expect("table");
            table
                .insert(history_key(doc_id, seq).as_str(), &[0xFF, 0xFF, 0xFF][..])
                .expect("insert");
        }
        write_txn.commit().expect("commit");
    }

    #[test]
    fn replace_groups_from_keeps_groups_below_from_seq() {
        let (pl, _dir) = open_test_db();
        pl.write_groups(
            "doc",
            &[make_group(0, "a"), make_group(1, "b"), make_group(2, "c")],
        )
        .expect("write");

        pl.replace_groups_from("doc", 2, &[make_group(2, "z")], 3, Some(7))
            .expect("replace");

        assert_eq!(
            pl.read_groups("doc").expect("read")[1].operations[0].inserted,
            "b"
        );
    }

    #[test]
    fn replace_groups_from_replaces_groups_at_or_above_from_seq() {
        let (pl, _dir) = open_test_db();
        pl.write_groups(
            "doc",
            &[make_group(0, "a"), make_group(1, "b"), make_group(2, "c")],
        )
        .expect("write");

        pl.replace_groups_from("doc", 1, &[make_group(1, "z")], 2, Some(7))
            .expect("replace");

        assert_eq!(stored_seqs(&pl, "doc"), [0, 1]);
    }

    #[test]
    fn replace_groups_from_with_no_groups_still_removes_and_records() {
        let (pl, _dir) = open_test_db();
        pl.write_groups("doc", &[make_group(0, "a"), make_group(1, "b")])
            .expect("write");

        pl.replace_groups_from("doc", 0, &[], 2, Some(7))
            .expect("replace");

        assert_eq!(
            (
                pl.count_groups("doc").expect("count"),
                pl.load_fingerprint("doc").expect("fp")
            ),
            (0, Some((2, 7)))
        );
    }

    #[test]
    fn replacing_a_doc_id_leaves_ids_it_prefixes_untouched() {
        let (pl, _dir) = open_test_db();
        pl.write_groups("unsaved-10", &[make_group(0, "other")])
            .expect("write");

        pl.replace_groups_from("unsaved-1", 0, &[make_group(0, "mine")], 1, None)
            .expect("replace");

        assert_eq!(pl.count_groups("unsaved-10").expect("count"), 1);
    }

    #[test]
    fn delete_document_removes_the_fingerprint_row() {
        let (pl, _dir) = open_test_db();
        pl.replace_groups_from("doc", 0, &[make_group(0, "a")], 1, Some(7))
            .expect("replace");

        pl.delete_document("doc").expect("delete");

        assert_eq!(pl.load_fingerprint("doc").expect("fp"), None);
    }

    #[test]
    fn read_returns_only_groups_above_an_undecodable_entry() {
        let (pl, _dir) = open_test_db();
        pl.write_groups(
            "doc",
            &[make_group(0, "a"), make_group(1, "b"), make_group(2, "c")],
        )
        .expect("write");
        corrupt_entry(&pl, "doc", 1);

        let seqs = stored_seqs(&pl, "doc");

        assert_eq!(seqs, [2]);
    }

    #[test]
    fn loaded_manager_stops_undo_at_an_undecodable_entry() {
        use crate::config::HistoryConfig;
        use crate::manager::UndoManager;

        let (pl, dir) = open_test_db();
        let groups = [make_group(0, "a"), make_group(1, "b"), make_group(2, "c")];
        pl.replace_groups_from("doc", 0, &groups, 3, Some(7))
            .expect("replace");
        corrupt_entry(&pl, "doc", 1);
        let config = HistoryConfig {
            hot_capacity: 10,
            max_history_depth: 100,
            group_timeout_ms: 0,
            data_dir: dir.path().to_path_buf(),
        };
        let mut mgr = UndoManager::load_or_new("doc".to_string(), config, Some(Arc::clone(&pl)), 7)
            .expect("load");

        let undone: Vec<String> = std::iter::from_fn(|| mgr.undo())
            .map(|ops| ops[0].inserted.clone())
            .collect();

        assert_eq!(undone, ["c"]);
    }

    #[test]
    fn pre_fingerprint_database_loads_history_fresh() {
        use crate::config::HistoryConfig;
        use crate::manager::UndoManager;

        let dir = TempDir::new().expect("create temp dir");
        {
            let db = Database::create(dir.path().join("history.redb")).expect("create db");
            let write_txn = db.begin_write().expect("txn");
            {
                let mut history = write_txn.open_table(HISTORY_TABLE).expect("history");
                let bytes = bincode::serialize(&make_group(0, "legacy")).expect("serialize");
                history
                    .insert(history_key("doc", 0).as_str(), bytes.as_slice())
                    .expect("insert group");
                let mut meta = write_txn.open_table(META_TABLE).expect("meta");
                let meta_bytes =
                    bincode::serialize(&DocumentMeta { next_seq: 1 }).expect("serialize");
                meta.insert("doc", meta_bytes.as_slice())
                    .expect("insert meta");
            }
            write_txn.commit().expect("commit");
        }
        let pl = PersistenceLayer::open(dir.path()).expect("open db");
        let config = HistoryConfig {
            hot_capacity: 10,
            max_history_depth: 100,
            group_timeout_ms: 0,
            data_dir: dir.path().to_path_buf(),
        };

        let mgr = UndoManager::load_or_new("doc".to_string(), config, Some(pl), 7).expect("load");

        assert!(!mgr.can_undo());
    }

    #[test]
    fn poisoned_lease_lock_still_leases_and_releases() {
        let (pl, _dir) = open_test_db();
        let poisoner = Arc::clone(&pl);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.leases.lock().expect("lock");
            panic!("poison the lease lock");
        })
        .join();
        assert!(pl.leases.is_poisoned());
        drop(pl.try_lease("doc"));

        let lease = pl.try_lease("doc");

        assert!(lease.is_some());
    }
}
