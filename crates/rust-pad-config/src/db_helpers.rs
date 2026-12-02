//! Helper macros and utilities for common redb transaction patterns.
//!
//! Both `problem_log` and `session` repeat the same begin→open_table→
//! (operate)→commit boilerplate. These macros capture the pattern once.
//! The [`open_or_create_db`] function centralizes the directory creation,
//! database opening, and permission hardening shared by all store types.
//!
//! [`deserialize_record`] centralizes the hardened bincode-decode-or-warn
//! pattern used by every redb-backed store (`workspace`, `session`,
//! `view_state`). Keeping it in one place stops the OOM-bounding
//! `with_limit` chain from regressing at one site while remaining intact
//! at others.

use std::path::Path;

use anyhow::{Context, Result};
use bincode::Options;
#[cfg(all(unix, not(target_os = "macos")))]
use redb::{backends::FileBackend, Builder};
use redb::{Database, DatabaseError};
use serde::de::DeserializeOwned;

/// Creates parent directories (if needed), opens (or creates) the redb
/// database at `path`, and sets owner-only permissions on both the
/// directory and the database file.
///
/// `label` is a human-readable store name used in error messages
/// (e.g. `"problem-log"`, `"session"`).
pub(crate) fn open_or_create_db(path: &Path, label: &str) -> Result<Database> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create {label} directory: {}", parent.display())
            })?;
            crate::permissions::set_owner_only_dir_permissions(parent);
        }
    }

    let db = create_database(path)
        .with_context(|| format!("Failed to open {label} database: {}", path.display()))?;
    crate::permissions::set_owner_only_file_permissions(path);

    Ok(db)
}

/// Opens (or creates) the redb database at `path` with
/// [`Database::create`]: a missing or empty file gets a new database.
///
/// # Errors
///
/// Returns the error from `Database::create`, including
/// [`DatabaseError::DatabaseAlreadyOpen`] while another handle holds the
/// file.
#[cfg(not(unix))]
pub fn create_database(path: &Path) -> Result<Database, DatabaseError> {
    Database::create(path)
}

/// Opens (or creates) the redb database at `path` as [`Database::create`]
/// does: a missing or empty file gets a new database. A missing file is
/// created owner-only (0600).
///
/// # Errors
///
/// Returns an I/O error if the file can't be opened, and otherwise the
/// error redb's open returns, including
/// [`DatabaseError::DatabaseAlreadyOpen`] while another handle holds the
/// file.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn create_database(path: &Path) -> Result<Database, DatabaseError> {
    let file = crate::permissions::open_owner_only(path)?;
    Builder::new().create_with_backend(FileBackend::new(file))
}

/// Opens (or creates) the redb database at `path` as [`Database::create`]
/// does: a missing or empty file gets a new database. A missing file is
/// created owner-only (0600).
///
/// The database's syncs fall back to a plain `fsync` where the file system
/// refuses the full flush macOS asks for (an SMB share), so its commits
/// still work there.
///
/// # Errors
///
/// Returns an I/O error if the file can't be opened, its handle cloned, or
/// the file locked at all (the database isn't opened without a lock), and
/// otherwise the error redb's open returns, including
/// [`DatabaseError::DatabaseAlreadyOpen`] while another handle holds the
/// file.
#[cfg(target_os = "macos")]
pub fn create_database(path: &Path) -> Result<Database, DatabaseError> {
    crate::redb_sync_fallback::create_with_sync_fallback(path)
}

/// Returns `true` when `error` comes from opening a redb database that
/// another handle already holds open (another rust-pad process, usually).
pub fn is_held_elsewhere(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<redb::DatabaseError>(),
            Some(redb::DatabaseError::DatabaseAlreadyOpen)
        )
    })
}

/// Opens a read transaction and table, binding the table to `$table`.
///
/// The body block has access to the table and should return a `Result<T>`.
/// Any `?` inside the body propagates out of the enclosing function.
///
/// The body's value is bound to a local before the block ends. Access guards
/// borrow the table, and a temporary guard in the body's tail expression
/// would otherwise be dropped after the table it borrows.
///
/// # Example
/// ```ignore
/// let entries = read_table!(self.db, MY_TABLE, |table| {
///     let mut v = Vec::new();
///     for item in table.iter().context("iterate")? {
///         v.push(item?);
///     }
///     Ok(v)
/// })?;
/// ```
macro_rules! read_table {
    ($db:expr, $table_def:expr, |$table:ident| $body:block) => {{
        let __read_txn = $db
            .begin_read()
            .context("Failed to begin read transaction")?;
        let $table = __read_txn
            .open_table($table_def)
            .context("Failed to open table")?;
        let __result = $body;
        __result
    }};
}
pub(crate) use read_table;

/// Opens a write transaction and mutable table, executes the body, then commits.
///
/// The body block has access to a mutable table reference and should return
/// a `Result<T>`. If the body succeeds the transaction is committed; if it
/// fails (via `?`) the transaction is rolled back automatically.
///
/// # Example
/// ```ignore
/// write_table!(self.db, MY_TABLE, |table| {
///     table.insert(key, value).context("insert")?;
///     Ok(())
/// })?;
/// ```
macro_rules! write_table {
    ($db:expr, $table_def:expr, |$table:ident| $body:block) => {{
        let __write_txn = $db
            .begin_write()
            .context("Failed to begin write transaction")?;
        let __result;
        {
            let mut $table = __write_txn
                .open_table($table_def)
                .context("Failed to open table")?;
            __result = $body;
        }
        __write_txn
            .commit()
            .context("Failed to commit transaction")?;
        __result
    }};
}
pub(crate) use write_table;

/// Deserializes a bincode record using the hardened options chain that all
/// redb-backed stores share: fixed-int encoding, trailing-bytes tolerance,
/// and a size cap to bound memory use on corrupted/oversize input.
///
/// Returns `None` (with a `tracing::warn!`) on any decode failure,
/// including the size-cap rejection, so callers can fall back to a
/// default without bubbling corruption errors up to the UI layer.
///
/// `kind` is restricted to `&'static str` to enforce that the value can
/// never be user-controlled and reach a log sink as injectable text.
/// Callers that want per-instance context (e.g. a path or key) should
/// emit their own structured `tracing::debug!` separately rather than
/// formatting user data into the helper's warn line.
pub(crate) fn deserialize_record<T: DeserializeOwned>(
    bytes: &[u8],
    max_bytes: u64,
    kind: &'static str,
) -> Option<T> {
    match bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(max_bytes)
        .deserialize::<T>(bytes)
    {
        Ok(value) => Some(value),
        Err(e) => {
            tracing::warn!("Corrupted {kind} record (size={} bytes): {e}", bytes.len());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Helper: encode `value` with the same fixint options the helper
    // decodes with, so test inputs match the wire format every caller
    // uses in production.
    fn fixint_serialize<T: serde::Serialize>(value: &T) -> Vec<u8> {
        bincode::DefaultOptions::new()
            .with_fixint_encoding()
            .serialize(value)
            .expect("test serialize")
    }

    #[test]
    fn is_held_elsewhere_finds_database_already_open_under_context() {
        let error = anyhow::Error::new(redb::DatabaseError::DatabaseAlreadyOpen)
            .context("Failed to open problem-log database");

        assert!(is_held_elsewhere(&error));
    }

    #[test]
    fn is_held_elsewhere_is_false_for_other_errors() {
        let error = anyhow::anyhow!("disk full").context("Failed to open session database");

        assert!(!is_held_elsewhere(&error));
    }

    #[test]
    fn is_held_elsewhere_is_true_for_a_second_open_of_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("held.redb");
        let _first = open_or_create_db(&path, "test").unwrap();

        let second = open_or_create_db(&path, "test");

        assert!(is_held_elsewhere(&second.unwrap_err()));
    }

    #[test]
    fn deserialize_record_roundtrip_succeeds() {
        let bytes = fixint_serialize(&("hello".to_string(), 42u32));
        let decoded: Option<(String, u32)> = deserialize_record(&bytes, 1024, "test");
        assert_eq!(decoded, Some(("hello".to_string(), 42)));
    }

    // Guards the per-store OOM bound: if a future refactor drops
    // `with_limit`, a record declaring an absurd container length
    // would attempt a giant allocation instead of being rejected.
    // This test pins the limit-enforcement contract in a single
    // place so the regression surfaces here.
    //
    // bincode 1.3's `with_limit` enforces against the *declared*
    // length of size-prefixed containers (not the actual byte count
    // of the input), via `Bounded::add` invoked during `read_size`.
    // We exercise that by writing a wire payload whose 8-byte fixint
    // length prefix advertises a Vec of length 10_000 and asserting
    // it's rejected under a 100-byte limit.
    #[test]
    fn deserialize_record_rejects_oversize_payload() {
        let mut bytes = Vec::new();
        let declared_len: u64 = 10_000;
        bytes.extend_from_slice(&declared_len.to_le_bytes());
        // Padding bytes; bincode will reject on the size check
        // before reading them, so their content is irrelevant.
        bytes.extend_from_slice(&[0xABu8; 16]);

        let decoded: Option<Vec<u8>> = deserialize_record(&bytes, 100, "test");
        assert!(
            decoded.is_none(),
            "Vec declaring length 10_000 must be rejected under a 100-byte limit"
        );
    }

    // Companion: same wire shape, but the declared length fits within
    // the limit and the decode succeeds. That confirms the
    // oversize-rejection test isn't a false positive driven by some
    // other wire-format error.
    #[test]
    fn deserialize_record_accepts_small_declared_length() {
        let mut bytes = Vec::new();
        let declared_len: u64 = 4;
        bytes.extend_from_slice(&declared_len.to_le_bytes());
        bytes.extend_from_slice(&[0x01, 0x02, 0x03, 0x04]);

        let decoded: Option<Vec<u8>> = deserialize_record(&bytes, 1024, "test");
        assert_eq!(decoded, Some(vec![0x01, 0x02, 0x03, 0x04]));
    }

    #[test]
    fn deserialize_record_returns_none_on_garbage() {
        let garbage = [0xFFu8, 0xFF, 0xFF, 0xFF];
        let decoded: Option<(String, u32)> = deserialize_record(&garbage, 1024, "test");
        assert!(decoded.is_none());
    }

    #[cfg(unix)]
    mod owner_only_store_files {
        use std::os::unix::fs::PermissionsExt;

        use super::*;

        fn mode_of(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }

        #[test]
        fn create_database_creates_an_owner_only_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("new.redb");

            let _db = create_database(&path).unwrap();

            assert_eq!(mode_of(&path), 0o600);
        }

        #[test]
        fn open_or_create_db_makes_an_existing_looser_store_file_owner_only() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("existing.redb");
            drop(create_database(&path).unwrap());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

            let _db = open_or_create_db(&path, "test").unwrap();

            assert_eq!(mode_of(&path), 0o600);
        }
    }
}
