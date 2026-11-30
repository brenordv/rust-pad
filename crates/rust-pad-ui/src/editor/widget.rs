//! Core editor widget: layout, rendering, scrolling, and mouse interaction.
//!
//! The `EditorWidget` struct ties together all editor subsystems (input, scrollbars,
//! special characters, word-wrap) and implements the main `show()` method that egui
//! calls each frame.

use egui::{
    text::LayoutJob, Color32, FontId, Pos2, Rect, Response, Sense, Stroke, TextFormat, Ui, Vec2,
};
use rust_pad_core::bookmarks::BookmarkManager;
use rust_pad_core::cursor::Position;
use rust_pad_core::document::{Document, ScrollbarDrag};

use super::painter::SyntaxHighlighter;
use super::render_cache::{get_render_cache, hash_str, SyntaxNameHash, SyntaxThemeHash};
use super::theme::EditorTheme;
use super::wrap_map::WrapMap;

/// Extracts a line's content as a String, stripping the trailing newline if present.
///
/// Uses a single allocation instead of the previous pattern of
/// `l.to_string()` followed by `.trim_end_matches('\n').to_string()`.
pub(super) fn line_content_string(slice: ropey::RopeSlice<'_>) -> String {
    let n = slice.len_chars();
    if n > 0 && slice.char(n - 1) == '\n' {
        slice.slice(..n - 1).to_string()
    } else {
        slice.to_string()
    }
}

/// Returns true if a `RopeSlice` ends with a newline character.
fn rope_slice_ends_with_newline(slice: ropey::RopeSlice<'_>) -> bool {
    let n = slice.len_chars();
    n > 0 && slice.char(n - 1) == '\n'
}

/// Bit-exact snapshot of the viewport offsets, for edge-detecting viewport
/// movement across a pass. `to_bits` comparison because this is identity
/// detection on copied values (no arithmetic), where float-equality lints
/// don't apply semantically.
fn viewport_bits(doc: &Document) -> (u32, u32) {
    (doc.scroll_x.to_bits(), doc.scroll_y.to_bits())
}

/// Scrollbar track width in logical pixels.
pub(crate) const SCROLLBAR_WIDTH: f32 = 14.0;
/// Minimum scrollbar thumb size in logical pixels.
pub(crate) const SCROLLBAR_MIN_THUMB: f32 = 20.0;

/// Left padding inside the text area so content doesn't touch the gutter edge.
pub(super) const TEXT_LEFT_PADDING: f32 = 6.0;

/// Per-segment rendering parameters shared between wrapped and non-wrapped paths.
pub(super) struct LineSegmentInfo<'a> {
    /// Y position of this line/segment on screen.
    line_y: f32,
    /// The visible text content (full line for non-wrapped, segment for wrapped).
    content: &'a str,
    /// Document char offset where this segment starts.
    pub(super) segment_char_start: usize,
    /// Document char offset where this segment ends.
    pub(super) segment_char_end: usize,
    /// Whether the logical line ends with a newline.
    line_has_newline: bool,
    /// Horizontal scroll offset (0.0 for wrapped mode).
    pub(super) scroll_x: f32,
    /// When `Some(idx)`, enables galley caching for this line index.
    cache_line_idx: Option<usize>,
    /// Full logical line content for syntax highlighting context (wrapped mode only).
    /// When set, the highlighter processes the full line and clips to this segment.
    full_line_for_highlight: Option<&'a str>,
    /// Byte offset of this segment within `full_line_for_highlight`.
    segment_byte_start: usize,
}

struct FrameLayout {
    font_id: FontId,
    effective_font_size: f32,
    line_height: f32,
    char_width: f32,
    gutter_width: f32,
    text_area: Rect,
    gutter_rect: Rect,
    vscroll_width: f32,
    hscroll_height: f32,
    needs_vscroll: bool,
    needs_hscroll: bool,
    content_width: f32,
    visible_lines: usize,
    max_scroll_y: f32,
}

/// The custom editor widget that renders a Document.
pub struct EditorWidget<'a> {
    pub doc: &'a mut Document,
    pub theme: &'a EditorTheme,
    pub highlighter: Option<&'a SyntaxHighlighter>,
    pub word_wrap: bool,
    pub show_special_chars: bool,
    pub show_line_numbers: bool,
    /// When true, the editor won't auto-grab focus. Set when any dialog
    /// (modal or non-modal) is open, so the dialog's widgets can keep focus.
    pub dialog_open: bool,
    /// When true, the editor suppresses keyboard input entirely. Set only
    /// for modal dialogs (Settings, About, Confirm-Close, file dialogs).
    /// Non-modal dialogs like Find/Replace leave this `false` so the editor
    /// can be edited when the user clicks into it.
    pub modal_dialog_open: bool,
    /// Optional bookmark manager for rendering bookmark indicators in the gutter.
    pub bookmarks: Option<&'a BookmarkManager>,
    /// When false, the editor will not auto-grab egui focus. Used in split
    /// view so only the focused pane's editor requests focus and processes
    /// keyboard input; the unfocused pane's editor remains passive.
    pub auto_focus: bool,
    /// Maximum allowed zoom level (global setting). Used to clamp per-document
    /// zoom when the user zooms via Ctrl+scroll.
    pub max_zoom_level: f32,
    /// When true, `http://` and `https://` links are underlined, a
    /// Ctrl+Click (Cmd+Click on macOS) on one sets `activated_link`, a
    /// right-click on one sets `right_clicked_link`, and holding Ctrl (Cmd)
    /// over one shows the pointing-hand cursor.
    pub clickable_links: bool,
    /// The link the user Ctrl+Clicked (Cmd+Clicked on macOS) during the last
    /// `show`, or `None`. The widget reports the link and never opens it.
    pub activated_link: Option<String>,
    /// The link under the pointer when the user right-clicked during the last
    /// `show`, or `None`. The widget reports the link and never opens it.
    pub right_clicked_link: Option<String>,
    /// Document char ranges `(start, end)` of the links on the visible lines
    /// this frame. Empty when `clickable_links` is off.
    pub(super) link_ranges: Vec<(usize, usize)>,
    /// Test-only capture of the vertical scrollbar track computed during the
    /// last `show`. `None` means the editor decided it needs no vertical
    /// scrollbar. Split-view tests read this to assert each pane renders its
    /// scrollbar within bounds.
    #[cfg(test)]
    pub(crate) test_vscroll_track: Option<Rect>,
}

impl<'a> EditorWidget<'a> {
    pub fn new(
        doc: &'a mut Document,
        theme: &'a EditorTheme,
        highlighter: Option<&'a SyntaxHighlighter>,
    ) -> Self {
        Self {
            doc,
            theme,
            highlighter,
            word_wrap: false,
            show_special_chars: false,
            show_line_numbers: true,
            dialog_open: false,
            modal_dialog_open: false,
            bookmarks: None,
            auto_focus: true,
            max_zoom_level: 15.0,
            clickable_links: false,
            activated_link: None,
            right_clicked_link: None,
            link_ranges: Vec::new(),
            #[cfg(test)]
            test_vscroll_track: None,
        }
    }

    /// Returns the path used for syntax detection.
    ///
    /// Falls back to the document title when there is no file path,
    /// so untitled tabs with extensions (e.g. "Untitled.txt")
    /// get appropriate syntax highlighting.
    pub(crate) fn syntax_path(&self) -> Option<std::path::PathBuf> {
        if self.doc.file_path.is_some() {
            return self.doc.file_path.clone();
        }
        let p = std::path::Path::new(&self.doc.title);
        if p.extension().is_some() {
            Some(std::path::PathBuf::from(&self.doc.title))
        } else {
            None
        }
    }

    /// Shows the editor widget and returns a response.
    pub fn show(&mut self, ui: &mut Ui) -> Response {
        // Clamp the editor to the clip bounds. In split view a pane's tab strip
        // has a minimum width that can push this child UI wider than the pane,
        // so `available_size()` would overshoot; the whole rect (text area,
        // gutter, scrollbar track, click mapping) derives from this size, so an
        // overshoot pushes the vertical scrollbar past the pane edge where the
        // pane clip hides it. Intersecting with the clip keeps every derived
        // metric inside the pane. In single-pane mode the clip already equals
        // the available area, so this is a no-op there.
        let available = ui
            .available_rect_before_wrap()
            .intersect(ui.clip_rect())
            .size()
            .max(Vec2::ZERO);
        let (response, painter) = ui.allocate_painter(available, Sense::click_and_drag());
        let rect = response.rect;
        let version_before_input = self.doc.content_version;
        let viewport_before = viewport_bits(self.doc);

        // Reset the scroll-origin tag at the top of every frame. Code paths
        // that move the viewport (`handle_scroll_input`, scrollbar drag,
        // `follow_cursor`) write to it during this frame; the synchronized-
        // scrolling step in `App` consults the tag after the widget returns.
        self.doc.scroll_origin = rust_pad_core::document::ScrollOrigin::None;

        let mut wrap_map = self.build_initial_wrap_map(rect, ui);
        let layout = self.compute_layout(ui, rect, wrap_map.as_ref());

        self.paint_background(&painter, rect, &layout);
        self.handle_scroll_input(ui, &response, &layout);

        let pointer_pos = ui.input(|i| i.pointer.interact_pos());
        let (vscroll_track, hscroll_track) = Self::compute_scrollbar_tracks(rect, &layout);
        #[cfg(test)]
        {
            self.test_vscroll_track = vscroll_track;
        }
        self.detect_scrollbar_drag(&response, vscroll_track, hscroll_track);

        let pointer_on_scrollbar =
            self.is_pointer_on_scrollbar(pointer_pos, vscroll_track, hscroll_track);

        let cursor_pos_before = self.doc.cursor.position;
        self.handle_mouse_input(
            ui,
            &response,
            &layout,
            wrap_map.as_ref(),
            pointer_on_scrollbar,
        );
        self.handle_focus_and_keyboard(ui, &response, wrap_map.as_ref());
        self.follow_cursor(cursor_pos_before, &layout, wrap_map.as_ref());

        if self.word_wrap && self.doc.content_version != version_before_input {
            wrap_map = self.rebuild_wrap_map(rect, &layout);
        }
        let total_lines = self.doc.buffer.len_lines();
        let total_visual_lines = wrap_map
            .as_ref()
            .map_or(total_lines, |w| w.total_visual_lines);

        self.render_content(
            ui,
            &painter,
            &response,
            &layout,
            wrap_map.as_ref(),
            total_lines,
            total_visual_lines,
        );
        self.render_scrollbars(
            ui,
            &painter,
            &response,
            rect,
            &layout,
            total_visual_lines,
            pointer_pos,
        );
        self.clamp_scroll_values(&layout, total_visual_lines);

        // The scrollbar drag path writes `scroll_x`/`scroll_y` in
        // `render_scrollbars`, AFTER `render_content` consumed them, so the
        // frame that paints the final offset is the next one. Request it
        // eagerly whenever the viewport moved during this pass; otherwise it
        // waits for the next timer or input event. Compared post-clamp so a
        // write that clamps back to the original value nets to "no change",
        // which keeps this edge-triggered: a settled frame requests nothing.
        // External writers between frames (sync-scroll mirror, session
        // restore) must converge in one pass for that to hold: the mirror
        // only copies on `ScrollOrigin::UserInput`, which is reset at the top
        // of every pass.
        if viewport_bits(self.doc) != viewport_before {
            ui.ctx().request_repaint();
        }

        response
    }

    fn build_initial_wrap_map(&self, rect: Rect, ui: &Ui) -> Option<WrapMap> {
        if !self.word_wrap {
            return None;
        }
        let font_id = FontId::monospace(self.theme.font_size * self.doc.zoom_level);
        let gutter_width = self.compute_gutter_width(ui, &font_id);
        let char_width = self.measure_char_width(ui, &font_id);
        // Always subtract SCROLLBAR_WIDTH when word wrap is active. This is
        // the stable choice: narrower text → more visual lines → scrollbar
        // confirmed. Using the same constant in both initial and rebuild
        // eliminates chars_per_line oscillation that causes flickering.
        let exact_text_width = rect.width() - gutter_width - SCROLLBAR_WIDTH;
        let chars_per_line = (exact_text_width / char_width).floor().max(1.0) as usize;
        Some(WrapMap::build(self.doc, chars_per_line))
    }

    fn rebuild_wrap_map(&self, rect: Rect, layout: &FrameLayout) -> Option<WrapMap> {
        // Always use SCROLLBAR_WIDTH (not layout.vscroll_width) to match
        // build_initial_wrap_map and prevent oscillation between frames.
        let exact_text_width = rect.width() - layout.gutter_width - SCROLLBAR_WIDTH;
        let chars_per_line = (exact_text_width / layout.char_width).floor().max(1.0) as usize;
        Some(WrapMap::build(self.doc, chars_per_line))
    }

    fn compute_layout(&mut self, ui: &Ui, rect: Rect, wrap_map: Option<&WrapMap>) -> FrameLayout {
        let effective_font_size = self.theme.font_size * self.doc.zoom_level;
        let font_id = FontId::monospace(effective_font_size);
        let line_height = effective_font_size * self.theme.line_height_factor;
        let char_width = self.measure_char_width(ui, &font_id);
        let gutter_width = self.compute_gutter_width(ui, &font_id);
        let total_lines = self.doc.buffer.len_lines();

        let total_visual_lines = wrap_map.map_or(total_lines, |w| w.total_visual_lines);
        let max_line_chars = if self.word_wrap {
            0
        } else {
            self.compute_max_line_chars(total_lines)
        };
        let content_width = max_line_chars as f32 * char_width;
        let content_height = total_visual_lines as f32 * line_height;

        let (needs_vscroll, needs_hscroll) = Self::determine_scrollbar_need(
            rect,
            gutter_width,
            content_width,
            content_height,
            self.word_wrap,
        );

        let vscroll_width = if needs_vscroll { SCROLLBAR_WIDTH } else { 0.0 };
        let hscroll_height = if needs_hscroll { SCROLLBAR_WIDTH } else { 0.0 };

        let text_area = Rect::from_min_max(
            Pos2::new(rect.min.x + gutter_width + TEXT_LEFT_PADDING, rect.min.y),
            Pos2::new(rect.max.x - vscroll_width, rect.max.y - hscroll_height),
        );
        let gutter_rect = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.min.x + gutter_width, rect.max.y - hscroll_height),
        );
        let visible_lines = (text_area.height() / line_height).ceil() as usize;
        let max_scroll_y = total_visual_lines.saturating_sub(1) as f32;

        FrameLayout {
            font_id,
            effective_font_size,
            line_height,
            char_width,
            gutter_width,
            text_area,
            gutter_rect,
            vscroll_width,
            hscroll_height,
            needs_vscroll,
            needs_hscroll,
            content_width,
            visible_lines,
            max_scroll_y,
        }
    }

    fn determine_scrollbar_need(
        rect: Rect,
        gutter_width: f32,
        content_width: f32,
        content_height: f32,
        word_wrap: bool,
    ) -> (bool, bool) {
        let inner_width = rect.width() - gutter_width;
        let inner_height = rect.height();
        let tentative_vscroll = content_height > inner_height;
        let needs_hscroll = if word_wrap {
            false
        } else {
            let available = inner_width
                - if tentative_vscroll {
                    SCROLLBAR_WIDTH
                } else {
                    0.0
                };
            content_width > available
        };
        let needs_vscroll = if needs_hscroll {
            content_height > (inner_height - SCROLLBAR_WIDTH)
        } else {
            tentative_vscroll
        };
        (needs_vscroll, needs_hscroll)
    }

    fn paint_background(&self, painter: &egui::Painter, rect: Rect, layout: &FrameLayout) {
        painter.rect_filled(rect, 0.0, self.theme.bg_color);
        if !self.show_line_numbers {
            return;
        }
        painter.rect_filled(layout.gutter_rect, 0.0, self.theme.line_number_bg);
        painter.line_segment(
            [
                Pos2::new(layout.gutter_rect.max.x, rect.min.y),
                Pos2::new(layout.gutter_rect.max.x, rect.max.y - layout.hscroll_height),
            ],
            Stroke::new(1.0, self.theme.gutter_separator_color),
        );
    }

    fn handle_scroll_input(&mut self, ui: &Ui, response: &Response, layout: &FrameLayout) {
        if !response.hovered() {
            return;
        }
        let zoom_delta = ui.input(|i| i.zoom_delta());
        if zoom_delta != 1.0 {
            self.doc.zoom_level =
                (self.doc.zoom_level * zoom_delta).clamp(0.5, self.max_zoom_level);
        }
        let scroll_delta = ui.input(|i| i.smooth_scroll_delta);
        if scroll_delta.y != 0.0 {
            self.doc.scroll_y -= scroll_delta.y / layout.line_height;
            self.doc.scroll_y = self.doc.scroll_y.clamp(0.0, layout.max_scroll_y);
            self.doc.scroll_origin = rust_pad_core::document::ScrollOrigin::UserInput;
        }
        if !self.word_wrap && scroll_delta.x != 0.0 {
            let max_scroll_x = (layout.content_width - layout.text_area.width()).max(0.0);
            self.doc.scroll_x -= scroll_delta.x;
            self.doc.scroll_x = self.doc.scroll_x.clamp(0.0, max_scroll_x);
            self.doc.scroll_origin = rust_pad_core::document::ScrollOrigin::UserInput;
        }
    }

    fn compute_scrollbar_tracks(rect: Rect, layout: &FrameLayout) -> (Option<Rect>, Option<Rect>) {
        let vscroll_track = if layout.needs_vscroll {
            Some(Rect::from_min_max(
                Pos2::new(rect.max.x - SCROLLBAR_WIDTH, rect.min.y),
                Pos2::new(rect.max.x, rect.max.y - layout.hscroll_height),
            ))
        } else {
            None
        };
        let hscroll_track = if layout.needs_hscroll {
            Some(Rect::from_min_max(
                Pos2::new(rect.min.x, rect.max.y - SCROLLBAR_WIDTH),
                Pos2::new(rect.max.x - layout.vscroll_width, rect.max.y),
            ))
        } else {
            None
        };
        (vscroll_track, hscroll_track)
    }

    fn detect_scrollbar_drag(
        &mut self,
        response: &Response,
        vscroll_track: Option<Rect>,
        hscroll_track: Option<Rect>,
    ) {
        if response.drag_started() {
            if let Some(pos) = response.interact_pointer_pos() {
                if vscroll_track.is_some_and(|r| r.contains(pos)) {
                    self.doc.scrollbar_drag = ScrollbarDrag::Vertical;
                } else if hscroll_track.is_some_and(|r| r.contains(pos)) {
                    self.doc.scrollbar_drag = ScrollbarDrag::Horizontal;
                } else {
                    self.doc.scrollbar_drag = ScrollbarDrag::None;
                }
            }
        }
        if response.drag_stopped() {
            self.doc.scrollbar_drag = ScrollbarDrag::None;
        }
    }

    fn is_pointer_on_scrollbar(
        &self,
        pointer_pos: Option<Pos2>,
        vscroll_track: Option<Rect>,
        hscroll_track: Option<Rect>,
    ) -> bool {
        self.doc.scrollbar_drag != ScrollbarDrag::None
            || pointer_pos.is_some_and(|p| {
                vscroll_track.is_some_and(|r| r.contains(p))
                    || hscroll_track.is_some_and(|r| r.contains(p))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_mouse_input(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
        pointer_on_scrollbar: bool,
    ) {
        if !pointer_on_scrollbar {
            self.set_link_hover_cursor(
                ui,
                response,
                layout.text_area,
                layout.line_height,
                layout.char_width,
                wrap_map,
            );
        }
        let clicked_or_drag_started =
            !pointer_on_scrollbar && (response.clicked() || response.drag_started());
        if self.take_add_cursor_click(
            ui,
            response,
            layout.text_area,
            layout.line_height,
            layout.char_width,
            wrap_map,
        ) {
            if clicked_or_drag_started {
                response.request_focus();
            }
            return;
        }
        if !pointer_on_scrollbar
            && self.take_link_click(
                ui,
                response,
                layout.text_area,
                layout.line_height,
                layout.char_width,
                wrap_map,
            )
        {
            return;
        }
        if clicked_or_drag_started {
            self.handle_mouse_click(ui, response, layout, wrap_map);
            response.request_focus();
        }
        if !pointer_on_scrollbar && response.dragged() {
            self.handle_mouse_drag(ui, response, layout, wrap_map);
        }
        if response.double_clicked() {
            self.doc.cursor.select_word(&self.doc.buffer);
        }
        // Right-click: position cursor if clicking outside existing selection
        if response.secondary_clicked() && !pointer_on_scrollbar {
            self.record_right_clicked_link(
                response,
                layout.text_area,
                layout.line_height,
                layout.char_width,
                wrap_map,
            );
            if let Some(pos) = response.interact_pointer_pos() {
                if layout.text_area.contains(pos) {
                    let click_pos = self.screen_to_position(
                        pos,
                        layout.text_area,
                        layout.line_height,
                        layout.char_width,
                        wrap_map,
                    );
                    if !self.is_position_in_selection(click_pos) {
                        self.doc.clear_secondary_cursors();
                        self.doc.cursor.clear_selection();
                        self.doc.cursor.move_to(click_pos, &self.doc.buffer);
                    }
                }
            }
        }
    }

    fn handle_mouse_click(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) {
        self.doc.cursor_activity_time = ui.input(|i| i.time);
        let Some(pos) = response.interact_pointer_pos() else {
            return;
        };
        if !layout.text_area.contains(pos) && !layout.gutter_rect.contains(pos) {
            return;
        }
        self.doc.clear_secondary_cursors();
        if pos.x < layout.text_area.min.x {
            return;
        }
        let click_pos = self.screen_to_position(
            pos,
            layout.text_area,
            layout.line_height,
            layout.char_width,
            wrap_map,
        );
        let shift = ui.input(|i| i.modifiers.shift);
        self.apply_click_selection(click_pos, shift, response.clicked());
    }

    /// Applies a mouse press/click at `click_pos` to the primary cursor.
    ///
    /// * `shift`: extend the selection: anchor at the existing selection start
    ///   (or the current caret if none, via the idempotent
    ///   [`Cursor::start_selection`]), then move the caret (head) to
    ///   `click_pos`. Never clears, so repeated shift+clicks extend from the
    ///   original anchor.
    /// * `is_click`: a true click (press+release, no drag). When `shift` is
    ///   false, a true click clears any selection; a drag-start
    ///   (`is_click == false`) does not, matching the drag handler's own
    ///   selection bookkeeping.
    fn apply_click_selection(&mut self, click_pos: Position, shift: bool, is_click: bool) {
        if shift {
            self.doc.cursor.start_selection();
        } else if is_click {
            self.doc.cursor.clear_selection();
        }
        self.doc.cursor.move_to(click_pos, &self.doc.buffer);
    }

    fn handle_mouse_drag(
        &mut self,
        ui: &Ui,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) {
        self.doc.cursor_activity_time = ui.input(|i| i.time);
        let Some(pos) = response.interact_pointer_pos() else {
            return;
        };
        if pos.x < layout.text_area.min.x || pos.x > layout.text_area.max.x {
            return;
        }
        self.doc.cursor.start_selection();
        let drag_pos = self.screen_to_position(
            pos,
            layout.text_area,
            layout.line_height,
            layout.char_width,
            wrap_map,
        );
        self.doc.cursor.move_to(drag_pos, &self.doc.buffer);
    }

    fn handle_focus_and_keyboard(
        &mut self,
        ui: &mut Ui,
        response: &Response,
        wrap_map: Option<&WrapMap>,
    ) {
        // When this editor is not the auto-focus owner, the workspace tree (or
        // another split pane) holds the keyboard. Release any egui focus this
        // editor still carries so its caret can't linger and quietly swallow
        // keys the tree should receive. A click this frame is the user
        // reclaiming the editor, so keep the focus the mouse handler just
        // requested and fall through to process keys the same frame.
        if !self.auto_focus && !response.clicked() {
            if response.has_focus() {
                response.surrender_focus();
            }
            return;
        }
        // Don't auto-grab focus when any dialog is open; focus transfers
        // to the editor via mouse click (handle_mouse_input calls
        // response.request_focus()). In split view, only the focused
        // pane's editor has `auto_focus = true`; the unfocused pane
        // must not steal focus, otherwise both editors process the same
        // keyboard events and text appears in both panels.
        if self.auto_focus && !self.dialog_open && !response.has_focus() && !response.lost_focus() {
            response.request_focus();
        }
        // Process keyboard input when the editor has focus, unless a
        // modal dialog is blocking. Non-modal dialogs (Find/Replace)
        // allow editing when the editor has focus.
        if !self.modal_dialog_open && response.has_focus() {
            ui.memory_mut(|mem| {
                mem.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                );
            });
            self.handle_keyboard_input(ui, wrap_map);
        }
    }

    fn follow_cursor(
        &mut self,
        cursor_pos_before: Position,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
    ) {
        let cursor_moved =
            self.doc.cursor.position != cursor_pos_before || self.doc.scroll_to_cursor;
        self.doc.scroll_to_cursor = false;
        if cursor_moved {
            self.ensure_cursor_visible(
                layout.visible_lines,
                layout.text_area.width(),
                layout.char_width,
                wrap_map,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_content(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        response: &Response,
        layout: &FrameLayout,
        wrap_map: Option<&WrapMap>,
        total_lines: usize,
        total_visual_lines: usize,
    ) {
        let all_selection_ranges = self.collect_selection_ranges();
        let cursor_lines = self.collect_cursor_lines();
        let occurrence_ranges = self
            .doc
            .selected_text()
            .filter(|s| s.len() >= 2 && !s.contains('\n'))
            .map(|needle| self.find_occurrence_ranges(&needle, &all_selection_ranges))
            .unwrap_or_default();

        let bracket_positions = {
            use rust_pad_core::bracket::find_matching_bracket;
            use rust_pad_core::cursor::pos_to_char;
            let cursor_char = pos_to_char(&self.doc.buffer, self.doc.cursor.position).unwrap_or(0);
            find_matching_bracket(&self.doc.buffer, cursor_char)
                .map(|pair| [(pair.open, pair.open + 1), (pair.close, pair.close + 1)])
                .unwrap_or_default()
        };

        {
            // Hash the active colour theme + the resolved syntax-language name
            // so the galley cache invalidates whenever either changes. Hashing
            // the language *name* (not the file path) avoids spuriously clearing
            // the cache on renames that don't change the detected grammar
            // (e.g. `notes.md` → `daily.md`).
            let syntax_path = self.syntax_path();
            let (syntax_theme_hash, syntax_name_hash) = match self.highlighter {
                Some(h) => (
                    SyntaxThemeHash(hash_str(h.current_theme())),
                    SyntaxNameHash(hash_str(&h.detect_syntax(syntax_path.as_deref()).name)),
                ),
                None => (SyntaxThemeHash(0), SyntaxNameHash(0)),
            };
            let cache = get_render_cache(&mut self.doc.render_cache);
            cache.validate(
                self.doc.content_version,
                layout.effective_font_size,
                layout.line_height,
                syntax_theme_hash,
                syntax_name_hash,
            );
        }

        self.collect_link_ranges(
            wrap_map,
            layout.visible_lines,
            total_lines,
            total_visual_lines,
        );

        // Track the visible logical line range for cache pruning.
        // Saturating math: `scroll_y` is only clamped AFTER rendering, so an
        // extreme value written between frames (or `f32::MAX as usize`,
        // which saturates to `usize::MAX`) must not overflow the range
        // arithmetic here; it renders empty this frame and clamps next.
        let (first_logical, last_logical) = if let Some(wm) = wrap_map {
            let first_visual = self.doc.scroll_y as usize;
            let last_visual = first_visual
                .saturating_add(layout.visible_lines)
                .saturating_add(1)
                .min(total_visual_lines);
            self.render_lines_wrapped(
                ui,
                painter,
                &layout.font_id,
                layout.line_height,
                layout.char_width,
                &layout.text_area,
                &layout.gutter_rect,
                first_visual,
                last_visual,
                &all_selection_ranges,
                &occurrence_ranges,
                &bracket_positions,
                &cursor_lines,
                wm,
            );
            self.render_cursors(
                ui,
                painter,
                response,
                &layout.text_area,
                layout.line_height,
                layout.char_width,
                first_visual,
                last_visual,
                Some(wm),
            );
            // Use visual line indices for pruning; matches the cache keys
            // used in render_lines_wrapped (visual_line as key).
            (first_visual, last_visual.saturating_sub(1))
        } else {
            let first_visible_line = self.doc.scroll_y as usize;
            let last_visible_line = first_visible_line
                .saturating_add(layout.visible_lines)
                .saturating_add(1)
                .min(total_lines);
            self.render_lines(
                ui,
                painter,
                &layout.font_id,
                layout.line_height,
                layout.char_width,
                &layout.text_area,
                &layout.gutter_rect,
                first_visible_line,
                last_visible_line,
                &all_selection_ranges,
                &occurrence_ranges,
                &bracket_positions,
                &cursor_lines,
            );
            self.render_cursors(
                ui,
                painter,
                response,
                &layout.text_area,
                layout.line_height,
                layout.char_width,
                first_visible_line,
                last_visible_line,
                None,
            );
            (first_visible_line, last_visible_line.saturating_sub(1))
        };

        // Prune cached galleys outside the visible range (+ margin) to bound
        // memory now that the cache persists across content-version changes.
        {
            let cache = get_render_cache(&mut self.doc.render_cache);
            cache.prune(first_logical, last_logical, 50);
        }

        if response.has_focus() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_scrollbars(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        response: &Response,
        rect: Rect,
        layout: &FrameLayout,
        total_visual_lines: usize,
        pointer_pos: Option<Pos2>,
    ) {
        if layout.needs_vscroll {
            self.render_vertical_scrollbar(
                ui,
                painter,
                response,
                rect,
                &layout.text_area,
                total_visual_lines,
                layout.visible_lines,
                layout.line_height,
                layout.hscroll_height,
                pointer_pos,
            );
        }
        if layout.needs_hscroll {
            self.render_horizontal_scrollbar(
                ui,
                painter,
                response,
                rect,
                &layout.text_area,
                layout.content_width,
                layout.vscroll_width,
                pointer_pos,
            );
        }
        if layout.needs_vscroll && layout.needs_hscroll {
            let corner = Rect::from_min_max(
                Pos2::new(
                    rect.max.x - layout.vscroll_width,
                    rect.max.y - layout.hscroll_height,
                ),
                rect.max,
            );
            painter.rect_filled(corner, 0.0, self.theme.scrollbar_track_color);
        }
    }

    fn clamp_scroll_values(&mut self, layout: &FrameLayout, total_visual_lines: usize) {
        let max_scroll_y = total_visual_lines.saturating_sub(1) as f32;
        self.doc.scroll_y = self.doc.scroll_y.clamp(0.0, max_scroll_y);
        if self.word_wrap {
            self.doc.scroll_x = 0.0;
        } else {
            let max_scroll_x = (layout.content_width - layout.text_area.width()).max(0.0);
            self.doc.scroll_x = self.doc.scroll_x.clamp(0.0, max_scroll_x);
        }
    }

    /// Computes the maximum line length in characters across all lines.
    ///
    /// Results are cached on the document and reused when `content_version` is unchanged.
    fn compute_max_line_chars(&mut self, total_lines: usize) -> usize {
        let version = self.doc.content_version;
        if let Some((v, cached)) = self.doc.cached_max_line_chars {
            if v == version {
                return cached;
            }
        }
        let mut max_chars = 0usize;
        for line_idx in 0..total_lines {
            let len = self.doc.buffer.line_len_chars(line_idx).unwrap_or(0);
            if len > max_chars {
                max_chars = len;
            }
        }
        // Add a small margin so the cursor at end-of-line has room
        let result = max_chars + 4;
        self.doc.cached_max_line_chars = Some((version, result));
        result
    }

    /// Collects selection ranges from all cursors.
    fn collect_selection_ranges(&self) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        if let Ok(Some(range)) = self.doc.cursor.selection_char_range(&self.doc.buffer) {
            if range.0 != range.1 {
                ranges.push(range);
            }
        }
        for sc in &self.doc.secondary_cursors {
            if let Ok(Some(range)) = sc.selection_char_range(&self.doc.buffer) {
                if range.0 != range.1 {
                    ranges.push(range);
                }
            }
        }
        ranges
    }

    /// Returns true if the given document position falls within any active selection.
    pub(super) fn is_position_in_selection(&self, pos: Position) -> bool {
        use rust_pad_core::cursor::pos_to_char;
        let Ok(char_idx) = pos_to_char(&self.doc.buffer, pos) else {
            return false;
        };
        for range in &self.collect_selection_ranges() {
            if char_idx >= range.0 && char_idx < range.1 {
                return true;
            }
        }
        false
    }

    /// Collects all lines that have a cursor on them.
    fn collect_cursor_lines(&self) -> Vec<usize> {
        let mut lines = vec![self.doc.cursor.position.line];
        for sc in &self.doc.secondary_cursors {
            if !lines.contains(&sc.position.line) {
                lines.push(sc.position.line);
            }
        }
        lines
    }

    /// Finds all occurrences of `needle` in the buffer, returning char index ranges.
    ///
    /// Results are cached on the document, keyed by `(content_version, needle)`.
    /// Excludes ranges that overlap with any of the given selection ranges.
    fn find_occurrence_ranges(
        &mut self,
        needle: &str,
        selection_ranges: &[(usize, usize)],
    ) -> Vec<(usize, usize)> {
        let version = self.doc.content_version;

        // Check the cache; the cached ranges include ALL occurrences (before selection filtering)
        let all_ranges = if let Some((v, ref cached_needle, ref ranges)) =
            self.doc.cached_occurrences
        {
            if v == version && cached_needle == needle {
                ranges.clone()
            } else {
                let ranges = self.compute_occurrence_ranges(needle);
                self.doc.cached_occurrences = Some((version, needle.to_string(), ranges.clone()));
                ranges
            }
        } else {
            let ranges = self.compute_occurrence_ranges(needle);
            self.doc.cached_occurrences = Some((version, needle.to_string(), ranges.clone()));
            ranges
        };

        // Filter out ranges that overlap any active selection
        all_ranges
            .into_iter()
            .filter(|&(char_start, char_end)| {
                !selection_ranges
                    .iter()
                    .any(|&(s, e)| char_start < e && char_end > s)
            })
            .collect()
    }

    /// Computes all occurrence char ranges of `needle` in the buffer.
    fn compute_occurrence_ranges(&self, needle: &str) -> Vec<(usize, usize)> {
        let text = self.doc.buffer.to_string();
        let needle_byte_len = needle.len();
        let needle_char_len = needle.chars().count();
        let mut ranges = Vec::new();
        let mut start = 0;
        while let Some(pos) = text[start..].find(needle) {
            let byte_start = start + pos;
            // O(log n) via ropey instead of O(n) text[..byte_start].chars().count()
            let char_start = self.doc.buffer.byte_to_char(byte_start).unwrap_or(0);
            let char_end = char_start + needle_char_len;
            ranges.push((char_start, char_end));
            start = byte_start + needle_byte_len;
        }
        ranges
    }

    /// Renders a single line segment: occurrence/selection highlights, text, and special chars.
    ///
    /// Shared between the wrapped and non-wrapped rendering paths.
    #[allow(clippy::too_many_arguments)]
    fn render_line_segment(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        all_selection_ranges: &[(usize, usize)],
        occurrence_ranges: &[(usize, usize)],
        bracket_positions: &[(usize, usize)],
    ) {
        let badge_char_width = char_width * 0.7;
        let has_badges = self.show_special_chars && Self::line_has_badges(info.content);
        let x_positions = if has_badges {
            Some(Self::compute_x_positions(
                info.content,
                char_width,
                badge_char_width,
            ))
        } else {
            None
        };

        self.render_occurrence_highlights(
            painter,
            line_height,
            char_width,
            text_area,
            info,
            occurrence_ranges,
            x_positions.as_deref(),
        );

        self.render_bracket_highlights(
            painter,
            line_height,
            char_width,
            text_area,
            info,
            bracket_positions,
            x_positions.as_deref(),
        );

        self.render_selection_highlights(
            painter,
            line_height,
            char_width,
            badge_char_width,
            text_area,
            info,
            all_selection_ranges,
            x_positions.as_deref(),
        );

        let render_content = info.content.replace('\t', " ");

        if has_badges {
            self.render_text_with_badges(
                painter,
                font_id,
                line_height,
                char_width,
                text_area,
                info,
                x_positions.as_deref().unwrap_or_default(),
                &render_content,
            );
        } else {
            let text_x = text_area.min.x - info.scroll_x;
            let text_pos = Pos2::new(
                text_x,
                info.line_y + Self::text_top_offset(painter, font_id, line_height),
            );
            self.render_highlighted_text(
                ui,
                painter,
                font_id,
                text_pos,
                &render_content,
                info.cache_line_idx,
                info.full_line_for_highlight,
                info.segment_byte_start,
            );
        }

        if !self.link_ranges.is_empty() {
            let row_height = painter.fonts_mut(|f| f.row_height(font_id));
            let underline_y =
                (info.line_y + Self::text_top_offset(painter, font_id, line_height) + row_height)
                    .min(info.line_y + line_height);
            self.render_link_underlines(
                painter,
                text_area,
                info,
                char_width,
                x_positions.as_deref(),
                underline_y,
            );
        }

        if self.show_special_chars {
            let eol = if info.line_has_newline {
                Some(self.doc.line_ending)
            } else {
                None
            };
            self.render_special_chars_overlay(
                painter,
                font_id,
                info.line_y,
                line_height,
                char_width,
                text_area,
                info.content,
                info.scroll_x,
                eol,
                x_positions.as_deref(),
            );
        }
    }

    /// Draws occurrence-highlight rectangles for search matches within a segment.
    #[allow(clippy::too_many_arguments)]
    fn render_occurrence_highlights(
        &self,
        painter: &egui::Painter,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        occurrence_ranges: &[(usize, usize)],
        x_positions: Option<&[f32]>,
    ) {
        let seg_len = info.segment_char_end - info.segment_char_start;
        for &(occ_start, occ_end) in occurrence_ranges {
            if occ_start < info.segment_char_end && occ_end > info.segment_char_start {
                let col_start = occ_start.saturating_sub(info.segment_char_start);
                let col_end = occ_end.saturating_sub(info.segment_char_start).min(seg_len);
                let x_start = text_area.min.x + Self::col_to_x(x_positions, col_start, char_width)
                    - info.scroll_x;
                let x_end = text_area.min.x + Self::col_to_x(x_positions, col_end, char_width)
                    - info.scroll_x;
                let occ_rect = Rect::from_min_max(
                    Pos2::new(x_start.max(text_area.min.x), info.line_y),
                    Pos2::new(x_end.min(text_area.max.x), info.line_y + line_height),
                );
                painter.rect_filled(occ_rect, 0.0, self.theme.occurrence_highlight_color);
            }
        }
    }

    /// Draws bracket-highlight rectangles for matched bracket positions within a segment.
    #[allow(clippy::too_many_arguments)]
    fn render_bracket_highlights(
        &self,
        painter: &egui::Painter,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        bracket_positions: &[(usize, usize)],
        x_positions: Option<&[f32]>,
    ) {
        let seg_len = info.segment_char_end - info.segment_char_start;
        for &(br_start, br_end) in bracket_positions {
            if br_start < info.segment_char_end && br_end > info.segment_char_start {
                let col_start = br_start.saturating_sub(info.segment_char_start);
                let col_end = br_end.saturating_sub(info.segment_char_start).min(seg_len);
                let x_start = text_area.min.x + Self::col_to_x(x_positions, col_start, char_width)
                    - info.scroll_x;
                let x_end = text_area.min.x + Self::col_to_x(x_positions, col_end, char_width)
                    - info.scroll_x;
                let br_rect = Rect::from_min_max(
                    Pos2::new(x_start.max(text_area.min.x), info.line_y),
                    Pos2::new(x_end.min(text_area.max.x), info.line_y + line_height),
                );
                painter.rect_filled(br_rect, 0.0, self.theme.matching_bracket_color);
            }
        }
    }

    /// Draws selection-highlight rectangles for all cursors within a segment.
    #[allow(clippy::too_many_arguments)]
    fn render_selection_highlights(
        &self,
        painter: &egui::Painter,
        line_height: f32,
        char_width: f32,
        badge_char_width: f32,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        all_selection_ranges: &[(usize, usize)],
        x_positions: Option<&[f32]>,
    ) {
        let seg_len = info.segment_char_end - info.segment_char_start;
        for &(sel_start, sel_end) in all_selection_ranges {
            if sel_start < info.segment_char_end + 1 && sel_end > info.segment_char_start {
                let sel_col_start = sel_start.saturating_sub(info.segment_char_start);
                let sel_col_end = if sel_end < info.segment_char_end {
                    sel_end - info.segment_char_start
                } else {
                    seg_len + 1
                };

                let sel_x_start = text_area.min.x
                    + Self::col_to_x(x_positions, sel_col_start, char_width)
                    - info.scroll_x;
                let mut sel_x_end = text_area.min.x
                    + Self::col_to_x(x_positions, sel_col_end, char_width)
                    - info.scroll_x;

                if self.show_special_chars
                    && sel_end > info.segment_char_end
                    && info.line_has_newline
                {
                    let text_end_x = text_area.min.x
                        + Self::col_to_x(x_positions, seg_len, char_width)
                        - info.scroll_x;
                    let eol_w =
                        self.eol_marker_width(self.doc.line_ending, char_width, badge_char_width);
                    sel_x_end = sel_x_end.max(text_end_x + eol_w);
                }

                let sel_rect = Rect::from_min_max(
                    Pos2::new(sel_x_start.max(text_area.min.x), info.line_y),
                    Pos2::new(sel_x_end.min(text_area.max.x), info.line_y + line_height),
                );
                painter.rect_filled(sel_rect, 0.0, self.theme.selection_color);
            }
        }
    }

    /// Renders text character-by-character when badge-aware x-positions are needed.
    #[allow(clippy::too_many_arguments)]
    fn render_text_with_badges(
        &self,
        painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        info: &LineSegmentInfo<'_>,
        x_positions: &[f32],
        render_content: &str,
    ) {
        let char_colors = self.extract_char_colors(render_content, font_id);
        let text_y = info.line_y + Self::text_top_offset(painter, font_id, line_height);
        for (i, ch) in info.content.chars().enumerate() {
            let x = text_area.min.x + x_positions[i] - info.scroll_x;
            if x + char_width < text_area.min.x || x > text_area.max.x {
                continue;
            }
            if matches!(ch, '\t' | '\u{00A0}' | '\u{200B}' | '\u{200C}' | '\u{200D}') {
                continue;
            }
            let color = char_colors.get(i).copied().unwrap_or(self.theme.text_color);
            let ch_str = String::from(ch);
            painter.text(
                Pos2::new(x, text_y),
                egui::Align2::LEFT_TOP,
                &ch_str,
                font_id.clone(),
                color,
            );
        }
    }

    /// Renders text with syntax highlighting and optional galley caching.
    ///
    /// When `full_line_for_highlight` is provided (wrapped mode), the full
    /// logical line is highlighted for correct syntax context, then the
    /// LayoutJob is clipped to the segment's byte range.
    #[allow(clippy::too_many_arguments)]
    fn render_highlighted_text(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        font_id: &FontId,
        text_pos: Pos2,
        render_content: &str,
        cache_line_idx: Option<usize>,
        full_line_for_highlight: Option<&str>,
        segment_byte_start: usize,
    ) {
        let text_color = self.theme.text_color;

        let Some(highlighter) = &self.highlighter else {
            painter.text(
                text_pos,
                egui::Align2::LEFT_TOP,
                render_content,
                font_id.clone(),
                text_color,
            );
            return;
        };

        // Try galley cache.
        let content_hash = hash_str(render_content);
        if let Some(line_idx) = cache_line_idx {
            let cached = {
                let cache = get_render_cache(&mut self.doc.render_cache);
                cache.get(line_idx, content_hash)
            };
            if let Some(galley) = cached {
                painter.galley(text_pos, galley, Color32::WHITE);
                return;
            }
        }

        // Highlight the line.
        let syntax = highlighter.detect_syntax(self.syntax_path().as_deref());
        let Some(mut hl) = highlighter.create_highlighter(syntax) else {
            painter.text(
                text_pos,
                egui::Align2::LEFT_TOP,
                render_content,
                font_id.clone(),
                text_color,
            );
            return;
        };

        let galley = if let Some(full_line) = full_line_for_highlight {
            // Wrapped mode: highlight the full logical line for correct syntax
            // context, then clip the resulting spans to this segment's range.
            let full_with_nl = format!("{full_line}\n");
            let spans = highlighter.highlight_line_spans(&full_with_nl, syntax, &mut hl);
            let segment_byte_end = segment_byte_start + render_content.len();
            let job = Self::build_clipped_layout_job(
                &spans,
                segment_byte_start,
                segment_byte_end,
                font_id,
            );
            ui.fonts_mut(|f| f.layout_job(job))
        } else {
            // Non-wrapped: highlight just this line directly.
            let line_with_nl = format!("{render_content}\n");
            let job = highlighter.highlight_line(&line_with_nl, syntax, &mut hl, font_id);
            ui.fonts_mut(|f| f.layout_job(job))
        };

        if let Some(line_idx) = cache_line_idx {
            let cache = get_render_cache(&mut self.doc.render_cache);
            cache.insert(line_idx, content_hash, galley.clone());
        }

        painter.galley(text_pos, galley, Color32::WHITE);
    }

    /// Builds a `LayoutJob` from highlighted spans clipped to a byte sub-range.
    ///
    /// Walks the spans (which cover the full line), accumulates byte offsets,
    /// and includes only the portions that overlap `[byte_start, byte_end)`.
    fn build_clipped_layout_job(
        spans: &[(Color32, String)],
        byte_start: usize,
        byte_end: usize,
        font_id: &FontId,
    ) -> LayoutJob {
        let mut job = LayoutJob::default();
        let mut offset: usize = 0;

        for (color, text) in spans {
            let span_start = offset;
            let span_end = offset + text.len();
            offset = span_end;

            // Skip spans entirely before or after the segment range.
            if span_end <= byte_start || span_start >= byte_end {
                continue;
            }

            // Clip span to the segment range.
            let clip_start = span_start.max(byte_start) - span_start;
            let clip_end = span_end.min(byte_end) - span_start;
            let clipped = &text[clip_start..clip_end];

            job.append(
                clipped,
                0.0,
                TextFormat {
                    font_id: font_id.clone(),
                    color: *color,
                    ..Default::default()
                },
            );
        }

        job
    }

    /// Renders the gutter for a line: current-line highlight, change tracking, line number.
    #[allow(clippy::too_many_arguments)]
    fn render_gutter_for_line(
        &self,
        painter: &egui::Painter,
        gutter_painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
        text_area: &Rect,
        gutter_rect: &Rect,
        logical_line: usize,
        line_y: f32,
        cursor_lines: &[usize],
        show_line_number: bool,
        show_change_tracking: bool,
    ) {
        // Current line highlight
        if cursor_lines.contains(&logical_line) {
            let highlight_rect = Rect::from_min_size(
                Pos2::new(text_area.min.x, line_y),
                Vec2::new(text_area.width(), line_height),
            );
            painter.rect_filled(highlight_rect, 0.0, self.theme.current_line_highlight);
        }

        // Change tracking indicator
        if self.show_line_numbers
            && show_change_tracking
            && self.theme.show_change_tracking
            && logical_line < self.doc.line_changes.len()
        {
            use rust_pad_core::document::LineChangeState;
            let indicator_color = match self.doc.line_changes[logical_line] {
                LineChangeState::Modified => Some(self.theme.modified_line_color),
                LineChangeState::Saved => Some(self.theme.saved_line_color),
                LineChangeState::Unchanged => None,
            };
            if let Some(color) = indicator_color {
                let indicator_rect = Rect::from_min_size(
                    Pos2::new(gutter_rect.max.x - 3.0, line_y),
                    Vec2::new(3.0, line_height),
                );
                gutter_painter.rect_filled(indicator_rect, 0.0, color);
            }
        }

        // Bookmark indicator
        if self.show_line_numbers
            && show_line_number
            && self
                .bookmarks
                .is_some_and(|bm| bm.is_bookmarked(logical_line))
        {
            let radius = line_height * 0.2;
            let center = Pos2::new(gutter_rect.min.x + radius + 4.0, line_y + line_height * 0.5);
            gutter_painter.circle_filled(center, radius, self.theme.bookmark_marker_color);
        }

        // Line number
        if self.show_line_numbers && show_line_number {
            let line_num_text = format!("{}", logical_line + 1);
            let line_num_color = if cursor_lines.contains(&logical_line) {
                self.theme.active_line_number_color
            } else {
                self.theme.line_number_color
            };
            let gutter_font = FontId::monospace(font_id.size * self.theme.gutter_font_factor);
            let text_y = line_y + Self::text_top_offset(gutter_painter, &gutter_font, line_height);
            gutter_painter.text(
                Pos2::new(gutter_rect.max.x - self.theme.gutter_number_padding, text_y),
                egui::Align2::RIGHT_TOP,
                &line_num_text,
                gutter_font,
                line_num_color,
            );
        }
    }

    /// Renders visible lines: backgrounds, line numbers, selections, and text.
    #[allow(clippy::too_many_arguments)]
    fn render_lines(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        gutter_rect: &Rect,
        first_visible: usize,
        last_visible: usize,
        all_selection_ranges: &[(usize, usize)],
        occurrence_ranges: &[(usize, usize)],
        bracket_positions: &[(usize, usize)],
        cursor_lines: &[usize],
    ) {
        // Clip text and selection rendering to the text area so horizontally
        // scrolled content never bleeds over the gutter / line numbers.
        let text_painter = painter.with_clip_rect(*text_area);
        let scroll_x = self.doc.scroll_x;

        for line_idx in first_visible..last_visible {
            let y_offset = (line_idx as f32 - self.doc.scroll_y) * line_height;
            let line_y = text_area.min.y + y_offset;

            if line_y + line_height < text_area.min.y || line_y > text_area.max.y {
                continue;
            }

            self.render_gutter_for_line(
                &text_painter,
                painter,
                font_id,
                line_height,
                text_area,
                gutter_rect,
                line_idx,
                line_y,
                cursor_lines,
                true,
                true,
            );

            let line_content = self
                .doc
                .buffer
                .line(line_idx)
                .map(line_content_string)
                .unwrap_or_default();

            let line_start_char = self.doc.buffer.line_to_char(line_idx).unwrap_or(0);
            let line_char_len = self.doc.buffer.line_len_chars(line_idx).unwrap_or(0);
            let line_has_newline = self
                .doc
                .buffer
                .line(line_idx)
                .map(rope_slice_ends_with_newline)
                .unwrap_or(false);

            let info = LineSegmentInfo {
                line_y,
                content: &line_content,
                segment_char_start: line_start_char,
                segment_char_end: line_start_char + line_char_len,
                line_has_newline,
                scroll_x,
                cache_line_idx: Some(line_idx),
                full_line_for_highlight: None,
                segment_byte_start: 0,
            };

            self.render_line_segment(
                ui,
                &text_painter,
                font_id,
                line_height,
                char_width,
                text_area,
                &info,
                all_selection_ranges,
                occurrence_ranges,
                bracket_positions,
            );
        }
    }

    /// Returns the visual line and x position for a cursor at the given logical position.
    fn cursor_screen_coords(
        &self,
        cursor_line: usize,
        cursor_col: usize,
        text_area: &Rect,
        char_width: f32,
        wrap_map: Option<&WrapMap>,
    ) -> (usize, f32) {
        let line_content = self
            .doc
            .buffer
            .line(cursor_line)
            .map(line_content_string)
            .unwrap_or_default();

        if let Some(wm) = wrap_map {
            let (vl, vc) = wm.caret_visual_position(cursor_line, cursor_col);
            let lchars: Vec<char> = line_content.chars().collect();
            let ws = (vl - wm.logical_to_visual(cursor_line)) * wm.chars_per_visual_line;
            let we = (ws + wm.chars_per_visual_line).min(lchars.len());
            let seg: String = lchars[ws..we].iter().collect();
            let x = text_area.min.x + self.col_to_x_badge_aware(&seg, vc, char_width);
            (vl, x)
        } else {
            let x = text_area.min.x
                + self.col_to_x_badge_aware(&line_content, cursor_col, char_width)
                - self.doc.scroll_x;
            (cursor_line, x)
        }
    }

    /// Returns true if the cursor blink state is "on" (visible).
    fn is_cursor_blink_visible(ui: &Ui, activity_time: f64) -> bool {
        let time = ui.input(|i| i.time);
        let since_activity = time - activity_time;
        since_activity < 0.5 || ((time * 2.0) as u64).is_multiple_of(2)
    }

    /// Renders all cursors (primary + secondary) with blink and activity reset.
    #[allow(clippy::too_many_arguments)]
    fn render_cursors(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        response: &Response,
        text_area: &Rect,
        line_height: f32,
        char_width: f32,
        first_visible: usize,
        last_visible: usize,
        wrap_map: Option<&WrapMap>,
    ) {
        if !response.has_focus()
            || !Self::is_cursor_blink_visible(ui, self.doc.cursor_activity_time)
        {
            return;
        }

        let text_painter = painter.with_clip_rect(*text_area);
        let secondary_cursor_color = self.theme.secondary_cursor_color;

        let all_cursors: Vec<(usize, usize, bool)> = std::iter::once((
            self.doc.cursor.position.line,
            self.doc.cursor.position.col,
            true,
        ))
        .chain(
            self.doc
                .secondary_cursors
                .iter()
                .map(|sc| (sc.position.line, sc.position.col, false)),
        )
        .collect();

        for (cursor_line, cursor_col, is_primary) in all_cursors {
            let (visual_line, cursor_x) =
                self.cursor_screen_coords(cursor_line, cursor_col, text_area, char_width, wrap_map);

            let in_view = visual_line >= first_visible
                && visual_line < last_visible
                && cursor_x >= text_area.min.x
                && cursor_x <= text_area.max.x;
            if !in_view {
                continue;
            }

            let y_offset = (visual_line as f32 - self.doc.scroll_y) * line_height;
            let cursor_y = text_area.min.y + y_offset;
            let color = if is_primary {
                self.theme.cursor_color
            } else {
                secondary_cursor_color
            };
            text_painter.line_segment(
                [
                    Pos2::new(cursor_x, cursor_y),
                    Pos2::new(cursor_x, cursor_y + line_height),
                ],
                Stroke::new(2.0, color),
            );
        }
    }

    /// Renders visible lines in word-wrap mode.
    #[allow(clippy::too_many_arguments)]
    fn render_lines_wrapped(
        &mut self,
        ui: &mut Ui,
        painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
        char_width: f32,
        text_area: &Rect,
        gutter_rect: &Rect,
        first_visual: usize,
        last_visual: usize,
        all_selection_ranges: &[(usize, usize)],
        occurrence_ranges: &[(usize, usize)],
        bracket_positions: &[(usize, usize)],
        cursor_lines: &[usize],
        wm: &WrapMap,
    ) {
        for visual_line in first_visual..last_visual {
            let y_offset = (visual_line as f32 - self.doc.scroll_y) * line_height;
            let line_y = text_area.min.y + y_offset;

            if line_y + line_height < text_area.min.y || line_y > text_area.max.y {
                continue;
            }

            let (logical_line, wrap_row) = wm.visual_to_logical(visual_line);
            if logical_line >= self.doc.buffer.len_lines() {
                continue;
            }

            let is_first_row = wrap_row == 0;

            // Clip text rendering to the text area so the current-line highlight
            // doesn't bleed into the gutter (matches the non-wrapped path).
            let text_painter = painter.with_clip_rect(*text_area);

            self.render_gutter_for_line(
                &text_painter,
                painter,
                font_id,
                line_height,
                text_area,
                gutter_rect,
                logical_line,
                line_y,
                cursor_lines,
                is_first_row,
                is_first_row,
            );

            // Extract the portion of this logical line for this wrap row
            let line_content = self
                .doc
                .buffer
                .line(logical_line)
                .map(line_content_string)
                .unwrap_or_default();

            let total_chars = line_content.chars().count();
            let col_start = wrap_row * wm.chars_per_visual_line;
            let col_end = (col_start + wm.chars_per_visual_line).min(total_chars);
            let byte_start = line_content
                .char_indices()
                .nth(col_start)
                .map(|(i, _)| i)
                .unwrap_or(line_content.len());
            let byte_end = line_content
                .char_indices()
                .nth(col_end)
                .map(|(i, _)| i)
                .unwrap_or(line_content.len());
            let segment = &line_content[byte_start..byte_end];

            let line_start_char = self.doc.buffer.line_to_char(logical_line).unwrap_or(0);
            let is_last_segment = col_end == total_chars;
            let line_has_newline = is_last_segment
                && self
                    .doc
                    .buffer
                    .line(logical_line)
                    .map(rope_slice_ends_with_newline)
                    .unwrap_or(false);

            // Use visual_line as cache key for wrapped segments.
            // Content-hash validation keeps this correct across edits.
            let cache_line_idx = Some(visual_line);

            // Tab-replace the full line for highlighting context (tabs are
            // 1 byte → 1 byte so byte offsets are preserved).
            let full_line_replaced = line_content.replace('\t', " ");

            let info = LineSegmentInfo {
                line_y,
                content: segment,
                segment_char_start: line_start_char + col_start,
                segment_char_end: line_start_char + col_end,
                line_has_newline,
                scroll_x: 0.0,
                cache_line_idx,
                full_line_for_highlight: Some(&full_line_replaced),
                segment_byte_start: byte_start,
            };

            self.render_line_segment(
                ui,
                painter,
                font_id,
                line_height,
                char_width,
                text_area,
                &info,
                all_selection_ranges,
                occurrence_ranges,
                bracket_positions,
            );
        }
    }

    /// Resolves a relative x position to a column index, accounting for
    /// special-char badges when enabled.
    fn x_to_col_badge_aware(&self, segment: &str, relative_x: f32, char_width: f32) -> usize {
        if self.show_special_chars && Self::line_has_badges(segment) {
            let bcw = char_width * 0.7;
            let xp = Self::compute_x_positions(segment, char_width, bcw);
            Self::x_to_col(&xp, relative_x)
        } else {
            (relative_x / char_width).round().max(0.0) as usize
        }
    }

    /// Resolves a column index to an x offset, accounting for special-char
    /// badges when enabled.
    fn col_to_x_badge_aware(&self, line_content: &str, col: usize, char_width: f32) -> f32 {
        if self.show_special_chars && Self::line_has_badges(line_content) {
            let bcw = char_width * 0.7;
            let xp = Self::compute_x_positions(line_content, char_width, bcw);
            Self::col_to_x(Some(&xp), col, char_width)
        } else {
            col as f32 * char_width
        }
    }

    /// Converts screen position to document position.
    /// When a `WrapMap` is provided, uses wrapped coordinates.
    pub(super) fn screen_to_position(
        &self,
        screen_pos: Pos2,
        text_area: Rect,
        line_height: f32,
        char_width: f32,
        wrap_map: Option<&WrapMap>,
    ) -> Position {
        let relative_y = screen_pos.y - text_area.min.y;

        if let Some(wm) = wrap_map {
            let visual_line = ((relative_y / line_height) + self.doc.scroll_y) as usize;
            let (logical_line, wrap_row) = wm.visual_to_logical(visual_line);
            let relative_x = screen_pos.x - text_area.min.x;

            let lc = self
                .doc
                .buffer
                .line(logical_line)
                .map(line_content_string)
                .unwrap_or_default();
            let lchars: Vec<char> = lc.chars().collect();
            let cs = wrap_row * wm.chars_per_visual_line;
            if cs >= lchars.len() {
                return Position::new(logical_line, lchars.len());
            }
            let ce = (cs + wm.chars_per_visual_line).min(lchars.len());
            let seg: String = lchars[cs..ce].iter().collect();
            let visual_col = self.x_to_col_badge_aware(&seg, relative_x, char_width);
            let logical_col = wrap_row * wm.chars_per_visual_line + visual_col;
            Position::new(logical_line, logical_col)
        } else {
            let line = ((relative_y / line_height) + self.doc.scroll_y) as usize;
            let relative_x = screen_pos.x - text_area.min.x + self.doc.scroll_x;
            let lc = self
                .doc
                .buffer
                .line(line)
                .map(line_content_string)
                .unwrap_or_default();
            let col = self.x_to_col_badge_aware(&lc, relative_x, char_width);
            Position::new(line, col)
        }
    }

    /// Ensures the cursor is visible by adjusting scroll.
    /// When a `WrapMap` is provided, uses wrapped visual coordinates.
    fn ensure_cursor_visible(
        &mut self,
        visible_lines: usize,
        text_width: f32,
        char_width: f32,
        wrap_map: Option<&WrapMap>,
    ) {
        let margin = 2.0;

        // Vertical scroll: in wrap mode use the visual line, otherwise the logical line.
        let cursor_visual_y = wrap_map.map_or(self.doc.cursor.position.line as f32, |wm| {
            wm.position_to_visual_line(self.doc.cursor.position.line, self.doc.cursor.position.col)
                as f32
        });

        let mut moved = false;
        if cursor_visual_y < self.doc.scroll_y + margin {
            self.doc.scroll_y = (cursor_visual_y - margin).max(0.0);
            moved = true;
        }
        if cursor_visual_y >= self.doc.scroll_y + visible_lines as f32 - margin {
            self.doc.scroll_y = cursor_visual_y - visible_lines as f32 + margin + 1.0;
            moved = true;
        }

        // Horizontal scroll: only in non-wrap mode.
        if wrap_map.is_some() {
            self.doc.scroll_x = 0.0;
        } else {
            let lc = self
                .doc
                .buffer
                .line(self.doc.cursor.position.line)
                .map(line_content_string)
                .unwrap_or_default();
            let cursor_x = self.col_to_x_badge_aware(&lc, self.doc.cursor.position.col, char_width);
            let scroll_margin = char_width * 4.0;
            if cursor_x < self.doc.scroll_x + scroll_margin {
                self.doc.scroll_x = (cursor_x - scroll_margin).max(0.0);
                moved = true;
            }
            if cursor_x > self.doc.scroll_x + text_width - scroll_margin {
                self.doc.scroll_x = cursor_x - text_width + scroll_margin;
                moved = true;
            }
        }

        // Tag a follow-cursor scroll as Programmatic so the synchronized
        // scrolling step does not propagate Goto / Find / Bookmark jumps
        // to the other pane. Direct user wheel/drag scrolls bypass this
        // path and tag themselves as `UserInput`.
        if moved {
            self.doc.scroll_origin = rust_pad_core::document::ScrollOrigin::Programmatic;
        }
    }

    /// Vertical offset that centers the font's glyph row within `line_height`.
    ///
    /// The pre-redesign renderer used a baked `line_height * 0.15` top offset
    /// tuned for the 1.4 legacy factor; centering keeps text balanced for any
    /// line-height factor.
    pub(crate) fn text_top_offset(
        painter: &egui::Painter,
        font_id: &FontId,
        line_height: f32,
    ) -> f32 {
        let row_height = painter.fonts_mut(|f| f.row_height(font_id));
        ((line_height - row_height) / 2.0).max(0.0)
    }

    /// Measures the editor's character cell: the advance of "M" in the
    /// monospace font.
    ///
    /// The advance is the distance the layout moves its pen per glyph, so a
    /// grid of advances lines up with the drawn text at every column. The
    /// galley's rect width is rounded to 1/32 point, and a grid built on it
    /// drifts from the glyphs by that rounding error times the column.
    fn measure_char_width(&self, ui: &Ui, font_id: &FontId) -> f32 {
        let mut job = LayoutJob::default();
        job.append(
            "M",
            0.0,
            TextFormat {
                font_id: font_id.clone(),
                ..Default::default()
            },
        );
        let galley = ui.fonts_mut(|f| f.layout_job(job));
        // Layout keeps one glyph per char, so "M" always has a glyph; the
        // rect width stands in only for a galley with none.
        galley
            .rows
            .first()
            .and_then(|row| row.glyphs.first())
            .map_or(galley.rect.width(), |glyph| glyph.advance_width)
    }

    /// Computes gutter width based on line count (0 when line numbers are hidden).
    fn compute_gutter_width(&self, ui: &Ui, font_id: &FontId) -> f32 {
        if !self.show_line_numbers {
            return 0.0;
        }
        let line_count = self.doc.buffer.len_lines();
        let digits = if line_count == 0 {
            1
        } else {
            (line_count as f64).log10().floor() as usize + 1
        }
        .max(3);
        let digit_width = self.measure_char_width(ui, font_id);
        (digits as f32 + 2.0) * digit_width + self.theme.gutter_number_padding
    }
}

#[cfg(test)]
mod tests {
    use egui::Modifiers;
    use rust_pad_config::AppConfig;

    use super::super::test_harness::Harness;
    use super::*;
    use crate::app::App;
    use crate::test_support::run_headless;

    // ── line_content_string ─────────────────────────────────────────

    #[test]
    fn line_content_string_strips_trailing_newline() {
        let rope = ropey::Rope::from_str("hello\nworld\n");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "hello");
    }

    #[test]
    fn line_content_string_preserves_line_without_newline() {
        let rope = ropey::Rope::from_str("hello");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "hello");
    }

    #[test]
    fn line_content_string_empty_line_with_newline() {
        let rope = ropey::Rope::from_str("\n");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "");
    }

    #[test]
    fn line_content_string_empty_rope() {
        let rope = ropey::Rope::from_str("");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "");
    }

    #[test]
    fn line_content_string_preserves_internal_whitespace() {
        let rope = ropey::Rope::from_str("  hello  world  \n");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "  hello  world  ");
    }

    #[test]
    fn line_content_string_unicode() {
        let rope = ropey::Rope::from_str("こんにちは\n");
        let slice = rope.line(0);
        assert_eq!(line_content_string(slice), "こんにちは");
    }

    // ── rope_slice_ends_with_newline ────────────────────────────────

    #[test]
    fn rope_slice_ends_with_newline_true() {
        let rope = ropey::Rope::from_str("hello\n");
        assert!(rope_slice_ends_with_newline(rope.line(0)));
    }

    #[test]
    fn rope_slice_ends_with_newline_false() {
        let rope = ropey::Rope::from_str("hello");
        assert!(!rope_slice_ends_with_newline(rope.line(0)));
    }

    #[test]
    fn rope_slice_ends_with_newline_empty() {
        let rope = ropey::Rope::from_str("");
        assert!(!rope_slice_ends_with_newline(rope.line(0)));
    }

    #[test]
    fn rope_slice_ends_with_newline_only_newline() {
        let rope = ropey::Rope::from_str("\n");
        assert!(rope_slice_ends_with_newline(rope.line(0)));
    }

    #[test]
    fn rope_slice_ends_with_newline_middle_line() {
        let rope = ropey::Rope::from_str("a\nb\nc");
        assert!(rope_slice_ends_with_newline(rope.line(0))); // "a\n"
        assert!(rope_slice_ends_with_newline(rope.line(1))); // "b\n"
        assert!(!rope_slice_ends_with_newline(rope.line(2))); // "c"
    }

    // ── LineSegmentInfo construction ────────────────────────────────

    #[test]
    fn line_segment_info_basic_construction() {
        let content = "hello world";
        let info = LineSegmentInfo {
            line_y: 10.0,
            content,
            segment_char_start: 0,
            segment_char_end: 11,
            line_has_newline: true,
            scroll_x: 5.0,
            cache_line_idx: Some(0),
            full_line_for_highlight: None,
            segment_byte_start: 0,
        };
        assert_eq!(info.content, "hello world");
        assert_eq!(info.segment_char_end - info.segment_char_start, 11);
        assert!(info.line_has_newline);
    }

    #[test]
    fn line_segment_info_wrapped_segment() {
        let content = "world";
        let info = LineSegmentInfo {
            line_y: 30.0,
            content,
            segment_char_start: 6,
            segment_char_end: 11,
            line_has_newline: false,
            scroll_x: 0.0,
            cache_line_idx: None,
            full_line_for_highlight: Some("hello world"),
            segment_byte_start: 6,
        };
        assert_eq!(info.segment_char_end - info.segment_char_start, 5);
        assert!(!info.line_has_newline);
        assert!(info.cache_line_idx.is_none());
    }

    // ── syntax_path ────────────────────────────────────────────────

    #[test]
    fn syntax_path_with_file_path() {
        let mut doc = Document {
            file_path: Some(std::path::PathBuf::from("/tmp/test.rs")),
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let result = widget.syntax_path();
        assert_eq!(result, Some(std::path::PathBuf::from("/tmp/test.rs")));
    }

    #[test]
    fn syntax_path_with_titled_extension() {
        let mut doc = Document {
            title: "Untitled.py".to_string(),
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let result = widget.syntax_path();
        assert_eq!(result, Some(std::path::PathBuf::from("Untitled.py")));
    }

    #[test]
    fn syntax_path_without_extension() {
        let mut doc = Document {
            title: "Untitled".to_string(),
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        assert!(widget.syntax_path().is_none());
    }

    #[test]
    fn syntax_path_file_path_takes_priority() {
        let mut doc = Document {
            file_path: Some(std::path::PathBuf::from("/tmp/test.rs")),
            title: "something.py".to_string(),
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let result = widget.syntax_path();
        assert_eq!(result, Some(std::path::PathBuf::from("/tmp/test.rs")));
    }

    // ── ensure_cursor_visible ──────────────────────────────────────

    #[test]
    fn ensure_cursor_visible_scrolls_down() {
        let mut doc = Document {
            buffer: "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n".into(),
            scroll_y: 0.0,
            ..Default::default()
        };
        doc.cursor.position = Position::new(9, 0);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.ensure_cursor_visible(5, 100.0, 10.0, None);
        assert!(widget.doc.scroll_y > 0.0);
    }

    #[test]
    fn ensure_cursor_visible_scrolls_up() {
        let mut doc = Document {
            buffer: "a\nb\nc\nd\ne\nf\ng\nh\ni\nj\n".into(),
            scroll_y: 5.0,
            ..Default::default()
        };
        doc.cursor.position = Position::new(0, 0);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.ensure_cursor_visible(5, 100.0, 10.0, None);
        assert!(widget.doc.scroll_y < 5.0);
    }

    #[test]
    fn ensure_cursor_visible_horizontal_scroll_right() {
        let mut doc = Document {
            buffer: "abcdefghijklmnopqrstuvwxyz".into(),
            scroll_x: 0.0,
            ..Default::default()
        };
        doc.cursor.position = Position::new(0, 25);
        let theme = EditorTheme::default();
        let char_width = 10.0;
        let text_width = 100.0; // only 10 chars visible
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.ensure_cursor_visible(10, text_width, char_width, None);
        assert!(widget.doc.scroll_x > 0.0);
    }

    #[test]
    fn ensure_cursor_visible_horizontal_scroll_left() {
        let mut doc = Document {
            buffer: "abcdefghijklmnopqrstuvwxyz".into(),
            scroll_x: 100.0,
            ..Default::default()
        };
        doc.cursor.position = Position::new(0, 0);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.ensure_cursor_visible(10, 200.0, 10.0, None);
        assert!(widget.doc.scroll_x < 100.0);
    }

    #[test]
    fn ensure_cursor_visible_wrap_mode_resets_scroll_x() {
        let mut doc = Document {
            buffer: "hello world".into(),
            scroll_x: 50.0,
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let wm = WrapMap::build(&doc, 5);
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.ensure_cursor_visible(10, 200.0, 10.0, Some(&wm));
        assert!((widget.doc.scroll_x - 0.0).abs() < f32::EPSILON);
    }

    // ── x_to_col_badge_aware ───────────────────────────────────────

    #[test]
    fn x_to_col_normal_text() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let col = widget.x_to_col_badge_aware("hello", 25.0, 10.0);
        // 25.0 / 10.0 = 2.5 → rounds to 3
        assert_eq!(col, 3);
    }

    #[test]
    fn x_to_col_at_start() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let col = widget.x_to_col_badge_aware("hello", 0.0, 10.0);
        assert_eq!(col, 0);
    }

    #[test]
    fn x_to_col_beyond_end() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let col = widget.x_to_col_badge_aware("hi", 100.0, 10.0);
        // Returns unclamped column (cursor clamping happens at a higher level)
        assert_eq!(col, 10);
    }

    #[test]
    fn x_to_col_negative() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let col = widget.x_to_col_badge_aware("hello", -5.0, 10.0);
        assert_eq!(col, 0);
    }

    // ── col_to_x_badge_aware ───────────────────────────────────────

    #[test]
    fn col_to_x_normal_text() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let x = widget.col_to_x_badge_aware("hello", 3, 10.0);
        assert!((x - 30.0).abs() < f32::EPSILON);
    }

    #[test]
    fn col_to_x_at_zero() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        let x = widget.col_to_x_badge_aware("hello", 0, 10.0);
        assert!((x - 0.0).abs() < f32::EPSILON);
    }

    // ── EditorWidget construction ──────────────────────────────────

    #[test]
    fn editor_widget_defaults() {
        let mut doc = Document {
            zoom_level: 1.5,
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        assert!((widget.doc.zoom_level - 1.5).abs() < f32::EPSILON);
        assert!(widget.highlighter.is_none());
        assert!(!widget.word_wrap);
        assert!(!widget.show_special_chars);
        assert!(!widget.dialog_open);
        assert!(!widget.modal_dialog_open);
        assert!(widget.auto_focus);
    }

    #[test]
    fn editor_widget_with_settings() {
        let mut doc = Document::default();
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.word_wrap = true;
        widget.show_special_chars = true;
        widget.show_line_numbers = true;
        widget.dialog_open = true;
        widget.modal_dialog_open = true;
        assert!(widget.word_wrap);
        assert!(widget.show_special_chars);
        assert!(widget.show_line_numbers);
        assert!(widget.dialog_open);
        assert!(widget.modal_dialog_open);
    }

    // ── screen_to_position (non-wrapped) ───────────────────────────

    // ── compute_layout ───────────────────────────────────────────────

    /// The frame line height must come from the theme's line-height factor
    /// (1.62 Aurora / 1.55 Graphite / 1.4 legacy), not a baked constant.
    #[test]
    fn compute_layout_line_height_follows_theme_factor() {
        let ctx = egui::Context::default();
        run_headless(&ctx, egui::RawInput::default(), |ui| {
            for factor in [1.4_f32, 1.55, 1.62] {
                let mut doc = Document {
                    buffer: "hello\n".into(),
                    ..Default::default()
                };
                let theme = EditorTheme {
                    line_height_factor: factor,
                    ..EditorTheme::default()
                };
                let mut widget = EditorWidget::new(&mut doc, &theme, None);
                let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
                let layout = widget.compute_layout(ui, rect, None);
                assert!(
                    (layout.line_height - 14.0 * factor).abs() < 0.01,
                    "factor {factor}: got {}",
                    layout.line_height
                );
            }
        });
    }

    // ── character cell ──────────────────────────────────────────────

    const LONG_LINE_LEN: usize = 2000;
    const LONG_LINE_COL: usize = 1000;
    const LONG_LINE_SCREEN_WIDTH: f32 = 20_000.0;

    fn app_fonts_context() -> egui::Context {
        let ctx = egui::Context::default();
        App::install_fonts(&ctx);
        run_headless(&ctx, egui::RawInput::default(), |_| {});
        ctx
    }

    /// The "M" glyph's advance and its galley's rect width at `size` in the
    /// context's monospace font.
    fn m_advance_and_rect_width(ctx: &egui::Context, size: f32) -> (f32, f32) {
        let mut job = LayoutJob::default();
        job.append(
            "M",
            0.0,
            TextFormat {
                font_id: FontId::monospace(size),
                ..Default::default()
            },
        );
        let galley = ctx.fonts_mut(|f| f.layout_job(job));
        (galley.rows[0].glyphs[0].advance_width, galley.rect.width())
    }

    fn layout_char_width(ui: &Ui, size: f32) -> f32 {
        let mut doc = Document {
            buffer: "hello\n".into(),
            ..Default::default()
        };
        let theme = EditorTheme {
            font_size: size,
            font_id: FontId::monospace(size),
            ..EditorTheme::default()
        };
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0));
        widget.compute_layout(ui, rect, None).char_width
    }

    fn long_line_harness() -> Harness {
        Harness::with_app_fonts(&"a".repeat(LONG_LINE_LEN), LONG_LINE_SCREEN_WIDTH)
    }

    /// How far a grid on the rect width misses glyph `LONG_LINE_COL`, as a
    /// fraction of the advance, at the app's default font size.
    fn rect_width_grid_miss_in_cells() -> f32 {
        let (advance, rect_width) =
            m_advance_and_rect_width(&app_fonts_context(), AppConfig::default().font_size);
        LONG_LINE_COL as f32 * (rect_width - advance).abs() / advance
    }

    #[test]
    fn cell_width_is_the_glyph_advance_not_the_rounded_layout_width() {
        let ctx = app_fonts_context();
        let app_size = AppConfig::default().font_size;
        let theme_size = EditorTheme::default().font_size;
        let (app_advance, app_rect_width) = m_advance_and_rect_width(&ctx, app_size);
        let (theme_advance, theme_rect_width) = m_advance_and_rect_width(&ctx, theme_size);
        assert!((app_advance - app_rect_width).abs() > 1e-3);
        assert!((theme_advance - theme_rect_width).abs() > 1e-3);
        let mut app_cell = 0.0;
        let mut theme_cell = 0.0;

        run_headless(&ctx, egui::RawInput::default(), |ui| {
            app_cell = layout_char_width(ui, app_size);
            theme_cell = layout_char_width(ui, theme_size);
        });

        assert!(
            (app_cell - app_advance).abs() < 1e-4,
            "{app_size} px: cell {app_cell}, advance {app_advance}"
        );
        assert!(
            (theme_cell - theme_advance).abs() < 1e-4,
            "{theme_size} px: cell {theme_cell}, advance {theme_advance}"
        );
    }

    #[test]
    fn caret_at_column_1000_of_a_long_line_is_drawn_at_its_glyph() {
        assert!(rect_width_grid_miss_in_cells() > 0.25);
        let mut harness = long_line_harness();
        harness.doc.cursor.position = Position::new(0, LONG_LINE_COL);
        harness.doc.cursor_activity_time = harness.time;

        let caret_x = harness.caret_x();
        let glyph_x = harness.drawn_glyph_x(0, LONG_LINE_COL);

        assert!(
            caret_x.is_some_and(|x| (x - glyph_x).abs() < 1.0),
            "caret at {caret_x:?}, glyph at {glyph_x}"
        );
    }

    #[test]
    fn click_on_column_1000_of_a_long_line_places_the_caret_there() {
        assert!(rect_width_grid_miss_in_cells() > 0.25);
        let mut harness = long_line_harness();
        let (advance, _) =
            m_advance_and_rect_width(&app_fonts_context(), AppConfig::default().font_size);
        let glyph_x = harness.drawn_glyph_x(0, LONG_LINE_COL);
        let row_y = harness.point(0, 0).y;

        harness.click(Pos2::new(glyph_x + advance * 0.25, row_y), Modifiers::NONE);
        let after_left_click = harness.doc.cursor.position;
        harness.click(Pos2::new(glyph_x + advance * 0.75, row_y), Modifiers::NONE);
        let after_right_click = harness.doc.cursor.position;

        assert_eq!(after_left_click, Position::new(0, LONG_LINE_COL));
        assert_eq!(after_right_click, Position::new(0, LONG_LINE_COL + 1));
    }

    /// Centering offset: zero when the row fills the line, half the slack
    /// otherwise, never negative.
    #[test]
    fn text_top_offset_centers_glyph_row() {
        let ctx = egui::Context::default();
        run_headless(&ctx, egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let font_id = FontId::monospace(14.0);
            let row_height = painter.fonts_mut(|f| f.row_height(&font_id));

            let offset = EditorWidget::text_top_offset(painter, &font_id, row_height + 8.0);
            assert!((offset - 4.0).abs() < 0.01);

            let tight = EditorWidget::text_top_offset(painter, &font_id, row_height);
            assert!(tight.abs() < 0.01);

            // Line shorter than the glyph row must clamp to zero, not go
            // negative and push text above the line box.
            let clamped = EditorWidget::text_top_offset(painter, &font_id, row_height - 5.0);
            assert!(clamped.abs() < f32::EPSILON);
        });
    }

    #[test]
    fn screen_to_position_basic() {
        let mut doc = Document {
            buffer: "hello\nworld\n".into(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let char_width = 10.0;
        let line_height = 20.0;

        let pos = widget.screen_to_position(
            Pos2::new(50.0, 5.0),
            text_area,
            line_height,
            char_width,
            None,
        );
        assert_eq!(pos.line, 0);
        assert_eq!(pos.col, 0);
    }

    #[test]
    fn screen_to_position_second_line() {
        let mut doc = Document {
            buffer: "hello\nworld\n".into(),
            scroll_y: 0.0,
            scroll_x: 0.0,
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let char_width = 10.0;
        let line_height = 20.0;

        let pos = widget.screen_to_position(
            Pos2::new(80.0, 25.0),
            text_area,
            line_height,
            char_width,
            None,
        );
        assert_eq!(pos.line, 1);
        assert_eq!(pos.col, 3); // (80 - 50) / 10 = 3
    }

    #[test]
    fn screen_to_position_far_below_returns_large_line() {
        let mut doc = Document {
            buffer: "hello\n".into(),
            scroll_y: 0.0,
            ..Default::default()
        };
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));

        // screen_to_position doesn't clamp; cursor clamping happens elsewhere
        let pos = widget.screen_to_position(Pos2::new(50.0, 500.0), text_area, 20.0, 10.0, None);
        assert!(pos.line > 1);
    }

    // ── screen_to_position (wrapped) ─────────────────────────────────

    #[test]
    fn screen_to_position_wrapped_empty_doc() {
        let mut doc = Document {
            buffer: "".into(),
            scroll_y: 0.0,
            ..Default::default()
        };
        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let wm = WrapMap::build(&doc, 40);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        let pos = widget.screen_to_position(Pos2::new(60.0, 5.0), text_area, 20.0, 10.0, Some(&wm));
        assert_eq!(pos.line, 0);
        assert_eq!(pos.col, 0);
    }

    #[test]
    fn screen_to_position_wrapped_empty_line_click_far_below() {
        // Empty document, but click at a high y; visual_to_logical can
        // return a wrap_row beyond the (empty) line content.
        let mut doc = Document {
            buffer: "".into(),
            scroll_y: 0.0,
            ..Default::default()
        };
        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let wm = WrapMap::build(&doc, 10);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        // Click way below; should not panic.
        let pos =
            widget.screen_to_position(Pos2::new(60.0, 500.0), text_area, 20.0, 10.0, Some(&wm));
        assert_eq!(pos.col, 0);
    }

    #[test]
    fn screen_to_position_wrapped_empty_line_between_content() {
        let mut doc = Document {
            buffer: "hello\n\nworld".into(),
            scroll_y: 0.0,
            ..Default::default()
        };
        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let wm = WrapMap::build(&doc, 40);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        // Click on the empty middle line (visual line 1, y = 25.0 with line_height = 20).
        let pos =
            widget.screen_to_position(Pos2::new(80.0, 25.0), text_area, 20.0, 10.0, Some(&wm));
        assert_eq!(pos.line, 1);
        assert_eq!(pos.col, 0);
    }

    #[test]
    fn screen_to_position_wrapped_long_line() {
        let mut doc = Document {
            buffer: "abcdefghijklmnopqrst".into(), // 20 chars
            scroll_y: 0.0,
            ..Default::default()
        };
        let text_area = Rect::from_min_max(Pos2::new(50.0, 0.0), Pos2::new(500.0, 200.0));
        let wm = WrapMap::build(&doc, 10);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);

        // Click on second visual row (wrap_row=1), col 3.
        let pos =
            widget.screen_to_position(Pos2::new(80.0, 25.0), text_area, 20.0, 10.0, Some(&wm));
        assert_eq!(pos.line, 0);
        assert_eq!(pos.col, 13); // wrap_row(1) * 10 + 3
    }

    // ── is_position_in_selection ─────────────────────────────────────

    #[test]
    fn is_position_in_selection_no_selection() {
        let mut doc = Document {
            buffer: "hello world".into(),
            ..Default::default()
        };
        doc.cursor.position = Position::new(0, 3);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        assert!(!widget.is_position_in_selection(Position::new(0, 5)));
    }

    #[test]
    fn is_position_in_selection_inside() {
        let mut doc = Document {
            buffer: "hello world".into(),
            ..Default::default()
        };
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        assert!(widget.is_position_in_selection(Position::new(0, 3)));
    }

    #[test]
    fn is_position_in_selection_outside() {
        let mut doc = Document {
            buffer: "hello world".into(),
            ..Default::default()
        };
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        assert!(!widget.is_position_in_selection(Position::new(0, 7)));
    }

    #[test]
    fn is_position_in_selection_at_boundary_start() {
        let mut doc = Document {
            buffer: "hello world".into(),
            ..Default::default()
        };
        doc.cursor.move_to(Position::new(0, 2), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 7), &doc.buffer);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        // Position at start of selection should be inside
        assert!(widget.is_position_in_selection(Position::new(0, 2)));
    }

    #[test]
    fn is_position_in_selection_at_boundary_end() {
        let mut doc = Document {
            buffer: "hello world".into(),
            ..Default::default()
        };
        doc.cursor.move_to(Position::new(0, 2), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 7), &doc.buffer);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        // Position at end of selection (exclusive) should be outside
        assert!(!widget.is_position_in_selection(Position::new(0, 7)));
    }

    #[test]
    fn is_position_in_selection_secondary_cursor() {
        let mut doc = Document {
            buffer: "hello world foo".into(),
            ..Default::default()
        };
        // Primary cursor: no selection
        doc.cursor.position = Position::new(0, 0);
        // Secondary cursor: selects "world" (6..11)
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(0, 6));
        sc.position = Position::new(0, 11);
        doc.secondary_cursors.push(sc);

        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        // Inside secondary selection
        assert!(widget.is_position_in_selection(Position::new(0, 8)));
        // Outside both selections
        assert!(!widget.is_position_in_selection(Position::new(0, 3)));
    }

    #[test]
    fn is_position_in_selection_multiline() {
        let mut doc = Document {
            buffer: "hello\nworld\nfoo".into(),
            ..Default::default()
        };
        doc.cursor.move_to(Position::new(0, 2), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(1, 3), &doc.buffer);
        let theme = EditorTheme::default();
        let widget = EditorWidget::new(&mut doc, &theme, None);
        // Position on line 0, col 4 should be inside (selection spans line 0 col 2 to line 1 col 3)
        assert!(widget.is_position_in_selection(Position::new(0, 4)));
        // Position on line 1, col 1 should be inside
        assert!(widget.is_position_in_selection(Position::new(1, 1)));
        // Position on line 2 should be outside
        assert!(!widget.is_position_in_selection(Position::new(2, 0)));
    }

    // ── apply_click_selection (shift+click) ─────────────────────────

    /// Builds a single-line document with the caret at `col`.
    fn doc_with_caret(text: &str, col: usize) -> Document {
        let mut doc = Document {
            buffer: text.into(),
            ..Default::default()
        };
        doc.cursor.position = Position::new(0, col);
        doc
    }

    #[test]
    fn shift_click_forms_selection_from_caret() {
        // Caret at A (col 2), no anchor; shift+click at B (col 7).
        let mut doc = doc_with_caret("hello world", 2);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 7), true, true);
        let sel = widget.doc.cursor.selection().unwrap();
        assert_eq!(sel.start(), Position::new(0, 2));
        assert_eq!(sel.end(), Position::new(0, 7));
        assert_eq!(widget.doc.cursor.position, Position::new(0, 7));
    }

    #[test]
    fn shift_click_preserves_original_anchor() {
        // Existing selection A(1)->B(4); a further shift+click at C(9) must
        // extend from the ORIGINAL anchor A, not from B.
        let mut doc = doc_with_caret("hello world foo", 1);
        doc.cursor.start_selection(); // anchor at col 1
        doc.cursor.position = Position::new(0, 4); // head at col 4
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 9), true, true);
        let sel = widget.doc.cursor.selection().unwrap();
        assert_eq!(sel.start(), Position::new(0, 1)); // anchor unchanged
        assert_eq!(sel.end(), Position::new(0, 9));
    }

    #[test]
    fn plain_click_clears_selection_and_moves() {
        // Selection A(0)->B(5); a plain click at C(8) clears and moves.
        let mut doc = doc_with_caret("hello world", 0);
        doc.cursor.start_selection();
        doc.cursor.position = Position::new(0, 5);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 8), false, true);
        assert!(widget.doc.cursor.selection_anchor.is_none());
        assert_eq!(widget.doc.cursor.position, Position::new(0, 8));
    }

    #[test]
    fn shift_click_then_plain_click_collapses() {
        let mut doc = doc_with_caret("hello world", 2);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 7), true, true);
        assert!(widget.doc.cursor.selection_anchor.is_some());
        widget.apply_click_selection(Position::new(0, 3), false, true);
        assert!(widget.doc.cursor.selection_anchor.is_none());
        assert_eq!(widget.doc.cursor.position, Position::new(0, 3));
    }

    #[test]
    fn shift_click_backward_orders_selection() {
        // Caret at col 8; shift+click before it at col 2.
        let mut doc = doc_with_caret("hello world", 8);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 2), true, true);
        let sel = widget.doc.cursor.selection().unwrap();
        assert_eq!(sel.start(), Position::new(0, 2));
        assert_eq!(sel.end(), Position::new(0, 8));
    }

    #[test]
    fn shift_click_at_same_position_is_empty_selection() {
        let mut doc = doc_with_caret("hello world", 4);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 4), true, true);
        // An anchor is set, but the range is empty so nothing highlights.
        let range = widget
            .doc
            .cursor
            .selection_char_range(&widget.doc.buffer)
            .unwrap()
            .unwrap();
        assert_eq!(range.0, range.1);
        assert!(widget.collect_selection_ranges().is_empty());
    }

    #[test]
    fn drag_start_without_shift_does_not_clear() {
        // is_click == false (drag start): a non-shift drag start must NOT clear
        // an existing selection; the drag handler manages it from here.
        let mut doc = doc_with_caret("hello world", 0);
        doc.cursor.start_selection();
        doc.cursor.position = Position::new(0, 5);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 5), false, false);
        assert!(widget.doc.cursor.selection_anchor.is_some());
    }

    #[test]
    fn shift_drag_start_starts_selection() {
        // shift + drag start (is_click == false) anchors at the caret.
        let mut doc = doc_with_caret("hello world", 3);
        let theme = EditorTheme::default();
        let mut widget = EditorWidget::new(&mut doc, &theme, None);
        widget.apply_click_selection(Position::new(0, 9), true, false);
        let sel = widget.doc.cursor.selection().unwrap();
        assert_eq!(sel.start(), Position::new(0, 3));
        assert_eq!(sel.end(), Position::new(0, 9));
    }

    // ── build_clipped_layout_job ───────────────────────────────────

    #[test]
    fn clipped_layout_job_full_span_included() {
        let font = FontId::monospace(14.0);
        let spans = vec![(Color32::RED, "hello".to_string())];
        let job = EditorWidget::build_clipped_layout_job(&spans, 0, 5, &font);
        assert_eq!(job.text, "hello");
        assert_eq!(job.sections.len(), 1);
    }

    #[test]
    fn clipped_layout_job_clips_start() {
        let font = FontId::monospace(14.0);
        let spans = vec![(Color32::RED, "hello".to_string())];
        // Only bytes 2..5 → "llo"
        let job = EditorWidget::build_clipped_layout_job(&spans, 2, 5, &font);
        assert_eq!(job.text, "llo");
    }

    #[test]
    fn clipped_layout_job_clips_end() {
        let font = FontId::monospace(14.0);
        let spans = vec![(Color32::RED, "hello".to_string())];
        // Only bytes 0..3 → "hel"
        let job = EditorWidget::build_clipped_layout_job(&spans, 0, 3, &font);
        assert_eq!(job.text, "hel");
    }

    #[test]
    fn clipped_layout_job_clips_both_sides() {
        let font = FontId::monospace(14.0);
        let spans = vec![(Color32::RED, "hello".to_string())];
        // Only bytes 1..4 → "ell"
        let job = EditorWidget::build_clipped_layout_job(&spans, 1, 4, &font);
        assert_eq!(job.text, "ell");
    }

    #[test]
    fn clipped_layout_job_multiple_spans() {
        let font = FontId::monospace(14.0);
        let spans = vec![
            (Color32::RED, "hel".to_string()),    // bytes 0..3
            (Color32::BLUE, "lo wo".to_string()), // bytes 3..8
            (Color32::GREEN, "rld".to_string()),  // bytes 8..11
        ];
        // Clip to bytes 2..9 → "l" + "lo wo" + "r"
        let job = EditorWidget::build_clipped_layout_job(&spans, 2, 9, &font);
        assert_eq!(job.text, "llo wor");
        assert_eq!(job.sections.len(), 3);
    }

    #[test]
    fn clipped_layout_job_skips_out_of_range_spans() {
        let font = FontId::monospace(14.0);
        let spans = vec![
            (Color32::RED, "aaa".to_string()),   // bytes 0..3
            (Color32::BLUE, "bbb".to_string()),  // bytes 3..6
            (Color32::GREEN, "ccc".to_string()), // bytes 6..9
        ];
        // Clip to bytes 3..6 → only middle span "bbb"
        let job = EditorWidget::build_clipped_layout_job(&spans, 3, 6, &font);
        assert_eq!(job.text, "bbb");
        assert_eq!(job.sections.len(), 1);
    }

    #[test]
    fn clipped_layout_job_empty_range() {
        let font = FontId::monospace(14.0);
        let spans = vec![(Color32::RED, "hello".to_string())];
        let job = EditorWidget::build_clipped_layout_job(&spans, 3, 3, &font);
        assert_eq!(job.text, "");
    }

    #[test]
    fn clipped_layout_job_preserves_colors() {
        let font = FontId::monospace(14.0);
        let spans = vec![
            (Color32::RED, "ab".to_string()),  // bytes 0..2
            (Color32::BLUE, "cd".to_string()), // bytes 2..4
        ];
        let job = EditorWidget::build_clipped_layout_job(&spans, 0, 4, &font);
        assert_eq!(job.sections.len(), 2);
        assert_eq!(job.sections[0].format.color, Color32::RED);
        assert_eq!(job.sections[1].format.color, Color32::BLUE);
    }

    // ── viewport-moved repaint (bug: scrollbar-drag offset painted late) ──

    #[test]
    fn viewport_bits_change_and_clamp_back_semantics() {
        let mut doc = Document {
            buffer: "a\nb\nc\n".into(),
            ..Default::default()
        };
        let before = viewport_bits(&doc);
        doc.scroll_y = 5.0;
        assert_ne!(viewport_bits(&doc), before);
        doc.scroll_y = 0.0;
        assert_eq!(
            viewport_bits(&doc),
            before,
            "a write that clamps back to the original value must read as no change"
        );
        doc.scroll_x = 12.5;
        assert_ne!(viewport_bits(&doc), before);
    }

    /// Runs one editor pass with the given events; auto-focus off so the
    /// caret-blink timer can't schedule anything.
    fn editor_frame(
        ctx: &egui::Context,
        theme: &EditorTheme,
        doc: &mut Document,
        word_wrap: bool,
        events: Vec<egui::Event>,
    ) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
            events,
            ..Default::default()
        };
        run_headless(ctx, raw, |ui| {
            let mut widget = EditorWidget::new(doc, theme, None);
            widget.auto_focus = false;
            widget.word_wrap = word_wrap;
            let _ = widget.show(ui);
        });
    }

    /// The editor releases egui keyboard focus the moment it stops owning the
    /// keyboard (`auto_focus == false` with no click that frame), so a folder
    /// row that took the keyboard can't leave a live caret that swallows Enter.
    #[test]
    fn editor_surrenders_focus_when_not_auto_focus_owner() {
        let ctx = egui::Context::default();
        let theme = EditorTheme::default();
        let mut doc = Document {
            buffer: "ab".into(),
            ..Default::default()
        };

        let enter = || egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        // `focused: true` marks the window as keyboard-focused so `has_focus()`
        // can report true; it is false by default in `RawInput`.
        let run = |ctx: &egui::Context,
                   doc: &mut Document,
                   auto_focus: bool,
                   events: Vec<egui::Event>| {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 300.0))),
                focused: true,
                events,
                ..Default::default()
            };
            run_headless(ctx, raw, |ui| {
                let mut widget = EditorWidget::new(doc, &theme, None);
                widget.auto_focus = auto_focus;
                let _ = widget.show(ui);
            });
        };

        // Two auto-focus passes so the editor requests, then holds, egui focus.
        run(&ctx, &mut doc, true, vec![]);
        run(&ctx, &mut doc, true, vec![]);

        // Control: with focus held, Enter inserts a newline.
        let before = doc.buffer.len_lines();
        run(&ctx, &mut doc, true, vec![enter()]);
        assert!(
            doc.buffer.len_lines() > before,
            "a focused editor inserts a newline on Enter"
        );

        // The workspace tree takes the keyboard (auto_focus off, no click): the
        // editor releases focus, so the following Enter must be ignored.
        run(&ctx, &mut doc, false, vec![]);
        let after_release = doc.buffer.len_lines();
        run(&ctx, &mut doc, false, vec![enter()]);
        assert_eq!(
            doc.buffer.len_lines(),
            after_release,
            "an editor that surrendered keyboard focus must ignore Enter"
        );
    }

    #[test]
    fn settled_editor_requests_no_repaint_and_wheel_scroll_is_attributed() {
        let ctx = egui::Context::default();
        let theme = EditorTheme::default();
        let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let mut doc = Document {
            buffer: text.as_str().into(),
            ..Default::default()
        };

        for _ in 0..6 {
            editor_frame(&ctx, &theme, &mut doc, false, vec![]);
        }
        assert!(
            !ctx.requested_repaint_last_pass(),
            "a settled editor must not request immediate repaints (repaint storm)"
        );

        // Hover, then wheel-scroll. The positive signal is the CAUSE site:
        // event-carrying passes trigger egui's own immediate repaint, so a
        // bare requested-repaint assertion here would be vacuous.
        editor_frame(
            &ctx,
            &theme,
            &mut doc,
            false,
            vec![egui::Event::PointerMoved(Pos2::new(200.0, 150.0))],
        );
        editor_frame(
            &ctx,
            &theme,
            &mut doc,
            false,
            vec![egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: Vec2::new(0.0, -60.0),
                modifiers: egui::Modifiers::NONE,
                phase: egui::TouchPhase::Move,
            }],
        );
        assert!(doc.scroll_y > 0.0, "wheel must have scrolled the viewport");
        // One more pass so `repaint_causes` (previous-pass causes) reflects
        // the wheel pass.
        editor_frame(&ctx, &theme, &mut doc, false, vec![]);
        let causes = ctx.repaint_causes();
        assert!(
            causes.iter().any(|c| c.to_string().contains("widget.rs")),
            "a viewport move must be attributed to the editor's repaint edge, got: {causes:?}"
        );
    }

    // Pathological-content guard: a wrapped long-line document parked at max
    // scroll must converge (clamp once, repaint once) and then go quiet;
    // the viewport-moved edge must not oscillate into a repaint loop.
    #[test]
    fn wrapped_long_line_at_max_scroll_settles_without_repaint_requests() {
        let ctx = egui::Context::default();
        let theme = EditorTheme::default();
        let long_line = "x".repeat(5000);
        let mut doc = Document {
            buffer: long_line.as_str().into(),
            ..Default::default()
        };
        doc.scroll_y = f32::MAX; // clamped by the widget on the first pass

        for _ in 0..8 {
            editor_frame(&ctx, &theme, &mut doc, true, vec![]);
        }
        assert!(
            !ctx.requested_repaint_last_pass(),
            "wrapped long-line document at max scroll must settle, not loop"
        );
        assert!(
            doc.scroll_y.is_finite(),
            "scroll must have been clamped to the content"
        );
    }
}
