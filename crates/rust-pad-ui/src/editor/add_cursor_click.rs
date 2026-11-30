//! Alt+Click (Option+Click on macOS) adds a secondary cursor in the editor
//! widget.

use egui::{Event, Modifiers, PointerButton, Pos2, Rect, Response, Ui};

use rust_pad_core::cursor::{Cursor, Position};

use super::widget::EditorWidget;
use super::wrap_map::WrapMap;

/// A primary press made on the editor with exactly Alt held, kept in egui's
/// temp memory under the editor's response id until the primary button is
/// up.
#[derive(Clone, Copy)]
struct AltPress {
    /// Id of the document the editor showed when the button went down.
    document_id: u64,
    /// Where the button went down, clamped to the text, or `None` when the
    /// press landed outside the text area.
    position: Option<Position>,
}

impl<'a> EditorWidget<'a> {
    /// Handles Alt+Click (Option+Click on macOS), which adds a secondary
    /// cursor. Returns true when this frame belongs to the gesture; no other
    /// mouse handling should run for the frame then.
    ///
    /// A primary press on the editor with exactly Alt held starts the
    /// gesture, and the gesture owns the press until the button is up,
    /// whatever the modifiers do in between. When the button comes up, one
    /// secondary cursor is added where the button went down, clamped to the
    /// text; when the press and the release arrive in the same frame, it is
    /// added in that frame. A double or triple click adds one cursor and
    /// selects no word. Nothing is added for a press outside the text area,
    /// on a caret, inside a selection, or when the editor shows another
    /// document by the release. The gesture never clears cursors, moves the
    /// primary cursor, selects text or opens a link.
    ///
    /// Each frame's primary button events are read in order. A held press
    /// whose release is the frame's first primary event adds its cursor
    /// before a press later in the same frame is decided, and that press is
    /// decided by its own position and modifiers. Every new press decides
    /// again, which also ends a press whose release never arrived.
    pub(super) fn take_add_cursor_click(
        &mut self,
        ui: &Ui,
        response: &Response,
        text_area: Rect,
        line_height: f32,
        char_width: f32,
        wrap_map: Option<&WrapMap>,
    ) -> bool {
        let id = response.id;
        let (buttons, down) =
            ui.input(|i| (ButtonEvents::read(&i.events), i.pointer.primary_down()));
        if let Some(held) = ui.ctx().data(|d| d.get_temp::<AltPress>(id)) {
            if buttons.last_press.is_none() && down {
                return true;
            }
            ui.ctx().data_mut(|d| d.remove::<AltPress>(id));
            if buttons.release_first {
                self.add_cursor_for_press(ui, held);
            }
            if buttons.last_press.is_none() {
                return true;
            }
        }
        let Some((pos, modifiers)) = buttons.last_press else {
            return false;
        };
        if !modifiers.matches_exact(Modifiers::ALT)
            || !press_landed_on(ui, response, pos, buttons.release_before_last_press)
        {
            return false;
        }
        let press = AltPress {
            document_id: self.doc.id,
            position: self.press_position(pos, text_area, line_height, char_width, wrap_map),
        };
        if down {
            ui.ctx().data_mut(|d| d.insert_temp(id, press));
        } else {
            self.add_cursor_for_press(ui, press);
        }
        true
    }

    /// Returns the text position of the screen position `pos`, clamped to
    /// the text, or `None` when `pos` is outside the text area.
    fn press_position(
        &self,
        pos: Pos2,
        text_area: Rect,
        line_height: f32,
        char_width: f32,
        wrap_map: Option<&WrapMap>,
    ) -> Option<Position> {
        if !text_area.contains(pos) {
            return None;
        }
        let mut cursor = Cursor::new();
        cursor.move_to(
            self.screen_to_position(pos, text_area, line_height, char_width, wrap_map),
            &self.doc.buffer,
        );
        Some(cursor.position)
    }

    /// Adds a secondary cursor at the press position, clamped to the text as
    /// it is now, when the press was made on the document the editor shows
    /// and landed in the text area. Nothing is added inside a selection, and
    /// `Document::add_secondary_cursor` drops a cursor that lands on a caret.
    fn add_cursor_for_press(&mut self, ui: &Ui, press: AltPress) {
        let Some(position) = press.position.filter(|_| press.document_id == self.doc.id) else {
            return;
        };
        self.doc.cursor_activity_time = ui.input(|i| i.time);
        let mut cursor = Cursor::new();
        cursor.move_to(position, &self.doc.buffer);
        if !self.is_position_in_selection(cursor.position) {
            self.doc.add_secondary_cursor(cursor);
        }
    }
}

/// What one frame's pointer button events say about the primary button, read
/// in arrival order.
struct ButtonEvents {
    /// The first primary button event is a release.
    release_first: bool,
    /// The position and modifiers that the last primary press event carries.
    last_press: Option<(Pos2, Modifiers)>,
    /// A release of any button arrived before the last primary press.
    release_before_last_press: bool,
}

impl ButtonEvents {
    fn read(events: &[Event]) -> Self {
        let mut first_primary_is_release = None;
        let mut last_press = None;
        let mut release_seen = false;
        let mut release_before_last_press = false;
        for event in events {
            let Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } = event
            else {
                continue;
            };
            if *button == PointerButton::Primary {
                first_primary_is_release.get_or_insert(!*pressed);
                if *pressed {
                    last_press = Some((*pos, *modifiers));
                    release_before_last_press = release_seen;
                }
            }
            if !*pressed {
                release_seen = true;
            }
        }
        Self {
            release_first: first_primary_is_release == Some(true),
            last_press,
            release_before_last_press,
        }
    }
}

/// Returns true when the frame's last primary press, at the screen position
/// `pos`, landed on the widget of `response`. egui's pressed and clicked
/// flags decide, unless a release of any button arrived earlier in the frame
/// (`release_before`): egui then clears the pressed flag, and the clicked
/// flag can belong to the earlier press, so the press counts only when `pos`
/// lies in the widget's interaction rectangle with no other layer above it.
fn press_landed_on(ui: &Ui, response: &Response, pos: Pos2, release_before: bool) -> bool {
    if release_before {
        response.interact_rect.contains(pos)
            && ui
                .ctx()
                .layer_id_at(pos)
                .is_none_or(|layer| layer == response.layer_id)
    } else {
        response.is_pointer_button_down_on() || response.clicked_by(PointerButton::Primary)
    }
}

#[cfg(test)]
mod tests {
    use std::mem;

    use egui::{Event, Modifiers, Pos2, Rect};
    use rust_pad_core::cursor::{Cursor, Position};
    use rust_pad_core::document::Document;

    use super::super::test_harness::Harness;
    use super::super::widget::SCROLLBAR_WIDTH;
    use crate::test_support::command_modifiers;

    const TEXT: &str = "one two three\nfour five six";
    const THREE_LINES: &str = "one two three\nfour five six\nseven eight nine";
    const LINK_LINE: &str = "see https://example.com now";
    const SCREEN_WIDTH: f32 = 800.0;

    type CursorState = (
        Position,
        Option<Position>,
        Vec<(Position, Option<Position>)>,
    );

    fn cursor_state(doc: &Document) -> CursorState {
        (
            doc.cursor.position,
            doc.cursor.selection_anchor,
            doc.secondary_cursors
                .iter()
                .map(|cursor| (cursor.position, cursor.selection_anchor))
                .collect(),
        )
    }

    fn carets(primary: (usize, usize), secondaries: &[(usize, usize)]) -> CursorState {
        (
            Position::new(primary.0, primary.1),
            None,
            secondaries
                .iter()
                .map(|&(line, col)| (Position::new(line, col), None))
                .collect(),
        )
    }

    fn alt_shift() -> Modifiers {
        Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::NONE
        }
    }

    fn harness(text: &str, clickable_links: bool) -> Harness {
        Harness::new(text, clickable_links, false, SCREEN_WIDTH)
    }

    fn harness_with_a_secondary_at(text: &str, clickable_links: bool, col: usize) -> Harness {
        let mut harness = harness(text, clickable_links);
        let mut secondary = Cursor::new();
        secondary.position = Position::new(0, col);
        harness.doc.add_secondary_cursor(secondary);
        harness
    }

    fn click_at(
        harness: &mut Harness,
        line: usize,
        col: usize,
        modifiers: Modifiers,
    ) -> Option<String> {
        let pos = harness.point(line, col);
        harness.click(pos, modifiers)
    }

    fn press_down(harness: &mut Harness, pos: Pos2, modifiers: Modifiers) -> Option<String> {
        let link = harness.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
        ]);
        link.or(harness.frame(vec![Harness::press(pos, modifiers, true)]))
    }

    fn release(harness: &mut Harness, pos: Pos2, modifiers: Modifiers) -> Option<String> {
        let link = harness.frame(vec![Harness::press(pos, modifiers, false)]);
        let link = link.or(harness.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]));
        harness.time += 1.0;
        link
    }

    fn slow_press_with_a_frame_during_the_hold(harness: &mut Harness, modifiers: Modifiers) {
        let pos = harness.point(0, 10);
        press_down(harness, pos, modifiers);
        harness.time += 1.0;
        harness.frame(vec![]);
        release(harness, pos, modifiers);
    }

    fn slow_press_with_no_frame_during_the_hold(harness: &mut Harness, modifiers: Modifiers) {
        let pos = harness.point(0, 10);
        press_down(harness, pos, modifiers);
        harness.time += 1.0;
        release(harness, pos, modifiers);
    }

    fn click_in_one_frame(harness: &mut Harness, modifiers: Modifiers) {
        let pos = harness.point(0, 10);
        harness.frame(vec![
            Event::ModifiersChanged(modifiers),
            Event::PointerMoved(pos),
        ]);
        harness.frame(vec![
            Harness::press(pos, modifiers, true),
            Harness::press(pos, modifiers, false),
        ]);
        harness.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    }

    fn harness_without_auto_focus(text: &str) -> Harness {
        let mut harness = harness(text, false);
        harness.auto_focus = false;
        harness.frame(vec![]);
        harness
    }

    fn focus_after_the_press_and_the_release(
        harness: &mut Harness,
        pos: Pos2,
        modifiers: Modifiers,
    ) -> [bool; 2] {
        press_down(harness, pos, modifiers);
        let after_the_press = harness.editor_has_focus();
        harness.frame(vec![Harness::press(pos, modifiers, false)]);
        let after_the_release = harness.editor_has_focus();
        harness.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        [after_the_press, after_the_release]
    }

    fn dialog_focus_after_a_slow_press(harness: &mut Harness, modifiers: Modifiers) -> bool {
        let pos = harness.point(0, 10);
        press_down(harness, pos, modifiers);
        harness.time += 1.0;
        harness.frame(vec![]);
        harness.focus_dialog();
        harness.frame(vec![]);
        release(harness, pos, modifiers);
        harness.dialog_has_focus()
    }

    fn assert_a_modifier_change_mid_press_keeps_the_cursors(mid_press: Modifiers) {
        let mut harness = harness(THREE_LINES, false);
        click_at(&mut harness, 0, 0, Modifiers::NONE);
        click_at(&mut harness, 1, 3, Modifiers::ALT);
        click_at(&mut harness, 2, 3, Modifiers::ALT);
        let press_point = harness.point(2, 10);
        let release_point = harness.point(0, 5);

        press_down(&mut harness, press_point, Modifiers::ALT);
        harness.time += 1.0;
        harness.frame(vec![]);
        harness.frame(vec![Event::ModifiersChanged(mid_press)]);
        harness.frame(vec![Event::PointerMoved(release_point)]);
        release(&mut harness, release_point, mid_press);

        assert_eq!(harness.doc.buffer.to_string(), THREE_LINES);
        assert_eq!(
            cursor_state(&harness.doc),
            carets((0, 0), &[(1, 3), (2, 3), (2, 10)])
        );
    }

    #[test]
    fn alt_click_adds_a_cursor_and_keeps_the_caret_and_the_other_cursors() {
        let mut harness = harness(TEXT, false);
        click_at(&mut harness, 0, 1, Modifiers::NONE);

        click_at(&mut harness, 0, 8, Modifiers::ALT);
        click_at(&mut harness, 1, 2, Modifiers::ALT);

        assert_eq!(
            cursor_state(&harness.doc),
            carets((0, 1), &[(0, 8), (1, 2)])
        );
    }

    #[test]
    fn alt_click_on_a_link_adds_a_cursor_and_opens_nothing() {
        let mut harness = harness(LINK_LINE, true);

        let link = click_at(&mut harness, 0, 10, Modifiers::ALT);

        assert_eq!(link, None);
        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 10)]));
    }

    #[test]
    fn ctrl_alt_click_on_a_link_opens_nothing_and_acts_as_a_plain_click() {
        let ctrl_alt = Modifiers {
            alt: true,
            ..command_modifiers()
        };
        let mut plain = harness_with_a_secondary_at(LINK_LINE, true, 1);
        let mut with_ctrl_alt = harness_with_a_secondary_at(LINK_LINE, true, 1);

        let plain_link = click_at(&mut plain, 0, 10, Modifiers::NONE);
        let ctrl_alt_link = click_at(&mut with_ctrl_alt, 0, 10, ctrl_alt);

        assert_eq!(plain_link, None);
        assert_eq!(ctrl_alt_link, None);
        assert_eq!(cursor_state(&with_ctrl_alt.doc), cursor_state(&plain.doc));
        assert!(with_ctrl_alt.doc.secondary_cursors.is_empty());
    }

    #[test]
    fn alt_click_on_the_caret_adds_nothing() {
        let mut harness = harness(TEXT, false);
        click_at(&mut harness, 0, 5, Modifiers::NONE);

        click_at(&mut harness, 0, 5, Modifiers::ALT);

        assert_eq!(cursor_state(&harness.doc), carets((0, 5), &[]));
    }

    #[test]
    fn alt_click_on_a_secondary_cursor_adds_nothing() {
        let mut harness = harness(TEXT, false);

        click_at(&mut harness, 0, 5, Modifiers::ALT);
        click_at(&mut harness, 0, 5, Modifiers::ALT);

        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 5)]));
    }

    #[test]
    fn alt_click_inside_a_selection_adds_nothing() {
        let mut harness = harness(TEXT, false);
        click_at(&mut harness, 0, 0, Modifiers::NONE);
        click_at(&mut harness, 0, 7, Modifiers::SHIFT);

        click_at(&mut harness, 0, 3, Modifiers::ALT);

        assert!(harness.doc.secondary_cursors.is_empty());
        assert_eq!(
            harness.doc.cursor.selection_anchor,
            Some(Position::new(0, 0))
        );
        assert_eq!(harness.doc.cursor.position, Position::new(0, 7));
    }

    #[test]
    fn alt_click_past_the_end_of_the_text_puts_the_cursor_at_the_end() {
        let mut harness = harness("ab\ncd", false);

        click_at(&mut harness, 5, 10, Modifiers::ALT);

        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(1, 2)]));
    }

    #[test]
    fn alt_double_click_adds_one_cursor_and_selects_no_word() {
        let mut harness = harness(LINK_LINE, false);
        let pos = harness.point(0, 10);

        harness.double_click(pos, Modifiers::ALT);

        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 10)]));
    }

    #[test]
    fn alt_shift_click_acts_as_shift_click() {
        let mut shift = harness(LINK_LINE, false);
        let mut with_alt_shift = harness(LINK_LINE, false);
        click_at(&mut shift, 0, 1, Modifiers::NONE);
        click_at(&mut shift, 0, 20, Modifiers::ALT);
        click_at(&mut with_alt_shift, 0, 1, Modifiers::NONE);
        click_at(&mut with_alt_shift, 0, 20, Modifiers::ALT);

        click_at(&mut shift, 0, 10, Modifiers::SHIFT);
        click_at(&mut with_alt_shift, 0, 10, alt_shift());

        assert_eq!(cursor_state(&with_alt_shift.doc), cursor_state(&shift.doc));
        assert_eq!(
            cursor_state(&with_alt_shift.doc),
            (Position::new(0, 10), Some(Position::new(0, 1)), vec![])
        );
    }

    #[test]
    fn an_alt_drag_adds_one_cursor_at_the_press_point_and_selects_nothing() {
        let mut harness = harness(LINK_LINE, false);
        click_at(&mut harness, 0, 1, Modifiers::NONE);
        click_at(&mut harness, 0, 20, Modifiers::ALT);
        let press_point = harness.point(0, 3);
        let middle = harness.point(0, 8);
        let release_point = harness.point(0, 12);

        press_down(&mut harness, press_point, Modifiers::ALT);
        harness.frame(vec![Event::PointerMoved(middle)]);
        harness.frame(vec![Event::PointerMoved(release_point)]);
        release(&mut harness, release_point, Modifiers::ALT);

        assert_eq!(
            cursor_state(&harness.doc),
            carets((0, 1), &[(0, 20), (0, 3)])
        );
    }

    #[test]
    fn alt_click_in_the_gutter_changes_nothing() {
        let mut harness = harness_with_a_secondary_at(TEXT, false, 5);
        harness.line_numbers = true;
        harness.frame(vec![]);
        let pos = Pos2::new(harness.editor_rect.min.x + 4.0, harness.point(0, 0).y);

        harness.click(pos, Modifiers::ALT);

        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 5)]));
    }

    #[test]
    fn a_slow_alt_press_adds_a_cursor_at_the_press_point() {
        let mut plain = harness_with_a_secondary_at(LINK_LINE, false, 1);
        let mut with_alt = harness_with_a_secondary_at(LINK_LINE, false, 1);

        slow_press_with_a_frame_during_the_hold(&mut plain, Modifiers::NONE);
        slow_press_with_a_frame_during_the_hold(&mut with_alt, Modifiers::ALT);

        assert!(plain.doc.secondary_cursors.is_empty());
        assert_eq!(
            cursor_state(&with_alt.doc),
            carets((0, 0), &[(0, 1), (0, 10)])
        );
    }

    #[test]
    fn typing_after_alt_click_edits_every_cursor_and_undo_restores_them() {
        let mut harness = harness(LINK_LINE, false);
        click_at(&mut harness, 0, 4, Modifiers::ALT);
        let undoable_after_the_click = harness.doc.history.can_undo();

        harness.frame(vec![Event::Text("X".into())]);
        let typed = harness.doc.buffer.to_string();
        harness.doc.undo();

        assert!(!undoable_after_the_click);
        assert_eq!(typed, "Xsee Xhttps://example.com now");
        assert_eq!(harness.doc.buffer.to_string(), LINK_LINE);
        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 4)]));
        assert!(!harness.doc.history.can_undo());
    }

    #[test]
    fn a_slow_alt_press_with_no_frame_during_the_hold_adds_a_cursor() {
        let mut plain = harness_with_a_secondary_at(LINK_LINE, false, 1);
        let mut with_alt = harness_with_a_secondary_at(LINK_LINE, false, 1);

        slow_press_with_no_frame_during_the_hold(&mut plain, Modifiers::NONE);
        slow_press_with_no_frame_during_the_hold(&mut with_alt, Modifiers::ALT);

        assert_eq!(cursor_state(&plain.doc), carets((0, 0), &[(0, 1)]));
        assert_eq!(
            cursor_state(&with_alt.doc),
            carets((0, 0), &[(0, 1), (0, 10)])
        );
    }

    #[test]
    fn releasing_alt_mid_press_keeps_the_cursors_and_adds_at_the_press_point() {
        assert_a_modifier_change_mid_press_keeps_the_cursors(Modifiers::NONE);
    }

    #[test]
    fn pressing_shift_mid_press_keeps_the_cursors_and_adds_at_the_press_point() {
        assert_a_modifier_change_mid_press_keeps_the_cursors(alt_shift());
    }

    #[test]
    fn an_alt_press_that_turns_into_ctrl_over_a_link_opens_nothing() {
        let mut harness = harness(LINK_LINE, true);
        let pos = harness.point(0, 10);

        let pressed = press_down(&mut harness, pos, Modifiers::ALT);
        let swapped = harness.frame(vec![Event::ModifiersChanged(command_modifiers())]);
        let released = release(&mut harness, pos, command_modifiers());

        assert_eq!([pressed, swapped, released], [None, None, None]);
        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 10)]));
    }

    #[test]
    fn an_alt_press_whose_document_changes_before_the_release_adds_nothing() {
        let mut harness = harness(TEXT, false);
        let pos = harness.point(0, 3);
        let document_b = Document {
            buffer: TEXT.into(),
            ..Default::default()
        };

        press_down(&mut harness, pos, Modifiers::ALT);
        let document_a = mem::replace(&mut harness.doc, document_b);
        release(&mut harness, pos, Modifiers::ALT);
        let document_b = mem::replace(&mut harness.doc, document_a);
        harness.frame(vec![]);

        assert_eq!(cursor_state(&document_b), carets((0, 0), &[]));
        assert!(harness.doc.secondary_cursors.is_empty());
    }

    #[test]
    fn a_new_press_drops_an_alt_press_whose_release_never_arrived() {
        let mut harness = harness(TEXT, false);
        let alt_point = harness.point(0, 3);
        let plain_point = harness.point(0, 10);

        press_down(&mut harness, alt_point, Modifiers::ALT);
        harness.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        harness.frame(vec![Harness::press(plain_point, Modifiers::NONE, true)]);
        release(&mut harness, plain_point, Modifiers::NONE);

        assert_eq!(cursor_state(&harness.doc), carets((0, 10), &[]));
    }

    #[test]
    fn an_alt_press_released_while_the_editor_is_not_drawn_adds_nothing() {
        let mut harness = harness(TEXT, false);
        let pos = harness.point(0, 3);

        press_down(&mut harness, pos, Modifiers::ALT);
        harness.frame_without_editor(vec![Harness::press(pos, Modifiers::ALT, false)]);
        harness.frame(vec![]);

        assert!(harness.doc.secondary_cursors.is_empty());
    }

    #[test]
    fn an_alt_click_whose_press_and_release_share_a_frame_adds_a_cursor_and_keeps_the_others() {
        let mut plain = harness_with_a_secondary_at(LINK_LINE, false, 1);
        let mut with_alt = harness_with_a_secondary_at(LINK_LINE, false, 1);

        click_in_one_frame(&mut plain, Modifiers::NONE);
        click_in_one_frame(&mut with_alt, Modifiers::ALT);

        assert_eq!(cursor_state(&plain.doc), carets((0, 10), &[]));
        assert_eq!(
            cursor_state(&with_alt.doc),
            carets((0, 0), &[(0, 1), (0, 10)])
        );
    }

    #[test]
    fn an_alt_click_on_a_window_over_the_editor_adds_nothing() {
        let mut uncovered = harness_with_a_secondary_at(TEXT, false, 1);
        let mut covered = harness_with_a_secondary_at(TEXT, false, 1);
        covered.dialog = Some(Rect::from_center_size(
            covered.point(0, 10),
            egui::vec2(80.0, 40.0),
        ));
        covered.frame(vec![]);

        click_at(&mut uncovered, 0, 10, Modifiers::ALT);
        click_at(&mut covered, 0, 10, Modifiers::ALT);

        assert_eq!(
            cursor_state(&uncovered.doc),
            carets((0, 0), &[(0, 1), (0, 10)])
        );
        assert_eq!(cursor_state(&covered.doc), carets((0, 0), &[(0, 1)]));
    }

    #[test]
    fn an_alt_press_on_a_window_resize_edge_over_the_editor_adds_nothing() {
        let mut harness = harness_with_a_secondary_at(TEXT, false, 1);
        harness.window = Some(Rect::from_min_size(
            Pos2::new(300.0, 0.0),
            egui::vec2(200.0, 120.0),
        ));
        harness.frame(vec![]);
        harness.frame(vec![]);
        let before = harness.window_rect;
        let edge = Pos2::new(before.min.x - 1.5, before.center().y);
        let dragged_to = edge - egui::vec2(20.0, 0.0);

        press_down(&mut harness, edge, Modifiers::ALT);
        harness.frame(vec![Event::PointerMoved(dragged_to)]);
        release(&mut harness, dragged_to, Modifiers::ALT);

        assert!(harness.window_rect.min.x < before.min.x);
        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 1)]));
    }

    #[test]
    fn an_alt_press_batched_after_a_click_on_the_editor_does_not_reuse_the_click() {
        let mut harness = harness(TEXT, false);
        harness.dialog = Some(Rect::from_center_size(
            harness.point(0, 10),
            egui::vec2(80.0, 40.0),
        ));
        harness.frame(vec![]);
        let on_the_text = harness.point(0, 1);
        let on_the_dialog = harness.point(0, 10);

        press_down(&mut harness, on_the_text, Modifiers::NONE);
        harness.frame(vec![
            Harness::press(on_the_text, Modifiers::NONE, false),
            Event::ModifiersChanged(Modifiers::ALT),
            Harness::press(on_the_dialog, Modifiers::ALT, true),
        ]);
        release(&mut harness, on_the_dialog, Modifiers::ALT);

        assert!(harness.doc.secondary_cursors.is_empty());
    }

    #[test]
    fn an_alt_click_takes_the_focus_as_a_plain_click_does() {
        let mut plain = harness_without_auto_focus(TEXT);
        let mut with_alt = harness_without_auto_focus(TEXT);
        let pos = plain.point(0, 10);

        let plain_focus = focus_after_the_press_and_the_release(&mut plain, pos, Modifiers::NONE);
        let alt_focus = focus_after_the_press_and_the_release(&mut with_alt, pos, Modifiers::ALT);

        assert_eq!(plain_focus, [false, true]);
        assert_eq!(alt_focus, plain_focus);
    }

    #[test]
    fn an_alt_click_on_the_scrollbar_leaves_the_focus_alone() {
        let text = "line\n".repeat(60);
        let mut plain = harness_without_auto_focus(&text);
        let mut with_alt = harness_without_auto_focus(&text);
        let track = Pos2::new(
            plain.editor_rect.max.x - SCROLLBAR_WIDTH / 2.0,
            plain.point(2, 0).y,
        );

        let plain_focus = focus_after_the_press_and_the_release(&mut plain, track, Modifiers::NONE);
        let alt_focus = focus_after_the_press_and_the_release(&mut with_alt, track, Modifiers::ALT);

        assert_eq!(plain_focus, [false, false]);
        assert_eq!(alt_focus, plain_focus);
    }

    #[test]
    fn focus_a_dialog_takes_during_an_alt_press_stays_with_the_dialog() {
        let dialog = Rect::from_min_size(Pos2::new(600.0, 300.0), egui::vec2(100.0, 40.0));
        let mut plain = harness_without_auto_focus(TEXT);
        let mut with_alt = harness_without_auto_focus(TEXT);
        plain.dialog = Some(dialog);
        with_alt.dialog = Some(dialog);

        let plain_kept = dialog_focus_after_a_slow_press(&mut plain, Modifiers::NONE);
        let alt_kept = dialog_focus_after_a_slow_press(&mut with_alt, Modifiers::ALT);

        assert!(plain_kept);
        assert!(alt_kept);
    }

    #[test]
    fn an_alt_press_batched_after_the_release_of_a_slow_alt_press_keeps_every_cursor() {
        let mut harness = harness(TEXT, false);
        click_at(&mut harness, 0, 1, Modifiers::ALT);
        click_at(&mut harness, 1, 2, Modifiers::ALT);
        let first_press = harness.point(0, 8);
        let second_press = harness.point(1, 6);

        press_down(&mut harness, first_press, Modifiers::ALT);
        harness.time += 1.0;
        harness.frame(vec![]);
        harness.frame(vec![
            Harness::press(first_press, Modifiers::ALT, false),
            Harness::press(second_press, Modifiers::ALT, true),
        ]);
        release(&mut harness, second_press, Modifiers::ALT);

        assert_eq!(
            cursor_state(&harness.doc),
            carets((0, 0), &[(0, 1), (1, 2), (0, 8), (1, 6)])
        );
    }

    #[test]
    fn an_alt_double_click_in_one_frame_adds_one_cursor_and_selects_no_word() {
        let mut harness = harness(LINK_LINE, false);
        let pos = harness.point(0, 10);
        harness.frame(vec![
            Event::ModifiersChanged(Modifiers::ALT),
            Event::PointerMoved(pos),
        ]);

        harness.frame(vec![
            Harness::press(pos, Modifiers::ALT, true),
            Harness::press(pos, Modifiers::ALT, false),
            Harness::press(pos, Modifiers::ALT, true),
            Harness::press(pos, Modifiers::ALT, false),
        ]);
        harness.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);

        assert_eq!(cursor_state(&harness.doc), carets((0, 0), &[(0, 10)]));
    }
}
