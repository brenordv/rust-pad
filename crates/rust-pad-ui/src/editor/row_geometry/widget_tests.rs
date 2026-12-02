use egui::{Event, Modifiers, Pos2};
use rust_pad_core::cursor::{Cursor, Position};

use super::super::test_harness::{DrawnRow, Harness};
use super::super::widget::SCROLLBAR_WIDTH;
use super::tests::{EMOJI_ROW, MARK_ROW};
use super::*;
use crate::editor::EditorTheme;
use crate::test_support::command_modifiers;

const URL: &str = "https://example.com/x";
const FOUR_EMOJI_ROW: &str = "\u{1F600}\u{1F600}\u{1F600}\u{1F600}x https://example.com/x tail";
const BADGE_ROW: &str = "ab\u{1F600}cd\u{A0}x";
const BADGE_LINK_ROW: &str = "ab\u{1F600}cd\u{A0}x https://example.com/x";
const WIDE_SCREEN: f32 = 800.0;
const PX: f32 = 0.5;

fn harness(text: &str) -> Harness {
    Harness::with_app_fonts(text, WIDE_SCREEN).highlighted()
}

fn row_y(harness: &Harness, row: usize) -> f32 {
    harness.editor_rect.min.y + (row as f32 + 0.5) * harness.line_height()
}

fn left_quarter(row: &DrawnRow, glyph: usize, y: f32) -> Pos2 {
    Pos2::new(row.pen_x[glyph] + 0.25 * row.adv[glyph], y)
}

fn center(row: &DrawnRow, glyph: usize, y: f32) -> Pos2 {
    Pos2::new(row.pen_x[glyph] + 0.5 * row.adv[glyph], y)
}

fn badge_cells(harness: &Harness, text: &str) -> Vec<f32> {
    let cell = harness.cell_width();
    EditorWidget::compute_x_positions(text, cell, cell * BADGE_CHAR_FACTOR)
        .into_iter()
        .map(|x| harness.text_left() + x)
        .collect()
}

fn click_caret(harness: &mut Harness, pos: Pos2) -> Position {
    harness.click(pos, Modifiers::NONE);
    harness.doc.cursor.position
}

fn caret_drawn_at(harness: &mut Harness, line: usize, col: usize) -> Option<f32> {
    harness.set_caret(line, col);
    harness.caret_x()
}

#[test]
fn caret_after_an_emoji_is_drawn_at_its_glyph_edge() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());

    let at_3 = caret_drawn_at(&mut harness, 0, 3);
    let at_6 = caret_drawn_at(&mut harness, 0, 6);

    assert!(
        at_3.is_some_and(|x| (x - row.pen_x[3]).abs() < PX),
        "{at_3:?}"
    );
    assert!(
        at_6.is_some_and(|x| (x - row.pen_x[6]).abs() < PX),
        "{at_6:?}"
    );
}

#[test]
fn secondary_caret_after_an_emoji_is_drawn_at_its_glyph_edge() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    let mut secondary = Cursor::new();
    secondary.position = Position::new(0, 6);
    harness.doc.add_secondary_cursor(secondary);
    harness.set_caret(0, 0);

    let drawn = harness.caret_xs(EditorTheme::default().secondary_cursor_color);

    assert_eq!(drawn.len(), 1, "{drawn:?}");
    assert!((drawn[0] - row.pen_x[6]).abs() < PX, "{drawn:?}");
}

#[test]
fn click_on_glyphs_after_an_emoji_places_the_caret_on_them() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    let y = row_y(&harness, 0);
    let right_of_26 = Pos2::new(row.pen_x[26] + 0.75 * row.adv[26], y);

    let carets = [
        click_caret(&mut harness, left_quarter(&row, 3, y)),
        click_caret(&mut harness, left_quarter(&row, 6, y)),
        click_caret(&mut harness, left_quarter(&row, 26, y)),
        click_caret(&mut harness, right_of_26),
    ];

    assert_eq!(carets, [3, 6, 26, 27].map(|col| Position::new(0, col)));
}

#[test]
fn click_on_glyphs_after_combining_marks_places_the_caret_on_them() {
    let mut harness = harness(MARK_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[1].abs() < f32::EPSILON);
    let y = row_y(&harness, 0);

    let carets = [
        click_caret(&mut harness, left_quarter(&row, 6, y)),
        click_caret(&mut harness, left_quarter(&row, 7, y)),
        click_caret(&mut harness, left_quarter(&row, 27, y)),
    ];

    assert_eq!(carets, [6, 7, 27].map(|col| Position::new(0, col)));
}

#[test]
fn drag_on_an_emoji_row_selects_up_to_the_glyph_under_the_pointer() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    let y = row_y(&harness, 0);
    let from = Pos2::new(row.pen_x[0] + 1.0, y);
    let drag_start = Pos2::new(from.x, y + 0.3 * harness.line_height());
    let to = left_quarter(&row, 6, y);

    harness.frame(vec![Event::PointerMoved(from)]);
    harness.frame(vec![Harness::press(from, Modifiers::NONE, true)]);
    harness.frame(vec![Event::PointerMoved(drag_start)]);
    harness.frame(vec![Event::PointerMoved(to)]);
    harness.frame(vec![Harness::press(to, Modifiers::NONE, false)]);

    assert_eq!(
        harness.doc.cursor.selection_anchor,
        Some(Position::new(0, 0))
    );
    assert_eq!(harness.doc.cursor.position, Position::new(0, 6));
}

#[test]
fn right_click_after_an_emoji_moves_the_caret_to_the_glyph_under_the_pointer() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    let pos = left_quarter(&row, 6, row_y(&harness, 0));

    harness.right_click(pos);

    assert_eq!(harness.doc.cursor.position, Position::new(0, 6));
}

#[test]
fn selection_after_an_emoji_ends_at_the_drawn_glyph_edge() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    harness.doc.cursor.start_selection();
    harness.set_caret(0, 6);

    let rects = harness.rects_filled(EditorTheme::default().selection_color);

    assert_eq!(rects.len(), 1, "{rects:?}");
    assert!((rects[0].max.x - row.pen_x[6]).abs() < PX, "{rects:?}");
}

#[test]
fn selected_word_occurrence_after_an_emoji_is_highlighted_under_its_glyphs() {
    let mut harness = harness("cat \u{1F600} cat");
    let row = harness.drawn_row(0);
    assert!(row.adv[4] > 1.5 * harness.cell_width());
    harness.doc.cursor.start_selection();
    harness.set_caret(0, 3);

    let rects = harness.rects_filled(EditorTheme::default().occurrence_highlight_color);

    assert_eq!(rects.len(), 1, "{rects:?}");
    assert!((rects[0].min.x - row.pen_x[6]).abs() < PX, "{rects:?}");
    assert!((rects[0].max.x - row.pen_x[9]).abs() < PX, "{rects:?}");
}

#[test]
fn matching_bracket_after_an_emoji_is_highlighted_under_its_glyph() {
    let mut harness = harness("(\u{1F600})");
    let row = harness.drawn_row(0);
    assert!(row.adv[1] > 1.5 * harness.cell_width());
    harness.set_caret(0, 0);

    let rects = harness.rects_filled(EditorTheme::default().matching_bracket_color);
    let closing = rects.iter().map(|r| r.min.x).fold(f32::MIN, f32::max);

    assert_eq!(rects.len(), 2, "{rects:?}");
    assert!((closing - row.pen_x[2]).abs() < PX, "{rects:?}");
}

#[test]
fn link_underline_after_an_emoji_spans_the_drawn_url() {
    let mut harness = harness(EMOJI_ROW);
    harness.clickable_links = true;
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());

    let underlines = harness.link_underlines();

    assert_eq!(underlines.len(), 1, "{underlines:?}");
    let [start, end] = underlines[0];
    assert!((start.x - row.pen_x[6]).abs() < PX, "{start:?}");
    assert!((end.x - row.pen_x[27]).abs() < PX, "{end:?}");
}

#[test]
fn ctrl_click_on_the_drawn_x_before_a_link_after_four_emoji_opens_nothing() {
    let mut harness = harness(FOUR_EMOJI_ROW);
    harness.clickable_links = true;
    let row = harness.drawn_row(0);
    assert!(row.adv[0] > 1.5 * harness.cell_width());

    let link = harness.click(center(&row, 4, row_y(&harness, 0)), command_modifiers());

    assert_eq!(link, None);
}

#[test]
fn ctrl_click_on_the_last_drawn_char_of_a_link_after_four_emoji_opens_it() {
    let mut harness = harness(FOUR_EMOJI_ROW);
    harness.clickable_links = true;
    let row = harness.drawn_row(0);
    assert!(row.adv[0] > 1.5 * harness.cell_width());

    let link = harness.click(center(&row, 26, row_y(&harness, 0)), command_modifiers());

    assert_eq!(link.as_deref(), Some(URL));
}

#[test]
fn ctrl_click_on_the_first_drawn_char_of_a_link_after_combining_marks_opens_it() {
    let mut harness = harness(MARK_ROW);
    harness.clickable_links = true;
    let row = harness.drawn_row(0);
    assert!(row.adv[1].abs() < f32::EPSILON);

    let link = harness.click(
        left_quarter(&row, 7, row_y(&harness, 0)),
        command_modifiers(),
    );

    assert_eq!(link.as_deref(), Some(URL));
}

#[test]
fn ctrl_click_on_drawn_text_after_a_link_after_combining_marks_opens_nothing() {
    let mut harness = harness(MARK_ROW);
    harness.clickable_links = true;
    let row = harness.drawn_row(0);
    assert!(row.adv[1].abs() < f32::EPSILON);

    let link = harness.click(center(&row, 29, row_y(&harness, 0)), command_modifiers());

    assert_eq!(link, None);
}

#[test]
fn wrapped_emoji_row_places_the_caret_and_clicks_by_its_drawn_glyphs() {
    let text = format!("ab\u{1F600}cd\u{1F600}ef\u{1F600}{}", "g".repeat(40));
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    harness.word_wrap = true;
    harness.frame(vec![]);
    let first = harness.drawn_row(0);
    let second = harness.drawn_row(1);
    let second_start = first.adv.len();
    assert!(first.adv[2] > 1.5 * harness.cell_width());
    assert!(text.chars().count() > second_start);

    let on_first = left_quarter(&first, 5, row_y(&harness, 0));
    let on_second = left_quarter(&second, 3, row_y(&harness, 1));

    let caret_on_first = caret_drawn_at(&mut harness, 0, 5);
    let caret_on_second = caret_drawn_at(&mut harness, 0, second_start + 3);
    let click_on_first = click_caret(&mut harness, on_first);
    let click_on_second = click_caret(&mut harness, on_second);

    assert!(
        caret_on_first.is_some_and(|x| (x - first.pen_x[5]).abs() < PX),
        "{caret_on_first:?}"
    );
    assert!(
        caret_on_second.is_some_and(|x| (x - second.pen_x[3]).abs() < PX),
        "{caret_on_second:?}"
    );
    assert_eq!(click_on_first, Position::new(0, 5));
    assert_eq!(click_on_second, Position::new(0, second_start + 3));
}

#[test]
fn space_dots_on_an_emoji_row_sit_on_the_drawn_spaces() {
    let mut harness = harness(EMOJI_ROW);
    let row = harness.drawn_row(0);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    harness.special_chars = true;
    harness.frame(vec![]);

    let first_dot = harness
        .texts()
        .iter()
        .filter(|text| text.galley.job.text == "\u{B7}")
        .map(|text| text.pos.x)
        .fold(f32::MAX, f32::min);

    assert!((first_dot - row.pen_x[5]).abs() < PX, "{first_dot}");
}

#[test]
fn badge_row_keeps_the_caret_on_its_cell_positions() {
    let mut harness = harness(BADGE_ROW);
    let galley_row = harness.drawn_row(0);
    assert!(galley_row.adv[2] > 1.5 * harness.cell_width());
    harness.special_chars = true;
    harness.frame(vec![]);
    let cells = badge_cells(&harness, BADGE_ROW);

    let caret = caret_drawn_at(&mut harness, 0, 3);

    assert!(
        caret.is_some_and(|x| (x - cells[3]).abs() < PX),
        "{caret:?}"
    );
}

#[test]
fn caret_at_the_end_of_a_wide_emoji_line_scrolls_into_view() {
    let text = format!("{} end", "\u{1F600}".repeat(60));
    let mut harness = Harness::with_app_fonts(&text, 600.0).highlighted();
    let len = text.chars().count();
    assert!(harness.drawn_row(0).adv[0] > 1.5 * harness.cell_width());
    harness.set_caret(0, len);
    harness.doc.scroll_to_cursor = true;
    for _ in 0..4 {
        harness.frame(vec![]);
    }
    let row_end = harness.drawn_row(0).pen_x[len];

    let caret = caret_drawn_at(&mut harness, 0, len);

    assert!(row_end <= harness.editor_rect.max.x, "{row_end}");
    assert!(caret.is_some_and(|x| (x - row_end).abs() < PX), "{caret:?}");
}

#[test]
fn a_visible_emoji_line_wider_than_its_char_count_scrolls_to_its_drawn_end() {
    let text = "\u{1F600}".repeat(20);
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    let cell = harness.cell_width();
    let drawn_end = harness.drawn_row(0).pen_x[20] - harness.text_left();
    let text_width = harness.editor_rect.max.x - harness.text_left();
    assert!(24.0 * cell < text_width);
    assert!(drawn_end > text_width);
    harness.doc.scroll_x = 10_000.0;

    harness.frame(vec![]);

    let expected = drawn_end + 4.0 * cell - text_width;
    assert!(harness.doc.scroll_x > 0.0);
    assert!(
        (harness.doc.scroll_x - expected).abs() < PX,
        "{} vs {expected}",
        harness.doc.scroll_x
    );
}

#[test]
fn click_in_the_frame_the_zoom_changes_maps_with_the_new_font_size() {
    let mut harness = harness(EMOJI_ROW);
    harness.doc.zoom_level = 2.0;
    harness.frame(vec![]);
    let zoomed = harness.drawn_row(0);
    assert!(zoomed.adv[2] > 1.5 * 2.0 * harness.cell_width());
    harness.doc.zoom_level = 1.0;
    harness.frame(vec![]);
    harness.frame(vec![]);
    let pos = left_quarter(
        &zoomed,
        6,
        harness.editor_rect.min.y + 0.25 * harness.line_height(),
    );

    harness.frame(vec![Event::PointerMoved(pos)]);
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, true)]);
    harness.doc.zoom_level = 2.0;
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, false)]);

    assert_eq!(harness.doc.cursor.position, Position::new(0, 6));
}

#[test]
fn a_wide_row_under_the_horizontal_scrollbar_settles_without_repaint_requests() {
    let wide_line = 20;
    let text = format!("{}{}", "a\n".repeat(wide_line), "\u{1F600}".repeat(20));
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    let line_height = harness.line_height();
    let rect = harness.editor_rect;
    let top_from_view = rect.height() - 0.5 * SCROLLBAR_WIDTH;
    harness.doc.scroll_y = wide_line as f32 - top_from_view / line_height;
    let row_top = rect.min.y + (wide_line as f32 - harness.doc.scroll_y) * line_height;
    assert!(harness.doc.scroll_y > 0.0);
    assert!(row_top > rect.max.y - SCROLLBAR_WIDTH && row_top < rect.max.y);
    harness.auto_focus = false;

    for _ in 0..8 {
        harness.frame(vec![]);
    }
    let settled = !harness.requested_repaint();
    harness.doc.scroll_x = 1e9;
    harness.frame(vec![]);
    let first_range = harness.doc.scroll_x;
    harness.doc.scroll_x = 1e9;
    harness.frame(vec![]);
    let second_range = harness.doc.scroll_x;

    assert!(settled);
    assert!(first_range > 0.0, "{first_range}");
    assert!((first_range - second_range).abs() < f32::EPSILON);
}

#[test]
fn a_click_right_after_an_edit_maps_by_the_edited_row() {
    let edited = EMOJI_ROW.replacen('b', "\u{1F600}", 1);
    let after = harness(&edited).drawn_row(0);
    let mut harness = harness(EMOJI_ROW);
    let before = harness.drawn_row(0);
    let pos = left_quarter(&after, 3, row_y(&harness, 0));
    assert!(after.adv[1] > 1.5 * harness.cell_width());
    assert!(pos.x > before.pen_x[3] + 0.5 * before.adv[3]);
    harness.frame(vec![Event::PointerMoved(pos)]);
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, true)]);
    harness.doc.cursor.clear_selection();
    harness.doc.cursor.position = Position::new(0, 1);
    harness.doc.cursor.start_selection();
    harness.doc.cursor.position = Position::new(0, 2);
    harness.doc.insert_text("\u{1F600}");

    harness.frame(vec![Harness::press(pos, Modifiers::NONE, false)]);

    assert_eq!(harness.doc.buffer.to_string(), edited);
    assert_eq!(harness.doc.cursor.position, Position::new(0, 3));
}

#[test]
fn a_wrapped_row_after_a_resize_maps_by_its_new_segment() {
    let text = format!(
        "{}\u{1F600}\u{1F600}\u{1F600}{}",
        "x".repeat(29),
        "y".repeat(60)
    );
    let mut wide = Harness::with_app_fonts(&text, 400.0).highlighted();
    wide.word_wrap = true;
    wide.frame(vec![]);
    let wide_row_chars = wide.chars_per_row();
    let wide_second_start = wide.drawn_row(0).adv.len();
    let wide_second = wide.drawn_row(1);
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    harness.word_wrap = true;
    harness.frame(vec![]);
    let narrow_second = harness.drawn_row(1);
    assert!(narrow_second.adv[0] > 1.5 * harness.cell_width());
    assert_ne!(harness.chars_per_row(), wide_row_chars);
    let pos = left_quarter(&wide_second, 2, row_y(&harness, 1));
    harness.frame(vec![Event::PointerMoved(pos)]);
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, true)]);
    harness.set_screen_width(400.0);

    harness.frame(vec![Harness::press(pos, Modifiers::NONE, false)]);

    assert_eq!(
        harness.doc.cursor.position,
        Position::new(0, wide_second_start + 2)
    );
}

#[test]
fn the_scroll_range_of_a_wide_row_stays_after_it_scrolls_out_of_view() {
    let text = format!(
        "{}\n{}",
        "\u{1F600}".repeat(20),
        (0..99)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    assert!(harness.drawn_row(0).adv[0] > 1.5 * harness.cell_width());
    harness.doc.scroll_x = 1e9;
    harness.frame(vec![]);
    let at_the_end = harness.doc.scroll_x;
    assert!(at_the_end > 0.0, "{at_the_end}");
    harness.doc.scroll_y = 50.0;

    for _ in 0..4 {
        harness.frame(vec![]);
    }

    assert!(
        (harness.doc.scroll_x - at_the_end).abs() < f32::EPSILON,
        "{} vs {at_the_end}",
        harness.doc.scroll_x
    );
}

fn badge_row_fingerprint(harness: &Harness, text: &str) -> RowFingerprint {
    RowFingerprint {
        content_version: harness.doc.content_version,
        char_start: 0,
        char_end: text.chars().count(),
    }
}

fn kept_badge_cells(harness: &mut Harness, fingerprint: RowFingerprint) -> Option<Arc<Vec<f32>>> {
    let cell = harness.cell_width();
    get_render_cache(&mut harness.doc.render_cache).get_badge_row(0, fingerprint, cell)
}

#[test]
fn a_click_on_a_badge_row_maps_by_the_cells_kept_for_it() {
    let mut harness = harness(BADGE_ROW);
    harness.special_chars = true;
    harness.frame(vec![]);
    let cell = harness.cell_width();
    let fingerprint = badge_row_fingerprint(&harness, BADGE_ROW);
    let cells = EditorWidget::compute_x_positions(BADGE_ROW, cell, cell * BADGE_CHAR_FACTOR);
    let kept = kept_badge_cells(&mut harness, fingerprint);
    let scaled: Vec<f32> = cells.iter().map(|x| 2.0 * x).collect();
    let pos = Pos2::new(harness.text_left() + scaled[2] + 1.0, row_y(&harness, 0));
    harness.frame(vec![Event::PointerMoved(pos)]);
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, true)]);
    get_render_cache(&mut harness.doc.render_cache).insert_badge_row(
        0,
        fingerprint,
        cell,
        Arc::new(scaled),
    );

    harness.frame(vec![Harness::press(pos, Modifiers::NONE, false)]);

    assert_eq!(kept.as_deref(), Some(&cells));
    assert_eq!(harness.doc.cursor.position, Position::new(0, 2));
}

#[test]
fn a_click_on_a_badge_row_lands_on_the_same_cell_from_kept_and_computed_cells() {
    let mut harness = harness(BADGE_ROW);
    harness.special_chars = true;
    harness.frame(vec![]);
    let cells = badge_cells(&harness, BADGE_ROW);
    let on_6 = Pos2::new(cells[6] + 0.25 * (cells[7] - cells[6]), row_y(&harness, 0));
    let from_kept = click_caret(&mut harness, on_6);
    harness.frame(vec![Event::PointerMoved(on_6)]);
    harness.frame(vec![Harness::press(on_6, Modifiers::NONE, true)]);
    harness.doc.cursor.clear_selection();
    harness.doc.cursor.position = Position::new(0, BADGE_ROW.chars().count());
    harness.doc.insert_text("y");
    let edited = format!("{BADGE_ROW}y");
    let fingerprint = badge_row_fingerprint(&harness, &edited);
    let kept_before_the_release = kept_badge_cells(&mut harness, fingerprint);

    harness.frame(vec![Harness::press(on_6, Modifiers::NONE, false)]);

    assert!(kept_before_the_release.is_none());
    assert_eq!(
        [from_kept, harness.doc.cursor.position],
        [Position::new(0, 6); 2]
    );
}

#[test]
fn a_click_right_after_word_wrap_turns_on_maps_by_the_segment_under_the_pointer() {
    let row_chars = Harness::with_app_fonts("", 300.0).chars_per_row();
    let text = format!("{}\n{BADGE_ROW}", "x".repeat(row_chars + 10));
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    harness.special_chars = true;
    harness.frame(vec![]);
    let cell = harness.cell_width();
    let line_start = harness.doc.buffer.line_to_char(1).unwrap();
    let badge_line = RowFingerprint {
        content_version: harness.doc.content_version,
        char_start: line_start,
        char_end: line_start + BADGE_ROW.chars().count(),
    };
    let kept_under_key_1 = get_render_cache(&mut harness.doc.render_cache)
        .get_badge_row(1, badge_line, cell)
        .is_some();
    let pos = Pos2::new(harness.text_left() + 7.25 * cell, row_y(&harness, 1));
    harness.frame(vec![Event::PointerMoved(pos)]);
    harness.frame(vec![Harness::press(pos, Modifiers::NONE, true)]);
    harness.word_wrap = true;

    harness.frame(vec![Harness::press(pos, Modifiers::NONE, false)]);

    assert!(kept_under_key_1);
    assert_eq!(harness.doc.cursor.position, Position::new(0, row_chars + 7));
}

#[test]
fn a_wrapped_badge_row_places_the_caret_and_clicks_on_its_second_segment_cells() {
    let row_chars = Harness::with_app_fonts("", 300.0).chars_per_row();
    let second = "ab\u{A0}cd";
    let text = format!("{}{second}", "x".repeat(row_chars));
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    harness.word_wrap = true;
    harness.special_chars = true;
    harness.frame(vec![]);
    let cells = badge_cells(&harness, second);
    let on_4 = Pos2::new(cells[4] + 0.25 * (cells[5] - cells[4]), row_y(&harness, 1));

    let caret = caret_drawn_at(&mut harness, 0, row_chars + 3);
    let click = click_caret(&mut harness, on_4);

    assert!(
        caret.is_some_and(|x| (x - cells[3]).abs() < PX),
        "{caret:?}"
    );
    assert_eq!(click, Position::new(0, row_chars + 4));
}

#[test]
fn a_badge_row_under_the_horizontal_scrollbar_settles_without_repaint_requests() {
    let wide_line = 20;
    let text = format!("{}{}", "a\n".repeat(wide_line), "\u{A0}".repeat(20));
    let mut harness = Harness::with_app_fonts(&text, 300.0).highlighted();
    harness.special_chars = true;
    let line_height = harness.line_height();
    let rect = harness.editor_rect;
    let top_from_view = rect.height() - 0.5 * SCROLLBAR_WIDTH;
    harness.doc.scroll_y = wide_line as f32 - top_from_view / line_height;
    let row_top = rect.min.y + (wide_line as f32 - harness.doc.scroll_y) * line_height;
    assert!(harness.doc.scroll_y > 0.0);
    assert!(row_top > rect.max.y - SCROLLBAR_WIDTH && row_top < rect.max.y);
    harness.auto_focus = false;

    for _ in 0..8 {
        harness.frame(vec![]);
    }
    let settled = !harness.requested_repaint();
    harness.doc.scroll_x = 1e9;
    harness.frame(vec![]);
    let first_range = harness.doc.scroll_x;
    harness.doc.scroll_x = 1e9;
    harness.frame(vec![]);
    let second_range = harness.doc.scroll_x;

    assert!(settled);
    assert!(first_range > 0.0, "{first_range}");
    assert!((first_range - second_range).abs() < f32::EPSILON);
}

#[test]
fn turning_special_chars_on_and_off_without_an_edit_moves_badge_row_geometry_with_it() {
    let mut harness = harness(BADGE_LINK_ROW);
    let row = harness.drawn_row(0);
    let cells = badge_cells(&harness, BADGE_LINK_ROW);
    assert!(row.adv[2] > 1.5 * harness.cell_width());
    assert!((row.pen_x[3] - cells[3]).abs() > 1.0);
    let y = row_y(&harness, 0);
    caret_drawn_at(&mut harness, 0, 3);

    harness.special_chars = true;
    let caret_on = caret_drawn_at(&mut harness, 0, 3);
    let cell_6 = Pos2::new(cells[6] + 0.25 * (cells[7] - cells[6]), y);
    let click_on = click_caret(&mut harness, cell_6);
    harness.special_chars = false;
    let caret_off = caret_drawn_at(&mut harness, 0, 3);
    let click_off = click_caret(&mut harness, left_quarter(&row, 6, y));

    assert!(
        caret_on.is_some_and(|x| (x - cells[3]).abs() < PX),
        "{caret_on:?}"
    );
    assert_eq!(click_on, Position::new(0, 6));
    assert!(
        caret_off.is_some_and(|x| (x - row.pen_x[3]).abs() < PX),
        "{caret_off:?}"
    );
    assert_eq!(click_off, Position::new(0, 6));
}
