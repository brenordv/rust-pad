use egui::{Color32, Event, Key, Pos2, RawInput};

use super::super::render_cache::get_render_cache;
use super::super::test_harness::Harness;
use super::super::theme::EditorTheme;
use super::super::widget::SCROLLBAR_WIDTH;
use super::*;
use crate::app::App;
use crate::test_support::{command_modifiers, key_press, run_headless};

const SCREEN: f32 = 300.0;
/// Error allowed in a sum of glyph advances, in px.
const SUM_PX: f32 = 0.01;
const EMOJI: char = '\u{1F600}';
const IDEOGRAPH: char = '\u{4E2D}';
/// A tag char: no bundled face maps it, and laid out alone it draws nothing.
const UNMAPPED_INVISIBLE: char = '\u{E0061}';
const URL: &str = "https://example.com";

/// Runs `measure` inside a headless pass of a context with the app's
/// fonts, with the editor font at `size` and its cell width.
fn with_app_fonts<T>(size: f32, measure: impl FnOnce(&egui::Context, &FontId, f32) -> T) -> T {
    let ctx = egui::Context::default();
    App::install_fonts(&ctx);
    let font_id = FontId::monospace(size);
    let mut measure = Some(measure);
    let mut result = None;
    run_headless(&ctx, RawInput::default(), |ui| {
        if let Some(measure) = measure.take() {
            let cell = drawn_cells(ui.ctx(), &font_id, 1.0, 'M');
            result = Some(measure(ui.ctx(), &font_id, cell));
        }
    });
    result.expect("the pass ran the measurement")
}

fn wrapped(text: &str) -> Harness {
    let mut harness = Harness::with_app_fonts(text, SCREEN);
    harness.word_wrap = true;
    harness.frame(vec![]);
    harness
}

fn kept_map(harness: &mut Harness) -> Option<Arc<WrapMap>> {
    get_render_cache(&mut harness.doc.render_cache)
        .wrap_map()
        .cloned()
}

fn same_map(a: &Option<Arc<WrapMap>>, b: &Option<Arc<WrapMap>>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
}

#[test]
fn each_char_is_measured_once_also_when_it_draws_nothing() {
    let mut glyphs = GlyphCells::new();
    let mut measured = Vec::new();
    let chars = [
        '\u{80}',
        '\u{301}',
        '\u{10FFFF}',
        '\u{80}',
        '\u{301}',
        '\u{10FFFF}',
    ];

    let widths = chars.map(|c| {
        glyphs.cells(c, |c, _| {
            measured.push(c);
            if c == '\u{301}' {
                0.0
            } else {
                1.5
            }
        })
    });

    assert_eq!(measured, ['\u{80}', '\u{301}', '\u{10FFFF}']);
    assert_eq!(widths, [1.5, 0.0, 1.5, 1.5, 0.0, 1.5]);
}

#[test]
fn an_unmapped_char_measured_first_leaves_every_unmapped_char_the_replacement_glyphs_width() {
    let (mapped, invisible_alone, probe_alone, measured, ideograph_alone) =
        with_app_fonts(16.0, |ctx, font_id, cell| {
            let mapped = [UNMAPPED_INVISIBLE, IDEOGRAPH, UNMAPPED_PROBE]
                .map(|c| ctx.fonts_mut(|fonts| fonts.has_glyph(font_id, c)));
            let mut replacement = None;
            let measured = [UNMAPPED_INVISIBLE, IDEOGRAPH]
                .map(|c| measured_cells(ctx, font_id, cell, c, &mut replacement));
            (
                mapped,
                drawn_cells(ctx, font_id, cell, UNMAPPED_INVISIBLE),
                drawn_cells(ctx, font_id, cell, UNMAPPED_PROBE),
                measured,
                drawn_cells(ctx, font_id, cell, IDEOGRAPH),
            )
        });

    assert_eq!(mapped, [false; 3]);
    assert_eq!(invisible_alone, 0.0);
    assert!(ideograph_alone > 1.0, "{ideograph_alone}");
    assert_eq!(probe_alone, ideograph_alone);
    assert_eq!(measured, [ideograph_alone; 2]);
}

#[test]
fn a_chars_width_in_cells_is_the_same_at_every_font_size() {
    let at = |size: f32| {
        with_app_fonts(size, |ctx, font_id, cell| {
            [EMOJI, '\u{FF21}', IDEOGRAPH].map(|c| drawn_cells(ctx, font_id, cell, c))
        })
    };

    let small = at(16.0);
    let large = at(24.0);

    assert!(small[0] > 1.5, "{small:?}");
    assert!(
        small.iter().zip(&large).all(|(a, b)| (a - b).abs() < 1e-5),
        "{small:?} vs {large:?}"
    );
}

#[test]
fn rows_of_emoji_measured_before_a_zoom_stay_within_a_full_row_after_it() {
    let mut harness = wrapped(&EMOJI.to_string().repeat(60));
    harness.set_screen_width(2.0 * SCREEN);
    harness.doc.zoom_level = 2.0;
    harness.frame(vec![]);
    let cell = 2.0 * harness.cell_width();
    let row_cells = ((harness.editor_rect.width() - SCROLLBAR_WIDTH) / cell).floor();
    let limit = harness.text_left() + row_cells * cell;

    let ends: Vec<f32> = harness
        .texts()
        .iter()
        .map(|shape| {
            let pens = pen_positions(&shape.galley);
            shape.pos.x + shape.galley.rows[0].pos.x + pens.last().copied().unwrap_or(0.0)
        })
        .collect();

    assert!(ends.len() > 1, "{ends:?}");
    assert!(
        ends.iter().all(|&end| end <= limit + SUM_PX),
        "limit {limit}: {ends:?}"
    );
}

#[test]
fn rows_drawn_on_badge_cells_stay_within_a_full_row_of_cells() {
    let special = EditorTheme::default().special_char_color;
    let chip = Color32::from_rgba_premultiplied(
        special.r() / 2,
        special.g() / 2,
        special.b() / 2,
        special.a() / 2,
    );
    let texts = [
        ("\u{A0}".repeat(30), 30),
        (format!("a\u{200D}{EMOJI}").repeat(20), 20),
    ];

    let drawn = texts.map(|(text, badges)| {
        let mut harness = Harness::with_app_fonts(&text, SCREEN);
        harness.word_wrap = true;
        harness.special_chars = true;
        harness.frame(vec![]);
        let limit = harness.wrap_row_end() + SUM_PX;
        let chips: Vec<f32> = harness
            .rects_filled(chip)
            .iter()
            .map(|rect| rect.max.x)
            .collect();
        let glyph_ends: Vec<f32> = harness
            .texts()
            .iter()
            .map(|shape| {
                let pens = pen_positions(&shape.galley);
                shape.pos.x + shape.galley.rows[0].pos.x + pens.last().copied().unwrap_or(0.0)
            })
            .collect();
        let past = chips
            .iter()
            .chain(&glyph_ends)
            .filter(|&&x| x > limit)
            .count();
        (chips.len(), badges, past)
    });

    assert_eq!(drawn.map(|(chips, badges, _)| chips == badges), [true; 2]);
    assert_eq!(drawn.map(|(_, _, past)| past), [0; 2]);
}

#[test]
fn an_unchanged_frame_reuses_the_kept_wrap_map_and_an_edit_frame_replaces_it() {
    let mut harness = wrapped(&EMOJI.to_string().repeat(40));
    let mut maps = vec![kept_map(&mut harness)];

    for events in [vec![], vec![Event::Text("x".into())], vec![], vec![]] {
        harness.frame(events);
        maps.push(kept_map(&mut harness));
    }

    assert!(maps[0].is_some());
    assert_eq!(
        maps.windows(2)
            .map(|pair| same_map(&pair[0], &pair[1]))
            .collect::<Vec<_>>(),
        [true, false, true, true]
    );
}

#[test]
fn each_input_to_the_rows_rebuilds_the_kept_wrap_map() {
    let changes: [fn(&mut Harness); 5] = [
        |harness| harness.doc.insert_text("x"),
        |harness| harness.set_screen_width(SCREEN + 100.0),
        |harness| harness.line_numbers = true,
        |harness| harness.doc.zoom_level = 2.0,
        |harness| harness.special_chars = true,
    ];

    let rebuilt = changes.map(|change| {
        let mut harness = wrapped(&format!("{EMOJI}\u{A0}").repeat(40));
        let before = kept_map(&mut harness);
        change(&mut harness);
        harness.frame(vec![]);
        !same_map(&before, &kept_map(&mut harness))
    });

    assert_eq!(rebuilt, [true; 5]);
}

#[test]
fn ctrl_click_past_the_end_of_a_row_of_emoji_ignores_a_link_starting_the_next_row() {
    let mut harness = wrapped(&format!("{}a{URL}", EMOJI.to_string().repeat(16)));
    harness.clickable_links = true;
    harness.frame(vec![]);
    let mut texts = harness.texts();
    texts.sort_by(|a, b| a.pos.y.total_cmp(&b.pos.y));
    let first_row = &texts[0];
    let first_row_end = first_row.pos.x
        + first_row.galley.rows[0].pos.x
        + pen_positions(&first_row.galley)
            .last()
            .copied()
            .unwrap_or(0.0);
    let pos = Pos2::new(
        first_row_end - 0.25 * harness.cell_width(),
        harness.point(0, 0).y,
    );

    let link = harness.click(pos, command_modifiers());

    assert_eq!(first_row.galley.job.text.chars().count(), 17);
    assert!(texts[1].galley.job.text.starts_with("https"));
    assert_eq!(link, None);
}

#[test]
fn enter_then_arrow_down_in_one_frame_keeps_the_caret_on_a_line() {
    let mut harness = wrapped(&EMOJI.to_string().repeat(40));
    harness.set_caret(0, 20);

    harness.frame(vec![key_press(Key::Enter), key_press(Key::ArrowDown)]);

    let caret = harness.doc.cursor.position;
    let line_len = harness.doc.buffer.line_len_chars(caret.line).unwrap_or(0);
    assert_eq!(harness.doc.buffer.len_lines(), 2);
    assert!(caret.col <= line_len, "{caret:?} on a line of {line_len}");
}
