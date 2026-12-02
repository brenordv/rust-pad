//! A redb file backend whose syncs fall back to a plain `fsync` where the
//! file system refuses the full flush macOS asks for, and which fails the
//! open of a file the file system can't lock at all.

use std::fs::File;
use std::io;
use std::ops::Bound;
use std::path::Path;

use redb::backends::FileBackend;
use redb::{BackendError, Builder, Database, DatabaseError, StorageBackend};

use crate::file_sync::sync_to_disk;

/// Message of the error a whole-file try-lock returns when the file system
/// can't lock the file at all.
const NO_FILE_LOCKS: &str =
    "the file system can't lock the database file, so it isn't opened without a lock";

/// Opens (or creates) the redb database at `path`, stored through a
/// [`SyncFallbackBackend`] over the file opened as
/// [`open_owner_only`](crate::permissions::open_owner_only) does: a
/// missing file is created owner-only (0600) on Unix.
///
/// # Errors
///
/// Returns an I/O error if the file can't be opened, its handle cloned, or
/// the file locked at all, and otherwise the error redb's open returns,
/// including [`DatabaseError::DatabaseAlreadyOpen`] while another handle
/// holds the file.
pub(crate) fn create_with_sync_fallback(path: &Path) -> Result<Database, DatabaseError> {
    let file = crate::permissions::open_owner_only(path)?;
    let sync_handle = file.try_clone()?;
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();

    Builder::new().create_with_backend(SyncFallbackBackend {
        inner: FileBackend::new(file),
        sync_handle,
        name,
    })
}

/// A redb storage backend, [`FileBackend`] unless given another, whose syncs
/// go through [`sync_to_disk`], so they fall back to a plain `fsync` where
/// the file system refuses the full flush, and whose whole-file try-locks
/// fail rather than report that the file can't be locked at all.
#[derive(Debug)]
struct SyncFallbackBackend<B = FileBackend> {
    /// Stores the database and holds its locks.
    inner: B,
    /// A second handle on the file `inner` stores the database in, synced in
    /// its place.
    sync_handle: File,
    /// The database file's name, for logs.
    name: String,
}

// Every method except `sync_data` forwards to `inner`, the two try-locks
// through `refuse_lockless`. A method a later redb adds to `StorageBackend`
// has to be forwarded too: its default compiles, and the defaults of the lock
// methods let redb open the file without a lock.
impl<B: StorageBackend> StorageBackend for SyncFallbackBackend<B> {
    fn len(&self) -> Result<u64, BackendError> {
        self.inner.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> Result<(), BackendError> {
        self.inner.read(offset, out)
    }

    fn set_len(&self, len: u64) -> Result<(), BackendError> {
        self.inner.set_len(len)
    }

    fn sync_data(&self) -> Result<(), BackendError> {
        tracing::debug_span!("redb_sync", database = %self.name)
            .in_scope(|| sync_to_disk(&self.sync_handle))
            .map_err(BackendError::from)
    }

    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BackendError> {
        self.inner.write(offset, data)
    }

    fn close(&self) -> Result<(), BackendError> {
        self.inner.close()
    }

    fn try_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<bool, BackendError> {
        refuse_lockless((start, end), self.inner.try_lock_range(start, end))
    }

    fn try_lock_shared_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> Result<bool, BackendError> {
        refuse_lockless((start, end), self.inner.try_lock_shared_range(start, end))
    }

    fn lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<(), BackendError> {
        self.inner.lock_range(start, end)
    }

    fn lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<(), BackendError> {
        self.inner.lock_shared_range(start, end)
    }

    fn unlock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<(), BackendError> {
        self.inner.unlock_range(start, end)
    }

    fn query_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> Result<bool, BackendError> {
        self.inner.query_lock_range(start, end)
    }
}

/// `result`, the outcome of a try-lock over `range`, except that
/// `Unsupported` for a whole-file range becomes an I/O error of kind
/// `Other`.
fn refuse_lockless(
    range: (Bound<u64>, Bound<u64>),
    result: Result<bool, BackendError>,
) -> Result<bool, BackendError> {
    match result {
        // redb opens a database with no lock at all when even the whole-file
        // lock is unsupported, and it reads an I/O error of kind
        // `Unsupported` the same way, so the error carries another kind.
        Err(BackendError::Unsupported) if is_whole_file(range) => {
            Err(BackendError::Io(io::Error::other(NO_FILE_LOCKS)))
        }
        result => result,
    }
}

/// Whether `range` covers the whole file, in either form redb gives it:
/// unbounded at both ends, or from offset 0 with no end.
fn is_whole_file(range: (Bound<u64>, Bound<u64>)) -> bool {
    matches!(range.0, Bound::Unbounded | Bound::Included(0)) && matches!(range.1, Bound::Unbounded)
}

#[cfg(test)]
mod tests {
    use redb::backends::InMemoryBackend;
    use redb::{ReadableDatabase, ReadableTable, StorageError, TableDefinition};

    use super::*;

    const ROWS: TableDefinition<u64, u64> = TableDefinition::new("rows");

    #[test]
    fn create_with_sync_fallback_reopens_a_committed_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.redb");
        {
            let db = create_with_sync_fallback(&path).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut table = txn.open_table(ROWS).unwrap();
                table.insert(1_u64, 42_u64).unwrap();
            }
            txn.commit().unwrap();
        }

        let db = create_with_sync_fallback(&path).unwrap();

        let txn = db.begin_read().unwrap();
        let table = txn.open_table(ROWS).unwrap();
        let value = table.get(1_u64).unwrap().map(|guard| guard.value());
        assert_eq!(value, Some(42));
    }

    #[test]
    fn create_with_sync_fallback_refuses_a_file_another_handle_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.redb");
        let _first = create_with_sync_fallback(&path).unwrap();

        let second = create_with_sync_fallback(&path);

        assert!(matches!(second, Err(DatabaseError::DatabaseAlreadyOpen)));
    }

    #[cfg(unix)]
    #[test]
    fn create_with_sync_fallback_creates_an_owner_only_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.redb");

        let _db = create_with_sync_fallback(&path).unwrap();

        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn create_with_sync_fallback_frees_the_file_when_the_database_closes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.redb");
        let first = create_with_sync_fallback(&path).unwrap();
        let _outliving_read = first.begin_read().unwrap();
        drop(first);

        let second = create_with_sync_fallback(&path);

        assert!(second.is_ok());
    }

    #[test]
    fn create_with_backend_fails_the_open_when_the_storage_cannot_be_locked() {
        let dir = tempfile::tempdir().unwrap();
        let sync_handle = File::create(dir.path().join("sync.bin")).unwrap();
        let backend = SyncFallbackBackend {
            inner: InMemoryBackend::new(),
            sync_handle,
            name: "in-memory".to_string(),
        };

        let opened = Builder::new().create_with_backend(backend);

        assert!(matches!(
            opened,
            Err(DatabaseError::Storage(StorageError::Io(ref e))) if e.kind() == io::ErrorKind::Other
        ));
    }

    #[test]
    fn refuse_lockless_turns_an_unsupported_whole_file_lock_into_an_io_error() {
        let unbounded = refuse_lockless(
            (Bound::Unbounded, Bound::Unbounded),
            Err(BackendError::Unsupported),
        );
        let from_zero = refuse_lockless(
            (Bound::Included(0), Bound::Unbounded),
            Err(BackendError::Unsupported),
        );

        assert!(
            matches!(unbounded, Err(BackendError::Io(ref e)) if e.kind() == io::ErrorKind::Other)
        );
        assert!(
            matches!(from_zero, Err(BackendError::Io(ref e)) if e.kind() == io::ErrorKind::Other)
        );
    }

    #[test]
    fn refuse_lockless_keeps_an_unsupported_partial_range_lock() {
        let result = refuse_lockless(
            (Bound::Included(1), Bound::Excluded(64)),
            Err(BackendError::Unsupported),
        );

        assert!(matches!(result, Err(BackendError::Unsupported)));
    }

    #[test]
    fn refuse_lockless_keeps_a_whole_file_lock_outcome() {
        let whole_file = (Bound::Unbounded, Bound::Unbounded);

        let taken = refuse_lockless(whole_file, Ok(true));
        let held_elsewhere = refuse_lockless(whole_file, Ok(false));

        assert!(matches!(taken, Ok(true)));
        assert!(matches!(held_elsewhere, Ok(false)));
    }
}
