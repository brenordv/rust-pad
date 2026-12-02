//! Telling a case-only rename apart from a rename onto another entry.
//!
//! On a case-insensitive filesystem `Notes.md` "exists" while only
//! `notes.md` is on disk, so an existence check alone can't tell a case-only
//! rename from a rename that would replace a different file. These helpers
//! ask the filesystem whether two names reach one directory entry, instead of
//! comparing lowercased names (NTFS keeps apart letters that Unicode
//! lowercasing merges, such as the Kelvin sign and a Latin K).

use std::ffi::OsStr;
use std::io;
use std::path::Path;

/// Whether renaming `old_path` to `new_path` (named `new_name`, in `parent`)
/// only changes how the existing entry's name is spelled: no entry in
/// `parent` is named exactly `new_name`, and both paths reach the same entry.
///
/// # Errors
///
/// Returns an error if `parent` can't be listed or either entry can't be
/// inspected.
pub(crate) fn names_same_entry(
    parent: &Path,
    old_path: &Path,
    new_path: &Path,
    new_name: &str,
) -> io::Result<bool> {
    if lists_exact_name(parent, new_name)? {
        return Ok(false);
    }
    same_entry(old_path, new_path)
}

/// Whether `parent` holds an entry named exactly `name`, byte for byte.
///
/// # Errors
///
/// Returns an error if `parent` can't be listed.
pub(crate) fn lists_exact_name(parent: &Path, name: &str) -> io::Result<bool> {
    for entry in std::fs::read_dir(parent)? {
        if entry?.file_name() == OsStr::new(name) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `a` and `b` are the same directory entry: same device and inode,
/// without following symlinks.
#[cfg(unix)]
fn same_entry(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
    Ok(a.dev() == b.dev() && a.ino() == b.ino())
}

/// Whether `a` and `b` are the same directory entry: neither is a symlink and
/// both canonicalize to the same path. Windows' canonical form carries the
/// on-disk spelling, so two entries whose names differ only in case-folding
/// stay distinct.
#[cfg(windows)]
fn same_entry(a: &Path, b: &Path) -> io::Result<bool> {
    if std::fs::symlink_metadata(a)?.file_type().is_symlink()
        || std::fs::symlink_metadata(b)?.file_type().is_symlink()
    {
        return Ok(false);
    }
    Ok(std::fs::canonicalize(a)? == std::fs::canonicalize(b)?)
}

/// Without a way to compare entries, no two names count as one entry.
#[cfg(not(any(unix, windows)))]
fn same_entry(_a: &Path, _b: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case_insensitive(dir: &Path) -> bool {
        std::fs::write(dir.join("probe"), b"").unwrap();
        let insensitive = dir.join("PROBE").exists();
        std::fs::remove_file(dir.join("probe")).unwrap();
        insensitive
    }

    #[test]
    fn lists_exact_name_compares_bytes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.md"), b"").unwrap();

        assert!(lists_exact_name(dir.path(), "notes.md").unwrap());
        assert!(!lists_exact_name(dir.path(), "Notes.md").unwrap());
    }

    #[test]
    fn lists_exact_name_fails_for_a_missing_directory() {
        let dir = tempfile::tempdir().unwrap();

        assert!(lists_exact_name(&dir.path().join("missing"), "a").is_err());
    }

    #[test]
    fn names_same_entry_refuses_a_name_another_entry_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (old, taken) = if case_insensitive(dir.path()) {
            ("bar.md", "Notes.md")
        } else {
            ("notes.md", "Notes.md")
        };
        std::fs::write(dir.path().join("notes.md"), b"").unwrap();
        std::fs::write(dir.path().join(old), b"").unwrap();
        std::fs::write(dir.path().join(taken), b"").unwrap();

        let same = names_same_entry(
            dir.path(),
            &dir.path().join(old),
            &dir.path().join(taken),
            taken,
        )
        .unwrap();

        assert!(!same);
    }

    #[test]
    fn same_entry_is_true_for_one_entry_and_false_for_two() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), b"").unwrap();
        std::fs::write(dir.path().join("b.md"), b"").unwrap();

        assert!(same_entry(&dir.path().join("a.md"), &dir.path().join("a.md")).unwrap());
        assert!(!same_entry(&dir.path().join("a.md"), &dir.path().join("b.md")).unwrap());
    }

    #[test]
    fn same_entry_fails_when_an_entry_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.md"), b"").unwrap();

        assert!(same_entry(&dir.path().join("a.md"), &dir.path().join("gone.md")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn same_entry_keeps_a_symlink_apart_from_its_target() {
        use std::os::unix::fs::{symlink, MetadataExt};

        let dir = tempfile::tempdir().unwrap();
        let notes = dir.path().join("notes.md");
        let link = dir.path().join("link.md");
        std::fs::write(&notes, b"").unwrap();
        symlink("notes.md", &link).unwrap();
        let followed = std::fs::metadata(&link).unwrap();
        let target = std::fs::metadata(&notes).unwrap();
        assert_eq!(
            (followed.dev(), followed.ino()),
            (target.dev(), target.ino())
        );

        let same = same_entry(&link, &notes).unwrap();

        assert!(!same);
    }

    #[cfg(windows)]
    #[test]
    fn names_same_entry_keeps_a_kelvin_sign_apart_from_a_latin_k() {
        let dir = tempfile::tempdir().unwrap();
        let kelvin = dir.path().join("\u{212A}.txt");
        let latin = dir.path().join("K.txt");
        std::fs::write(&kelvin, b"kelvin").unwrap();
        std::fs::write(&latin, b"latin").unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        let same =
            names_same_entry(dir.path(), &kelvin, &dir.path().join("k.txt"), "k.txt").unwrap();

        assert!(!same);
    }
}
