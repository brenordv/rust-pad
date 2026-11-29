//! Building the saved settings from the live app, and the single-instance
//! setting, which is saved the moment it changes.

use rust_pad_config::AppConfig;

use super::App;
use crate::single_instance::{self, InstanceRole, LockOutcome, WantingReason};

impl App {
    /// The settings to save, read from the live app state.
    ///
    /// `single_instance` comes from the window's role, so it is off only in
    /// `Standalone`.
    pub(crate) fn current_config(&self) -> AppConfig {
        AppConfig {
            current_theme: self.theme_ctrl.theme_mode.0.clone(),
            current_zoom_level: self.theme_ctrl.default_zoom_level,
            max_zoom_level: self.theme_ctrl.max_zoom_level,
            word_wrap: self.word_wrap,
            show_special_chars: self.show_special_chars,
            show_line_numbers: self.show_line_numbers,
            clickable_links: self.clickable_links,
            show_breadcrumb: self.show_breadcrumb,
            restore_open_files: self.restore_open_files,
            show_full_path_in_title: self.show_full_path_in_title,
            font_size: self.theme_ctrl.theme.font_size,
            default_extension: self.file_dialog.default_extension.clone(),
            default_line_ending: self.tabs.default_line_ending.as_config_str().to_string(),
            remember_last_folder: self.file_dialog.remember_last_folder,
            default_work_folder: self.file_dialog.default_work_folder.clone(),
            last_used_folder: self
                .file_dialog
                .last_used_folder
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            auto_save_enabled: self.auto_save.enabled,
            auto_save_interval_secs: self.auto_save.interval_secs,
            recent_files_enabled: self.recent_files.enabled,
            recent_files_max_count: self.recent_files.max_count,
            recent_files_cleanup: self.recent_files.cleanup,
            recent_files: self.recent_files.to_config_strings(),
            max_file_size_mb: self.max_file_size_bytes.map_or(0, |b| b / (1024 * 1024)),
            copy_contents_warning_mb: self.copy_contents_warning_bytes / (1024 * 1024),
            copy_contents_max_mb: self
                .copy_contents_max_bytes
                .map_or(0, |b| b / (1024 * 1024)),
            session_content_max_kb: self.session_content_max_kb,
            print_show_line_numbers: self.print_show_line_numbers,
            sync_scroll_enabled: self.sync_scroll_enabled,
            sync_scroll_horizontal: self.sync_scroll_horizontal,
            workspace_sidebar_visible: self.workspace_sidebar.visible,
            workspace_sidebar_width: self.workspace_sidebar.width,
            show_hidden_files: self.workspace_sidebar.show_hidden,
            single_instance: self.instance.saved_setting(),
            window_geometry: self.exit_window_geometry(),
            themes: self.theme_ctrl.available_themes.clone(),
        }
    }

    /// Turns single instance on or off for this window and saves the
    /// settings right away, so the next launch sees the change.
    ///
    /// Turning it on sets the new role before saving, so a launch that reads
    /// "on" finds the lock already held. Turning it off saves before releasing
    /// the lock, so a launch that takes the lock next reads "off"; when that
    /// save fails, the setting stays on and the lock is kept. While saving is
    /// blocked, the settings file can't be parsed and every launch reads it as
    /// off, so turning off releases the lock without a save. Requests the
    /// reader still held are applied by this window. A closing window keeps
    /// its role.
    pub(crate) fn set_single_instance(&mut self, on: bool) {
        match (&self.instance, on) {
            (InstanceRole::Closing(_), _)
            | (InstanceRole::Standalone, false)
            | (InstanceRole::Accepting(_) | InstanceRole::Wanting(_), true) => {}
            (InstanceRole::Standalone, true) => {
                self.instance = self.single_instance_role();
                if !self.save_settings_now() {
                    crate::problem_log::log_problem(
                        "Couldn't save the single-instance setting, so new launches won't see \
                         the change.",
                    );
                }
            }
            (InstanceRole::Accepting(_) | InstanceRole::Wanting(_), false) => {
                let previous = std::mem::take(&mut self.instance);
                if !self.config_save_blocked && !self.save_settings_now() {
                    self.instance = previous;
                    crate::problem_log::log_problem(
                        "Couldn't save the single-instance setting, so it stays on.",
                    );
                    return;
                }
                if let InstanceRole::Accepting(guard) = previous {
                    let (_lock, undelivered) = guard.shutdown();
                    self.pending_requests.extend(undelivered);
                }
            }
        }
    }

    /// The role this window gets when single instance is turned on.
    fn single_instance_role(&self) -> InstanceRole {
        let Some(dir) = self.instance_dir.as_deref() else {
            return InstanceRole::Wanting(WantingReason::Unsupported);
        };
        match single_instance::try_acquire(dir) {
            LockOutcome::Acquired(lock) => single_instance::start_accepting(lock, dir),
            LockOutcome::Held => InstanceRole::Wanting(WantingReason::HeldByAnotherWindow),
            LockOutcome::Unavailable(e) => {
                tracing::warn!(
                    dir = %dir.display(),
                    error = %format!("{e:#}"),
                    "Single-instance lock unavailable"
                );
                InstanceRole::Wanting(WantingReason::LockFailed(format!("{e:#}")))
            }
        }
    }

    /// Saves the current settings now. Returns `false` when they weren't
    /// saved: saving is blocked for this session, or the save failed.
    fn save_settings_now(&self) -> bool {
        if self.config_save_blocked {
            return false;
        }
        match self.current_config().save(&self.config_path) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "Failed to save settings");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests;
