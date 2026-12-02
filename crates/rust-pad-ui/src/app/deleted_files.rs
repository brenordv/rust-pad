//! Tabs whose file is gone from disk: the File Not Found on Disk prompt
//! (Keep writes the tab's text back, Discard closes the tab), the input filter
//! that keeps keys typed for the editor away from it and from File Changed on
//! Disk, and the sidebar Delete, which closes the tabs on what it moves to the
//! trash.

use std::path::{Path, PathBuf};

use eframe::egui;
use rust_pad_core::document::{Document, ExternalChange, Recreate};

use super::live_monitor::settle_file_back;
use super::{confirm_dialog, App, DialogState};
use crate::problem_log::{log_problem, warn_problem};

/// The prompt's choices, in display order. Keep, the choice that loses
/// nothing, is last and drawn highlighted.
const CHOICES: [&str; 2] = ["Discard", "Keep"];
/// Index of Discard in [`CHOICES`].
const DISCARD: usize = 0;
/// Index of Keep in [`CHOICES`].
const KEEP: usize = 1;

/// What the File Not Found on Disk prompt remembers between frames, for one
/// document.
#[derive(Debug)]
pub(crate) struct DeletedPrompt {
    /// Id of the document the prompt is about.
    doc_id: u64,
    /// Why the last Keep for the document failed, shown in the prompt.
    keep_failure: Option<KeepFailure>,
}

impl DeletedPrompt {
    /// A prompt for document `doc_id` with no failure yet.
    fn new(doc_id: u64) -> Self {
        Self {
            doc_id,
            keep_failure: None,
        }
    }
}

/// Why Keep couldn't write a missing file back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeepFailure {
    /// A folder on the file's path can't be found, or the drive or share
    /// holding it can't be reached.
    FolderMissing,
    /// The path is a symbolic link to a file that isn't there.
    DanglingLink,
    /// The tab's text can't be encoded in its encoding; the error chain.
    Encoding(String),
    /// Creating or writing the file failed; the error chain.
    Write(String),
}

/// The prompt's text for the tab titled `title`; `modified` says whether the
/// tab has unsaved changes.
pub(crate) fn deleted_prompt_text(title: &str, modified: bool) -> String {
    let choices = if modified {
        "Keep writes this tab's text, with your unsaved changes, back to it. Discard closes the \
         tab and loses your unsaved changes, after asking you to confirm."
    } else {
        "Keep writes this tab's text back to it. Discard closes the tab."
    };
    format!(
        "rust-pad can't find '{title}' on disk. It was deleted, moved or renamed outside \
         rust-pad, or the drive or network share holding it can't be reached. If it comes back, \
         this question closes on its own.\n\n{choices}\n\nFrom the keyboard, Ctrl+S keeps it and \
         Ctrl+W discards it."
    )
}

/// The line explaining `failure`, naming the file as `subject`.
fn keep_failure_line(subject: &str, failure: &KeepFailure) -> String {
    const SAVE_AS: &str = "Save As (Ctrl+Shift+S) saves the text somewhere else.";
    match failure {
        KeepFailure::FolderMissing => format!(
            "Keep couldn't write {subject} back: its folder can't be found either, or its drive \
             or network share can't be reached. {SAVE_AS}"
        ),
        KeepFailure::DanglingLink => format!(
            "Keep couldn't write {subject} back: its path is a link to a file that isn't there, \
             and Keep doesn't write through links. {SAVE_AS}"
        ),
        KeepFailure::Encoding(chain) => format!(
            "Keep couldn't write {subject} back: {chain}. Choose an encoding that can hold the \
             text in the Encoding menu, then choose Keep again."
        ),
        KeepFailure::Write(chain) => {
            format!("Keep couldn't write {subject} back: {chain}. {SAVE_AS}")
        }
    }
}

/// The prompt's line for `failure`.
pub(crate) fn keep_failure_text(failure: &KeepFailure) -> String {
    keep_failure_line("it", failure)
}

/// The Help > Problems record for `failure` on the tab titled `title`.
pub(crate) fn keep_failure_record(title: &str, failure: &KeepFailure) -> String {
    keep_failure_line(&format!("'{title}'"), failure)
}

/// Whether `event` is a press of a key the prompt must not take from typing:
/// Enter or Space with any modifiers, which egui takes as a click on the
/// focused widget whatever is held, and with no Ctrl, Cmd or Alt held, Tab
/// and the arrows, which egui moves focus with, and Home and End, which the
/// keyboard choice rows read. Chords such as Ctrl+Tab stay commands.
fn is_navigation_press(event: &egui::Event) -> bool {
    let egui::Event::Key {
        key,
        pressed: true,
        modifiers,
        ..
    } = event
    else {
        return false;
    };
    let chord = modifiers.ctrl || modifiers.command || modifiers.alt;
    match key {
        egui::Key::Enter | egui::Key::Space => true,
        egui::Key::Tab
        | egui::Key::ArrowUp
        | egui::Key::ArrowDown
        | egui::Key::ArrowLeft
        | egui::Key::ArrowRight
        | egui::Key::Home
        | egui::Key::End => !chord,
        _ => false,
    }
}

/// Removes from `events` the presses [`is_navigation_press`] matches; their
/// releases, chords, text and pointer events stay.
pub(crate) fn drop_navigation_presses(events: &mut Vec<egui::Event>) {
    events.retain(|event| !is_navigation_press(event));
}

/// Spells `path`, a workspace entry, through the canonical form of its parent
/// folder joined with the entry's own name, so a tab opened through a
/// canonical spelling (Recent Files, Find in Folder) matches while a symbolic
/// link entry is never resolved to its target. `canonical_parent` is the
/// outcome of canonicalizing the parent, `None` when the entry has none.
fn canonical_entry_path(
    path: &Path,
    canonical_parent: Option<std::io::Result<PathBuf>>,
) -> PathBuf {
    match (canonical_parent, path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        (Some(Err(e)), _) => {
            // Best-effort: without the canonical parent, only tabs holding the
            // raw spelling are matched.
            tracing::warn!(
                error = %e,
                "Workspace delete: canonical parent unavailable, matching raw tab paths only"
            );
            path.to_path_buf()
        }
        (Some(Ok(_)), None) | (None, _) => path.to_path_buf(),
    }
}

/// The record for a sidebar Delete of `path` refused because `count` open tabs
/// under it, `title` among them, have unsaved changes.
fn dirty_refusal_text(path: &Path, title: &str, count: usize) -> String {
    if count == 1 {
        format!(
            "Didn't delete '{}': '{title}' is open with unsaved changes. Save or close it first.",
            path.display()
        )
    } else {
        format!(
            "Didn't delete '{}': {count} open tabs under it have unsaved changes, '{title}' among \
             them. Save or close them first.",
            path.display()
        )
    }
}

impl App {
    /// Whether a prompt, dialog or field other than the two file prompts is
    /// open: a `dialog_state` prompt, a file dialog, the Copy Contents
    /// confirmation, Settings, About, Help > Problems, Go to Line or a sidebar
    /// name field.
    fn other_prompt_open(&self) -> bool {
        !matches!(self.dialog_state, DialogState::None)
            || self.io_activity.dialog_open
            || self.pending_copy_contents.is_some()
            || self.settings_open
            || self.about_open
            || self.problems_open
            || self.go_to_line.visible
            || self.workspace_sidebar.rename_buffer.is_some()
            || self.workspace_sidebar.new_entry.is_some()
            || self.workspace_sidebar.rename_entry.is_some()
    }

    /// The index of the active tab when its File Not Found on Disk prompt
    /// shows: its file is gone with the question pending, no other prompt,
    /// dialog or field is open ([`Self::other_prompt_open`]), and no save of
    /// its path is in flight.
    pub(crate) fn pending_deleted_prompt_idx(&self) -> Option<usize> {
        if self.other_prompt_open() {
            return None;
        }
        let idx = self.tabs.active;
        let doc = self.tabs.documents.get(idx)?;
        match doc.external_change {
            Some(ExternalChange::Deleted) => {}
            Some(ExternalChange::Modified) | None => return None,
        }
        let path = doc.file_path.as_ref()?;
        if self
            .io_activity
            .pending_saves
            .iter()
            .any(|s| &s.path == path)
        {
            return None;
        }
        Some(idx)
    }

    /// Whether a prompt about the active tab's file takes the keyboard: File
    /// Changed on Disk while no other prompt, dialog or field is open, or File
    /// Not Found on Disk while it shows.
    fn file_prompt_takes_keys(&self) -> bool {
        let Some(doc) = self.tabs.documents.get(self.tabs.active) else {
            return false;
        };
        match doc.external_change {
            Some(ExternalChange::Modified) => !self.other_prompt_open(),
            Some(ExternalChange::Deleted) => self.pending_deleted_prompt_idx().is_some(),
            None => false,
        }
    }

    /// Removes from `raw_input` the presses [`is_navigation_press`] matches,
    /// for the root viewport, while a prompt about the active tab's file takes
    /// the keyboard ([`Self::file_prompt_takes_keys`]). egui then neither
    /// moves focus nor clicks anything with them, and the prompt answers only
    /// clicks, Ctrl+S and Ctrl+W.
    pub(crate) fn filter_input_for_file_prompts(&self, raw_input: &mut egui::RawInput) {
        if raw_input.viewport_id == egui::ViewportId::ROOT && self.file_prompt_takes_keys() {
            drop_navigation_presses(&mut raw_input.events);
        }
    }

    /// The prompt's memory for document `doc_id`: the stored one when it is
    /// about that document, a fresh one otherwise.
    fn deleted_prompt_for(&mut self, doc_id: u64) -> &mut DeletedPrompt {
        let held_by_another = self
            .deleted_prompt
            .as_ref()
            .is_none_or(|prompt| prompt.doc_id != doc_id);
        if held_by_another {
            self.deleted_prompt = Some(DeletedPrompt::new(doc_id));
        }
        self.deleted_prompt
            .get_or_insert_with(|| DeletedPrompt::new(doc_id))
    }

    /// Drops the prompt's memory once its document is gone or no longer has a
    /// Deleted question. A prompt that is only hidden (another dialog, another
    /// active tab) keeps it.
    fn forget_answered_deleted_prompt(&mut self) {
        let still_asked = self.deleted_prompt.as_ref().is_some_and(|prompt| {
            self.tabs.documents.iter().any(|doc| {
                doc.id == prompt.doc_id && doc.external_change == Some(ExternalChange::Deleted)
            })
        });
        if !still_asked {
            self.deleted_prompt = None;
        }
    }

    /// Shows the File Not Found on Disk prompt while
    /// [`Self::pending_deleted_prompt_idx`] names a tab. Keep runs
    /// [`Self::keep_deleted_file`]; Discard is [`Self::request_close_tab`], so
    /// a tab with unsaved changes asks Unsaved Changes first.
    pub(crate) fn show_deleted_file_prompt(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.pending_deleted_prompt_idx() else {
            self.forget_answered_deleted_prompt();
            return;
        };
        let doc = &self.tabs.documents[idx];
        let doc_id = doc.id;
        let text = deleted_prompt_text(&doc.title, doc.modified);
        let failure_line = self
            .deleted_prompt_for(doc_id)
            .keep_failure
            .as_ref()
            .map(keep_failure_text);
        let chrome = self.theme_ctrl.chrome.clone();
        let mut chosen = None;
        // One window per document: a click aimed at another tab's prompt
        // can't land on this one.
        egui::Window::new("File Not Found on Disk")
            .id(egui::Id::new(("deleted_file", doc_id)))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(text);
                if let Some(line) = &failure_line {
                    ui.colored_label(chrome.error, line);
                }
                ui.add_space(4.0);
                // Clicks only: the prompt opens over the tab being typed in,
                // so no key in this frame's input answers it.
                chosen = confirm_dialog::render_choice_buttons(ui, &CHOICES, KEEP, &chrome);
            });
        match chosen {
            Some(KEEP) => self.keep_deleted_file(idx, "keep"),
            Some(DISCARD) => self.request_close_tab(idx),
            _ => {}
        }
    }

    /// Keep for the tab at `idx`, whose file is gone with its question
    /// pending: writes the tab's text back as a new file when nothing at all
    /// is at the path ([`Document::recreate`]). A file back at the path goes
    /// through the file-back rule. A failure keeps the question, shows its
    /// reason in the prompt, and is recorded in Help > Problems when it
    /// differs from the document's last one. `choice` is the name the answer
    /// is logged under.
    pub(crate) fn keep_deleted_file(&mut self, idx: usize, choice: &'static str) {
        let Some(doc) = self.tabs.documents.get_mut(idx) else {
            return;
        };
        let doc_id = doc.id;
        let title = doc.title.clone();
        let modified = doc.modified;
        let result = keep(doc);
        let outcome = match &result {
            Ok(outcome) => *outcome,
            Err(_) => "failed",
        };
        tracing::info!(file = %title, choice, outcome, modified, "Missing-file question answered");
        if let Err(failure) = result {
            self.note_keep_failure(doc_id, &title, failure);
        }
    }

    /// Stores `failure` in the prompt's memory for document `doc_id`, titled
    /// `title`, and records it in Help > Problems unless it is the failure
    /// already stored.
    fn note_keep_failure(&mut self, doc_id: u64, title: &str, failure: KeepFailure) {
        let prompt = self.deleted_prompt_for(doc_id);
        if prompt.keep_failure.as_ref() == Some(&failure) {
            tracing::debug!(file = %title, "Keep failed again for the same reason");
            return;
        }
        warn_problem(&keep_failure_record(title, &failure));
        prompt.keep_failure = Some(failure);
    }

    /// Moves the workspace entry at `path` (a file or a folder) to the trash
    /// and closes every tab at or under it, so no tab asks about a file
    /// rust-pad deleted itself. Refuses, with a Help > Problems record, while
    /// another prompt or a file dialog is open, or while a tab at or under the
    /// entry has unsaved changes.
    pub(crate) fn delete_workspace_entry(&mut self, path: &Path) {
        self.delete_workspace_entry_with(path, |entry| {
            trash::delete(entry).map_err(anyhow::Error::from)
        });
    }

    /// [`Self::delete_workspace_entry`], with `delete` moving the entry to the
    /// trash.
    fn delete_workspace_entry_with(
        &mut self,
        path: &Path,
        delete: impl FnOnce(&Path) -> anyhow::Result<()>,
    ) {
        if !matches!(self.dialog_state, DialogState::None) || self.io_activity.dialog_open {
            warn_problem(&format!(
                "Didn't delete '{}': answer the open prompt or file dialog first.",
                path.display()
            ));
            return;
        }
        let canonical = canonical_entry_path(path, path.parent().map(std::fs::canonicalize));
        let under = |doc: &Document| {
            doc.file_path
                .as_deref()
                .is_some_and(|tab| tab.starts_with(path) || tab.starts_with(&canonical))
        };
        let dirty: Vec<&str> = self
            .tabs
            .documents
            .iter()
            .filter(|doc| under(doc) && doc.modified)
            .map(|doc| doc.title.as_str())
            .collect();
        if let Some(first) = dirty.first() {
            tracing::warn!(
                dirty_tabs = dirty.len(),
                "Workspace delete refused: unsaved tabs under the entry"
            );
            log_problem(&dirty_refusal_text(path, first, dirty.len()));
            return;
        }
        if let Err(e) = delete(path) {
            warn_problem(&format!("Failed to delete '{}': {e:#}", path.display()));
            return;
        }
        let mut tabs_closed = 0_usize;
        let mut i = self.tabs.tab_count();
        while i > 0 {
            i -= 1;
            if under(&self.tabs.documents[i]) {
                self.cleanup_session_for_tab(i);
                self.tabs.close_tab(i);
                tabs_closed += 1;
            }
        }
        tracing::info!(tabs_closed, "Workspace entry moved to the trash");
    }
}

/// Writes `doc`'s text back as a new file at its path, for Keep. Returns the
/// outcome's name for the log, or why nothing was written.
fn keep(doc: &mut Document) -> Result<&'static str, KeepFailure> {
    let bytes = doc
        .encode_for_save()
        .map_err(|e| KeepFailure::Encoding(format!("{e:#}")))?;
    match doc.recreate(&bytes) {
        Ok(Recreate::Recreated) => Ok("recreated"),
        Ok(Recreate::AlreadyThere(on_disk)) => {
            settle_file_back(doc, on_disk);
            Ok("already_there")
        }
        Ok(Recreate::DanglingLink) => Err(KeepFailure::DanglingLink),
        Ok(Recreate::FolderMissing) => Err(KeepFailure::FolderMissing),
        Err(e) => Err(KeepFailure::Write(format!("{e:#}"))),
    }
}

#[cfg(test)]
mod tests;
