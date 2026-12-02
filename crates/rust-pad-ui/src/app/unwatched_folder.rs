//! Reporting a workspace folder the file watcher couldn't watch.

use std::path::Path;

use crate::workspace::watcher::is_watch_limit;

/// How to bring an unwatched folder up to date. "Reload from disk" is the
/// sidebar's context-menu action on a folder or a workspace root.
const REFRESH_HINT: &str = "Use Reload from disk on the folder to refresh it.";

/// Reports `watched`, the outcome of watching `folder_path`, when it failed:
/// a structured warning, then a Help > Problems entry saying the folder's
/// changes may not show in the sidebar. The entry names the system's
/// file-watch limit when that is the cause. Any other error goes last, after
/// `Cause:`, because its text may end in a period. Does nothing on success.
pub(super) fn report_unwatched_folder(folder_path: &Path, watched: anyhow::Result<()>) {
    let Err(error) = watched else {
        return;
    };
    let watch_limit = is_watch_limit(&error);
    tracing::warn!(
        path = %folder_path.display(),
        error = %format!("{error:#}"),
        watch_limit,
        "Failed to watch folder"
    );
    let folder = folder_path.display();
    let message = if watch_limit {
        format!(
            "Changes in '{folder}' may not show in the sidebar: the system's file-watch limit \
             was reached (on Linux, fs.inotify.max_user_watches). {REFRESH_HINT}"
        )
    } else {
        format!(
            "Changes in '{folder}' may not show in the sidebar. {REFRESH_HINT} Cause: {error:#}"
        )
    };
    crate::problem_log::log_problem(&message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    fn problem_since(baseline: usize, needle: &str) -> Option<String> {
        crate::problem_log::records_since(baseline)
            .into_iter()
            .map(|entry| entry.message)
            .find(|message| message.contains(needle))
    }

    #[test]
    fn report_unwatched_folder_names_the_watch_limit() {
        let folder = Path::new("/w/limit-notes");
        let watched = Err::<(), _>(notify::Error::new(notify::ErrorKind::MaxFilesWatch))
            .context("Failed to watch directory: /w/limit-notes");
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        report_unwatched_folder(folder, watched);

        let message = problem_since(baseline, "'/w/limit-notes'")
            .expect("a Problems entry naming '/w/limit-notes'");
        assert!(message.contains("fs.inotify.max_user_watches"), "{message}");
    }

    #[test]
    fn report_unwatched_folder_reports_other_errors_with_their_cause() {
        let folder = Path::new("/w/denied-notes");
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();

        report_unwatched_folder(folder, Err(anyhow::anyhow!("permission denied")));

        let message = problem_since(baseline, "'/w/denied-notes'")
            .expect("a Problems entry naming '/w/denied-notes'");
        assert!(message.contains("permission denied"), "{message}");
        assert!(!message.contains("max_user_watches"), "{message}");
    }
}
