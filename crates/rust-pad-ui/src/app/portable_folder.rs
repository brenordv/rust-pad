//! The warning about a portable folder other accounts can write to.

use std::path::Path;

/// Records a warning in Help > Problems when others can write to `folder`,
/// the folder portable mode keeps its settings and stores in, or when it has
/// the sticky bit and its group can write to it. Checks Linux and macOS mode
/// bits only; on Windows it checks nothing.
pub(super) fn report_if_others_can_write(folder: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(folder) {
            Ok(metadata) => {
                if others_can_write(metadata.permissions().mode()) {
                    let folder = folder.display();
                    crate::problem_log::warn_problem(&format!(
                        "Other accounts on this computer can create files in {folder}, where \
                         portable mode keeps rust-pad's settings, unsaved tabs and undo history. \
                         An account that put files there before rust-pad created its own could \
                         read or change them. Move rust-pad and the files beside it to a folder \
                         only your account can write to, or start it without --portable."
                    ));
                }
            }
            // Best-effort: the warning is advisory and nothing in the launch
            // depends on it, so a folder whose mode can't be read is logged
            // and the check is skipped.
            Err(e) => tracing::warn!(
                path = %folder.display(),
                error = %e,
                "Couldn't read the portable folder's permissions; skipped the check for other \
                 accounts' write access"
            ),
        }
    }

    #[cfg(not(unix))]
    {
        let _ = folder;
    }
}

/// Returns `true` when others can write to a folder whose Unix mode is `mode`
/// (the whole `st_mode`, type bits included), or when it has the sticky bit
/// and its group can write to it. A group-writable folder without the sticky
/// bit returns `false`: with a per-user primary group and umask 002, every
/// folder a user makes is group-writable to a group that holds only them.
#[cfg(any(unix, test))]
fn others_can_write(mode: u32) -> bool {
    // POSIX `S_IWOTH`, write permission for others.
    const OTHERS_WRITE: u32 = 0o002;
    // POSIX `S_ISVTX`, the restricted deletion flag on a directory.
    const STICKY: u32 = 0o1000;
    // POSIX `S_IWGRP`, write permission for the group.
    const GROUP_WRITE: u32 = 0o020;
    (mode & OTHERS_WRITE) != 0 || ((mode & STICKY) != 0 && (mode & GROUP_WRITE) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn folder_with_mode(mode: u32) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    #[cfg(unix)]
    fn records_naming(baseline: usize, folder: &Path) -> usize {
        let needle = folder.display().to_string();
        crate::problem_log::records_since(baseline)
            .into_iter()
            .filter(|entry| entry.message.contains(&needle))
            .count()
    }

    #[test]
    fn others_can_write_flags_world_write_and_sticky_group_write() {
        let modes = [
            0o40755, 0o40775, 0o42775, 0o41755, 0o40777, 0o40757, 0o41777, 0o41775, 0o43775,
            0o40700,
        ];

        let flagged = modes.map(others_can_write);

        assert_eq!(
            flagged,
            [false, false, false, false, true, true, true, true, true, false]
        );
    }

    #[cfg(unix)]
    #[test]
    fn report_if_others_can_write_records_one_warning_naming_a_world_writable_folder() {
        let dir = folder_with_mode(0o777);
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        report_if_others_can_write(dir.path());

        assert_eq!(records_naming(baseline, dir.path()), 1);
    }

    #[cfg(unix)]
    #[test]
    fn report_if_others_can_write_records_nothing_for_a_private_folder() {
        let dir = folder_with_mode(0o755);
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        report_if_others_can_write(dir.path());

        assert_eq!(records_naming(baseline, dir.path()), 0);
    }

    #[cfg(unix)]
    #[test]
    fn report_if_others_can_write_skips_a_folder_it_cant_read() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        report_if_others_can_write(&missing);

        assert_eq!(records_naming(baseline, &missing), 0);
    }
}
