use egui::Color32;
use rust_pad_config::AppConfig;
use rust_pad_core::document::Document;

use super::*;
use crate::app::App;
use crate::editor::EditorTheme;
use crate::test_support::run_headless;

pub(super) const EMOJI_ROW: &str = "ab\u{1F600}cd https://example.com/x tail";
pub(super) const MARK_ROW: &str = "e\u{301}e\u{301}e\u{301} https://example.com/x tail";
const OFFSET_MARK_ROW: &str = "\u{2AC}\u{301}x";

fn app_fonts_context() -> egui::Context {
    let ctx = egui::Context::default();
    App::install_fonts(&ctx);
    run_headless(&ctx, egui::RawInput::default(), |_| {});
    ctx
}

fn app_font() -> FontId {
    FontId::monospace(AppConfig::default().font_size)
}

fn lay_out(ctx: &egui::Context, text: &str) -> Arc<Galley> {
    let job = LayoutJob::simple(text.to_owned(), app_font(), Color32::WHITE, f32::INFINITY);
    ctx.fonts_mut(|f| f.layout_job(job))
}

fn cell(ctx: &egui::Context) -> f32 {
    lay_out(ctx, "M").rows[0].glyphs[0].advance_width
}

fn advances(galley: &Galley) -> Vec<f32> {
    galley.rows[0]
        .glyphs
        .iter()
        .map(|g| g.advance_width)
        .collect()
}

fn drawn(galley: &Arc<Galley>) -> RowX {
    RowX::drawn(RowEntry::new(Arc::clone(galley)))
}

fn document(text: &str) -> Document {
    Document {
        buffer: text.into(),
        ..Default::default()
    }
}

#[test]
fn line_char_count_past_the_last_line_is_zero() {
    let mut doc = document("abc\ndef");
    let theme = EditorTheme::default();
    let widget = EditorWidget::new(&mut doc, &theme, None);

    let counts = [widget.line_char_count(1), widget.line_char_count(2)];

    assert_eq!(counts, [3, 0]);
}

#[test]
fn line_char_count_keeps_a_carriage_return_before_the_newline() {
    let mut doc = document("ab\r\ncd");
    let theme = EditorTheme::default();
    let widget = EditorWidget::new(&mut doc, &theme, None);
    assert_eq!(widget.doc.buffer.line_len_chars(0).unwrap(), 2);

    let count = widget.line_char_count(0);

    assert_eq!(count, 3);
}

#[test]
fn row_galley_of_a_segment_with_no_key_is_laid_out_and_not_stored() {
    let ctx = egui::Context::default();
    let mut doc = document("abc");
    let theme = EditorTheme::default();
    let info = LineSegmentInfo {
        line_y: 0.0,
        content: "abc",
        segment_char_start: 0,
        segment_char_end: 3,
        line_has_newline: false,
        scroll_x: 0.0,
        cache_line_idx: None,
        full_line_for_highlight: None,
        segment_byte_start: 0,
    };
    let mut pens = 0;

    run_headless(&ctx, egui::RawInput::default(), |ui| {
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        pens = widget
            .row_galley(ui.ctx(), &FontId::monospace(14.0), &info)
            .pens
            .len();
    });

    assert_eq!(pens, 4);
    assert!(get_render_cache(&mut doc.render_cache)
        .get(0, hash_str("abc"))
        .is_none());
}

#[test]
fn drawn_row_col_to_x_is_each_pen_boundary_and_counts_cells_past_the_end() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, EMOJI_ROW);
    let adv = advances(&galley);
    let cell = cell(&ctx);
    assert!(adv[2] > 1.5 * cell);
    let row = drawn(&galley);
    let len = adv.len();

    let after_emoji = row.col_to_x(3, cell);
    let past_end = row.col_to_x(len + 2, cell);

    assert!((after_emoji - (adv[0] + adv[1] + adv[2])).abs() < 1e-3);
    assert!((past_end - (row.end_x() + 2.0 * cell)).abs() < 1e-3);
}

#[test]
fn drawn_row_x_to_col_picks_the_nearer_edge_of_a_wide_glyph() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, EMOJI_ROW);
    let adv = advances(&galley);
    let cell = cell(&ctx);
    assert!(adv[2] > 1.5 * cell);
    let row = drawn(&galley);
    let emoji_start = row.col_to_x(2, cell);

    let at_40 = row.x_to_col(emoji_start + 0.4 * adv[2], cell);
    let at_60 = row.x_to_col(emoji_start + 0.6 * adv[2], cell);

    assert_eq!((at_40, at_60), (2, 3));
}

#[test]
fn drawn_row_x_to_col_past_the_end_counts_cells_beyond_the_last_glyph() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, EMOJI_ROW);
    let cell = cell(&ctx);
    let len = advances(&galley).len();
    let row = drawn(&galley);

    let col = row.x_to_col(row.end_x() + 2.4 * cell, cell);

    assert_eq!(col, len + 2);
}

#[test]
fn drawn_row_x_to_col_left_of_the_row_is_column_zero() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, EMOJI_ROW);
    let cell = cell(&ctx);

    let col = drawn(&galley).x_to_col(-5.0, cell);

    assert_eq!(col, 0);
}

#[test]
fn drawn_row_x_to_col_never_steps_back_across_a_continuation_glyph() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, MARK_ROW);
    let glyphs = &galley.rows[0].glyphs;
    assert!(glyphs[1].advance_width.abs() < f32::EPSILON);
    assert!(glyphs[1].pos.x > glyphs[2].pos.x);
    let cell = cell(&ctx);
    let row = drawn(&galley);
    let pen_1 = row.col_to_x(1, cell);
    let pen_3 = row.col_to_x(3, cell);

    let cols = [
        row.x_to_col(pen_1 - 1.0, cell),
        row.x_to_col(pen_1 + 1.0, cell),
        row.x_to_col(pen_3 - 1.0, cell),
    ];

    assert_eq!(cols, [1, 2, 3]);
}

#[test]
fn drawn_row_x_to_col_never_steps_back_across_an_offset_mark() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, OFFSET_MARK_ROW);
    let glyphs = &galley.rows[0].glyphs;
    let cell = cell(&ctx);
    let row = drawn(&galley);
    let pen_1 = row.col_to_x(1, cell);
    assert!(glyphs[1].pos.x < pen_1 - 1.0);
    assert_eq!(galley.rows[0].char_at(pen_1 - 1.0).0, 2);
    let x_center = row.col_to_x(2, cell) + 0.5 * glyphs[2].advance_width;

    let cols = [
        row.x_to_col(pen_1 - 1.0, cell),
        row.x_to_col(pen_1 + 1.0, cell),
        row.x_to_col(x_center + 0.1, cell),
    ];

    assert_eq!(cols, [1, 2, 3]);
}

#[test]
fn drawn_row_x_to_col_matches_epaint_char_at_away_from_glyph_centers() {
    let ctx = app_fonts_context();
    let cell = cell(&ctx);
    for text in [EMOJI_ROW, "plain ascii text"] {
        let galley = lay_out(&ctx, text);
        let placed = &galley.rows[0];
        let row = drawn(&galley);
        let xs: Vec<f32> = (0..placed.glyphs.len())
            .flat_map(|i| {
                let start = row.col_to_x(i, cell);
                let adv = placed.glyphs[i].advance_width;
                [start + 0.25 * adv, start + 0.75 * adv]
            })
            .collect();
        let centers: Vec<f32> = placed
            .glyphs
            .iter()
            .map(|g| placed.pos.x + g.logical_rect().center().x)
            .collect();
        assert!(xs
            .iter()
            .all(|x| centers.iter().all(|c| (x - c).abs() >= 1.0)));

        let ours: Vec<usize> = xs.iter().map(|&x| row.x_to_col(x, cell)).collect();
        let epaint: Vec<usize> = xs
            .iter()
            .map(|&x| placed.char_at(x - placed.pos.x).0)
            .collect();

        assert_eq!(ours, epaint, "{text:?}");
    }
}

#[test]
fn pen_boundaries_sit_within_a_pixel_right_of_epaint_glyph_origins() {
    let ctx = app_fonts_context();
    let galley = lay_out(&ctx, EMOJI_ROW);
    let placed = &galley.rows[0];
    let cell = cell(&ctx);
    let row = drawn(&galley);

    let offsets: Vec<f32> = [1, 3, 6, 26]
        .iter()
        .map(|&col| row.col_to_x(col, cell) - (placed.pos.x + placed.glyphs[col].pos.x))
        .collect();

    assert!(
        offsets.iter().all(|d| (-0.125..=0.875).contains(d)),
        "{offsets:?}"
    );
}
