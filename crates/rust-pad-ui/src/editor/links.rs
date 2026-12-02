//! Clickable links in the editor widget: the per-frame link ranges, the
//! underline drawn under each link, the lookup of the link under a pointer
//! position, and the gestures that use that lookup. A Ctrl+Click (Cmd+Click
//! on macOS) reports a link through `EditorWidget::activated_link`, a
//! right-click reports one through `EditorWidget::right_clicked_link`, and
//! holding Ctrl (Cmd) over one shows the pointing-hand cursor.

use std::ops::Range;

use egui::{CursorIcon, PointerButton, Pos2, Rect, Response, Stroke, Ui};

use rust_pad_core::buffer::TextBuffer;
use rust_pad_core::links::{find_links, link_at};

use super::render_cache::get_render_cache;
use super::row_geometry::RowX;
use super::widget::{line_content_string, EditorWidget, FrameLayout, LineSegmentInfo};
use super::wrap_map::WrapMap;

/// Underline thickness in logical pixels.
const LINK_UNDERLINE_WIDTH: f32 = 1.0;

/// The document char ranges of the links on one span of logical lines, with
/// the document `content_version` of the text they were found in.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LinkRangeCache {
    /// `content_version` of the text the ranges were found in.
    version: u64,
    /// The first logical line scanned.
    first_line: usize,
    /// The logical line just past the last one scanned.
    end_line: usize,
    /// Document char ranges `(start, end)` of the links on those lines.
    ranges: Vec<(usize, usize)>,
}

impl<'a> EditorWidget<'a> {
    /// Whether pointer gestures on links are live this frame: true while
    /// `clickable_links` is on and no modal dialog is open.
    fn links_live(&self) -> bool {
        self.clickable_links && !self.modal_dialog_open
    }

    /// Whether links are underlined this frame: true while `clickable_links`
    /// is on and either no modal dialog is open or
    /// `underline_links_under_modal` is set.
    fn links_underlined(&self) -> bool {
        self.clickable_links && (!self.modal_dialog_open || self.underline_links_under_modal)
    }

    /// Fills `link_ranges` with the document char ranges of the links on the
    /// logical lines visible this frame. Leaves it empty when
    /// `clickable_links` is off, or when a modal dialog is open and
    /// `underline_links_under_modal` is off.
    ///
    /// The ranges found are kept in the document's `RenderCache` with the
    /// `content_version` and the logical line range they cover, and reused
    /// without a scan while both stay the same.
    pub(super) fn collect_link_ranges(
        &mut self,
        wrap_map: Option<&WrapMap>,
        visible_lines: usize,
        total_lines: usize,
        total_visual_lines: usize,
    ) {
        self.link_ranges.clear();
        if !self.links_underlined() {
            return;
        }
        let first_row = self.doc.scroll_y as usize;
        let end_row = first_row.saturating_add(visible_lines).saturating_add(1);
        let (first_line, end_line) = match wrap_map {
            Some(wm) => {
                let end_visual = end_row.min(total_visual_lines);
                if end_visual <= first_row {
                    return;
                }
                let first = wm.visual_to_logical(first_row).0;
                let last = wm.visual_to_logical(end_visual - 1).0;
                (first, last.saturating_add(1))
            }
            None => (first_row, end_row),
        };
        let end_line = end_line.min(total_lines);
        if end_line <= first_line {
            return;
        }
        let version = self.doc.content_version;
        let cache = get_render_cache(&mut self.doc.render_cache);
        if let Some(entry) = &cache.link_ranges {
            if entry.version == version
                && entry.first_line == first_line
                && entry.end_line == end_line
            {
                self.link_ranges.extend_from_slice(&entry.ranges);
                return;
            }
        }
        let ranges = scan_link_ranges(&self.doc.buffer, first_line..end_line);
        self.link_ranges.extend_from_slice(&ranges);
        cache.link_ranges = Some(LinkRangeCache {
            version,
            first_line,
            end_line,
            ranges,
        });
    }

    /// Draws a one-pixel underline in the theme's link color under each part
    /// of a link that falls inside this segment, at `underline_y`, between
    /// the x positions `row_x` gives the link's columns. X positions are
    /// clamped to the text area, so a link wrapped over several rows is
    /// underlined on each of them and nothing is drawn over the gutter.
    pub(super) fn render_link_underlines(
        &self,
        painter: &egui::Painter,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        char_width: f32,
        row_x: &RowX,
        underline_y: f32,
    ) {
        if underline_y < text_area.min.y || underline_y > text_area.max.y {
            return;
        }
        let seg_len = info.segment_char_end - info.segment_char_start;
        let stroke = Stroke::new(LINK_UNDERLINE_WIDTH, self.theme.link_color);
        for &(link_start, link_end) in &self.link_ranges {
            if link_start >= info.segment_char_end || link_end <= info.segment_char_start {
                continue;
            }
            let col_start = link_start.saturating_sub(info.segment_char_start);
            let col_end = link_end
                .saturating_sub(info.segment_char_start)
                .min(seg_len);
            let x_start = text_area.min.x + row_x.col_to_x(col_start, char_width) - info.scroll_x;
            let x_end = text_area.min.x + row_x.col_to_x(col_end, char_width) - info.scroll_x;
            let x_start = x_start.max(text_area.min.x);
            let x_end = x_end.min(text_area.max.x);
            if x_start < x_end {
                painter.line_segment(
                    [
                        Pos2::new(x_start, underline_y),
                        Pos2::new(x_end, underline_y),
                    ],
                    stroke,
                );
            }
        }
    }

    /// Handles a link click. Returns true, and sets `activated_link`, when
    /// this frame's response is a single primary click with only Ctrl (Cmd on
    /// macOS) held and [`Self::link_under_pointer`] finds a link at the click.
    /// The caret, selection and secondary cursors are left as they are, and
    /// the widget requests no focus.
    ///
    /// A Space/Enter click from the keyboard never counts: it isn't a
    /// pointer click and carries no pointer position.
    pub(super) fn take_link_click(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) -> bool {
        if !response.clicked_by(PointerButton::Primary)
            || response.double_clicked()
            || response.triple_clicked()
            || !ui.input(|i| i.modifiers.command_only())
        {
            return false;
        }
        let Some(pos) = response.interact_pointer_pos() else {
            return false;
        };
        match self.link_under_pointer(ui.ctx(), pos, layout, wrap_map) {
            Some(url) => {
                self.activated_link = Some(url);
                true
            }
            None => false,
        }
    }

    /// Shows the pointing-hand cursor while the pointer hovers a link that a
    /// click at the same spot would open: only Ctrl (Cmd on macOS) held, no
    /// drag in progress, and [`Self::link_under_pointer`] finds a link there.
    pub(super) fn set_link_hover_cursor(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) {
        if response.dragged() || !ui.input(|i| i.modifiers.command_only()) {
            return;
        }
        let Some(pos) = response.hover_pos() else {
            return;
        };
        if self
            .link_under_pointer(ui.ctx(), pos, layout, wrap_map)
            .is_some()
        {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }

    /// Sets `right_clicked_link` to what [`Self::link_under_pointer`] finds
    /// at this frame's interaction position, `None` when it finds nothing.
    pub(super) fn record_right_clicked_link(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) {
        self.right_clicked_link = match response.interact_pointer_pos() {
            Some(pos) => self.link_under_pointer(ui.ctx(), pos, layout, wrap_map),
            None => None,
        };
    }

    /// Returns the link under the screen position `pos`, or `None` when
    /// `clickable_links` is off, a modal dialog is open, or the position is
    /// outside the text area (the gutter or a scrollbar strip), below the
    /// last row, in a wrapped row's right margin, or not on a link. The
    /// column under `pos` comes from [`Self::screen_to_position`], on the
    /// row geometry the row is drawn with.
    ///
    /// On a wrapped row that isn't its line's last, the caret column at the
    /// row's end is also the next row's first char, so a click there returns
    /// the link that holds the row's last char: neither a link that starts on
    /// the next row nor one that ends just before that char opens from there.
    fn link_under_pointer(
        &mut self,
        ctx: &egui::Context,
        pos: Pos2,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) -> Option<String> {
        let text_area: Rect = layout.text_area;
        if !self.links_live() || !text_area.contains(pos) {
            return None;
        }
        let visual_line =
            ((pos.y - text_area.min.y) / layout.line_height + self.doc.scroll_y) as usize;
        if wrap_map.is_some_and(|wm| visual_line >= wm.total_visual_lines) {
            return None;
        }
        let click = self.screen_to_position(ctx, pos, layout, wrap_map);
        let line = match self.doc.buffer.line(click.line) {
            Ok(slice) => line_content_string(slice),
            // The buffer refuses only a line past the last one: the click is
            // below the text, where there is no link.
            Err(_) => return None,
        };
        if let Some(wm) = wrap_map {
            let (row_line, wrap_row) = wm.visual_to_logical(visual_line);
            let line_len = line.chars().count();
            let row_start = wm.row_start(row_line, wrap_row).min(line_len);
            let row_end = wm.row_start(row_line, wrap_row + 1).min(line_len);
            let row_len = row_end - row_start;
            let row_col = click.col.saturating_sub(row_start);
            if row_col > row_len {
                return None;
            }
            if row_col == row_len && row_end < line_len {
                let row_last_char = click.col.saturating_sub(1);
                return find_links(&line)
                    .into_iter()
                    .find(|range| range.contains(&row_last_char))
                    .map(|range| line.chars().skip(range.start).take(range.len()).collect());
            }
        }
        link_at(&line, click.col).map(str::to_owned)
    }
}

/// Returns the document char ranges `(start, end)` of the links on the
/// logical lines in `lines`, in document order. `lines` must end at or before
/// the buffer's line count.
fn scan_link_ranges(buffer: &TextBuffer, lines: Range<usize>) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for line_idx in lines {
        // The range stops at the buffer's line count, so both reads
        // succeed; a line the buffer can't return has no link to draw.
        let (Ok(slice), Ok(line_start)) = (buffer.line(line_idx), buffer.line_to_char(line_idx))
        else {
            continue;
        };
        let text = line_content_string(slice);
        ranges.extend(
            find_links(&text)
                .into_iter()
                .map(|range| (line_start + range.start, line_start + range.end)),
        );
    }
    ranges
}

#[cfg(test)]
mod tests {
    use egui::Modifiers;
    use rust_pad_core::cursor::{Cursor, Position};

    use super::super::test_harness::Harness;
    use super::super::widget::SCROLLBAR_WIDTH;
    use super::*;
    use crate::test_support::command_modifiers;

    const LINE: &str = "see https://example.com now";
    const URL: &str = "https://example.com";
    const URL_START_COL: usize = 4;
    /// Badge width as a fraction of a char cell, as the widget draws badges.
    const BADGE_CHAR_FACTOR: f32 = 0.7;

    fn ctrl_shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..command_modifiers()
        }
    }

    /// The start and end columns of `underline` on its row of an unwrapped
    /// line, rounded to the nearest column.
    fn underline_cols(harness: &Harness, [start, end]: [Pos2; 2]) -> (usize, usize) {
        let col = |x: f32| ((x - harness.text_left()) / harness.char_width()).round() as usize;
        (col(start.x), col(end.x))
    }

    /// `total` lines of plain text, with [`LINE`] as line `link_line`.
    fn plain_lines_with_a_link_on(link_line: usize, total: usize) -> String {
        (0..total)
            .map(|line| {
                if line == link_line {
                    LINE.to_string()
                } else {
                    format!("plain line {line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn ctrl_click_on_a_link_reports_it_and_leaves_the_cursors_alone() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let mut secondary = Cursor::new();
        secondary.position = Position::new(0, 1);
        harness.doc.add_secondary_cursor(secondary);
        let pos = harness.point(0, 10);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link.as_deref(), Some(URL));
        assert_eq!(harness.doc.cursor.position, Position::new(0, 0));
        assert_eq!(harness.doc.cursor.selection_anchor, None);
        assert_eq!(harness.doc.secondary_cursors.len(), 1);
    }

    #[test]
    fn ctrl_click_with_the_setting_off_moves_the_caret() {
        let mut harness = Harness::new(LINE, false, false, 800.0);
        let pos = harness.point(0, 10);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
        assert_eq!(harness.doc.cursor.position, Position::new(0, 10));
    }

    #[test]
    fn plain_click_on_a_link_moves_the_caret() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let link = harness.click(pos, Modifiers::NONE);

        assert_eq!(link, None);
        assert_eq!(harness.doc.cursor.position, Position::new(0, 10));
    }

    #[test]
    fn ctrl_click_beside_a_link_moves_the_caret() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 1);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
        assert_eq!(harness.doc.cursor.position, Position::new(0, 1));
    }

    #[test]
    fn ctrl_shift_click_on_a_link_extends_the_selection() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let anchor = harness.point(0, 1);
        harness.click(anchor, Modifiers::NONE);
        let pos = harness.point(0, 10);

        let link = harness.click(pos, ctrl_shift());

        assert_eq!(link, None);
        assert_eq!(
            harness.doc.cursor.selection_anchor,
            Some(Position::new(0, 1))
        );
        assert_eq!(harness.doc.cursor.position, Position::new(0, 10));
    }

    #[test]
    fn ctrl_double_click_on_a_link_reports_it_once() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let [first, second] = harness.double_click(pos, command_modifiers());

        assert_eq!(first.as_deref(), Some(URL));
        assert_eq!(second, None);
    }

    #[test]
    fn ctrl_click_on_the_second_row_of_a_wrapped_link_reports_the_whole_link() {
        let long_url = "https://example.com/a/very/long/path/that/wraps/over/rows";
        let mut harness = Harness::new(long_url, true, true, 300.0);
        assert!(long_url.len() > harness.chars_per_row());
        let pos = harness.point(1, 2);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link.as_deref(), Some(long_url));
    }

    #[test]
    fn ctrl_click_below_a_wrapped_last_line_ending_in_a_link_finds_nothing() {
        let mut harness = Harness::new("see https://example.com", true, true, 800.0);
        let pos = harness.point(4, 2);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_below_the_last_line_finds_nothing() {
        let mut harness = Harness::new("see https://example.com", true, false, 800.0);
        let pos = harness.point(4, 2);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_in_the_right_margin_of_a_full_wrapped_row_finds_nothing() {
        let row_chars = Harness::new("", true, true, 300.0).chars_per_row();
        let text = format!("{}{URL}", "a".repeat(row_chars));
        let mut harness = Harness::new(&text, true, true, 300.0);
        let pos = Pos2::new(harness.editor_rect.max.x - 1.0, harness.point(0, 0).y);
        let margin_col = ((pos.x - harness.text_left()) / harness.char_width()).round() as usize;
        assert!(margin_col > row_chars);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_on_the_right_half_of_a_full_rows_last_char_ignores_a_link_on_the_next_row() {
        let row_chars = Harness::new("", true, true, 300.0).chars_per_row();
        let text = format!("{}{URL}", "a".repeat(row_chars));
        let mut harness = Harness::new(&text, true, true, 300.0);
        let pos = Pos2::new(
            harness.text_left() + (row_chars as f32 - 0.25) * harness.char_width(),
            harness.point(0, 0).y,
        );
        let caret_col = ((pos.x - harness.text_left()) / harness.char_width()).round() as usize;
        assert_eq!(caret_col, row_chars);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_on_the_right_half_of_a_full_rows_last_char_inside_a_wrapped_link_reports_it() {
        let long_url = "https://example.com/a/very/long/path/that/wraps/over/rows";
        let mut harness = Harness::new(long_url, true, true, 300.0);
        let row_chars = harness.chars_per_row();
        assert!(long_url.len() > row_chars);
        let pos = Pos2::new(
            harness.text_left() + (row_chars as f32 - 0.25) * harness.char_width(),
            harness.point(0, 0).y,
        );

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link.as_deref(), Some(long_url));
    }

    #[test]
    fn ctrl_click_on_the_right_half_of_a_full_rows_last_char_just_past_a_link_finds_nothing() {
        let row_chars = Harness::new("", true, true, 300.0).chars_per_row();
        let text = format!("{} https://a.org. more", "a".repeat(row_chars - 15));
        let mut harness = Harness::new(&text, true, true, 300.0);
        assert_eq!(find_links(&text), vec![row_chars - 14..row_chars - 1]);
        let cw = harness.char_width();
        let row_y = harness.point(0, 0).y;
        let on_the_dot = Pos2::new(harness.text_left() + (row_chars as f32 - 0.25) * cw, row_y);
        let on_the_g = Pos2::new(harness.text_left() + (row_chars as f32 - 1.25) * cw, row_y);
        let caret_col = ((on_the_dot.x - harness.text_left()) / cw).round() as usize;
        assert_eq!(caret_col, row_chars);

        let link_on_the_dot = harness.click(on_the_dot, command_modifiers());
        let caret_after_the_dot = harness.doc.cursor.position;
        let link_on_the_g = harness.click(on_the_g, command_modifiers());

        assert_eq!(link_on_the_dot, None);
        assert_eq!(caret_after_the_dot, Position::new(0, row_chars));
        assert_eq!(link_on_the_g.as_deref(), Some("https://a.org"));
    }

    #[test]
    fn ctrl_click_on_the_right_half_of_the_last_char_of_a_link_ending_a_full_last_row_reports_it() {
        let row_chars = Harness::new("", true, true, 300.0).chars_per_row();
        let text = format!("{}{URL}", "a".repeat(2 * row_chars - URL.len()));
        let mut harness = Harness::new(&text, true, true, 300.0);
        let pos = Pos2::new(
            harness.text_left() + (row_chars as f32 - 0.25) * harness.char_width(),
            harness.point(1, 0).y,
        );

        let link = harness.click(pos, command_modifiers());

        assert_eq!(text.chars().count(), 2 * row_chars);
        assert_eq!(link.as_deref(), Some(URL));
    }

    #[test]
    fn ctrl_click_in_the_right_margin_of_a_full_row_inside_a_wrapped_link_finds_nothing() {
        let long_url = "https://example.com/a/very/long/path/that/wraps/over/rows";
        let mut harness = Harness::new(long_url, true, true, 300.0);
        let pos = Pos2::new(harness.editor_rect.max.x - 1.0, harness.point(0, 0).y);
        let margin_col = ((pos.x - harness.text_left()) / harness.char_width()).round() as usize;

        let link = harness.click(pos, command_modifiers());

        assert!(long_url.len() > harness.chars_per_row());
        assert!(margin_col > harness.chars_per_row());
        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_past_the_end_of_a_full_row_with_a_badge_ignores_a_link_on_the_next_row() {
        const ROW_CHARS: usize = 30;
        let cw = Harness::new("", true, true, 300.0).char_width();
        let screen_width = SCROLLBAR_WIDTH + (ROW_CHARS as f32 + 0.9) * cw;
        let row = format!("\u{200D}{}", "a".repeat(ROW_CHARS - 3));
        let row_len = row.chars().count();
        let text = format!("{row}{URL}");
        let mut harness = Harness::new(&text, true, true, screen_width);
        harness.special_chars = true;
        harness.frame(vec![]);
        assert_eq!(harness.chars_per_row(), ROW_CHARS);
        let positions = EditorWidget::compute_x_positions(&row, cw, cw * BADGE_CHAR_FACTOR);
        assert!(positions[row_len] + cw > ROW_CHARS as f32 * cw);
        let relative_x = positions[row_len - 1] + 0.75 * cw;
        let pos = Pos2::new(harness.text_left() + relative_x, harness.point(0, 0).y);
        assert!(pos.x < harness.editor_rect.max.x);
        assert_eq!(EditorWidget::x_to_col(&positions, relative_x), row_len);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn ctrl_click_on_a_link_opens_nothing_while_a_modal_dialog_is_open() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);
        harness.modal_dialog_open = true;

        let while_modal = harness.click(pos, command_modifiers());
        let caret_while_modal = harness.doc.cursor.position;
        harness.modal_dialog_open = false;
        let after_modal = harness.click(pos, command_modifiers());

        assert_eq!(while_modal, None);
        assert_eq!(caret_while_modal, Position::new(0, 10));
        assert_eq!(after_modal.as_deref(), Some(URL));
    }

    #[test]
    fn ctrl_click_in_the_gutter_beside_a_link_finds_nothing() {
        let mut harness = Harness::new(URL, true, false, 800.0);
        harness.line_numbers = true;
        harness.frame(vec![]);
        let pos = Pos2::new(harness.editor_rect.min.x + 4.0, harness.point(0, 0).y);

        let link = harness.click(pos, command_modifiers());

        assert_eq!(link, None);
    }

    #[test]
    fn links_are_underlined_across_their_columns_when_the_setting_is_on() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let cw = harness.char_width();
        let expected_start = harness.text_left() + URL_START_COL as f32 * cw;
        let expected_end = expected_start + URL.len() as f32 * cw;

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 1);
        let [start, end] = underlines[0];
        assert!((start.x - expected_start).abs() < 0.5, "start {start:?}");
        assert!((end.x - expected_end).abs() < 0.5, "end {end:?}");
        assert!((start.y - end.y).abs() < f32::EPSILON);
    }

    #[test]
    fn nothing_is_underlined_when_the_setting_is_off() {
        let mut harness = Harness::new(LINE, false, false, 800.0);

        let underlines = harness.link_underlines();

        assert!(underlines.is_empty());
    }

    #[test]
    fn links_are_not_underlined_while_a_modal_dialog_is_open() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        harness.modal_dialog_open = true;

        let while_modal = harness.link_underlines();
        harness.modal_dialog_open = false;
        let after_modal = harness.link_underlines();

        assert!(while_modal.is_empty(), "{while_modal:?}");
        assert_eq!(after_modal.len(), 1);
    }

    #[test]
    fn links_are_underlined_under_a_modal_dialog_when_underline_links_under_modal_is_set() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        harness.modal_dialog_open = true;
        harness.underline_links_under_modal = true;

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 1);
    }

    #[test]
    fn a_link_underlined_under_a_modal_dialog_takes_no_ctrl_click_hover_or_right_click() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);
        harness.modal_dialog_open = true;
        harness.underline_links_under_modal = true;

        let clicked = harness.click(pos, command_modifiers());
        let caret_after_click = harness.doc.cursor.position;
        let icon = harness.hover(pos, command_modifiers());
        let right_clicked = harness.right_click(pos);

        assert_eq!(clicked, None, "Ctrl+Click");
        assert_eq!(caret_after_click, Position::new(0, 10), "Ctrl+Click caret");
        assert_eq!(icon, CursorIcon::Default, "Ctrl hover");
        assert_eq!(right_clicked, None, "right-click");
    }

    #[test]
    fn a_wrapped_link_is_underlined_on_each_row() {
        let long_url = "https://example.com/a/very/long/path/that/wraps/over/rows";
        let mut harness = Harness::new(long_url, true, true, 300.0);
        let row_chars = harness.chars_per_row();
        assert!(long_url.len() > row_chars && long_url.len() <= 2 * row_chars);

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 2);
        assert!(underlines[0][0].y < underlines[1][0].y);
    }

    #[test]
    fn an_edit_before_a_link_moves_its_underline() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        harness.link_underlines();
        harness.doc.insert_text("ab");

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 1);
        assert_eq!(
            underline_cols(&harness, underlines[0]),
            (URL_START_COL + 2, URL_START_COL + 2 + URL.len())
        );
    }

    #[test]
    fn scrolling_to_a_link_below_the_view_underlines_it() {
        let text = plain_lines_with_a_link_on(80, 100);
        let mut harness = Harness::new(&text, true, false, 800.0);
        let at_the_top = harness.link_underlines();
        harness.doc.scroll_y = 75.0;

        let scrolled = harness.link_underlines();

        assert!(at_the_top.is_empty(), "{at_the_top:?}");
        assert_eq!(scrolled.len(), 1);
    }

    #[test]
    fn zooming_out_underlines_a_link_that_comes_into_view_below() {
        let text = plain_lines_with_a_link_on(30, 100);
        let mut harness = Harness::new(&text, true, false, 800.0);
        let at_full_size = harness.link_underlines();
        harness.doc.zoom_level = 0.5;

        let zoomed_out = harness.link_underlines();

        assert!(at_full_size.is_empty(), "{at_full_size:?}");
        assert_eq!(zoomed_out.len(), 1);
    }

    #[test]
    fn scrolling_up_near_the_end_underlines_a_link_that_comes_into_view_above() {
        let text = plain_lines_with_a_link_on(90, 100);
        let mut harness = Harness::new(&text, true, false, 800.0);
        harness.doc.scroll_y = 95.0;
        let near_the_end = harness.link_underlines();
        harness.doc.scroll_y = 90.0;

        let scrolled_up = harness.link_underlines();

        assert!(near_the_end.is_empty(), "{near_the_end:?}");
        assert_eq!(scrolled_up.len(), 1);
    }

    #[test]
    fn an_edit_made_while_links_are_off_is_underlined_once_they_are_back_on() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        harness.link_underlines();
        harness.clickable_links = false;
        harness.doc.insert_text("ab");
        harness.link_underlines();
        harness.clickable_links = true;

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 1);
        assert_eq!(
            underline_cols(&harness, underlines[0]),
            (URL_START_COL + 2, URL_START_COL + 2 + URL.len())
        );
    }

    #[test]
    fn turning_word_wrap_on_underlines_each_row_of_a_long_link() {
        let long_url = "https://example.com/a/very/long/path/that/wraps/over/rows";
        let mut harness = Harness::new(long_url, true, false, 300.0);
        harness.link_underlines();
        harness.word_wrap = true;

        let underlines = harness.link_underlines();

        assert_eq!(underlines.len(), 2);
        assert!(underlines[0][0].y < underlines[1][0].y);
    }

    #[test]
    fn a_frame_stores_its_link_ranges_under_the_version_and_visible_lines() {
        let mut harness = Harness::new(LINE, true, false, 800.0);

        harness.frame(vec![]);

        let expected = LinkRangeCache {
            version: harness.doc.content_version,
            first_line: 0,
            end_line: 1,
            ranges: vec![(URL_START_COL, URL_START_COL + URL.len())],
        };
        let stored = &get_render_cache(&mut harness.doc.render_cache).link_ranges;
        assert_eq!(stored.as_ref(), Some(&expected));
    }

    #[test]
    fn a_stored_entry_for_the_current_key_is_drawn_until_the_version_changes() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let version = harness.doc.content_version;
        get_render_cache(&mut harness.doc.render_cache).link_ranges = Some(LinkRangeCache {
            version,
            first_line: 0,
            end_line: 1,
            ranges: vec![(0, 3)],
        });
        let planted = harness.link_underlines();
        harness.doc.insert_text("a");
        harness.doc.undo();

        let rescanned = harness.link_underlines();

        assert_eq!(harness.doc.buffer.to_string(), LINE);
        assert_eq!(planted.len(), 1);
        assert_eq!(underline_cols(&harness, planted[0]), (0, 3));
        assert_eq!(rescanned.len(), 1);
        assert_eq!(
            underline_cols(&harness, rescanned[0]),
            (URL_START_COL, URL_START_COL + URL.len())
        );
    }

    #[test]
    fn ctrl_hover_on_a_link_shows_the_pointing_hand() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let icon = harness.hover(pos, command_modifiers());

        assert_eq!(icon, CursorIcon::PointingHand);
    }

    #[test]
    fn hover_on_a_link_without_the_modifier_keeps_the_default_cursor() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let icon = harness.hover(pos, Modifiers::NONE);

        assert_eq!(icon, CursorIcon::Default);
    }

    #[test]
    fn ctrl_shift_hover_on_a_link_keeps_the_default_cursor() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let icon = harness.hover(pos, ctrl_shift());

        assert_eq!(icon, CursorIcon::Default);
    }

    #[test]
    fn ctrl_hover_on_a_link_while_a_modal_dialog_is_open_keeps_the_default_cursor() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);
        harness.modal_dialog_open = true;

        let while_modal = harness.hover(pos, command_modifiers());
        harness.modal_dialog_open = false;
        let after_modal = harness.hover(pos, command_modifiers());

        assert_eq!(while_modal, CursorIcon::Default);
        assert_eq!(after_modal, CursorIcon::PointingHand);
    }

    #[test]
    fn ctrl_hover_in_the_right_margin_of_a_full_wrapped_row_keeps_the_default_cursor() {
        let row_chars = Harness::new("", true, true, 300.0).chars_per_row();
        let text = format!("{}{URL}", "a".repeat(row_chars));
        let mut harness = Harness::new(&text, true, true, 300.0);
        let pos = Pos2::new(harness.editor_rect.max.x - 1.0, harness.point(0, 0).y);
        let margin_col = ((pos.x - harness.text_left()) / harness.char_width()).round() as usize;
        assert!(margin_col > row_chars);

        let icon = harness.hover(pos, command_modifiers());

        assert_eq!(icon, CursorIcon::Default);
    }

    #[test]
    fn ctrl_drag_onto_a_link_keeps_the_default_cursor() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let from = harness.point(0, 1);
        let to = harness.point(0, 10);

        let icon = harness.ctrl_drag_icon(from, to);

        assert!(harness.doc.cursor.selection_anchor.is_some());
        assert_eq!(icon, CursorIcon::Default);
    }

    #[test]
    fn right_click_on_a_link_reports_it_and_moves_the_caret() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);

        let link = harness.right_click(pos);

        assert_eq!(link.as_deref(), Some(URL));
        assert_eq!(harness.doc.cursor.position, Position::new(0, 10));
        assert_eq!(harness.doc.cursor.selection_anchor, None);
    }

    #[test]
    fn right_click_on_a_link_with_the_setting_off_reports_no_link_and_moves_the_caret() {
        let mut harness = Harness::new(LINE, false, false, 800.0);
        let pos = harness.point(0, 10);

        let link = harness.right_click(pos);

        assert_eq!(link, None);
        assert_eq!(harness.doc.cursor.position, Position::new(0, 10));
    }

    #[test]
    fn right_click_on_a_link_while_a_modal_dialog_is_open_reports_no_link() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        let pos = harness.point(0, 10);
        harness.modal_dialog_open = true;

        let while_modal = harness.right_click(pos);
        harness.modal_dialog_open = false;
        let after_modal = harness.right_click(pos);

        assert_eq!(while_modal, None);
        assert_eq!(after_modal.as_deref(), Some(URL));
    }

    #[test]
    fn right_click_on_a_link_inside_the_selection_reports_it_and_keeps_the_selection() {
        let mut harness = Harness::new(LINE, true, false, 800.0);
        harness.doc.cursor.select_all(&harness.doc.buffer);
        let anchor = harness.doc.cursor.selection_anchor;
        let caret = harness.doc.cursor.position;
        assert!(anchor.is_some());
        let pos = harness.point(0, 10);

        let link = harness.right_click(pos);

        assert_eq!(link.as_deref(), Some(URL));
        assert_eq!(harness.doc.cursor.selection_anchor, anchor);
        assert_eq!(harness.doc.cursor.position, caret);
    }
}
