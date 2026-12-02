//! File I/O operations for documents.
//!
//! Handles opening files from disk (with encoding/line-ending detection),
//! saving documents back to disk, and managing persistent undo history.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use anyhow::{Context, Result};

use crate::buffer::TextBuffer;
use crate::encoding::{
    apply_line_ending, decode_bytes, detect_encoding, detect_line_ending, encode_string,
    normalize_line_endings,
};
use crate::history::{
    content_fingerprint, doc_id_for_path, HistoryConfig, PersistenceLayer, UndoManager,
};
use crate::indent::detect_indent;

use super::{Document, LineChangeState, ScrollbarDrag};

/// A change to a document's file on disk that the user hasn't answered yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalChange {
    /// Another program changed or replaced the file since the document last
    /// read or wrote it.
    Modified,
    /// Nothing has been at the document's path for a while: the file, or a
    /// folder on its path, is gone, or the drive or share holding it can't be
    /// reached.
    Deleted,
}

/// The outcome of a save into the file already at a document's path, which
/// never creates one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExistingSave {
    /// The file at the document's path now holds the document's text.
    Saved,
    /// Nothing is at the document's path, so nothing was written and the
    /// document is unchanged.
    Missing,
}

/// The outcome of creating a document's file at its path only when nothing
/// is there: the file was written, or what was found instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recreate {
    /// A new file at the document's path holds the document's text.
    Recreated,
    /// Something is at the path again; this is its modification time. Nothing
    /// was written.
    AlreadyThere(SystemTime),
    /// The path is a symbolic link to nothing. Nothing was written.
    DanglingLink,
    /// A folder on the path doesn't exist. Nothing was created.
    FolderMissing,
}

/// The permission bits of a Unix mode: read, write and execute for the
/// owner, the group and others. A mode's set-user-ID, set-group-ID and
/// sticky bits lie outside them.
#[cfg(unix)]
const PERMISSION_BITS: u32 = 0o777;

/// The mode a file is recreated with when no permission bits are on record
/// for it: read and write for the owner only.
#[cfg(unix)]
const OWNER_ONLY_MODE: u32 = 0o600;

/// Whether `error` says nothing is at the path it was about: the file, or a
/// folder on its path, doesn't exist.
pub fn file_is_gone(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// The permission bits of the file `metadata` describes.
#[cfg(unix)]
fn permission_bits(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & PERMISSION_BITS)
}

/// The permission bits of the file `metadata` describes: always `None`, as
/// Windows keeps no such bits.
#[cfg(not(unix))]
fn permission_bits(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// What is at `path`, where an exclusive create found an entry: a file (or
/// folder) with its modification time, or a symbolic link to nothing.
///
/// # Errors
///
/// Returns an error when the entry can't be checked (a link loop, a time
/// that can't be read).
fn entry_at(path: &Path) -> Result<Recreate> {
    match std::fs::metadata(path).and_then(|m| m.modified()) {
        Ok(time) => Ok(Recreate::AlreadyThere(time)),
        Err(e) if file_is_gone(&e) => Ok(Recreate::DanglingLink),
        Err(e) => {
            Err(anyhow::Error::from(e)
                .context(format!("couldn't check what is at {}", path.display())))
        }
    }
}

/// Validates that a file's size is within the given limit.
///
/// Returns the file size in bytes on success.
///
/// # Errors
///
/// Returns an error if the file metadata cannot be read or the file
/// exceeds `max_bytes`.
pub fn validate_file_size(path: &Path, max_bytes: u64) -> Result<u64> {
    let metadata = std::fs::metadata(path)
        .with_context(|| format!("failed to read file metadata: {}", path.display()))?;
    let size = metadata.len();
    if size > max_bytes {
        let size_mb = size as f64 / (1024.0 * 1024.0);
        let limit_mb = max_bytes as f64 / (1024.0 * 1024.0);
        anyhow::bail!(
            "File is too large ({size_mb:.1} MB). Maximum allowed size is {limit_mb:.0} MB. \
             Adjust 'max_file_size_mb' in the settings or config file to change this limit."
        );
    }
    Ok(size)
}

impl Document {
    /// Opens a document from a file path with in-memory-only history.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or decoded.
    pub fn open(path: &std::path::Path) -> Result<Self> {
        Self::open_internal(path, None)
    }

    /// Opens a document from a file path with persistent history.
    ///
    /// Loads existing undo history from disk if available.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read/decoded or history loading fails.
    pub fn open_with_persistence(
        path: &std::path::Path,
        persistence: Arc<PersistenceLayer>,
        config: &HistoryConfig,
    ) -> Result<Self> {
        Self::open_internal(path, Some((persistence, config)))
    }

    /// Creates a document from raw file bytes with encoding auto-detection.
    ///
    /// Handles encoding detection, decoding, line-ending normalization, and
    /// indent detection. Used by both synchronous file open and the async
    /// I/O path when file bytes arrive from a background thread.
    ///
    /// # Errors
    ///
    /// Returns an error if decoding fails or history loading fails.
    pub fn from_bytes(
        bytes: &[u8],
        path: &std::path::Path,
        persistence: Option<(Arc<PersistenceLayer>, &HistoryConfig)>,
    ) -> Result<Self> {
        let encoding = detect_encoding(bytes);
        let raw_text = decode_bytes(bytes, encoding)
            .with_context(|| format!("failed to decode file: {}", path.display()))?;

        let line_ending = detect_line_ending(&raw_text);
        let text = normalize_line_endings(&raw_text);
        let indent_style = detect_indent(&text);
        let buffer = TextBuffer::from(text.as_str());
        let line_count = buffer.len_lines().max(1);

        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_string());

        let history = match persistence {
            Some((pl, config)) => {
                // File name only: full paths carry the user's directory layout.
                let _span = tracing::info_span!("history", file = %title).entered();
                let doc_id = doc_id_for_path(path);
                let fingerprint = content_fingerprint([text.as_str()]);
                UndoManager::load_or_new(doc_id, config.clone(), Some(pl), fingerprint)
                    .context("failed to load undo history")?
            }
            None => UndoManager::in_memory(),
        };

        let mut doc = Self {
            id: super::next_document_id(),
            buffer,
            cursor: crate::cursor::Cursor::new(),
            secondary_cursors: Vec::new(),
            history,
            file_path: Some(path.to_path_buf()),
            encoding,
            line_ending,
            indent_style,
            modified: false,
            title,
            line_changes: vec![LineChangeState::Unchanged; line_count],
            scroll_y: 0.0,
            scroll_x: 0.0,
            cursor_activity_time: 0.0,
            scrollbar_drag: ScrollbarDrag::None,
            scroll_origin: crate::document::ScrollOrigin::None,
            session_id: None,
            scroll_to_cursor: false,
            last_saved_at: None,
            live_monitoring: false,
            last_known_mtime: None,
            last_known_mode: None,
            last_self_write: None,
            external_change: None,
            content_version: 0,
            cached_max_line_chars: None,
            cached_occurrences: None,
            render_cache: None,
            pinned: false,
            tab_color: None,
            zoom_level: 1.0,
        };
        doc.record_file_state(path);
        Ok(doc)
    }

    /// Internal open shared by `open()` and `open_with_persistence()`.
    fn open_internal(
        path: &std::path::Path,
        persistence: Option<(Arc<PersistenceLayer>, &HistoryConfig)>,
    ) -> Result<Self> {
        let bytes = std::fs::read(path)
            .with_context(|| format!("failed to read file: {}", path.display()))?;
        Self::from_bytes(&bytes, path, persistence)
    }

    /// Saves the document to its file path.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save(&mut self) -> Result<()> {
        let path = self
            .file_path
            .as_ref()
            .context("no file path set for this document")?
            .clone();
        self.save_to(&path)
    }

    /// Saves the document to a specific path.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be written.
    pub fn save_to(&mut self, path: &std::path::Path) -> Result<()> {
        let text = self.buffer.to_string();
        let with_endings = apply_line_ending(&text, self.line_ending);
        let bytes = encode_string(&with_endings, self.encoding)
            .context("failed to encode document for saving")?;

        std::fs::write(path, &bytes)
            .with_context(|| format!("failed to write file: {}", path.display()))?;
        self.record_save(path);
        Ok(())
    }

    /// Saves the document into the file already at its path, never creating
    /// one: the file is opened for writing without being created, truncated,
    /// and written through the same handle.
    ///
    /// # Errors
    ///
    /// Returns an error if the document has no path, its text can't be
    /// encoded, or the file can't be opened or written. Nothing at the path is
    /// [`ExistingSave::Missing`], not an error.
    pub fn save_existing(&mut self) -> Result<ExistingSave> {
        let path = self
            .file_path
            .clone()
            .context("no file path set for this document")?;
        let bytes = self.encode_for_save()?;
        let mut file = match OpenOptions::new().write(true).open(&path) {
            Ok(file) => file,
            Err(e) if file_is_gone(&e) => return Ok(ExistingSave::Missing),
            Err(e) => {
                return Err(anyhow::Error::from(e)
                    .context(format!("failed to write file: {}", path.display())))
            }
        };
        file.set_len(0)
            .and_then(|()| file.write_all(&bytes))
            .with_context(|| format!("failed to write file: {}", path.display()))?;
        // Windows settles the file's time when the writing handle closes.
        drop(file);
        self.record_save(&path);
        Ok(ExistingSave::Saved)
    }

    /// Creates the document's file at its path from `bytes`, the document's
    /// encoded text, only when nothing at all is at the path: it never writes
    /// over an entry, never through a symbolic link, and never creates a
    /// folder. On Unix the new file gets the permission bits recorded in
    /// [`Self::last_known_mode`] (less what the process umask clears), or
    /// owner-only (0600) when none are recorded.
    ///
    /// # Errors
    ///
    /// Returns an error if the document has no path, the file can't be
    /// created, the entry at the path can't be checked, or the write fails
    /// after the file was created. In that last case the document keeps its
    /// text unsaved and takes the time of the file left at the path.
    pub fn recreate(&mut self, bytes: &[u8]) -> Result<Recreate> {
        self.recreate_with(bytes, |file, bytes| file.write_all(bytes))
    }

    /// [`Self::recreate`], with `write` writing the bytes into the new file.
    fn recreate_with(
        &mut self,
        bytes: &[u8],
        write: impl FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
    ) -> Result<Recreate> {
        let path = self
            .file_path
            .clone()
            .context("no file path set for this document")?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        let mode = self.last_known_mode.unwrap_or(OWNER_ONLY_MODE);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = match options.open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => return entry_at(&path),
            Err(e) if file_is_gone(&e) => return Ok(Recreate::FolderMissing),
            Err(e) => {
                return Err(anyhow::Error::from(e)
                    .context(format!("failed to create file: {}", path.display())))
            }
        };
        // The mode is the one passed to the create, before the umask.
        #[cfg(unix)]
        tracing::debug!(
            file = %self.title,
            requested_mode = %format!("{mode:04o}"),
            recorded = self.last_known_mode.is_some(),
            "Created the file with its permission bits"
        );
        let written = write(&mut file, bytes);
        drop(file);
        if let Err(e) = written {
            // The file at the path is the one this call created, holding part
            // of the text at most: its time and bits are the document's own,
            // and the document's text is unsaved. A time that can't be read
            // leaves no baseline.
            self.record_file_state(&path);
            self.last_self_write = Some(Instant::now());
            self.modified = true;
            self.external_change = None;
            return Err(anyhow::Error::from(e).context(format!(
                "failed to write file: {}; the file there may be incomplete, and the document keeps \
                 its text unsaved",
                path.display()
            )));
        }
        self.record_save(&path);
        Ok(Recreate::Recreated)
    }

    /// Records a write of the document's text to `path` that just finished,
    /// with its handle closed: the document reads as saved there, and a
    /// pending Deleted question is answered, since the file is back.
    fn record_save(&mut self, path: &Path) {
        self.file_path = Some(path.to_path_buf());
        self.title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_string());
        self.modified = false;
        self.last_saved_at = Some(chrono::Local::now());
        self.record_file_state(path);
        self.last_self_write = Some(Instant::now());
        for change in &mut self.line_changes {
            if *change == LineChangeState::Modified {
                *change = LineChangeState::Saved;
            }
        }
        self.answer_deleted_question();
    }

    /// Records the modification time and permission bits of the file at
    /// `path` in [`Self::last_known_mtime`] and [`Self::last_known_mode`],
    /// each `None` when it can't be read.
    pub fn record_file_state(&mut self, path: &Path) {
        let metadata = std::fs::metadata(path).ok();
        self.last_known_mtime = metadata.as_ref().and_then(|m| m.modified().ok());
        self.last_known_mode = metadata.as_ref().and_then(permission_bits);
    }

    /// Clears a pending Deleted question, which a write to the document's
    /// path answers. A Modified question stays for the user.
    fn answer_deleted_question(&mut self) {
        match self.external_change {
            Some(ExternalChange::Deleted) => self.external_change = None,
            Some(ExternalChange::Modified) | None => {}
        }
    }

    /// Encodes the document content for saving: applies line endings and
    /// encodes to bytes.
    ///
    /// Use this to prepare content for a background save via the I/O worker.
    ///
    /// # Errors
    ///
    /// Returns an error if encoding fails.
    pub fn encode_for_save(&self) -> Result<Vec<u8>> {
        let text = self.buffer.to_string();
        let with_endings = apply_line_ending(&text, self.line_ending);
        encode_string(&with_endings, self.encoding).context("failed to encode document for saving")
    }

    /// Updates document state after a successful background save.
    ///
    /// Only clears the modified flag if the document has not been edited since
    /// the save was initiated (detected via `saved_version` matching the
    /// current `content_version`).
    pub fn mark_saved(&mut self, path: &std::path::Path, saved_version: u64) {
        self.file_path = Some(path.to_path_buf());
        self.title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled".to_string());
        self.last_saved_at = Some(chrono::Local::now());
        self.record_file_state(path);
        self.last_self_write = Some(Instant::now());
        self.answer_deleted_question();

        if self.content_version == saved_version {
            self.modified = false;
            for change in &mut self.line_changes {
                if *change == LineChangeState::Modified {
                    *change = LineChangeState::Saved;
                }
            }
        }
    }

    /// Reloads the document from disk, preserving metadata like live_monitoring.
    ///
    /// Used by live file monitoring to pick up external changes.
    /// When `max_file_size_bytes` is `Some`, the file size is validated
    /// before reading to prevent out-of-memory conditions.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read, decoded, or exceeds
    /// the size limit.
    pub fn reload_from_disk(&mut self, max_file_size_bytes: Option<u64>) -> Result<()> {
        let path = self
            .file_path
            .as_ref()
            .context("no file path set for reload")?
            .clone();

        if let Some(max_bytes) = max_file_size_bytes {
            validate_file_size(&path, max_bytes)?;
        }

        let bytes =
            std::fs::read(&path).with_context(|| format!("failed to read: {}", path.display()))?;
        let encoding = detect_encoding(&bytes);
        let raw_text = decode_bytes(&bytes, encoding)
            .with_context(|| format!("failed to decode: {}", path.display()))?;
        let line_ending = detect_line_ending(&raw_text);
        let text = normalize_line_endings(&raw_text);

        // Undo history describes the text being replaced, not the reloaded one.
        self.history.reset();
        self.buffer = TextBuffer::from(text.as_str());
        self.encoding = encoding;
        self.line_ending = line_ending;
        self.modified = false;
        self.record_file_state(&path);
        self.sync_line_changes();
        self.bump_version();

        Ok(())
    }

    /// Flushes the undo history to disk, recorded against a fingerprint of
    /// the current text.
    ///
    /// No-op if using in-memory-only history.
    ///
    /// # Errors
    ///
    /// Returns an error if the disk write fails.
    pub fn flush_history(&mut self) -> Result<()> {
        self.history
            .flush(|| content_fingerprint(self.buffer.rope().chunks()))
    }

    /// Deletes all persisted undo history for this document.
    ///
    /// Called when a tab is explicitly closed.
    ///
    /// # Errors
    ///
    /// Returns an error if disk cleanup fails.
    pub fn delete_history(&mut self) -> Result<()> {
        self.history.delete_history()
    }

    /// Returns the document's history identifier.
    pub fn doc_id(&self) -> &str {
        self.history.doc_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoding::{LineEnding, TextEncoding};

    // ── from_bytes ─────────────────────────────────────────────────────

    #[test]
    fn test_from_bytes_utf8() {
        let content = "hello world";
        let bytes = content.as_bytes();
        let path = std::path::Path::new("test.txt");
        let doc = Document::from_bytes(bytes, path, None).unwrap();

        assert_eq!(doc.buffer.to_string(), "hello world");
        assert_eq!(doc.encoding, TextEncoding::Ascii);
        assert_eq!(doc.title, "test.txt");
        assert_eq!(doc.file_path.as_deref(), Some(path));
        assert!(!doc.modified);
    }

    #[test]
    fn test_from_bytes_detects_crlf() {
        let content = "line1\r\nline2\r\n";
        let bytes = content.as_bytes();
        let doc = Document::from_bytes(bytes, std::path::Path::new("f.txt"), None).unwrap();

        assert_eq!(doc.line_ending, LineEnding::CrLf);
        // Internal buffer normalizes to LF
        assert_eq!(doc.buffer.to_string(), "line1\nline2\n");
    }

    #[test]
    fn test_from_bytes_utf8_bom() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice("hello".as_bytes());
        let doc = Document::from_bytes(&bytes, std::path::Path::new("bom.txt"), None).unwrap();

        assert_eq!(doc.encoding, TextEncoding::Utf8Bom);
        assert_eq!(doc.buffer.to_string(), "hello");
    }

    #[test]
    fn test_from_bytes_equivalent_to_open() {
        let dir = std::env::temp_dir().join("rust_pad_test_from_bytes_equiv");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.txt");
        std::fs::write(&path, "hello\nworld").unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let doc_from_bytes = Document::from_bytes(&bytes, &path, None).unwrap();
        let doc_from_open = Document::open(&path).unwrap();

        assert_eq!(
            doc_from_bytes.buffer.to_string(),
            doc_from_open.buffer.to_string()
        );
        assert_eq!(doc_from_bytes.encoding, doc_from_open.encoding);
        assert_eq!(doc_from_bytes.line_ending, doc_from_open.line_ending);
        assert_eq!(doc_from_bytes.title, doc_from_open.title);

        std::fs::remove_dir_all(&dir).ok();
    }

    // ── encode_for_save ────────────────────────────────────────────────

    #[test]
    fn test_encode_for_save_utf8() {
        let mut doc = Document::new();
        doc.insert_text("hello");
        doc.encoding = TextEncoding::Utf8;

        let bytes = doc.encode_for_save().unwrap();
        assert_eq!(bytes, b"hello");
    }

    #[test]
    fn test_new_document_saves_without_bom() {
        // Regression: a freshly created document must save as UTF-8 with no BOM.
        // Some Windows tooling (e.g. PowerShell's `>`/`Out-File`) writes a BOM
        // by default; rust-pad must not add one of its own to new files.
        let doc_encoding = Document::new().encoding;
        assert_eq!(
            doc_encoding,
            TextEncoding::Utf8,
            "new documents should default to BOM-less UTF-8"
        );

        let mut doc = Document::new();
        doc.insert_text("#!/bin/bash\necho hi\n");
        let bytes = doc.encode_for_save().unwrap();

        assert!(
            !bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
            "new document was saved with a UTF-8 BOM: {:x?}",
            &bytes[..bytes.len().min(3)]
        );
    }

    #[test]
    fn test_encode_for_save_applies_crlf() {
        let mut doc = Document::new();
        doc.insert_text("a\nb");
        doc.line_ending = LineEnding::CrLf;

        let bytes = doc.encode_for_save().unwrap();
        assert_eq!(bytes, b"a\r\nb");
    }

    #[test]
    fn test_encode_for_save_utf16le() {
        let mut doc = Document::new();
        doc.insert_text("A");
        doc.encoding = TextEncoding::Utf16Le;

        let bytes = doc.encode_for_save().unwrap();
        // UTF-16 LE BOM + 'A' in UTF-16 LE
        assert_eq!(&bytes[..2], &[0xFF, 0xFE]); // BOM
        assert_eq!(&bytes[2..4], &[0x41, 0x00]); // 'A'
    }

    // ── mark_saved ─────────────────────────────────────────────────────

    #[test]
    fn test_mark_saved_clears_modified_when_version_matches() {
        let mut doc = Document::new();
        doc.insert_text("hello");
        assert!(doc.modified);
        let version = doc.content_version;

        let path = std::path::Path::new("saved.txt");
        doc.mark_saved(path, version);

        assert!(!doc.modified);
        assert_eq!(doc.file_path.as_deref(), Some(path));
        assert_eq!(doc.title, "saved.txt");
        assert!(doc.last_saved_at.is_some());
    }

    #[test]
    fn test_mark_saved_keeps_modified_when_version_differs() {
        let mut doc = Document::new();
        doc.insert_text("hello");
        let old_version = doc.content_version;

        // Simulate further edits
        doc.insert_text(" world");
        assert_ne!(doc.content_version, old_version);

        let path = std::path::Path::new("saved.txt");
        doc.mark_saved(path, old_version);

        // modified should stay true because version changed
        assert!(doc.modified);
        // But path/title/timestamp should still be updated
        assert_eq!(doc.file_path.as_deref(), Some(path));
        assert_eq!(doc.title, "saved.txt");
        assert!(doc.last_saved_at.is_some());
    }

    #[test]
    fn test_mark_saved_updates_line_changes() {
        let mut doc = Document::new();
        doc.insert_text("line1\nline2");
        let version = doc.content_version;

        // Verify some lines are marked as Modified
        let has_modified = doc.line_changes.contains(&LineChangeState::Modified);
        assert!(has_modified);

        doc.mark_saved(std::path::Path::new("f.txt"), version);

        // After save, Modified -> Saved
        let has_modified = doc.line_changes.contains(&LineChangeState::Modified);
        assert!(!has_modified);
        let has_saved = doc.line_changes.contains(&LineChangeState::Saved);
        assert!(has_saved);
    }

    // ── save round-trip ────────────────────────────────────────────────

    #[test]
    fn test_encode_then_from_bytes_roundtrip() {
        let mut doc = Document::new();
        doc.insert_text("hello\nworld");
        doc.encoding = TextEncoding::Utf8;
        doc.line_ending = LineEnding::Lf;

        let bytes = doc.encode_for_save().unwrap();
        let path = std::path::Path::new("round.txt");
        let restored = Document::from_bytes(&bytes, path, None).unwrap();

        assert_eq!(restored.buffer.to_string(), doc.buffer.to_string());
    }

    #[test]
    fn test_encode_then_from_bytes_crlf_roundtrip() {
        let mut doc = Document::new();
        doc.insert_text("hello\nworld");
        doc.encoding = TextEncoding::Utf8;
        doc.line_ending = LineEnding::CrLf;

        let bytes = doc.encode_for_save().unwrap();
        let path = std::path::Path::new("round.txt");
        let restored = Document::from_bytes(&bytes, path, None).unwrap();

        assert_eq!(restored.buffer.to_string(), "hello\nworld");
        assert_eq!(restored.line_ending, LineEnding::CrLf);
    }

    // ── validate_file_size ────────────────────────────────────────────

    #[test]
    fn test_validate_file_size_within_limit() {
        let dir = std::env::temp_dir().join("rust_pad_test_validate_size");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("small.txt");
        std::fs::write(&path, "hello").unwrap();

        let size = validate_file_size(&path, 1024).unwrap();
        assert_eq!(size, 5);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_validate_file_size_exceeds_limit() {
        let dir = std::env::temp_dir().join("rust_pad_test_validate_size_big");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.txt");
        std::fs::write(&path, "x".repeat(1024)).unwrap();

        let result = validate_file_size(&path, 100);
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(msg.contains("too large"), "Got: {msg}");
        assert!(msg.contains("max_file_size_mb"), "Got: {msg}");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_validate_file_size_exact_limit() {
        let dir = std::env::temp_dir().join("rust_pad_test_validate_exact");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("exact.txt");
        let content = "x".repeat(100);
        std::fs::write(&path, &content).unwrap();

        // Exactly at limit should be OK
        let size = validate_file_size(&path, 100).unwrap();
        assert_eq!(size, 100);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_validate_file_size_nonexistent() {
        let result = validate_file_size(std::path::Path::new("/nonexistent/file"), 1024);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("metadata"));
    }

    #[test]
    fn test_reload_from_disk_respects_size_limit() {
        let dir = std::env::temp_dir().join("rust_pad_test_reload_size");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("size_test.txt");
        std::fs::write(&path, "small").unwrap();

        let mut doc = Document::open(&path).unwrap();

        // Rewrite with larger content
        std::fs::write(&path, "x".repeat(1000)).unwrap();

        // Reload with a limit smaller than the new content
        let result = doc.reload_from_disk(Some(100));
        assert!(result.is_err());
        // Original content should be preserved
        assert_eq!(doc.buffer.to_string(), "small");

        std::fs::remove_dir_all(&dir).ok();
    }

    // ── persisted undo history ─────────────────────────────────────────

    /// Opens a history database in `dir` with an explicit config, so tests
    /// never read the environment or platform data directories.
    fn history_store(dir: &Path) -> (Arc<PersistenceLayer>, HistoryConfig) {
        let config = HistoryConfig {
            hot_capacity: 50,
            max_history_depth: 500,
            group_timeout_ms: 500,
            data_dir: dir.to_path_buf(),
        };
        (PersistenceLayer::open(dir).unwrap(), config)
    }

    fn open_persistent(
        path: &Path,
        pl: &Arc<PersistenceLayer>,
        config: &HistoryConfig,
    ) -> Document {
        Document::open_with_persistence(path, Arc::clone(pl), config).unwrap()
    }

    #[test]
    fn reopened_file_with_new_content_ignores_old_undo_history() {
        let files = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (pl, config) = history_store(data.path());
        let path = files.path().join("notes.md");
        std::fs::write(&path, "hello").unwrap();
        let mut doc = open_persistent(&path, &pl, &config);
        doc.insert_text("X");
        doc.flush_history().unwrap();
        drop(doc);
        std::fs::write(&path, "unrelated").unwrap();

        let mut reopened = open_persistent(&path, &pl, &config);
        reopened.undo();

        assert_eq!(reopened.buffer.to_string(), "unrelated");
    }

    #[test]
    fn file_created_at_renamed_files_old_path_ignores_its_history() {
        let files = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (pl, config) = history_store(data.path());
        let old_path = files.path().join("notes.md");
        std::fs::write(&old_path, "draft").unwrap();
        let mut doc = open_persistent(&old_path, &pl, &config);
        doc.insert_text("A");
        doc.save().unwrap();
        doc.flush_history().unwrap();
        let new_path = files.path().join("ideas.md");
        std::fs::rename(&old_path, &new_path).unwrap();
        doc.file_path = Some(new_path);
        doc.history.force_group_break();
        doc.insert_text("B");
        doc.flush_history().unwrap();
        drop(doc);
        std::fs::write(&old_path, "fresh").unwrap();

        let mut newcomer = open_persistent(&old_path, &pl, &config);
        newcomer.undo();

        assert_eq!(newcomer.buffer.to_string(), "fresh");
    }

    #[test]
    fn undone_edit_is_not_undoable_after_reopen() {
        let files = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (pl, config) = history_store(data.path());
        let path = files.path().join("notes.md");
        std::fs::write(&path, "abc").unwrap();
        let mut doc = open_persistent(&path, &pl, &config);
        doc.insert_text("1");
        doc.history.force_group_break();
        doc.insert_text("2");
        doc.flush_history().unwrap();
        doc.undo();
        doc.save().unwrap();
        doc.flush_history().unwrap();
        drop(doc);

        let mut reopened = open_persistent(&path, &pl, &config);
        reopened.undo();
        reopened.undo();

        assert_eq!(reopened.buffer.to_string(), "abc");
    }

    #[test]
    fn reload_from_disk_discards_undo_history() {
        let files = tempfile::tempdir().unwrap();
        let path = files.path().join("notes.md");
        std::fs::write(&path, "one").unwrap();
        let mut doc = Document::open(&path).unwrap();
        doc.insert_text("X");
        std::fs::write(&path, "two").unwrap();
        doc.reload_from_disk(None).unwrap();

        doc.undo();

        assert_eq!(doc.buffer.to_string(), "two");
    }

    // ── saves into an existing file, and recreating a missing one ─────

    /// Writes "on disk" to `name` in `dir`, opens it, and types "edited " at
    /// its start.
    fn edited_document(dir: &Path, name: &str) -> (Document, std::path::PathBuf) {
        let path = dir.join(name);
        std::fs::write(&path, "on disk").unwrap();
        let mut doc = Document::open(&path).unwrap();
        doc.insert_text("edited ");
        (doc, path)
    }

    fn encoded(doc: &Document) -> Vec<u8> {
        doc.encode_for_save().unwrap()
    }

    #[test]
    fn save_existing_writes_the_file_and_marks_the_document_saved() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "existing.txt");

        let outcome = doc.save_existing().unwrap();

        assert_eq!(outcome, ExistingSave::Saved);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited on disk");
        assert!(!doc.modified);
        assert_eq!(
            doc.last_known_mtime,
            Some(std::fs::metadata(&path).unwrap().modified().unwrap())
        );
    }

    #[test]
    fn save_existing_leaves_a_deleted_file_missing() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "deleted.txt");
        let baseline = doc.last_known_mtime;
        std::fs::remove_file(&path).unwrap();

        let outcome = doc.save_existing().unwrap();

        assert_eq!(outcome, ExistingSave::Missing);
        assert!(!path.exists());
        assert!(doc.modified);
        assert_eq!(doc.file_path.as_deref(), Some(path.as_path()));
        assert_eq!(doc.last_known_mtime, baseline);
    }

    #[test]
    fn recreate_writes_the_text_to_a_missing_file_and_answers_the_question() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "recreate.txt");
        std::fs::remove_file(&path).unwrap();
        doc.external_change = Some(ExternalChange::Deleted);
        let bytes = encoded(&doc);

        let outcome = doc.recreate(&bytes).unwrap();

        assert_eq!(outcome, Recreate::Recreated);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited on disk");
        assert!(!doc.modified);
        assert_eq!(doc.external_change, None);
    }

    #[test]
    fn recreate_leaves_a_file_that_came_back_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "came-back.txt");
        std::fs::write(&path, "another program").unwrap();
        let on_disk = std::fs::metadata(&path).unwrap().modified().unwrap();
        doc.external_change = Some(ExternalChange::Deleted);
        let bytes = encoded(&doc);

        let outcome = doc.recreate(&bytes).unwrap();

        assert_eq!(outcome, Recreate::AlreadyThere(on_disk));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "another program");
        assert!(doc.modified);
    }

    #[test]
    fn recreate_makes_no_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("gone");
        std::fs::create_dir(&folder).unwrap();
        let (mut doc, _path) = edited_document(&folder, "in-gone.txt");
        std::fs::remove_dir_all(&folder).unwrap();
        doc.external_change = Some(ExternalChange::Deleted);
        let bytes = encoded(&doc);

        let outcome = doc.recreate(&bytes).unwrap();

        assert_eq!(outcome, Recreate::FolderMissing);
        assert!(!folder.exists());
        assert_eq!(doc.external_change, Some(ExternalChange::Deleted));
    }

    #[cfg(unix)]
    #[test]
    fn recreate_refuses_a_dangling_symlink_at_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "linked.txt");
        std::fs::remove_file(&path).unwrap();
        let target = dir.path().join("target.txt");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        let bytes = encoded(&doc);

        let outcome = doc.recreate(&bytes).unwrap();

        assert_eq!(outcome, Recreate::DanglingLink);
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn recreate_reports_a_link_loop_as_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "loop.txt");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&path, &path).unwrap();
        let bytes = encoded(&doc);

        let error = doc.recreate(&bytes).unwrap_err();

        assert!(format!("{error:#}").contains("couldn't check what is at"));
        assert!(doc.modified);
    }

    #[test]
    fn recreate_that_fails_after_creating_the_file_leaves_it_unsaved_with_the_files_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "partial.txt");
        std::fs::remove_file(&path).unwrap();
        doc.modified = false;
        doc.external_change = Some(ExternalChange::Deleted);
        let bytes = encoded(&doc);

        let error = doc
            .recreate_with(&bytes, |_, _| {
                Err(std::io::Error::new(ErrorKind::StorageFull, "disk full"))
            })
            .unwrap_err();

        assert!(format!("{error:#}").contains("may be incomplete"));
        assert!(path.exists());
        assert!(doc.modified);
        assert_eq!(doc.external_change, None);
        assert!(doc.last_self_write.is_some());
        assert_eq!(
            doc.last_known_mtime,
            Some(std::fs::metadata(&path).unwrap().modified().unwrap())
        );
    }

    #[test]
    fn save_to_answers_a_deleted_question() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "save-to.txt");
        std::fs::remove_file(&path).unwrap();
        doc.external_change = Some(ExternalChange::Deleted);

        doc.save_to(&path).unwrap();

        assert_eq!(doc.external_change, None);
    }

    #[test]
    fn mark_saved_answers_a_deleted_question() {
        let mut doc = Document::new();
        doc.insert_text("text");
        doc.external_change = Some(ExternalChange::Deleted);
        let version = doc.content_version;

        doc.mark_saved(Path::new("marked.txt"), version);

        assert_eq!(doc.external_change, None);
    }

    #[test]
    fn a_save_leaves_a_modified_question_open() {
        let dir = tempfile::tempdir().unwrap();
        let (mut doc, path) = edited_document(dir.path(), "modified-question.txt");
        doc.external_change = Some(ExternalChange::Modified);

        doc.save_to(&path).unwrap();

        assert_eq!(doc.external_change, Some(ExternalChange::Modified));
    }

    #[test]
    fn file_is_gone_is_true_only_for_not_found_and_not_a_directory() {
        let gone = [ErrorKind::NotFound, ErrorKind::NotADirectory];
        let not_gone = [
            ErrorKind::PermissionDenied,
            ErrorKind::TimedOut,
            ErrorKind::StaleNetworkFileHandle,
            ErrorKind::Other,
        ];

        let gone_verdicts = gone.map(|kind| file_is_gone(&std::io::Error::from(kind)));
        let not_gone_verdicts = not_gone.map(|kind| file_is_gone(&std::io::Error::from(kind)));

        assert_eq!(gone_verdicts, [true, true]);
        assert_eq!(not_gone_verdicts, [false, false, false, false]);
    }

    #[test]
    fn reopened_crlf_file_with_same_content_keeps_undo_history() {
        let files = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (pl, config) = history_store(data.path());
        let path = files.path().join("notes.md");
        std::fs::write(&path, "a\r\nb").unwrap();
        let mut doc = open_persistent(&path, &pl, &config);
        doc.insert_text("X");
        doc.save().unwrap();
        doc.flush_history().unwrap();
        drop(doc);

        let mut reopened = open_persistent(&path, &pl, &config);
        reopened.undo();

        assert_eq!(reopened.buffer.to_string(), "a\nb");
    }

    // ── permission bits recorded for Keep ──────────────────────────────

    #[cfg(unix)]
    mod recorded_permission_bits {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        use super::*;

        fn mode_of(path: &Path) -> u32 {
            std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
        }

        fn set_mode(path: &Path, mode: u32) {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }

        /// Writes "on disk" to `name` in `dir` and gives it exactly `mode`.
        fn file_with_mode(dir: &Path, name: &str, mode: u32) -> std::path::PathBuf {
            let path = dir.join(name);
            std::fs::write(&path, "on disk").unwrap();
            set_mode(&path, mode);
            path
        }

        #[test]
        fn recreate_creates_the_file_as_a_create_with_the_recorded_bits_would() {
            let dir = tempfile::tempdir().unwrap();
            let path = file_with_mode(dir.path(), "group.txt", 0o660);
            let mut doc = Document::open(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let reference = dir.path().join("reference.txt");
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o660)
                .open(&reference)
                .unwrap();
            let bytes = doc.encode_for_save().unwrap();

            let outcome = doc.recreate(&bytes).unwrap();

            assert_eq!(outcome, Recreate::Recreated);
            assert_eq!(mode_of(&path), mode_of(&reference));
        }

        #[test]
        fn recreate_after_a_failed_record_creates_an_owner_only_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = file_with_mode(dir.path(), "readable.txt", 0o644);
            let mut doc = Document::open(&path).unwrap();
            let never_written = dir.path().join("never-written.txt");
            let version = doc.content_version;
            doc.mark_saved(&never_written, version);
            assert_eq!(doc.last_known_mode, None);
            let bytes = doc.encode_for_save().unwrap();

            let outcome = doc.recreate(&bytes).unwrap();

            assert_eq!(outcome, Recreate::Recreated);
            assert_eq!(mode_of(&never_written), 0o600);
        }

        #[test]
        fn a_recorded_mode_keeps_only_the_permission_bits() {
            let dir = tempfile::tempdir().unwrap();
            let path = file_with_mode(dir.path(), "set-id.txt", 0o4640);
            let mut doc = Document::open(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            let recorded = doc.last_known_mode;
            let bytes = doc.encode_for_save().unwrap();

            doc.recreate(&bytes).unwrap();

            assert_eq!(recorded, Some(0o640));
            assert_eq!(mode_of(&path) & 0o7000, 0);
        }

        #[test]
        fn reload_records_the_files_permission_bits() {
            let dir = tempfile::tempdir().unwrap();
            let path = file_with_mode(dir.path(), "reload.txt", 0o644);
            let mut doc = Document::open(&path).unwrap();
            set_mode(&path, 0o600);

            doc.reload_from_disk(None).unwrap();

            assert_eq!(doc.last_known_mode, Some(0o600));
        }

        #[test]
        fn a_save_records_the_permission_bits_of_the_file_it_wrote() {
            let dir = tempfile::tempdir().unwrap();
            let source = file_with_mode(dir.path(), "source.txt", 0o644);
            let target = file_with_mode(dir.path(), "target.txt", 0o600);
            let mut doc = Document::open(&source).unwrap();

            doc.save_to(&target).unwrap();

            assert_eq!(doc.last_known_mode, Some(0o600));
        }

        #[test]
        fn mark_saved_records_the_permission_bits_of_the_saved_file() {
            let dir = tempfile::tempdir().unwrap();
            let source = file_with_mode(dir.path(), "source.txt", 0o644);
            let target = file_with_mode(dir.path(), "target.txt", 0o600);
            let mut doc = Document::open(&source).unwrap();
            let version = doc.content_version;

            doc.mark_saved(&target, version);

            assert_eq!(doc.last_known_mode, Some(0o600));
        }
    }
}
