//! A headless harness that drives the editor widget with pointer, modifier
//! and key events, one egui pass per frame, and reads the document and the
//! frame's output back.

use egui::epaint::TextShape;
use egui::text::LayoutJob;
use egui::{
    Color32, CursorIcon, Event, FontId, Id, Modifiers, Pos2, Rect, Sense, Shape, TextFormat,
};
use rust_pad_config::AppConfig;
use rust_pad_core::cursor::Position;
use rust_pad_core::document::Document;

use super::widget::{EditorWidget, SCROLLBAR_WIDTH, TEXT_LEFT_PADDING};
use crate::app::App;
use crate::editor::{EditorTheme, SyntaxHighlighter};
use crate::test_support::{command_modifiers, run_headless, run_headless_output};

const SCREEN_HEIGHT: f32 = 400.0;
const DIALOG_AREA: &str = "harness dialog";
const DIALOG_FIELD: &str = "harness dialog field";
const WINDOW_TITLE: &str = "harness window";

struct FrameReport {
    activated: Option<String>,
    right_clicked: Option<String>,
    cursor_icon: CursorIcon,
}

/// One text row as the frame drew it, in screen coordinates.
pub(super) struct DrawnRow {
    /// The pen boundary before each glyph and after the last one: the text
    /// shape's x plus its row's x plus the running sum of glyph advances.
    pub(super) pen_x: Vec<f32>,
    /// Each glyph's advance.
    pub(super) adv: Vec<f32>,
    /// Each glyph's origin: the text shape's x plus its row's and glyph's x.
    pub(super) origin_x: Vec<f32>,
}

pub(super) struct Harness {
    ctx: egui::Context,
    pub(super) doc: Document,
    theme: EditorTheme,
    /// The highlighter each frame passes to the editor; `None` unless
    /// [`Self::highlighted`] set one.
    highlighter: Option<SyntaxHighlighter>,
    pub(super) clickable_links: bool,
    pub(super) word_wrap: bool,
    pub(super) line_numbers: bool,
    pub(super) special_chars: bool,
    pub(super) modal_dialog_open: bool,
    pub(super) underline_links_under_modal: bool,
    pub(super) auto_focus: bool,
    /// When set, each frame also draws a dialog stand-in: an area of its own
    /// over this screen rectangle, filled by one clickable, focusable field.
    pub(super) dialog: Option<Rect>,
    /// When set, each frame also draws a resizable `egui::Window` that
    /// starts at this screen rectangle; `window_rect` reports where it is.
    pub(super) window: Option<Rect>,
    pub(super) window_rect: Rect,
    screen: Rect,
    pub(super) time: f64,
    pub(super) editor_rect: Rect,
    editor_id: Id,
}

impl Harness {
    pub(super) fn new(
        text: &str,
        clickable_links: bool,
        word_wrap: bool,
        screen_width: f32,
    ) -> Self {
        Self::build(
            egui::Context::default(),
            EditorTheme::default(),
            text,
            clickable_links,
            word_wrap,
            screen_width,
        )
    }

    /// A harness on the app's own fonts at the app's default font size,
    /// with links and word wrap off.
    pub(super) fn with_app_fonts(text: &str, screen_width: f32) -> Self {
        let ctx = egui::Context::default();
        App::install_fonts(&ctx);
        let font_size = AppConfig::default().font_size;
        let theme = EditorTheme {
            font_size,
            font_id: FontId::monospace(font_size),
            ..EditorTheme::default()
        };
        Self::build(ctx, theme, text, false, false, screen_width)
    }

    fn build(
        ctx: egui::Context,
        theme: EditorTheme,
        text: &str,
        clickable_links: bool,
        word_wrap: bool,
        screen_width: f32,
    ) -> Self {
        let mut harness = Self {
            ctx,
            doc: Document {
                buffer: text.into(),
                ..Default::default()
            },
            theme,
            highlighter: None,
            clickable_links,
            word_wrap,
            line_numbers: false,
            special_chars: false,
            modal_dialog_open: false,
            underline_links_under_modal: false,
            auto_focus: true,
            dialog: None,
            window: None,
            window_rect: Rect::NOTHING,
            screen: Rect::from_min_size(Pos2::ZERO, egui::vec2(screen_width, SCREEN_HEIGHT)),
            time: 0.0,
            editor_rect: Rect::NOTHING,
            editor_id: Id::NULL,
        };
        harness.frame(vec![]);
        harness.frame(vec![]);
        harness
    }

    /// The harness with a syntax highlighter passed to the editor from the
    /// next frame on, as the app passes one, and two frames drawn with it.
    pub(super) fn highlighted(mut self) -> Self {
        self.highlighter = Some(SyntaxHighlighter::new());
        self.frame(vec![]);
        self.frame(vec![]);
        self
    }

    /// Sets the screen width the next frame lays the editor out on.
    pub(super) fn set_screen_width(&mut self, width: f32) {
        self.screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(width, SCREEN_HEIGHT));
    }

    fn raw(&mut self, events: Vec<Event>) -> egui::RawInput {
        self.time += 0.05;
        egui::RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.time),
            focused: true,
            events,
            ..Default::default()
        }
    }

    pub(super) fn frame(&mut self, events: Vec<Event>) -> Option<String> {
        self.frame_report(events).activated
    }

    fn frame_report(&mut self, events: Vec<Event>) -> FrameReport {
        let raw = self.raw(events);
        let mut activated = None;
        let mut right_clicked = None;
        let mut editor_rect = Rect::NOTHING;
        let mut editor_id = Id::NULL;
        let mut window_rect = Rect::NOTHING;
        let output = run_headless_output(&self.ctx, raw, |ui| {
            let mut editor =
                EditorWidget::new(&mut self.doc, &self.theme, self.highlighter.as_ref());
            editor.show_line_numbers = self.line_numbers;
            editor.show_special_chars = self.special_chars;
            editor.modal_dialog_open = self.modal_dialog_open;
            editor.underline_links_under_modal = self.underline_links_under_modal;
            editor.word_wrap = self.word_wrap;
            editor.clickable_links = self.clickable_links;
            editor.auto_focus = self.auto_focus;
            let response = editor.show(ui);
            editor_rect = response.rect;
            editor_id = response.id;
            activated = editor.activated_link.take();
            right_clicked = editor.right_clicked_link.take();
            if let Some(rect) = self.dialog {
                egui::Area::new(Id::new(DIALOG_AREA))
                    .fixed_pos(rect.min)
                    .show(ui.ctx(), |ui| {
                        let (field, _) = ui.allocate_exact_size(rect.size(), Sense::hover());
                        ui.interact(field, Id::new(DIALOG_FIELD), Sense::click());
                    });
            }
            if let Some(rect) = self.window {
                let shown = egui::Window::new(WINDOW_TITLE)
                    .default_rect(rect)
                    .resizable(true)
                    .show(ui.ctx(), |ui| ui.label(WINDOW_TITLE));
                if let Some(shown) = shown {
                    window_rect = shown.response.rect;
                }
            }
        });
        self.editor_rect = editor_rect;
        self.editor_id = editor_id;
        self.window_rect = window_rect;
        FrameReport {
            activated,
            right_clicked,
            cursor_icon: output.platform_output.cursor_icon,
        }
    }

    pub(super) fn editor_has_focus(&self) -> bool {
        self.ctx.memory(|m| m.has_focus(self.editor_id))
    }

    pub(super) fn dialog_has_focus(&self) -> bool {
        self.ctx.memory(|m| m.has_focus(Id::new(DIALOG_FIELD)))
    }

    /// Moves the keyboard focus to the dialog stand-in's field, as a dialog
    /// that grabs focus when it opens does.
    pub(super) fn focus_dialog(&mut self) {
        self.ctx
            .memory_mut(|m| m.request_focus(Id::new(DIALOG_FIELD)));
    }

    /// Runs one pass with `events` that draws nothing, so the editor gets no
    /// response that frame.
    pub(super) fn frame_without_editor(&mut self, events: Vec<Event>) {
        let raw = self.raw(events);
        run_headless(&self.ctx, raw, |_| {});
    }

    fn frame_shapes(&mut self) -> Vec<Shape> {
        let raw = self.raw(vec![]);
        let output = run_headless_output(&self.ctx, raw, |ui| {
            let mut editor =
                EditorWidget::new(&mut self.doc, &self.theme, self.highlighter.as_ref());
            editor.show_line_numbers = false;
            editor.show_special_chars = self.special_chars;
            editor.modal_dialog_open = self.modal_dialog_open;
            editor.underline_links_under_modal = self.underline_links_under_modal;
            editor.word_wrap = self.word_wrap;
            editor.clickable_links = self.clickable_links;
            editor.show(ui);
        });
        output
            .shapes
            .into_iter()
            .map(|clipped| clipped.shape)
            .collect()
    }

    pub(super) fn char_width(&self) -> f32 {
        let font_id = FontId::monospace(self.theme.font_size);
        let mut job = LayoutJob::default();
        job.append(
            "M",
            0.0,
            TextFormat {
                font_id,
                ..Default::default()
            },
        );
        self.ctx.fonts_mut(|f| f.layout_job(job)).rect.width()
    }

    pub(super) fn line_height(&self) -> f32 {
        self.theme.font_size * self.theme.line_height_factor
    }

    /// Whether the last frame requested an immediate repaint.
    pub(super) fn requested_repaint(&self) -> bool {
        self.ctx.requested_repaint_last_pass()
    }

    pub(super) fn text_left(&self) -> f32 {
        self.editor_rect.min.x + TEXT_LEFT_PADDING
    }

    pub(super) fn chars_per_row(&self) -> usize {
        ((self.editor_rect.width() - SCROLLBAR_WIDTH) / self.char_width()).floor() as usize
    }

    /// The x a full word-wrapped row of cells ends at, line numbers off: the
    /// text's left edge plus the cells the widget fits in a wrapped row.
    pub(super) fn wrap_row_end(&self) -> f32 {
        let cell = self.cell_width();
        let row_cells = ((self.editor_rect.width() - SCROLLBAR_WIDTH) / cell).floor();
        self.text_left() + row_cells * cell
    }

    pub(super) fn point(&self, row: usize, col: usize) -> Pos2 {
        Pos2::new(
            self.text_left() + (col as f32 + 0.25) * self.char_width(),
            self.editor_rect.min.y + (row as f32 + 0.5) * self.line_height(),
        )
    }

    pub(super) fn press(pos: Pos2, modifiers: Modifiers, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        }
    }

    fn secondary_press(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    pub(super) fn hover(&mut self, pos: Pos2, modifiers: Modifiers) -> CursorIcon {
        self.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
        ]);
        let icon = self.frame_report(vec![]).cursor_icon;
        self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        self.time += 1.0;
        icon
    }

    pub(super) fn right_click(&mut self, pos: Pos2) -> Option<String> {
        let mut link = self
            .frame_report(vec![Event::PointerMoved(pos)])
            .right_clicked;
        link = link.or(self
            .frame_report(vec![Self::secondary_press(pos, true)])
            .right_clicked);
        link = link.or(self
            .frame_report(vec![Self::secondary_press(pos, false)])
            .right_clicked);
        self.time += 1.0;
        link
    }

    pub(super) fn ctrl_drag_icon(&mut self, from: Pos2, to: Pos2) -> CursorIcon {
        let modifiers = command_modifiers();
        self.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(from),
        ]);
        self.frame(vec![Self::press(from, modifiers, true)]);
        self.frame(vec![Event::PointerMoved(to)]);
        let icon = self.frame_report(vec![]).cursor_icon;
        self.frame(vec![Self::press(to, modifiers, false)]);
        self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        self.time += 1.0;
        icon
    }

    pub(super) fn click(&mut self, pos: Pos2, modifiers: Modifiers) -> Option<String> {
        let mut link = self.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
        ]);
        link = link.or(self.frame(vec![Self::press(pos, modifiers, true)]));
        link = link.or(self.frame(vec![Self::press(pos, modifiers, false)]));
        link = link.or(self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]));
        self.time += 1.0;
        link
    }

    pub(super) fn double_click(&mut self, pos: Pos2, modifiers: Modifiers) -> [Option<String>; 2] {
        self.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
        ]);
        self.frame(vec![Self::press(pos, modifiers, true)]);
        let first = self.frame(vec![Self::press(pos, modifiers, false)]);
        self.frame(vec![Self::press(pos, modifiers, true)]);
        let second = self.frame(vec![Self::press(pos, modifiers, false)]);
        self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        self.time += 1.0;
        [first, second]
    }

    pub(super) fn link_underlines(&mut self) -> Vec<[Pos2; 2]> {
        let link_color: Color32 = self.theme.link_color;
        self.frame_shapes()
            .into_iter()
            .filter_map(|shape| match shape {
                Shape::LineSegment { points, stroke } if stroke.color == link_color => Some(points),
                _ => None,
            })
            .collect()
    }

    /// The screen x of glyph `col` on the editor's text row `row`, as the
    /// next frame draws it: the text shape's x plus its row's and glyph's
    /// offsets. This is the whole-pixel origin epaint gives the glyph; with
    /// subpixel binning the ink can sit up to 0.75 px right of it.
    pub(super) fn drawn_glyph_x(&mut self, row: usize, col: usize) -> f32 {
        let mut texts: Vec<TextShape> = self
            .frame_shapes()
            .into_iter()
            .filter_map(|shape| match shape {
                Shape::Text(text) => Some(text),
                _ => None,
            })
            .collect();
        texts.sort_by(|a, b| a.pos.y.total_cmp(&b.pos.y));
        let text = &texts[row];
        let placed = &text.galley.rows[0];
        text.pos.x + placed.pos.x + placed.glyphs[col].pos.x
    }

    /// The editor's character cell: the advance of "M" in the editor font at
    /// the theme's font size, as the widget measures it.
    pub(super) fn cell_width(&self) -> f32 {
        let job = LayoutJob::simple_singleline(
            "M".to_owned(),
            FontId::monospace(self.theme.font_size),
            Color32::WHITE,
        );
        self.ctx.fonts_mut(|f| f.layout_job(job)).rows[0].glyphs[0].advance_width
    }

    /// The text shapes the next frame draws.
    pub(super) fn texts(&mut self) -> Vec<TextShape> {
        self.frame_shapes()
            .into_iter()
            .filter_map(|shape| match shape {
                Shape::Text(text) => Some(text),
                _ => None,
            })
            .collect()
    }

    /// Text row `row` of the editor as the next frame draws it: the text
    /// shape with the most glyphs whose top lies in that row's band, at the
    /// document's zoom.
    pub(super) fn drawn_row(&mut self, row: usize) -> DrawnRow {
        let line_height = self.line_height() * self.doc.zoom_level;
        let top = self.editor_rect.min.y + row as f32 * line_height;
        let text = self
            .texts()
            .into_iter()
            .filter(|text| text.pos.y >= top && text.pos.y < top + line_height)
            .max_by_key(|text| text.galley.rows.first().map_or(0, |r| r.glyphs.len()))
            .expect("the frame draws a text shape on the row");
        let placed = &text.galley.rows[0];
        let left = text.pos.x + placed.pos.x;
        let mut pen = left;
        let mut drawn = DrawnRow {
            pen_x: vec![pen],
            adv: Vec::new(),
            origin_x: Vec::new(),
        };
        for glyph in &placed.glyphs {
            drawn.adv.push(glyph.advance_width);
            drawn.origin_x.push(left + glyph.pos.x);
            pen += glyph.advance_width;
            drawn.pen_x.push(pen);
        }
        drawn
    }

    /// The rectangles filled with `color` in the next frame.
    pub(super) fn rects_filled(&mut self, color: Color32) -> Vec<Rect> {
        self.frame_shapes()
            .into_iter()
            .filter_map(|shape| match shape {
                Shape::Rect(rect) if rect.fill == color => Some(rect.rect),
                _ => None,
            })
            .collect()
    }

    /// The screen x of each caret the next frame draws in `color`.
    pub(super) fn caret_xs(&mut self, color: Color32) -> Vec<f32> {
        self.frame_shapes()
            .into_iter()
            .filter_map(|shape| match shape {
                Shape::LineSegment { points, stroke } if stroke.color == color => Some(points[0].x),
                _ => None,
            })
            .collect()
    }

    /// Puts the primary caret at `(line, col)` with a fresh activity time,
    /// so the next frame draws it.
    pub(super) fn set_caret(&mut self, line: usize, col: usize) {
        self.doc.cursor.position = Position::new(line, col);
        self.doc.cursor_activity_time = self.time;
    }

    /// The screen x of the primary caret the next frame draws, or `None`
    /// when it draws none.
    pub(super) fn caret_x(&mut self) -> Option<f32> {
        let cursor_color = self.theme.cursor_color;
        self.frame_shapes()
            .into_iter()
            .find_map(|shape| match shape {
                Shape::LineSegment { points, stroke } if stroke.color == cursor_color => {
                    Some(points[0].x)
                }
                _ => None,
            })
    }
}
