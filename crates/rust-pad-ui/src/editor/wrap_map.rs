//! Word-wrap map for the editor widget.
//!
//! Precomputes how logical lines map to visual (wrapped) lines,
//! so rendering and cursor placement in wrap mode don't recompute
//! the wrapping on every access.

use ropey::RopeSlice;
use rust_pad_core::buffer::TextBuffer;

use super::row_geometry::{chars_without_newline, BADGE_CHAR_FACTOR};
use super::widget::EditorWidget;

/// The zero width joiner, which joins the char after it into the grapheme
/// of the char before it.
const ZWJ: char = '\u{200D}';

/// Precomputed word-wrap information for one text and row width.
///
/// For each logical line, stores the number of visual (wrapped) lines it occupies.
/// `visual_offset[i]` is the visual line index where logical line `i` starts.
/// A row holds the chars that fit in `chars_per_visual_line` cells as they
/// are drawn. On a line of one-cell chars row `r` starts at column
/// `r * chars_per_visual_line`; the lines whose chars were measured keep
/// their own row starts.
pub(crate) struct WrapMap {
    /// Number of visual lines per logical line.
    visual_lines_per_logical: Vec<usize>,
    /// Cumulative visual line offset: `visual_offset[i]` = sum of visual_lines_per_logical[0..i].
    visual_offset: Vec<usize>,
    /// The lines whose rows were cut by measured widths and either take
    /// more than one row or hold more chars than a row has cells, in line
    /// order: each line and the index in `row_starts` of its second row's
    /// start.
    measured_lines: Vec<(usize, usize)>,
    /// The start column of every row after the first of each line in
    /// `measured_lines`, line after line.
    row_starts: Vec<usize>,
    /// Total visual lines in the document.
    pub total_visual_lines: usize,
    /// How many cells one visual line holds.
    chars_per_visual_line: usize,
}

/// How wide one char draws, in cells: as a glyph in a row drawn as one
/// galley, and as a cell of a row drawn on special-character badge cells,
/// `None` while special characters are hidden.
#[derive(Clone, Copy)]
struct CharCells {
    glyph: f32,
    badge: Option<BadgeCell>,
}

/// A char's cell on a row drawn with special-character badges.
#[derive(Clone, Copy)]
struct BadgeCell {
    width: f32,
    /// Whether the char is a badge char, which makes its row a badge row.
    is_badge: bool,
}

/// How wide the chars of one row draw so far, in cells.
#[derive(Clone, Copy, Default)]
struct RowCells {
    /// The row drawn as one galley: the sum of its glyphs.
    glyphs: f32,
    /// The row's badge cells: one per char, a badge's width for a badge
    /// char.
    badges: f32,
    /// How far right a glyph drawn at its badge cell reaches.
    badge_extent: f32,
    /// Whether the row holds a badge char.
    has_badge: bool,
}

impl RowCells {
    /// The row with `c` added at its end.
    fn with(self, c: CharCells) -> Self {
        let glyphs = self.glyphs + c.glyph;
        let Some(badge) = c.badge else {
            return Self { glyphs, ..self };
        };
        let badge_extent = if badge.is_badge {
            self.badge_extent
        } else {
            self.badge_extent.max(self.badges + c.glyph)
        };
        Self {
            glyphs,
            badges: self.badges + badge.width,
            badge_extent,
            has_badge: self.has_badge || badge.is_badge,
        }
    }

    /// The width the row draws: on badge cells once it holds a badge char,
    /// as one galley otherwise.
    fn width(self) -> f32 {
        if self.has_badge {
            self.badges.max(self.badge_extent)
        } else {
            self.glyphs
        }
    }
}

/// The emoji sequence a row is in: a char after a ZWJ is drawn in the face
/// of the char that started its sequence, so it draws at least as wide.
#[derive(Default)]
struct ZwjSequence {
    /// The cells of the char that started the sequence.
    base: f32,
    /// Whether the previous char was a ZWJ.
    joined: bool,
}

impl ZwjSequence {
    /// Returns the cells `c` draws given `own`, the cells it draws alone,
    /// and moves the sequence past it.
    fn cells(&mut self, c: char, own: f32) -> f32 {
        if c == ZWJ {
            self.joined = true;
            return own;
        }
        if ('\u{FE00}'..='\u{FE0F}').contains(&c) {
            return own;
        }
        if std::mem::take(&mut self.joined) {
            return own.max(self.base);
        }
        self.base = own;
        own
    }
}

impl WrapMap {
    /// Builds a wrap map of `buffer` at `chars_per_visual_line` cells a row.
    ///
    /// Each logical line, counted without its trailing `'\n'` (a `'\r'`
    /// before it counts), is cut into rows that each hold as many chars as
    /// fit in the row's cells: at least one char a row and at least one row
    /// a line. An ASCII char is one cell; any other char is as many cells as
    /// `glyph_cells` returns for it, and a char after a ZWJ at least as many
    /// as the char that started its sequence. When `special_chars` is set, a
    /// row holding a badge char is measured as drawn on badge cells.
    pub fn build(
        buffer: &TextBuffer,
        chars_per_visual_line: usize,
        special_chars: bool,
        mut glyph_cells: impl FnMut(char) -> f32,
    ) -> Self {
        let rope = buffer.rope();
        let total_lines = rope.len_lines();
        let wrap_at = chars_per_visual_line.max(1);
        let mut visual_lines_per_logical = Vec::with_capacity(total_lines);
        let mut visual_offset = Vec::with_capacity(total_lines);
        let mut measured_lines = Vec::new();
        let mut row_starts = Vec::new();
        let mut cumulative = 0usize;

        for line_idx in 0..total_lines {
            visual_offset.push(cumulative);
            let slice = rope.line(line_idx);
            let content_len = chars_without_newline(slice);
            // Only a line of ASCII chars holds as many bytes as chars.
            let rows = if slice.len_bytes() == slice.len_chars() {
                content_len.div_ceil(wrap_at).max(1)
            } else {
                let first = row_starts.len();
                push_row_starts(
                    slice,
                    content_len,
                    wrap_at as f32,
                    special_chars,
                    &mut glyph_cells,
                    &mut row_starts,
                );
                if row_starts.len() > first || content_len > wrap_at {
                    measured_lines.push((line_idx, first));
                }
                row_starts.len() - first + 1
            };
            visual_lines_per_logical.push(rows);
            cumulative += rows;
        }

        Self {
            visual_lines_per_logical,
            visual_offset,
            measured_lines,
            row_starts,
            total_visual_lines: cumulative,
            chars_per_visual_line: wrap_at,
        }
    }

    /// Returns how many cells one visual line holds.
    pub fn chars_per_visual_line(&self) -> usize {
        self.chars_per_visual_line
    }

    /// Returns the start columns of the rows after the first of a line in
    /// `measured_lines`, or `None` for any other line.
    fn measured_row_starts(&self, line: usize) -> Option<&[usize]> {
        let index = self
            .measured_lines
            .binary_search_by_key(&line, |&(measured, _)| measured)
            .ok()?;
        let (_, first) = *self.measured_lines.get(index)?;
        let end = self
            .measured_lines
            .get(index + 1)
            .map_or(self.row_starts.len(), |&(_, next)| next);
        self.row_starts.get(first..end)
    }

    /// Returns the column where row `wrap_row` of logical line `line`
    /// starts. A row at or past the line's row count starts at
    /// `usize::MAX`, past any line's end.
    pub fn row_start(&self, line: usize, wrap_row: usize) -> usize {
        if wrap_row == 0 {
            return 0;
        }
        if wrap_row >= self.visual_lines_for(line) {
            return usize::MAX;
        }
        match self.measured_row_starts(line) {
            Some(starts) => starts.get(wrap_row - 1).copied().unwrap_or(usize::MAX),
            None => wrap_row.saturating_mul(self.chars_per_visual_line),
        }
    }

    /// Returns the row of logical line `line` that holds column `col`: the
    /// last row starting at or before it.
    pub fn row_of_col(&self, line: usize, col: usize) -> usize {
        let row = match self.measured_row_starts(line) {
            Some(starts) => starts.partition_point(|&start| start <= col),
            None => col / self.chars_per_visual_line,
        };
        row.min(self.visual_lines_for(line).saturating_sub(1))
    }

    /// Returns the column a caret at logical `(line, col)` keeps through
    /// vertical moves between rows: `col` itself on a line whose rows hold
    /// `chars_per_visual_line` chars each, otherwise the caret's row times
    /// `chars_per_visual_line` plus its offset in that row, at most one less
    /// than `chars_per_visual_line`. Either way the value modulo
    /// `chars_per_visual_line` is the caret's offset in its row.
    pub fn sticky_col(&self, line: usize, col: usize) -> usize {
        if self.measured_row_starts(line).is_none() {
            return col;
        }
        let row = self.row_of_col(line, col);
        let offset = col.saturating_sub(self.row_start(line, row));
        row.saturating_mul(self.chars_per_visual_line)
            .saturating_add(offset.min(self.chars_per_visual_line - 1))
    }

    /// Returns the visual line index where a logical line starts.
    pub fn logical_to_visual(&self, logical_line: usize) -> usize {
        self.visual_offset
            .get(logical_line)
            .copied()
            .unwrap_or(self.total_visual_lines)
    }

    /// Returns the visual line offset for a given logical line + column.
    pub fn position_to_visual_line(&self, line: usize, col: usize) -> usize {
        self.logical_to_visual(line) + self.row_of_col(line, col)
    }

    /// Visual `(line, column)` for a caret at logical `(line, col)`.
    ///
    /// Row is [`logical_to_visual`](Self::logical_to_visual) plus the row
    /// holding `col`, and the column is the offset within that row. A caret
    /// at a row's start column belongs to that row, so a caret at the very
    /// end of a logical line pins to the right end of its last row instead
    /// of a row that does not exist.
    pub fn caret_visual_position(&self, line: usize, col: usize) -> (usize, usize) {
        let row = self.row_of_col(line, col);
        (
            self.logical_to_visual(line) + row,
            col.saturating_sub(self.row_start(line, row)),
        )
    }

    /// Returns how many visual lines a logical line occupies.
    pub fn visual_lines_for(&self, logical_line: usize) -> usize {
        self.visual_lines_per_logical
            .get(logical_line)
            .copied()
            .unwrap_or(1)
    }

    /// Converts a visual line index back to (logical_line, wrap_row_within_line).
    pub fn visual_to_logical(&self, visual_line: usize) -> (usize, usize) {
        // Binary search for the logical line whose visual_offset <= visual_line
        let logical = match self.visual_offset.binary_search(&visual_line) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let wrap_row = visual_line.saturating_sub(self.logical_to_visual(logical));
        (logical, wrap_row)
    }
}

/// Pushes onto `starts` the start column of every row after the first of
/// the line `slice`, `content_len` chars long without its newline, cut at
/// `row_cells` cells a row as [`WrapMap::build`] describes.
fn push_row_starts(
    slice: RopeSlice<'_>,
    content_len: usize,
    row_cells: f32,
    special_chars: bool,
    glyph_cells: &mut impl FnMut(char) -> f32,
    starts: &mut Vec<usize>,
) {
    let mut row = RowCells::default();
    let mut row_start = 0;
    let mut sequence = ZwjSequence::default();
    let mut col = 0;
    for chunk in slice.chunks() {
        for c in chunk.chars() {
            if col == content_len {
                return;
            }
            let own = if c.is_ascii() { 1.0 } else { glyph_cells(c) };
            let cells = CharCells {
                glyph: sequence.cells(c, own),
                badge: special_chars.then(|| BadgeCell {
                    width: EditorWidget::special_char_display_width(c, 1.0, BADGE_CHAR_FACTOR),
                    is_badge: EditorWidget::is_badge_char(c),
                }),
            };
            let grown = row.with(cells);
            if col > row_start && grown.width() > row_cells {
                starts.push(col);
                row_start = col;
                row = RowCells::default().with(cells);
            } else {
                row = grown;
            }
            col += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_harness::Harness;
    use super::*;
    use rust_pad_core::document::Document;

    fn doc_from(text: &str) -> Document {
        let mut doc = Document::new();
        if !text.is_empty() {
            doc.insert_text(text);
        }
        doc
    }

    /// The wrap map of `doc` with every non-ASCII char one cell wide and
    /// special characters hidden.
    fn build(doc: &Document, chars_per_visual_line: usize) -> WrapMap {
        WrapMap::build(&doc.buffer, chars_per_visual_line, false, |_| 1.0)
    }

    // ── WrapMap::build ─────────────────────────────────────────────

    #[test]
    fn build_single_short_line() {
        let doc = doc_from("hello");
        let wm = build(&doc, 80);
        assert_eq!(wm.total_visual_lines, 1);
        assert_eq!(wm.visual_lines_for(0), 1);
    }

    #[test]
    fn build_wraps_long_line() {
        // 20 chars in a 10-char-wide viewport → 2 visual lines
        let doc = doc_from("abcdefghijklmnopqrst");
        let wm = build(&doc, 10);
        assert_eq!(wm.total_visual_lines, 2);
        assert_eq!(wm.visual_lines_for(0), 2);
    }

    #[test]
    fn build_empty_document() {
        let doc = doc_from("");
        let wm = build(&doc, 80);
        assert_eq!(wm.total_visual_lines, 1);
        assert_eq!(wm.visual_lines_for(0), 1);
    }

    #[test]
    fn build_multiple_lines() {
        // "ab\n" + "1234567890123456789\n" + "end"
        // line 0: "ab" (2 chars) → 1 visual line
        // line 1: "1234567890123456789" (19 chars) → ceil(19/10) = 2 visual lines
        // line 2: "end" (3 chars) → 1 visual line
        let doc = doc_from("ab\n1234567890123456789\nend");
        let wm = build(&doc, 10);
        assert_eq!(wm.visual_lines_for(0), 1);
        assert_eq!(wm.visual_lines_for(1), 2);
        assert_eq!(wm.visual_lines_for(2), 1);
        assert_eq!(wm.total_visual_lines, 4);
    }

    #[test]
    fn build_empty_lines() {
        let doc = doc_from("a\n\nb");
        let wm = build(&doc, 80);
        // 3 logical lines, each 1 visual line
        assert_eq!(wm.total_visual_lines, 3);
        assert_eq!(wm.visual_lines_for(1), 1); // empty line still gets 1 visual line
    }

    #[test]
    fn build_exact_fit() {
        // Exactly 10 chars in a 10-char viewport → 1 visual line (not 2)
        let doc = doc_from("1234567890");
        let wm = build(&doc, 10);
        assert_eq!(wm.visual_lines_for(0), 1);
        assert_eq!(wm.total_visual_lines, 1);
    }

    #[test]
    fn build_one_over_wraps() {
        // 11 chars in a 10-char viewport → 2 visual lines
        let doc = doc_from("12345678901");
        let wm = build(&doc, 10);
        assert_eq!(wm.visual_lines_for(0), 2);
        assert_eq!(wm.total_visual_lines, 2);
    }

    const BOUNDARY_LENGTHS: [usize; 6] = [9, 10, 11, 19, 20, 21];

    #[test]
    fn build_counts_rows_at_the_wrap_width_boundary_before_a_newline() {
        let rows = BOUNDARY_LENGTHS.map(|len| {
            let wm = build(&doc_from(&format!("{}\nend", "x".repeat(len))), 10);
            (wm.visual_lines_for(0), wm.logical_to_visual(1))
        });

        assert_eq!(rows, [(1, 1), (1, 1), (2, 2), (2, 2), (2, 2), (3, 3)]);
    }

    #[test]
    fn build_counts_rows_at_the_wrap_width_boundary_on_the_last_line() {
        let rows =
            BOUNDARY_LENGTHS.map(|len| build(&doc_from(&"x".repeat(len)), 10).visual_lines_for(0));

        assert_eq!(rows, [1, 1, 2, 2, 2, 3]);
    }

    #[test]
    fn build_counts_a_carriage_return_before_the_newline_like_the_drawn_row() {
        let doc = Document {
            buffer: "abcdefghij\r\nx".into(),
            ..Default::default()
        };

        let wm = build(&doc, 10);

        assert_eq!(wm.visual_lines_for(0), 2);
    }

    #[test]
    fn build_chars_per_visual_line_zero_clamped_to_one() {
        let doc = doc_from("abc");
        let wm = build(&doc, 0);
        // chars_per_visual_line is clamped to 1
        assert_eq!(wm.chars_per_visual_line, 1);
        assert_eq!(wm.visual_lines_for(0), 3);
    }

    // ── logical_to_visual ──────────────────────────────────────────

    #[test]
    fn logical_to_visual_basic() {
        // "ab\n" + "1234567890123456789\n" + "xy"
        // Line 0: "ab" (2 chars) → 1 visual line
        // Line 1: "1234567890123456789" (19 chars) → ceil(19/10) = 2 visual lines
        // Line 2: "xy" (2 chars) → 1 visual line
        let doc = doc_from("ab\n1234567890123456789\nxy");
        let wm = build(&doc, 10);
        assert_eq!(wm.logical_to_visual(0), 0);
        assert_eq!(wm.logical_to_visual(1), 1);
        assert_eq!(wm.logical_to_visual(2), 3);
    }

    #[test]
    fn logical_to_visual_out_of_bounds() {
        let doc = doc_from("abc");
        let wm = build(&doc, 80);
        assert_eq!(wm.logical_to_visual(999), wm.total_visual_lines);
    }

    // ── visual_to_logical ──────────────────────────────────────────

    #[test]
    fn visual_to_logical_no_wrap() {
        let doc = doc_from("a\nb\nc");
        let wm = build(&doc, 80);
        assert_eq!(wm.visual_to_logical(0), (0, 0));
        assert_eq!(wm.visual_to_logical(1), (1, 0));
        assert_eq!(wm.visual_to_logical(2), (2, 0));
    }

    #[test]
    fn visual_to_logical_with_wrap() {
        let doc = doc_from("abcdefghijklmnopqrst\nxy");
        let wm = build(&doc, 10);
        // Line 0: 20 chars → 2 visual lines (visual 0 and 1)
        // Line 1: 2 chars → visual line 2
        assert_eq!(wm.visual_to_logical(0), (0, 0));
        assert_eq!(wm.visual_to_logical(1), (0, 1));
        assert_eq!(wm.visual_to_logical(2), (1, 0));
    }

    // ── position_to_visual_line ────────────────────────────────────

    #[test]
    fn position_to_visual_line_no_wrap() {
        let doc = doc_from("abc\ndef");
        let wm = build(&doc, 80);
        assert_eq!(wm.position_to_visual_line(0, 2), 0);
        assert_eq!(wm.position_to_visual_line(1, 0), 1);
    }

    #[test]
    fn position_to_visual_line_with_wrap() {
        let doc = doc_from("12345678901234567890");
        let wm = build(&doc, 10);
        // Col 0-9 → visual line 0, col 10-19 → visual line 1
        assert_eq!(wm.position_to_visual_line(0, 0), 0);
        assert_eq!(wm.position_to_visual_line(0, 9), 0);
        assert_eq!(wm.position_to_visual_line(0, 10), 1);
        assert_eq!(wm.position_to_visual_line(0, 19), 1);
    }

    // ── caret_visual_position ──────────────────────────────────────

    #[test]
    fn caret_visual_position_non_boundary() {
        // Two visual rows (20 chars, width 10). Interior carets match the plain
        // row/col split.
        let doc = doc_from("12345678901234567890");
        let wm = build(&doc, 10);
        assert_eq!(wm.caret_visual_position(0, 0), (0, 0));
        assert_eq!(wm.caret_visual_position(0, 5), (0, 5));
        assert_eq!(wm.caret_visual_position(0, 15), (1, 5));
    }

    #[test]
    fn caret_visual_position_end_of_full_single_row_pins_right() {
        // Exactly 10 chars in a width-10 line: one full visual row. A caret at
        // the end must render at the right edge (col 10), not back at column 0.
        let doc = doc_from("1234567890");
        let wm = build(&doc, 10);
        assert_eq!(wm.visual_lines_for(0), 1);
        assert_eq!(wm.caret_visual_position(0, 10), (0, 10));
    }

    #[test]
    fn caret_visual_position_end_of_two_full_rows_pins_right() {
        // 20 chars, width 10: two full rows. A caret at the very end (col 20)
        // pins to the right edge of the second row (row 1, col 10).
        let doc = doc_from("12345678901234567890");
        let wm = build(&doc, 10);
        assert_eq!(wm.visual_lines_for(0), 2);
        assert_eq!(wm.caret_visual_position(0, 20), (1, 10));
    }

    #[test]
    fn caret_visual_position_mid_line_boundary_unchanged() {
        // A caret at col 10 with more content on the next row stays at column 0
        // of that next row (unchanged behavior; only the trailing edge moved).
        let doc = doc_from("12345678901234567890");
        let wm = build(&doc, 10);
        assert_eq!(wm.caret_visual_position(0, 10), (1, 0));
    }

    #[test]
    fn caret_visual_position_carries_base_offset() {
        // Line 0 wraps to 2 rows, so line 1's caret starts at visual line 2.
        let doc = doc_from("12345678901234567890\nxy");
        let wm = build(&doc, 10);
        assert_eq!(wm.caret_visual_position(1, 0), (2, 0));
        assert_eq!(wm.caret_visual_position(1, 2), (2, 2));
    }

    #[test]
    fn caret_visual_position_empty_line() {
        let doc = doc_from("");
        let wm = build(&doc, 10);
        assert_eq!(wm.caret_visual_position(0, 0), (0, 0));
    }

    // ── visual_lines_for out of bounds ─────────────────────────────

    #[test]
    fn visual_lines_for_out_of_bounds() {
        let doc = doc_from("abc");
        let wm = build(&doc, 80);
        assert_eq!(wm.visual_lines_for(999), 1); // default
    }

    // ── Rows cut by measured widths ────────────────────────────────

    const WIDE: char = '\u{1F600}';
    const MARK: char = '\u{301}';
    const NBSP: char = '\u{A0}';
    const VS16: char = '\u{FE0F}';
    /// Drawn 1.25 cells wide by [`cells`].
    const NARROW: char = '\u{3B2}';

    /// Synthetic drawn widths: `WIDE` 1.75 cells, `MARK`, `ZWJ` and `VS16`
    /// 0, `'é'` 1, any other char 1.25.
    fn cells(c: char) -> f32 {
        match c {
            WIDE => 1.75,
            MARK | ZWJ | VS16 => 0.0,
            'é' => 1.0,
            _ => 1.25,
        }
    }

    fn measured(text: &str, chars_per_visual_line: usize, special_chars: bool) -> WrapMap {
        WrapMap::build(
            &doc_from(text).buffer,
            chars_per_visual_line,
            special_chars,
            cells,
        )
    }

    fn row_starts(wm: &WrapMap, line: usize) -> Vec<usize> {
        (0..wm.visual_lines_for(line))
            .map(|row| wm.row_start(line, row))
            .collect()
    }

    #[test]
    fn build_cuts_a_row_before_the_char_that_would_draw_past_it() {
        let wm = measured(&format!("ab{WIDE}{WIDE}cd"), 5, false);

        assert_eq!(row_starts(&wm, 0), [0, 3]);
    }

    #[test]
    fn build_keeps_chars_that_fill_the_row_exactly_on_it() {
        let wm = measured(&NARROW.to_string().repeat(5), 5, false);

        assert_eq!(row_starts(&wm, 0), [0, 4]);
    }

    #[test]
    fn build_puts_a_char_wider_than_the_row_on_a_row_of_its_own() {
        let wm = measured(&format!("{WIDE}{WIDE}a"), 1, false);

        assert_eq!(row_starts(&wm, 0), [0, 1, 2]);
    }

    #[test]
    fn build_keeps_a_zero_width_char_on_the_full_row_before_it() {
        let wm = measured(&format!("abcde{MARK}f"), 5, false);

        assert_eq!(row_starts(&wm, 0), [0, 6]);
    }

    #[test]
    fn build_keeps_narrow_chars_beyond_the_rows_cells_on_one_row() {
        let wm = measured(&format!("e{MARK}").repeat(8), 10, false);

        assert_eq!(wm.visual_lines_for(0), 1);
        assert_eq!(wm.row_start(0, 1), usize::MAX);
        assert_eq!(wm.row_of_col(0, 15), 0);
    }

    #[test]
    fn build_measures_a_row_holding_a_badge_char_on_badge_cells_only_while_special_chars_are_shown()
    {
        let text = format!("ab{NBSP}cdefg");

        let shown = measured(&text, 5, true);
        let hidden = measured(&text, 5, false);

        assert_eq!(row_starts(&shown, 0), [0, 2, 4]);
        assert_eq!(row_starts(&hidden, 0), [0, 4]);
    }

    #[test]
    fn build_cuts_a_row_without_a_badge_char_by_its_glyphs_on_a_line_with_one() {
        let wm = measured(&format!("{WIDE}{WIDE}{WIDE}{NBSP}"), 5, true);

        assert_eq!(row_starts(&wm, 0), [0, 2]);
    }

    #[test]
    fn build_cuts_a_badge_row_before_a_glyph_that_reaches_past_its_last_cell() {
        let wm = measured(&format!("{NBSP}a{WIDE}"), 6, true);

        assert_eq!(row_starts(&wm, 0), [0, 2]);
    }

    #[test]
    fn build_counts_a_char_after_a_zwj_at_least_as_wide_as_the_char_that_started_its_sequence() {
        let wm = measured(&format!("{WIDE}{VS16}{ZWJ}{NARROW}{NARROW}"), 3, false);

        assert_eq!(row_starts(&wm, 0), [0, 3]);
    }

    #[test]
    fn build_carries_a_zwj_sequence_and_a_badge_row_across_rope_chunks() {
        let zwj_unit = format!("{WIDE}{ZWJ}{NARROW}");
        let badge_unit = format!("ab{NBSP}");

        let zwj = measured(&zwj_unit.repeat(500), 12, false);
        let badges = measured(&badge_unit.repeat(500), 11, true);

        assert_eq!(
            row_starts(&zwj, 0),
            (0..1500).step_by(9).collect::<Vec<_>>()
        );
        assert_eq!(
            row_starts(&badges, 0),
            (0..1500).step_by(6).collect::<Vec<_>>()
        );
    }

    #[test]
    fn build_counts_more_than_65_535_rows_on_one_line() {
        let ascii = build(&doc_from(&"x".repeat(65_537)), 1);
        let measured = measured(&NARROW.to_string().repeat(65_537), 1, false);

        assert_eq!(
            [ascii.visual_lines_for(0), measured.visual_lines_for(0)],
            [65_537; 2]
        );
        assert_eq!(
            [ascii.row_start(0, 65_536), measured.row_start(0, 65_536)],
            [65_536; 2]
        );
    }

    #[test]
    fn build_ends_a_zwj_sequence_at_the_end_of_its_line() {
        let wm = measured(
            &format!("{WIDE}{ZWJ}\n{}", NARROW.to_string().repeat(8)),
            10,
            false,
        );

        assert_eq!(wm.visual_lines_for(1), 1);
    }

    #[test]
    fn build_asks_the_widths_of_non_ascii_chars_only() {
        let mut asked = Vec::new();

        WrapMap::build(
            &doc_from("abc\u{3B1}d\u{3B1}\nplain ascii line").buffer,
            10,
            false,
            |c| {
                asked.push(c);
                1.0
            },
        );

        assert_eq!(asked, ['\u{3B1}', '\u{3B1}']);
    }

    #[test]
    fn build_gives_a_line_of_one_cell_non_ascii_chars_the_rows_of_ascii_text() {
        let measured_rows = measured(&"é".repeat(25), 10, false);
        let ascii_rows = measured(&"e".repeat(25), 10, false);

        assert_eq!(row_starts(&measured_rows, 0), [0, 10, 20]);
        assert_eq!(row_starts(&measured_rows, 0), row_starts(&ascii_rows, 0));
    }

    #[test]
    fn measured_rows_map_columns_to_rows_and_back() {
        let wm = measured(&format!("{}\nxy", NARROW.to_string().repeat(30)), 10, false);

        assert_eq!(row_starts(&wm, 0), [0, 8, 16, 24]);
        assert_eq!(wm.row_start(0, 4), usize::MAX);
        assert_eq!([7, 8, 30].map(|col| wm.row_of_col(0, col)), [0, 1, 3]);
        assert_eq!(wm.caret_visual_position(0, 8), (1, 0));
        assert_eq!(wm.caret_visual_position(0, 30), (3, 6));
        assert_eq!(wm.position_to_visual_line(0, 17), 2);
        assert_eq!(wm.visual_to_logical(2), (0, 2));
        assert_eq!(wm.logical_to_visual(1), 4);
    }

    #[test]
    fn sticky_col_is_the_row_times_its_cells_plus_the_offset_capped_below_a_row() {
        let narrow = measured(&NARROW.to_string().repeat(30), 10, false);
        let marks = measured(&format!("e{MARK}").repeat(20), 10, false);
        let ascii = build(&doc_from(&"x".repeat(20)), 10);

        assert_eq!(narrow.sticky_col(0, 19), 23);
        assert_eq!(marks.sticky_col(0, 15), 9);
        assert_eq!([13, 20].map(|col| ascii.sticky_col(0, col)), [13, 20]);
    }

    // ── Drawn wrapped rows ─────────────────────────────────────────

    const SCREEN_WIDTH: f32 = 300.0;
    const PX: f32 = 0.5;

    #[test]
    fn the_last_char_of_a_wrapped_line_one_longer_than_its_row_is_drawn_on_the_next_row() {
        let row_chars = Harness::with_app_fonts("", SCREEN_WIDTH).chars_per_row();
        let run = "a".repeat(row_chars);
        let mut harness = Harness::with_app_fonts(&format!("{run}Z\nnext"), SCREEN_WIDTH);
        harness.word_wrap = true;
        harness.special_chars = true;
        harness.frame(vec![]);
        let line_height = harness.line_height();
        let top = harness.editor_rect.min.y;
        let row_of = |y: f32| ((y - top) / line_height).floor() as usize;

        let texts = harness.texts();
        let row_of_text = |text: &str| {
            texts
                .iter()
                .find(|shape| shape.galley.job.text == text)
                .map(|shape| row_of(shape.pos.y))
        };
        let z = texts
            .iter()
            .find(|shape| shape.galley.job.text == "Z")
            .map(|shape| {
                let placed = &shape.galley.rows[0];
                shape.pos.x + placed.pos.x + placed.glyphs[0].advance_width
            });
        harness.set_caret(0, row_chars + 1);
        let caret = harness.caret_x();

        assert_eq!(
            [run.as_str(), "Z", "LF", "next"].map(row_of_text),
            [Some(0), Some(1), Some(1), Some(2)]
        );
        assert!(
            z.zip(caret)
                .is_some_and(|(z, caret)| (z - caret).abs() < PX),
            "{z:?} vs {caret:?}"
        );
    }

    /// Error allowed in a sum of glyph advances, in px.
    const SUM_PX: f32 = 0.01;
    const COPIES: usize = 60;
    const WIDE_UNITS: [&str; 3] = ["\u{1F600}", "\u{FF21}", "\u{4E2D}"];
    const MIXED_UNITS: [&str; 5] = [
        "a\u{1F600}\u{4E2D}e\u{301}\u{FF21}",
        "\u{1F469}\u{200D}\u{1F4BB}",
        "\u{1F408}\u{200D}\u{2B1B}",
        "\u{1F3C3}\u{200D}\u{2640}",
        "\u{1F469}\u{200D}\u{2708}\u{FE0F}",
    ];

    /// One drawn text row: its glyph count, the x its last glyph ends at
    /// and its first glyph's advance.
    struct DrawnEnd {
        glyphs: usize,
        end_x: f32,
        first_advance: f32,
    }

    /// Word wrap on over [`COPIES`] copies of `unit` with the app's fonts:
    /// the x a full row of cells ends at, and the drawn rows top to bottom.
    fn wrapped_rows(unit: &str) -> (f32, Vec<DrawnEnd>) {
        let mut harness = Harness::with_app_fonts(&unit.repeat(COPIES), SCREEN_WIDTH);
        harness.word_wrap = true;
        harness.frame(vec![]);
        let limit = harness.wrap_row_end();
        let mut texts = harness.texts();
        texts.sort_by(|a, b| a.pos.y.total_cmp(&b.pos.y));
        let rows = texts
            .iter()
            .map(|shape| {
                let row = &shape.galley.rows[0];
                let pens = super::super::row_geometry::pen_positions(&shape.galley);
                DrawnEnd {
                    glyphs: row.glyphs.len(),
                    end_x: shape.pos.x + row.pos.x + pens.last().copied().unwrap_or(0.0),
                    first_advance: row.glyphs.first().map_or(0.0, |g| g.advance_width),
                }
            })
            .collect();
        (limit, rows)
    }

    #[test]
    fn no_wrapped_row_draws_past_a_full_row_of_cells() {
        let past: Vec<(&str, f32, f32)> = WIDE_UNITS
            .iter()
            .chain(&MIXED_UNITS)
            .flat_map(|unit| {
                let (limit, rows) = wrapped_rows(unit);
                rows.into_iter()
                    .filter(move |row| row.end_x > limit + SUM_PX)
                    .map(move |row| (*unit, row.end_x, limit))
            })
            .collect();

        assert!(past.is_empty(), "{past:?}");
    }

    #[test]
    fn rows_of_wide_glyphs_end_where_the_next_glyph_would_not_fit_and_keep_every_char() {
        let cut_early: Vec<(&str, f32)> = WIDE_UNITS
            .iter()
            .flat_map(|unit| {
                let (limit, rows) = wrapped_rows(unit);
                rows.windows(2)
                    .filter(|pair| pair[0].end_x + pair[1].first_advance <= limit)
                    .map(|pair| (*unit, pair[0].end_x))
                    .collect::<Vec<_>>()
            })
            .collect();
        let drawn_chars = WIDE_UNITS.map(|unit| {
            wrapped_rows(unit)
                .1
                .iter()
                .map(|row| row.glyphs)
                .sum::<usize>()
        });

        assert!(cut_early.is_empty(), "{cut_early:?}");
        assert_eq!(drawn_chars, [COPIES; 3]);
    }
}
