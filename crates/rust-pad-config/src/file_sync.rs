//! Syncing a written file to disk, with a fallback for the macOS file systems
//! that refuse a full flush.

use std::fs::File;
use std::io;

/// `ENOTTY` in macOS `<sys/errno.h>`.
#[cfg(any(target_os = "macos", test))]
const MACOS_ENOTTY: i32 = 25;
/// `EINVAL` in macOS `<sys/errno.h>`.
#[cfg(any(target_os = "macos", test))]
const MACOS_EINVAL: i32 = 22;
/// `ENOTSUP` in macOS `<sys/errno.h>`.
#[cfg(any(target_os = "macos", test))]
const MACOS_ENOTSUP: i32 = 45;

/// Syncs `file`'s content and metadata to disk with [`File::sync_all`].
///
/// # Errors
///
/// Returns the error from `sync_all`.
#[cfg(not(target_os = "macos"))]
pub(crate) fn sync_to_disk(file: &File) -> io::Result<()> {
    file.sync_all()
}

/// Syncs `file`'s content and metadata to disk with [`File::sync_all`].
///
/// On macOS `sync_all` also asks the drive to flush its cache
/// (`F_FULLFSYNC`), which some file systems, SMB shares among them, refuse as
/// unsupported. The file is then synced with a plain `fsync` instead. Any
/// other error is returned as it is.
///
/// # Errors
///
/// Returns the error from `sync_all`, or from the plain `fsync` when that ran
/// instead.
#[cfg(target_os = "macos")]
pub(crate) fn sync_to_disk(file: &File) -> io::Result<()> {
    with_plain_sync_fallback(file.sync_all(), || plain_fsync(file))
}

/// Syncs `file` with `fsync(2)`, which hands the data to the drive without
/// asking it to flush its cache. Retried when a signal interrupts it.
#[cfg(target_os = "macos")]
fn plain_fsync(file: &File) -> io::Result<()> {
    rustix::io::retry_on_intr(|| rustix::fs::fsync(file)).map_err(io::Error::from)
}

/// `full`, the result of a full sync, unless it failed because the file
/// system doesn't support a full sync; then the result of `plain_sync`.
#[cfg(any(target_os = "macos", test))]
fn with_plain_sync_fallback(
    full: io::Result<()>,
    plain_sync: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    match full {
        Err(e) if full_sync_unsupported(&e) => {
            tracing::debug!(
                error = %e,
                "Full sync unsupported by the file system; falling back to fsync"
            );
            plain_sync()
        }
        result => result,
    }
}

/// Whether `error` is how a macOS file system refuses a request it doesn't
/// support: `ENOTTY`, `EINVAL` or `ENOTSUP`, the errors the kernel itself
/// reads that way when a barrier sync falls back to a full sync. Compared by
/// raw errno, since `std::io::ErrorKind` has no kind for `ENOTSUP` or
/// `ENOTTY`.
#[cfg(any(target_os = "macos", test))]
fn full_sync_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(MACOS_ENOTTY | MACOS_EINVAL | MACOS_ENOTSUP)
    )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const EIO: i32 = 5;

    fn os_error(code: i32) -> io::Error {
        io::Error::from_raw_os_error(code)
    }

    #[test]
    fn fallback_runs_plain_sync_when_full_sync_is_unsupported() {
        let plain_ran = Cell::new(false);

        let result = with_plain_sync_fallback(Err(os_error(MACOS_ENOTSUP)), || {
            plain_ran.set(true);
            Ok(())
        });

        assert!(result.is_ok());
        assert!(plain_ran.get());
    }

    #[test]
    fn fallback_returns_other_full_sync_errors_without_plain_sync() {
        let plain_ran = Cell::new(false);

        let result = with_plain_sync_fallback(Err(os_error(EIO)), || {
            plain_ran.set(true);
            Ok(())
        });

        assert_eq!(result.unwrap_err().raw_os_error(), Some(EIO));
        assert!(!plain_ran.get());
    }

    #[test]
    fn fallback_returns_the_plain_sync_error() {
        let result = with_plain_sync_fallback(Err(os_error(MACOS_ENOTSUP)), || Err(os_error(EIO)));

        assert_eq!(result.unwrap_err().raw_os_error(), Some(EIO));
    }

    #[test]
    fn fallback_skips_plain_sync_after_a_full_sync() {
        let plain_ran = Cell::new(false);

        let result = with_plain_sync_fallback(Ok(()), || {
            plain_ran.set(true);
            Ok(())
        });

        assert!(result.is_ok());
        assert!(!plain_ran.get());
    }

    #[test]
    fn full_sync_unsupported_is_true_for_enotty_einval_and_enotsup() {
        assert!(full_sync_unsupported(&os_error(MACOS_ENOTTY)));
        assert!(full_sync_unsupported(&os_error(MACOS_EINVAL)));
        assert!(full_sync_unsupported(&os_error(MACOS_ENOTSUP)));
    }

    #[test]
    fn full_sync_unsupported_is_false_for_an_io_error_and_a_non_os_error() {
        assert!(!full_sync_unsupported(&os_error(EIO)));
        assert!(!full_sync_unsupported(&io::Error::other("not an OS error")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn plain_fsync_syncs_a_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("synced.txt");
        std::fs::write(&path, b"content").unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();

        let result = plain_fsync(&file);

        assert!(result.is_ok());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_errno_constants_match_the_system_values() {
        assert_eq!(MACOS_ENOTTY, rustix::io::Errno::NOTTY.raw_os_error());
        assert_eq!(MACOS_EINVAL, rustix::io::Errno::INVAL.raw_os_error());
        assert_eq!(MACOS_ENOTSUP, rustix::io::Errno::NOTSUP.raw_os_error());
    }
}
