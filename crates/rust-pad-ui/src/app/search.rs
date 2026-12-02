//! Search and replace operations.
//!
//! Handles find/replace within the current tab and across all open tabs,
//! including match navigation and replace-all functionality.

use std::path::{Path, PathBuf};

use anyhow::Context;
use rust_pad_core::buffer::TextBuffer;
use rust_pad_core::cursor::{char_to_pos, pos_to_char};
use rust_pad_core::document::Document;
use rust_pad_core::search::{
    DocRevision, FolderSearchLimits, FolderSearchOutcome, SearchEngine, SearchMatch, SearchOptions,
};

use crate::dialogs::{FindReplaceAction, SearchScope};
use crate::io_worker::IoRequest;

use super::find_results::{FindAllResult, ResultSource};
use super::App;

/// A folder-search hit whose file must be opened before the editor can jump to
/// the match. Held while the async read is in flight.
#[derive(Debug, Clone)]
pub(crate) struct PendingFindNav {
    /// Canonical path of the file to open.
    pub path: PathBuf,
    /// Match char offsets and line, applied once the file loads.
    pub start: usize,
    pub end: usize,
    pub line: usize,
}

/// Runs a one-shot search over `buffer`, returning every match (empty on error
/// or empty query). Shared by Find All so each tab is searched identically
/// without duplicating the engine setup.
fn matches_for(buffer: &TextBuffer, options: &SearchOptions) -> Vec<SearchMatch> {
    let mut engine = SearchEngine::new();
    match engine.find_all(buffer, options) {
        Ok(()) => engine.matches,
        Err(_) => Vec::new(),
    }
}

/// Returns the text of `line` with any trailing line break stripped, or an
/// empty string when the line is out of range.
fn line_text_for(buffer: &TextBuffer, line: usize) -> String {
    match buffer.line(line) {
        Ok(slice) => slice.to_string().trim_end_matches(['\n', '\r']).to_string(),
        Err(_) => String::new(),
    }
}

/// Navigates a document's cursor to select the given match.
fn navigate_to_match(doc: &mut Document, mat: &SearchMatch) {
    let pos = char_to_pos(&doc.buffer, mat.start);
    doc.cursor.clear_selection();
    doc.cursor.move_to(pos, &doc.buffer);
    doc.cursor.start_selection();
    let end_pos = char_to_pos(&doc.buffer, mat.end);
    doc.cursor.move_to(end_pos, &doc.buffer);
    doc.scroll_to_cursor = true;
}

/// Returns `doc`'s id and content version, which together name its current
/// text.
fn doc_revision(doc: &Document) -> DocRevision {
    DocRevision {
        id: doc.id,
        version: doc.content_version,
    }
}

/// Returns the char index of the primary selection's start, or of the caret
/// when nothing is selected (0 when the position is outside the text).
fn selection_start_char(doc: &Document) -> usize {
    let pos = doc
        .cursor
        .selection()
        .map(|sel| sel.start())
        .unwrap_or(doc.cursor.position);
    pos_to_char(&doc.buffer, pos).unwrap_or(0)
}

/// Replaces every match `engine` holds in `doc` as one undo step and returns
/// how many it replaced. Before the step is recorded, the primary caret is
/// clamped to the new text and its selection is cleared, so the primary
/// cursor's recorded position is never past the end of a shortened line, and
/// the secondary cursors are removed, since the replacements moved the text
/// they pointed at. Records nothing when there is no match, or when the text
/// comes out unchanged; otherwise undoing the step brings the secondary
/// cursors back.
fn replace_all_as_one_step(
    doc: &mut Document,
    engine: &mut SearchEngine,
    replacement: &str,
    options: &SearchOptions,
) -> anyhow::Result<usize> {
    if engine.matches.is_empty() {
        return Ok(0);
    }
    let snapshot = doc.snapshot_for_undo();
    let count = engine
        .replace_all(&mut doc.buffer, replacement, options)
        .context("failed to replace the matches")?;
    doc.cursor.move_to(doc.cursor.position, &doc.buffer);
    doc.cursor.clear_selection();
    doc.clear_secondary_cursors();
    doc.record_undo_from_snapshot(snapshot);
    Ok(count)
}

/// Builds a user-facing notice about truncation and skipped files, or `None`
/// when the folder search covered everything (so partial results are never
/// presented as complete).
fn folder_search_notice(outcome: &FolderSearchOutcome) -> Option<String> {
    let skipped = outcome.skipped_too_large
        + outcome.skipped_binary
        + outcome.skipped_out_of_root
        + outcome.unreadable;
    if !outcome.truncated && skipped == 0 {
        return None;
    }
    let mut parts = Vec::new();
    if outcome.truncated {
        parts.push("results truncated at the search limit; narrow your search".to_string());
    }
    if skipped > 0 {
        parts.push(format!(
            "{skipped} file(s) skipped (binary, too large, or outside the folder)"
        ));
    }
    Some(parts.join("; "))
}

impl App {
    /// Dispatches a search action to the appropriate handler based on scope.
    pub(crate) fn handle_search_action(&mut self, action: FindReplaceAction) {
        // The folder picker is a UI action, not a query: it opens a dialog, is
        // never recorded in history, and never reaches the scope handlers.
        if action == FindReplaceAction::ChooseFolder {
            self.choose_search_folder();
            return;
        }
        // Record search history for actionable operations (not on every keystroke).
        match action {
            FindReplaceAction::FindNext
            | FindReplaceAction::FindPrev
            | FindReplaceAction::Replace
            | FindReplaceAction::ReplaceAll
            | FindReplaceAction::FindAll => {
                self.find_replace.record_search();
            }
            FindReplaceAction::Search | FindReplaceAction::ChooseFolder => {}
        }
        // Find All spans the chosen scope itself, so it is handled before the
        // per-scope split below.
        if action == FindReplaceAction::FindAll {
            if self.find_replace.scope == SearchScope::Folder {
                self.dispatch_folder_search();
            } else {
                self.collect_find_all();
            }
            return;
        }
        match self.find_replace.scope {
            SearchScope::CurrentTab => self.handle_search_current_tab(action),
            SearchScope::AllTabs => self.handle_search_all_tabs(action),
            // Folder scope only supports Find All (async); incremental actions
            // point the user at the button rather than searching a stale tab.
            SearchScope::Folder => {
                self.find_replace.status = "Press Find All to search the folder".to_string();
            }
        }
    }

    /// Primes a folder search for `folder`: stores it and switches to Folder
    /// scope. A pure state transition (no picker), so it is unit-testable
    /// without opening a GUI dialog.
    pub(crate) fn set_search_folder(&mut self, folder: PathBuf) {
        tracing::debug!(folder = ?folder, "search folder chosen");
        self.find_replace.folder_path = Some(folder);
        self.find_replace.scope = SearchScope::Folder;
        self.find_replace.status.clear();
    }

    /// Opens a native folder picker and, if the user chooses a folder, primes a
    /// folder search for it. Blocking on the UI thread, matching the workspace
    /// folder picker (`add_folder_to_workspace`). Seeded from the current search
    /// folder when it still exists, else the configured default directory. Not
    /// called from tests (it would open a real dialog).
    fn choose_search_folder(&mut self) {
        let mut dialog = rfd::FileDialog::new();
        let seed = self
            .find_replace
            .folder_path
            .as_deref()
            .filter(|p| p.is_dir())
            .map(std::path::Path::to_path_buf)
            .or_else(|| self.file_dialog.resolve_directory());
        if let Some(dir) = seed {
            dialog = dialog.set_directory(&dir);
        }
        if let Some(folder) = dialog.pick_folder() {
            self.set_search_folder(folder);
        }
    }

    /// Dispatches an off-thread folder search for the primed folder + query.
    ///
    /// The folder is canonicalized here (UI thread); the worker re-checks
    /// containment per file. A generation token lets a later search supersede
    /// this one when its result arrives out of order.
    fn dispatch_folder_search(&mut self) {
        let Some(folder) = self.find_replace.folder_path.clone() else {
            self.find_replace.status = "Choose a folder to search".to_string();
            return;
        };
        let query = self.find_replace.find_text.clone();
        if query.trim().is_empty() {
            self.find_replace.status = "Enter text to search".to_string();
            return;
        }
        let canonical = match std::fs::canonicalize(&folder) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "[FS01] Folder search refused: canonicalize");
                crate::problem_log::warn_problem(
                    "[FS01] Folder search refused: the folder could not be resolved.",
                );
                self.find_replace.status = "Folder is not accessible".to_string();
                return;
            }
        };

        let mut limits = FolderSearchLimits::default();
        if let Some(max) = self.max_file_size_bytes {
            limits.max_file_size_bytes = max;
        }
        // Sync the query into the options: `options.query` is only refreshed
        // inside `FindReplaceDialog::show`, but folder searches are dispatched
        // from the sidebar/tab menus outside that render pass.
        let mut options = self.find_replace.options.clone();
        options.query = query.clone();
        self.folder_search_generation = self.folder_search_generation.wrapping_add(1);
        let generation = self.folder_search_generation;
        tracing::info!(generation, "folder search dispatched");
        tracing::debug!(root = ?canonical, query = %query, "folder search dispatched");
        self.find_replace.status = "Searching folder…".to_string();
        self.io_worker.send(IoRequest::SearchFolder {
            generation,
            root: canonical,
            options,
            limits,
        });
    }

    /// Populates the results panel from a completed folder search. Stale
    /// results (superseded generation) are dropped by the caller.
    pub(crate) fn populate_folder_search_results(
        &mut self,
        root: &Path,
        outcome: FolderSearchOutcome,
    ) {
        let query = self.find_replace.find_text.clone();
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string());
        let scope_label = format!("folder \"{root_name}\"");

        let results: Vec<FindAllResult> = outcome
            .hits
            .iter()
            .map(|h| {
                let label = h
                    .path
                    .strip_prefix(root)
                    .unwrap_or(&h.path)
                    .to_string_lossy()
                    .into_owned();
                FindAllResult {
                    source: ResultSource::File(h.path.clone()),
                    location_label: label,
                    line: h.line,
                    col: h.col,
                    match_start: h.match_start,
                    match_end: h.match_end,
                    line_text: h.line_text.clone(),
                }
            })
            .collect();

        let count = results.len();
        let notice = folder_search_notice(&outcome);
        self.find_results.set(query, scope_label, notice, results);
        self.find_replace.status = if count == 0 {
            "No matches".to_string()
        } else {
            format!("{count} matches")
        };
        tracing::info!(
            files_visited = outcome.files_visited,
            hits = count,
            skipped_too_large = outcome.skipped_too_large,
            skipped_binary = outcome.skipped_binary,
            skipped_out_of_root = outcome.skipped_out_of_root,
            unreadable = outcome.unreadable,
            truncated = outcome.truncated,
            "folder search complete"
        );
    }

    /// Collects every match in the active scope (current tab or all open tabs)
    /// into the Find Results panel and shows it.
    pub(crate) fn collect_find_all(&mut self) {
        let options = self.find_replace.options.clone();
        let query = self.find_replace.find_text.clone();
        let all_tabs = self.find_replace.scope == SearchScope::AllTabs;

        let mut results = Vec::new();
        if !query.trim().is_empty() {
            let tab_indices: Vec<usize> = if all_tabs {
                (0..self.tabs.tab_count()).collect()
            } else {
                vec![self.tabs.active]
            };
            for tab_index in tab_indices {
                let doc = &self.tabs.documents[tab_index];
                let title = doc.title.clone();
                for m in matches_for(&doc.buffer, &options) {
                    let pos = char_to_pos(&doc.buffer, m.start);
                    results.push(FindAllResult {
                        source: ResultSource::Tab(tab_index),
                        location_label: title.clone(),
                        line: pos.line,
                        col: pos.col,
                        match_start: m.start,
                        match_end: m.end,
                        line_text: line_text_for(&doc.buffer, pos.line),
                    });
                }
            }
        }

        let count = results.len();
        let scope_label = if all_tabs { "all tabs" } else { "current tab" }.to_string();
        self.find_results
            .set(query.clone(), scope_label, None, results);
        self.find_replace.status = if query.trim().is_empty() {
            "Enter text to search".to_string()
        } else if count == 0 {
            "No matches".to_string()
        } else {
            format!("{count} matches")
        };
    }

    /// Jumps to the Find Results entry at `idx`, selecting the match. Open-tab
    /// results activate the tab directly; on-disk (folder-search) results open
    /// the file first, then navigate once it loads.
    pub(crate) fn navigate_to_find_result(&mut self, idx: usize) {
        let (source, start, end, line) = match self.find_results.result(idx) {
            Some(r) => (r.source.clone(), r.match_start, r.match_end, r.line),
            None => return,
        };
        match source {
            ResultSource::Tab(tab_index) => {
                self.navigate_open_tab_to_match(tab_index, start, end, line);
            }
            ResultSource::File(path) => {
                self.navigate_file_to_match(path, start, end, line);
            }
        }
        // Hand the keyboard to the editor so arrows move the cursor, not the tree.
        self.workspace_sidebar.kbd_active = false;
    }

    /// Selects the match in an already-open tab, clamping stale offsets.
    fn navigate_open_tab_to_match(
        &mut self,
        tab_index: usize,
        start: usize,
        end: usize,
        line: usize,
    ) {
        if tab_index >= self.tabs.tab_count() {
            return;
        }
        self.tabs.active = tab_index;
        let doc = &mut self.tabs.documents[tab_index];
        let len = doc.buffer.len_chars();
        if start > len {
            return; // offset no longer valid after edits; skip rather than mis-select
        }
        let mat = SearchMatch {
            start,
            end: end.min(len),
            line,
        };
        navigate_to_match(doc, &mat);
    }

    /// Navigates to a match in an on-disk file. Switches to it if already open,
    /// otherwise opens it and defers the navigation to when the read completes.
    fn navigate_file_to_match(&mut self, path: PathBuf, start: usize, end: usize, line: usize) {
        if let Some(idx) = self
            .tabs
            .documents
            .iter()
            .position(|d| d.file_path.as_deref() == Some(path.as_path()))
        {
            self.navigate_open_tab_to_match(idx, start, end, line);
            return;
        }
        self.pending_find_nav = Some(PendingFindNav {
            path: path.clone(),
            start,
            end,
            line,
        });
        self.open_file_path(&path);
    }

    /// Applies a deferred folder-search navigation once the file's tab exists.
    /// Called from the I/O response handler after a `FileRead` lands.
    pub(crate) fn apply_pending_find_nav(&mut self, path: &std::path::Path) {
        let Some(nav) = self.pending_find_nav.take_if(|n| n.path.as_path() == path) else {
            return;
        };
        if let Some(idx) = self
            .tabs
            .documents
            .iter()
            .position(|d| d.file_path.as_deref() == Some(path))
        {
            self.navigate_open_tab_to_match(idx, nav.start, nav.end, nav.line);
        }
    }

    /// Clears a deferred folder-search navigation whose file failed to open.
    pub(crate) fn clear_pending_find_nav(&mut self, path: &std::path::Path) {
        if self
            .pending_find_nav
            .as_ref()
            .is_some_and(|n| n.path.as_path() == path)
        {
            self.pending_find_nav = None;
        }
    }

    /// Handles search/replace within the active tab only.
    pub(crate) fn handle_search_current_tab(&mut self, action: FindReplaceAction) {
        match action {
            // Handled in `handle_search_action` before scope dispatch.
            FindReplaceAction::FindAll | FindReplaceAction::ChooseFolder => {}
            FindReplaceAction::Search => {
                let doc = self.tabs.active_doc_mut();
                if let Err(e) = self.find_replace.engine.find_all_versioned(
                    &doc.buffer,
                    &self.find_replace.options,
                    Some(doc_revision(doc)),
                ) {
                    self.find_replace.status = format!("Error: {e}");
                } else {
                    let count = self.find_replace.engine.match_count();
                    if count == 0 && !self.find_replace.find_text.is_empty() {
                        self.find_replace.status = "No matches".to_string();
                    } else {
                        self.find_replace.status = format!("{count} matches");
                    }
                }
            }
            FindReplaceAction::FindNext => {
                let doc = self.tabs.active_doc_mut();
                let _ = self.find_replace.engine.find_all_versioned(
                    &doc.buffer,
                    &self.find_replace.options,
                    Some(doc_revision(doc)),
                );

                let cursor_char = pos_to_char(&doc.buffer, doc.cursor.position).unwrap_or(0);
                if let Some(idx) = self.find_replace.engine.find_next(cursor_char) {
                    let total = self.find_replace.engine.match_count();
                    self.find_replace.status = format!("{}/{total} matches", idx + 1);
                    navigate_to_match(doc, &self.find_replace.engine.matches[idx].clone());
                } else {
                    self.find_replace.status = "No matches".to_string();
                }
            }
            FindReplaceAction::FindPrev => {
                let doc = self.tabs.active_doc_mut();
                let _ = self.find_replace.engine.find_all_versioned(
                    &doc.buffer,
                    &self.find_replace.options,
                    Some(doc_revision(doc)),
                );

                // Use the selection start (not cursor/end) so FindPrev moves
                // backward past the currently selected match instead of re-finding it.
                let cursor_char = selection_start_char(doc);
                if let Some(idx) = self.find_replace.engine.find_prev(cursor_char) {
                    let total = self.find_replace.engine.match_count();
                    self.find_replace.status = format!("{}/{total} matches", idx + 1);
                    navigate_to_match(doc, &self.find_replace.engine.matches[idx].clone());
                } else {
                    self.find_replace.status = "No matches".to_string();
                }
            }
            FindReplaceAction::Replace => self.handle_replace_current(),
            FindReplaceAction::ReplaceAll => {
                let replacement = self.find_replace.replace_text.clone();
                let options = self.find_replace.options.clone();
                let doc = self.tabs.active_doc_mut();
                let engine = &mut self.find_replace.engine;
                if let Err(e) =
                    engine.find_all_versioned(&doc.buffer, &options, Some(doc_revision(doc)))
                {
                    self.find_replace.status = format!("Error: {e}");
                    return;
                }
                match replace_all_as_one_step(doc, engine, &replacement, &options) {
                    Ok(count) => {
                        self.find_replace.status = format!("Replaced {count} occurrences");
                    }
                    Err(e) => {
                        self.find_replace.status = format!("Error: {e:#}");
                    }
                }
            }
        }
    }

    /// Handles search/replace across all open tabs.
    pub(crate) fn handle_search_all_tabs(&mut self, action: FindReplaceAction) {
        match action {
            // Handled in `handle_search_action` before scope dispatch.
            FindReplaceAction::FindAll | FindReplaceAction::ChooseFolder => {}
            FindReplaceAction::Search => {
                // Count matches across all tabs
                let mut total = 0usize;
                let mut had_error = false;
                let mut error_msg = String::new();

                for doc in &self.tabs.documents {
                    let mut engine = SearchEngine::new();
                    match engine.find_all(&doc.buffer, &self.find_replace.options) {
                        Ok(()) => total += engine.match_count(),
                        Err(e) => {
                            had_error = true;
                            error_msg = format!("Error: {e}");
                        }
                    }
                }

                // Also run search on active tab to keep engine in sync for navigation
                let active_doc = self.tabs.active_doc_mut();
                let _ = self
                    .find_replace
                    .engine
                    .find_all(&active_doc.buffer, &self.find_replace.options);

                if had_error {
                    self.find_replace.status = error_msg;
                } else if total == 0 && !self.find_replace.find_text.is_empty() {
                    self.find_replace.status = "No matches in any tab".to_string();
                } else {
                    let tab_count = self.tabs.tab_count();
                    self.find_replace.status = format!("{total} matches across {tab_count} tabs");
                }
            }
            FindReplaceAction::FindNext => {
                let tab_count = self.tabs.tab_count();

                // First try to find next in active tab
                {
                    let doc = self.tabs.active_doc_mut();
                    let _ = self
                        .find_replace
                        .engine
                        .find_all(&doc.buffer, &self.find_replace.options);
                    let cursor_char = pos_to_char(&doc.buffer, doc.cursor.position).unwrap_or(0);

                    if let Some(idx) = self.find_replace.engine.find_next(cursor_char) {
                        let mat = self.find_replace.engine.matches[idx].clone();
                        if mat.start >= cursor_char || tab_count == 1 {
                            let total = self.find_replace.engine.match_count();
                            self.find_replace.status = format!("{}/{total} matches", idx + 1);
                            navigate_to_match(doc, &mat);
                            return;
                        }
                    }
                }

                // Try subsequent tabs
                if let Some((tab_idx, engine, match_idx)) = self.find_match_in_other_tabs(true, 0) {
                    let total = engine.match_count();
                    let title = self.tabs.documents[tab_idx].title.clone();
                    navigate_to_match(
                        &mut self.tabs.documents[tab_idx],
                        &engine.matches[match_idx].clone(),
                    );
                    self.tabs.active = tab_idx;
                    self.find_replace.engine = engine;
                    self.find_replace.status =
                        format!("{}/{total} matches (tab: {title})", match_idx + 1);
                    return;
                }

                self.find_replace.status = "No matches in any tab".to_string();
            }
            FindReplaceAction::FindPrev => {
                let tab_count = self.tabs.tab_count();

                // First try to find prev in active tab
                {
                    let doc = self.tabs.active_doc_mut();
                    let _ = self
                        .find_replace
                        .engine
                        .find_all(&doc.buffer, &self.find_replace.options);
                    let cursor_char = selection_start_char(doc);

                    if let Some(idx) = self.find_replace.engine.find_prev(cursor_char) {
                        let mat = self.find_replace.engine.matches[idx].clone();
                        if mat.start < cursor_char || tab_count == 1 {
                            let total = self.find_replace.engine.match_count();
                            self.find_replace.status = format!("{}/{total} matches", idx + 1);
                            navigate_to_match(doc, &mat);
                            return;
                        }
                    }
                }

                // Try previous tabs (last match in each tab)
                if let Some((tab_idx, mut engine, match_idx)) =
                    self.find_match_in_other_tabs(false, usize::MAX)
                {
                    let total = engine.match_count();
                    let title = self.tabs.documents[tab_idx].title.clone();
                    navigate_to_match(
                        &mut self.tabs.documents[tab_idx],
                        &engine.matches[match_idx].clone(),
                    );
                    engine.current_match = Some(match_idx);
                    self.tabs.active = tab_idx;
                    self.find_replace.engine = engine;
                    self.find_replace.status =
                        format!("{}/{total} matches (tab: {title})", match_idx + 1);
                    return;
                }

                self.find_replace.status = "No matches in any tab".to_string();
            }
            FindReplaceAction::Replace => self.handle_replace_current(),
            FindReplaceAction::ReplaceAll => {
                // Replace in all tabs
                let replacement = self.find_replace.replace_text.clone();
                let options = self.find_replace.options.clone();
                let mut total_replaced = 0usize;
                let mut had_error = false;
                let mut error_msg = String::new();

                for doc in &mut self.tabs.documents {
                    let mut engine = SearchEngine::new();
                    // The search fails only on the pattern, never on the text,
                    // so the first tab reports it before any tab is changed.
                    if let Err(e) = engine.find_all(&doc.buffer, &options) {
                        self.find_replace.status = format!("Error: {e}");
                        return;
                    }
                    match replace_all_as_one_step(doc, &mut engine, &replacement, &options) {
                        Ok(count) => total_replaced += count,
                        Err(e) => {
                            had_error = true;
                            error_msg = format!("Error: {e:#}");
                        }
                    }
                }

                // Re-sync the main engine with the active tab
                let active_doc = self.tabs.active_doc_mut();
                let _ = self
                    .find_replace
                    .engine
                    .find_all(&active_doc.buffer, &self.find_replace.options);

                if had_error {
                    self.find_replace.status = error_msg;
                } else {
                    self.find_replace.status =
                        format!("Replaced {total_replaced} occurrences across all tabs");
                }
            }
        }
    }

    /// Replaces one match in the active tab's current text: the selected
    /// match, or the first one after the caret (wrapping to the first match).
    /// Leaves only the caret, after the inserted text, and brings it into
    /// view, with the engine's current match set to the one the next Replace
    /// takes. When the replacement changed the text, undoing it brings back
    /// any secondary cursors.
    fn handle_replace_current(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let replacement = self.find_replace.replace_text.clone();
        let options = self.find_replace.options.clone();
        let engine = &mut self.find_replace.engine;
        if let Err(e) = engine.find_all_versioned(&doc.buffer, &options, Some(doc_revision(doc))) {
            self.find_replace.status = format!("Error: {e}");
            return;
        }
        let Some(match_end) = engine
            .find_next(selection_start_char(doc))
            .and_then(|idx| engine.matches.get(idx))
            .map(|mat| mat.end)
        else {
            self.find_replace.status = "No match to replace".to_string();
            return;
        };
        let len_before = doc.buffer.len_chars();
        let snapshot = doc.snapshot_for_undo();
        match engine.replace_current(&mut doc.buffer, &replacement, &options) {
            Ok(true) => {
                // The end of the inserted text. The sum comes first so a
                // replacement longer than the match can't underflow.
                let caret = match_end + doc.buffer.len_chars() - len_before;
                doc.cursor.clear_selection();
                doc.cursor
                    .move_to(char_to_pos(&doc.buffer, caret), &doc.buffer);
                doc.clear_secondary_cursors();
                // The undo step sets the flag only when the text changed, and
                // the caret moved either way.
                doc.scroll_to_cursor = true;
                doc.record_undo_from_snapshot(snapshot);
                engine.find_next(caret);
                let count = engine.match_count();
                self.find_replace.status = format!("Replaced. {count} matches remaining");
            }
            Ok(false) => {
                self.find_replace.status = "No match to replace".to_string();
            }
            Err(e) => {
                self.find_replace.status = format!("Error: {e}");
            }
        }
    }

    /// Searches other tabs for a match, returning `(tab_index, engine, match_index)`.
    ///
    /// When `forward` is true, iterates tabs forward from the active tab and returns
    /// the first match (index 0). When false, iterates backward and returns the
    /// last match. `match_hint` of 0 selects the first match, `usize::MAX` selects
    /// the last.
    fn find_match_in_other_tabs(
        &self,
        forward: bool,
        match_hint: usize,
    ) -> Option<(usize, SearchEngine, usize)> {
        let tab_count = self.tabs.tab_count();
        let start_tab = self.tabs.active;

        for offset in 1..=tab_count {
            let tab_idx = if forward {
                (start_tab + offset) % tab_count
            } else {
                (start_tab + tab_count - offset) % tab_count
            };
            let doc = &self.tabs.documents[tab_idx];
            let mut engine = SearchEngine::new();
            if engine
                .find_all(&doc.buffer, &self.find_replace.options)
                .is_ok()
                && engine.match_count() > 0
            {
                let match_idx = if match_hint == 0 {
                    0
                } else {
                    engine.match_count() - 1
                };
                return Some((tab_idx, engine, match_idx));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_pad_core::cursor::{Cursor, Position};
    use rust_pad_core::document::Document;
    use rust_pad_core::search::SearchMatch;

    /// A search in one tab must not reuse another tab's match offsets. The two
    /// tabs share a `content_version`, so the engine's match cache has to
    /// distinguish them by document identity, not version alone.
    #[test]
    fn current_tab_search_rescans_after_switching_tabs() {
        use rust_pad_core::buffer::TextBuffer;
        let mut app = super::super::tests::test_app();

        // Tab A: "text" at char 0. Tab B: "text" at char 10.
        app.tabs.documents[0].buffer = TextBuffer::from("text here");
        app.tabs.documents[0].content_version = 5;
        app.tabs.new_tab();
        app.tabs.documents[1].buffer = TextBuffer::from("zzzz zzzz text");
        app.tabs.documents[1].content_version = 5;

        app.find_replace.find_text = "text".to_string();
        app.find_replace.options.query = "text".to_string();

        app.tabs.active = 0;
        app.handle_search_action(FindReplaceAction::Search);
        assert_eq!(app.find_replace.engine.matches[0].start, 0);

        app.tabs.active = 1;
        app.handle_search_action(FindReplaceAction::Search);
        assert_eq!(
            app.find_replace.engine.matches[0].start, 10,
            "Tab B must be re-searched, not reuse Tab A's stale match offsets"
        );
    }

    #[test]
    fn test_navigate_to_match_sets_scroll_to_cursor() {
        let mut doc = Document::new();
        doc.insert_text("hello world");
        doc.scroll_to_cursor = false; // reset after insert
        let mat = SearchMatch {
            start: 6,
            end: 11,
            line: 0,
        };
        navigate_to_match(&mut doc, &mat);
        assert!(doc.scroll_to_cursor);
    }

    fn file_hit(path: PathBuf) -> FindAllResult {
        FindAllResult {
            source: ResultSource::File(path),
            location_label: "f.txt".to_string(),
            line: 0,
            col: 6,
            match_start: 6,
            match_end: 10,
            line_text: "alpha beta".to_string(),
        }
    }

    #[test]
    fn folder_result_navigation_defers_until_file_opens() {
        let mut app = super::super::tests::test_app();
        let path = std::env::temp_dir().join("rust_pad_no_such_file_xyz.txt");
        app.find_results.set(
            "beta".to_string(),
            "folder \"x\"".to_string(),
            None,
            vec![file_hit(path.clone())],
        );

        app.navigate_to_find_result(0);
        assert!(
            app.pending_find_nav.is_some(),
            "opening a not-yet-open file must defer the jump"
        );

        // A read failure for that path drops the deferred navigation.
        app.clear_pending_find_nav(&path);
        assert!(app.pending_find_nav.is_none());
    }

    #[test]
    fn folder_result_navigation_selects_already_open_file_directly() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "alpha beta\n").unwrap();

        let mut app = super::super::tests::test_app();
        app.tabs.open_file(&file).unwrap();
        let target = app
            .tabs
            .documents
            .iter()
            .position(|d| d.file_path.as_deref() == Some(file.as_path()))
            .unwrap();

        // Move focus to another tab so navigation has to switch back.
        app.tabs.new_tab();
        app.tabs.switch_to(app.tabs.tab_count() - 1);

        app.find_results.set(
            "beta".to_string(),
            "folder \"x\"".to_string(),
            None,
            vec![file_hit(file.clone())],
        );
        app.navigate_to_find_result(0);

        assert_eq!(app.tabs.active, target, "jumps straight to the open file");
        assert!(
            app.pending_find_nav.is_none(),
            "no deferral for an open file"
        );
    }

    #[test]
    fn set_search_folder_switches_scope_and_clears_status() {
        let mut app = super::super::tests::test_app();
        app.find_replace.status = "stale".to_string();
        app.set_search_folder(PathBuf::from("root/sub"));
        assert_eq!(app.find_replace.scope, SearchScope::Folder);
        assert_eq!(
            app.find_replace.folder_path.as_deref(),
            Some(Path::new("root/sub"))
        );
        assert!(
            app.find_replace.status.is_empty(),
            "choosing a folder clears the stale status"
        );
    }

    #[test]
    fn set_search_folder_replaces_previous_folder() {
        let mut app = super::super::tests::test_app();
        app.set_search_folder(PathBuf::from("a"));
        app.set_search_folder(PathBuf::from("b"));
        assert_eq!(
            app.find_replace.folder_path.as_deref(),
            Some(Path::new("b"))
        );
    }

    #[test]
    fn folder_search_notice_summarizes_truncation_and_skips() {
        assert!(folder_search_notice(&FolderSearchOutcome::default()).is_none());

        let truncated = FolderSearchOutcome {
            truncated: true,
            ..Default::default()
        };
        assert!(folder_search_notice(&truncated)
            .unwrap()
            .contains("truncated"));

        let skipped = FolderSearchOutcome {
            skipped_binary: 2,
            skipped_too_large: 1,
            ..Default::default()
        };
        assert!(folder_search_notice(&skipped).unwrap().contains("3 file"));
    }

    #[test]
    fn populate_folder_search_results_maps_file_hits() {
        let mut app = super::super::tests::test_app();
        app.find_replace.find_text = "hi".to_string();
        let hit = rust_pad_core::search::FolderSearchHit {
            path: PathBuf::from("root/sub/f.txt"),
            line: 3,
            col: 1,
            match_start: 10,
            match_end: 12,
            line_text: "hi there".to_string(),
        };
        let outcome = FolderSearchOutcome {
            hits: vec![hit],
            truncated: true,
            ..Default::default()
        };
        app.populate_folder_search_results(Path::new("root"), outcome);

        assert!(app.find_results.visible);
        assert_eq!(app.find_results.len(), 1);
        let r = app.find_results.result(0).unwrap();
        assert_eq!(
            r.source,
            ResultSource::File(PathBuf::from("root/sub/f.txt"))
        );
        assert!(r.location_label.contains("f.txt") && !r.location_label.contains("root"));
        assert_eq!((r.line, r.col), (3, 1));
    }

    fn set_query(app: &mut App, query: &str) {
        app.find_replace.find_text = query.to_string();
        app.find_replace.options.query = query.to_string();
    }

    fn replace_app(text: &str, query: &str, replacement: &str) -> App {
        let mut app = super::super::tests::test_app();
        app.tabs.active_doc_mut().insert_text(text);
        set_query(&mut app, query);
        app.find_replace.replace_text = replacement.to_string();
        app
    }

    #[test]
    fn replace_bumps_the_content_version() {
        let mut app = replace_app("hello world", "hello", "hi");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        let before = app.tabs.active_doc().content_version;

        app.handle_search_action(FindReplaceAction::Replace);

        assert_ne!(app.tabs.active_doc().content_version, before);
    }

    #[test]
    fn replace_all_in_the_current_tab_bumps_the_content_version() {
        let mut app = replace_app("foo bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        let before = app.tabs.active_doc().content_version;

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_ne!(app.tabs.active_doc().content_version, before);
    }

    #[test]
    fn replace_all_across_tabs_bumps_only_the_tabs_it_changed() {
        let mut app = replace_app("foo", "foo", "X");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("bar");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);
        let changed_before = app.tabs.documents[0].content_version;
        let unchanged_before = app.tabs.documents[1].content_version;

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_ne!(app.tabs.documents[0].content_version, changed_before);
        assert_eq!(app.tabs.documents[1].content_version, unchanged_before);
    }

    #[test]
    fn a_save_that_completes_after_a_replace_all_keeps_the_tab_modified() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replace.txt");
        std::fs::write(&path, "foo bar").unwrap();
        let mut app = super::super::tests::test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text("foo ");
        set_query(&mut app, "foo");
        app.find_replace.replace_text = "X".to_string();
        app.handle_search_action(FindReplaceAction::Search);
        app.io_activity
            .pending_saves
            .push(crate::io_worker::PendingSave {
                path: path.clone(),
                content_version: app.tabs.active_doc().content_version,
            });

        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileSaved { path });
        app.handle_io_responses();

        assert!(app.tabs.active_doc().modified);
    }

    #[test]
    fn replace_all_in_an_untitled_tab_changes_the_session_signature() {
        let mut app = replace_app("foo bar", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        let before = app.session_snapshot_sig();

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_ne!(app.session_snapshot_sig(), before);
    }

    fn text_of(app: &App, tab: usize) -> String {
        app.tabs.documents[tab].buffer.to_string()
    }

    fn type_at_start(app: &mut App, text: &str) {
        let doc = app.tabs.active_doc_mut();
        doc.cursor.clear_selection();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.insert_text(text);
    }

    fn type_over(app: &mut App, start: usize, end: usize, text: &str) {
        let doc = app.tabs.active_doc_mut();
        navigate_to_match(
            doc,
            &SearchMatch {
                start,
                end,
                line: 0,
            },
        );
        doc.insert_text(text);
    }

    fn two_tab_app(first: &str, second: &str, query: &str, replacement: &str) -> App {
        let mut app = replace_app(first, query, replacement);
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text(second);
        app.tabs.switch_to(0);
        app
    }

    fn app_with_foo_on_lines_0_and_199(replacement: &str) -> App {
        let mut app = super::super::tests::test_app();
        let text = format!("foo\n{}foo", "x\n".repeat(198));
        app.tabs.active_doc_mut().buffer = TextBuffer::from(text.as_str());
        set_query(&mut app, "foo");
        app.find_replace.replace_text = replacement.to_string();
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(150, 0), &doc.buffer);
        doc.scroll_to_cursor = false;
        app
    }

    #[test]
    fn replace_all_after_an_edit_replaces_the_current_matches() {
        let mut app = replace_app("foo bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        type_at_start(&mut app, "xx");

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 0), "xxX bar X");
    }

    #[test]
    fn replace_all_after_switching_tabs_replaces_only_in_the_active_tab() {
        let mut app = two_tab_app("foo here", "zz foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.tabs.switch_to(1);

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 1), "zz X");
        assert_eq!(text_of(&app, 0), "foo here");
    }

    #[test]
    fn replace_after_an_edit_replaces_the_first_match_after_the_caret() {
        let mut app = replace_app("foo bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::FindNext);
        type_at_start(&mut app, "zz");

        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(text_of(&app, 0), "zzX bar foo");
    }

    #[test]
    fn replace_after_switching_tabs_replaces_in_the_active_tab() {
        let mut app = two_tab_app("foo", "bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.tabs.switch_to(1);

        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(text_of(&app, 1), "bar X");
        assert_eq!(text_of(&app, 0), "foo");
    }

    #[test]
    fn replace_replaces_the_selected_match() {
        let mut app = replace_app("foo foo foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::FindNext);

        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(text_of(&app, 0), "foo X foo");
    }

    #[test]
    fn consecutive_replaces_move_forward_through_the_matches() {
        let mut app = replace_app("foo foo foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::FindNext);

        app.handle_search_action(FindReplaceAction::Replace);
        let engine = &app.find_replace.engine;
        let next_start = engine.current_match.map(|idx| engine.matches[idx].start);
        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(next_start, Some(6));
        assert_eq!(text_of(&app, 0), "foo X X");
    }

    #[test]
    fn a_replacement_containing_the_query_is_not_replaced_again() {
        let mut app = replace_app("foo foo", "foo", "foobar");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);

        app.handle_search_action(FindReplaceAction::Replace);
        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(text_of(&app, 0), "foobar foobar");
    }

    #[test]
    fn replace_brings_a_match_below_the_view_into_view() {
        let mut app = app_with_foo_on_lines_0_and_199("X");
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::Replace);

        let doc = app.tabs.active_doc();
        assert_eq!(line_text_for(&doc.buffer, 199), "X");
        assert_eq!(doc.cursor.position, Position::new(199, 1));
        assert!(doc.scroll_to_cursor);
    }

    #[test]
    fn replace_all_across_tabs_after_an_edit_replaces_the_current_matches() {
        let mut app = replace_app("foo", "foo", "X");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);
        type_at_start(&mut app, "zz");

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 0), "zzX");
    }

    #[test]
    fn replace_all_after_the_matches_were_edited_away_replaces_nothing() {
        let mut app = replace_app("foo bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        type_over(&mut app, 0, 3, "baz");
        type_over(&mut app, 8, 11, "baz");
        let before = app.tabs.active_doc().content_version;

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert!(app.find_replace.status.contains("0 occurrences"));
        assert_eq!(text_of(&app, 0), "baz bar baz");
        assert_eq!(app.tabs.active_doc().content_version, before);
    }

    #[test]
    fn replace_with_an_invalid_regex_reports_the_error_and_changes_nothing() {
        let mut app = replace_app("foo bar", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.find_replace.options.use_regex = true;
        set_query(&mut app, "[invalid(");
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::Replace);

        assert!(app.find_replace.status.starts_with("Error:"));
        assert_eq!(text_of(&app, 0), "foo bar");
    }

    #[test]
    fn replace_all_with_an_invalid_regex_reports_the_error_and_changes_nothing() {
        let mut app = replace_app("foo bar", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.find_replace.options.use_regex = true;
        set_query(&mut app, "[invalid(");
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert!(app.find_replace.status.starts_with("Error:"));
        assert_eq!(text_of(&app, 0), "foo bar");
    }

    fn replace_then_undo(text: &str) -> App {
        let mut app = replace_app(text, "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::Replace);
        app.tabs.active_doc_mut().undo();
        app
    }

    fn replace_all_then_undo(text: &str) -> App {
        let mut app = replace_app(text, "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.tabs.active_doc_mut().undo();
        app
    }

    #[test]
    fn undo_after_replace_restores_the_text_and_the_caret() {
        let app = replace_then_undo("foo bar foo");

        assert_eq!(text_of(&app, 0), "foo bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 3));
    }

    #[test]
    fn redo_after_undoing_a_replace_reapplies_it() {
        let mut app = replace_then_undo("foo bar foo");

        app.tabs.active_doc_mut().redo();

        assert_eq!(text_of(&app, 0), "X bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 1));
    }

    #[test]
    fn undo_after_replace_all_restores_the_text_and_the_caret() {
        let app = replace_all_then_undo("foo bar foo");

        assert_eq!(text_of(&app, 0), "foo bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 11));
    }

    #[test]
    fn redo_after_undoing_a_replace_all_reapplies_it() {
        let mut app = replace_all_then_undo("foo bar foo");

        app.tabs.active_doc_mut().redo();

        assert_eq!(text_of(&app, 0), "X bar X");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 7));
    }

    #[test]
    fn replace_all_across_tabs_is_one_undo_step_in_each_changed_tab() {
        let mut app = super::super::tests::test_app();
        app.tabs.active_doc_mut().buffer = TextBuffer::from("foo foo");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().buffer = TextBuffer::from("foo");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().buffer = TextBuffer::from("bar");
        set_query(&mut app, "foo");
        app.find_replace.replace_text = "X".to_string();
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.tabs.documents[0].undo();
        app.tabs.documents[1].undo();

        assert_eq!(text_of(&app, 0), "foo foo");
        assert!(!app.tabs.documents[0].history.can_undo());
        assert_eq!(text_of(&app, 1), "foo");
        assert!(!app.tabs.documents[1].history.can_undo());
        assert!(!app.tabs.documents[2].history.can_undo());
    }

    #[test]
    fn undoing_past_a_replace_all_restores_the_earlier_edit_too() {
        let mut app = replace_all_then_undo("foo bar foo");

        app.tabs.active_doc_mut().undo();

        assert_eq!(text_of(&app, 0), "");
    }

    #[test]
    fn undo_after_replace_all_with_a_secondary_cursor_restores_every_cursor() {
        let mut app = replace_app("foo foo", "foo", "X");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        let mut secondary = rust_pad_core::cursor::Cursor::new();
        secondary.move_to(Position::new(0, 4), &doc.buffer);
        doc.add_secondary_cursor(secondary);
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.tabs.active_doc_mut().undo();

        let doc = app.tabs.active_doc();
        assert_eq!(text_of(&app, 0), "foo foo");
        assert_eq!(doc.cursor.position, Position::new(0, 0));
        let secondaries: Vec<Position> = doc.secondary_cursors.iter().map(|c| c.position).collect();
        assert_eq!(secondaries, vec![Position::new(0, 4)]);
    }

    fn place_cursors(doc: &mut Document, primary: Position, secondary: Position) {
        doc.cursor.clear_selection();
        doc.cursor.move_to(primary, &doc.buffer);
        let mut cursor = Cursor::new();
        cursor.move_to(secondary, &doc.buffer);
        doc.add_secondary_cursor(cursor);
    }

    fn secondary_positions(app: &App, tab: usize) -> Vec<Position> {
        app.tabs.documents[tab]
            .secondary_cursors
            .iter()
            .map(|c| c.position)
            .collect()
    }

    fn content_versions(app: &App) -> Vec<u64> {
        app.tabs
            .documents
            .iter()
            .map(|d| d.content_version)
            .collect()
    }

    fn app_with_a_secondary_before_the_second_foo() -> App {
        let mut app = replace_app("foo bar foo", "foo", "X");
        place_cursors(
            app.tabs.active_doc_mut(),
            Position::new(0, 0),
            Position::new(0, 8),
        );
        app.handle_search_action(FindReplaceAction::Search);
        app
    }

    #[test]
    fn replace_all_across_tabs_with_an_invalid_regex_reports_the_error() {
        let mut app = two_tab_app("foo bar", "foo", "foo", "X");
        app.find_replace.scope = SearchScope::AllTabs;
        app.find_replace.options.use_regex = true;
        set_query(&mut app, "[invalid(");
        let versions_before = content_versions(&app);

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(app.find_replace.status, "Error: invalid search pattern");
        assert_eq!(text_of(&app, 0), "foo bar");
        assert_eq!(text_of(&app, 1), "foo");
        assert_eq!(content_versions(&app), versions_before);
    }

    #[test]
    fn replace_with_a_secondary_cursor_leaves_only_the_primary_caret() {
        let mut app = app_with_a_secondary_before_the_second_foo();

        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(text_of(&app, 0), "X bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 1));
        assert!(secondary_positions(&app, 0).is_empty());
    }

    #[test]
    fn replace_with_no_match_keeps_the_secondary_cursor() {
        let mut app = replace_app("foo bar foo", "zzz", "X");
        place_cursors(
            app.tabs.active_doc_mut(),
            Position::new(0, 0),
            Position::new(0, 8),
        );

        app.handle_search_action(FindReplaceAction::Replace);

        assert_eq!(app.find_replace.status, "No match to replace");
        assert_eq!(secondary_positions(&app, 0), vec![Position::new(0, 8)]);
    }

    #[test]
    fn replace_all_with_a_secondary_cursor_leaves_only_the_primary_caret() {
        let mut app = app_with_a_secondary_before_the_second_foo();

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 0), "X bar X");
        assert!(secondary_positions(&app, 0).is_empty());
    }

    #[test]
    fn replace_all_across_tabs_clears_secondary_cursors_only_in_changed_tabs() {
        let mut app = two_tab_app("foo foo", "bar", "foo", "X");
        place_cursors(
            &mut app.tabs.documents[0],
            Position::new(0, 0),
            Position::new(0, 4),
        );
        place_cursors(
            &mut app.tabs.documents[1],
            Position::new(0, 0),
            Position::new(0, 2),
        );
        app.find_replace.scope = SearchScope::AllTabs;

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 0), "X X");
        assert!(secondary_positions(&app, 0).is_empty());
        assert_eq!(text_of(&app, 1), "bar");
        assert_eq!(secondary_positions(&app, 1), vec![Position::new(0, 2)]);
    }

    #[test]
    fn undo_after_replace_with_a_secondary_cursor_restores_every_cursor() {
        let mut app = app_with_a_secondary_before_the_second_foo();

        app.handle_search_action(FindReplaceAction::Replace);
        app.tabs.active_doc_mut().undo();

        assert_eq!(text_of(&app, 0), "foo bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 0));
        assert_eq!(secondary_positions(&app, 0), vec![Position::new(0, 8)]);
    }

    #[test]
    fn redo_after_undoing_a_replace_with_a_secondary_cursor_leaves_only_the_primary_caret() {
        let mut app = app_with_a_secondary_before_the_second_foo();
        app.handle_search_action(FindReplaceAction::Replace);
        app.tabs.active_doc_mut().undo();

        app.tabs.active_doc_mut().redo();

        assert_eq!(text_of(&app, 0), "X bar foo");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 1));
        assert!(secondary_positions(&app, 0).is_empty());
    }

    #[test]
    fn redo_after_undoing_a_replace_all_with_a_secondary_cursor_leaves_only_the_primary_caret() {
        let mut app = app_with_a_secondary_before_the_second_foo();
        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.tabs.active_doc_mut().undo();

        app.tabs.active_doc_mut().redo();

        assert_eq!(text_of(&app, 0), "X bar X");
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 0));
        assert!(secondary_positions(&app, 0).is_empty());
    }

    #[test]
    fn replace_all_that_leaves_the_text_unchanged_keeps_find_next_working() {
        let mut app = super::super::tests::test_app();
        app.tabs.active_doc_mut().buffer = TextBuffer::from("foo bar foo");
        set_query(&mut app, "foo");
        app.find_replace.replace_text = "foo".to_string();
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::ReplaceAll);
        app.handle_search_action(FindReplaceAction::FindNext);

        let doc = app.tabs.active_doc();
        assert!(!doc.modified);
        assert!(!doc.history.can_undo());
        assert_eq!(doc.selected_text().as_deref(), Some("foo"));
        assert_eq!(app.find_replace.status, "1/2 matches");
    }

    #[test]
    fn an_identical_replacement_still_brings_the_caret_into_view() {
        let mut app = app_with_foo_on_lines_0_and_199("foo");
        let before = text_of(&app, 0);
        app.handle_search_action(FindReplaceAction::Search);

        app.handle_search_action(FindReplaceAction::Replace);

        let doc = app.tabs.active_doc();
        assert_eq!(text_of(&app, 0), before);
        assert_eq!(doc.cursor.position, Position::new(199, 3));
        assert!(doc.scroll_to_cursor);
        assert!(!doc.modified);
        assert!(!doc.history.can_undo());
    }

    #[test]
    fn replace_all_after_find_next_leaves_no_selection() {
        let mut app = replace_app("foo bar foo", "foo", "X");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        let doc = app.tabs.active_doc();
        assert_eq!(text_of(&app, 0), "X bar X");
        assert_eq!(doc.cursor.selection_anchor, None);
    }

    fn press_shift_tab(doc: &mut Document) {
        let ctx = egui::Context::default();
        let theme = crate::editor::EditorTheme::default();
        let shift_tab = egui::Event::Key {
            key: egui::Key::Tab,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        };
        for events in [vec![], vec![], vec![shift_tab]] {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                focused: true,
                events,
                ..Default::default()
            };
            crate::test_support::run_headless(&ctx, raw, |ui| {
                let _ = crate::editor::EditorWidget::new(doc, &theme, None).show(ui);
            });
        }
    }

    fn indented_replace_app(text: &str) -> App {
        let mut app = super::super::tests::test_app();
        let doc = app.tabs.active_doc_mut();
        doc.indent_style = rust_pad_core::indent::IndentStyle::Spaces(2);
        doc.insert_text(text);
        set_query(&mut app, "foo");
        app.find_replace.replace_text = "X".to_string();
        app
    }

    #[test]
    fn replace_all_after_shift_tab_replaces_the_current_matches() {
        let mut app = indented_replace_app("  foo bar foo");
        app.handle_search_action(FindReplaceAction::Search);
        press_shift_tab(app.tabs.active_doc_mut());

        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(text_of(&app, 0), "X bar X");
    }

    #[test]
    fn undo_after_replace_then_shift_tab_restores_each_step() {
        let mut app = indented_replace_app("  foo bar");
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::Replace);
        press_shift_tab(app.tabs.active_doc_mut());

        app.tabs.active_doc_mut().undo();
        let after_first_undo = text_of(&app, 0);
        app.tabs.active_doc_mut().undo();

        assert_eq!(after_first_undo, "  X bar");
        assert_eq!(text_of(&app, 0), "  foo bar");
    }
}
