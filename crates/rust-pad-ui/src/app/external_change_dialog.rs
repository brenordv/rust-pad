//! Dialog for prompting the user when an open file has been modified externally.

use rust_pad_core::document::{Document, ExternalChange};

use super::{confirm_dialog, App};
use crate::app::chrome::{self, DialogOptions};
use crate::problem_log::log_problem;

/// The File Changed on Disk prompt's choices, in display order.
const CHOICES: [&str; 2] = ["Reload", "Keep My Version"];
/// Index of Reload in [`CHOICES`], drawn as the highlighted choice.
const RELOAD: usize = 0;
/// Index of Keep My Version in [`CHOICES`].
const KEEP_MINE: usize = 1;

/// The File Changed on Disk prompt's text for the tab titled `title`;
/// `modified` says whether the tab has unsaved changes.
pub(crate) fn file_changed_prompt_text(title: &str, modified: bool) -> String {
    if modified {
        format!(
            "The file '{title}' has been modified by another program.\n\n\
             You also have unsaved changes. Reloading will discard your changes.\n\n\
             From the keyboard, Ctrl+S keeps your version and saves it, and Ctrl+W closes the tab \
             after asking about your unsaved changes."
        )
    } else {
        format!(
            "The file '{title}' has been modified by another program.\n\n\
             Do you want to reload it?\n\n\
             From the keyboard, Ctrl+S keeps your version and saves it, and Ctrl+W closes the tab."
        )
    }
}

/// Logs `choice`, the answer to the File Changed on Disk question about
/// `doc`, with whether `doc` has unsaved changes as it is answered.
fn log_file_changed_answer(doc: &Document, choice: &'static str) {
    tracing::info!(
        file = %doc.title,
        choice,
        modified = doc.modified,
        "File-changed question answered"
    );
}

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

    /// Answers the File Changed on Disk question about the tab at `idx` with
    /// Keep My Version ahead of a save of its text: logs the answer, records
    /// it in Help > Problems, then runs
    /// [`dismiss_external_change`](Self::dismiss_external_change). `choice`
    /// is the name the answer is logged under.
    pub(crate) fn keep_my_version_for_save(&mut self, idx: usize, choice: &'static str) {
        let doc = &self.tabs.documents[idx];
        log_file_changed_answer(doc, choice);
        log_problem(&format!(
            "Saving '{}' kept your version instead of the one another program wrote to the \
             file; the save writes yours over it.",
            doc.title
        ));
        self.dismiss_external_change(idx);
    }

    /// Shows a modal dialog when the active document's file changed on disk
    /// (`external_change` is `Modified`). A file gone from disk has its own
    /// prompt, in `deleted_files`.
    ///
    /// Processes one document at a time, and answers clicks only. On
    /// "Reload", reloads from disk. On "Keep My Version", marks the document
    /// as modified and records the file's time and permission bits so the
    /// prompt doesn't recur.
    pub(crate) fn show_external_change_dialog(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.pending_external_change_idx() else {
            return;
        };
        match self.tabs.documents[idx].external_change {
            Some(ExternalChange::Modified) => {}
            Some(ExternalChange::Deleted) | None => return,
        }

        let doc = &self.tabs.documents[idx];
        let text = file_changed_prompt_text(&doc.title, doc.modified);
        let mut chosen = None;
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
                ui.label(text);
                ui.add_space(8.0);
                // Clicks only: the prompt opens on its own over the tab being
                // typed in, so no key in this frame's input answers it.
                chosen = confirm_dialog::render_choice_buttons(ui, &CHOICES, RELOAD, &chrome_theme);
            },
        );

        match chosen {
            Some(RELOAD) => {
                log_file_changed_answer(&self.tabs.documents[idx], "reload");
                self.accept_external_reload(idx);
            }
            Some(KEEP_MINE) => {
                log_file_changed_answer(&self.tabs.documents[idx], "keep_mine");
                self.dismiss_external_change(idx);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rust_pad_core::encoding::TextEncoding;

    use super::super::tests::test_app;
    use super::*;
    use crate::app::resolved_theme::{Metrics, MetricsStyle};
    use crate::test_support::{
        changed_file_tab, command_modifiers, key, key_press, logged_count, raw_input,
        register_ui_font_aliases, run_headless,
    };

    /// Runs `app`'s File Changed on Disk prompt for a layout frame and then
    /// one frame per event in `events`, with no input filter.
    fn prompt_frames(app: &mut App, events: Vec<egui::Event>) {
        let ctx = egui::Context::default();
        register_ui_font_aliases(&ctx);
        run_headless(&ctx, raw_input(Vec::new()), |ui| {
            app.show_external_change_dialog(ui.ctx())
        });
        for event in events {
            run_headless(&ctx, raw_input(vec![event]), |ui| {
                app.show_external_change_dialog(ui.ctx())
            });
        }
    }

    fn assert_unanswered(app: &App, idx: usize) {
        let doc = &app.tabs.documents[idx];
        assert_eq!(doc.buffer.to_string(), "edited on disk");
        assert!(doc.modified);
        assert_eq!(doc.external_change, Some(ExternalChange::Modified));
    }

    #[test]
    fn keys_delivered_straight_to_the_chrome_prompt_answer_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "keys-chrome.txt");
        let typed = vec![
            key_press(egui::Key::Tab),
            key_press(egui::Key::Enter),
            key_press(egui::Key::Space),
            key(egui::Key::Enter, egui::Modifiers::ALT, false),
        ];

        prompt_frames(&mut app, typed);

        assert_unanswered(&app, idx);
    }

    #[test]
    fn keys_delivered_straight_to_the_legacy_prompt_answer_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        app.theme_ctrl.metrics = Metrics::for_style(MetricsStyle::Legacy);
        let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "keys-legacy.txt");
        let typed = vec![
            key_press(egui::Key::Tab),
            key_press(egui::Key::Tab),
            key_press(egui::Key::Enter),
            key_press(egui::Key::Space),
            key(egui::Key::Enter, egui::Modifiers::ALT, false),
        ];

        prompt_frames(&mut app, typed);

        assert_unanswered(&app, idx);
    }

    #[test]
    fn the_prompt_text_names_the_keyboard_answers() {
        let clean = file_changed_prompt_text("notes.txt", false);
        let dirty = file_changed_prompt_text("notes.txt", true);

        assert!(clean.starts_with("The file 'notes.txt' has been modified by another program."));
        assert!(clean.ends_with(
            "From the keyboard, Ctrl+S keeps your version and saves it, and Ctrl+W closes the tab."
        ));
        assert!(dirty.contains("Reloading will discard your changes."));
        assert!(dirty.ends_with(
            "From the keyboard, Ctrl+S keeps your version and saves it, and Ctrl+W closes the tab \
             after asking about your unsaved changes."
        ));
    }

    #[test]
    fn ctrl_s_keeps_my_version_saves_it_and_records_the_answer() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, path, on_disk) = changed_file_tab(&mut app, dir.path(), "ctrl-s-mine.txt");
        let baseline = crate::problem_log::snapshot_record_count();

        app.save_active();

        let doc = &app.tabs.documents[idx];
        assert_eq!(doc.external_change, None);
        assert!(doc.modified);
        assert_eq!(doc.last_known_mtime, Some(on_disk));
        assert_eq!(app.io_activity.pending_saves.len(), 1);
        assert_eq!(app.io_activity.pending_saves[0].path, path);
        assert_eq!(
            logged_count(baseline, "Saving 'ctrl-s-mine.txt' kept your version"),
            1
        );
    }

    #[test]
    fn a_held_ctrl_s_answers_file_changed_once_and_saves_once() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "held-ctrl-s-mine.txt");
        let baseline = crate::problem_log::snapshot_record_count();
        let ctx = egui::Context::default();
        let raw = raw_input(vec![
            egui::Event::ModifiersChanged(command_modifiers()),
            key(egui::Key::S, command_modifiers(), false),
            key(egui::Key::S, command_modifiers(), true),
        ]);

        run_headless(&ctx, raw, |ui| app.handle_global_shortcuts(ui.ctx()));

        assert_eq!(app.tabs.documents[idx].external_change, None);
        assert_eq!(app.io_activity.pending_saves.len(), 1);
        assert_eq!(
            logged_count(baseline, "Saving 'held-ctrl-s-mine.txt' kept your version"),
            1
        );
    }

    #[test]
    fn ctrl_w_under_file_changed_closes_a_clean_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "ctrl-w-clean.txt");
        app.tabs.documents[idx].modified = false;
        let ctx = egui::Context::default();
        let raw = raw_input(vec![
            egui::Event::ModifiersChanged(command_modifiers()),
            key(egui::Key::W, command_modifiers(), false),
        ]);

        run_headless(&ctx, raw, |ui| app.handle_global_shortcuts(ui.ctx()));

        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.documents[0].file_path, None);
    }

    #[test]
    fn ctrl_s_with_text_the_encoding_cannot_hold_leaves_the_question() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "ctrl-s-encoding-mine.txt");
        let doc = &mut app.tabs.documents[idx];
        doc.encoding = TextEncoding::Legacy("windows-1252");
        doc.insert_text("\u{1F600}");
        let baseline = crate::problem_log::snapshot_record_count();

        app.save_active();

        assert_eq!(
            app.tabs.documents[idx].external_change,
            Some(ExternalChange::Modified)
        );
        assert!(app.io_activity.pending_saves.is_empty());
        assert_eq!(
            logged_count(
                baseline,
                "Saving 'ctrl-s-encoding-mine.txt' kept your version"
            ),
            0
        );
    }

    #[test]
    fn ctrl_s_after_a_deleted_file_comes_back_changed_answers_file_changed() {
        crate::problem_log::init_for_tests();
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app();
        let path = dir.path().join("back-changed.txt");
        std::fs::write(&path, "on disk").unwrap();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text("edited ");
        std::fs::remove_file(&path).unwrap();
        app.tabs.active_doc_mut().external_change = Some(ExternalChange::Deleted);
        std::fs::write(&path, "another program").unwrap();
        let on_disk = std::fs::metadata(&path).unwrap().modified().unwrap();
        let idx = app.tabs.active;
        app.tabs.documents[idx].last_known_mtime = Some(on_disk - Duration::from_secs(10));
        app.save_active();
        let baseline = crate::problem_log::snapshot_record_count();

        app.save_active();

        assert_eq!(app.tabs.documents[idx].external_change, None);
        assert_eq!(app.io_activity.pending_saves.len(), 1);
        assert_eq!(
            logged_count(baseline, "Saving 'back-changed.txt' kept your version"),
            1
        );
    }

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
