//! In-memory redb storage whose reads can be switched to fail.
//!
//! [`SharedMemoryStorage::open_database`] opens a [`Database`] with a zero-byte
//! page cache, so committed pages are read from the backend every time they
//! are needed and a failure switched on with
//! [`SharedMemoryStorage::fail_reads`] lands in the next call that touches
//! stored data. A write transaction's own uncommitted pages are not read
//! back from the backend.
//!
//! One injected read failure poisons that `Database`: every later access
//! fails until it is dropped. To read the data again, drop it, switch failures
//! off and open a fresh `Database` from the same storage; clones share the
//! bytes. The storage takes no locks, so at most one `Database` over it may be
//! open at a time.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use redb::backends::InMemoryBackend;
use redb::{BackendError, Builder, Database, StorageBackend};

/// Message carried by every injected read failure.
const INJECTED_READ_FAILURE: &str = "injected read failure";

/// A [`StorageBackend`] over shared in-memory bytes with a switch that makes
/// every read fail. Clones share both the bytes and the switch.
#[derive(Debug, Clone, Default)]
pub struct SharedMemoryStorage {
    inner: Arc<InMemoryBackend>,
    fail_reads: Arc<AtomicBool>,
}

impl SharedMemoryStorage {
    /// Creates empty storage with reads working.
    pub fn new() -> Self {
        Self::default()
    }

    /// Turns injected read failures on or off for this storage and every
    /// clone of it.
    pub fn fail_reads(&self, on: bool) {
        self.fail_reads.store(on, Ordering::SeqCst);
    }

    /// Opens (or creates) a database over this storage with a zero-byte page
    /// cache.
    ///
    /// # Errors
    ///
    /// Returns an error if redb cannot open the database, which includes any
    /// read made while failures are switched on.
    pub fn open_database(&self) -> Result<Database> {
        Builder::new()
            .set_cache_size(0)
            .create_with_backend(self.clone())
            .context("Failed to open the in-memory test database")
    }
}

impl StorageBackend for SharedMemoryStorage {
    fn len(&self) -> Result<u64, BackendError> {
        self.inner.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        if self.fail_reads.load(Ordering::SeqCst) {
            return Err(BackendError::Io(io::Error::other(INJECTED_READ_FAILURE)));
        }
        self.inner.read(offset, out)
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        self.inner.set_len(len)
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        self.inner.sync_data()
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        self.inner.write(offset, data)
    }

    fn close(&self) -> Result<(), BackendError> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redb::{ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};

    const PROBE_TABLE: TableDefinition<u64, u64> = TableDefinition::new("probe");

    fn database_with_rows(storage: &SharedMemoryStorage, keys: &[u64]) -> Database {
        let db = storage.open_database().unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut table = txn.open_table(PROBE_TABLE).unwrap();
            for key in keys {
                table.insert(*key, *key).unwrap();
            }
        }
        txn.commit().unwrap();
        db
    }

    #[test]
    fn write_txn_last_fails_when_reads_fail_after_open_table() {
        let storage = SharedMemoryStorage::new();
        let db = database_with_rows(&storage, &[1, 2, 3]);
        let txn = db.begin_write().unwrap();
        let table = txn.open_table(PROBE_TABLE).unwrap();

        storage.fail_reads(true);
        let result = table.last();

        assert!(result.is_err());
    }

    #[test]
    fn write_txn_range_next_fails_when_reads_fail_after_range() {
        let storage = SharedMemoryStorage::new();
        let db = database_with_rows(&storage, &[1, 2, 3]);
        let txn = db.begin_write().unwrap();
        let table = txn.open_table(PROBE_TABLE).unwrap();
        let mut range = table.range(0..u64::MAX).unwrap();

        storage.fail_reads(true);
        let first = range.next();

        assert!(matches!(first, Some(Err(_))));
    }

    #[test]
    fn fresh_database_reads_committed_rows_after_a_failure() {
        let storage = SharedMemoryStorage::new();
        {
            let db = database_with_rows(&storage, &[1, 2, 3]);
            let txn = db.begin_write().unwrap();
            let table = txn.open_table(PROBE_TABLE).unwrap();
            storage.fail_reads(true);
            assert!(table.last().is_err());
        }

        storage.fail_reads(false);
        let db = storage.open_database().unwrap();
        let txn = db.begin_read().unwrap();
        let table = txn.open_table(PROBE_TABLE).unwrap();

        assert_eq!(table.len().unwrap(), 3);
    }

    #[test]
    fn open_database_fails_while_reads_fail() {
        let storage = SharedMemoryStorage::new();
        drop(database_with_rows(&storage, &[1]));

        storage.fail_reads(true);

        assert!(storage.open_database().is_err());
    }
}
