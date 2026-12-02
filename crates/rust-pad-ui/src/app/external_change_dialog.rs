//! Dialog for prompting the user when an open file has been modified externally.

use rust_pad_core::document::ExternalChange;

use super::App;
use crate::app::chrome::{self, DialogOptions};

impl App {
    /// Returns the index of the active document iff a question about its file
    /// (changed or gone) is pending. Inactive tabs with a question are
    /// deliberately ignored; the prompt only surfaces when the user is
    /// actually looking at the affected tab. Switching to a flagged tab will
    /// surface the prompt on the next frame.
    pub(crate) fn pending_external_change_idx(&self) -> Option<usize> {
        let active = self.tabs.active;
        let doc = self.tabs.documents.get(active)?;
        if doc.external_change.is_some() {
            Some(active)
        } else {
            None
        }
    }

    /// Handles the "Reload" action for a document with an external change.
    ///
    /// Reloads the document content from disk and clears the external change flag.
    /// Logs an error if the reload fails.
    pub(crate) fn accept_external_reload(&mut self, idx: usize) {
        let doc = &mut self.tabs.documents[idx];
        if let Err(e) = doc.reload_from_disk(self.max_file_size_bytes) {
            crate::problem_log::warn_problem(&format!("Reload failed for '{}': {e:#}", doc.title));
        }
        doc.external_change = None;
    }

    /// Handles the "Keep My Version" action for a document with an external change.
    ///
    /// Marks the document as modified and records the time and permission
    /// bits of the file now on disk, so the prompt doesn't recur.
    pub(crate) fn dismiss_external_change(&mut self, idx: usize) {
        let doc = &mut self.tabs.documents[idx];
        doc.modified = true;
        if let Some(path) = doc.file_path.clone() {
            doc.record_file_state(&path);
        }
        doc.external_change = None;
    }

    /// Shows a modal dialog when the active document's file changed on disk
    /// (`external_change` is `Modified`). A file gone from disk has its own
    /// prompt, in `deleted_files`.
    ///
    /// Processes one document at a time. On "Reload", reloads from disk.
    /// On "Keep My Version", marks the document as modified and records the
    /// file's time and permission bits so the prompt doesn't recur.
    pub(crate) fn show_external_change_dialog(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.pending_external_change_idx() else {
            return;
        };
        match self.tabs.documents[idx].external_change {
            Some(ExternalChange::Modified) => {}
            Some(ExternalChange::Deleted) | None => return,
        }

        let title = self.tabs.documents[idx].title.clone();
        let has_unsaved = self.tabs.documents[idx].modified;
        let mut reload = false;
        let mut keep = false;
        let mut open = true;
        let chrome_theme = self.theme_ctrl.chrome.clone();
        let metrics = self.theme_ctrl.metrics.clone();

        chrome::show_dialog(
            ctx,
            "File Changed on Disk",
            &mut open,
            &chrome_theme,
            &metrics,
            DialogOptions {
                center: true,
                closable: false,
                ..Default::default()
            },
            |ui| {
                if has_unsaved {
                    ui.label(format!(
                        "The file '{}' has been modified by another program.\n\n\
                         You also have unsaved changes. Reloading will discard your changes.",
                        title
                    ));
                } else {
                    ui.label(format!(
                        "The file '{}' has been modified by another program.\n\n\
                         Do you want to reload it?",
                        title
                    ));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if chrome::primary_button(ui, &chrome_theme, "Reload").clicked() {
                        reload = true;
                    }
                    if chrome::secondary_button(ui, &chrome_theme, "Keep My Version").clicked() {
                        keep = true;
                    }
                });
            },
        );

        if reload {
            self.accept_external_reload(idx);
        } else if keep {
            self.dismiss_external_change(idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use rust_pad_core::document::ExternalChange;

    use super::super::tests::test_app;

    #[test]
    fn pending_external_change_idx_none_when_no_changes() {
        let app = test_app();
        assert_eq!(app.pending_external_change_idx(), None);
    }

    #[test]
    fn pending_external_change_idx_returns_active_when_flagged() {
        let mut app = test_app();
        app.tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);
        assert_eq!(app.pending_external_change_idx(), Some(app.tabs.active));
    }

    #[test]
    fn pending_external_change_idx_none_when_only_inactive_tab_flagged() {
        let mut app = test_app();
        // Open a second tab and switch to it; flag the inactive (first) tab.
        app.new_tab();
        assert_eq!(app.tabs.active, 1);
        app.tabs.documents[0].external_change = Some(ExternalChange::Modified);
        // Active doc is not flagged → no prompt.
        assert_eq!(app.pending_external_change_idx(), None);
        // Switch back to flagged tab → prompt now surfaces.
        app.tabs.switch_to(0);
        assert_eq!(app.pending_external_change_idx(), Some(0));
    }

    #[test]
    fn accept_external_reload_clears_flag() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "original content\n").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&file).unwrap();
        let idx = app.tabs.active;
        app.tabs.documents[idx].external_change = Some(ExternalChange::Modified);

        // Modify file externally
        std::fs::write(&file, "new content\n").unwrap();

        app.accept_external_reload(idx);
        assert_eq!(app.tabs.documents[idx].external_change, None);
        assert!(app.tabs.documents[idx]
            .buffer
            .to_string()
            .contains("new content"));
    }

    #[test]
    fn dismiss_external_change_marks_modified_and_clears_flag() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "original\n").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&file).unwrap();
        let idx = app.tabs.active;
        app.tabs.documents[idx].external_change = Some(ExternalChange::Modified);
        app.tabs.documents[idx].modified = false;

        app.dismiss_external_change(idx);
        assert_eq!(app.tabs.documents[idx].external_change, None);
        assert!(app.tabs.documents[idx].modified);
        assert!(app.tabs.documents[idx].last_known_mtime.is_some());
    }

    #[test]
    fn dismiss_external_change_updates_mtime_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "v1\n").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&file).unwrap();
        let idx = app.tabs.active;
        let old_mtime = app.tabs.documents[idx].last_known_mtime;

        // Modify file so mtime changes
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&file, "v2\n").unwrap();

        app.tabs.documents[idx].external_change = Some(ExternalChange::Modified);
        app.dismiss_external_change(idx);

        // Mtime should be updated to the new file's mtime
        let new_mtime = app.tabs.documents[idx].last_known_mtime;
        assert_ne!(old_mtime, new_mtime);
    }

    #[cfg(unix)]
    #[test]
    fn keep_my_version_records_the_permission_bits_on_disk() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("test.txt");
        std::fs::write(&file, "v1\n").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let mut app = test_app();
        app.tabs.open_file(&file).unwrap();
        let idx = app.tabs.active;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        app.tabs.documents[idx].external_change = Some(ExternalChange::Modified);

        app.dismiss_external_change(idx);

        assert_eq!(app.tabs.documents[idx].last_known_mode, Some(0o600));
    }
}
