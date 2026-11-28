/// Configuration and utility functions for the history system.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum number of edit groups kept in the in-memory hot cache
/// before spilling to disk.
const DEFAULT_HOT_CAPACITY: usize = 500;

/// Maximum total number of edit groups per document (memory + disk).
/// Oldest groups are evicted when this limit is exceeded.
const DEFAULT_MAX_HISTORY_DEPTH: usize = 10_000;

/// Time window in milliseconds for grouping consecutive edits
/// into a single undo step.
const DEFAULT_GROUP_TIMEOUT_MS: u64 = 500;

/// Configuration for the history system.
#[derive(Debug, Clone)]
pub struct HistoryConfig {
    /// Max edit groups in the hot (in-memory) cache.
    pub hot_capacity: usize,
    /// Max total edit groups per document (memory + disk).
    pub max_history_depth: usize,
    /// Grouping timeout in milliseconds.
    pub group_timeout_ms: u64,
    /// Root directory for the persistence database.
    pub data_dir: PathBuf,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            hot_capacity: DEFAULT_HOT_CAPACITY,
            max_history_depth: DEFAULT_MAX_HISTORY_DEPTH,
            group_timeout_ms: DEFAULT_GROUP_TIMEOUT_MS,
            data_dir: resolve_data_dir(),
        }
    }
}

/// Resolves the data directory path.
///
/// Resolution order:
/// 1. `RUST_PAD_DATA_DIR` environment variable
/// 2. Platform-standard data directory (`dirs::data_dir() / rust-pad/`)
/// 3. Executable directory (fallback)
pub fn resolve_data_dir() -> PathBuf {
    rust_pad_config::paths::history_data_dir()
}

/// Generates a document ID for a file on disk.
///
/// `path-` followed by the 64-bit FNV-1a of the canonical path's text, so
/// the same file gets the same id in every session and build. A path that
/// can't be canonicalized (a file that doesn't exist) is hashed as given, so
/// `a/b` and `a\b` differ there. Paths that differ only in bytes that aren't
/// valid Unicode share an id. The id is persisted as the key of the stored
/// history: changing the hash or the prefix orphans every stored history.
pub fn doc_id_for_path(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    format!(
        "path-{:016x}",
        fnv1a_64([canonical.to_string_lossy().as_ref()])
    )
}

/// 64-bit FNV-1a offset basis.
const FNV1A_64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;

/// 64-bit FNV-1a prime.
const FNV1A_64_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Fingerprints document text, for checking that stored undo history
/// describes the text it is loaded for.
///
/// 64-bit FNV-1a over the UTF-8 bytes of `chunks` in order, so the same text
/// split into different chunks gives the same value. The value is persisted:
/// changing the algorithm would make every stored history read as
/// mismatched.
pub fn content_fingerprint<'a>(chunks: impl IntoIterator<Item = &'a str>) -> u64 {
    fnv1a_64(chunks)
}

/// 64-bit FNV-1a over the UTF-8 bytes of `chunks` in order. Both persisted
/// formats in this module, the content fingerprint and the document id, are
/// built on it.
fn fnv1a_64<'a>(chunks: impl IntoIterator<Item = &'a str>) -> u64 {
    let mut hash = FNV1A_64_OFFSET_BASIS;
    for chunk in chunks {
        for &byte in chunk.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A_64_PRIME);
        }
    }
    hash
}

/// Counter for generating unique unsaved document IDs within a session.
static UNSAVED_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generates a unique document ID for an unsaved (new) document.
pub fn generate_unsaved_id() -> String {
    let count = UNSAVED_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("unsaved-{count}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = HistoryConfig::default();
        assert_eq!(config.hot_capacity, 500);
        assert_eq!(config.max_history_depth, 10_000);
        assert_eq!(config.group_timeout_ms, 500);
    }

    #[test]
    fn test_generate_unsaved_ids_are_unique() {
        let id1 = generate_unsaved_id();
        let id2 = generate_unsaved_id();
        assert_ne!(id1, id2);
        assert!(id1.starts_with("unsaved-"));
        assert!(id2.starts_with("unsaved-"));
    }

    #[test]
    fn test_doc_id_for_path_consistent() {
        let path = PathBuf::from("test_file.txt");
        let id1 = doc_id_for_path(&path);
        let id2 = doc_id_for_path(&path);
        assert_eq!(id1, id2);
        assert!(id1.starts_with("path-"));
    }

    #[test]
    fn doc_id_for_path_is_the_pinned_fnv1a_of_the_path_text() {
        let id = doc_id_for_path(Path::new("rust-pad-no-such-dir/a.txt"));

        assert_eq!(id, "path-d9920a8832d7c963");
    }

    #[test]
    fn test_doc_id_for_different_paths_differ() {
        let id1 = doc_id_for_path(Path::new("file_a.txt"));
        let id2 = doc_id_for_path(Path::new("file_b.txt"));
        assert_ne!(id1, id2);
    }

    #[test]
    fn content_fingerprint_matches_published_fnv1a_64_vectors() {
        let answers = [
            content_fingerprint([""]),
            content_fingerprint(["a"]),
            content_fingerprint(["foobar"]),
        ];

        assert_eq!(
            answers,
            [0xcbf29ce484222325, 0xaf63dc4c8601ec8c, 0x85944171f73967e8]
        );
    }

    #[test]
    fn content_fingerprint_ignores_chunk_boundaries() {
        let chunked = content_fingerprint(["fo", "", "ob", "ar"]);

        assert_eq!(chunked, content_fingerprint(["foobar"]));
    }

    #[test]
    fn test_resolve_data_dir_with_env_var() {
        // Save and restore env var
        let original = std::env::var("RUST_PAD_DATA_DIR").ok();
        std::env::set_var("RUST_PAD_DATA_DIR", "/custom/path");
        let dir = resolve_data_dir();
        assert_eq!(dir, PathBuf::from("/custom/path"));
        match original {
            Some(val) => std::env::set_var("RUST_PAD_DATA_DIR", val),
            None => std::env::remove_var("RUST_PAD_DATA_DIR"),
        }
    }
}
