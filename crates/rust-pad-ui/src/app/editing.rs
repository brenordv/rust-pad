//! Text editing operations for the editor application.
//!
//! Bookmark navigation, case conversion, line operations (duplicate, move,
//! delete, sort), multi-cursor management, and indentation.

use rust_pad_core::buffer::TextBuffer;
use rust_pad_core::cursor::{char_to_pos, pos_to_char, Cursor, Position};
use rust_pad_core::document::Document;
use rust_pad_core::line_ops::{self, CaseConversion, SortOptions, SortOrder, TrimMode};

use super::context_menu::OperationScope;
use super::App;

use std::cmp::Reverse;

impl App {
    /// Navigates to the next bookmark after the current cursor line.
    pub(crate) fn goto_next_bookmark(&mut self) {
        let current_line = self.tabs.active_doc().cursor.position.line;
        if let Some(line) = self.bookmarks.next(current_line) {
            let doc = self.tabs.active_doc_mut();
            doc.cursor.clear_selection();
            doc.cursor.move_to(Position::new(line, 0), &doc.buffer);
        }
    }

    /// Navigates to the previous bookmark before the current cursor line.
    pub(crate) fn goto_prev_bookmark(&mut self) {
        let current_line = self.tabs.active_doc().cursor.position.line;
        if let Some(line) = self.bookmarks.prev(current_line) {
            let doc = self.tabs.active_doc_mut();
            doc.cursor.clear_selection();
            doc.cursor.move_to(Position::new(line, 0), &doc.buffer);
        }
    }

    /// Converts the case of selected text using the given conversion mode.
    ///
    /// Handles multi-cursor (vertical) selections by converting each cursor's
    /// selection independently, processing from bottom to top to preserve offsets.
    pub(crate) fn convert_selection_case(&mut self, conversion: CaseConversion) {
        let doc = self.tabs.active_doc_mut();

        if doc.is_multi_cursor() {
            // Collect all selections as (char_start, char_end) sorted descending
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            if let Ok(Some((s, e))) = doc.cursor.selection_char_range(&doc.buffer) {
                if s != e {
                    ranges.push((s, e));
                }
            }
            for sc in &doc.secondary_cursors {
                if let Ok(Some((s, e))) = sc.selection_char_range(&doc.buffer) {
                    if s != e {
                        ranges.push((s, e));
                    }
                }
            }
            if ranges.is_empty() {
                return;
            }
            // Sort descending so replacements don't shift earlier offsets
            ranges.sort_by_key(|r| Reverse(r.0));

            let snapshot = doc.snapshot_for_undo();
            let text = doc.buffer.to_string();
            let mut result = text.clone();
            for (start, end) in &ranges {
                // Convert char offsets to byte offsets in the original text
                let byte_start: usize = text.chars().take(*start).map(char::len_utf8).sum();
                let byte_end: usize = text.chars().take(*end).map(char::len_utf8).sum();
                let selected = &text[byte_start..byte_end];
                let converted = line_ops::convert_case(selected, conversion);
                // UTF-8 case conversion can change byte lengths, so recompute
                // byte offsets in `result` instead of reusing the originals.
                let result_byte_start: usize =
                    result.chars().take(*start).map(char::len_utf8).sum();
                let result_byte_end: usize = result.chars().take(*end).map(char::len_utf8).sum();
                result.replace_range(result_byte_start..result_byte_end, &converted);
            }
            if result != text {
                doc.buffer = result.as_str().into();
                // Preserve all cursor selections: positions remain valid since
                // case conversion preserves character count at the same offsets.
                doc.record_undo_from_snapshot(snapshot);
            }
        } else if let Some(text) = doc.selected_text() {
            let converted = line_ops::convert_case(&text, conversion);
            if converted == text {
                return;
            }
            if let Ok(Some((start, end))) = doc.cursor.selection_char_range(&doc.buffer) {
                let snapshot = doc.snapshot_for_undo();
                let anchor = doc.cursor.selection_anchor;
                let pos = doc.cursor.position;
                let _ = doc.buffer.remove(start, end);
                let _ = doc.buffer.insert(start, &converted);
                // Restore selection, adjusting if length changed (rare for case conversion)
                let converted_chars = converted.chars().count();
                let original_chars = end - start;
                if converted_chars == original_chars {
                    doc.cursor.selection_anchor = anchor;
                    doc.cursor.position = pos;
                } else {
                    doc.cursor.selection_anchor = Some(char_to_pos(&doc.buffer, start));
                    doc.cursor.position = char_to_pos(&doc.buffer, start + converted_chars);
                }
                doc.record_undo_from_snapshot(snapshot);
            }
        }
    }

    /// Cycles the case of the current selection: `UPPER` -> `lower` ->
    /// `Title Case` -> `UPPER`. Bound to Ctrl+Shift+U.
    ///
    /// Requires a selection (primary or secondary); with no selection it is a
    /// no-op. Repeated presses advance the cycle as long as the selection is
    /// unchanged; changing the selection restarts the cycle at `UPPER`. The
    /// stored selection signature is compared for equality only, never used to
    /// slice the buffer, so a conversion that changes the char count (e.g.
    /// `ß` -> `SS`) simply restarts the cycle rather than mis-indexing.
    pub(crate) fn cycle_selection_case(&mut self) {
        if current_op_scope(self.tabs.active_doc()) != OperationScope::Selection {
            return;
        }
        let tab = self.tabs.active;
        let ranges = selection_ranges(self.tabs.active_doc());
        if ranges.is_empty() {
            return;
        }

        let conversion = match &self.case_cycle {
            Some(state) if state.tab == tab && state.ranges == ranges => state.next,
            _ => CaseConversion::Upper,
        };

        self.convert_selection_case(conversion);

        let next = line_ops::next_case_in_cycle(conversion);
        // Recompute the signature after the edit. Case conversion normally
        // preserves the char count (ranges unchanged), but recomputing keeps the
        // signature correct if a Unicode conversion shifted lengths.
        let ranges = selection_ranges(self.tabs.active_doc());
        tracing::debug!(?conversion, ?next, range_count = ranges.len(), "cycle case");
        self.case_cycle = Some(CaseCycleState { tab, ranges, next });
    }

    /// Duplicates the current line, placing the copy below.
    pub(crate) fn duplicate_current_line(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let snapshot = doc.snapshot_for_undo();
        let line = doc.cursor.position.line;
        if line_ops::duplicate_line(&mut doc.buffer, line).is_ok() {
            doc.cursor.position.line += 1;
            doc.record_undo_from_snapshot(snapshot);
        }
    }

    /// Moves the current line up by one position.
    pub(crate) fn move_current_line_up(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let snapshot = doc.snapshot_for_undo();
        let line = doc.cursor.position.line;
        if line_ops::move_line_up(&mut doc.buffer, line).unwrap_or(false) {
            doc.cursor.position.line -= 1;
            doc.record_undo_from_snapshot(snapshot);
        }
    }

    /// Moves the current line down by one position.
    pub(crate) fn move_current_line_down(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let snapshot = doc.snapshot_for_undo();
        let line = doc.cursor.position.line;
        if line_ops::move_line_down(&mut doc.buffer, line).unwrap_or(false) {
            doc.cursor.position.line += 1;
            doc.record_undo_from_snapshot(snapshot);
        }
    }

    /// Selects the next occurrence of the word under cursor (Alt+Shift+.).
    ///
    /// Adds a secondary cursor at the found occurrence. Wraps around to the
    /// beginning of the document if no occurrence is found after the last cursor.
    pub(crate) fn select_next_occurrence(&mut self) {
        let doc = self.tabs.active_doc_mut();

        // Get word under primary cursor (use selection text, or select word first)
        let word = if let Some(text) = doc.selected_text() {
            text
        } else {
            doc.cursor.select_word(&doc.buffer);
            match doc.selected_text() {
                Some(t) => t,
                None => return,
            }
        };

        if word.is_empty() {
            return;
        }

        // Search from after the last cursor's position
        let last_char_idx = {
            let mut max_idx = pos_to_char(&doc.buffer, doc.cursor.position).unwrap_or(0);
            for sc in &doc.secondary_cursors {
                let idx = pos_to_char(&doc.buffer, sc.position).unwrap_or(0);
                if idx > max_idx {
                    max_idx = idx;
                }
            }
            max_idx
        };

        let text = doc.buffer.to_string();
        // `last_char_idx` is a *char* index; `text` is byte-indexed. Slicing
        // the string with a char index panics once the buffer holds multi-byte
        // codepoints (e.g. an em dash), so convert to a byte offset first.
        let last_byte_idx = doc.buffer.char_to_byte(last_char_idx).unwrap_or_else(|e| {
            tracing::debug!(
                error = %e,
                last_char_idx,
                "char_to_byte out of range in select_next_occurrence; clamping to text end",
            );
            text.len()
        });

        if let Some(byte_offset) = text[last_byte_idx..].find(&word) {
            // Convert byte offset to char offset
            let char_start = last_char_idx
                + text[last_byte_idx..last_byte_idx + byte_offset]
                    .chars()
                    .count();
            let char_end = char_start + word.chars().count();

            let mut new_cursor = Cursor::new();
            new_cursor.selection_anchor = Some(char_to_pos(&doc.buffer, char_start));
            new_cursor.position = char_to_pos(&doc.buffer, char_end);

            doc.add_secondary_cursor(new_cursor);
        } else if last_byte_idx > 0 {
            // Wrap around: search from beginning
            if let Some(byte_offset) = text[..last_byte_idx].find(&word) {
                let char_start = text[..byte_offset].chars().count();
                let char_end = char_start + word.chars().count();

                let mut new_cursor = Cursor::new();
                new_cursor.selection_anchor = Some(char_to_pos(&doc.buffer, char_start));
                new_cursor.position = char_to_pos(&doc.buffer, char_end);

                doc.add_secondary_cursor(new_cursor);
            }
        }
    }

    /// Adds a cursor on the line above the topmost cursor (Alt+Shift+Up).
    ///
    /// If secondary cursors exist below the primary, the furthest below is
    /// removed instead (shrink). New cursors inherit the primary's selection
    /// column range.
    pub(crate) fn add_cursor_above(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let primary_line = doc.cursor.position.line;

        // Phase 1 (shrink): remove the furthest secondary *below* primary
        if let Some(idx) = doc
            .secondary_cursors
            .iter()
            .enumerate()
            .filter(|(_, c)| c.position.line > primary_line)
            .max_by_key(|(_, c)| c.position.line)
            .map(|(i, _)| i)
        {
            doc.secondary_cursors.remove(idx);
            return;
        }

        // Phase 2: add above the topmost cursor
        let min_line = std::iter::once(&doc.cursor)
            .chain(doc.secondary_cursors.iter())
            .map(|c| c.position.line)
            .min()
            .unwrap_or(0);

        if min_line == 0 {
            return;
        }

        let target_line = min_line - 1;
        let new_cursor = Self::build_vertical_cursor(doc, target_line);
        doc.add_secondary_cursor(new_cursor);
    }

    /// Adds a cursor on the line below the bottommost cursor (Alt+Shift+Down).
    ///
    /// If secondary cursors exist above the primary, the furthest above is
    /// removed instead (shrink). New cursors inherit the primary's selection
    /// column range.
    pub(crate) fn add_cursor_below(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let primary_line = doc.cursor.position.line;

        // Phase 1 (shrink): remove the furthest secondary *above* primary
        if let Some(idx) = doc
            .secondary_cursors
            .iter()
            .enumerate()
            .filter(|(_, c)| c.position.line < primary_line)
            .min_by_key(|(_, c)| c.position.line)
            .map(|(i, _)| i)
        {
            doc.secondary_cursors.remove(idx);
            return;
        }

        // Phase 2: add below the bottommost cursor
        let max_line = std::iter::once(&doc.cursor)
            .chain(doc.secondary_cursors.iter())
            .map(|c| c.position.line)
            .max()
            .unwrap_or(0);

        if max_line + 1 >= doc.buffer.len_lines() {
            return;
        }

        let target_line = max_line + 1;
        let new_cursor = Self::build_vertical_cursor(doc, target_line);
        doc.add_secondary_cursor(new_cursor);
    }

    /// Builds a new cursor on `target_line`, inheriting the primary cursor's
    /// selection column range (if any) and clamping to the target line length.
    fn build_vertical_cursor(doc: &Document, target_line: usize) -> Cursor {
        let line_len = doc.buffer.line_len_chars(target_line).unwrap_or(0);
        let mut new_cursor = Cursor::new();

        let pos_col = doc.cursor.position.col;
        new_cursor.position = Position::new(target_line, pos_col.min(line_len));

        if let Some(anchor) = doc.cursor.selection_anchor {
            let anchor_col = anchor.col;
            new_cursor.selection_anchor =
                Some(Position::new(target_line, anchor_col.min(line_len)));
        }

        new_cursor
    }

    /// Sorts lines, auto-scoped to the selection when one exists, else the
    /// whole document.
    pub(crate) fn sort_lines(&mut self, order: SortOrder) {
        let scope = current_op_scope(self.tabs.active_doc());
        self.sort_lines_scoped(order, scope);
    }

    /// Removes duplicate lines, auto-scoped to the selection when one exists,
    /// else the whole document.
    pub(crate) fn remove_duplicate_lines(&mut self) {
        let scope = current_op_scope(self.tabs.active_doc());
        self.remove_duplicate_lines_scoped(scope);
    }

    /// Removes empty lines, auto-scoped to the selection when one exists, else
    /// the whole document.
    pub(crate) fn remove_empty_lines(&mut self) {
        let scope = current_op_scope(self.tabs.active_doc());
        self.remove_empty_lines_scoped(scope);
    }

    // ── Scoped operations ────────────────────────────────────────────

    /// Runs a line operation over either the whole document or the current
    /// selection range, recording a single undo step when `op` reports it
    /// touched the buffer.
    ///
    /// `op` receives the buffer and the resolved `[start, end)` line range and
    /// returns `true` when the edit should be committed (i.e. the underlying
    /// `line_ops` call succeeded). When `clamp_after` is set and the scope is
    /// `Selection`, cursors are clamped after a successful edit so they cannot
    /// point past lines the operation removed. Used by ops that can reduce the
    /// line count (remove-duplicates, remove-empty, join).
    fn run_scoped_line_op<F>(&mut self, scope: OperationScope, clamp_after: bool, op: F)
    where
        F: FnOnce(&mut TextBuffer, usize, usize) -> bool,
    {
        let doc = self.tabs.active_doc_mut();
        let snapshot = doc.snapshot_for_undo();
        let (start, end) = match scope {
            OperationScope::Global => (0, doc.buffer.len_lines()),
            OperationScope::Selection => selection_line_range(doc),
        };
        if op(&mut doc.buffer, start, end) {
            if clamp_after && scope == OperationScope::Selection {
                clamp_cursors(doc);
            }
            doc.record_undo_from_snapshot(snapshot);
        }
    }

    /// Converts case, scoped to either the whole document or the selection.
    pub(crate) fn convert_case_scoped(
        &mut self,
        conversion: CaseConversion,
        scope: OperationScope,
    ) {
        match scope {
            OperationScope::Selection => self.convert_selection_case(conversion),
            OperationScope::Global => {
                let doc = self.tabs.active_doc_mut();
                let snapshot = doc.snapshot_for_undo();
                let text = doc.buffer.to_string();
                let converted = line_ops::convert_case(&text, conversion);
                if text != converted {
                    doc.buffer = converted.as_str().into();
                    doc.record_undo_from_snapshot(snapshot);
                }
            }
        }
    }

    /// Sorts lines, scoped to either the whole document or the selection range.
    pub(crate) fn sort_lines_scoped(&mut self, order: SortOrder, scope: OperationScope) {
        let opts = SortOptions {
            order,
            ..Default::default()
        };
        self.run_scoped_line_op(scope, false, |buffer, start, end| {
            line_ops::sort_lines(buffer, start, end, &opts).is_ok()
        });
    }

    /// Removes duplicate lines, scoped to either the whole document or the selection range.
    pub(crate) fn remove_duplicate_lines_scoped(&mut self, scope: OperationScope) {
        self.run_scoped_line_op(scope, true, |buffer, start, end| {
            line_ops::remove_all_duplicates(buffer, start, end).is_ok()
        });
    }

    /// Removes empty lines, scoped to either the whole document or the selection range.
    pub(crate) fn remove_empty_lines_scoped(&mut self, scope: OperationScope) {
        self.run_scoped_line_op(scope, true, |buffer, start, end| {
            line_ops::remove_empty_lines(buffer, start, end).is_ok()
        });
    }

    /// Trims whitespace from each line, auto-scoped to the selection when one
    /// exists, else the whole document.
    pub(crate) fn trim_lines(&mut self, mode: TrimMode) {
        let scope = current_op_scope(self.tabs.active_doc());
        self.trim_lines_scoped(mode, scope);
    }

    /// Trims whitespace from each line, scoped to either the whole document
    /// or the selection range.
    pub(crate) fn trim_lines_scoped(&mut self, mode: TrimMode, scope: OperationScope) {
        self.run_scoped_line_op(scope, false, |buffer, start, end| {
            line_ops::trim_lines(buffer, start, end, mode).is_ok()
        });
    }

    /// Joins lines, auto-scoped to the selection when one exists, else the
    /// whole document.
    pub(crate) fn join_lines(&mut self) {
        let scope = current_op_scope(self.tabs.active_doc());
        self.join_lines_scoped(scope);
    }

    /// Joins lines into one (space-separated), scoped to either the whole
    /// document or the selection range.
    pub(crate) fn join_lines_scoped(&mut self, scope: OperationScope) {
        self.run_scoped_line_op(scope, true, |buffer, start, end| {
            line_ops::join_lines(buffer, start, end).is_ok()
        });
    }

    // ── New actions ──────────────────────────────────────────────────

    /// Inverts the current selection.
    ///
    /// - No selection → select all
    /// - Entire doc selected → clear selection
    /// - Selection at start → select from sel_end to end
    /// - Selection at end → select from start to sel_start
    /// - Selection in middle → select from start to sel_start (simple inversion)
    pub(crate) fn invert_selection(&mut self) {
        let doc = self.tabs.active_doc_mut();
        let total_chars = doc.buffer.len_chars();

        let Some(sel) = doc.cursor.selection() else {
            // No selection → select all
            doc.cursor.select_all(&doc.buffer);
            return;
        };

        let sel_start = pos_to_char(&doc.buffer, sel.start()).unwrap_or(0);
        let sel_end = pos_to_char(&doc.buffer, sel.end()).unwrap_or(total_chars);

        if sel_start == 0 && sel_end >= total_chars {
            // Entire doc selected → clear
            doc.cursor.clear_selection();
            return;
        }

        if sel_start == 0 {
            // Selection at start → invert to sel_end..total_chars
            let new_start = char_to_pos(&doc.buffer, sel_end);
            let new_end = char_to_pos(&doc.buffer, total_chars);
            doc.cursor.clear_selection();
            doc.cursor.move_to(new_start, &doc.buffer);
            doc.cursor.start_selection();
            doc.cursor.move_to(new_end, &doc.buffer);
        } else if sel_end >= total_chars {
            // Selection at end → invert to 0..sel_start
            let new_start = char_to_pos(&doc.buffer, 0);
            let new_end = char_to_pos(&doc.buffer, sel_start);
            doc.cursor.clear_selection();
            doc.cursor.move_to(new_start, &doc.buffer);
            doc.cursor.start_selection();
            doc.cursor.move_to(new_end, &doc.buffer);
        } else {
            // Selection in middle → primary: 0..sel_start, secondary: sel_end..total
            let start_pos = char_to_pos(&doc.buffer, 0);
            let before_sel = char_to_pos(&doc.buffer, sel_start);
            let after_sel = char_to_pos(&doc.buffer, sel_end);
            let end_pos = char_to_pos(&doc.buffer, total_chars);

            doc.cursor.clear_selection();
            doc.cursor.move_to(start_pos, &doc.buffer);
            doc.cursor.start_selection();
            doc.cursor.move_to(before_sel, &doc.buffer);

            let mut secondary = Cursor::new();
            secondary.selection_anchor = Some(after_sel);
            secondary.position = end_pos;
            doc.add_secondary_cursor(secondary);
        }
    }

    /// Deletes the selection if one exists, otherwise deletes the next character.
    pub(crate) fn delete_selection_or_char(&mut self) {
        let doc = self.tabs.active_doc_mut();
        if doc.is_multi_cursor() {
            doc.delete_selection_multi_public();
        } else if doc.cursor.selection_anchor.is_some() {
            doc.delete_selection();
        } else {
            doc.delete_forward();
        }
    }

    /// Indents or dedents the current selection or line.
    ///
    /// Selection-aware path delegates to [`Document::indent_or_dedent_selection`]
    /// so the editor's Tab key and this menu entry share the same logic.
    /// No-selection fallback indents/dedents the cursor's current line; it
    /// preserves the menu-entry semantics from before the Tab-key rewire.
    pub(crate) fn indent_selection(&mut self, indent: bool) {
        let doc = self.tabs.active_doc_mut();
        if doc.indent_or_dedent_selection(indent) {
            return;
        }
        let line = doc.cursor.position.line;
        let snapshot = doc.snapshot_for_undo();
        let style = doc.indent_style;
        let result = if indent {
            line_ops::indent_lines(&mut doc.buffer, line, line + 1, &style)
        } else {
            line_ops::dedent_lines(&mut doc.buffer, line, line + 1, &style)
        };
        if result.is_ok() {
            doc.record_undo_from_snapshot(snapshot);
        }
    }
}

/// State for the Ctrl+Shift+U "cycle case" command.
///
/// `ranges` is the selection signature (every non-empty selection char range,
/// sorted) the cycle currently applies to; it is compared for equality only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaseCycleState {
    tab: usize,
    ranges: Vec<(usize, usize)>,
    next: CaseConversion,
}

/// Collects every non-empty selection char range (primary + secondary cursors),
/// sorted, for use as the case-cycle signature.
fn selection_ranges(doc: &Document) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    if let Ok(Some((s, e))) = doc.cursor.selection_char_range(&doc.buffer) {
        if s != e {
            ranges.push((s, e));
        }
    }
    for sc in &doc.secondary_cursors {
        if let Ok(Some((s, e))) = sc.selection_char_range(&doc.buffer) {
            if s != e {
                ranges.push((s, e));
            }
        }
    }
    ranges.sort_unstable();
    ranges
}

/// Returns the (start_line, end_line_exclusive) range covering all cursor
/// selections and positions.
///
/// When multi-cursor is active (vertical selection), the range spans from
/// the topmost cursor/selection to the bottommost. Falls back to the
/// primary cursor's line if there are no selections at all.
pub(crate) fn selection_line_range(doc: &Document) -> (usize, usize) {
    let mut min_line = doc.cursor.position.line;
    let mut max_line = doc.cursor.position.line;

    if let Some(sel) = doc.cursor.selection() {
        min_line = min_line.min(sel.start().line);
        max_line = max_line.max(sel.end().line);
    }

    for sc in &doc.secondary_cursors {
        min_line = min_line.min(sc.position.line);
        max_line = max_line.max(sc.position.line);
        if let Some(sel) = sc.selection() {
            min_line = min_line.min(sel.start().line);
            max_line = max_line.max(sel.end().line);
        }
    }

    (min_line, max_line + 1)
}

/// Returns the scope a top-level line operation should use, based on whether
/// any cursor (primary or secondary) currently holds a non-empty selection.
pub(crate) fn current_op_scope(doc: &Document) -> OperationScope {
    let primary_has_sel = doc
        .cursor
        .selection()
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let secondary_has_sel = doc
        .secondary_cursors
        .iter()
        .any(|c| c.selection().map(|s| !s.is_empty()).unwrap_or(false));
    if primary_has_sel || secondary_has_sel {
        OperationScope::Selection
    } else {
        OperationScope::Global
    }
}

/// Clamps all cursor positions to be within buffer bounds.
///
/// Called after operations that may remove lines (e.g. remove duplicates,
/// remove empty lines) to ensure no cursor points beyond the buffer.
fn clamp_cursors(doc: &mut Document) {
    let max_line = doc.buffer.len_lines().saturating_sub(1);
    clamp_position(&mut doc.cursor.position, max_line, &doc.buffer);
    if let Some(ref mut anchor) = doc.cursor.selection_anchor {
        clamp_position(anchor, max_line, &doc.buffer);
    }
    for sc in &mut doc.secondary_cursors {
        clamp_position(&mut sc.position, max_line, &doc.buffer);
        if let Some(ref mut anchor) = sc.selection_anchor {
            clamp_position(anchor, max_line, &doc.buffer);
        }
    }
    doc.merge_overlapping_cursors();
}

/// Clamps a single position so its line and column are within buffer bounds.
fn clamp_position(pos: &mut Position, max_line: usize, buffer: &TextBuffer) {
    if pos.line > max_line {
        pos.line = max_line;
    }
    let line_len = buffer.line_len_chars(pos.line).unwrap_or(0);
    if pos.col > line_len {
        pos.col = line_len;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_app;
    use rust_pad_core::cursor::char_to_pos;

    /// Regression for New Bug 3: `select_next_occurrence` sliced the
    /// byte-indexed buffer string with a char index, panicking when the
    /// text contained a multi-byte codepoint (an em dash). Selecting the
    /// next occurrence after such a codepoint must not panic.
    #[test]
    fn select_next_occurrence_handles_multibyte_without_panic() {
        let mut app = test_app();
        {
            let doc = app.tabs.active_doc_mut();
            doc.buffer = "—x x".into();
            // Select the first "x" (chars 1..2). The end position (char 2),
            // if misused as a byte index, lands inside the 3-byte em dash.
            doc.cursor.selection_anchor = Some(char_to_pos(&doc.buffer, 1));
            doc.cursor.position = char_to_pos(&doc.buffer, 2);
        }

        app.select_next_occurrence();

        let doc = app.tabs.active_doc();
        assert_eq!(
            doc.secondary_cursors.len(),
            1,
            "a secondary cursor should be added on the second occurrence",
        );
        let sc = &doc.secondary_cursors[0];
        // Second "x" is at chars 3..4.
        assert_eq!(sc.selection_anchor, Some(char_to_pos(&doc.buffer, 3)));
        assert_eq!(sc.position, char_to_pos(&doc.buffer, 4));
    }

    /// Wrap-around path (the `text[..last_byte_idx]` slice): selecting the
    /// last occurrence forces the search to wrap to the start, which must
    /// also convert char→byte before slicing across a multi-byte codepoint.
    #[test]
    fn select_next_occurrence_wraps_around_multibyte() {
        let mut app = test_app();
        {
            let doc = app.tabs.active_doc_mut();
            // chars: x(0) space(1) —(2) x(3).
            doc.buffer = "x —x".into();
            doc.cursor.selection_anchor = Some(char_to_pos(&doc.buffer, 3));
            doc.cursor.position = char_to_pos(&doc.buffer, 4);
        }

        app.select_next_occurrence();

        let doc = app.tabs.active_doc();
        assert_eq!(
            doc.secondary_cursors.len(),
            1,
            "wrap-around should add a cursor at the first occurrence",
        );
        assert_eq!(
            doc.secondary_cursors[0].position,
            char_to_pos(&doc.buffer, 1),
        );
    }

    /// ASCII sanity check: the conversion must not regress the common path.
    #[test]
    fn select_next_occurrence_ascii_adds_cursor() {
        let mut app = test_app();
        {
            let doc = app.tabs.active_doc_mut();
            doc.buffer = "foo foo".into();
            doc.cursor.selection_anchor = Some(char_to_pos(&doc.buffer, 0));
            doc.cursor.position = char_to_pos(&doc.buffer, 3);
        }

        app.select_next_occurrence();

        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        assert_eq!(
            doc.secondary_cursors[0].position,
            char_to_pos(&doc.buffer, 7),
        );
    }

    // ── cycle_selection_case (Ctrl+Shift+U) ──────────────────────────

    /// Selects `[start, end)` (char offsets) on the active document.
    fn select_range(app: &mut super::App, start: usize, end: usize) {
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(char_to_pos(&doc.buffer, start));
        doc.cursor.position = char_to_pos(&doc.buffer, end);
    }

    #[test]
    fn cycle_selection_case_cycles_upper_lower_title() {
        let mut app = test_app();
        app.tabs.active_doc_mut().buffer = "BaCon RuLes!".into();
        select_range(&mut app, 0, 12);

        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "BACON RULES!");
        // The selection is preserved so the next press keeps cycling the same span.
        {
            let doc = app.tabs.active_doc();
            assert_eq!(
                doc.cursor.selection_char_range(&doc.buffer).unwrap(),
                Some((0, 12))
            );
        }

        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "bacon rules!");
        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "Bacon Rules!");
        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "BACON RULES!");
    }

    #[test]
    fn cycle_selection_case_noop_without_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().buffer = "hello".into();

        app.cycle_selection_case();

        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello");
        assert!(
            app.case_cycle.is_none(),
            "no selection must not start a cycle"
        );
    }

    #[test]
    fn cycle_selection_case_restarts_when_selection_changes() {
        let mut app = test_app();
        app.tabs.active_doc_mut().buffer = "abc def".into();

        select_range(&mut app, 0, 3);
        app.cycle_selection_case(); // Upper
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "ABC def");

        // A different selection restarts the cycle at Upper instead of advancing.
        select_range(&mut app, 4, 7);
        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "ABC DEF");
    }

    #[test]
    fn cycle_selection_case_handles_char_count_change_without_panic() {
        let mut app = test_app();
        app.tabs.active_doc_mut().buffer = "straße".into(); // 6 chars

        select_range(&mut app, 0, 6);
        // ß -> SS grows the selection to 7 chars; must not panic or mis-slice.
        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "STRASSE");

        // A follow-up press keeps working on the grown selection.
        app.cycle_selection_case();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "strasse");
    }
}
