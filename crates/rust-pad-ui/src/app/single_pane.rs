//! Single-pane rendering: the tab strip, the optional breadcrumb, and the
//! editor filling the central panel when split view is off.
//!
//! [`App::render_single_pane`] is the single-pane counterpart of
//! [`App::render_split_panes`](super::App::render_split_panes).

use eframe::egui;

use crate::editor::EditorWidget;

use super::App;

impl App {
    /// Renders the central panel content as one pane: the tab strip, the
    /// breadcrumb strip when it is enabled, and the active document's editor.
    pub(crate) fn render_single_pane(
        &mut self,
        ui: &mut egui::Ui,
        dialog_open: bool,
        modal_dialog_open: bool,
    ) {
        // Tab strip lives inside the editor column (to the right of
        // the activity bar and workspace panel), not across the full
        // window width. Tabs paint their own full-height chrome, so
        // the strip frame carries no inner margin.
        egui::Panel::top("tab_bar")
            .exact_size(crate::app::resolved_theme::TAB_STRIP_HEIGHT)
            .frame(egui::Frame::new().fill(self.theme_ctrl.chrome.chrome_bg))
            .show(ui, |ui| {
                self.show_tab_bar(ui);
            });

        if self.show_breadcrumb {
            egui::Panel::top("breadcrumb")
                .exact_size(crate::app::resolved_theme::BREADCRUMB_HEIGHT)
                .frame(
                    egui::Frame::new()
                        .fill(self.theme_ctrl.theme.bg_color)
                        .inner_margin(egui::Margin::symmetric(10, 0)),
                )
                .show(ui, |ui| {
                    self.show_breadcrumb_strip(ui);
                });
        }

        // When the sidebar owns keyboard input, suppress the editor's
        // per-frame `auto_focus` so it releases egui focus and arrow
        // keys reach the sidebar's tree navigation. A click in the
        // editor reclaims ownership below.
        let sidebar_kbd_active = self.workspace_sidebar.kbd_active;
        let (response, activated_link, right_clicked_link, shown_doc_id) = {
            let doc = self.tabs.active_doc_mut();
            let shown_doc_id = doc.id;
            let mut editor = EditorWidget::new(
                doc,
                &self.theme_ctrl.theme,
                Some(&self.theme_ctrl.syntax_highlighter),
            );
            editor.word_wrap = self.word_wrap;
            editor.show_special_chars = self.show_special_chars;
            editor.show_line_numbers = self.show_line_numbers;
            editor.clickable_links = self.clickable_links;
            editor.dialog_open = dialog_open;
            editor.modal_dialog_open = modal_dialog_open;
            editor.underline_links_under_modal = self.settings_open;
            editor.max_zoom_level = self.theme_ctrl.max_zoom_level;
            editor.bookmarks = Some(&self.bookmarks);
            editor.auto_focus = !sidebar_kbd_active;
            let response = editor.show(ui);
            (
                response,
                editor.activated_link.take(),
                editor.right_clicked_link.take(),
                shown_doc_id,
            )
        };
        #[cfg(test)]
        {
            self.test_single_pane_editor_rect = Some(response.rect);
        }
        if let Some(url) = activated_link {
            self.open_editor_link(&url);
        }

        self.editor_kbd_focus = response.has_focus();

        // A click in the editor returns keyboard ownership to it, so
        // sidebar arrow navigation stops and the editor receives keys.
        self.reclaim_kbd_on_editor_click(&response);

        if response.secondary_clicked() {
            self.context_menu_link = right_clicked_link.map(|link| (shown_doc_id, link));
        }
        response.context_menu(|ui| {
            self.show_editor_context_menu(ui, modal_dialog_open, shown_doc_id);
        });
    }
}
