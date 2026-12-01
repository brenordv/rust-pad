//! Row geometry for the editor widget: the x where each column of a row
//! starts and the column under an x, read from the galley the row is drawn
//! with, or from the badge cells of a row drawn with special-character
//! badges.

use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{FontId, Galley};
use ropey::RopeSlice;
use rust_pad_core::buffer::TextBuffer;

use super::render_cache::{get_render_cache, hash_str, RowEntry, SyntaxNameHash, SyntaxThemeHash};
use super::widget::{
    line_content_string, rope_slice_ends_with_newline, EditorWidget, FrameLayout, LineSegmentInfo,
};
use super::wrap_map::WrapMap;

/// Width of a special-character badge letter, as a fraction of the cell.
pub(super) const BADGE_CHAR_FACTOR: f32 = 0.7;

/// Cells of room kept after the widest drawn row, so the caret at its end
/// can be scrolled into view.
const END_MARGIN_CELLS: f32 = 4.0;

/// Returns the pen positions of the first row of `galley`: one value per
/// glyph plus one, starting at 0, each the previous one plus that glyph's
/// advance (a negative advance counts as 0), so they never decrease.
///
/// They equal the pen epaint lays the row out with, relative to the row,
/// as long as the layout job sets no `extra_letter_spacing`: epaint adds
/// that spacing to its pen between clusters without counting it in any
/// glyph's advance.
pub(crate) fn pen_positions(galley: &Galley) -> Arc<[f32]> {
    let glyphs = galley.rows.first().map_or(&[][..], |row| &row.glyphs[..]);
    let mut pens = Vec::with_capacity(glyphs.len() + 1);
    let mut pen = 0.0f32;
    pens.push(pen);
    for glyph in glyphs {
        pen += glyph.advance_width.max(0.0);
        pens.push(pen);
    }
    pens.into()
}

/// The x geometry of one editor row, relative to the row's text origin: the
/// left edge of the text area before horizontal scrolling.
pub(super) enum RowX {
    /// A row drawn as one galley. Column `i` starts at the x of the galley's
    /// first row plus `pens[i]`, and `pens` holds one value per char plus one.
    Drawn {
        galley: Arc<Galley>,
        pens: Arc<[f32]>,
    },
    /// A row drawn char by char on special-character badge cells. Column `i`
    /// starts at `positions[i]`, and the last value is the row's end.
    Badges(Arc<Vec<f32>>),
}

impl RowX {
    /// The geometry of a row drawn as `entry`'s galley.
    pub(super) fn drawn(entry: RowEntry) -> Self {
        Self::Drawn {
            galley: entry.galley,
            pens: entry.pens,
        }
    }

    /// Returns the x where column `col` starts. Past the row's last char,
    /// each further column adds one `char_width` to the row's end.
    pub(super) fn col_to_x(&self, col: usize, char_width: f32) -> f32 {
        match self {
            Self::Drawn { galley, pens } => {
                let origin = row_origin(galley);
                match pens.get(col) {
                    Some(pen) => origin + pen,
                    None => {
                        let len = pens.len().saturating_sub(1);
                        let end = pens.last().copied().unwrap_or(0.0);
                        origin + end + (col - len) as f32 * char_width
                    }
                }
            }
            Self::Badges(positions) => EditorWidget::col_to_x(positions, col, char_width),
        }
    }

    /// Returns the caret column for a pointer at `x`: the first column whose
    /// glyph's midpoint lies right of `x`, 0 at or left of the row's start,
    /// and past the row's end the char count plus the whole `char_width`
    /// cells beyond the end, rounded, unclamped.
    pub(super) fn x_to_col(&self, x: f32, char_width: f32) -> usize {
        match self {
            Self::Drawn { galley, pens } => {
                let x = x - row_origin(galley);
                let len = pens.len().saturating_sub(1);
                let end = pens.last().copied().unwrap_or(0.0);
                if x <= 0.0 {
                    return 0;
                }
                if x > end {
                    return len + ((x - end) / char_width).round() as usize;
                }
                // Pens never decrease, so neither do the glyph midpoints, and
                // the columns whose midpoint is at or left of `x` come first.
                let (mut low, mut high) = (0, len);
                while low < high {
                    let mid = low + (high - low) / 2;
                    if (pens[mid] + pens[mid + 1]) / 2.0 <= x {
                        low = mid + 1;
                    } else {
                        high = mid;
                    }
                }
                low
            }
            Self::Badges(positions) => EditorWidget::x_to_col(positions, x),
        }
    }

    /// Returns the x where the row's last char ends.
    pub(super) fn end_x(&self) -> f32 {
        match self {
            Self::Drawn { galley, pens } => {
                row_origin(galley) + pens.last().copied().unwrap_or(0.0)
            }
            Self::Badges(positions) => positions.last().copied().unwrap_or(0.0),
        }
    }
}

/// The x of a galley's first row within the galley.
fn row_origin(galley: &Galley) -> f32 {
    galley.rows.first().map_or(0.0, |row| row.pos.x)
}

/// Names the text a row's galley was laid out from: the document's
/// `content_version` and the row's document char range. Within one content
/// version a char range holds one text, since every edit of the buffer
/// bumps the version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RowFingerprint {
    pub(crate) content_version: u64,
    pub(crate) char_start: usize,
    pub(crate) char_end: usize,
}

/// Where one editor row sits in the buffer, read without copying its text.
struct RowSpan<'b> {
    /// The logical line the row belongs to.
    slice: RopeSlice<'b>,
    /// The row's render-cache key: the logical line unwrapped, the visual
    /// line wrapped.
    key: usize,
    /// Document char offset of the logical line's first char.
    line_start: usize,
    /// The row's first column within its logical line.
    col_start: usize,
    /// The column just past the row's last char within its logical line.
    col_end: usize,
    /// Whether the row is one segment of a wrapped logical line.
    wrapped: bool,
    /// Whether the row holds the logical line's last char.
    last_segment: bool,
}

/// Counts the chars of the line `slice` without its trailing `'\n'`: the
/// chars [`line_content_string`] copies, so a column bound counted here
/// indexes into that copy. A `'\r'` before the `'\n'` stays counted;
/// [`TextBuffer::line_len_chars`] drops it along with the `'\n'`.
pub(super) fn chars_without_newline(slice: RopeSlice<'_>) -> usize {
    slice.len_chars() - usize::from(rope_slice_ends_with_newline(slice))
}

/// Returns where row `wrap_row` of logical line `line` sits in `buffer`, or
/// `None` for a line past the last one. Without a wrap map the row is the
/// whole line and `wrap_row` is ignored.
fn row_span<'b>(
    buffer: &'b TextBuffer,
    line: usize,
    wrap_row: usize,
    wrap_map: Option<&WrapMap>,
) -> Option<RowSpan<'b>> {
    let (Ok(slice), Ok(line_start), Ok(line_len)) = (
        buffer.line(line),
        buffer.line_to_char(line),
        buffer.line_len_chars(line),
    ) else {
        // The buffer refuses only a line past the last one, which holds no
        // text.
        return None;
    };
    let Some(wm) = wrap_map else {
        return Some(RowSpan {
            slice,
            key: line,
            line_start,
            col_start: 0,
            col_end: line_len,
            wrapped: false,
            last_segment: true,
        });
    };
    let total = chars_without_newline(slice);
    let col_start = wrap_row.saturating_mul(wm.chars_per_visual_line).min(total);
    let col_end = col_start
        .saturating_add(wm.chars_per_visual_line)
        .min(total);
    Some(RowSpan {
        slice,
        key: wm.logical_to_visual(line) + wrap_row,
        line_start,
        col_start,
        col_end,
        wrapped: true,
        last_segment: col_end == total,
    })
}

impl RowSpan<'_> {
    fn fingerprint(&self, content_version: u64) -> RowFingerprint {
        RowFingerprint {
            content_version,
            char_start: self.line_start + self.col_start,
            char_end: self.line_start + self.col_end,
        }
    }

    /// Copies the row's text out of the buffer.
    fn text(&self) -> RowText {
        let line = line_content_string(self.slice);
        let ends_with_newline = rope_slice_ends_with_newline(self.slice);
        let char_start = self.line_start + self.col_start;
        let char_end = self.line_start + self.col_end;
        if !self.wrapped {
            return RowText {
                key: self.key,
                raw: line,
                full_line: None,
                segment_byte_start: 0,
                char_start,
                char_end,
                line_has_newline: ends_with_newline,
            };
        }
        let byte_at = |col: usize| line.char_indices().nth(col).map_or(line.len(), |(i, _)| i);
        let byte_start = byte_at(self.col_start);
        let byte_end = byte_at(self.col_end);
        RowText {
            key: self.key,
            raw: line[byte_start..byte_end].to_owned(),
            // Tabs are one byte and so are the spaces that replace them, so
            // byte offsets into the line still hold in the replaced copy.
            full_line: Some(line.replace('\t', " ")),
            segment_byte_start: byte_start,
            char_start,
            char_end,
            line_has_newline: self.last_segment && ends_with_newline,
        }
    }
}

/// The text of one editor row, copied out of the buffer.
pub(super) struct RowText {
    /// The row's render-cache key: the logical line unwrapped, the visual
    /// line wrapped.
    key: usize,
    /// The row's chars as stored, without the line's newline.
    raw: String,
    /// For a wrapped row, the whole logical line with tabs replaced by
    /// spaces, which highlighting reads for context; `None` unwrapped.
    full_line: Option<String>,
    /// Byte offset of the row's first char within its logical line.
    segment_byte_start: usize,
    /// Document char offset of the row's first char.
    char_start: usize,
    /// Document char offset just past the row's last char.
    char_end: usize,
    /// Whether the row ends its logical line and the line ends with a newline.
    line_has_newline: bool,
}

impl RowText {
    /// The row as a segment to draw at y 0 with no horizontal scroll.
    pub(super) fn segment_info(&self) -> LineSegmentInfo<'_> {
        LineSegmentInfo {
            line_y: 0.0,
            content: &self.raw,
            segment_char_start: self.char_start,
            segment_char_end: self.char_end,
            line_has_newline: self.line_has_newline,
            scroll_x: 0.0,
            cache_line_idx: Some(self.key),
            full_line_for_highlight: self.full_line.as_deref(),
            segment_byte_start: self.segment_byte_start,
        }
    }
}

impl<'a> EditorWidget<'a> {
    /// Returns the number of chars on logical line `line` as
    /// [`chars_without_newline`] counts them (a `'\r'` before the newline
    /// counts), 0 for a line past the last one.
    pub(super) fn line_char_count(&self, line: usize) -> usize {
        match self.doc.buffer.line(line) {
            Ok(slice) => chars_without_newline(slice),
            // The buffer refuses only a line past the last one, which holds no
            // text.
            Err(_) => 0,
        }
    }

    /// Returns the text of row `wrap_row` of logical line `line`, or `None`
    /// for a line past the last one. Without a wrap map the row is the whole
    /// line.
    pub(super) fn row_text(
        &self,
        line: usize,
        wrap_row: usize,
        wrap_map: Option<&WrapMap>,
    ) -> Option<RowText> {
        row_span(&self.doc.buffer, line, wrap_row, wrap_map).map(|span| span.text())
    }

    /// Returns the geometry of the segment `info`: its badge cells when
    /// special characters are shown and the segment holds a badge char,
    /// otherwise the galley [`Self::row_galley`] draws it with.
    ///
    /// Badge cells are computed from the segment's text and, when the
    /// segment has a cache key, kept in the render cache for its text and
    /// `char_width`.
    pub(super) fn segment_row_x(
        &mut self,
        ctx: &egui::Context,
        font_id: &FontId,
        char_width: f32,
        info: &LineSegmentInfo<'_>,
    ) -> RowX {
        if self.show_special_chars && Self::line_has_badges(info.content) {
            let cells = Arc::new(Self::compute_x_positions(
                info.content,
                char_width,
                char_width * BADGE_CHAR_FACTOR,
            ));
            if let Some(key) = info.cache_line_idx {
                let fingerprint = self.segment_fingerprint(info);
                get_render_cache(&mut self.doc.render_cache).insert_badge_row(
                    key,
                    fingerprint,
                    char_width,
                    Arc::clone(&cells),
                );
            }
            return RowX::Badges(cells);
        }
        RowX::drawn(self.row_galley(ctx, font_id, info))
    }

    /// Names the text of the segment `info` in the document's current
    /// content version.
    fn segment_fingerprint(&self, info: &LineSegmentInfo<'_>) -> RowFingerprint {
        RowFingerprint {
            content_version: self.doc.content_version,
            char_start: info.segment_char_start,
            char_end: info.segment_char_end,
        }
    }

    /// Returns the galley the segment `info` is drawn with and its pen
    /// positions: from the render cache when its entry under the segment's
    /// key holds the same tab-replaced text, otherwise highlighted (plain
    /// text without a highlighter), laid out, and stored under that key.
    /// Either way the entry is then marked as checked against the segment's
    /// text in this content version. A segment with no key is laid out and
    /// not stored.
    pub(super) fn row_galley(
        &mut self,
        ctx: &egui::Context,
        font_id: &FontId,
        info: &LineSegmentInfo<'_>,
    ) -> RowEntry {
        let text = info.content.replace('\t', " ");
        let content_hash = hash_str(&text);
        let fingerprint = self.segment_fingerprint(info);
        if let Some(key) = info.cache_line_idx {
            let cache = get_render_cache(&mut self.doc.render_cache);
            if let Some(entry) = cache.get(key, content_hash) {
                cache.verify(key, fingerprint);
                return entry;
            }
        }
        let galley = self.lay_out_row(ctx, font_id, &text, info);
        match info.cache_line_idx {
            Some(key) => {
                let cache = get_render_cache(&mut self.doc.render_cache);
                let entry = cache.insert(key, content_hash, galley);
                cache.verify(key, fingerprint);
                entry
            }
            None => RowEntry::new(galley),
        }
    }

    /// Lays out `text`, the tab-replaced chars of the segment `info`, with
    /// syntax colors. A wrapped segment is highlighted as part of its whole
    /// logical line and clipped to its bytes. Without a highlighter, or when
    /// the highlighter's theme is missing, the text is laid out in the
    /// theme's text color.
    fn lay_out_row(
        &self,
        ctx: &egui::Context,
        font_id: &FontId,
        text: &str,
        info: &LineSegmentInfo<'_>,
    ) -> Arc<Galley> {
        let plain = || {
            LayoutJob::simple(
                text.to_owned(),
                font_id.clone(),
                self.theme.text_color,
                f32::INFINITY,
            )
        };
        let job = match self.highlighter {
            None => plain(),
            Some(highlighter) => {
                let syntax = highlighter.detect_syntax(self.syntax_path().as_deref());
                match highlighter.create_highlighter(syntax) {
                    None => plain(),
                    Some(mut hl) => match info.full_line_for_highlight {
                        Some(full_line) => {
                            let full_with_nl = format!("{full_line}\n");
                            let spans =
                                highlighter.highlight_line_spans(&full_with_nl, syntax, &mut hl);
                            let byte_start = info.segment_byte_start;
                            Self::build_clipped_layout_job(
                                &spans,
                                byte_start,
                                byte_start + text.len(),
                                font_id,
                            )
                        }
                        None => {
                            let line_with_nl = format!("{text}\n");
                            highlighter.highlight_line(&line_with_nl, syntax, &mut hl, font_id)
                        }
                    },
                }
            }
        };
        ctx.fonts_mut(|f| f.layout_job(job))
    }

    /// Returns the geometry of row `wrap_row` of logical line `line` as this
    /// frame draws it (without a wrap map the row is the whole line).
    ///
    /// A cache entry kept for the row's text in the current content version
    /// answers without copying the row: the galley checked against that
    /// text, or, while special characters are shown, the badge cells kept
    /// for it at this frame's cell width. Otherwise the row is copied out of
    /// the buffer and gets its badge cells when special characters make it a
    /// badge row, or the galley [`Self::row_galley`] draws it with. A line
    /// past the last one is an empty row.
    pub(super) fn row_x_at(
        &mut self,
        ctx: &egui::Context,
        layout: &FrameLayout,
        line: usize,
        wrap_row: usize,
        wrap_map: Option<&WrapMap>,
    ) -> RowX {
        let row = {
            let Some(span) = row_span(&self.doc.buffer, line, wrap_row, wrap_map) else {
                return self.empty_row(ctx, &layout.font_id);
            };
            let fingerprint = span.fingerprint(self.doc.content_version);
            let cache = get_render_cache(&mut self.doc.render_cache);
            if let Some(entry) = cache.get_verified(span.key, fingerprint) {
                return RowX::drawn(entry);
            }
            if self.show_special_chars {
                if let Some(cells) = cache.get_badge_row(span.key, fingerprint, layout.char_width) {
                    return RowX::Badges(cells);
                }
            }
            span.text()
        };
        self.segment_row_x(ctx, &layout.font_id, layout.char_width, &row.segment_info())
    }

    /// The geometry of a row with no text.
    fn empty_row(&self, ctx: &egui::Context, font_id: &FontId) -> RowX {
        let job = LayoutJob::simple(
            String::new(),
            font_id.clone(),
            self.theme.text_color,
            f32::INFINITY,
        );
        RowX::drawn(RowEntry::new(ctx.fonts_mut(|f| f.layout_job(job))))
    }

    /// Validates the document's render cache for this frame's font size and
    /// line height, the highlighter's color theme and the document's syntax
    /// language, and for whether special characters are shown.
    pub(super) fn validate_render_cache(&mut self, font_size: f32, line_height: f32) {
        // The language is hashed by its name, not by the file path, so a
        // rename that keeps the grammar keeps the cache.
        let syntax_path = self.syntax_path();
        let (syntax_theme_hash, syntax_name_hash) = match self.highlighter {
            Some(h) => (
                SyntaxThemeHash(hash_str(h.current_theme())),
                SyntaxNameHash(hash_str(&h.detect_syntax(syntax_path.as_deref()).name)),
            ),
            None => (SyntaxThemeHash(0), SyntaxNameHash(0)),
        };
        let version = self.doc.content_version;
        let show_special_chars = self.show_special_chars;
        let cache = get_render_cache(&mut self.doc.render_cache);
        cache.validate(
            version,
            font_size,
            line_height,
            syntax_theme_hash,
            syntax_name_hash,
        );
        cache.validate_badge_mode(show_special_chars);
    }

    /// Measures the drawn end of each logical line whose top lies inside the
    /// editor (the text area plus the horizontal scrollbar strip), from the
    /// first visible line, and keeps the widest in the render cache for the
    /// current content version: the larger of it and the kept width within
    /// one version, replacing a width kept for another version. Requests a
    /// repaint when the kept width changes. For unwrapped frames.
    pub(super) fn measure_widest_rows(
        &mut self,
        ctx: &egui::Context,
        layout: &FrameLayout,
        total_lines: usize,
    ) {
        let first = self.doc.scroll_y as usize;
        let editor_height = layout.text_area.height() + layout.hscroll_height;
        let rows = (editor_height / layout.line_height).ceil() as usize + 1;
        let end = first.saturating_add(rows).min(total_lines);
        let mut widest = 0.0f32;
        for line in first..end {
            widest = widest.max(self.row_x_at(ctx, layout, line, 0, None).end_x());
        }
        let version = self.doc.content_version;
        if get_render_cache(&mut self.doc.render_cache).merge_widest_row(version, widest) {
            ctx.request_repaint();
        }
    }

    /// Returns the content width the widest measured row needs unwrapped: its
    /// drawn end plus a margin of cells, or 0 wrapped or before any row was
    /// measured.
    pub(super) fn drawn_content_width(&mut self, char_width: f32) -> f32 {
        if self.word_wrap {
            return 0.0;
        }
        get_render_cache(&mut self.doc.render_cache)
            .widest_row()
            .map_or(0.0, |widest| widest + END_MARGIN_CELLS * char_width)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod widget_tests;
