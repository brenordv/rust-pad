//! The width each char draws in the editor font, measured for word wrap,
//! and the wrap map built from those widths, kept between frames.

use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{Color32, FontId};

use super::render_cache::get_render_cache;
use super::row_geometry::pen_positions;
use super::widget::EditorWidget;
use super::wrap_map::WrapMap;

/// Chars per page of [`GlyphCells`].
const PAGE_LEN: usize = 256;
/// Pages that cover every char.
const PAGE_COUNT: usize = char::MAX as usize / PAGE_LEN + 1;
/// A noncharacter that no bundled font face maps and that is neither a mark
/// nor default-ignorable, so laid out alone it draws the replacement glyph.
const UNMAPPED_PROBE: char = '\u{FFFF}';

/// The width each non-ASCII char draws in the editor font, in cells,
/// measured once.
///
/// A glyph's advance and the cell both scale with the font size, so a width
/// in cells holds at every size and zoom. Widths sit in pages of
/// [`PAGE_LEN`] chars indexed by code point, allocated on first use; `NAN`
/// marks a char not measured yet, a value a measurement never returns.
pub(crate) struct GlyphCells {
    pages: Vec<Option<Box<[f32; PAGE_LEN]>>>,
    /// The width of the replacement glyph, drawn for every char the font
    /// family has no glyph for, once measured.
    replacement: Option<f32>,
}

impl GlyphCells {
    /// A table with no width measured yet.
    pub(crate) fn new() -> Self {
        Self {
            pages: Vec::new(),
            replacement: None,
        }
    }

    /// Returns the width `c` draws, in cells: the one kept for it, or the
    /// one `measure` returns, kept. `measure` gets the replacement glyph's
    /// width to read or fill as well.
    pub(super) fn cells(
        &mut self,
        c: char,
        measure: impl FnOnce(char, &mut Option<f32>) -> f32,
    ) -> f32 {
        if self.pages.is_empty() {
            self.pages.resize_with(PAGE_COUNT, || None);
        }
        let code = c as usize;
        let Some(page) = self.pages.get_mut(code / PAGE_LEN) else {
            // Every char's page index is below `PAGE_COUNT`; measure without
            // keeping should that ever not hold.
            return measure(c, &mut self.replacement);
        };
        let page = page.get_or_insert_with(|| Box::new([f32::NAN; PAGE_LEN]));
        let slot = &mut page[code % PAGE_LEN];
        if slot.is_nan() {
            *slot = measure(c, &mut self.replacement);
        }
        *slot
    }
}

/// What a wrap map was built for: the document text, the row width in
/// cells, and whether rows holding a badge char draw on badge cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WrapKey {
    pub(crate) content_version: u64,
    pub(crate) chars_per_line: usize,
    pub(crate) special_chars: bool,
}

/// Returns the width `c` draws in `font_id` laid out alone, in cells of
/// `cell_width`. A char no face of the font has a glyph for draws the
/// replacement glyph, whose width `replacement` keeps once measured.
fn measured_cells(
    ctx: &egui::Context,
    font_id: &FontId,
    cell_width: f32,
    c: char,
    replacement: &mut Option<f32>,
) -> f32 {
    if ctx.fonts_mut(|fonts| fonts.has_glyph(font_id, c)) {
        return drawn_cells(ctx, font_id, cell_width, c);
    }
    *replacement.get_or_insert_with(|| drawn_cells(ctx, font_id, cell_width, UNMAPPED_PROBE))
}

/// Returns the width `c` draws laid out alone in `font_id`, in cells of
/// `cell_width`: the last pen position of its galley over the cell, at
/// least 0.
fn drawn_cells(ctx: &egui::Context, font_id: &FontId, cell_width: f32, c: char) -> f32 {
    let job = LayoutJob::simple_singleline(c.to_string(), font_id.clone(), Color32::WHITE);
    let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job));
    let width = pen_positions(&galley).last().copied().unwrap_or(0.0);
    (width / cell_width).max(0.0)
}

impl EditorWidget<'_> {
    /// Returns the wrap map of the document's text at `chars_per_line`
    /// cells a row: the map kept in the render cache when it was built for
    /// the same content version, row width and Show Special Characters
    /// setting, otherwise a new one, kept in its place.
    ///
    /// Chars are measured in the editor font at the theme's font size
    /// without the document's zoom: a width in cells is the same at every
    /// size, and the glyphs a measurement lays out stay at that size.
    pub(super) fn wrap_map_for(
        &mut self,
        ctx: &egui::Context,
        chars_per_line: usize,
    ) -> Arc<WrapMap> {
        let key = WrapKey {
            content_version: self.doc.content_version,
            chars_per_line,
            special_chars: self.show_special_chars,
        };
        let cache = get_render_cache(&mut self.doc.render_cache);
        if let Some(kept) = cache.kept_wrap_map(key) {
            return kept;
        }
        let font_id = FontId::monospace(self.theme.font_size);
        let cell_width = drawn_cells(ctx, &font_id, 1.0, 'M');
        let glyphs = &mut cache.glyph_cells;
        let wrap_map = Arc::new(WrapMap::build(
            &self.doc.buffer,
            chars_per_line,
            key.special_chars,
            |c| {
                glyphs.cells(c, |c, replacement| {
                    measured_cells(ctx, &font_id, cell_width, c, replacement)
                })
            },
        ));
        cache.keep_wrap_map(key, Arc::clone(&wrap_map));
        wrap_map
    }
}

#[cfg(test)]
mod tests;
