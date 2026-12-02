//! Global keyboard shortcut handling.
//!
//! Processes key events and maps them to application actions such as
//! file operations, clipboard, zoom, tabs, search, and editing.

use eframe::egui;

use super::{App, DialogState};

impl App {
    /// Returns true if a modal (blocking) dialog is open.
    ///
    /// Find/Replace is excluded: it is non-modal and allows editing
    /// in the editor when it doesn't have focus.
    ///
    /// External-change prompts (file changed or gone) only count as modal for
    /// the active tab. A flagged inactive tab does not block shortcuts; the
    /// prompt appears the next frame after the user switches to it.
    pub(crate) fn is_modal_dialog_open(&self) -> bool {
        self.go_to_line.visible
            || self.settings_open
            || self.about_open
            || self.problems_open
            || !matches!(self.dialog_state, DialogState::None)
            || self.io_activity.dialog_open
            || self
                .tabs
                .documents
                .get(self.tabs.active)
                .is_some_and(|d| d.external_change.is_some())
    }

    /// Returns true if any dialog is currently open (modal or non-modal).
    pub(crate) fn is_dialog_open(&self) -> bool {
        self.find_replace.visible || self.is_modal_dialog_open()
    }

    /// Handles global keyboard shortcuts.
    pub(crate) fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        // Collect key events and semantic clipboard events.
        // When a widget has focus, egui converts Ctrl+C/V/X into Event::Copy/Paste/Cut
        // instead of raw Key events, so we must detect both forms.
        let (ctrl, shift, alt, keys, has_copy, has_cut, has_paste) = ctx.input(|i| {
            let ctrl = i.modifiers.ctrl || i.modifiers.command;
            let shift = i.modifiers.shift;
            let alt = i.modifiers.alt;
            let mut has_copy = false;
            let mut has_cut = false;
            let mut has_paste = false;
            let keys: Vec<egui::Key> = i
                .events
                .iter()
                .filter_map(|e| match e {
                    // Ctrl+S and its variants act once per press: a held key
                    // must not save again, or answer a missing-file question
                    // and then save over the file that came back.
                    egui::Event::Key {
                        key: egui::Key::S,
                        repeat: true,
                        ..
                    } => None,
                    egui::Event::Key {
                        key, pressed: true, ..
                    } => Some(*key),
                    egui::Event::Copy => {
                        has_copy = true;
                        None
                    }
                    egui::Event::Cut => {
                        has_cut = true;
                        None
                    }
                    egui::Event::Paste(ref _text) => {
                        has_paste = true;
                        None
                    }
                    _ => None,
                })
                .collect();
            (ctrl, shift, alt, keys, has_copy, has_cut, has_paste)
        });

        // Handle semantic clipboard events (from focused widget).
        // Suppressed when a modal dialog is open, when the Find/Replace
        // dialog has focus, or when any inline workspace text field is
        // active (rename workspace, create file/folder, rename entry);
        // otherwise Ctrl+A/V/C/X/Z/Y in those fields would also affect
        // the editor.
        let inline_field_active = self.workspace_sidebar.rename_buffer.is_some()
            || self.workspace_sidebar.new_entry.is_some()
            || self.workspace_sidebar.rename_entry.is_some();
        let suppress_editor_input =
            self.is_modal_dialog_open() || self.find_replace.has_focus || inline_field_active;

        // On macOS egui's TextEdit only paste-handles `Cmd+V`. When
        // an inline workspace field is focused and the user pressed Ctrl-only
        // (not Cmd), synthesize a Paste event so the focused TextEdit reads
        // it natively. Sanitize the pasted text: filenames are single-segment
        // text; strip CR/LF/NUL and reject the paste entirely if the result is
        // not a valid simple name.
        let ctrl_only = ctx.input(|i| i.modifiers.ctrl && !i.modifiers.mac_cmd);
        if inline_field_active && ctrl_only && keys.contains(&egui::Key::V) {
            self.inject_inline_paste(ctx);
        }

        if !suppress_editor_input {
            if has_copy {
                self.copy();
            }
            if has_cut {
                self.cut();
            }
            if has_paste {
                self.paste();
            }
        }

        for key in &keys {
            // View / split shortcuts (Ctrl+Alt+...) run FIRST. Otherwise
            // Ctrl+Alt+V/H/S are stolen by the file/search/edit handlers
            // below, which only check `ctrl` and would interpret them as
            // Save / Find / Paste.
            if self.handle_view_shortcut(*key, ctrl, alt) {
                continue;
            }
            // Always-active shortcuts first, then editor-only shortcuts.
            if self.handle_file_shortcut(*key, ctrl, shift) {
                continue;
            }
            if self.handle_search_shortcut(*key, ctrl) {
                continue;
            }
            if self.handle_find_nav_shortcut(*key, shift) {
                continue;
            }
            if self.handle_zoom_shortcut(*key, ctrl) {
                continue;
            }
            if self.handle_tab_shortcut(*key, ctrl, shift) {
                continue;
            }
            if self.handle_escape_shortcut(*key) {
                continue;
            }

            // Editor-only shortcuts are suppressed when a modal dialog is
            // open, or when the Find/Replace dialog has focus (so that
            // e.g. Ctrl+Z undoes in the dialog's text field, not the editor).
            if suppress_editor_input {
                continue;
            }
            if self.handle_edit_shortcut(*key, ctrl) {
                continue;
            }
            if self.handle_case_cycle_shortcut(*key, ctrl, shift) {
                continue;
            }
            if self.handle_bookmark_shortcut(*key, ctrl, shift) {
                continue;
            }
            self.handle_multicursor_and_line_shortcut(*key, alt, shift);
        }
    }

    /// File operation shortcuts (Ctrl+N, Ctrl+O, Ctrl+S, Ctrl+Shift+S, Ctrl+P, Ctrl+W, Ctrl+B).
    /// Returns `true` if the key was consumed.
    fn handle_file_shortcut(&mut self, key: egui::Key, ctrl: bool, shift: bool) -> bool {
        if !ctrl {
            return false;
        }
        match key {
            egui::Key::N => self.new_tab(),
            egui::Key::O => self.open_file_dialog(),
            egui::Key::S if shift => self.save_as_dialog(),
            egui::Key::S => self.save_active(),
            egui::Key::P => {
                if self.can_print_active() {
                    self.request_print();
                }
            }
            egui::Key::W => {
                let active = self.tabs.active;
                self.request_close_tab(active);
            }
            egui::Key::B => {
                // Toggle workspace sidebar visibility (only if a workspace is open)
                if self.workspace_sidebar.workspace_id.is_some() {
                    self.workspace_sidebar.visible = !self.workspace_sidebar.visible;
                }
            }
            _ => return false,
        }
        true
    }

    /// Search dialog shortcuts (Ctrl+F, Ctrl+H, Ctrl+G).
    /// Returns `true` if the key was consumed.
    fn handle_search_shortcut(&mut self, key: egui::Key, ctrl: bool) -> bool {
        if !ctrl {
            return false;
        }
        match key {
            egui::Key::F | egui::Key::H => {
                let selected = self
                    .tabs
                    .active_doc()
                    .selected_text()
                    .filter(|s| !s.contains('\n'));
                self.find_replace.open_with_text(selected);
            }
            egui::Key::G => self.go_to_line.open(),
            _ => return false,
        }
        true
    }

    /// Find-navigation shortcuts (F3 = next match, Shift+F3 = previous) from the
    /// main window. Works while the Find & Replace window is open, and also when
    /// it is closed as long as a search term is remembered, so the last search
    /// repeats without reopening the dialog. When the separate dialog window is
    /// focused, its own closure handles F3 instead. Returns `true` if the key
    /// was consumed.
    pub(crate) fn handle_find_nav_shortcut(&mut self, key: egui::Key, shift: bool) -> bool {
        let Some(action) = crate::dialogs::find_hotkey_action(key, shift) else {
            return false;
        };
        if !self.find_replace.visible {
            // Nothing to repeat until the user has entered a query.
            if self.find_replace.find_text.trim().is_empty() {
                return false;
            }
            // `show()` mirrors the find field into `options.query` only while the
            // dialog is open, so refresh it here for the closed-dialog case.
            self.find_replace.options.query = self.find_replace.find_text.clone();
        }
        tracing::debug!(
            ?action,
            visible = self.find_replace.visible,
            handler = "global",
            "find nav"
        );
        self.handle_search_action(action);
        true
    }

    /// Zoom shortcuts (Ctrl+Plus, Ctrl+Minus, Ctrl+0).
    /// Returns `true` if the key was consumed.
    fn handle_zoom_shortcut(&mut self, key: egui::Key, ctrl: bool) -> bool {
        if !ctrl {
            return false;
        }
        let max = self.theme_ctrl.max_zoom_level;
        let doc = self.tabs.active_doc_mut();
        match key {
            egui::Key::Plus => doc.zoom_level = (doc.zoom_level + 0.1).min(max),
            egui::Key::Minus => doc.zoom_level = (doc.zoom_level - 0.1).max(0.5),
            egui::Key::Num0 => doc.zoom_level = 1.0,
            _ => return false,
        }
        true
    }

    /// View / split shortcuts (Ctrl+Alt+V, Ctrl+Alt+H, Ctrl+Alt+S).
    /// Returns `true` if the key was consumed.
    fn handle_view_shortcut(&mut self, key: egui::Key, ctrl: bool, alt: bool) -> bool {
        if !ctrl || !alt {
            return false;
        }
        match key {
            egui::Key::V => self.toggle_split_vertical(),
            egui::Key::H => self.toggle_split_horizontal(),
            // Sync scroll only takes effect while split view is active,
            // matching the menu entry's enabled state.
            egui::Key::S => {
                if self.is_split() {
                    self.toggle_sync_scroll();
                }
            }
            _ => return false,
        }
        true
    }

    /// Tab switching shortcuts (Ctrl+Tab, Ctrl+Shift+Tab).
    /// Returns `true` if the key was consumed.
    fn handle_tab_shortcut(&mut self, key: egui::Key, ctrl: bool, shift: bool) -> bool {
        if key != egui::Key::Tab || !ctrl {
            return false;
        }
        if shift {
            let count = self.tabs.tab_count();
            let prev = (self.tabs.active + count - 1) % count;
            self.tabs.switch_to(prev);
        } else {
            let next = (self.tabs.active + 1) % self.tabs.tab_count();
            self.tabs.switch_to(next);
        }
        true
    }

    /// Escape key: closes the topmost dialog, or clears multi-cursor if none are open.
    /// Dialogs are dismissed one per keypress in priority order (most-modal first).
    /// Returns `true` if the key was consumed.
    pub(crate) fn handle_escape_shortcut(&mut self, key: egui::Key) -> bool {
        if key != egui::Key::Escape {
            return false;
        }

        // 1. DialogState-based modals (highest priority)
        match self.dialog_state {
            DialogState::None => {}
            _ => {
                self.dialog_state = DialogState::None;
                return true;
            }
        }

        // 2. Settings dialog
        if self.settings_open {
            self.settings_open = false;
            return true;
        }

        // 3. About dialog
        if self.about_open {
            self.about_open = false;
            return true;
        }

        // 3b. Problems dialog
        if self.problems_open {
            self.problems_open = false;
            return true;
        }

        // 4. Find/Replace
        if self.find_replace.visible {
            self.find_replace.close();
            return true;
        }

        // 5. Go to Line
        if self.go_to_line.visible {
            self.go_to_line.visible = false;
            return true;
        }

        // 6. No dialog open: clear secondary cursors
        self.tabs.active_doc_mut().clear_secondary_cursors();
        true
    }

    /// Edit shortcuts (Ctrl+Z, Ctrl+Y, Ctrl+X, Ctrl+C, Ctrl+V, Ctrl+A,
    /// Ctrl+D = Duplicate Line).
    /// Returns `true` if the key was consumed.
    fn handle_edit_shortcut(&mut self, key: egui::Key, ctrl: bool) -> bool {
        if !ctrl {
            return false;
        }
        match key {
            egui::Key::Z => self.tabs.active_doc_mut().undo(),
            egui::Key::Y => self.tabs.active_doc_mut().redo(),
            egui::Key::X => self.cut(),
            egui::Key::C => self.copy(),
            egui::Key::V => self.paste(),
            egui::Key::A => {
                let doc = self.tabs.active_doc_mut();
                doc.cursor.select_all(&doc.buffer);
                doc.clear_secondary_cursors();
            }
            egui::Key::D => self.duplicate_current_line(),
            _ => return false,
        }
        true
    }

    /// Case-cycle shortcut (Ctrl+Shift+U): cycles the selection's case
    /// UPPER -> lower -> Title Case. Returns `true` if the key was consumed.
    fn handle_case_cycle_shortcut(&mut self, key: egui::Key, ctrl: bool, shift: bool) -> bool {
        if ctrl && shift && key == egui::Key::U {
            self.cycle_selection_case();
            true
        } else {
            false
        }
    }

    /// Bookmark shortcuts (F2, Ctrl+F2, Shift+F2).
    /// Returns `true` if the key was consumed.
    fn handle_bookmark_shortcut(&mut self, key: egui::Key, ctrl: bool, shift: bool) -> bool {
        if key != egui::Key::F2 {
            return false;
        }
        if ctrl {
            let line = self.tabs.active_doc().cursor.position.line;
            self.bookmarks.toggle(line);
        } else if shift {
            self.goto_prev_bookmark();
        } else {
            self.goto_next_bookmark();
        }
        true
    }

    /// Multi-cursor and line movement shortcuts (Alt+Shift+Period, Alt+Shift+Arrow, Alt+Arrow).
    fn handle_multicursor_and_line_shortcut(&mut self, key: egui::Key, alt: bool, shift: bool) {
        if !alt {
            return;
        }
        if shift {
            match key {
                egui::Key::Period => self.select_next_occurrence(),
                egui::Key::ArrowUp => self.add_cursor_above(),
                egui::Key::ArrowDown => self.add_cursor_below(),
                _ => {}
            }
        } else {
            // Line movement (only when shift is NOT held, to avoid conflict)
            match key {
                egui::Key::ArrowUp => self.move_current_line_up(),
                egui::Key::ArrowDown => self.move_current_line_down(),
                _ => {}
            }
        }
    }
}
