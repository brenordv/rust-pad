//! In-app settings dialog for configuring all application preferences.
//!
//! Provides a two-column interface: a left navigation sidebar and a right content panel.

use eframe::egui;
use rust_pad_config::RecentFilesCleanup;

use crate::app::chrome::{self, DialogOptions};
use crate::single_instance::InstanceRole;
use crate::tabs::DefaultLineEnding;

use super::App;

/// Which section of the settings dialog is currently visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Editor,
    FileDialogs,
    AutoSave,
    History,
    Workspace,
}

/// Fixed width for the navigation sidebar (in logical pixels).
const SIDEBAR_WIDTH: f32 = 130.0;
/// Minimum width for the right content panel (prevents window resize on tab switch).
const CONTENT_MIN_WIDTH: f32 = 500.0;
/// Minimum height for the settings window content area.
const CONTENT_MIN_HEIGHT: f32 = 420.0;

impl App {
    /// Renders the settings dialog window.
    ///
    /// Returns `true` if the dialog is open (for dialog gating).
    pub(crate) fn show_settings_dialog(&mut self, ctx: &egui::Context) -> bool {
        if !self.settings_open {
            return false;
        }

        let mut open = true;
        let chrome_theme = self.theme_ctrl.chrome.clone();
        let metrics = self.theme_ctrl.metrics.clone();
        chrome::show_dialog(
            ctx,
            "Settings",
            &mut open,
            &chrome_theme,
            &metrics,
            DialogOptions {
                resizable: true,
                default_width: 620.0,
                default_height: Some(420.0),
                center: true,
                ..Default::default()
            },
            |ui| {
                // Prevent the window from changing size when switching tabs.
                ui.set_min_size(egui::vec2(
                    SIDEBAR_WIDTH + CONTENT_MIN_WIDTH,
                    CONTENT_MIN_HEIGHT,
                ));
                let panel_height = ui.available_height();

                ui.horizontal_top(|ui| {
                    // ── Left navigation sidebar ──────────────────────
                    ui.allocate_ui_with_layout(
                        egui::vec2(SIDEBAR_WIDTH, panel_height),
                        egui::Layout::top_down_justified(egui::Align::LEFT),
                        |ui| {
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::General,
                                "General",
                            );
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::Editor,
                                "Editor",
                            );
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::FileDialogs,
                                "File Dialogs",
                            );
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::AutoSave,
                                "Auto-Save",
                            );
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::History,
                                "History",
                            );
                            ui.selectable_value(
                                &mut self.settings_tab,
                                SettingsTab::Workspace,
                                "Workspace",
                            );
                        },
                    );

                    ui.separator();

                    // ── Right content panel ──────────────────────────
                    // Explicit top-down layout prevents inheriting the
                    // horizontal direction from the parent.
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width().max(CONTENT_MIN_WIDTH), panel_height),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.set_min_width(CONTENT_MIN_WIDTH);
                            // Recess the text inputs on the white dialog surface so
                            // they read as fields on the light chrome themes.
                            chrome::use_input_fill(ui, &chrome_theme);
                            egui::ScrollArea::vertical().show(ui, |ui| match self.settings_tab {
                                SettingsTab::General => self.settings_general(ui, ctx),
                                SettingsTab::Editor => self.settings_editor(ui),
                                SettingsTab::FileDialogs => self.settings_file_dialogs(ui),
                                SettingsTab::AutoSave => self.settings_auto_save(ui),
                                SettingsTab::History => self.settings_history(ui),
                                SettingsTab::Workspace => self.settings_workspace(ui),
                            });
                        },
                    );
                });
            },
        );

        if !open {
            self.settings_open = false;
        }

        self.settings_open
    }

    fn settings_general(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.heading("General");
        ui.add_space(4.0);

        ui.checkbox(&mut self.restore_open_files, "Restore files on startup");
        ui.checkbox(
            &mut self.show_full_path_in_title,
            "Show full path in title bar",
        );
        self.settings_single_instance(ui);

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Theme");
        ui.add_space(4.0);

        let theme_names: Vec<String> = std::iter::once("System".to_string())
            .chain(
                self.theme_ctrl
                    .available_themes
                    .iter()
                    .map(|t| t.name.clone()),
            )
            .collect();

        let current_label = self.theme_ctrl.theme_mode.0.clone();
        egui::ComboBox::from_label("Theme")
            .selected_text(&current_label)
            .show_ui(ui, |ui| {
                let ctx_clone = ctx.clone();
                for name in &theme_names {
                    if ui
                        .selectable_value(&mut self.theme_ctrl.theme_mode.0, name.clone(), name)
                        .changed()
                    {
                        self.theme_ctrl.set_mode(
                            super::ThemeMode(self.theme_ctrl.theme_mode.0.clone()),
                            &ctx_clone,
                        );
                    }
                }
            });

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Font");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Font size:");
            ui.add(egui::DragValue::new(&mut self.theme_ctrl.theme.font_size).range(6.0..=72.0));
        });

        ui.horizontal(|ui| {
            ui.label("Max zoom level:");
            ui.add(egui::DragValue::new(&mut self.theme_ctrl.max_zoom_level).range(1.0..=50.0));
        });
    }

    /// The single-instance checkbox, with the reason underneath when the
    /// setting is on but this window doesn't open new launches.
    fn settings_single_instance(&mut self, ui: &mut egui::Ui) {
        let mut on = self.instance.saved_setting();
        let (enabled, note) = match &self.instance {
            InstanceRole::Standalone | InstanceRole::Accepting(_) => (true, None),
            InstanceRole::Wanting(reason) => (true, Some(reason.note())),
            InstanceRole::Closing(_) => (false, None),
        };
        let checkbox = egui::Checkbox::new(&mut on, "Open files from new launches in this window");
        if ui.add_enabled(enabled, checkbox).changed() {
            self.set_single_instance(on);
        }
        if let Some(note) = note {
            ui.label(egui::RichText::new(note).small().color(egui::Color32::GRAY));
        }
    }

    fn settings_editor(&mut self, ui: &mut egui::Ui) {
        ui.heading("Editor");
        ui.add_space(4.0);

        ui.checkbox(&mut self.word_wrap, "Word wrap");
        ui.checkbox(&mut self.show_special_chars, "Show special characters");
        ui.checkbox(&mut self.show_line_numbers, "Show line numbers");
        ui.checkbox(&mut self.clickable_links, "Clickable links");
        ui.label(
            egui::RichText::new(
                "Underlines http:// and https:// links. Ctrl+Click one to open it \
                 (Cmd+Click on macOS).",
            )
            .small()
            .color(egui::Color32::GRAY),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Default Extension");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Extension for new tabs:");
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.file_dialog.default_extension)
                    .desired_width(80.0),
            );
            if response.changed() {
                self.tabs.default_extension = self.file_dialog.default_extension.clone();
            }
        });
        ui.label(
            egui::RichText::new("Leave empty for no extension. Examples: txt, md, rs")
                .small()
                .color(egui::Color32::GRAY),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Default Line Ending");
        ui.add_space(4.0);

        let current = self.tabs.default_line_ending;
        egui::ComboBox::from_label("Line ending for new documents")
            .selected_text(match current {
                DefaultLineEnding::System => "System default",
                DefaultLineEnding::Unix => "Unix (LF)",
                DefaultLineEnding::Windows => "Windows (CRLF)",
            })
            .show_ui(ui, |ui| {
                for (value, label) in [
                    (DefaultLineEnding::System, "System default"),
                    (DefaultLineEnding::Unix, "Unix (LF)"),
                    (DefaultLineEnding::Windows, "Windows (CRLF)"),
                ] {
                    ui.selectable_value(&mut self.tabs.default_line_ending, value, label);
                }
            });
        ui.label(
            egui::RichText::new("Files opened from disk keep their detected line ending.")
                .small()
                .color(egui::Color32::GRAY),
        );
    }

    fn settings_file_dialogs(&mut self, ui: &mut egui::Ui) {
        ui.heading("File Dialogs");
        ui.add_space(4.0);

        ui.checkbox(
            &mut self.file_dialog.remember_last_folder,
            "Remember last used folder",
        );

        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.label("Default work folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.file_dialog.default_work_folder)
                    .desired_width(300.0),
            );
        });
        ui.label(
            egui::RichText::new("Leave empty to use the home directory")
                .small()
                .color(egui::Color32::GRAY),
        );
    }

    fn settings_auto_save(&mut self, ui: &mut egui::Ui) {
        ui.heading("Auto-Save");
        ui.add_space(4.0);

        ui.checkbox(
            &mut self.auto_save.enabled,
            "Enable auto-save for file-backed documents",
        );
        ui.label(
            egui::RichText::new("Only saves files that already exist on disk")
                .small()
                .color(egui::Color32::GRAY),
        );

        ui.add_space(8.0);

        ui.add_enabled_ui(self.auto_save.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("Save interval (seconds):");
                let mut interval = self.auto_save.interval_secs as f64;
                if ui
                    .add(egui::DragValue::new(&mut interval).range(5.0..=3600.0))
                    .changed()
                {
                    self.auto_save.interval_secs = (interval as u64).max(5);
                }
            });
        });
    }

    fn settings_history(&mut self, ui: &mut egui::Ui) {
        ui.heading("File Size Limit");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Maximum file size to open (MB):");
            let mut value = self
                .max_file_size_bytes
                .map_or(0.0, |b| b as f64 / (1024.0 * 1024.0));
            if ui
                .add(egui::DragValue::new(&mut value).range(0.0..=10_240.0))
                .changed()
            {
                let mb = value as u64;
                self.max_file_size_bytes = if mb == 0 {
                    None
                } else {
                    Some(mb * 1024 * 1024)
                };
            }
        });
        ui.label(
            egui::RichText::new("0 = no limit. Files exceeding this limit cannot be opened.")
                .small()
                .color(egui::Color32::GRAY),
        );

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("Maximum size to copy to clipboard (MB):");
            let mut value = self
                .copy_contents_max_bytes
                .map_or(0.0, |b| b as f64 / (1024.0 * 1024.0));
            if ui
                .add(egui::DragValue::new(&mut value).range(0.0..=10_240.0))
                .changed()
            {
                let mb = value as u64;
                self.copy_contents_max_bytes = if mb == 0 {
                    None
                } else {
                    Some(mb * 1024 * 1024)
                };
            }
        });
        ui.label(
            egui::RichText::new(
                "0 = no limit. Files larger than this cannot be copied to the clipboard. \
                 This is separate from the editor open limit above.",
            )
            .small()
            .color(egui::Color32::GRAY),
        );

        ui.add_space(6.0);

        ui.horizontal(|ui| {
            ui.label("Warn before copying file contents larger than (MB):");
            let mut value = self.copy_contents_warning_bytes as f64 / (1024.0 * 1024.0);
            if ui
                .add(egui::DragValue::new(&mut value).range(0.0..=10_240.0))
                .changed()
            {
                let mb = value as u64;
                self.copy_contents_warning_bytes = mb.saturating_mul(1024 * 1024);
            }
        });
        ui.label(
            egui::RichText::new(
                "0 = always prompt. Files above the copy-to-clipboard maximum are refused \
                 outright, regardless of this threshold.",
            )
            .small()
            .color(egui::Color32::GRAY),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Session Restore");
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.label("Max unsaved content to restore (KB):");
            let mut value = self.session_content_max_kb as f64;
            if ui
                .add(egui::DragValue::new(&mut value).range(0.0..=102_400.0))
                .changed()
            {
                self.session_content_max_kb = value as usize;
            }
        });
        ui.label(
            egui::RichText::new("0 = unlimited. Tabs exceeding this limit will be restored empty.")
                .small()
                .color(egui::Color32::GRAY),
        );

        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);

        ui.heading("Recent Files");
        ui.add_space(4.0);

        ui.checkbox(
            &mut self.recent_files.enabled,
            "Enable recent files history",
        );

        ui.add_space(8.0);

        ui.add_enabled_ui(self.recent_files.enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("Max files to show:");
                let mut count = self.recent_files.max_count as f64;
                if ui
                    .add(egui::DragValue::new(&mut count).range(1.0..=50.0))
                    .changed()
                {
                    self.recent_files.max_count = (count as usize).clamp(1, 50);
                    self.recent_files
                        .files
                        .truncate(self.recent_files.max_count);
                }
            });

            ui.add_space(8.0);

            ui.horizontal(|ui| {
                ui.label("Remove unavailable files:");
                egui::ComboBox::from_id_salt("recent_files_cleanup")
                    .selected_text(match self.recent_files.cleanup {
                        RecentFilesCleanup::OnStartup => "On Startup",
                        RecentFilesCleanup::OnMenuOpen => "When Menu Opens",
                        RecentFilesCleanup::Both => "Both",
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.recent_files.cleanup,
                            RecentFilesCleanup::OnStartup,
                            "On Startup",
                        );
                        ui.selectable_value(
                            &mut self.recent_files.cleanup,
                            RecentFilesCleanup::OnMenuOpen,
                            "When Menu Opens",
                        );
                        ui.selectable_value(
                            &mut self.recent_files.cleanup,
                            RecentFilesCleanup::Both,
                            "Both",
                        );
                    });
            });

            ui.add_space(8.0);

            if ui.button("Clear Recent Files List Now").clicked() {
                self.recent_files.files.clear();
            }
        });
    }

    fn settings_workspace(&mut self, ui: &mut egui::Ui) {
        ui.heading("Workspace");
        ui.add_space(4.0);

        if ui
            .checkbox(
                &mut self.workspace_sidebar.show_hidden,
                "Show hidden files and folders",
            )
            .changed()
        {
            self.rescan_workspace_tree();
        }
        ui.label(
            egui::RichText::new(
                "When enabled, files and folders starting with '.' are visible in the workspace tree.",
            )
            .small()
            .color(egui::Color32::GRAY),
        );
    }
}
