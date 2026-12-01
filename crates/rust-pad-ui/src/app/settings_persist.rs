//! Building the saved settings from the live app, the periodic settings save,
//! the single-instance setting, which is saved the moment it changes, and the
//! notices about how the settings file loaded. Every save writes only the
//! settings this window changed since its last save, so one window never
//! writes back its stale copy of a setting another window changed.

use std::path::Path;

use rust_pad_config::{
    AppConfig, ConfigLoadReport, SettingsMovedAsideUnsaved, SettingsSaveOutcome,
};

use super::App;
use crate::problem_log::{info_problem, warn_problem};
use crate::single_instance::{self, InstanceRole, LockOutcome, WantingReason};

/// Records in Help > Problems what degraded while loading the settings file
/// at `config_path`, as `report` describes, with what the user can do.
pub(crate) fn report_config_load(config_path: &Path, report: &ConfigLoadReport) {
    let path = config_path.display();
    if let Some(read_error) = &report.read_error {
        warn_problem(&format!(
            "Settings file {path} could not be read ({read_error}). rust-pad is using the default \
             settings, left the file as it is, and won't save settings changes this session. Fix \
             access to the file (its permissions, or a program holding it open), then restart \
             rust-pad."
        ));
    } else if let Some(parse_error) = &report.parse_error {
        let kept = if report.save_blocked {
            "The file was left in place."
        } else {
            "The previous file was kept as a .bak backup."
        };
        warn_problem(&format!(
            "Settings file {path} could not be read and was reset to defaults ({parse_error}). \
             {kept}"
        ));
    }
    if let Some(previous) = &report.theme_reset {
        info_problem(&format!(
            "Theme '{previous}' from the settings file no longer exists; using System instead"
        ));
    }
    if report.save_blocked && report.read_error.is_none() {
        warn_problem(&format!(
            "Settings changes will NOT be saved this session, to protect the broken settings file \
             {path}, which was left in place. Fix or delete it, then restart rust-pad."
        ));
    }
}

/// Records in Help > Problems that the unparsable settings file at
/// `config_path` was moved to `backup`, and whether this window's settings
/// were then saved in its place.
fn report_moved_aside(config_path: &Path, backup: &Path, parse_error: &str, saved: bool) {
    let outcome = if saved {
        " and this window's settings were saved in its place."
    } else {
        "; this window's settings couldn't be saved in its place yet."
    };
    warn_problem(&format!(
        "Settings file {} could not be parsed ({parse_error}), so it was moved to {}{outcome}",
        config_path.display(),
        backup.display()
    ));
}

/// What this window last saved to the settings file, and whether saving is
/// failing.
#[derive(Debug, Default)]
pub(crate) struct SettingsSaveState {
    /// The settings this window last wrote, or took as saved when it loaded
    /// them. `None` makes the next write save every setting.
    last_saved: Option<AppConfig>,
    /// A write failed, and since then no write has succeeded and no check
    /// has found the settings already saved.
    failing: bool,
}

impl SettingsSaveState {
    /// The state of a window that just loaded its settings: `current` counts
    /// as saved, except the theme when the load reset an unknown theme name
    /// (`theme_reset`), so the reset theme reaches the file.
    pub(crate) fn after_load(current: AppConfig, theme_reset: Option<&str>) -> Self {
        let mut last_saved = current;
        if let Some(previous) = theme_reset {
            last_saved.current_theme = previous.to_string();
        }
        Self {
            last_saved: Some(last_saved),
            failing: false,
        }
    }
}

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
            // The flag decides whether the next launch reopens the workspace,
            // which only a window holding the workspace store can do.
            workspace_sidebar_visible: self.workspace_sidebar.visible
                && self.workspace_store.is_some(),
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
    /// blocked, the settings file couldn't be read or parsed at load. A launch
    /// that still finds it that way reads single instance as off
    /// ([`AppConfig::peek_single_instance`] returns `false` when the read or
    /// the parse fails), so turning off releases the lock without a save.
    /// Requests the reader still held are applied by this window. A closing
    /// window keeps its role.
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
    /// saved: saving is blocked for this session, or the save failed, which
    /// starts a failing streak.
    fn save_settings_now(&mut self) -> bool {
        if self.config_save_blocked {
            return false;
        }
        let config = self.current_config();
        match self.write_settings(config) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "Failed to save settings");
                self.settings_save.failing = true;
                false
            }
        }
    }

    /// Saves the settings when they changed since this window last saved
    /// them. The first failure of a streak is reported in Help > Problems;
    /// the save is tried again at the next call.
    pub(crate) fn maybe_save_settings(&mut self) {
        if self.config_save_blocked {
            return;
        }
        let config = self.current_config();
        if self.settings_save.last_saved.as_ref() == Some(&config) {
            // Nothing is waiting to be saved, so a later failure starts a new
            // streak and is reported.
            self.settings_save.failing = false;
            tracing::trace!("Settings save skipped: unchanged");
            return;
        }
        match self.write_settings(config) {
            Ok(()) => tracing::debug!("Settings saved"),
            Err(e) if self.settings_save.failing => {
                tracing::debug!(error = %format!("{e:#}"), "Settings save still failing");
            }
            Err(e) => {
                self.settings_save.failing = true;
                crate::problem_log::warn_problem(&format!(
                    "Couldn't save settings: {e:#}. Changes since the last save may be lost if \
                     rust-pad doesn't close normally."
                ));
            }
        }
    }

    /// Writes `config` to the settings file, saving only the settings that
    /// differ from what this window last saved and keeping the file's value
    /// for the rest. A success ends a failing streak and says so in
    /// Help > Problems. A save that moved an unparsable settings file aside
    /// reports it in Help > Problems, whether or not the save then succeeded.
    ///
    /// # Errors
    ///
    /// Returns the error from [`AppConfig::save_changes`]; nothing counts as
    /// saved then.
    pub(crate) fn write_settings(&mut self, config: AppConfig) -> anyhow::Result<()> {
        let outcome = match config
            .save_changes(self.settings_save.last_saved.as_ref(), &self.config_path)
        {
            Ok(outcome) => outcome,
            Err(e) => {
                if let Some(moved) = e.downcast_ref::<SettingsMovedAsideUnsaved>() {
                    report_moved_aside(&self.config_path, &moved.backup, &moved.parse_error, false);
                }
                return Err(e);
            }
        };
        self.settings_save.last_saved = Some(config);
        match outcome {
            SettingsSaveOutcome::Saved => {}
            SettingsSaveOutcome::MovedAside {
                backup,
                parse_error,
            } => report_moved_aside(&self.config_path, &backup, &parse_error, true),
        }
        if std::mem::take(&mut self.settings_save.failing) {
            info_problem("Settings are being saved again.");
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
