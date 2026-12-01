/// Application configuration: load, save, merge, and sanitize.
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::theme::{all_builtin_themes, ThemeDefinition};

/// Default for [`AppConfig::max_zoom_level`].
const DEFAULT_MAX_ZOOM_LEVEL: f32 = 15.0;

/// When to remove dead (non-existent) files from the recent files list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RecentFilesCleanup {
    #[default]
    OnStartup,
    OnMenuOpen,
    Both,
}

/// Persisted window geometry, saved with the settings and restored at startup.
///
/// The monitor size at save time is recorded so the restore path can tell
/// whether the saved position still lands on a visible screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    /// Outer window position; negative values are legitimate on multi-monitor
    /// setups and must not be clamped away.
    pub x: f32,
    pub y: f32,
    pub inner_w: f32,
    pub inner_h: f32,
    pub maximized: bool,
    pub monitor_w: f32,
    pub monitor_h: f32,
}

/// Height of the band along a window's top edge that must be visible for a
/// saved position to be restored (the strip the user can grab to move the
/// window back).
pub const TITLE_STRIP_HEIGHT: f32 = 30.0;

/// Smallest window size ever restored, regardless of what the config says.
pub const MIN_RESTORED_INNER: (f32, f32) = (800.0, 600.0);

impl WindowGeometry {
    /// Returns `true` when every field is finite and sizes are positive,
    /// the precondition for using this geometry at restore time.
    pub fn is_plausible(&self) -> bool {
        let finite = [
            self.x,
            self.y,
            self.inner_w,
            self.inner_h,
            self.monitor_w,
            self.monitor_h,
        ]
        .iter()
        .all(|v| v.is_finite());
        finite
            && self.inner_w > 0.0
            && self.inner_h > 0.0
            && self.monitor_w > 0.0
            && self.monitor_h > 0.0
    }

    /// The inner size to restore: clamped at both ends to
    /// [`MIN_RESTORED_INNER`] ..= the saved monitor size (hand-edited JSON
    /// can carry absurd values in either direction). The `bool` reports
    /// whether clamping changed anything, so the caller can `warn!`.
    pub fn restore_inner_size(&self) -> (f32, f32, bool) {
        let (min_w, min_h) = MIN_RESTORED_INNER;
        // A monitor smaller than the minimum still gets the minimum: a
        // too-large window beats an unusably small one.
        let w = self.inner_w.clamp(min_w, self.monitor_w.max(min_w));
        let h = self.inner_h.clamp(min_h, self.monitor_h.max(min_h));
        let clamped =
            (w - self.inner_w).abs() > f32::EPSILON || (h - self.inner_h).abs() > f32::EPSILON;
        (w, h, clamped)
    }

    /// The outer position to restore, or `None` when the saved title-bar
    /// strip does not intersect the monitor recorded at save time.
    ///
    /// Negative coordinates are legitimate multi-monitor positions and are
    /// never zero-clamped; the visibility test against the recorded monitor
    /// is the only gate. The strip is the top edge band of the window rect,
    /// so a window whose bottom pixel peeks onto the screen does not pass.
    pub fn restore_position(&self) -> Option<(f32, f32)> {
        let strip_left = self.x;
        let strip_right = self.x + self.inner_w;
        let strip_top = self.y;
        let strip_bottom = self.y + TITLE_STRIP_HEIGHT;
        let visible = strip_left < self.monitor_w
            && strip_right > 0.0
            && strip_top < self.monitor_h
            && strip_bottom > 0.0;
        visible.then_some((self.x, self.y))
    }
}

/// What degraded while loading the config, so the UI layer can tell the user
/// instead of silently running on defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigLoadReport {
    /// The config file was read but couldn't be parsed; carries the error text.
    pub parse_error: Option<String>,
    /// The config file exists but couldn't be read (a permission or sharing
    /// error); carries the error text. It was left in place, the defaults are
    /// in use, and `save_blocked` is set. Never set together with
    /// `parse_error`.
    pub read_error: Option<String>,
    /// The config file was left in place, unreadable, or unparsable and not
    /// moved aside (the move failed or the settings lock couldn't be taken).
    /// This session runs on defaults, so it must not save: its settings would
    /// replace the file's.
    pub save_blocked: bool,
    /// A `current_theme` value that was reset to "System" by sanitize.
    pub theme_reset: Option<String>,
}

impl ConfigLoadReport {
    /// The report for a config file that was read but couldn't be parsed.
    fn unparsable(error: &serde_json::Error, save_blocked: bool) -> Self {
        Self {
            parse_error: Some(format!("parse failed: {error}")),
            save_blocked,
            ..Self::default()
        }
    }

    /// The report for a config file that couldn't be read and was left in
    /// place.
    fn unreadable(error: &io::Error) -> Self {
        Self {
            read_error: Some(error.to_string()),
            save_blocked: true,
            ..Self::default()
        }
    }
}

/// What a settings save did with the settings file it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsSaveOutcome {
    /// The settings were saved.
    Saved,
    /// The settings file couldn't be parsed, so it was moved to `backup` and
    /// the settings were saved whole in its place. `parse_error` is the
    /// parser's message.
    MovedAside {
        backup: PathBuf,
        parse_error: String,
    },
}

/// Context on a failed settings save: the settings file couldn't be parsed
/// and was moved to `backup`, then writing the settings failed, so no
/// settings file exists. Found with `anyhow::Error::downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsMovedAsideUnsaved {
    /// Where the unparsable settings file was moved.
    pub backup: PathBuf,
    /// The parser's message for the unparsable settings file.
    pub parse_error: String,
}

impl fmt::Display for SettingsMovedAsideUnsaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "The unparsable settings file was moved to {}, but the settings couldn't be written",
            self.backup.display()
        )
    }
}

/// What reading the settings file found.
enum SettingsFileRead {
    /// No file at the path, or a parent of the path is a file.
    Missing,
    /// The file exists but couldn't be read. Such a file is never moved
    /// aside: its content is unknown.
    Unreadable(io::Error),
    /// The file was read but isn't valid settings JSON (invalid UTF-8
    /// included).
    Unparsable(serde_json::Error),
    /// The file's settings as parsed, not yet normalized. Boxed because
    /// `AppConfig` is much larger than the other variants.
    Parsed(Box<AppConfig>),
}

/// Reads and parses the settings file at `path`.
fn read_settings_file(path: &Path) -> SettingsFileRead {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            return match e.kind() {
                // A path under a regular file fails `NotFound` on Windows and
                // `NotADirectory` on Unix; either way there is no settings file.
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => SettingsFileRead::Missing,
                _ => SettingsFileRead::Unreadable(e),
            };
        }
    };
    match serde_json::from_slice::<AppConfig>(&bytes) {
        Ok(config) => SettingsFileRead::Parsed(Box::new(config)),
        Err(e) => SettingsFileRead::Unparsable(e),
    }
}

/// The settings file at a path with changed settings merged over it, or why
/// there is nothing to merge over.
enum FileMerge {
    /// There is no settings file.
    NoFile,
    /// The settings file couldn't be parsed and was moved to `backup`.
    MovedAside {
        backup: PathBuf,
        parse_error: String,
    },
    /// The file's settings with the changed settings applied. Boxed because
    /// `AppConfig` is much larger than the other variants.
    Merged(Box<AppConfig>),
}

/// The name an unparsable settings file at `path` is moved to: `<path>.bak`.
fn backup_path(path: &Path) -> PathBuf {
    let mut backup = path.as_os_str().to_owned();
    backup.push(".bak");
    PathBuf::from(backup)
}

/// The lock file guarding the settings file at `path`: `<path>.lock`.
fn lock_path(path: &Path) -> PathBuf {
    let mut lock = path.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// Top-level application configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub current_theme: String,
    pub current_zoom_level: f32,
    pub max_zoom_level: f32,
    pub word_wrap: bool,
    pub show_special_chars: bool,
    pub show_line_numbers: bool,
    /// Whether `http://` and `https://` links in the editor are underlined and
    /// open in the system's default handler on Ctrl+Click (Cmd+Click on macOS).
    pub clickable_links: bool,
    /// Whether the breadcrumb strip above the editor is shown.
    pub show_breadcrumb: bool,
    pub restore_open_files: bool,
    pub show_full_path_in_title: bool,
    pub font_size: f32,
    /// Default file extension for new untitled tabs (e.g. "txt", "md"). Empty = none.
    pub default_extension: String,
    /// Default line ending for new documents. One of "system" (OS default),
    /// "lf" (Unix), or "crlf" (Windows). Loaded files keep their detected
    /// line ending regardless of this setting.
    pub default_line_ending: String,
    /// Whether to remember the last folder used in open/save dialogs.
    pub remember_last_folder: bool,
    /// Default working folder for file dialogs. Empty = user's home directory.
    pub default_work_folder: String,
    /// Last folder used in an open/save dialog (persisted across sessions).
    pub last_used_folder: String,
    /// Whether to auto-save file-backed documents periodically.
    pub auto_save_enabled: bool,
    /// Interval in seconds between auto-saves (minimum 5).
    pub auto_save_interval_secs: u64,
    /// Whether the recent files feature is enabled.
    pub recent_files_enabled: bool,
    /// Maximum number of recent files to remember.
    pub recent_files_max_count: usize,
    /// When to prune dead files from the recent list.
    pub recent_files_cleanup: RecentFilesCleanup,
    /// Most-recently-opened file paths (most recent first).
    pub recent_files: Vec<String>,
    /// Maximum file size in MB that can be opened. Files exceeding this limit
    /// are rejected to prevent out-of-memory crashes. 0 = no limit.
    pub max_file_size_mb: u64,
    /// Threshold in MB above which a "Copy file contents to clipboard" action
    /// prompts the user for confirmation before reading. Files above
    /// `copy_contents_max_mb` are refused outright (no prompt). 0 = always prompt.
    pub copy_contents_warning_mb: u64,
    /// Hard cap in MB for the "Copy file contents to clipboard" action. Files
    /// larger than this are refused outright. This is independent of
    /// `max_file_size_mb` (which limits opening a file in the editor): copying
    /// to the clipboard is a different operation with different memory limits.
    /// 0 = no limit.
    pub copy_contents_max_mb: u64,
    /// Maximum size (in KB) of unsaved tab content to persist in the session store.
    /// 0 = unlimited. Tabs exceeding this limit are saved as metadata only.
    pub session_content_max_kb: usize,
    /// Whether the "Print..." / "Export as PDF..." pipeline renders a
    /// line-number gutter in the generated PDF.
    pub print_show_line_numbers: bool,
    /// Whether synchronized scrolling between split panes is enabled.
    /// Only takes effect when split view is active. Persisted across runs
    /// but treated as off until the user actually splits.
    pub sync_scroll_enabled: bool,
    /// Whether synchronized scrolling mirrors horizontal deltas in addition
    /// to vertical. Has no effect when `sync_scroll_enabled` is false.
    pub sync_scroll_horizontal: bool,
    /// Whether the workspace sidebar was visible in the last session.
    pub workspace_sidebar_visible: bool,
    /// Width of the workspace sidebar in the last session.
    pub workspace_sidebar_width: f32,
    /// Whether hidden files/folders (names starting with `.`) are shown in the workspace tree.
    pub show_hidden_files: bool,
    /// Whether a new launch hands its files and `--new-file` text to the
    /// running window instead of opening its own window.
    pub single_instance: bool,
    /// Window position/size from the last session; `None` until first saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_geometry: Option<WindowGeometry>,
    pub themes: Vec<ThemeDefinition>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            current_theme: "System".to_string(),
            current_zoom_level: 1.0,
            max_zoom_level: DEFAULT_MAX_ZOOM_LEVEL,
            word_wrap: false,
            show_special_chars: false,
            show_line_numbers: true,
            clickable_links: false,
            show_breadcrumb: true,
            restore_open_files: true,
            show_full_path_in_title: true,
            font_size: 16.0,
            default_extension: String::new(),
            default_line_ending: "system".to_string(),
            remember_last_folder: true,
            default_work_folder: String::new(),
            last_used_folder: String::new(),
            auto_save_enabled: false,
            auto_save_interval_secs: 30,
            recent_files_enabled: true,
            recent_files_max_count: 10,
            recent_files_cleanup: RecentFilesCleanup::default(),
            recent_files: Vec::new(),
            max_file_size_mb: 512,
            copy_contents_warning_mb: 5,
            copy_contents_max_mb: 64,
            session_content_max_kb: 10_240,
            print_show_line_numbers: true,
            sync_scroll_enabled: false,
            sync_scroll_horizontal: true,
            workspace_sidebar_visible: false,
            workspace_sidebar_width: 250.0,
            show_hidden_files: false,
            single_instance: false,
            window_geometry: None,
            themes: all_builtin_themes(),
        }
    }
}

impl AppConfig {
    /// Returns the config file path in the platform-standard config directory.
    ///
    /// Falls back to the executable directory if the platform config
    /// directory cannot be determined.
    pub fn config_path() -> PathBuf {
        crate::paths::config_file_path()
    }

    /// Loads config from `path`, creating a default file if it doesn't exist
    /// and the settings lock can be taken. Returns defaults on any error
    /// (missing file, parse error, etc.).
    pub fn load_or_create(path: &std::path::Path) -> Self {
        Self::load_or_create_with_report(path).0
    }

    /// Reads only the persisted window geometry from `path`: a pure read
    /// with none of [`load_or_create_with_report`](Self::load_or_create_with_report)'s
    /// side effects (no file creation, no `.bak` move-aside), for use before
    /// the app owns config loading. Returns `None` on any error or when the
    /// stored geometry is not plausible.
    pub fn peek_window_geometry(path: &std::path::Path) -> Option<WindowGeometry> {
        let text = std::fs::read_to_string(path).ok()?;
        let config: Self = serde_json::from_str(&text).ok()?;
        config.window_geometry.filter(WindowGeometry::is_plausible)
    }

    /// Reads only the `single_instance` setting from `path`, as a pure read
    /// like [`peek_window_geometry`](Self::peek_window_geometry). Returns
    /// `false` when the file is missing, unreadable, or unparsable, or lacks
    /// the field.
    pub fn peek_single_instance(path: &std::path::Path) -> bool {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .is_some_and(|config| config.single_instance)
    }

    /// Loads config from `path` like [`load_or_create`](Self::load_or_create),
    /// additionally reporting anything that degraded so the caller can surface
    /// it to the user.
    ///
    /// A valid file is read without the settings lock. Creating the default
    /// file and moving an unparsable file aside to `<path>.bak` (replacing any
    /// older backup) happen under the lock on `<path>.lock`, after reading the
    /// file again under it, so a launch never overwrites or moves a file
    /// another window just saved. A file that can't be read is never moved
    /// aside: the report carries `read_error` and `save_blocked`. When the
    /// lock can't be taken, no settings file is created and an unparsable one
    /// is left in place with `save_blocked`; so is one whose move fails. With
    /// `save_blocked`, the caller must not save the config for the rest of
    /// the session.
    pub fn load_or_create_with_report(path: &std::path::Path) -> (Self, ConfigLoadReport) {
        let first_read = match read_settings_file(path) {
            SettingsFileRead::Parsed(config) => return Self::normalized_load(*config),
            first_read @ (SettingsFileRead::Missing
            | SettingsFileRead::Unreadable(_)
            | SettingsFileRead::Unparsable(_)) => first_read,
        };
        let _lock = match Self::lock_for_writing(path) {
            Ok(lock) => lock,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %format!("{e:#}"),
                    "Couldn't lock the settings file; it was loaded without creating or repairing it"
                );
                return Self::load_without_lock(first_read);
            }
        };
        match read_settings_file(path) {
            SettingsFileRead::Parsed(config) => Self::normalized_load(*config),
            SettingsFileRead::Missing => {
                let config = Self::default();
                // Best-effort: the defaults are in use either way, and the
                // next settings save writes the file.
                if let Err(e) = config.save(path) {
                    tracing::warn!(
                        path = %path.display(),
                        error = %e,
                        "Couldn't create the default settings file"
                    );
                }
                (config, ConfigLoadReport::default())
            }
            SettingsFileRead::Unparsable(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "Couldn't parse the settings file"
                );
                let save_blocked = !Self::backup_broken_file(path);
                Self::defaults_after_bad_file(ConfigLoadReport::unparsable(&e, save_blocked))
            }
            SettingsFileRead::Unreadable(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "Couldn't read the settings file; left it in place and blocked saving"
                );
                Self::defaults_after_bad_file(ConfigLoadReport::unreadable(&e))
            }
        }
    }

    /// What a load returns when the settings lock couldn't be taken:
    /// `first_read` acted on without writing anything.
    fn load_without_lock(first_read: SettingsFileRead) -> (Self, ConfigLoadReport) {
        match first_read {
            SettingsFileRead::Parsed(config) => Self::normalized_load(*config),
            // Best-effort: the first settings save creates the file under the
            // lock, and a failing save is reported in Help > Problems.
            SettingsFileRead::Missing => (Self::default(), ConfigLoadReport::default()),
            SettingsFileRead::Unparsable(e) => {
                Self::defaults_after_bad_file(ConfigLoadReport::unparsable(&e, true))
            }
            SettingsFileRead::Unreadable(e) => {
                Self::defaults_after_bad_file(ConfigLoadReport::unreadable(&e))
            }
        }
    }

    /// A parsed config made ready for use, with its load report.
    fn normalized_load(mut config: Self) -> (Self, ConfigLoadReport) {
        // Merge before sanitizing: a `current_theme` naming a builtin
        // that isn't in the serialized vec yet (e.g. after an upgrade
        // that added themes) must survive the unknown-name reset.
        config.with_builtins_merged();
        let theme_reset = config.sanitize();
        let report = ConfigLoadReport {
            theme_reset,
            ..ConfigLoadReport::default()
        };
        (config, report)
    }

    /// The sanitized defaults a load returns in place of a settings file it
    /// couldn't use, with `report`.
    fn defaults_after_bad_file(report: ConfigLoadReport) -> (Self, ConfigLoadReport) {
        let mut config = Self::default();
        config.sanitize();
        (config, report)
    }

    /// Moves an unparsable config file to `<path>.bak`, deleting any stale
    /// backup first (Windows refuses to rename onto an existing file).
    /// Returns `false` when the file could not be moved aside; the caller
    /// must then refuse to save over it.
    fn backup_broken_file(path: &std::path::Path) -> bool {
        let backup = backup_path(path);
        if backup.exists() {
            if let Err(e) = std::fs::remove_file(&backup) {
                tracing::warn!("Failed to remove stale backup {}: {e}", backup.display());
                return false;
            }
        }
        match std::fs::rename(path, &backup) {
            Ok(()) => {
                tracing::warn!(
                    "Moved unparsable config {} to {}",
                    path.display(),
                    backup.display()
                );
                true
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "Couldn't move the unparsable settings file aside"
                );
                false
            }
        }
    }

    /// Saves config to `path` as pretty-printed JSON.
    ///
    /// Creates the parent directory if it does not exist and sets
    /// restrictive permissions on it. The JSON goes to a new sibling temp
    /// file (owner-only on Unix) that is synced to disk and then renamed over
    /// the config, so a reader never sees a half-written file. When `path` is
    /// a symlink, the file it points to is replaced and the link is kept.
    pub fn save(&self, path: &std::path::Path) -> Result<(), std::io::Error> {
        Self::create_parent_dir(path)?;
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let target = Self::save_target(path)?;
        let temp = Self::save_temp_path(&target);
        match std::fs::remove_file(&temp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let result = Self::write_new_private_file(&temp, json.as_bytes())
            .and_then(|()| std::fs::rename(&temp, &target));
        if result.is_err() {
            // Best-effort: the save already failed; a leftover temp file only
            // costs disk space and is removed by the next save.
            if let Err(e) = std::fs::remove_file(&temp) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(error = %e, "Failed to remove a config temp file");
                }
            }
        }
        result
    }

    /// Saves the settings in `self` that differ from `base` over the file at
    /// `path`, keeping the file's value for every other setting, so a save
    /// never writes back a stale copy of a setting changed in the file since
    /// `base`. The file's settings are normalized the way loading does before
    /// they are kept. With no `base`, `self` is saved whole and the file isn't
    /// read. With a `base` and no file, `self` is saved whole; with a `base`
    /// and an unparsable file, the file is moved aside to `<path>.bak` first,
    /// then `self` is saved whole, and the outcome is
    /// [`SettingsSaveOutcome::MovedAside`]. The read and the write happen
    /// under an exclusive lock on `<path>.lock`, so two saves to the same path
    /// never interleave.
    ///
    /// # Errors
    ///
    /// Returns an error when the settings folder can't be created, the lock
    /// can't be taken, the file can't be read, an unparsable file can't be
    /// moved aside, a changed setting has no valid saved form (a NaN or
    /// infinite float), or the write fails. The file is left as it was in
    /// every case but a failed write. When the write fails after an
    /// unparsable file was moved aside, the error carries the context
    /// [`SettingsMovedAsideUnsaved`].
    pub fn save_changes(
        &self,
        base: Option<&AppConfig>,
        path: &Path,
    ) -> anyhow::Result<SettingsSaveOutcome> {
        const WRITE_FAILED: &str = "Couldn't write the settings file";
        let _lock = Self::lock_for_writing(path)?;
        let Some(base) = base else {
            self.save(path).context(WRITE_FAILED)?;
            return Ok(SettingsSaveOutcome::Saved);
        };
        match self.merged_over_file(base, path)? {
            FileMerge::NoFile => self.save(path).context(WRITE_FAILED)?,
            FileMerge::Merged(merged) => merged.save(path).context(WRITE_FAILED)?,
            FileMerge::MovedAside {
                backup,
                parse_error,
            } => {
                return match self.save(path) {
                    Ok(()) => Ok(SettingsSaveOutcome::MovedAside {
                        backup,
                        parse_error,
                    }),
                    Err(e) => Err(e).context(SettingsMovedAsideUnsaved {
                        backup,
                        parse_error,
                    }),
                };
            }
        }
        Ok(SettingsSaveOutcome::Saved)
    }

    /// `self` merged over the settings file at `path`: the file's settings,
    /// normalized the way loading does, with every setting that differs
    /// between `self` and `base` taken from `self`. An unparsable file is
    /// moved aside to `<path>.bak` instead.
    fn merged_over_file(&self, base: &AppConfig, path: &Path) -> anyhow::Result<FileMerge> {
        let mut on_disk = match read_settings_file(path) {
            SettingsFileRead::Parsed(config) => *config,
            SettingsFileRead::Missing => return Ok(FileMerge::NoFile),
            SettingsFileRead::Unreadable(e) => {
                return Err(e).context("Couldn't read the settings file");
            }
            SettingsFileRead::Unparsable(e) => {
                if !Self::backup_broken_file(path) {
                    anyhow::bail!(
                        "The settings file can't be parsed ({e}) and couldn't be moved aside"
                    );
                }
                return Ok(FileMerge::MovedAside {
                    backup: backup_path(path),
                    parse_error: e.to_string(),
                });
            }
        };
        on_disk.with_builtins_merged();
        on_disk.sanitize();

        let mut merged = to_json_map(&on_disk)?;
        let base = to_json_map(base)?;
        for (key, value) in to_json_map(self)? {
            if base.get(&key) != Some(&value) {
                merged.insert(key, value);
            }
        }
        let merged = serde_json::from_value(Value::Object(merged))
            .context("The changed settings have no valid saved form")?;
        Ok(FileMerge::Merged(Box::new(merged)))
    }

    /// Creates the folder holding `path` when needed, then takes the settings
    /// lock as [`lock_settings`](Self::lock_settings) does. The folder may be
    /// created even when the lock then fails.
    fn lock_for_writing(path: &Path) -> anyhow::Result<File> {
        Self::create_parent_dir(path).context("Couldn't create the settings folder")?;
        Self::lock_settings(path).context("Couldn't lock the settings file")
    }

    /// Takes an exclusive lock on the sibling file `<path>.lock` (created
    /// owner-only on Unix when missing), blocking until it is free. The lock
    /// is held until the returned handle is dropped.
    fn lock_settings(path: &Path) -> io::Result<File> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(lock_path(path))?;
        file.lock()?;
        Ok(file)
    }

    /// Creates the folder holding `path`, owner-only, when it doesn't exist.
    fn create_parent_dir(path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
                crate::permissions::set_owner_only_dir_permissions(parent);
            }
        }
        Ok(())
    }

    /// The file [`save`](Self::save) replaces: `path` itself, or the file it
    /// links to when `path` is a symlink (created when the link dangles).
    fn save_target(path: &std::path::Path) -> Result<PathBuf, std::io::Error> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => match std::fs::canonicalize(path) {
                Ok(target) => Ok(target),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let link = std::fs::read_link(path)?;
                    Ok(match path.parent() {
                        Some(parent) => parent.join(link),
                        None => link,
                    })
                }
                Err(e) => Err(e),
            },
            Ok(_) => Ok(path.to_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(path.to_path_buf()),
            Err(e) => Err(e),
        }
    }

    /// The temp file [`save`](Self::save) writes before renaming it over
    /// `path`: a sibling named after `path` and this process, so two windows
    /// saving at once never share one.
    fn save_temp_path(path: &std::path::Path) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{}.tmp", std::process::id()));
        path.with_file_name(name)
    }

    /// The temp file name [`save`](Self::save) writes for `path`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn save_temp_path_for_tests(path: &Path) -> PathBuf {
        Self::save_temp_path(path)
    }

    /// Creates `path`, which must not exist yet, owner-only on Unix, writes
    /// `bytes` to it, and syncs the file to disk. Refusing an existing name
    /// means a symlink planted there is never followed.
    fn write_new_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        file.write_all(bytes)?;
        crate::file_sync::sync_to_disk(&file)
    }

    /// Adds any built-in theme that is missing, so configs serialized by
    /// older versions gain themes added since.
    /// User-defined themes with matching names take priority over built-ins.
    /// The deletable "Wacky" sample is intentionally not force-merged.
    pub fn with_builtins_merged(&mut self) {
        let mut insert_at = 0;
        for builtin in all_builtin_themes() {
            if builtin.name == "Wacky" {
                continue;
            }
            if !self.themes.iter().any(|t| t.name == builtin.name) {
                let at = insert_at.min(self.themes.len());
                self.themes.insert(at, builtin);
            }
            insert_at += 1;
        }
    }

    /// Finds a theme by name.
    pub fn find_theme(&self, name: &str) -> Option<&ThemeDefinition> {
        self.themes.iter().find(|t| t.name == name)
    }

    /// Returns all theme names.
    pub fn theme_names(&self) -> Vec<&str> {
        self.themes.iter().map(|t| t.name.as_str()).collect()
    }

    /// Returns the effective starting directory for file dialogs.
    ///
    /// Resolution order:
    /// 1. `last_used_folder` (if `remember_last_folder` is true and the path exists)
    /// 2. `default_work_folder` (if non-empty and the path exists)
    /// 3. User's home directory
    pub fn resolve_work_folder(&self) -> Option<PathBuf> {
        if self.remember_last_folder && !self.last_used_folder.is_empty() {
            let p = PathBuf::from(&self.last_used_folder);
            if p.is_dir() {
                return Some(p);
            }
        }
        if !self.default_work_folder.is_empty() {
            let p = PathBuf::from(&self.default_work_folder);
            if p.is_dir() {
                return Some(p);
            }
        }
        dirs::home_dir()
    }

    /// Returns the max file size in bytes, or `None` if no limit is set.
    pub fn max_file_size_bytes(&self) -> Option<u64> {
        if self.max_file_size_mb == 0 {
            None
        } else {
            Some(self.max_file_size_mb * 1024 * 1024)
        }
    }

    /// Returns the Copy Contents warning threshold in bytes.
    ///
    /// `0` in `copy_contents_warning_mb` means "always prompt": the
    /// caller treats a `0` return value as "every file triggers the
    /// confirmation dialog".
    pub fn copy_contents_warning_bytes(&self) -> u64 {
        self.copy_contents_warning_mb.saturating_mul(1024 * 1024)
    }

    /// Returns the Copy Contents hard cap in bytes, or `None` if no limit is
    /// set (`copy_contents_max_mb == 0`). Independent of the editor open
    /// limit returned by [`max_file_size_bytes`](Self::max_file_size_bytes).
    pub fn copy_contents_max_bytes(&self) -> Option<u64> {
        if self.copy_contents_max_mb == 0 {
            None
        } else {
            Some(self.copy_contents_max_mb * 1024 * 1024)
        }
    }

    /// Clamps values to valid ranges and resets invalid fields.
    ///
    /// Returns the previous `current_theme` when it named an unknown theme
    /// and had to be reset to "System", so callers can tell the user.
    pub fn sanitize(&mut self) -> Option<String> {
        if !self.max_zoom_level.is_finite() {
            self.max_zoom_level = DEFAULT_MAX_ZOOM_LEVEL;
        }
        self.max_zoom_level = self.max_zoom_level.max(1.0);
        self.current_zoom_level = self.current_zoom_level.clamp(0.5, self.max_zoom_level);
        self.font_size = self.font_size.clamp(6.0, 72.0);

        let mut theme_reset = None;
        let valid_modes = ["System", "Dark", "Light"];
        // Also allow any custom theme name as a valid mode
        let theme_names: Vec<String> = self.themes.iter().map(|t| t.name.clone()).collect();
        if !valid_modes.contains(&self.current_theme.as_str())
            && !theme_names.contains(&self.current_theme)
        {
            theme_reset = Some(std::mem::replace(
                &mut self.current_theme,
                "System".to_string(),
            ));
        }
        self.auto_save_interval_secs = self.auto_save_interval_secs.max(5);
        self.recent_files_max_count = self.recent_files_max_count.clamp(1, 50);
        self.recent_files.truncate(self.recent_files_max_count);
        // 0 = no limit; otherwise clamp to 1..=10_240 MB (10 GB)
        if self.max_file_size_mb > 0 {
            self.max_file_size_mb = self.max_file_size_mb.clamp(1, 10_240);
        }
        // 0 = unlimited; otherwise clamp to 1..=10_240 MB (10 GB).
        if self.copy_contents_max_mb > 0 {
            self.copy_contents_max_mb = self.copy_contents_max_mb.clamp(1, 10_240);
        }
        // The Copy Contents warning threshold cannot exceed the Copy Contents
        // hard cap; otherwise the user would never see the prompt before
        // hitting the outright refusal. `0` on either side means "no limit /
        // always prompt" and is preserved as-is.
        if self.copy_contents_warning_mb > 0 && self.copy_contents_max_mb > 0 {
            self.copy_contents_warning_mb =
                self.copy_contents_warning_mb.min(self.copy_contents_max_mb);
        }
        // 0 = unlimited; otherwise clamp to 1..=102_400 KB (100 MB)
        if self.session_content_max_kb > 0 {
            self.session_content_max_kb = self.session_content_max_kb.clamp(1, 102_400);
        }
        self.workspace_sidebar_width = self.workspace_sidebar_width.clamp(150.0, 500.0);
        // Geometry with non-finite or non-positive values (hand-edited JSON
        // can encode infinity) is unusable; drop it and let the OS place the
        // window. Position validation happens at restore time.
        if self.window_geometry.is_some_and(|g| !g.is_plausible()) {
            self.window_geometry = None;
        }

        theme_reset
    }
}

/// `config` as a JSON object keyed by setting name. `AppConfig` derives
/// `Serialize` and holds no map with non-string keys, so neither conversion
/// fails in practice; an error would still reach the caller.
fn to_json_map(config: &AppConfig) -> anyhow::Result<Map<String, Value>> {
    let value = serde_json::to_value(config).context("Couldn't convert the settings to JSON")?;
    serde_json::from_value(value).context("The settings didn't convert to a JSON object")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::builtin_dark;

    #[test]
    fn test_default_config() {
        let config = AppConfig::default();
        assert_eq!(config.current_theme, "System");
        assert!((config.current_zoom_level - 1.0).abs() < f32::EPSILON);
        assert!(!config.word_wrap);
        assert!(!config.show_special_chars);
        assert!(config.restore_open_files);
        assert!((config.font_size - 16.0).abs() < f32::EPSILON);
        assert_eq!(config.themes.len(), 8);
        assert!(config.window_geometry.is_none());
    }

    #[test]
    fn test_sanitize_clamps_zoom() {
        let mut config = AppConfig {
            current_zoom_level: 10.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.current_zoom_level - 10.0).abs() < f32::EPSILON);

        config.current_zoom_level = 0.1;
        config.sanitize();
        assert!((config.current_zoom_level - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn test_sanitize_clamps_font_size() {
        let mut config = AppConfig {
            font_size: 2.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.font_size - 6.0).abs() < f32::EPSILON);

        config.font_size = 100.0;
        config.sanitize();
        assert!((config.font_size - 72.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_sanitize_resets_unknown_theme_mode() {
        let mut config = AppConfig {
            current_theme: "NonExistent".to_string(),
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.current_theme, "System");
    }

    #[test]
    fn test_sanitize_allows_custom_theme_name() {
        let mut config = AppConfig {
            current_theme: "Wacky".to_string(),
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.current_theme, "Wacky");
    }

    #[test]
    fn test_find_theme() {
        let config = AppConfig::default();
        assert!(config.find_theme("Dark").is_some());
        assert!(config.find_theme("Light").is_some());
        assert!(config.find_theme("Wacky").is_some());
        assert!(config.find_theme("NonExistent").is_none());
    }

    #[test]
    fn test_theme_names() {
        let config = AppConfig::default();
        let names = config.theme_names();
        assert_eq!(
            names,
            vec![
                "Aurora Dark",
                "Aurora Light",
                "Graphite Dark",
                "Graphite Light",
                "Dark",
                "Light",
                "Dusk",
                "Wacky"
            ]
        );
    }

    #[test]
    fn test_with_builtins_merged_adds_missing() {
        let mut config = AppConfig {
            themes: vec![crate::theme::sample_wacky()],
            ..Default::default()
        };
        config.with_builtins_merged();
        for name in [
            "Aurora Dark",
            "Aurora Light",
            "Graphite Dark",
            "Graphite Light",
            "Dark",
            "Light",
            "Dusk",
            "Wacky",
        ] {
            assert!(config.find_theme(name).is_some(), "missing {name}");
        }
    }

    #[test]
    fn test_with_builtins_merged_reaches_configs_from_older_versions() {
        // Simulates a user whose serialized themes vec predates the Aurora and
        // Graphite themes: after a merge they appear, in builtin order.
        let mut config = AppConfig {
            themes: vec![
                builtin_dark(),
                crate::theme::builtin_light(),
                crate::theme::builtin_dusk(),
                crate::theme::sample_wacky(),
            ],
            ..Default::default()
        };
        config.with_builtins_merged();
        assert_eq!(config.themes.len(), 8);
        assert_eq!(config.themes[0].name, "Aurora Dark");
        assert_eq!(config.themes[3].name, "Graphite Light");
    }

    #[test]
    fn test_with_builtins_merged_does_not_resurrect_deleted_wacky() {
        let mut config = AppConfig {
            themes: vec![builtin_dark()],
            ..Default::default()
        };
        config.with_builtins_merged();
        assert!(config.find_theme("Wacky").is_none());
    }

    #[test]
    fn test_load_merges_before_sanitize_so_new_builtin_selection_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let old_config = AppConfig {
            current_theme: "Aurora Dark".to_string(),
            themes: vec![builtin_dark()],
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&old_config).unwrap()).unwrap();

        let (loaded, report) = AppConfig::load_or_create_with_report(&path);

        assert_eq!(loaded.current_theme, "Aurora Dark");
        assert_eq!(report, ConfigLoadReport::default());
    }

    #[test]
    fn test_load_reports_theme_reset_for_unknown_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let old_config = AppConfig {
            current_theme: "Gone".to_string(),
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&old_config).unwrap()).unwrap();

        let (loaded, report) = AppConfig::load_or_create_with_report(&path);

        assert_eq!(loaded.current_theme, "System");
        assert_eq!(report.theme_reset.as_deref(), Some("Gone"));
        assert!(report.parse_error.is_none());
    }

    #[test]
    fn test_load_parse_failure_moves_file_to_bak_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{ not json").unwrap();

        let (loaded, report) = AppConfig::load_or_create_with_report(&path);

        assert_eq!(loaded.current_theme, "System");
        assert!(report.parse_error.is_some());
        assert!(!report.save_blocked);
        assert!(!path.exists(), "broken original must be moved aside");
        assert!(dir.path().join("config.json.bak").exists());
    }

    #[test]
    fn test_load_parse_failure_replaces_stale_bak() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let bak = dir.path().join("config.json.bak");
        std::fs::write(&path, "{ fresh breakage").unwrap();
        std::fs::write(&bak, "old backup").unwrap();

        let (_, report) = AppConfig::load_or_create_with_report(&path);

        assert!(!report.save_blocked);
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            "{ fresh breakage",
            "the newer broken file replaces the stale backup"
        );
    }

    #[test]
    fn test_with_builtins_merged_preserves_custom() {
        let mut custom_dark = builtin_dark();
        custom_dark.editor.bg_color = crate::HexColor::rgb(255, 0, 0);

        let mut config = AppConfig {
            themes: vec![custom_dark.clone()],
            ..Default::default()
        };
        config.with_builtins_merged();

        let dark = config.find_theme("Dark").unwrap();
        assert_eq!(dark.editor.bg_color, crate::HexColor::rgb(255, 0, 0));
    }

    #[test]
    fn test_serde_round_trip() {
        let config = AppConfig::default();
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.current_theme, config.current_theme);
        assert!((parsed.current_zoom_level - config.current_zoom_level).abs() < f32::EPSILON);
        assert_eq!(parsed.themes.len(), config.themes.len());
    }

    // ── Auto-save configuration tests ───────────────────────────────

    #[test]
    fn test_auto_save_defaults() {
        let config = AppConfig::default();
        assert!(!config.auto_save_enabled);
        assert_eq!(config.auto_save_interval_secs, 30);
    }

    #[test]
    fn test_sanitize_clamps_auto_save_interval_minimum() {
        let mut config = AppConfig {
            auto_save_interval_secs: 1,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.auto_save_interval_secs, 5);
    }

    #[test]
    fn test_sanitize_preserves_valid_auto_save_interval() {
        let mut config = AppConfig {
            auto_save_interval_secs: 60,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.auto_save_interval_secs, 60);
    }

    #[test]
    fn test_sanitize_clamps_auto_save_interval_zero() {
        let mut config = AppConfig {
            auto_save_interval_secs: 0,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.auto_save_interval_secs, 5);
    }

    #[test]
    fn test_sanitize_auto_save_interval_boundary() {
        let mut config = AppConfig {
            auto_save_interval_secs: 5,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.auto_save_interval_secs, 5);
    }

    #[test]
    fn test_auto_save_serde_round_trip() {
        let config = AppConfig {
            auto_save_enabled: true,
            auto_save_interval_secs: 45,
            ..Default::default()
        };
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(parsed.auto_save_enabled);
        assert_eq!(parsed.auto_save_interval_secs, 45);
    }

    #[test]
    fn test_auto_save_missing_fields_get_defaults() {
        // Simulates loading a config file that predates auto-save feature
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert!(!parsed.auto_save_enabled);
        assert_eq!(parsed.auto_save_interval_secs, 30);
    }

    // ── Recent files configuration tests ────────────────────────────

    #[test]
    fn test_recent_files_defaults() {
        let config = AppConfig::default();
        assert!(config.recent_files_enabled);
        assert_eq!(config.recent_files_max_count, 10);
        assert_eq!(config.recent_files_cleanup, RecentFilesCleanup::OnStartup);
        assert!(config.recent_files.is_empty());
    }

    #[test]
    fn test_recent_files_serde_round_trip() {
        let config = AppConfig {
            recent_files_enabled: false,
            recent_files_max_count: 25,
            recent_files_cleanup: RecentFilesCleanup::Both,
            recent_files: vec!["/tmp/a.txt".to_string(), "/tmp/b.rs".to_string()],
            ..Default::default()
        };

        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();

        assert!(!parsed.recent_files_enabled);
        assert_eq!(parsed.recent_files_max_count, 25);
        assert_eq!(parsed.recent_files_cleanup, RecentFilesCleanup::Both);
        assert_eq!(parsed.recent_files.len(), 2);
    }

    #[test]
    fn test_sanitize_clamps_recent_files_max_count() {
        let mut config = AppConfig {
            recent_files_max_count: 0,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.recent_files_max_count, 1);

        config.recent_files_max_count = 100;
        config.sanitize();
        assert_eq!(config.recent_files_max_count, 50);
    }

    #[test]
    fn test_sanitize_truncates_recent_files() {
        let mut config = AppConfig {
            recent_files_max_count: 3,
            recent_files: vec![
                "a.txt".to_string(),
                "b.txt".to_string(),
                "c.txt".to_string(),
                "d.txt".to_string(),
                "e.txt".to_string(),
            ],
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.recent_files.len(), 3);
    }

    #[test]
    fn test_recent_files_missing_fields_get_defaults() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert!(parsed.recent_files_enabled);
        assert_eq!(parsed.recent_files_max_count, 10);
        assert_eq!(parsed.recent_files_cleanup, RecentFilesCleanup::OnStartup);
        assert!(parsed.recent_files.is_empty());
    }

    // ── Session content max KB tests ───────────────────────────────

    #[test]
    fn test_session_content_max_kb_default() {
        let config = AppConfig::default();
        assert_eq!(config.session_content_max_kb, 10_240);
    }

    #[test]
    fn test_session_content_max_kb_serde_round_trip() {
        let config = AppConfig {
            session_content_max_kb: 5_000,
            ..Default::default()
        };
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.session_content_max_kb, 5_000);
    }

    #[test]
    fn test_session_content_max_kb_missing_field_gets_default() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.session_content_max_kb, 10_240);
    }

    #[test]
    fn test_sanitize_session_content_max_kb_zero_is_unlimited() {
        let mut config = AppConfig {
            session_content_max_kb: 0,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.session_content_max_kb, 0);
    }

    #[test]
    fn test_sanitize_clamps_session_content_max_kb_upper() {
        let mut config = AppConfig {
            session_content_max_kb: 200_000,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.session_content_max_kb, 102_400);
    }

    #[test]
    fn test_sanitize_preserves_valid_session_content_max_kb() {
        let mut config = AppConfig {
            session_content_max_kb: 2_048,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.session_content_max_kb, 2_048);
    }

    // ── File size limit tests ─────────────────────────────────────

    #[test]
    fn test_max_file_size_mb_default() {
        let config = AppConfig::default();
        assert_eq!(config.max_file_size_mb, 512);
    }

    #[test]
    fn test_max_file_size_bytes_conversion() {
        let config = AppConfig::default();
        assert_eq!(config.max_file_size_bytes(), Some(512 * 1024 * 1024));
    }

    #[test]
    fn test_max_file_size_bytes_zero_means_no_limit() {
        let config = AppConfig {
            max_file_size_mb: 0,
            ..Default::default()
        };
        assert_eq!(config.max_file_size_bytes(), None);
    }

    #[test]
    fn test_sanitize_max_file_size_mb_zero_is_no_limit() {
        let mut config = AppConfig {
            max_file_size_mb: 0,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.max_file_size_mb, 0);
    }

    #[test]
    fn test_sanitize_clamps_max_file_size_mb_upper() {
        let mut config = AppConfig {
            max_file_size_mb: 20_000,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.max_file_size_mb, 10_240);
    }

    #[test]
    fn test_sanitize_preserves_valid_max_file_size_mb() {
        let mut config = AppConfig {
            max_file_size_mb: 100,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.max_file_size_mb, 100);
    }

    #[test]
    fn test_max_file_size_missing_field_gets_default() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.max_file_size_mb, 512);
    }

    #[test]
    fn test_max_file_size_serde_round_trip() {
        let config = AppConfig {
            max_file_size_mb: 256,
            ..Default::default()
        };
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.max_file_size_mb, 256);
    }

    // ── Copy contents warning threshold tests ───────────────────────

    #[test]
    fn test_copy_contents_warning_mb_default() {
        let config = AppConfig::default();
        assert_eq!(config.copy_contents_warning_mb, 5);
    }

    #[test]
    fn test_copy_contents_warning_bytes_conversion() {
        let config = AppConfig::default();
        assert_eq!(config.copy_contents_warning_bytes(), 5 * 1024 * 1024);
    }

    #[test]
    fn test_copy_contents_warning_bytes_zero_means_always_prompt() {
        let config = AppConfig {
            copy_contents_warning_mb: 0,
            ..Default::default()
        };
        assert_eq!(config.copy_contents_warning_bytes(), 0);
    }

    #[test]
    fn test_sanitize_copy_contents_warning_clamped_to_hard_cap() {
        // The warning is clamped to the Copy Contents hard cap, NOT the
        // editor open limit (`max_file_size_mb`).
        let mut config = AppConfig {
            copy_contents_max_mb: 10,
            copy_contents_warning_mb: 50,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_warning_mb, 10);
    }

    #[test]
    fn test_sanitize_copy_contents_warning_independent_of_editor_limit() {
        // A small editor open limit must NOT clamp the copy-contents warning.
        let mut config = AppConfig {
            max_file_size_mb: 1,
            copy_contents_max_mb: 64,
            copy_contents_warning_mb: 5,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_warning_mb, 5);
    }

    #[test]
    fn test_sanitize_copy_contents_warning_preserved_when_under_cap() {
        let mut config = AppConfig {
            copy_contents_max_mb: 100,
            copy_contents_warning_mb: 5,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_warning_mb, 5);
    }

    #[test]
    fn test_sanitize_copy_contents_warning_zero_preserved() {
        let mut config = AppConfig {
            copy_contents_max_mb: 100,
            copy_contents_warning_mb: 0,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_warning_mb, 0);
    }

    #[test]
    fn test_sanitize_copy_contents_warning_no_hard_cap_no_clamp() {
        let mut config = AppConfig {
            copy_contents_max_mb: 0,
            copy_contents_warning_mb: 50_000,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_warning_mb, 50_000);
    }

    #[test]
    fn test_copy_contents_warning_missing_field_gets_default() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.copy_contents_warning_mb, 5);
    }

    #[test]
    fn test_copy_contents_max_bytes_conversion() {
        let config = AppConfig {
            copy_contents_max_mb: 64,
            ..Default::default()
        };
        assert_eq!(config.copy_contents_max_bytes(), Some(64 * 1024 * 1024));
    }

    #[test]
    fn test_copy_contents_max_bytes_zero_means_no_limit() {
        let config = AppConfig {
            copy_contents_max_mb: 0,
            ..Default::default()
        };
        assert_eq!(config.copy_contents_max_bytes(), None);
    }

    #[test]
    fn test_sanitize_copy_contents_max_clamped() {
        let mut config = AppConfig {
            copy_contents_max_mb: 99_999,
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.copy_contents_max_mb, 10_240);
    }

    #[test]
    fn test_copy_contents_max_missing_field_gets_default() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.copy_contents_max_mb, 64);
    }

    #[test]
    fn test_copy_contents_warning_serde_round_trip() {
        let config = AppConfig {
            copy_contents_warning_mb: 25,
            ..Default::default()
        };
        let json = serde_json::to_string_pretty(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.copy_contents_warning_mb, 25);
    }

    // ── Workspace sidebar width tests ────────────────────────────────

    #[test]
    fn test_workspace_sidebar_width_default() {
        let config = AppConfig::default();
        assert!((config.workspace_sidebar_width - 250.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_sanitize_clamps_workspace_sidebar_width_below_min() {
        let mut config = AppConfig {
            workspace_sidebar_width: 50.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.workspace_sidebar_width - 150.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_sanitize_clamps_workspace_sidebar_width_above_max() {
        let mut config = AppConfig {
            workspace_sidebar_width: 800.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.workspace_sidebar_width - 500.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_sanitize_preserves_valid_workspace_sidebar_width() {
        let mut config = AppConfig {
            workspace_sidebar_width: 300.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.workspace_sidebar_width - 300.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_workspace_sidebar_visible_default_false() {
        let config = AppConfig::default();
        assert!(!config.workspace_sidebar_visible);
    }

    #[test]
    fn test_workspace_sidebar_width_boundary_min() {
        let mut config = AppConfig {
            workspace_sidebar_width: 150.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.workspace_sidebar_width - 150.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_workspace_sidebar_width_boundary_max() {
        let mut config = AppConfig {
            workspace_sidebar_width: 500.0,
            ..Default::default()
        };
        config.sanitize();
        assert!((config.workspace_sidebar_width - 500.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_workspace_sidebar_fields_serde_roundtrip() {
        let config = AppConfig {
            workspace_sidebar_visible: true,
            workspace_sidebar_width: 350.0,
            ..Default::default()
        };

        let json = serde_json::to_string(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();

        assert!(parsed.workspace_sidebar_visible);
        assert!((parsed.workspace_sidebar_width - 350.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_workspace_sidebar_fields_missing_in_json_uses_defaults() {
        // A JSON without workspace fields should deserialize with defaults
        let json = r#"{"tab_size": 4}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert!(!parsed.workspace_sidebar_visible);
        assert!(
            (parsed.workspace_sidebar_width - 0.0).abs() < f32::EPSILON
                || (parsed.workspace_sidebar_width - 250.0).abs() < f32::EPSILON
        );
    }

    // ── Show hidden files tests ─────────────────────────────────────

    #[test]
    fn test_show_hidden_files_default_false() {
        let config = AppConfig::default();
        assert!(!config.show_hidden_files);
    }

    #[test]
    fn test_show_hidden_files_serde_roundtrip() {
        let config = AppConfig {
            show_hidden_files: true,
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert!(parsed.show_hidden_files);
    }

    #[test]
    fn test_show_hidden_files_missing_field_gets_default() {
        let json = r#"{"current_theme": "Dark"}"#;
        let parsed: AppConfig = serde_json::from_str(json).unwrap();
        assert!(!parsed.show_hidden_files);
    }

    // ── Window geometry tests ───────────────────────────────────────

    fn plausible_geometry() -> WindowGeometry {
        WindowGeometry {
            x: -1920.0,
            y: 10.0,
            inner_w: 1200.0,
            inner_h: 800.0,
            maximized: false,
            monitor_w: 1920.0,
            monitor_h: 1080.0,
        }
    }

    #[test]
    fn test_geometry_serde_round_trip() {
        let config = AppConfig {
            window_geometry: Some(plausible_geometry()),
            ..Default::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.window_geometry, Some(plausible_geometry()));
    }

    #[test]
    fn test_geometry_missing_field_stays_none_and_absent_in_json() {
        let config = AppConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        assert!(!json.contains("window_geometry"));
        let parsed: AppConfig = serde_json::from_str(r#"{"current_theme": "Dark"}"#).unwrap();
        assert!(parsed.window_geometry.is_none());
    }

    #[test]
    fn test_sanitize_preserves_negative_multi_monitor_position() {
        let mut config = AppConfig {
            window_geometry: Some(plausible_geometry()),
            ..Default::default()
        };
        config.sanitize();
        assert_eq!(config.window_geometry, Some(plausible_geometry()));
    }

    #[test]
    fn test_sanitize_drops_non_finite_geometry() {
        let mut geometry = plausible_geometry();
        geometry.inner_w = f32::INFINITY;
        let mut config = AppConfig {
            window_geometry: Some(geometry),
            ..Default::default()
        };
        config.sanitize();
        assert!(config.window_geometry.is_none());
    }

    #[test]
    fn test_sanitize_drops_non_positive_sizes() {
        let mut geometry = plausible_geometry();
        geometry.inner_h = 0.0;
        let mut config = AppConfig {
            window_geometry: Some(geometry),
            ..Default::default()
        };
        config.sanitize();
        assert!(config.window_geometry.is_none());
    }

    #[test]
    fn test_geometry_out_of_range_number_fails_parse_and_takes_backup_path() {
        let json = r#"{"window_geometry": {"x": 0.0, "y": 0.0, "inner_w": 1e999, "inner_h": 800.0, "maximized": false, "monitor_w": 1920.0, "monitor_h": 1080.0}}"#;
        assert!(serde_json::from_str::<AppConfig>(json).is_err());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, json).unwrap();
        let (loaded, report) = AppConfig::load_or_create_with_report(&path);
        assert!(loaded.window_geometry.is_none());
        assert!(report.parse_error.is_some());
        assert!(dir.path().join("config.json.bak").exists());
    }

    // ── Restore rules (Phase G / ADR-7) ─────────────────────────────

    /// A geometry fully on a 1920×1080 primary monitor.
    fn on_screen_geometry() -> WindowGeometry {
        WindowGeometry {
            x: 100.0,
            y: 60.0,
            inner_w: 1200.0,
            inner_h: 800.0,
            maximized: false,
            monitor_w: 1920.0,
            monitor_h: 1080.0,
        }
    }

    #[test]
    fn restore_inner_size_passes_valid_size_through() {
        let (w, h, clamped) = on_screen_geometry().restore_inner_size();
        assert!((w - 1200.0).abs() < f32::EPSILON);
        assert!((h - 800.0).abs() < f32::EPSILON);
        assert!(!clamped);
    }

    #[test]
    fn restore_inner_size_clamps_tiny_sizes_up() {
        let mut g = on_screen_geometry();
        g.inner_w = 10.0;
        g.inner_h = 5.0;
        let (w, h, clamped) = g.restore_inner_size();
        assert!((w - 800.0).abs() < f32::EPSILON);
        assert!((h - 600.0).abs() < f32::EPSILON);
        assert!(clamped);
    }

    #[test]
    fn restore_inner_size_clamps_oversized_to_saved_monitor() {
        let mut g = on_screen_geometry();
        g.inner_w = 99_999.0;
        g.inner_h = 99_999.0;
        let (w, h, clamped) = g.restore_inner_size();
        assert!((w - 1920.0).abs() < f32::EPSILON);
        assert!((h - 1080.0).abs() < f32::EPSILON);
        assert!(clamped);
    }

    #[test]
    fn restore_inner_size_minimum_beats_a_tiny_monitor() {
        let mut g = on_screen_geometry();
        g.monitor_w = 640.0;
        g.monitor_h = 480.0;
        let (w, h, _) = g.restore_inner_size();
        assert!((w - 800.0).abs() < f32::EPSILON);
        assert!((h - 600.0).abs() < f32::EPSILON);
    }

    #[test]
    fn restore_position_accepts_on_screen_rect() {
        assert_eq!(on_screen_geometry().restore_position(), Some((100.0, 60.0)));
    }

    #[test]
    fn restore_position_never_zero_clamps_negative_coords() {
        // A window straddling the left monitor edge: negative x, but the
        // title strip still reaches into the monitor.
        let mut g = on_screen_geometry();
        g.x = -400.0;
        assert_eq!(g.restore_position(), Some((-400.0, 60.0)));
    }

    #[test]
    fn restore_position_rejects_rect_past_the_right_edge() {
        let mut g = on_screen_geometry();
        g.x = 2000.0; // entirely beyond the saved 1920-wide monitor
        assert_eq!(g.restore_position(), None);
    }

    #[test]
    fn restore_position_rejects_title_strip_above_the_screen() {
        // The window body would still be visible, but the grabbable title
        // strip is entirely above the screen, so the position is discarded.
        let mut g = on_screen_geometry();
        g.y = -(TITLE_STRIP_HEIGHT + 1.0);
        assert_eq!(g.restore_position(), None);
    }

    #[test]
    fn restore_position_rejects_rect_below_the_screen() {
        let mut g = on_screen_geometry();
        g.y = 1100.0; // strip top below the 1080-tall monitor
        assert_eq!(g.restore_position(), None);
    }

    // ── peek_window_geometry ────────────────────────────────────────

    #[test]
    fn peek_window_geometry_reads_saved_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let config = AppConfig {
            window_geometry: Some(on_screen_geometry()),
            ..Default::default()
        };
        config.save(&path).unwrap();
        assert_eq!(
            AppConfig::peek_window_geometry(&path),
            Some(on_screen_geometry())
        );
    }

    #[test]
    fn peek_window_geometry_missing_file_is_none_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        assert_eq!(AppConfig::peek_window_geometry(&path), None);
        assert!(!path.exists(), "peek must not create the config file");
    }

    #[test]
    fn peek_window_geometry_broken_file_is_none_and_leaves_it_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(AppConfig::peek_window_geometry(&path), None);
        assert!(path.exists());
        assert!(
            !dir.path().join("config.json.bak").exists(),
            "peek must not move broken files aside"
        );
    }

    #[test]
    fn peek_window_geometry_filters_implausible_geometry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let mut g = on_screen_geometry();
        g.inner_w = -5.0;
        let config = AppConfig {
            window_geometry: Some(g),
            ..Default::default()
        };
        // Bypass save-time sanitize by writing the JSON directly.
        std::fs::write(&path, serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(AppConfig::peek_window_geometry(&path), None);
    }

    // ── single_instance and atomic save ─────────────────────────────

    fn dir_entry_names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn single_instance_defaults_to_off() {
        assert!(!AppConfig::default().single_instance);
    }

    #[test]
    fn peek_single_instance_reads_a_saved_true() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let config = AppConfig {
            single_instance: true,
            ..Default::default()
        };
        config.save(&path).unwrap();

        assert!(AppConfig::peek_single_instance(&path));
    }

    #[test]
    fn peek_single_instance_is_false_for_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");

        assert!(!AppConfig::peek_single_instance(&path));
        assert!(!path.exists());
    }

    #[test]
    fn peek_single_instance_is_false_for_a_broken_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "{\"single_instance\": tru}").unwrap();

        assert!(!AppConfig::peek_single_instance(&path));
    }

    #[test]
    fn peek_single_instance_is_false_when_the_field_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"current_theme": "Dark"}"#).unwrap();

        assert!(!AppConfig::peek_single_instance(&path));
    }

    #[test]
    fn save_replaces_an_existing_config_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();
        let updated = AppConfig {
            single_instance: true,
            ..Default::default()
        };

        updated.save(&path).unwrap();

        assert!(AppConfig::peek_single_instance(&path));
        assert_eq!(dir_entry_names(dir.path()), vec!["config.json".to_string()]);
    }

    #[test]
    fn save_replaces_a_stale_temp_file_left_by_an_earlier_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(AppConfig::save_temp_path(&path), b"stale").unwrap();

        AppConfig::default().save(&path).unwrap();

        assert_eq!(dir_entry_names(dir.path()), vec!["config.json".to_string()]);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<AppConfig>(&saved).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn save_through_a_symlink_keeps_the_link_and_updates_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.json");
        let link = dir.path().join("config.json");
        AppConfig::default().save(&target).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let updated = AppConfig {
            single_instance: true,
            ..Default::default()
        };

        updated.save(&link).unwrap();

        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(AppConfig::peek_single_instance(&target));
    }

    #[cfg(unix)]
    #[test]
    fn save_through_a_dangling_symlink_creates_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("config.json");
        std::os::unix::fs::symlink("real.json", &link).unwrap();

        AppConfig::default().save(&link).unwrap();

        assert!(dir.path().join("real.json").is_file());
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn save_onto_a_directory_fails_and_removes_its_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::create_dir(&path).unwrap();

        let result = AppConfig::default().save(&path);

        assert!(result.is_err());
        assert_eq!(dir_entry_names(dir.path()), vec!["config.json".to_string()]);
    }

    // ── clickable_links ─────────────────────────────────────────────

    #[test]
    fn clickable_links_defaults_to_off() {
        assert!(!AppConfig::default().clickable_links);
    }

    #[test]
    fn clickable_links_loads_off_from_a_config_without_the_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"current_theme": "Dark", "word_wrap": true}"#).unwrap();

        let config = AppConfig::load_or_create(&path);

        assert!(config.word_wrap);
        assert!(!config.clickable_links);
    }

    #[test]
    fn clickable_links_on_survives_save_and_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let config = AppConfig {
            clickable_links: true,
            ..Default::default()
        };

        config.save(&path).unwrap();
        let loaded = AppConfig::load_or_create(&path);

        assert!(loaded.clickable_links);
    }

    // ── save_changes ────────────────────────────────────────────────

    fn read_saved(path: &Path) -> AppConfig {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn with_word_wrap() -> AppConfig {
        AppConfig {
            word_wrap: true,
            ..Default::default()
        }
    }

    fn open_lock_file(path: &Path) -> File {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path(path))
            .unwrap()
    }

    #[test]
    fn save_changes_keeps_a_setting_another_window_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        with_word_wrap().save(&path).unwrap();
        let mine = AppConfig {
            workspace_sidebar_visible: true,
            ..Default::default()
        };

        mine.save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        let saved = read_saved(&path);
        assert!(saved.workspace_sidebar_visible);
        assert!(saved.word_wrap);
    }

    #[test]
    fn save_changes_without_a_base_saves_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        with_word_wrap().save(&path).unwrap();

        AppConfig::default().save_changes(None, &path).unwrap();

        assert_eq!(read_saved(&path), AppConfig::default());
    }

    #[test]
    fn save_changes_without_a_file_saves_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings").join("config.json");

        with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        assert_eq!(read_saved(&path), with_word_wrap());
    }

    #[test]
    fn save_changes_moves_an_unparsable_file_aside_and_saves_everything() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();

        with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        let backup = std::fs::read_to_string(dir.path().join("config.json.bak")).unwrap();
        assert_eq!(backup, "not json");
        assert_eq!(read_saved(&path), with_word_wrap());
    }

    #[test]
    fn save_changes_leaves_an_unparsable_file_it_cant_move_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        let backup = dir.path().join("config.json.bak");
        std::fs::create_dir(&backup).unwrap();
        std::fs::write(backup.join("keep.txt"), "x").unwrap();

        let result = with_word_wrap().save_changes(Some(&AppConfig::default()), &path);

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }

    #[test]
    fn save_changes_reports_a_file_it_cant_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::create_dir(&path).unwrap();

        let result = with_word_wrap().save_changes(Some(&AppConfig::default()), &path);

        assert!(result.is_err());
        assert!(path.is_dir());
    }

    #[test]
    fn save_changes_refuses_a_setting_with_no_saved_form() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let mine = AppConfig {
            font_size: f32::NAN,
            ..Default::default()
        };

        let result = mine.save_changes(Some(&AppConfig::default()), &path);

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn save_changes_writes_an_out_of_range_file_value_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"max_zoom_level": 1e39, "font_size": 1e39}"#).unwrap();

        with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        let saved = read_saved(&path);
        assert!(saved.word_wrap);
        assert!((saved.max_zoom_level - DEFAULT_MAX_ZOOM_LEVEL).abs() < f32::EPSILON);
        assert!((saved.font_size - 72.0).abs() < f32::EPSILON);
    }

    #[test]
    fn lock_settings_holds_the_lock_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let guard = AppConfig::lock_settings(&path).unwrap();
        let other = open_lock_file(&path);

        let while_held = other.try_lock();
        drop(guard);
        let after_drop = other.try_lock();

        assert!(matches!(while_held, Err(std::fs::TryLockError::WouldBlock)));
        assert!(after_drop.is_ok());
    }

    #[test]
    fn save_changes_waits_for_a_held_settings_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();
        let held = AppConfig::lock_settings(&path).unwrap();
        let saver = {
            let path = path.clone();
            std::thread::spawn(move || {
                with_word_wrap().save_changes(Some(&AppConfig::default()), &path)
            })
        };

        std::thread::sleep(std::time::Duration::from_millis(200));
        let finished_while_held = saver.is_finished();
        drop(held);
        saver.join().unwrap().unwrap();

        assert!(!finished_while_held);
        assert!(read_saved(&path).word_wrap);
    }

    fn put_directory_at(path: &Path) {
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join("keep.txt"), "x").unwrap();
    }

    fn parse_error_of(bytes: &[u8]) -> String {
        serde_json::from_slice::<AppConfig>(bytes)
            .unwrap_err()
            .to_string()
    }

    #[test]
    fn save_changes_reports_where_it_moved_an_unparsable_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();

        let outcome = with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        assert_eq!(
            outcome,
            SettingsSaveOutcome::MovedAside {
                backup: dir.path().join("config.json.bak"),
                parse_error: parse_error_of(b"not json"),
            }
        );
    }

    #[test]
    fn save_changes_names_the_backup_when_the_write_after_a_move_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        put_directory_at(&AppConfig::save_temp_path(&path));

        let error = with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap_err();

        let backup_path = dir.path().join("config.json.bak");
        assert_eq!(
            error.downcast_ref::<SettingsMovedAsideUnsaved>(),
            Some(&SettingsMovedAsideUnsaved {
                backup: backup_path.clone(),
                parse_error: parse_error_of(b"not json"),
            })
        );
        assert!(format!("{error:#}").starts_with(&format!(
            "The unparsable settings file was moved to {}, but the settings couldn't be written: ",
            backup_path.display()
        )));
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "not json");
        assert!(!path.exists());
    }

    #[test]
    fn save_changes_over_a_valid_file_reports_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();

        let outcome = with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        assert_eq!(outcome, SettingsSaveOutcome::Saved);
    }

    #[test]
    fn save_changes_keeps_the_parse_error_when_it_cant_move_the_file_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        put_directory_at(&dir.path().join("config.json.bak"));

        let error = with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap_err();

        assert!(format!("{error:#}").contains(&parse_error_of(b"not json")));
    }

    #[test]
    fn save_changes_moves_a_file_that_isnt_utf8_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let bytes = [0xff, 0xfe, 0x00];
        std::fs::write(&path, bytes).unwrap();

        let outcome = with_word_wrap()
            .save_changes(Some(&AppConfig::default()), &path)
            .unwrap();

        assert!(matches!(outcome, SettingsSaveOutcome::MovedAside { .. }));
        assert_eq!(
            std::fs::read(dir.path().join("config.json.bak")).unwrap(),
            bytes
        );
    }

    // ── load under the settings lock ────────────────────────────────

    #[test]
    fn lock_path_appends_lock_to_the_settings_file_name() {
        let path = Path::new("settings").join("rust-pad.json");

        assert_eq!(
            lock_path(&path),
            Path::new("settings").join("rust-pad.json.lock")
        );
    }

    #[test]
    fn load_creates_the_default_only_after_taking_the_settings_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        let held = AppConfig::lock_settings(&path).unwrap();
        let loader = {
            let path = path.clone();
            std::thread::spawn(move || AppConfig::load_or_create_with_report(&path))
        };

        std::thread::sleep(std::time::Duration::from_millis(200));
        let finished_while_held = loader.is_finished();
        let created_while_held = path.exists();
        with_word_wrap().save(&path).unwrap();
        drop(held);
        let (loaded, _) = loader.join().unwrap();

        assert!(!finished_while_held);
        assert!(!created_while_held);
        assert!(loaded.word_wrap);
        assert!(read_saved(&path).word_wrap);
    }

    #[test]
    fn load_moves_a_broken_file_aside_only_after_taking_the_settings_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        let held = AppConfig::lock_settings(&path).unwrap();
        let loader = {
            let path = path.clone();
            std::thread::spawn(move || AppConfig::load_or_create_with_report(&path))
        };

        std::thread::sleep(std::time::Duration::from_millis(200));
        let finished_while_held = loader.is_finished();
        with_word_wrap().save(&path).unwrap();
        drop(held);
        let (loaded, report) = loader.join().unwrap();

        assert!(!finished_while_held);
        assert!(loaded.word_wrap);
        assert_eq!(report.parse_error, None);
        assert!(!dir.path().join("config.json.bak").exists());
    }

    #[test]
    fn load_without_the_settings_lock_creates_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        put_directory_at(&lock_path(&path));
        assert!(AppConfig::lock_settings(&path).is_err());

        let (loaded, report) = AppConfig::load_or_create_with_report(&path);

        assert_eq!(loaded, AppConfig::default());
        assert_eq!(report, ConfigLoadReport::default());
        assert!(!path.exists());
    }

    #[test]
    fn load_without_the_settings_lock_leaves_a_broken_file_and_blocks_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        put_directory_at(&lock_path(&path));
        assert!(AppConfig::lock_settings(&path).is_err());

        let (_, report) = AppConfig::load_or_create_with_report(&path);

        assert!(report.parse_error.is_some());
        assert!(report.save_blocked);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
        assert!(!dir.path().join("config.json.bak").exists());
    }

    #[test]
    fn load_without_the_settings_lock_leaves_a_file_it_cant_read_and_blocks_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        put_directory_at(&path);
        put_directory_at(&lock_path(&path));
        assert!(AppConfig::lock_settings(&path).is_err());

        let (_, report) = AppConfig::load_or_create_with_report(&path);

        assert!(report.read_error.is_some());
        assert_eq!(report.parse_error, None);
        assert!(report.save_blocked);
        assert!(path.is_dir());
        assert!(!dir.path().join("config.json.bak").exists());
    }

    #[test]
    fn load_of_a_valid_file_takes_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        AppConfig::default().save(&path).unwrap();

        AppConfig::load_or_create_with_report(&path);

        assert_eq!(dir_entry_names(dir.path()), vec!["config.json".to_string()]);
    }

    #[test]
    fn load_reports_a_broken_file_it_cant_move_aside_and_blocks_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, "not json").unwrap();
        put_directory_at(&dir.path().join("config.json.bak"));

        let (_, report) = AppConfig::load_or_create_with_report(&path);

        assert!(report.parse_error.is_some());
        assert!(report.save_blocked);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }

    #[test]
    fn load_leaves_a_file_it_cant_read_in_place_and_blocks_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        put_directory_at(&path);

        let (_, report) = AppConfig::load_or_create_with_report(&path);

        assert!(report.read_error.is_some());
        assert_eq!(report.parse_error, None);
        assert!(report.save_blocked);
        assert!(path.is_dir());
        assert!(!dir.path().join("config.json.bak").exists());
    }

    #[test]
    fn sanitize_replaces_a_max_zoom_that_isnt_finite() {
        let mut positive = AppConfig {
            max_zoom_level: f32::INFINITY,
            ..Default::default()
        };
        let mut negative = AppConfig {
            max_zoom_level: f32::NEG_INFINITY,
            ..Default::default()
        };
        let mut below_one = AppConfig {
            max_zoom_level: -2.0,
            ..Default::default()
        };

        positive.sanitize();
        negative.sanitize();
        below_one.sanitize();

        assert!((positive.max_zoom_level - DEFAULT_MAX_ZOOM_LEVEL).abs() < f32::EPSILON);
        assert!((negative.max_zoom_level - DEFAULT_MAX_ZOOM_LEVEL).abs() < f32::EPSILON);
        assert!((below_one.max_zoom_level - 1.0).abs() < f32::EPSILON);
    }
}
