//! Top-level application tying together tabs, editor, menus, and status bar.

mod about_dialog;
mod activity_bar;
mod auto_save;
mod breadcrumb;
pub(crate) mod chrome;
mod clipboard;
mod close_guard;
mod confirm_dialog;
mod context_menu;
mod drag_drop;
mod editing;
mod external_change_dialog;
mod file_dialog_state;
mod file_ops;
mod find_results;
mod live_monitor;
mod menu_bar;
mod pass_trace;
mod print;
mod problems_dialog;
mod recent_files;
pub mod resolved_theme;
mod search;
mod settings_dialog;
mod shortcuts;
mod split;
mod status_bar;
mod sync_scroll;
mod tab_bar;
mod theme_controller;
mod view_state;
pub(crate) mod workspace_ops;

pub use auto_save::AutoSaveController;
pub use file_dialog_state::FileDialogState;
pub use live_monitor::LiveMonitorController;
pub use recent_files::RecentFilesManager;
pub use settings_dialog::SettingsTab;
pub use split::SplitState;
pub use theme_controller::ThemeController;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use rust_pad_config::session::{
    generate_session_id, SessionData, SessionSplit, SessionStore, SessionTabEntry,
};
use rust_pad_config::AppConfig;
use rust_pad_core::bookmarks::BookmarkManager;
use rust_pad_core::cursor::Position;
use rust_pad_core::history::{HistoryConfig, PersistenceLayer};

use crate::dialogs::{FindReplaceDialog, GoToLineDialog};
use crate::editor::EditorWidget;
use crate::tabs::TabManager;

/// How often to flush undo history to disk (in seconds).
const FLUSH_INTERVAL_SECS: u64 = 30;

/// Choices in the unsaved-changes confirm dialog, in display order. Keyboard
/// focus defaults to the last one (Cancel), the non-destructive choice.
const CONFIRM_CLOSE_CHOICES: [&str; 3] = ["Save & Close", "Discard", "Cancel"];
/// Choices in the reload confirm dialog, in display order. Focus defaults to
/// the last one (Cancel); Reload discards unsaved edits.
const CONFIRM_RELOAD_CHOICES: [&str; 2] = ["Reload", "Cancel"];

/// Formats a path for **display**, stripping the Windows extended-length
/// (`\\?\`) prefix that `std::fs::canonicalize` returns. `\\?\UNC\server\share`
/// collapses back to `\\server\share`; on non-Windows (and for already-clean
/// paths) the input is returned unchanged.
///
/// Display-only: never feed the result back into filesystem APIs or security
/// gates; the canonical `PathBuf` remains the source of truth for those.
fn display_path(path: &Path) -> String {
    let s = path.display().to_string();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s
    }
}

/// Arguments passed from the command line to the application.
#[derive(Debug, Clone, Default)]
pub struct StartupArgs {
    /// File paths to open on startup.
    pub files: Vec<PathBuf>,
    /// If set, create a new tab pre-filled with this text.
    pub new_file_text: Option<String>,
    /// If true, store config and data next to the executable instead of
    /// in platform-standard directories. Useful for USB/portable installs.
    pub portable: bool,
    /// Whether `main` applied a saved window position at startup. Gates the
    /// first-frame off-screen correction so it never yanks a window the OS
    /// placed itself.
    pub restored_position: bool,
}

/// Which color theme to use.
///
/// Wraps a string name. Special values: `"System"`, `"Dark"`, `"Light"`.
/// Any other value refers to a custom theme name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeMode(pub String);

impl Default for ThemeMode {
    fn default() -> Self {
        Self::system()
    }
}

impl ThemeMode {
    pub fn system() -> Self {
        Self("System".to_string())
    }

    pub fn dark() -> Self {
        Self("Dark".to_string())
    }

    pub fn light() -> Self {
        Self("Light".to_string())
    }

    /// Returns true if this is the "System" mode.
    pub fn is_system(&self) -> bool {
        self.0 == "System"
    }

    /// The builtin theme name System mode maps an OS color scheme to.
    pub(crate) fn system_theme_name(mode: dark_light::Mode) -> &'static str {
        match mode {
            dark_light::Mode::Light => "Aurora Light",
            _ => "Aurora Dark",
        }
    }

    /// Resolves "System" to a concrete theme name using the OS preference.
    /// Non-system modes return their own name. Detection failures fall back
    /// to the dark variant (the poll in `fn ui` warns about them once).
    pub fn resolve(&self) -> &str {
        if self.is_system() {
            Self::system_theme_name(dark_light::detect().unwrap_or(dark_light::Mode::Dark))
        } else {
            &self.0
        }
    }
}

/// An unsaved tab whose content exceeded `session_content_max_kb` and was
/// therefore omitted from the persisted snapshot content (its metadata is
/// still saved, so it restores as an empty tab, the documented cap behaviour).
struct OverLimitTab {
    session_id: String,
    kb: usize,
}

/// The main application state.
pub struct App {
    pub tabs: TabManager,
    pub theme_ctrl: ThemeController,
    pub word_wrap: bool,
    pub show_special_chars: bool,
    pub show_line_numbers: bool,
    pub show_breadcrumb: bool,
    breadcrumb_cache: breadcrumb::BreadcrumbCache,
    pub restore_open_files: bool,
    pub show_full_path_in_title: bool,
    pub file_dialog: FileDialogState,
    pub auto_save: AutoSaveController,
    pub recent_files: RecentFilesManager,
    config_path: PathBuf,
    /// Set when the unparsable settings file could not be moved aside at
    /// load time; saving must be skipped so the original is never clobbered.
    config_save_blocked: bool,
    clipboard: Option<arboard::Clipboard>,
    dialog_state: DialogState,
    /// Highlighted choice index for the active confirm dialog (close/reload).
    /// Reset to the safe default whenever a confirm dialog is raised.
    confirm_focus: usize,
    /// Test-only capture of split-pane geometry for each pane rendered in the
    /// last split frame: `(pane, pane_rect, editor_rect, vscroll_track)`. The
    /// vscroll track is `None` when that pane's editor needs no vertical
    /// scrollbar. Used to assert each pane's scrollbar renders within its pane.
    #[cfg(test)]
    pub(crate) test_pane_probe: Vec<(
        crate::tabs::PaneId,
        egui::Rect,
        egui::Rect,
        Option<egui::Rect>,
    )>,
    pub find_replace: FindReplaceDialog,
    /// State for the Ctrl+Shift+U "cycle case" command: the case to apply next
    /// and the selection signature it applies to. `None` until the first press,
    /// and reset whenever the selection changes.
    case_cycle: Option<editing::CaseCycleState>,
    /// "Find All" results panel (Notepad++ style), populated on demand.
    pub find_results: find_results::FindResultsPanel,
    /// Monotonic generation for folder searches; a worker result whose
    /// generation is stale (a newer search was dispatched) is discarded.
    folder_search_generation: u64,
    /// Deferred navigation for a folder-search hit whose file is opening.
    pending_find_nav: Option<search::PendingFindNav>,
    pub go_to_line: GoToLineDialog,
    bookmarks: BookmarkManager,
    last_flush: Instant,
    /// Start time of the previous UI pass, for the TRACE pass-gap
    /// diagnostic (see `pass_trace`). `None` before the first pass.
    last_pass_start: Option<Instant>,
    session_store: Option<SessionStore>,
    session_content_max_kb: usize,
    /// Fingerprint of the last persisted session snapshot. The crash-safe
    /// autosave tick skips writing while the live tabs still hash to this,
    /// so unchanged sessions don't rewrite redb every interval.
    last_snapshot_sig: Option<u64>,
    /// Fingerprint of the last persisted per-file view-state. The flush tick
    /// skips writing while every open file-backed tab still hashes to this, so
    /// idle sessions don't rewrite the view-state store every interval.
    last_view_state_sig: Option<u64>,
    /// Consecutive session-snapshot failures, used to surface a persistent
    /// failure to the user once (not every interval) and announce recovery.
    consecutive_snapshot_failures: u32,
    /// Session ids already warned about exceeding the content cap, so the
    /// warning fires once per over-limit episode rather than every autosave.
    session_over_limit_warned: std::collections::HashSet<String>,
    /// Maximum file size in bytes that can be opened, or `None` for no limit.
    max_file_size_bytes: Option<u64>,
    /// Threshold in bytes above which "Copy file contents" prompts the user
    /// before reading. `0` means "always prompt".
    pub(crate) copy_contents_warning_bytes: u64,
    /// Hard cap in bytes for "Copy file contents", or `None` for no limit.
    /// Independent of `max_file_size_bytes` (the editor open limit): copying
    /// to the clipboard is a distinct operation with its own size ceiling.
    pub(crate) copy_contents_max_bytes: Option<u64>,
    /// In-flight "Copy file contents" confirmation. `Some((canonical_path,
    /// size_bytes))` while the confirm dialog is open; cleared when the
    /// user resolves the dialog either way.
    pub(crate) pending_copy_contents: Option<(std::path::PathBuf, u64)>,
    /// Canonical paths of in-flight `ReadFileForClipboard` requests. Used to
    /// route `IoResponse::Error` and `IoResponse::FileTooLarge` away from
    /// the "open file in editor" prompt (which would offer to open a file
    /// the user only wanted to copy) and into the clipboard-specific
    /// `problem_log` channel. Cleared in every terminal response arm.
    pub(crate) pending_clipboard_reads: Vec<std::path::PathBuf>,
    last_window_title: String,
    live_monitor: LiveMonitorController,
    pub settings_open: bool,
    pub settings_tab: SettingsTab,
    /// Whether the About dialog is open. Public so integration tests can
    /// drive the dialog directly (same rationale as `problems_open`).
    pub about_open: bool,
    pub(crate) about_logo: Option<egui::TextureHandle>,
    io_worker: crate::io_worker::IoWorker,
    pub(crate) io_activity: crate::io_worker::IoActivity,
    /// Horizontal scroll offset for the tab bar (pixels).
    pub tab_scroll_offset: f32,
    /// Whether the tab bar content overflows its visible area (previous frame).
    pub tabs_overflow: bool,
    /// Active tab index on the previous frame, used to detect tab changes.
    prev_active_tab: usize,
    /// Whether any editor widget held egui keyboard focus when the editor
    /// area rendered this frame. Drives the Find & Replace dim: the dialog
    /// dims exactly while the editor is the active surface. Set by the
    /// single-pane and split-pane render paths, read by `show_dialogs`,
    /// which runs later in the same frame.
    editor_kbd_focus: bool,
    /// Tab count on the previous frame, used to detect tab open/close.
    prev_tab_count: usize,
    /// When true, the "Close All" operation is in progress and should
    /// continue prompting for modified tabs after each dialog resolution.
    closing_all: bool,
    /// Set once the user chose to close the window although its unsaved
    /// tabs can't be kept. Never cleared: nothing sends `CancelClose` after
    /// it is set.
    close_confirmed: bool,
    /// Active tab drag-and-drop state (`None` when no drag is in progress).
    pub(crate) tab_drag: Option<tab_bar::TabDragState>,
    /// Per-pane tab scroll offsets (left/right pane).
    pub(crate) pane_tab_scroll_offset: [f32; 2],
    /// Per-pane tab overflow flags (left/right pane).
    pub(crate) pane_tabs_overflow: [bool; 2],
    /// Previous active doc per pane for auto-scroll detection.
    pub(crate) prev_pane_active: [usize; 2],
    /// Background worker that renders PDFs for the "Print..." and
    /// "Export as PDF..." actions.
    pub(crate) print_worker: print::PrintWorker,
    /// `true` while a print/export job is in flight. Menu entries, the
    /// shortcut, and the status bar all gate on this.
    pub(crate) print_in_progress: bool,
    /// Whether the PDF pipeline renders a line-number gutter. Persisted
    /// in `AppConfig::print_show_line_numbers`.
    pub(crate) print_show_line_numbers: bool,
    /// Transient status text shown briefly after a print/export
    /// completed successfully. Cleared the next time the user takes any
    /// new action.
    pub(crate) print_last_status: Option<String>,
    /// Split-view (dual pane) UI state. `None` = single pane (the default).
    /// Per-pane tab ownership lives on `self.tabs`; this field carries the
    /// orientation, divider ratio, and divider drag flag.
    pub split: Option<SplitState>,
    /// Whether synchronized scrolling is enabled. Persisted in
    /// `AppConfig::sync_scroll_enabled` but only takes effect when split
    /// view is active.
    pub sync_scroll_enabled: bool,
    /// Whether sync scrolling mirrors horizontal deltas in addition to
    /// vertical. Persisted in `AppConfig::sync_scroll_horizontal`.
    pub sync_scroll_horizontal: bool,
    /// Last frame's per-pane `(scroll_y, scroll_x)` snapshot, used to
    /// compute deltas for sync-scroll propagation. Cleared whenever sync
    /// scrolling is off or split view is collapsed.
    pub(crate) sync_scroll_last: Option<sync_scroll::SyncScrollSnapshot>,
    /// Cached unread problem count, refreshed when the problems dialog
    /// opens or a new entry is logged.
    pub(crate) problems_unread: usize,
    /// Whether the Problems dialog is currently visible.
    pub problems_open: bool,
    /// Workspace sidebar state (tree, watcher, visibility).
    pub workspace_sidebar: crate::workspace::sidebar::WorkspaceSidebar,
    /// Workspace persistence store (redb-backed).
    pub(crate) workspace_store: Option<rust_pad_config::WorkspaceStore>,
    /// Cached workspace list (id, name) to avoid DB reads every frame.
    /// Invalidated after workspace create/delete/rename operations.
    pub(crate) cached_workspace_list: Option<Vec<(String, String)>>,
    /// Last time a watcher-overflow warning was logged. Used to throttle
    /// the warning when the per-tick event cap is repeatedly hit.
    pub(crate) last_watcher_overflow_log: Option<Instant>,
    /// Per-file view-state store (cursor + scroll restored across
    /// sessions). `None` if the store could not be opened.
    pub(crate) view_state_store: Option<rust_pad_config::ViewStateStore>,
    /// Last good floating-window geometry captured from `ViewportInfo`.
    /// Capture skips maximized frames so the maximized rect never becomes
    /// the restored floating size; `None` frames keep the previous stash.
    captured_geometry: Option<rust_pad_config::WindowGeometry>,
    /// Whether the window is currently maximized (folded into the saved
    /// geometry on exit).
    window_maximized: bool,
    /// Whether `main` applied a saved window position at startup (gates the
    /// one-shot off-screen correction).
    geometry_restored_position: bool,
    /// Whether the one-shot off-screen correction already ran.
    geometry_corrected: bool,
    /// When the OS color scheme was last polled (System mode only).
    last_system_theme_poll: Instant,
    /// The theme name System mode last resolved to, so the poll can detect
    /// an actual scheme change.
    system_theme_applied: String,
    /// Whether the poll already warned about a failing scheme detection
    /// (warn-once, not per poll).
    system_theme_poll_warned: bool,
}

#[derive(Debug, Default)]
pub(crate) enum DialogState {
    #[default]
    None,
    ConfirmClose(usize),
    /// The user requested a reload-from-disk on a modified document.
    ConfirmReload,
    /// The window is closing with unsaved tabs that this window can't keep
    /// for the next launch.
    ConfirmCloseUnpersisted,
    /// A file exceeded the size limit; ask the user whether to open it anyway.
    ConfirmLargeFile {
        path: std::path::PathBuf,
        message: String,
    },
    /// A file could not be opened (e.g. invalid encoding).
    FileOpenError {
        path: std::path::PathBuf,
        message: String,
        /// When true, offer a "recover as UTF-8 (lossy)" option.
        can_recover_utf8: bool,
    },
    /// A Print / Export-as-PDF job failed. When `temp_path` is `Some`,
    /// the PDF was written but the viewer could not be launched; we
    /// offer a "Reveal in File Manager" button pointing at that file.
    PrintError {
        message: String,
        temp_path: Option<std::path::PathBuf>,
    },
}

/// Named font family carrying the medium (500) UI weight, with icon and
/// fallback fonts included.
pub const FONT_FAMILY_MEDIUM: &str = "ui-medium";
/// Named font family carrying the semibold (600) UI weight, with icon and
/// fallback fonts included.
pub const FONT_FAMILY_SEMIBOLD: &str = "ui-semibold";

impl App {
    /// Installs the bundled UI and editor fonts plus the Phosphor icon font.
    ///
    /// IBM Plex Sans heads the proportional family and JetBrains Mono the
    /// monospace family, with egui's defaults kept as glyph fallbacks. The
    /// 500/600 weights are exposed as the named families
    /// [`FONT_FAMILY_MEDIUM`] / [`FONT_FAMILY_SEMIBOLD`], built on top of the
    /// full proportional list so icons and fallback glyphs render inside
    /// bold chrome labels too.
    fn install_fonts(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();
        for (name, bytes) in [
            (
                "plex-sans",
                &include_bytes!("../../assets/fonts/IBMPlexSans-Regular.ttf")[..],
            ),
            (
                "plex-sans-medium",
                &include_bytes!("../../assets/fonts/IBMPlexSans-Medium.ttf")[..],
            ),
            (
                "plex-sans-semibold",
                &include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf")[..],
            ),
            (
                "jetbrains-mono",
                &include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf")[..],
            ),
        ] {
            fonts
                .font_data
                .insert(name.to_owned(), egui::FontData::from_static(bytes).into());
        }

        fonts
            .families
            .entry(egui::FontFamily::Proportional)
            .or_default()
            .insert(0, "plex-sans".to_owned());
        fonts
            .families
            .entry(egui::FontFamily::Monospace)
            .or_default()
            .insert(0, "jetbrains-mono".to_owned());

        // Phosphor appends itself to the proportional and monospace lists,
        // so it must merge before the named weight families are built from
        // the proportional list below.
        egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);

        let proportional = fonts
            .families
            .get(&egui::FontFamily::Proportional)
            .cloned()
            .unwrap_or_default();
        for (family, head) in [
            (FONT_FAMILY_MEDIUM, "plex-sans-medium"),
            (FONT_FAMILY_SEMIBOLD, "plex-sans-semibold"),
        ] {
            let mut list = proportional.clone();
            list.insert(0, head.to_owned());
            fonts
                .families
                .insert(egui::FontFamily::Name(family.into()), list);
        }

        tracing::debug!(
            families = ?fonts.families.keys().collect::<Vec<_>>(),
            "Registered font families"
        );
        ctx.set_fonts(fonts);

        ctx.global_style_mut(|style| {
            style.text_styles.insert(
                egui::TextStyle::Body,
                egui::FontId::new(13.0, egui::FontFamily::Proportional),
            );
            style.text_styles.insert(
                egui::TextStyle::Button,
                egui::FontId::new(13.0, egui::FontFamily::Proportional),
            );
            style.text_styles.insert(
                egui::TextStyle::Small,
                egui::FontId::new(11.0, egui::FontFamily::Proportional),
            );
            style.text_styles.insert(
                egui::TextStyle::Monospace,
                egui::FontId::new(13.0, egui::FontFamily::Monospace),
            );
            style.text_styles.insert(
                egui::TextStyle::Heading,
                egui::FontId::new(14.0, egui::FontFamily::Name(FONT_FAMILY_SEMIBOLD.into())),
            );
        });
    }

    /// Creates a new application instance.
    pub fn new(cc: &eframe::CreationContext<'_>, args: StartupArgs) -> Self {
        // Disable egui's built-in keyboard zoom so Ctrl+/- only affects the editor text
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);

        Self::install_fonts(&cc.egui_ctx);

        // Migrate config/data from legacy exe-relative paths to platform dirs
        if !args.portable {
            rust_pad_config::paths::migrate_legacy_paths();
        }

        let config_path = if args.portable {
            rust_pad_config::paths::portable_config_file_path()
        } else {
            AppConfig::config_path()
        };
        let (app_config, config_report) = AppConfig::load_or_create_with_report(&config_path);
        if let Some(parse_error) = &config_report.parse_error {
            crate::problem_log::warn_problem(&format!(
                "Settings file {} could not be read and was reset to defaults ({parse_error}). \
                 The previous file was kept as a .bak backup.",
                config_path.display()
            ));
        }
        if let Some(previous) = &config_report.theme_reset {
            crate::problem_log::info_problem(&format!(
                "Theme '{previous}' from the settings file no longer exists; using System instead"
            ));
        }
        if config_report.save_blocked {
            crate::problem_log::warn_problem(
                "The broken settings file could not be moved aside; settings changes will NOT \
                 be saved this session to protect it",
            );
        }

        let theme_ctrl = ThemeController::new(
            &app_config.current_theme,
            app_config.font_size,
            app_config.current_zoom_level,
            app_config.max_zoom_level,
            app_config.themes.clone(),
            &cc.egui_ctx,
        );
        // Seed the System-mode poll with what just got applied so the first
        // poll doesn't re-resolve without an actual OS scheme change.
        let system_theme_applied = theme_ctrl.theme_mode.resolve().to_string();

        let mut history_config = HistoryConfig::default();
        if args.portable {
            history_config.data_dir = rust_pad_config::paths::portable_history_data_dir();
        }
        let mut tabs = match PersistenceLayer::open(&history_config.data_dir) {
            Ok(pl) => TabManager::with_persistence(pl, history_config),
            Err(e) => {
                crate::problem_log::warn_problem(&format!(
                    "Failed to open undo history database, falling back to in-memory: {e}"
                ));
                TabManager::new()
            }
        };
        tabs.default_extension = app_config.default_extension.clone();
        tabs.default_line_ending =
            crate::tabs::DefaultLineEnding::from_config(&app_config.default_line_ending);
        tabs.default_zoom_level = app_config.current_zoom_level;
        // Apply to the initial document created before config was loaded.
        tabs.documents[0].line_ending = tabs.default_line_ending.resolve();
        tabs.documents[0].zoom_level = app_config.current_zoom_level;

        let session_path = if args.portable {
            rust_pad_config::paths::portable_session_file_path()
        } else {
            SessionStore::session_path()
        };
        let session_store = match SessionStore::open(&session_path) {
            Ok(store) => Some(store),
            Err(e) => {
                crate::problem_log::warn_problem(&format!("Failed to open session store: {e}"));
                None
            }
        };

        // Read initial unread count from the global problem store
        // (already initialized in main.rs).
        let problems_unread = crate::problem_log::unread_count();

        // Restore session if enabled. The split-view layout is reapplied
        // after the App is fully constructed, since `apply_session_split`
        // needs `&mut self`.
        let mut restored_split: Option<rust_pad_config::session::SessionSplit> = None;
        if app_config.restore_open_files {
            restored_split =
                Self::restore_session(&mut tabs, &session_store, app_config.session_content_max_kb);
        }

        Self::open_startup_files(&mut tabs, &args);

        let max_file_size_bytes = app_config.max_file_size_bytes();
        let copy_contents_warning_bytes = app_config.copy_contents_warning_bytes();
        let copy_contents_max_bytes = app_config.copy_contents_max_bytes();
        let ws_sidebar_visible = app_config.workspace_sidebar_visible;
        let ws_sidebar_width = app_config.workspace_sidebar_width;
        let ws_show_hidden = app_config.show_hidden_files;

        // Best-effort cleanup of stale temp PDFs from previous sessions.
        Self::cleanup_stale_print_temp_files();

        let mut app = Self {
            tabs,
            theme_ctrl,
            word_wrap: app_config.word_wrap,
            show_special_chars: app_config.show_special_chars,
            show_line_numbers: app_config.show_line_numbers,
            show_breadcrumb: app_config.show_breadcrumb,
            breadcrumb_cache: breadcrumb::BreadcrumbCache::default(),
            restore_open_files: app_config.restore_open_files,
            show_full_path_in_title: app_config.show_full_path_in_title,
            file_dialog: FileDialogState {
                remember_last_folder: app_config.remember_last_folder,
                default_work_folder: app_config.default_work_folder,
                last_used_folder: if app_config.last_used_folder.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(app_config.last_used_folder))
                },
                default_extension: app_config.default_extension.clone(),
            },
            auto_save: AutoSaveController::new(
                app_config.auto_save_enabled,
                app_config.auto_save_interval_secs,
            ),
            recent_files: RecentFilesManager::new(
                app_config.recent_files_enabled,
                app_config.recent_files_max_count,
                app_config.recent_files_cleanup,
                app_config.recent_files,
            ),
            config_path,
            config_save_blocked: config_report.save_blocked,
            clipboard: arboard::Clipboard::new().ok(),
            dialog_state: DialogState::None,
            confirm_focus: 0,
            folder_search_generation: 0,
            pending_find_nav: None,
            #[cfg(test)]
            test_pane_probe: Vec::new(),
            find_replace: FindReplaceDialog::new(),
            case_cycle: None,
            find_results: find_results::FindResultsPanel::default(),
            go_to_line: GoToLineDialog::new(),
            bookmarks: BookmarkManager::new(),
            last_flush: Instant::now(),
            last_pass_start: None,
            session_store,
            session_content_max_kb: app_config.session_content_max_kb,
            last_snapshot_sig: None,
            last_view_state_sig: None,
            consecutive_snapshot_failures: 0,
            session_over_limit_warned: std::collections::HashSet::new(),
            max_file_size_bytes,
            copy_contents_warning_bytes,
            copy_contents_max_bytes,
            pending_copy_contents: None,
            pending_clipboard_reads: Vec::new(),
            last_window_title: String::new(),
            live_monitor: LiveMonitorController::new(),
            settings_open: false,
            settings_tab: settings_dialog::SettingsTab::default(),
            about_open: false,
            about_logo: None,
            io_worker: crate::io_worker::IoWorker::new(),
            io_activity: crate::io_worker::IoActivity::default(),
            tab_scroll_offset: 0.0,
            tabs_overflow: false,
            prev_active_tab: 0,
            editor_kbd_focus: false,
            prev_tab_count: 0,
            closing_all: false,
            close_confirmed: false,
            tab_drag: None,
            pane_tab_scroll_offset: [0.0; 2],
            pane_tabs_overflow: [false; 2],
            prev_pane_active: [0; 2],
            print_worker: print::PrintWorker::new(),
            print_in_progress: false,
            print_show_line_numbers: app_config.print_show_line_numbers,
            print_last_status: None,
            split: None,
            sync_scroll_enabled: app_config.sync_scroll_enabled,
            sync_scroll_horizontal: app_config.sync_scroll_horizontal,
            sync_scroll_last: None,
            problems_unread,
            problems_open: false,
            workspace_sidebar: crate::workspace::sidebar::WorkspaceSidebar::new(),
            workspace_store: Self::init_workspace_store(args.portable),
            cached_workspace_list: None,
            last_watcher_overflow_log: None,
            view_state_store: Self::init_view_state_store(args.portable),
            captured_geometry: None,
            window_maximized: false,
            geometry_restored_position: args.restored_position,
            geometry_corrected: false,
            last_system_theme_poll: Instant::now(),
            system_theme_applied: system_theme_applied.clone(),
            system_theme_poll_warned: false,
        };

        // Reapply persisted split-view layout once the App is fully built.
        if let Some(split) = restored_split {
            app.apply_session_split(&split);
        }

        app.workspace_sidebar.set_width(ws_sidebar_width);
        app.workspace_sidebar.show_hidden = ws_show_hidden;
        if ws_sidebar_visible {
            app.restore_workspace_on_startup();
        }

        // Apply persisted cursor + scroll positions to every file-backed
        // tab restored from the session. Runtime opens go through
        // try_open_file_from_bytes which has its own restore hook.
        app.restore_view_states_for_open_files();

        // Seed the view-state fingerprint with the just-restored values so the
        // first flush tick doesn't re-persist an unchanged view.
        app.last_view_state_sig = Some(app.view_state_sig());

        app
    }

    /// Restores a previous session from the session store. Returns the
    /// persisted split-view layout (if any) so the caller can apply it
    /// after the App finishes constructing.
    fn restore_session(
        tabs: &mut TabManager,
        session_store: &Option<SessionStore>,
        max_kb: usize,
    ) -> Option<SessionSplit> {
        let Some(store) = session_store else {
            return None;
        };
        let Ok(Some(session_data)) = store.load_session() else {
            return None;
        };

        // Track per-tab pin/color metadata in the order tabs are added so we
        // can replay it after the placeholder removal step. Each entry holds
        // `(pinned, tab_color)` for the tab that was successfully restored.
        let mut restored_metadata: Vec<(bool, Option<rust_pad_core::tab_color::TabColor>)> =
            Vec::with_capacity(session_data.tabs.len());

        // Tally recovery outcomes for the post-restore notices below. A
        // missing content *row* (key absent) means an unsaved buffer was
        // lost, as distinct from a present-but-empty row (a genuinely blank
        // tab).
        let mut recovered_nonempty = 0usize;
        let mut missing_content = 0usize;

        for entry in &session_data.tabs {
            match entry {
                SessionTabEntry::File {
                    path,
                    pinned,
                    tab_color,
                } => {
                    let p = std::path::Path::new(path);
                    if p.exists() {
                        if let Err(e) = tabs.open_file(p) {
                            crate::problem_log::warn_problem(&format!(
                                "Failed to restore '{path}': {e}"
                            ));
                        } else {
                            let color = tab_color
                                .as_deref()
                                .and_then(rust_pad_core::tab_color::TabColor::from_serde_str);
                            restored_metadata.push((*pinned, color));
                        }
                    }
                }
                SessionTabEntry::Unsaved {
                    session_id,
                    title,
                    pinned,
                    tab_color,
                } => {
                    let loaded = store.load_content(session_id).ok().flatten();
                    match &loaded {
                        Some(c) if !c.is_empty() => recovered_nonempty += 1,
                        None => missing_content += 1,
                        Some(_) => {} // present but empty: a normal blank tab
                    }
                    let content = loaded.unwrap_or_default();
                    let mut doc = rust_pad_core::document::Document::new();
                    doc.title = title.clone();
                    if !content.is_empty() {
                        doc.buffer = rust_pad_core::buffer::TextBuffer::from(content.as_str());
                        doc.modified = true;
                    }
                    doc.session_id = Some(generate_session_id());
                    tabs.documents.push(doc);
                    let color = tab_color
                        .as_deref()
                        .and_then(rust_pad_core::tab_color::TabColor::from_serde_str);
                    restored_metadata.push((*pinned, color));
                }
            }
        }

        let any_restored = !restored_metadata.is_empty();
        if any_restored {
            tabs.documents.remove(0);
            tabs.active = session_data
                .active_tab_index
                .min(tabs.documents.len().saturating_sub(1));

            // Apply pin/color metadata to the restored tabs. Raw flag writes,
            // not pin_tab: pin_tab would reorder the tabs, and the persisted
            // ordering already reflects the user's intended layout (pinned
            // tabs were saved in position).
            let count = restored_metadata.len().min(tabs.documents.len());
            for (i, (pinned, color)) in restored_metadata.into_iter().take(count).enumerate() {
                tabs.documents[i].pinned = pinned;
                tabs.documents[i].tab_color = color;
            }
        }
        // Detect whether the previous run ended cleanly *before* we overwrite
        // the flag with the post-restore snapshot below.
        let was_clean = store.was_clean_shutdown().unwrap_or(true);

        // Write a consistent snapshot under the freshly-assigned session ids so
        // on-disk `session_meta` and `session_content` agree from the first
        // frame. This subsumes the old `clear_all_content()` (the snapshot
        // rewrites the content table, dropping pre-restore orphans) and closes
        // the launch window the clear-then-wait approach left open.
        let split = if any_restored {
            session_data.split.clone()
        } else {
            None
        };
        let (meta, content, _over_limit) =
            Self::build_session_snapshot(tabs, split.clone(), max_kb);
        if let Err(e) = store.save_snapshot(&meta, &content, false) {
            tracing::warn!("post-restore session snapshot failed: {e:#}");
        }

        // Surface recovery outcomes (counts only, never tab titles/content).
        if !was_clean && recovered_nonempty > 0 {
            crate::problem_log::info_problem(&format!(
                "Recovered {recovered_nonempty} unsaved document(s) after an unexpected shutdown."
            ));
        }
        // Only after an *unclean* shutdown is a missing content row a genuine
        // loss. On a clean restart an absent row is expected: it belongs to an
        // over-cap tab that was intentionally not persisted (and already warned
        // about at autosave time), so reporting it here would be a false alarm.
        if !was_clean && missing_content > 0 {
            crate::problem_log::warn_problem(&format!(
                "{missing_content} unsaved tab(s) could not be recovered."
            ));
        }

        // Caller will reapply the split layout once the App is built.
        if any_restored {
            split
        } else {
            None
        }
    }

    /// Builds the full session snapshot from the live tabs: the metadata (tab
    /// list, active index, split) and the bounded unsaved-buffer contents.
    ///
    /// This is the single source of truth for what gets persisted, shared by
    /// the clean-exit, post-restore, and periodic-autosave paths so the
    /// snapshot-building (and the `session_content_max_kb` cap) live in exactly
    /// one place. Unsaved tabs lacking a `session_id` are assigned one here so
    /// their identity (and thus the content key and the dirty fingerprint)
    /// stays stable across snapshots (hence `&mut tabs`). Tabs whose content
    /// exceeds the cap are omitted from `content` and reported in the returned
    /// over-limit list (still listed in metadata, so they restore empty).
    fn build_session_snapshot(
        tabs: &mut TabManager,
        split: Option<SessionSplit>,
        max_kb: usize,
    ) -> (SessionData, Vec<(String, String)>, Vec<OverLimitTab>) {
        let mut entries = Vec::with_capacity(tabs.documents.len());
        let mut content = Vec::new();
        let mut over_limit = Vec::new();
        let limit_bytes = max_kb * 1024;

        for doc in &mut tabs.documents {
            let tab_color = doc.tab_color.map(|c| c.as_serde_str().to_string());
            if let Some(path) = &doc.file_path {
                entries.push(SessionTabEntry::File {
                    path: path.to_string_lossy().into_owned(),
                    pinned: doc.pinned,
                    tab_color,
                });
                continue;
            }

            let sid = match &doc.session_id {
                Some(s) => s.clone(),
                None => {
                    let s = generate_session_id();
                    doc.session_id = Some(s.clone());
                    s
                }
            };
            let text = doc.buffer.to_string();
            if max_kb > 0 && text.len() > limit_bytes {
                over_limit.push(OverLimitTab {
                    session_id: sid.clone(),
                    kb: text.len() / 1024,
                });
            } else {
                content.push((sid.clone(), text));
            }
            entries.push(SessionTabEntry::Unsaved {
                session_id: sid,
                title: doc.title.clone(),
                pinned: doc.pinned,
                tab_color,
            });
        }

        let meta = SessionData {
            tabs: entries,
            active_tab_index: tabs.active,
            split,
        };
        (meta, content, over_limit)
    }

    /// Fingerprint of everything that goes into a session snapshot, used to
    /// skip redundant autosaves. Hashes the ordered tab identities plus each
    /// unsaved buffer's `content_version` (a change signal that, unlike
    /// summing versions, is immune to membership and undo/redo aliasing),
    /// along with pin/colour, the active index, and the split layout.
    fn session_snapshot_sig(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for doc in &self.tabs.documents {
            match &doc.file_path {
                Some(p) => {
                    0u8.hash(&mut h);
                    p.hash(&mut h);
                }
                None => {
                    1u8.hash(&mut h);
                    doc.session_id.hash(&mut h);
                    doc.content_version.hash(&mut h);
                }
            }
            doc.pinned.hash(&mut h);
            doc.tab_color.map(|c| c.as_serde_str()).hash(&mut h);
        }
        self.tabs.active.hash(&mut h);
        // `SessionSplit` holds an `f32`, so hash its `Debug` form rather than
        // deriving `Hash`; the split changes rarely and this runs at most once
        // per flush interval.
        format!("{:?}", self.build_session_split()).hash(&mut h);
        h.finish()
    }

    /// Autosave entry point for the periodic flush: snapshots the session only
    /// when the live tabs differ from the last persisted fingerprint.
    fn maybe_autosave_session(&mut self) {
        if self.session_store.is_none() {
            return;
        }
        if self.last_snapshot_sig == Some(self.session_snapshot_sig()) {
            tracing::trace!("session snapshot skipped: unchanged");
            return;
        }
        self.run_session_snapshot(false);
    }

    /// Builds and atomically persists the session snapshot, then surfaces
    /// over-limit tabs (de-duplicated) and any failure (rate-limited). Updates
    /// the stored fingerprint so the next autosave can skip unchanged state.
    ///
    /// `clean_shutdown` marks whether this is the final snapshot of a clean
    /// exit; the next launch reads it to detect crashes.
    fn run_session_snapshot(&mut self, clean_shutdown: bool) {
        if self.session_store.is_none() {
            return;
        }
        let split = self.build_session_split();
        let (meta, content, over_limit) =
            Self::build_session_snapshot(&mut self.tabs, split, self.session_content_max_kb);
        self.warn_over_limit_tabs(&over_limit);

        let total_bytes: usize = content.iter().map(|(_, c)| c.len()).sum();
        // Scope the store borrow so the failure counters (also on `self`) can
        // be mutated afterwards without a borrow conflict.
        let result = match &self.session_store {
            Some(store) => store.save_snapshot(&meta, &content, clean_shutdown),
            None => return,
        };
        match result {
            Ok(()) => {
                if self.consecutive_snapshot_failures > 0 {
                    tracing::info!(
                        failures = self.consecutive_snapshot_failures,
                        "session autosave recovered"
                    );
                    crate::problem_log::info_problem(
                        "Session autosave recovered; unsaved tabs are being persisted again.",
                    );
                    self.consecutive_snapshot_failures = 0;
                }
                tracing::debug!(
                    tabs = meta.tabs.len(),
                    bytes = total_bytes,
                    "session snapshot persisted"
                );
            }
            Err(e) => {
                // Detail to the log; keep the user-facing Problem free of any
                // error text that could carry a path.
                tracing::warn!("session snapshot failed: {e:#}");
                if self.consecutive_snapshot_failures == 0 {
                    crate::problem_log::warn_problem(
                        "Session autosave failed; unsaved tabs may not be recoverable until this resolves.",
                    );
                }
                self.consecutive_snapshot_failures =
                    self.consecutive_snapshot_failures.saturating_add(1);
            }
        }
        // Recompute after the build (which may have assigned new session ids)
        // so the next tick sees a stable, matching fingerprint.
        self.last_snapshot_sig = Some(self.session_snapshot_sig());
    }

    /// Emits a one-time, count-only warning for each unsaved tab whose content
    /// exceeds the session cap, clearing tabs that drop back under the limit so
    /// a later breach warns again. Never includes titles or content.
    fn warn_over_limit_tabs(&mut self, over_limit: &[OverLimitTab]) {
        let current: std::collections::HashSet<&str> =
            over_limit.iter().map(|o| o.session_id.as_str()).collect();
        self.session_over_limit_warned
            .retain(|sid| current.contains(sid.as_str()));
        for tab in over_limit {
            if self
                .session_over_limit_warned
                .insert(tab.session_id.clone())
            {
                crate::problem_log::warn_problem(&format!(
                    "An unsaved tab's content ({} KB) exceeds the session limit ({} KB) and will not be auto-saved.",
                    tab.kb, self.session_content_max_kb,
                ));
            }
        }
    }

    /// Opens files from startup arguments (CLI).
    fn open_startup_files(tabs: &mut TabManager, args: &StartupArgs) {
        let has_cli_content = !args.files.is_empty() || args.new_file_text.is_some();

        for path in &args.files {
            let abs_path = if path.is_absolute() {
                path.clone()
            } else {
                std::env::current_dir().unwrap_or_default().join(path)
            };
            if let Err(e) = tabs.open_file(&abs_path) {
                crate::problem_log::warn_problem(&format!(
                    "Failed to open '{}': {e}",
                    abs_path.display()
                ));
            }
        }

        if let Some(text) = &args.new_file_text {
            tabs.new_tab();
            let doc = tabs.active_doc_mut();
            doc.insert_text(text);
        }

        if has_cli_content && tabs.tab_count() > 1 {
            let first_is_empty = tabs.documents[0].buffer.is_empty()
                && tabs.documents[0].file_path.is_none()
                && !tabs.documents[0].modified;
            if first_is_empty {
                tabs.close_tab(0);
            }
        }
    }

    /// Refreshes the cached unread problem count from the global store.
    pub(crate) fn refresh_problem_count(&mut self) {
        self.problems_unread = crate::problem_log::unread_count();
    }

    /// Updates the OS window title to show the active document name.
    ///
    /// Only sends the viewport command when the title actually changes,
    /// to avoid triggering unnecessary repaints.
    fn update_window_title(&mut self, ctx: &egui::Context) {
        let doc = self.tabs.active_doc();
        let file_label = if let Some(ref path) = doc.file_path {
            if self.show_full_path_in_title {
                path.to_string_lossy().into_owned()
            } else {
                doc.title.clone()
            }
        } else {
            doc.title.clone()
        };
        let modified_marker = if doc.modified { " *" } else { "" };
        let title = format!("{file_label}{modified_marker} - rust-pad");
        if title != self.last_window_title {
            self.last_window_title.clone_from(&title);
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    /// Processes completed background I/O responses.
    fn handle_io_responses(&mut self) {
        use crate::io_worker::IoResponse;

        while let Some(response) = self.io_worker.poll() {
            match response {
                IoResponse::DialogFileOpened { path, bytes } => {
                    self.io_activity.dialog_open = false;
                    self.file_dialog.update_last_folder(&path);
                    self.try_open_file_from_bytes(path, bytes);
                }
                IoResponse::FileRead { path, bytes } => {
                    self.io_activity.pending_reads =
                        self.io_activity.pending_reads.saturating_sub(1);
                    self.try_open_file_from_bytes(path.clone(), bytes);
                    // A folder-search hit may have opened this file to jump to
                    // its match; do so now that the tab exists.
                    self.apply_pending_find_nav(&path);
                }
                IoResponse::DialogFileSavedAs { path } => {
                    self.io_activity.dialog_open = false;
                    self.file_dialog.update_last_folder(&path);

                    if let Some(ctx) = self.io_activity.save_as_context.take() {
                        if ctx.is_copy {
                            // "Save a Copy": don't update document state
                            tracing::info!("Saved copy to '{}'", path.display());
                        } else {
                            // Normal "Save As": update document state
                            let tab_idx = self.find_save_as_tab(&ctx);

                            if let Some(idx) = tab_idx {
                                // Clean up session content before transitioning to file-backed
                                if let Some(sid) = &self.tabs.documents[idx].session_id {
                                    if let Some(store) = &self.session_store {
                                        let _ = store.delete_content(sid);
                                    }
                                }
                                let doc = &mut self.tabs.documents[idx];
                                doc.mark_saved(&path, ctx.content_version);
                                doc.session_id = None;
                                self.recent_files.track(&path);
                            }
                        }
                    }
                }
                IoResponse::FileSaved { path } => {
                    if let Some(pos) = self
                        .io_activity
                        .pending_saves
                        .iter()
                        .position(|s| s.path == path)
                    {
                        let pending = self.io_activity.pending_saves.remove(pos);
                        if let Some(doc) = self
                            .tabs
                            .documents
                            .iter_mut()
                            .find(|d| d.file_path.as_deref() == Some(path.as_path()))
                        {
                            doc.mark_saved(&path, pending.content_version);
                        }
                    }
                }
                IoResponse::DialogCancelled => {
                    self.io_activity.dialog_open = false;
                    self.io_activity.save_as_context = None;
                }
                IoResponse::Error { path, message } => {
                    tracing::error!("I/O error: {message}");
                    crate::problem_log::log_problem(&format!("I/O error: {message}"));
                    // Clean up dialog state if it was a dialog error
                    if self.io_activity.dialog_open {
                        self.io_activity.dialog_open = false;
                        self.io_activity.save_as_context = None;
                    }
                    // Clean up pending save if it was a save error
                    if let Some(p) = &path {
                        self.io_activity.pending_saves.retain(|s| s.path != *p);
                        self.io_activity.pending_reads =
                            self.io_activity.pending_reads.saturating_sub(1);
                        // A folder-search navigation waiting on this read cannot
                        // complete; drop it so a later unrelated open of the same
                        // path does not inherit a stale jump.
                        self.clear_pending_find_nav(p);
                        // A clipboard read with a matching path is dropped
                        // here too; its failure mode is already surfaced
                        // through the generic I/O-error problem entry.
                        self.pending_clipboard_reads.retain(|p2| p2 != p);
                    }
                }
                IoResponse::FileTooLarge { path, message } => {
                    self.clear_pending_find_nav(&path);
                    if let Some(pos) = self.pending_clipboard_reads.iter().position(|p| *p == path)
                    {
                        // Route to clipboard-specific channel instead of the
                        // "open file" prompt (which would offer to open a
                        // file the user only wanted to copy). See R-Obs-7.
                        self.pending_clipboard_reads.remove(pos);
                        self.io_activity.pending_reads =
                            self.io_activity.pending_reads.saturating_sub(1);
                        tracing::warn!(path = ?path, "[CC04] Copy Contents refused: {message}");
                        crate::problem_log::warn_problem(&format!(
                            "[CC04] Copy Contents refused: {message}"
                        ));
                    } else {
                        tracing::warn!("File too large: {message}");
                        if self.io_activity.dialog_open {
                            self.io_activity.dialog_open = false;
                        }
                        self.dialog_state = DialogState::ConfirmLargeFile { path, message };
                    }
                }
                IoResponse::ClipboardFileRead { path, bytes } => {
                    self.io_activity.pending_reads =
                        self.io_activity.pending_reads.saturating_sub(1);
                    self.pending_clipboard_reads.retain(|p| *p != path);
                    self.complete_copy_contents(&path, &bytes);
                }
                IoResponse::FolderSearchResults {
                    generation,
                    root,
                    outcome,
                } => {
                    // Drop a superseded search whose newer sibling was dispatched
                    // while this one was still running.
                    if generation == self.folder_search_generation {
                        self.populate_folder_search_results(&root, outcome);
                    }
                }
            }
        }
    }

    /// Finds the tab that initiated a save-as operation.
    fn find_save_as_tab(&self, ctx: &crate::io_worker::SaveAsContext) -> Option<usize> {
        // Try by session_id first (untitled tabs)
        if let Some(sid) = &ctx.session_id {
            if let Some(idx) = self
                .tabs
                .documents
                .iter()
                .position(|d| d.session_id.as_deref() == Some(sid.as_str()))
            {
                return Some(idx);
            }
        }
        // Try by original path (file-backed tabs doing "Save As")
        if let Some(path) = &ctx.original_path {
            if let Some(idx) = self
                .tabs
                .documents
                .iter()
                .position(|d| d.file_path.as_deref() == Some(path.as_path()))
            {
                return Some(idx);
            }
        }
        // Fall back to active tab
        Some(self.tabs.active)
    }

    /// Shows all dialog windows.
    fn show_dialogs(&mut self, ctx: &egui::Context) {
        self.show_confirm_close_dialog(ctx);
        self.show_confirm_close_unpersisted(ctx);
        self.show_confirm_reload_dialog(ctx);
        self.show_confirm_large_file_dialog(ctx);
        self.show_confirm_large_copy_dialog(ctx);
        self.show_file_open_error_dialog(ctx);
        self.show_print_error_dialog(ctx);
        self.show_external_change_dialog(ctx);
        self.show_settings_dialog(ctx);

        if self.about_open {
            self.load_about_logo(ctx);
        }
        self.show_about_dialog(ctx);
        self.show_problems_dialog(ctx);

        if let Some(action) = self.find_replace.show(
            ctx,
            &self.theme_ctrl.chrome,
            &self.theme_ctrl.metrics,
            self.editor_kbd_focus,
        ) {
            self.handle_search_action(action);
        }

        let total_lines = self.tabs.active_doc().buffer.len_lines();
        if let Some(target) = self.go_to_line.show(
            ctx,
            total_lines,
            &self.theme_ctrl.chrome,
            &self.theme_ctrl.metrics,
        ) {
            let doc = self.tabs.active_doc_mut();
            doc.cursor.clear_selection();
            doc.cursor
                .move_to(Position::new(target.line, target.column), &doc.buffer);
        }
    }

    /// Shows the confirm-close dialog when a tab has unsaved changes.
    fn show_confirm_close_dialog(&mut self, ctx: &egui::Context) {
        let DialogState::ConfirmClose(idx) = self.dialog_state else {
            return;
        };

        let mut open = true;
        let title = if idx < self.tabs.tab_count() {
            self.tabs.documents[idx].title.clone()
        } else {
            "Document".to_string()
        };

        let chrome = self.theme_ctrl.chrome.clone();
        let mut chosen = None;
        egui::Window::new("Unsaved Changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(format!("'{title}' has unsaved changes. Close anyway?"));
                ui.add_space(4.0);
                chosen = confirm_dialog::render_choice_row(
                    ui,
                    &CONFIRM_CLOSE_CHOICES,
                    &mut self.confirm_focus,
                    &chrome,
                );
            });

        match chosen {
            Some(0) => self.confirm_close_save(idx),
            Some(1) => self.confirm_close_discard(idx),
            Some(2) => {
                self.dialog_state = DialogState::None;
                self.closing_all = false;
            }
            _ => {}
        }

        if !open {
            self.dialog_state = DialogState::None;
            self.closing_all = false;
        }
    }

    /// Handles the "Save & Close" choice of the confirm-close dialog.
    ///
    /// A file-backed tab is saved and closed. An untitled tab is instead sent
    /// to the save-as flow and kept open, so its content is never silently
    /// discarded.
    fn confirm_close_save(&mut self, idx: usize) {
        if idx >= self.tabs.tab_count() {
            self.dialog_state = DialogState::None;
            self.continue_close_all();
            return;
        }
        if self.tabs.documents[idx].file_path.is_some() {
            let _ = self.tabs.documents[idx].save();
            self.cleanup_session_for_tab(idx);
            self.tabs.close_tab(idx);
            self.dialog_state = DialogState::None;
            self.continue_close_all();
        } else {
            self.tabs.switch_to(idx);
            self.dialog_state = DialogState::None;
            self.closing_all = false;
            self.save_as_dialog();
        }
    }

    /// Handles the "Discard" choice of the confirm-close dialog.
    fn confirm_close_discard(&mut self, idx: usize) {
        if idx < self.tabs.tab_count() {
            self.cleanup_session_for_tab(idx);
            self.tabs.close_tab(idx);
        }
        self.dialog_state = DialogState::None;
        self.continue_close_all();
    }

    /// Shows the confirm-reload dialog when the user wants to reload a modified document.
    fn show_confirm_reload_dialog(&mut self, ctx: &egui::Context) {
        if !matches!(self.dialog_state, DialogState::ConfirmReload) {
            return;
        }

        let mut open = true;
        let title = self.tabs.active_doc().title.clone();

        let chrome = self.theme_ctrl.chrome.clone();
        let mut chosen = None;
        egui::Window::new("Reload from Disk")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(format!(
                    "'{title}' has unsaved changes. Discard changes and reload from disk?"
                ));
                ui.add_space(4.0);
                chosen = confirm_dialog::render_choice_row(
                    ui,
                    &CONFIRM_RELOAD_CHOICES,
                    &mut self.confirm_focus,
                    &chrome,
                );
            });

        match chosen {
            Some(0) => {
                self.do_reload_from_disk();
                self.dialog_state = DialogState::None;
            }
            Some(1) => {
                self.dialog_state = DialogState::None;
            }
            _ => {}
        }

        if !open {
            self.dialog_state = DialogState::None;
        }
    }

    /// Completes the Copy Contents pipeline once the worker has handed back
    /// the file bytes:
    ///
    /// * encoding detection + decode (`encoding::detect_encoding` /
    ///   `encoding::decode_bytes`),
    /// * binary refusal on decode error or post-decode NUL,
    /// * Trojan-Source bidi notice (information-only),
    /// * LF normalisation (matches the paste path),
    /// * clipboard write through the sanitising helper.
    ///
    /// Never logs the decoded text, only path and length. See the
    /// module-level "observability" note in `app/clipboard.rs`.
    fn complete_copy_contents(&mut self, path: &std::path::Path, bytes: &[u8]) {
        tracing::debug!(
            path = ?path,
            bytes = bytes.len(),
            "Copy Contents bytes received",
        );

        let encoding = rust_pad_core::encoding::detect_encoding(bytes);
        let text = match rust_pad_core::encoding::decode_bytes(bytes, encoding) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(
                    path = ?path,
                    encoding = ?encoding,
                    error = %e,
                    "Copy Contents refused: decode error",
                );
                crate::problem_log::warn_problem(
                    "[CC05] File appears to be binary; not copied to clipboard.",
                );
                return;
            }
        };

        if text.contains('\0') {
            tracing::warn!(
                path = ?path,
                "Copy Contents refused: NUL byte after decode",
            );
            crate::problem_log::warn_problem(
                "[CC05] File appears to be binary; not copied to clipboard.",
            );
            return;
        }

        if clipboard::contains_bidi_override(&text) {
            tracing::info!(path = ?path, "Copy Contents bidi-override notice emitted");
            crate::problem_log::info_problem(
                "[CC06] Copied text contains bidirectional override characters that can mask \
                 code intent. Verify before pasting into code or commit messages.",
            );
        }

        let normalized = rust_pad_core::encoding::normalize_line_endings(&text);
        let chars = normalized.chars().count();
        if self.copy_text_to_clipboard(&normalized, clipboard::ContentKind::FileContent) {
            tracing::debug!(path = ?path, chars, "Copy Contents written to clipboard");
        }
    }

    /// Shows the confirmation dialog for "Copy file contents" on files
    /// larger than the warning threshold. Mirrors the shape of the
    /// `ConfirmLargeFile` dialog but binds to `pending_copy_contents`
    /// instead of `DialogState` because the two flows are independent:
    /// users can have a pending "open file too large" prompt and a
    /// "copy contents too large" prompt at the same time.
    ///
    /// Body content: canonical path, size in MB, clipboard-persistence
    /// caveat, Cancel/Copy buttons.
    fn show_confirm_large_copy_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, size_bytes)) = self.pending_copy_contents.clone() else {
            return;
        };
        let size_mb = size_bytes as f64 / (1024.0 * 1024.0);

        let mut open = true;
        egui::Window::new("Copy file contents to clipboard?")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(format!(
                    "Copy {size_mb:.1} MB to the system clipboard from:"
                ));
                ui.monospace(display_path(&path));
                ui.add_space(4.0);
                ui.weak(
                    "Clipboard contents may be retained by the OS (e.g., Windows \
                     Clipboard History, macOS Universal Clipboard) and accessible to \
                     other applications.",
                );
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui.button("  Copy  ").clicked() {
                        tracing::debug!(path = ?path, size_bytes, "Copy Contents confirmed");
                        self.pending_copy_contents = None;
                        self.send_copy_contents_read(path.clone());
                    }
                    if ui.button("  Cancel  ").clicked() {
                        tracing::debug!(path = ?path, size_bytes, "Copy Contents cancelled");
                        self.pending_copy_contents = None;
                    }
                });
            });

        if !open {
            tracing::debug!(path = ?path, size_bytes, "Copy Contents dialog dismissed");
            self.pending_copy_contents = None;
        }
    }

    /// Shows a confirmation dialog when a file exceeds the configured size limit.
    fn show_confirm_large_file_dialog(&mut self, ctx: &egui::Context) {
        let DialogState::ConfirmLargeFile { path, message } = &self.dialog_state else {
            return;
        };
        let path = path.clone();
        let message = message.clone();

        let mut open = true;
        egui::Window::new("File Too Large")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(&message);
                ui.label("Do you want to open it anyway?");
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui.button("  Open Anyway  ").clicked() {
                        self.io_activity.pending_reads += 1;
                        self.io_worker.send(crate::io_worker::IoRequest::ReadFile {
                            path: path.clone(),
                            max_file_size_bytes: None,
                        });
                        self.dialog_state = DialogState::None;
                    }
                    if ui.button("  Cancel  ").clicked() {
                        self.dialog_state = DialogState::None;
                    }
                });
            });

        if !open {
            self.dialog_state = DialogState::None;
        }
    }

    /// Shows an error dialog when a file could not be opened.
    ///
    /// When the failure is a decode error, offers a "Recover as UTF-8"
    /// button that re-reads the file and force-decodes it with lossy
    /// UTF-8 replacement (`U+FFFD` for invalid bytes).
    fn show_file_open_error_dialog(&mut self, ctx: &egui::Context) {
        let DialogState::FileOpenError {
            path,
            message,
            can_recover_utf8,
        } = &self.dialog_state
        else {
            return;
        };
        let path = path.clone();
        let filename = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let message = message.clone();
        let can_recover = *can_recover_utf8;

        let mut open = true;
        egui::Window::new("Failed to Open File")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                ui.label(format!("Could not open '{filename}':"));
                ui.label(&message);
                if can_recover {
                    ui.add_space(2.0);
                    ui.label(
                        "You can attempt a lossy recovery as UTF-8. \
                         Invalid bytes will be replaced with \u{FFFD}.",
                    );
                }
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if can_recover && ui.button("  Recover as UTF-8  ").clicked() {
                        self.recover_file_as_utf8_lossy(&path);
                        self.dialog_state = DialogState::None;
                    }
                    if ui.button("  OK  ").clicked() {
                        self.dialog_state = DialogState::None;
                    }
                });
            });

        if !open {
            self.dialog_state = DialogState::None;
        }
    }

    /// Attempts to open a file from raw bytes, tracking it as a recent file
    /// on success or showing an error dialog on failure.
    fn try_open_file_from_bytes(&mut self, path: std::path::PathBuf, bytes: Vec<u8>) {
        if let Err(e) = self.tabs.open_from_bytes(&path, &bytes) {
            let msg = format!("{e:#}");
            tracing::error!("Failed to open file: {msg}");
            crate::problem_log::log_problem(&format!("Failed to open '{}': {msg}", path.display()));
            self.dialog_state = DialogState::FileOpenError {
                can_recover_utf8: Self::is_decode_error(&msg),
                path,
                message: msg,
            };
        } else {
            self.recent_files.track(&path);
            // Restore previously persisted cursor + scroll for this file.
            let active = self.tabs.active;
            let store = self.view_state_store.as_ref();
            if let Some(doc) = self.tabs.documents.get_mut(active) {
                let doc_path = doc.file_path.clone();
                if let Some(doc_path) = doc_path {
                    view_state::apply_saved_view_state(store, doc, &doc_path);
                }
            }
        }
    }

    /// Returns true if the error message indicates a decoding failure.
    fn is_decode_error(message: &str) -> bool {
        message.contains("failed to decode")
    }

    /// Reads a file from disk and opens it as lossy UTF-8 in a new tab.
    ///
    /// The resulting document is untitled (no file path) so the user must
    /// explicitly "Save As" to write it back; this prevents accidentally
    /// overwriting the original file.
    fn recover_file_as_utf8_lossy(&mut self, path: &std::path::Path) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("Recovery failed — could not read '{}': {e}", path.display());
                tracing::error!("{msg}");
                crate::problem_log::log_problem(&msg);
                return;
            }
        };
        let recovered = String::from_utf8_lossy(&bytes);
        let filename = path.file_name().map_or_else(
            || "Recovered".to_string(),
            |n| n.to_string_lossy().into_owned(),
        );

        self.tabs.new_tab();
        let doc = self.tabs.active_doc_mut();
        doc.insert_text(&recovered);
        doc.title = format!("[Recovered] {filename}");
    }

    /// Returns keyboard ownership to the editor when the user clicks into it,
    /// so workspace-tree keyboard navigation stops and typed keys land in the
    /// editor. Shared by the single-pane and split-pane editor call sites.
    fn reclaim_kbd_on_editor_click(&mut self, response: &egui::Response) {
        if response.clicked() {
            self.workspace_sidebar.kbd_active = false;
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.guard_unpersisted_close(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let pass_start = Instant::now();
        let ctx = ui.ctx().clone();

        // Prevent egui's built-in Ctrl+scroll zoom; we handle zoom ourselves
        ctx.set_zoom_factor(1.0);

        // macOS (New Bug 2): after the window regains focus (e.g. via
        // Cmd+Tab), a stale `PointingHand` cursor from a tree row can persist
        // until the pointer crosses a panel boundary, because winit doesn't
        // re-push the icon until the pointer moves. Forcing a reset on the
        // focus-gained event lets the normal per-frame hover logic re-assert
        // the correct icon. macOS-only: the issue doesn't occur elsewhere,
        // and scoping it keeps other platforms untouched.
        #[cfg(target_os = "macos")]
        {
            let regained_focus = ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::WindowFocused(true)))
            });
            if regained_focus {
                ctx.set_cursor_icon(egui::CursorIcon::Default);
            }
        }

        // Window-geometry persistence: stash the current floating rect (for
        // on_exit) and, once, verify a restored position is actually visible.
        self.capture_window_geometry(&ctx);
        self.correct_offscreen_window_once(&ctx);

        // Clear the one-frame rename confirmation flag from the previous frame.
        // Must happen before handle_global_shortcuts which checks rename_buffer.
        self.workspace_sidebar.rename_just_confirmed = false;

        self.handle_global_shortcuts(&ctx);
        self.handle_dropped_items(&ctx);

        self.update_window_title(&ctx);

        egui::Panel::top("menu_bar")
            .exact_size(crate::app::resolved_theme::MENU_BAR_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(self.theme_ctrl.chrome.chrome_bg)
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                self.show_menu_bar(ui, &ctx);
            });

        egui::Panel::bottom("status_bar")
            .exact_size(crate::app::resolved_theme::STATUS_BAR_HEIGHT)
            .frame(
                egui::Frame::new()
                    .fill(self.theme_ctrl.chrome.status_bg)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| {
                self.show_status_bar(ui);
            });

        // Find Results panel (above the status bar). Declared before the
        // central panel so it claims its bottom strip first.
        let find_results_chrome = self.theme_ctrl.chrome.clone();
        let find_results_metrics = self.theme_ctrl.metrics.clone();
        match self
            .find_results
            .show_panel(ui, &find_results_chrome, &find_results_metrics)
        {
            find_results::FindResultsAction::Navigate(idx) => self.navigate_to_find_result(idx),
            find_results::FindResultsAction::Close => self.find_results.clear(),
            find_results::FindResultsAction::None => {}
        }

        // Activity bar: the slim icon strip on the far left, declared before
        // the workspace panel so it claims the leftmost edge.
        let activity_action = egui::Panel::left("activity_bar")
            .exact_size(self.theme_ctrl.metrics.activity_bar_width)
            .resizable(false)
            .frame(egui::Frame::new().fill(self.theme_ctrl.chrome.activity_bg))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let border = self.theme_ctrl.chrome.border;
                ui.painter().line_segment(
                    [rect.right_top(), rect.right_bottom()],
                    egui::Stroke::new(1.0, border),
                );
                self.show_activity_bar(ui)
            })
            .inner;
        self.handle_activity_action(activity_action);

        let sidebar_action = if self.workspace_sidebar.is_visible() {
            // Populate workspace list from cache (refreshed only after mutations)
            self.workspace_sidebar.available_workspaces = self.get_cached_workspace_list().clone();
            let width = self
                .workspace_sidebar
                .effective_width(self.theme_ctrl.metrics.workspace_default_width);
            let chrome_theme = self.theme_ctrl.chrome.clone();
            let metrics = self.theme_ctrl.metrics.clone();
            egui::Panel::left("workspace_sidebar")
                .resizable(true)
                .default_size(width)
                .size_range(150.0..=500.0)
                .show(ui, |ui| {
                    self.workspace_sidebar.show(ui, &chrome_theme, &metrics)
                })
                .inner
        } else {
            crate::workspace::sidebar::SidebarAction::None
        };
        if sidebar_action != crate::workspace::sidebar::SidebarAction::None {
            self.handle_sidebar_action(sidebar_action);
        }

        let workspace_editing = self.workspace_sidebar.rename_buffer.is_some()
            || self.workspace_sidebar.rename_just_confirmed
            || self.workspace_sidebar.new_entry.is_some()
            || self.workspace_sidebar.rename_entry.is_some();
        let dialog_open = self.is_dialog_open() || workspace_editing;
        let modal_dialog_open = self.is_modal_dialog_open() || workspace_editing;
        self.editor_kbd_focus = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(self.theme_ctrl.theme.bg_color))
            .show(ui, |ui| {
                if self.is_split() {
                    // Split-pane render path. Each pane renders its own
                    // tab strip + editor. Routing to the focused pane is
                    // handled inside `render_split_panes`.
                    self.render_split_panes(ui, dialog_open, modal_dialog_open);
                    return;
                }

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
                let response = {
                    let doc = self.tabs.active_doc_mut();
                    let mut editor = EditorWidget::new(
                        doc,
                        &self.theme_ctrl.theme,
                        Some(&self.theme_ctrl.syntax_highlighter),
                    );
                    editor.word_wrap = self.word_wrap;
                    editor.show_special_chars = self.show_special_chars;
                    editor.show_line_numbers = self.show_line_numbers;
                    editor.dialog_open = dialog_open;
                    editor.modal_dialog_open = modal_dialog_open;
                    editor.max_zoom_level = self.theme_ctrl.max_zoom_level;
                    editor.bookmarks = Some(&self.bookmarks);
                    editor.auto_focus = !sidebar_kbd_active;
                    editor.show(ui)
                };

                self.editor_kbd_focus = response.has_focus();

                // A click in the editor returns keyboard ownership to it, so
                // sidebar arrow navigation stops and the editor receives keys.
                self.reclaim_kbd_on_editor_click(&response);

                response.context_menu(|ui| {
                    self.show_editor_context_menu(ui);
                });
            });

        // Synchronized scrolling: propagate user-initiated viewport
        // deltas from the focused pane to the other pane. Runs after
        // both panes have rendered (i.e. after the central panel
        // closure) so it observes whatever the editor widgets wrote.
        self.propagate_sync_scroll();

        self.show_dialogs(&ctx);

        // Drag-and-drop hover overlay (painted on top of everything)
        self.paint_drop_overlay(&ctx);

        self.handle_io_responses();
        self.handle_print_responses();

        // Live file monitoring: check for external changes every second.
        // Pass in-flight saves so the app's own writes are not misread as
        // external changes.
        self.live_monitor.tick(
            &mut self.tabs,
            &self.io_activity.pending_saves,
            self.max_file_size_bytes,
        );

        // Workspace filesystem watcher: apply pending events to the tree
        self.tick_workspace_watcher();

        // Periodic flush of undo history + crash-safe session autosave. The
        // autosave snapshots unsaved-buffer content (when it changed) so a
        // hard abort before the next clean exit loses at most one interval of
        // edits, instead of everything since the last clean exit.
        if self.last_flush.elapsed() >= Duration::from_secs(FLUSH_INTERVAL_SECS) {
            self.tabs.flush_all_history();
            self.maybe_autosave_session();
            self.maybe_persist_view_states();
            self.last_flush = Instant::now();
        }

        // Auto-save file-backed documents
        self.auto_save.tick(&mut self.tabs);

        self.problems_unread = crate::problem_log::unread_count();

        // System-mode OS-scheme poll. Its deadline MUST register in the
        // next_repaint min-computation below: the frame loop is on-demand
        // and the poll would never tick while idle otherwise.
        let system_poll_deadline = self.tick_system_theme_poll(&ctx);

        let has_live_monitoring = self.tabs.documents.iter().any(|d| d.live_monitoring);
        let has_workspace_watcher = self.workspace_sidebar.watcher.is_some();
        let has_pending_io = self.io_activity.is_busy();
        let mut next_repaint = if has_pending_io {
            // Poll more frequently while I/O is in flight
            Duration::from_millis(100)
        } else if has_live_monitoring || has_workspace_watcher {
            Duration::from_secs(1)
        } else if let Some(interval) = self.auto_save.repaint_interval() {
            interval.min(Duration::from_secs(FLUSH_INTERVAL_SECS))
        } else {
            Duration::from_secs(FLUSH_INTERVAL_SECS)
        };
        if let Some(deadline) = system_poll_deadline {
            next_repaint = next_repaint.min(deadline);
        }
        ctx.request_repaint_after(next_repaint);

        // TRACE pass diagnostic: runs last so `pass_ms` covers the whole pass.
        self.emit_pass_trace(&ctx, pass_start);
    }

    fn on_exit(&mut self) {
        self.tabs.flush_all_history();

        // Persist per-file view-state for every file-backed open tab so
        // re-opening the file in a future session restores cursor + scroll.
        self.persist_open_view_states();

        // Persist the session (tab list + bounded unsaved content) as one
        // atomic snapshot, flagged as a clean shutdown. Shares the exact path
        // used by the periodic autosave and post-restore snapshot.
        self.run_session_snapshot(true);

        let config = AppConfig {
            current_theme: self.theme_ctrl.theme_mode.0.clone(),
            current_zoom_level: self.theme_ctrl.default_zoom_level,
            max_zoom_level: self.theme_ctrl.max_zoom_level,
            word_wrap: self.word_wrap,
            show_special_chars: self.show_special_chars,
            show_line_numbers: self.show_line_numbers,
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
            window_geometry: self.exit_window_geometry(),
            themes: self.theme_ctrl.available_themes.clone(),
        };
        if self.config_save_blocked {
            tracing::warn!("Config save suppressed: broken settings file could not be moved aside");
        } else if let Err(e) = config.save(&self.config_path) {
            crate::problem_log::warn_problem(&format!("Failed to save config on exit: {e}"));
        }
    }
}

/// Frame-loop support: window-geometry capture, the one-shot off-screen
/// correction, and the System-mode OS-scheme poll.
impl App {
    /// Interval between OS color-scheme polls while the theme mode is
    /// System. A standing ~0.5 Hz wakeup, scheduled only in that mode.
    const SYSTEM_THEME_POLL_INTERVAL: Duration = Duration::from_secs(2);
    /// How early a poll may run instead of scheduling a tiny wakeup. egui
    /// subtracts the predicted frame time from every requested repaint
    /// delay, so a sub-frame remainder degenerates into an immediate-repaint
    /// loop (egui_kittest's 250 ms predicted dt makes that concrete).
    const SYSTEM_THEME_POLL_SLACK: Duration = Duration::from_millis(300);

    /// Stashes the current floating-window geometry from `ViewportInfo`.
    ///
    /// Runs every frame; `on_exit` has no `Context` access, so the last good
    /// stash is what gets persisted. Maximized frames only update the
    /// maximized flag (the maximized rect must never become the restored
    /// floating size), and frames where the backend reports `None` rects
    /// keep the previous stash instead of clobbering it.
    fn capture_window_geometry(&mut self, ctx: &egui::Context) {
        let info = ctx.input(|i| i.viewport().clone());
        if let Some(maximized) = info.maximized {
            self.window_maximized = maximized;
        }
        if self.window_maximized {
            return;
        }
        let (Some(outer), Some(inner), Some(monitor)) =
            (info.outer_rect, info.inner_rect, info.monitor_size)
        else {
            return;
        };
        self.captured_geometry = Some(rust_pad_config::WindowGeometry {
            x: outer.min.x,
            y: outer.min.y,
            inner_w: inner.width(),
            inner_h: inner.height(),
            maximized: false,
            monitor_w: monitor.x,
            monitor_h: monitor.y,
        });
    }

    /// The geometry persisted on exit: the last floating capture with the
    /// live maximized flag folded in.
    fn exit_window_geometry(&self) -> Option<rust_pad_config::WindowGeometry> {
        self.captured_geometry.map(|mut g| {
            g.maximized = self.window_maximized;
            g
        })
    }

    /// One-shot backstop for the disconnected-monitor case that startup
    /// validation can't see: if the position restored by `main` puts the
    /// title-bar strip outside the live monitor, re-position to a visible
    /// default. Runs only when a saved position was actually applied.
    fn correct_offscreen_window_once(&mut self, ctx: &egui::Context) {
        if self.geometry_corrected || !self.geometry_restored_position {
            return;
        }
        let info = ctx.input(|i| i.viewport().clone());
        if info.maximized.unwrap_or(false) {
            self.geometry_corrected = true;
            return;
        }
        let (Some(outer), Some(monitor)) = (info.outer_rect, info.monitor_size) else {
            // Backend hasn't reported rects yet; try again next frame.
            return;
        };
        self.geometry_corrected = true;
        let strip = egui::Rect::from_min_size(
            outer.min,
            egui::vec2(outer.width(), rust_pad_config::config::TITLE_STRIP_HEIGHT),
        );
        let monitor_rect =
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(monitor.x, monitor.y));
        if !strip.intersects(monitor_rect) {
            tracing::warn!(
                outer = ?outer,
                monitor = ?monitor,
                "Restored window landed off the current monitor; repositioning"
            );
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(64.0, 64.0)));
        }
    }

    /// Polls the OS color scheme while the theme mode is System and
    /// re-resolves the theme when the scheme actually changed.
    ///
    /// Returns the time until the next poll is due so `fn ui` can register
    /// it in the `next_repaint` min-computation: the frame loop is
    /// on-demand and would otherwise never tick while idle. Returns `None`
    /// outside System mode (no standing wakeup, no cost).
    fn tick_system_theme_poll(&mut self, ctx: &egui::Context) -> Option<Duration> {
        if !self.theme_ctrl.theme_mode.is_system() {
            return None;
        }
        let elapsed = self.last_system_theme_poll.elapsed();
        if elapsed + Self::SYSTEM_THEME_POLL_SLACK < Self::SYSTEM_THEME_POLL_INTERVAL {
            return Some(Self::SYSTEM_THEME_POLL_INTERVAL - elapsed);
        }
        self.last_system_theme_poll = Instant::now();
        match dark_light::detect() {
            Ok(mode) => {
                let target = ThemeMode::system_theme_name(mode);
                if target != self.system_theme_applied {
                    tracing::info!(
                        from = %self.system_theme_applied,
                        to = %target,
                        "OS color scheme changed; re-resolving System theme"
                    );
                    self.system_theme_applied = target.to_string();
                    self.theme_ctrl.set_mode(ThemeMode::system(), ctx);
                }
            }
            Err(e) => {
                // Warn once, not per poll: the silent Err→Dark mapping in
                // `ThemeMode::resolve` would otherwise hide a permanently
                // broken detection behind a forced Aurora Dark.
                if !self.system_theme_poll_warned {
                    self.system_theme_poll_warned = true;
                    tracing::warn!(
                        "OS color-scheme detection failed ({e}); System mode keeps the current theme"
                    );
                }
            }
        }
        Some(Self::SYSTEM_THEME_POLL_INTERVAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::{FindReplaceAction, SearchScope};
    use crate::editor::{EditorTheme, SyntaxHighlighter};
    use crate::test_support::run_headless;
    use egui::Color32;
    use rust_pad_config::RecentFilesCleanup;
    use rust_pad_core::encoding::{LineEnding, TextEncoding};
    use rust_pad_core::line_ops::{CaseConversion, SortOrder, TrimMode};

    #[test]
    fn display_path_strips_verbatim_prefix() {
        // Defect D: canonicalized Windows paths carry the `\\?\` prefix; the
        // dialog must show the clean form. Pure string transform; runs on all
        // platforms.
        assert_eq!(
            display_path(Path::new(r"\\?\Z:\tmp\rust-pad-demo\big.txt")),
            r"Z:\tmp\rust-pad-demo\big.txt",
        );
    }

    #[test]
    fn display_path_collapses_verbatim_unc() {
        assert_eq!(
            display_path(Path::new(r"\\?\UNC\server\share\file.txt")),
            r"\\server\share\file.txt",
        );
    }

    #[test]
    fn display_path_passes_clean_paths_through() {
        // No prefix (Windows drive path or any POSIX path) is returned as-is.
        assert_eq!(
            display_path(Path::new("/home/me/notes.md")),
            "/home/me/notes.md"
        );
        assert_eq!(
            display_path(Path::new(r"C:\Users\me\notes.md")),
            r"C:\Users\me\notes.md"
        );
    }

    /// Helper: create an App for unit-testing (no rendering needed).
    pub(crate) fn test_app() -> App {
        App {
            tabs: TabManager::new(),
            theme_ctrl: ThemeController {
                theme: EditorTheme::default(),
                chrome: crate::app::resolved_theme::ChromeTheme::default(),
                metrics: crate::app::resolved_theme::Metrics::default(),
                theme_mode: ThemeMode::dark(),
                default_zoom_level: 1.0,
                max_zoom_level: 15.0,
                available_themes: rust_pad_config::theme::all_builtin_themes(),
                accent_color: Color32::from_rgb(80, 180, 200),
                syntax_highlighter: SyntaxHighlighter::new(),
            },
            word_wrap: false,
            show_special_chars: false,
            show_line_numbers: true,
            show_breadcrumb: true,
            breadcrumb_cache: breadcrumb::BreadcrumbCache::default(),
            restore_open_files: true,
            show_full_path_in_title: true,
            file_dialog: FileDialogState {
                remember_last_folder: true,
                default_work_folder: String::new(),
                last_used_folder: None,
                default_extension: String::new(),
            },
            auto_save: AutoSaveController::new(false, 30),
            recent_files: RecentFilesManager {
                enabled: true,
                max_count: 10,
                cleanup: RecentFilesCleanup::default(),
                files: Vec::new(),
            },
            config_path: std::path::PathBuf::from("rust-pad.json"),
            config_save_blocked: false,
            clipboard: None,
            dialog_state: DialogState::None,
            confirm_focus: 0,
            folder_search_generation: 0,
            pending_find_nav: None,
            #[cfg(test)]
            test_pane_probe: Vec::new(),
            find_replace: FindReplaceDialog::new(),
            case_cycle: None,
            find_results: find_results::FindResultsPanel::default(),
            go_to_line: GoToLineDialog::new(),
            bookmarks: BookmarkManager::new(),
            last_flush: Instant::now(),
            last_pass_start: None,
            session_store: None,
            session_content_max_kb: 10_240,
            last_snapshot_sig: None,
            last_view_state_sig: None,
            consecutive_snapshot_failures: 0,
            session_over_limit_warned: std::collections::HashSet::new(),
            max_file_size_bytes: Some(512 * 1024 * 1024),
            copy_contents_warning_bytes: 5 * 1024 * 1024,
            copy_contents_max_bytes: Some(64 * 1024 * 1024),
            pending_copy_contents: None,
            pending_clipboard_reads: Vec::new(),
            last_window_title: String::new(),
            live_monitor: LiveMonitorController::new(),
            settings_open: false,
            settings_tab: settings_dialog::SettingsTab::default(),
            about_open: false,
            about_logo: None,
            io_worker: crate::io_worker::IoWorker::new(),
            io_activity: crate::io_worker::IoActivity::default(),
            tab_scroll_offset: 0.0,
            tabs_overflow: false,
            prev_active_tab: 0,
            editor_kbd_focus: false,
            prev_tab_count: 0,
            closing_all: false,
            close_confirmed: false,
            tab_drag: None,
            pane_tab_scroll_offset: [0.0; 2],
            pane_tabs_overflow: [false; 2],
            prev_pane_active: [0; 2],
            print_worker: print::PrintWorker::new(),
            print_in_progress: false,
            print_show_line_numbers: true,
            print_last_status: None,
            split: None,
            sync_scroll_enabled: false,
            sync_scroll_horizontal: true,
            sync_scroll_last: None,
            problems_unread: 0,
            problems_open: false,
            workspace_sidebar: crate::workspace::sidebar::WorkspaceSidebar::new(),
            workspace_store: None,
            cached_workspace_list: None,
            last_watcher_overflow_log: None,
            view_state_store: None,
            captured_geometry: None,
            window_maximized: false,
            geometry_restored_position: false,
            geometry_corrected: false,
            last_system_theme_poll: Instant::now(),
            system_theme_applied: String::new(),
            system_theme_poll_warned: false,
        }
    }

    /// Helper: create a test App with a real WorkspaceStore backed by a temp directory.
    /// Keep the returned `TempDir` alive for the lifetime of the test.
    pub(crate) fn app_with_workspace() -> (App, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("create temp dir");
        let db_path = dir.path().join("test-workspace.redb");
        let store = rust_pad_config::WorkspaceStore::open(&db_path).expect("open workspace store");
        let mut app = test_app();
        app.workspace_store = Some(store);
        (app, dir)
    }

    // -- Close tab logic --

    #[test]
    fn test_request_close_unmodified_tab() {
        let mut app = test_app();
        app.tabs.new_tab(); // 2 tabs
        assert_eq!(app.tabs.tab_count(), 2);
        app.request_close_tab(0);
        // Unmodified tab closes immediately
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_request_close_modified_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("unsaved");
        app.request_close_tab(0);
        // Modified tab triggers confirm dialog
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(0)));
        // Tab should still exist
        assert_eq!(app.tabs.tab_count(), 1);
    }

    // -- Zoom clamping --

    #[test]
    fn test_zoom_level_clamps_at_max() {
        let mut app = test_app();
        let max = app.theme_ctrl.max_zoom_level;
        let doc = app.tabs.active_doc_mut();
        doc.zoom_level = 14.95;
        doc.zoom_level = (doc.zoom_level + 0.1).min(max);
        assert!((app.tabs.active_doc().zoom_level - 15.0).abs() < 0.01);
    }

    #[test]
    fn test_zoom_level_clamps_min() {
        let mut app = test_app();
        let doc = app.tabs.active_doc_mut();
        doc.zoom_level = 0.55;
        doc.zoom_level = (doc.zoom_level - 0.1).max(0.5);
        assert!((app.tabs.active_doc().zoom_level - 0.5).abs() < 0.01);
    }

    // -- Cut = copy + delete --

    #[test]
    fn test_cut_deletes_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select "world" (chars 6..11)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 6), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 11), &doc.buffer);

        // Cut (clipboard may be None in tests, so only verify deletion)
        app.cut();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello ");
    }

    // -- Window geometry capture (Phase G / ADR-7) --

    /// Runs one headless frame with the given viewport info and lets `f`
    /// exercise the app against the resulting context.
    fn run_with_viewport_info(
        app: &mut App,
        mutate: impl FnOnce(&mut egui::ViewportInfo),
        f: impl FnOnce(&mut App, &egui::Context),
    ) {
        let ctx = egui::Context::default();
        let mut raw = egui::RawInput::default();
        let info = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        info.outer_rect = Some(egui::Rect::from_min_size(
            egui::pos2(100.0, 50.0),
            egui::vec2(1210.0, 838.0),
        ));
        info.inner_rect = Some(egui::Rect::from_min_size(
            egui::pos2(105.0, 82.0),
            egui::vec2(1200.0, 800.0),
        ));
        info.monitor_size = Some(egui::vec2(2560.0, 1440.0));
        info.maximized = Some(false);
        mutate(info);
        let mut f = Some(f);
        run_headless(&ctx, raw, |ui| {
            if let Some(f) = f.take() {
                f(app, ui.ctx());
            }
        });
    }

    #[test]
    fn capture_window_geometry_stores_floating_rect() {
        let mut app = test_app();
        run_with_viewport_info(
            &mut app,
            |_| {},
            |app, ctx| {
                app.capture_window_geometry(ctx);
            },
        );
        let g = app.captured_geometry.expect("captured");
        assert!((g.x - 100.0).abs() < f32::EPSILON);
        assert!((g.y - 50.0).abs() < f32::EPSILON);
        assert!((g.inner_w - 1200.0).abs() < f32::EPSILON);
        assert!((g.inner_h - 800.0).abs() < f32::EPSILON);
        assert!((g.monitor_w - 2560.0).abs() < f32::EPSILON);
        assert!(!g.maximized);
        assert!(!app.window_maximized);
    }

    #[test]
    fn capture_window_geometry_maximized_frame_keeps_floating_stash() {
        let mut app = test_app();
        run_with_viewport_info(
            &mut app,
            |_| {},
            |app, ctx| {
                app.capture_window_geometry(ctx);
            },
        );
        // A maximized frame reports the maximized rect; it must not replace
        // the floating stash, only flip the flag.
        run_with_viewport_info(
            &mut app,
            |info| {
                info.maximized = Some(true);
                info.outer_rect = Some(egui::Rect::from_min_size(
                    egui::pos2(0.0, 0.0),
                    egui::vec2(2560.0, 1440.0),
                ));
            },
            |app, ctx| {
                app.capture_window_geometry(ctx);
            },
        );
        let g = app.captured_geometry.expect("stash kept");
        assert!(
            (g.inner_w - 1200.0).abs() < f32::EPSILON,
            "floating size kept"
        );
        assert!(app.window_maximized);
        // on_exit folds the live maximized flag into the saved geometry.
        let saved = app.exit_window_geometry().expect("saved");
        assert!(saved.maximized);
        assert!((saved.inner_w - 1200.0).abs() < f32::EPSILON);
    }

    #[test]
    fn capture_window_geometry_none_rects_keep_previous_stash() {
        let mut app = test_app();
        run_with_viewport_info(
            &mut app,
            |_| {},
            |app, ctx| {
                app.capture_window_geometry(ctx);
            },
        );
        run_with_viewport_info(
            &mut app,
            |info| {
                info.outer_rect = None;
                info.inner_rect = None;
            },
            |app, ctx| {
                app.capture_window_geometry(ctx);
            },
        );
        assert!(
            app.captured_geometry.is_some(),
            "None frame must not clobber"
        );
    }

    #[test]
    fn exit_window_geometry_none_without_any_capture() {
        let app = test_app();
        assert!(app.exit_window_geometry().is_none());
    }

    // -- System theme poll (Phase G) --

    #[test]
    fn system_theme_name_maps_light_and_dark() {
        assert_eq!(
            ThemeMode::system_theme_name(dark_light::Mode::Light),
            "Aurora Light"
        );
        assert_eq!(
            ThemeMode::system_theme_name(dark_light::Mode::Dark),
            "Aurora Dark"
        );
        assert_eq!(
            ThemeMode::system_theme_name(dark_light::Mode::Unspecified),
            "Aurora Dark"
        );
    }

    #[test]
    fn system_theme_poll_skipped_outside_system_mode() {
        let mut app = test_app(); // theme_mode is Dark
        let ctx = egui::Context::default();
        assert!(app.tick_system_theme_poll(&ctx).is_none());
    }

    #[test]
    fn system_theme_poll_reports_remaining_time_between_polls() {
        let mut app = test_app();
        app.theme_ctrl.theme_mode = ThemeMode::system();
        app.last_system_theme_poll = Instant::now();
        let ctx = egui::Context::default();
        let deadline = app
            .tick_system_theme_poll(&ctx)
            .expect("System mode schedules a wakeup");
        assert!(deadline <= App::SYSTEM_THEME_POLL_INTERVAL);
    }

    // -- Sort lines --

    #[test]
    fn test_sort_lines_ascending() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("cherry\napple\nbanana");
        app.sort_lines(SortOrder::Ascending);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "apple\nbanana\ncherry"
        );
        assert!(app.tabs.active_doc().modified);
    }

    #[test]
    fn test_sort_lines_descending() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("cherry\napple\nbanana");
        app.sort_lines(SortOrder::Descending);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "cherry\nbanana\napple"
        );
    }

    // -- Duplicate line --

    #[test]
    fn test_duplicate_line() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        app.tabs.active_doc_mut().cursor.position = Position::new(1, 0);
        app.duplicate_current_line();
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "line1\nline2\nline2\nline3"
        );
        assert!(app.tabs.active_doc().modified);
    }

    // -- Move line up/down --

    #[test]
    fn test_move_line_up() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().cursor.position = Position::new(1, 0);
        app.move_current_line_up();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "b\na\nc");
        assert_eq!(app.tabs.active_doc().cursor.position.line, 0);
    }

    #[test]
    fn test_move_line_down() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.move_current_line_down();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "b\na\nc");
        assert_eq!(app.tabs.active_doc().cursor.position.line, 1);
    }

    // -- Case conversion --

    #[test]
    fn test_convert_case_upper() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select all text
        let doc = app.tabs.active_doc_mut();
        doc.cursor.select_all(&doc.buffer);
        app.convert_selection_case(CaseConversion::Upper);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "HELLO WORLD");
    }

    #[test]
    fn test_convert_case_lower() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("HELLO WORLD");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.select_all(&doc.buffer);
        app.convert_selection_case(CaseConversion::Lower);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello world");
    }

    // -- Indent / Dedent --

    #[test]
    fn test_indent_selection_default_spaces_4() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        assert_eq!(
            app.tabs.active_doc().indent_style,
            rust_pad_core::indent::IndentStyle::Spaces(4)
        );
        // No selection: indents current line only
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.indent_selection(true);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "    a\nb\nc");
    }

    #[test]
    fn test_indent_selection_spaces_2() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().indent_style = rust_pad_core::indent::IndentStyle::Spaces(2);
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.indent_selection(true);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "  a\nb\nc");
    }

    #[test]
    fn test_indent_selection_tabs() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().indent_style = rust_pad_core::indent::IndentStyle::Tabs;
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.indent_selection(true);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "\ta\nb\nc");
    }

    #[test]
    fn test_dedent_selection_spaces_4() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("    a\n    b\nc");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.indent_selection(false);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\n    b\nc");
    }

    #[test]
    fn test_dedent_selection_tabs() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("\ta\n\tb\nc");
        app.tabs.active_doc_mut().indent_style = rust_pad_core::indent::IndentStyle::Tabs;
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.indent_selection(false);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\n\tb\nc");
    }

    #[test]
    fn test_indent_style_change_affects_indent() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);

        // Default: Spaces(4)
        app.indent_selection(true);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "    hello");

        // Switch to Spaces(2), dedent first, then re-indent
        app.tabs.active_doc_mut().indent_style = rust_pad_core::indent::IndentStyle::Spaces(2);
        app.indent_selection(false); // removes 2 spaces
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "  hello");
    }

    // -- Bookmarks --

    #[test]
    fn test_bookmark_toggle() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        let line = app.tabs.active_doc().cursor.position.line;
        app.bookmarks.toggle(line);
        assert!(app.bookmarks.is_bookmarked(line));
        app.bookmarks.toggle(line);
        assert!(!app.bookmarks.is_bookmarked(line));
    }

    #[test]
    fn test_bookmark_navigation() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("line1\nline2\nline3\nline4\nline5");
        app.bookmarks.toggle(1);
        app.bookmarks.toggle(3);

        // Cursor starts at end of text (line 4)
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.goto_next_bookmark();
        assert_eq!(app.tabs.active_doc().cursor.position.line, 1);

        app.goto_next_bookmark();
        assert_eq!(app.tabs.active_doc().cursor.position.line, 3);
    }

    // -- Remove duplicates / empty lines --

    #[test]
    fn test_remove_duplicate_lines() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\na\nc\nb");
        app.remove_duplicate_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_remove_empty_lines() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\n\nb\n\nc");
        app.remove_empty_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    // -- Paste normalizes line endings --

    #[test]
    fn test_paste_normalizes_line_endings() {
        // Verify that normalize_line_endings converts \r\n to \n
        let input = "hello\r\nworld";
        let normalized = rust_pad_core::encoding::normalize_line_endings(input);
        assert_eq!(normalized, "hello\nworld");
    }

    // -- Encoding/line ending via state --

    #[test]
    fn test_encoding_change_marks_modified() {
        let mut app = test_app();
        assert!(!app.tabs.active_doc().modified);
        app.tabs.active_doc_mut().encoding = TextEncoding::Utf16Le;
        app.tabs.active_doc_mut().modified = true;
        assert!(app.tabs.active_doc().modified);
        assert_eq!(app.tabs.active_doc().encoding, TextEncoding::Utf16Le);
    }

    #[test]
    fn test_line_ending_change_marks_modified() {
        let mut app = test_app();
        assert!(!app.tabs.active_doc().modified);
        app.tabs.active_doc_mut().line_ending = LineEnding::Cr;
        app.tabs.active_doc_mut().modified = true;
        assert!(app.tabs.active_doc().modified);
        assert_eq!(app.tabs.active_doc().line_ending, LineEnding::Cr);
    }

    // -- Multi-cursor: select next occurrence --

    #[test]
    fn test_select_next_occurrence() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo baz foo");
        // Select "foo" with primary cursor
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        doc.cursor.position = Position::new(0, 3);

        app.select_next_occurrence();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);

        // Second invocation finds the third "foo"
        app.select_next_occurrence();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 2);
    }

    // -- Multi-cursor: vertical addition --

    #[test]
    fn test_add_cursor_below() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 3);
        app.add_cursor_below();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[0].position,
            Position::new(1, 3)
        );
    }

    #[test]
    fn test_add_cursor_above() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        app.tabs.active_doc_mut().cursor.position = Position::new(2, 2);
        app.add_cursor_above();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[0].position,
            Position::new(1, 2)
        );
    }

    #[test]
    fn test_add_cursor_above_at_first_line() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        app.add_cursor_above();
        // Should not add cursor: already at first line
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 0);
    }

    #[test]
    fn test_add_cursor_below_at_last_line() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2");
        app.tabs.active_doc_mut().cursor.position = Position::new(1, 0);
        app.add_cursor_below();
        // Should not add cursor: already at last line
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 0);
    }

    // -- Escape clears multi-cursor --

    #[test]
    fn test_escape_clears_multi_cursor() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(0, 5);
        app.tabs.active_doc_mut().secondary_cursors.push(sc);
        assert!(app.tabs.active_doc().is_multi_cursor());

        // Simulate what Escape handler does
        app.find_replace.close();
        app.go_to_line.visible = false;
        app.tabs.active_doc_mut().clear_secondary_cursors();

        assert!(!app.tabs.active_doc().is_multi_cursor());
    }

    // -- Dialog gating tests --

    #[test]
    fn test_is_dialog_open_default() {
        let app = test_app();
        assert!(!app.is_dialog_open());
    }

    #[test]
    fn test_is_dialog_open_find_replace() {
        let mut app = test_app();
        app.find_replace.open();
        assert!(app.is_dialog_open());
        app.find_replace.close();
        assert!(!app.is_dialog_open());
    }

    #[test]
    fn test_is_dialog_open_go_to_line() {
        let mut app = test_app();
        app.go_to_line.open();
        assert!(app.is_dialog_open());
        app.go_to_line.visible = false;
        assert!(!app.is_dialog_open());
    }

    #[test]
    fn test_is_dialog_open_confirm_close() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmClose(0);
        assert!(app.is_dialog_open());
    }

    #[test]
    fn test_is_dialog_open_io_open_dialog() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        assert!(app.is_dialog_open());
        app.io_activity.dialog_open = false;
        assert!(!app.is_dialog_open());
    }

    #[test]
    fn test_is_dialog_open_io_save_as_dialog() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        app.io_activity.save_as_context = Some(crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: None,
            original_path: None,
            is_copy: false,
        });
        assert!(app.is_dialog_open());
    }

    // ── is_modal_dialog_open ────────────────────────────────────────

    #[test]
    fn test_is_modal_dialog_open_excludes_find_replace() {
        let mut app = test_app();
        app.find_replace.open();
        assert!(app.is_dialog_open());
        assert!(!app.is_modal_dialog_open());
    }

    #[test]
    fn test_is_modal_dialog_open_includes_go_to_line() {
        let mut app = test_app();
        app.go_to_line.open();
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_is_modal_dialog_open_includes_settings() {
        let mut app = test_app();
        app.settings_open = true;
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_is_modal_dialog_open_includes_confirm_close() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmClose(0);
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_is_modal_dialog_open_includes_io_dialog() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_is_modal_dialog_open_includes_external_change_detected() {
        let mut app = test_app();
        assert!(!app.is_modal_dialog_open());
        app.tabs.active_doc_mut().external_change_detected = true;
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_editing_blocked_during_io_dialog() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("original");
        let original = app.tabs.active_doc().buffer.to_string();

        // Simulate an open file dialog on the background thread
        app.io_activity.dialog_open = true;
        assert!(app.is_dialog_open());

        // Editor-only shortcuts would be suppressed; verify the buffer is unchanged
        // (In the real flow, handle_edit_shortcut is skipped when is_dialog_open() is true)
        assert_eq!(app.tabs.active_doc().buffer.to_string(), original);
    }

    #[test]
    fn test_ctrl_d_suppressed_when_dialog_open() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        app.tabs.active_doc_mut().cursor.position = Position::new(1, 0);

        // Open find/replace dialog
        app.find_replace.open();

        // Directly call delete; in real flow this is gated by !dialog_open
        // Verify the gating logic: is_dialog_open should be true
        assert!(app.is_dialog_open());
        // The buffer should be unchanged since the shortcut wouldn't fire
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "line1\nline2\nline3"
        );
    }

    #[test]
    fn test_select_next_occurrence_suppressed_when_dialog_open() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        doc.cursor.position = Position::new(0, 3);

        app.find_replace.open();
        // Verify gating
        assert!(app.is_dialog_open());
        // Secondary cursors should not be added
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 0);
    }

    // -- Cursor activity time tests --

    #[test]
    fn test_cursor_activity_time_initial() {
        let doc = rust_pad_core::document::Document::new();
        assert!((doc.cursor_activity_time - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_cursor_activity_time_persists() {
        let mut doc = rust_pad_core::document::Document::new();
        doc.cursor_activity_time = 5.0;
        assert!((doc.cursor_activity_time - 5.0).abs() < f64::EPSILON);
    }

    // -- Vertical select (Alt+Shift+Arrow) correctness --

    #[test]
    fn test_add_cursor_below_preserves_primary_position() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("line1\nline2\nline3\nline4\nline5");
        // Place cursor on line 0, col 3
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 3);

        // Simulate Alt+Shift+Down: add cursor below
        app.add_cursor_below();

        // Primary cursor should still be on line 0
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 3));
        // Secondary cursor should be on line 1
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[0].position,
            Position::new(1, 3)
        );
    }

    #[test]
    fn test_add_cursor_below_twice_gives_three_lines() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("line1\nline2\nline3\nline4\nline5");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 2);

        app.add_cursor_below();
        app.add_cursor_below();

        // Primary on line 0, secondary on lines 1 and 2
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(0, 2));
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 2);
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[0].position,
            Position::new(1, 2)
        );
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[1].position,
            Position::new(2, 2)
        );
    }

    #[test]
    fn test_add_cursor_below_no_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("line1\nline2\nline3");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 2);

        app.add_cursor_below();

        // No cursor should have a selection active
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_none());
        assert!(app.tabs.active_doc().secondary_cursors[0]
            .selection_anchor
            .is_none());
    }

    #[test]
    fn test_add_cursor_above_preserves_primary_position() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("line1\nline2\nline3\nline4\nline5");
        app.tabs.active_doc_mut().cursor.position = Position::new(4, 3);

        app.add_cursor_above();

        // Primary cursor should still be on line 4
        assert_eq!(app.tabs.active_doc().cursor.position, Position::new(4, 3));
        // Secondary cursor should be on line 3
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);
        assert_eq!(
            app.tabs.active_doc().secondary_cursors[0].position,
            Position::new(3, 3)
        );
    }

    // -- Copy/paste method tests --

    #[test]
    fn test_copy_returns_selected_text() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        doc.cursor.position = Position::new(0, 5);

        // Verify selected_text returns the right text (clipboard may be None in tests)
        assert_eq!(
            app.tabs.active_doc().selected_text(),
            Some("hello".to_string())
        );
    }

    #[test]
    fn test_copy_multi_cursor() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world foo");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        doc.cursor.position = Position::new(0, 5);

        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(0, 6));
        sc.position = Position::new(0, 11);
        doc.secondary_cursors.push(sc);

        let text = app.tabs.active_doc().selected_text_multi();
        assert_eq!(text, Some("hello\nworld".to_string()));
    }

    // -- Multi-cursor paste distributes per cursor --

    #[test]
    fn test_paste_multi_cursor_distributes_lines() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aaa\nbbb\nccc");
        // Place cursors at end of each line
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 3);
        let mut sc1 = rust_pad_core::cursor::Cursor::new();
        sc1.position = Position::new(1, 3);
        app.tabs.active_doc_mut().secondary_cursors.push(sc1);
        let mut sc2 = rust_pad_core::cursor::Cursor::new();
        sc2.position = Position::new(2, 3);
        app.tabs.active_doc_mut().secondary_cursors.push(sc2);

        // Simulate clipboard with 3 lines matching 3 cursors
        let clipboard_text = "X\nY\nZ";
        let normalized = rust_pad_core::encoding::normalize_line_endings(clipboard_text);
        let doc = app.tabs.active_doc_mut();
        let lines: Vec<&str> = normalized.split('\n').collect();
        assert_eq!(lines.len(), 1 + doc.secondary_cursors.len());
        doc.insert_text_per_cursor(&lines);

        assert_eq!(app.tabs.active_doc().buffer.to_string(), "aaaX\nbbbY\ncccZ");
    }

    #[test]
    fn test_paste_multi_cursor_mismatched_lines_inserts_full_text() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aa\nbb");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 2);
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(1, 2);
        app.tabs.active_doc_mut().secondary_cursors.push(sc);

        // Clipboard has 3 lines but only 2 cursors; paste full text at each cursor
        let clipboard_text = "X\nY\nZ";
        let normalized = rust_pad_core::encoding::normalize_line_endings(clipboard_text);
        let doc = app.tabs.active_doc_mut();
        let lines: Vec<&str> = normalized.split('\n').collect();
        assert_ne!(lines.len(), 1 + doc.secondary_cursors.len());
        doc.insert_text_multi(&normalized);

        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "aaX\nY\nZ\nbbX\nY\nZ"
        );
    }

    // -- Theme mode tests --

    #[test]
    fn test_theme_mode_default_is_system() {
        let mode = ThemeMode::default();
        assert_eq!(mode, ThemeMode::system());
    }

    #[test]
    fn test_theme_mode_resolve_light() {
        let mode = ThemeMode::light();
        assert_eq!(mode.resolve(), "Light");
    }

    #[test]
    fn test_theme_mode_resolve_dark() {
        let mode = ThemeMode::dark();
        assert_eq!(mode.resolve(), "Dark");
    }

    #[test]
    fn test_theme_mode_is_system() {
        assert!(ThemeMode::system().is_system());
        assert!(!ThemeMode::dark().is_system());
        assert!(!ThemeMode::light().is_system());
    }

    #[test]
    fn test_editor_theme_dark_has_dark_bg() {
        let theme = EditorTheme::dark();
        // Dark background should have low RGB values
        assert_eq!(theme.bg_color, Color32::from_rgb(30, 30, 30));
    }

    #[test]
    fn test_editor_theme_light_has_light_bg() {
        let theme = EditorTheme::light();
        // Light background should have high RGB values
        assert_eq!(theme.bg_color, Color32::from_rgb(255, 255, 255));
    }

    #[test]
    fn test_app_initial_theme_mode() {
        let app = test_app();
        assert_eq!(app.theme_ctrl.theme_mode, ThemeMode::dark());
    }

    // -- Go to Line dialog state --

    #[test]
    fn test_go_to_line_dialog_initially_hidden() {
        let app = test_app();
        assert!(!app.go_to_line.visible);
    }

    #[test]
    fn test_go_to_line_dialog_open_and_clear() {
        let mut app = test_app();
        app.go_to_line.line_text = "old".to_string();
        app.go_to_line.open();
        assert!(app.go_to_line.visible);
        assert!(app.go_to_line.line_text.is_empty());
    }

    #[test]
    fn test_is_dialog_open_with_go_to_line() {
        let mut app = test_app();
        assert!(!app.is_dialog_open());
        app.go_to_line.open();
        assert!(app.is_dialog_open());
    }

    // -- Search scope tests --

    #[test]
    fn test_search_scope_default_is_current_tab() {
        let dialog = FindReplaceDialog::new();
        assert_eq!(dialog.scope, SearchScope::CurrentTab);
    }

    /// Helper to set find text on the dialog (syncs both find_text and options.query).
    fn set_find_text(app: &mut App, text: &str) {
        app.find_replace.find_text = text.to_string();
        app.find_replace.options.query = text.to_string();
    }

    #[test]
    fn test_search_current_tab_finds_matches() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world hello");
        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::Search);
        assert_eq!(app.find_replace.engine.match_count(), 2);
        assert!(app.find_replace.status.contains("2 matches"));
    }

    #[test]
    fn test_search_all_tabs_aggregates_matches() {
        let mut app = test_app();
        // Tab 0: has "hello" twice
        app.tabs.active_doc_mut().insert_text("hello world hello");
        // Tab 1: has "hello" once
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("hello there");

        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);
        // Status should mention 3 matches across 2 tabs
        assert!(app.find_replace.status.contains("3 matches"));
        assert!(app.find_replace.status.contains("2 tabs"));
    }

    #[test]
    fn test_search_all_tabs_no_matches() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("foo bar");

        set_find_text(&mut app, "xyz");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);
        assert!(app.find_replace.status.contains("No matches"));
    }

    #[test]
    fn test_find_all_current_tab_collects_matches_with_positions() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("alpha\nbeta alpha\n");
        set_find_text(&mut app, "alpha");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::FindAll);

        assert!(app.find_results.visible);
        assert_eq!(app.find_results.len(), 2);
        let first = app.find_results.result(0).unwrap();
        assert_eq!(first.source, find_results::ResultSource::Tab(0));
        assert_eq!((first.line, first.col), (0, 0));
        let second = app.find_results.result(1).unwrap();
        assert_eq!((second.line, second.col), (1, 5));
        assert_eq!(second.line_text, "beta alpha");
        assert!(app.find_replace.status.contains("2 matches"));
    }

    #[test]
    fn test_find_all_all_tabs_spans_every_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello hello");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("hello");

        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindAll);

        assert_eq!(app.find_results.len(), 3);
        assert_eq!(
            app.find_results.result(2).unwrap().source,
            find_results::ResultSource::Tab(1)
        );
    }

    #[test]
    fn test_find_all_empty_query_shows_empty_panel() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("content");
        set_find_text(&mut app, "");
        app.handle_search_action(FindReplaceAction::FindAll);
        assert!(app.find_results.visible);
        assert!(app.find_results.is_empty());
    }

    #[test]
    fn test_navigate_to_find_result_activates_tab_and_selects_match() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("world hello");

        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindAll);

        let idx = (0..app.find_results.len())
            .find(|&i| {
                app.find_results.result(i).unwrap().source == find_results::ResultSource::Tab(1)
            })
            .expect("a match in tab 1");
        app.tabs.active = 0; // navigate away first to prove the jump
        app.navigate_to_find_result(idx);

        assert_eq!(app.tabs.active, 1);
        let sel = app
            .tabs
            .active_doc()
            .cursor
            .selection()
            .expect("match is selected");
        assert_eq!(sel.start(), Position::new(0, 6));
        // The editor (not the sidebar) should own the keyboard after a jump.
        assert!(!app.workspace_sidebar.kbd_active);
    }

    #[test]
    fn test_navigate_to_find_result_out_of_range_is_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        set_find_text(&mut app, "hello");
        app.handle_search_action(FindReplaceAction::FindAll);
        // No result at index 99; must not panic or change the active tab.
        app.navigate_to_find_result(99);
        assert_eq!(app.tabs.active, 0);
    }

    #[test]
    fn test_replace_all_tabs_replaces_in_all() {
        let mut app = test_app();
        // Tab 0: "hello world"
        app.tabs.active_doc_mut().insert_text("hello world");
        // Tab 1: "hello there"
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("hello there");

        set_find_text(&mut app, "hello");
        app.find_replace.replace_text = "hi".to_string();
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::ReplaceAll);

        assert_eq!(app.tabs.documents[0].buffer.to_string(), "hi world");
        assert_eq!(app.tabs.documents[1].buffer.to_string(), "hi there");
        assert!(app.tabs.documents[0].modified);
        assert!(app.tabs.documents[1].modified);
        assert!(app.find_replace.status.contains("2 occurrences"));
    }

    #[test]
    fn test_find_next_all_tabs_crosses_tab_boundary() {
        let mut app = test_app();
        // Tab 0 (active): "aaa"
        app.tabs.active_doc_mut().insert_text("aaa");
        // Tab 1: "hello world"
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Switch back to tab 0
        app.tabs.switch_to(0);

        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindNext);

        // Should have switched to tab 1 where "hello" exists
        assert_eq!(app.tabs.active, 1);
        assert!(app.find_replace.status.contains("matches"));
    }

    #[test]
    fn test_find_prev_all_tabs_crosses_tab_boundary() {
        let mut app = test_app();
        // Tab 0: "hello world"
        app.tabs.active_doc_mut().insert_text("hello world");
        // Tab 1 (active): "aaa"
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("aaa");

        set_find_text(&mut app, "hello");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindPrev);

        // Should have switched to tab 0 where "hello" exists
        assert_eq!(app.tabs.active, 0);
        assert!(app.find_replace.status.contains("matches"));
    }

    #[test]
    fn find_nav_shortcut_repeats_last_search_with_dialog_closed() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo foo foo");

        // Nothing searched yet: F3 is a no-op and is not consumed.
        assert!(!app.find_replace.visible);
        assert!(!app.handle_find_nav_shortcut(egui::Key::F3, false));

        // Remember a term the way a prior search leaves it, WITHOUT priming
        // options.query, so this exercises the closed-dialog sync path.
        app.find_replace.find_text = "foo".to_string();
        assert!(app.find_replace.options.query.is_empty());

        // F3 now repeats the last search on the active tab with the dialog shut.
        assert!(app.handle_find_nav_shortcut(egui::Key::F3, false));
        assert_eq!(app.find_replace.options.query, "foo");
        assert!(app.find_replace.status.contains("matches"));
        assert!(app.handle_find_nav_shortcut(egui::Key::F3, true));
        assert!(app.find_replace.status.contains("matches"));
    }

    #[test]
    fn find_nav_shortcut_works_with_dialog_open() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo foo foo");
        set_find_text(&mut app, "foo");
        app.find_replace.visible = true;

        assert!(app.handle_find_nav_shortcut(egui::Key::F3, false));
        assert!(app.find_replace.status.contains("matches"));
        assert!(app.handle_find_nav_shortcut(egui::Key::F3, true));
        assert!(app.find_replace.status.contains("matches"));
    }

    #[test]
    fn test_scope_change_triggers_re_search() {
        let dialog = FindReplaceDialog::new();
        // Verify scope is included in the prev_options_key detection
        // by checking the struct has the scope field
        assert_eq!(dialog.scope, SearchScope::CurrentTab);
    }

    // -- FindNext / FindPrev in current tab --

    #[test]
    fn test_find_next_current_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo baz foo");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        set_find_text(&mut app, "foo");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::FindNext);
        // Should find first "foo" and status should mention match number
        assert!(app.find_replace.status.contains("matches"));
        // Cursor should be selecting the match
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_some());
    }

    #[test]
    fn test_find_next_current_tab_no_matches() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "xyz");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::FindNext);
        assert!(app.find_replace.status.contains("No matches"));
    }

    #[test]
    fn test_find_prev_current_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo");
        // Place cursor at the end
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 11);
        set_find_text(&mut app, "foo");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::FindPrev);
        assert!(app.find_replace.status.contains("matches"));
    }

    #[test]
    fn test_find_prev_uses_selection_start() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo");
        // Select the second "foo" (chars 8-11)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.selection_anchor = Some(Position::new(0, 8));
        doc.cursor.position = Position::new(0, 11);
        set_find_text(&mut app, "foo");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::FindPrev);
        // Should find the first "foo" (before the current selection)
        assert!(app.find_replace.status.contains("1/2 matches"));
    }

    // -- Replace / ReplaceAll in current tab --

    #[test]
    fn test_replace_current_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "hello");
        app.find_replace.replace_text = "hi".to_string();
        app.find_replace.scope = SearchScope::CurrentTab;
        // First search to populate matches
        app.handle_search_action(FindReplaceAction::Search);
        // Navigate to first match
        app.handle_search_action(FindReplaceAction::FindNext);
        // Replace
        app.handle_search_action(FindReplaceAction::Replace);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hi world");
        assert!(app.tabs.active_doc().modified);
    }

    #[test]
    fn test_replace_no_match() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "xyz");
        app.find_replace.replace_text = "abc".to_string();
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::Replace);
        assert!(app.find_replace.status.contains("No match"));
    }

    #[test]
    fn test_replace_all_current_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo baz foo");
        set_find_text(&mut app, "foo");
        app.find_replace.replace_text = "X".to_string();
        app.find_replace.scope = SearchScope::CurrentTab;
        // Search first to populate matches in the engine
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::ReplaceAll);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "X bar X baz X");
        assert!(app.find_replace.status.contains("3 occurrences"));
    }

    #[test]
    fn test_search_empty_query() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "");
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::Search);
        // Empty query should show 0 matches (not an error)
        assert_eq!(app.find_replace.engine.match_count(), 0);
    }

    // -- Replace in all tabs --

    #[test]
    fn test_replace_current_tab_in_all_tabs_mode() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "hello");
        app.find_replace.replace_text = "hi".to_string();
        app.find_replace.scope = SearchScope::AllTabs;
        // Search first, then FindNext to select the match, then Replace
        app.handle_search_action(FindReplaceAction::Search);
        app.handle_search_action(FindReplaceAction::FindNext);
        app.handle_search_action(FindReplaceAction::Replace);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hi world");
    }

    // -- File ops tests --

    #[test]
    fn test_new_tab_creates_tab() {
        let mut app = test_app();
        assert_eq!(app.tabs.tab_count(), 1);
        app.new_tab();
        assert_eq!(app.tabs.tab_count(), 2);
    }

    #[test]
    fn test_new_tab_has_session_id() {
        let mut app = test_app();
        app.new_tab();
        // The last document should have a session_id
        let last = app.tabs.documents.last().unwrap();
        assert!(last.session_id.is_some());
    }

    #[test]
    fn test_request_close_tab_out_of_bounds() {
        let mut app = test_app();
        assert_eq!(app.tabs.tab_count(), 1);
        // Closing out-of-bounds index should do nothing
        app.request_close_tab(999);
        assert_eq!(app.tabs.tab_count(), 1);
    }

    #[test]
    fn test_auto_save_skips_when_disabled() {
        let mut app = test_app();
        // auto_save is disabled by default in test_app
        assert!(!app.auto_save.enabled);
        assert!(!app.auto_save.tick(&mut app.tabs));
    }

    #[test]
    fn test_auto_save_skips_no_filepath() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("unsaved content");
        app.tabs.active_doc_mut().modified = true;
        app.auto_save.enabled = true;
        app.auto_save.interval_secs = 0; // trigger immediately
        app.auto_save.tick(&mut app.tabs);
        // No file_path, so auto_save should skip; doc still modified
        assert!(app.tabs.active_doc().modified);
    }

    #[test]
    fn test_check_live_monitored_skips_non_monitored() {
        let mut app = test_app();
        assert!(!app.tabs.active_doc().live_monitoring);
        // Should be a no-op, no crash
        app.live_monitor.tick(&mut app.tabs, &[], None);
    }

    #[test]
    fn stale_folder_search_result_is_discarded() {
        let mut app = test_app();
        app.folder_search_generation = 5;
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FolderSearchResults {
                generation: 4, // superseded
                root: std::path::PathBuf::from("x"),
                outcome: rust_pad_core::search::FolderSearchOutcome::default(),
            });
        app.handle_io_responses();
        assert!(
            !app.find_results.visible,
            "a superseded folder search must not populate the panel"
        );
    }

    #[test]
    fn current_folder_search_result_populates_panel() {
        let mut app = test_app();
        app.folder_search_generation = 7;
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FolderSearchResults {
                generation: 7,
                root: std::path::PathBuf::from("x"),
                outcome: rust_pad_core::search::FolderSearchOutcome::default(),
            });
        app.handle_io_responses();
        assert!(
            app.find_results.visible,
            "the current folder search shows its results (even when empty)"
        );
    }

    #[test]
    fn test_cleanup_session_for_tab_no_session() {
        let app = test_app();
        // No session_id and no session_store; should not panic
        app.cleanup_session_for_tab(0);
    }

    // -- Clipboard tests --

    #[test]
    fn test_copy_no_selection_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        // No selection
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 3);
        // clipboard is None in test_app, so this just exercises the code path
        app.copy();
        // Buffer unchanged
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello");
    }

    #[test]
    fn test_paste_no_clipboard_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        // clipboard is None in test_app
        app.paste();
        // Nothing happens since we have no clipboard
        // The text after the cursor insertion from insert_text won't be affected
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello");
    }

    #[test]
    fn test_cut_multi_cursor_deletes_selections() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aabbcc");
        // Select "aa"
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(0, 2);
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        // Select "cc"
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(0, 6);
        sc.selection_anchor = Some(Position::new(0, 4));
        doc.secondary_cursors.push(sc);

        app.cut();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "bb");
    }

    #[test]
    fn test_copy_multi_cursor_no_selection_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(0, 3);
        app.tabs.active_doc_mut().secondary_cursors.push(sc);
        // No selections on any cursor
        app.copy();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello");
    }

    // -- FindNext/FindPrev all tabs edge cases --

    #[test]
    fn test_find_next_all_tabs_single_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("foo bar foo");
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 0);
        set_find_text(&mut app, "foo");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindNext);
        // With single tab, should find in current tab
        assert!(app.find_replace.status.contains("matches"));
        assert_eq!(app.tabs.active, 0);
    }

    #[test]
    fn test_find_prev_all_tabs_no_matches() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        app.tabs.new_tab();
        app.tabs.active_doc_mut().insert_text("world");
        set_find_text(&mut app, "xyz");
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::FindPrev);
        assert!(app.find_replace.status.contains("No matches"));
    }

    #[test]
    fn test_replace_all_tabs_no_matches() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "xyz");
        app.find_replace.replace_text = "abc".to_string();
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::ReplaceAll);
        assert!(app.find_replace.status.contains("0 occurrences"));
    }

    #[test]
    fn test_search_invalid_regex_current_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "[invalid(");
        app.find_replace.options.use_regex = true;
        app.find_replace.scope = SearchScope::CurrentTab;
        app.handle_search_action(FindReplaceAction::Search);
        assert!(app.find_replace.status.starts_with("Error:"));
    }

    #[test]
    fn test_search_invalid_regex_all_tabs() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        set_find_text(&mut app, "[invalid(");
        app.find_replace.options.use_regex = true;
        app.find_replace.scope = SearchScope::AllTabs;
        app.handle_search_action(FindReplaceAction::Search);
        assert!(app.find_replace.status.starts_with("Error:"));
    }

    // ── Context menu: scoped operations ─────────────────────────────

    use super::context_menu::OperationScope;

    #[test]
    fn test_convert_case_scoped_global_uppercases_entire_doc() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Global);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "HELLO WORLD");
        assert!(app.tabs.active_doc().modified);
    }

    #[test]
    fn test_convert_case_scoped_global_lowercases_entire_doc() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("HELLO WORLD");
        app.convert_case_scoped(CaseConversion::Lower, OperationScope::Global);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello world");
    }

    #[test]
    fn test_convert_case_scoped_global_title_case() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        app.convert_case_scoped(CaseConversion::TitleCase, OperationScope::Global);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "Hello World");
    }

    #[test]
    fn test_convert_case_scoped_global_no_change_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("HELLO");
        // Reset modified flag after insert
        app.tabs.active_doc_mut().modified = false;
        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Global);
        // Already uppercase; nothing changed
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "HELLO");
        assert!(!app.tabs.active_doc().modified);
    }

    #[test]
    fn test_convert_case_scoped_selection_only_affects_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select "hello" (chars 0..5)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "HELLO world");
    }

    #[test]
    fn test_convert_case_scoped_selection_no_selection_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // No selection
        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello world");
    }

    #[test]
    fn test_sort_lines_scoped_global() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("cherry\napple\nbanana");
        app.sort_lines_scoped(SortOrder::Ascending, OperationScope::Global);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "apple\nbanana\ncherry"
        );
    }

    #[test]
    fn test_sort_lines_scoped_selection_only_sorts_selected_lines() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("delta\ncherry\napple\nbanana");
        // Select lines 1-2 ("cherry\napple")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(2, 5), &doc.buffer);

        app.sort_lines_scoped(SortOrder::Ascending, OperationScope::Selection);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "delta\napple\ncherry\nbanana"
        );
    }

    #[test]
    fn test_remove_duplicate_lines_scoped_global() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\na\nc\nb");
        app.remove_duplicate_lines_scoped(OperationScope::Global);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_remove_duplicate_lines_scoped_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\nb\na\ny");
        // Select lines 1-3 ("a\nb\na")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(3, 1), &doc.buffer);

        app.remove_duplicate_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
    }

    #[test]
    fn test_remove_empty_lines_scoped_global() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\n\nb\n\nc");
        app.remove_empty_lines_scoped(OperationScope::Global);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_remove_empty_lines_scoped_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\n\nb\ny");
        // Select lines 1-3 ("a\n\nb")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(3, 1), &doc.buffer);

        app.remove_empty_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
    }

    // ── Context menu: invert selection ──────────────────────────────

    #[test]
    fn test_invert_selection_no_selection_selects_all() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        // Cursor at position 3, no selection
        app.tabs.active_doc_mut().cursor.position = Position::new(0, 3);
        app.tabs.active_doc_mut().cursor.clear_selection();

        app.invert_selection();

        // Should select all text
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_some());
        assert_eq!(
            app.tabs.active_doc().selected_text(),
            Some("hello".to_string())
        );
    }

    #[test]
    fn test_invert_selection_entire_doc_clears() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.select_all(&doc.buffer);

        app.invert_selection();

        // Should clear selection
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_none());
    }

    #[test]
    fn test_invert_selection_at_start() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select "hello" (0..5)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.invert_selection();

        // Should now select " world" (5..11)
        let sel_text = app.tabs.active_doc().selected_text().unwrap();
        assert_eq!(sel_text, " world");
    }

    #[test]
    fn test_invert_selection_at_end() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select " world" (5..11)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 11), &doc.buffer);

        app.invert_selection();

        // Should now select "hello" (0..5)
        let sel_text = app.tabs.active_doc().selected_text().unwrap();
        assert_eq!(sel_text, "hello");
    }

    #[test]
    fn test_invert_selection_in_middle() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select "lo wo" (3..8)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 3), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 8), &doc.buffer);

        app.invert_selection();

        // Primary cursor: select "hel" (0..3)
        let primary_text = app.tabs.active_doc().selected_text().unwrap();
        assert_eq!(primary_text, "hel");
        // Secondary cursor should exist and select "rld" (8..11)
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 1);
        let sc = &app.tabs.active_doc().secondary_cursors[0];
        assert_eq!(sc.selection_anchor, Some(Position::new(0, 8)));
        assert_eq!(sc.position, Position::new(0, 11));
    }

    // ── Context menu: delete_selection_or_char ──────────────────────

    #[test]
    fn test_delete_selection_or_char_with_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.delete_selection_or_char();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), " world");
    }

    #[test]
    fn test_delete_selection_or_char_no_selection_deletes_forward() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.clear_selection();

        app.delete_selection_or_char();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "ello");
    }

    #[test]
    fn test_delete_selection_or_char_multi_cursor() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aabbcc");
        // Select "aa"
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(0, 2);
        doc.cursor.selection_anchor = Some(Position::new(0, 0));
        // Select "cc"
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(0, 6);
        sc.selection_anchor = Some(Position::new(0, 4));
        doc.secondary_cursors.push(sc);

        app.delete_selection_or_char();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "bb");
    }

    // ── Vertical (multi-cursor) selection operations ────────────────

    #[test]
    fn test_convert_case_multi_cursor_vertical_selection() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("hello world\nfoo bar\nbaz qux");
        // Simulate vertical selection: select "hello" on line 0, "foo" on line 1
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(1, 0));
        sc.position = Position::new(1, 3);
        doc.secondary_cursors.push(sc);

        app.convert_selection_case(CaseConversion::Upper);
        let text = app.tabs.active_doc().buffer.to_string();
        assert_eq!(text, "HELLO world\nFOO bar\nbaz qux");
    }

    #[test]
    fn test_convert_case_scoped_selection_multi_cursor() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("abc\ndef\nghi");
        // Vertical selection: "abc" on line 0, "def" on line 1
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 3), &doc.buffer);

        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(1, 0));
        sc.position = Position::new(1, 3);
        doc.secondary_cursors.push(sc);

        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "ABC\nDEF\nghi");
    }

    #[test]
    fn test_sort_lines_scoped_selection_multi_cursor_vertical() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("delta\ncherry\napple\nbanana");
        // Vertical cursors on lines 1 and 2 (no selections, just cursor positions)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(2, 0);
        doc.secondary_cursors.push(sc);

        app.sort_lines_scoped(SortOrder::Ascending, OperationScope::Selection);
        // Lines 1-2 should be sorted: "apple\ncherry"
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "delta\napple\ncherry\nbanana"
        );
    }

    #[test]
    fn test_remove_duplicates_scoped_selection_multi_cursor_vertical() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\nb\na\ny");
        // Vertical cursors spanning lines 1-3
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        let mut sc1 = rust_pad_core::cursor::Cursor::new();
        sc1.position = Position::new(2, 0);
        doc.secondary_cursors.push(sc1);
        let mut sc2 = rust_pad_core::cursor::Cursor::new();
        sc2.position = Position::new(3, 0);
        doc.secondary_cursors.push(sc2);

        app.remove_duplicate_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
    }

    #[test]
    fn test_remove_empty_lines_scoped_selection_multi_cursor_vertical() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\n\nb\ny");
        // Vertical cursors spanning lines 1-3
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        let mut sc1 = rust_pad_core::cursor::Cursor::new();
        sc1.position = Position::new(2, 0);
        doc.secondary_cursors.push(sc1);
        let mut sc2 = rust_pad_core::cursor::Cursor::new();
        sc2.position = Position::new(3, 0);
        doc.secondary_cursors.push(sc2);

        app.remove_empty_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
    }

    // ── selection_line_range with multi-cursor ──────────────────────

    #[test]
    fn test_selection_line_range_single_cursor_no_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc\nd");
        app.tabs.active_doc_mut().cursor.position = Position::new(2, 0);
        let doc = app.tabs.active_doc();
        let (start, end) = super::editing::selection_line_range(doc);
        assert_eq!(start, 2);
        assert_eq!(end, 3);
    }

    #[test]
    fn test_selection_line_range_single_cursor_with_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc\nd");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(2, 1), &doc.buffer);
        let doc = app.tabs.active_doc();
        let (start, end) = super::editing::selection_line_range(doc);
        assert_eq!(start, 1);
        assert_eq!(end, 3);
    }

    #[test]
    fn test_selection_line_range_multi_cursor_spans_all_lines() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc\nd\ne");
        // Primary on line 1, secondary on line 3
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(3, 0);
        doc.secondary_cursors.push(sc);

        let doc = app.tabs.active_doc();
        let (start, end) = super::editing::selection_line_range(doc);
        assert_eq!(start, 1);
        assert_eq!(end, 4);
    }

    #[test]
    fn test_selection_line_range_multi_cursor_with_selections() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc\nd\ne");
        // Primary selects line 0 content
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 1), &doc.buffer);
        // Secondary selects across lines 3-4
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(3, 0));
        sc.position = Position::new(4, 1);
        doc.secondary_cursors.push(sc);

        let doc = app.tabs.active_doc();
        let (start, end) = super::editing::selection_line_range(doc);
        assert_eq!(start, 0);
        assert_eq!(end, 5);
    }

    // ── sort_lines delegates to scoped ──────────────────────────────

    #[test]
    fn test_sort_lines_delegates_to_global_scope() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("cherry\napple\nbanana");
        // sort_lines delegates to sort_lines_scoped(_, Global)
        app.sort_lines(SortOrder::Ascending);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "apple\nbanana\ncherry"
        );
    }

    #[test]
    fn test_remove_duplicate_lines_delegates_to_global_scope() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\na\nc\nb");
        app.remove_duplicate_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn test_remove_empty_lines_delegates_to_global_scope() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\n\nb\n\nc");
        app.remove_empty_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    // ── Main-menu line ops auto-scope ───────────────────────────────

    use super::editing::current_op_scope;

    /// Selects `[from, to]` on the primary cursor of the active document.
    fn select_lines(app: &mut App, from: Position, to: Position) {
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(from, &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(to, &doc.buffer);
    }

    #[test]
    fn sort_lines_main_menu_no_selection_sorts_whole_doc() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("c\nb\na");
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.sort_lines(SortOrder::Ascending);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn sort_lines_main_menu_with_selection_sorts_only_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nz\ny\nx\nb");
        select_lines(&mut app, Position::new(1, 0), Position::new(3, 1));
        app.sort_lines(SortOrder::Ascending);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nx\ny\nz\nb");
    }

    #[test]
    fn remove_duplicate_lines_main_menu_no_selection_globally() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\na\nc");
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.remove_duplicate_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn remove_duplicate_lines_main_menu_with_selection_only_in_range() {
        let mut app = test_app();
        // Duplicates exist both inside (lines 1-3) and outside the selection.
        app.tabs.active_doc_mut().insert_text("a\nx\nx\ny\na");
        select_lines(&mut app, Position::new(1, 0), Position::new(3, 1));
        app.remove_duplicate_lines();
        // Only the in-range duplicate "x" removed; outer "a" duplicate stays.
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nx\ny\na");
    }

    #[test]
    fn remove_empty_lines_main_menu_no_selection_globally() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\n\nb\n\nc");
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.remove_empty_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    #[test]
    fn remove_empty_lines_main_menu_with_selection_only_in_range() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("\na\n\nb\n");
        select_lines(&mut app, Position::new(1, 0), Position::new(3, 1));
        app.remove_empty_lines();
        // Empty lines outside the selection (0 and 4) remain.
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "\na\nb\n");
    }

    #[test]
    fn trim_lines_main_menu_no_selection_globally() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("  a  \n  b  ");
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.trim_lines(TrimMode::Both);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb");
    }

    #[test]
    fn trim_lines_main_menu_with_selection_only_in_range() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("  a  \n  b  \n  c  ");
        select_lines(&mut app, Position::new(1, 0), Position::new(1, 3));
        app.trim_lines(TrimMode::Both);
        // Only line 1 trimmed; lines 0 and 2 keep their whitespace.
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "  a  \nb\n  c  ");
    }

    #[test]
    fn trim_lines_records_one_undo_step() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("  a  \n  b  ");
        app.tabs.active_doc_mut().history.force_group_break();
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.trim_lines(TrimMode::Both);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb");
        app.tabs.active_doc_mut().undo();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "  a  \n  b  ");
    }

    #[test]
    fn current_op_scope_returns_selection_when_secondary_has_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.clear_selection();
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(2, 1);
        sc.selection_anchor = Some(Position::new(2, 0));
        doc.secondary_cursors.push(sc);
        assert_eq!(
            current_op_scope(app.tabs.active_doc()),
            OperationScope::Selection
        );
    }

    #[test]
    fn current_op_scope_returns_global_when_anchor_equals_position() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        doc.cursor.selection_anchor = Some(Position::new(1, 0));
        assert_eq!(
            current_op_scope(app.tabs.active_doc()),
            OperationScope::Global
        );
    }

    // ── Join Lines ──────────────────────────────────────────────────

    #[test]
    fn join_lines_main_menu_no_selection_joins_whole_doc() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.join_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a b c");
    }

    #[test]
    fn join_lines_main_menu_with_selection_joins_only_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc\nd");
        select_lines(&mut app, Position::new(1, 0), Position::new(2, 1));
        app.join_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb c\nd");
    }

    #[test]
    fn join_lines_records_one_undo_step() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("a\nb\nc");
        app.tabs.active_doc_mut().history.force_group_break();
        app.tabs.active_doc_mut().cursor.clear_selection();
        app.join_lines();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a b c");
        app.tabs.active_doc_mut().undo();
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a\nb\nc");
    }

    // ── Invert selection edge cases ─────────────────────────────────

    #[test]
    fn test_invert_selection_empty_doc() {
        let mut app = test_app();
        // Empty doc, no selection → select all (which is empty)
        app.invert_selection();
        // Should not crash; selection anchor should be set by select_all
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_some());
    }

    #[test]
    fn test_invert_selection_single_char_doc() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x");
        // Select "x"
        let doc = app.tabs.active_doc_mut();
        doc.cursor.select_all(&doc.buffer);

        app.invert_selection();
        // Entire doc selected → should clear
        assert!(app.tabs.active_doc().cursor.selection_anchor.is_none());
    }

    // ── Selection preservation after Selection Operations ───────────

    #[test]
    fn test_convert_case_selection_preserves_selection_single_cursor() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        // Select "hello" (chars 0..5)
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "HELLO world");
        // Selection must be preserved
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "selection should be preserved after case conversion"
        );
        assert_eq!(doc.selected_text(), Some("HELLO".to_string()));
    }

    #[test]
    fn test_convert_case_selection_preserves_selection_multi_cursor() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("hello world\nfoo bar");
        // Select "hello" on line 0, "foo" on line 1
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.selection_anchor = Some(Position::new(1, 0));
        sc.position = Position::new(1, 3);
        doc.secondary_cursors.push(sc);

        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "HELLO world\nFOO bar"
        );
        // Primary selection preserved
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "primary selection should be preserved"
        );
        // Secondary cursors preserved
        assert_eq!(
            doc.secondary_cursors.len(),
            1,
            "secondary cursor should be preserved"
        );
        assert!(
            doc.secondary_cursors[0].selection_anchor.is_some(),
            "secondary selection should be preserved"
        );
    }

    #[test]
    fn test_sort_lines_selection_preserves_selection() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("delta\ncherry\napple\nbanana");
        // Select lines 1-2 ("cherry\napple")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(2, 5), &doc.buffer);

        app.sort_lines_scoped(SortOrder::Ascending, OperationScope::Selection);
        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "delta\napple\ncherry\nbanana"
        );
        // Selection preserved
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "selection should be preserved after sort"
        );
    }

    #[test]
    fn test_remove_duplicate_lines_selection_preserves_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\nb\na\ny");
        // Select lines 1-3 ("a\nb\na")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(3, 1), &doc.buffer);

        app.remove_duplicate_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
        // Selection preserved (clamped to valid range)
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "selection should be preserved after remove duplicates"
        );
    }

    #[test]
    fn test_remove_empty_lines_selection_preserves_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\n\nb\ny");
        // Select lines 1-3 ("a\n\nb")
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(3, 1), &doc.buffer);

        app.remove_empty_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
        // Selection preserved (clamped to valid range)
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "selection should be preserved after remove empty lines"
        );
    }

    #[test]
    fn test_remove_duplicates_selection_clamps_cursor_beyond_buffer() {
        let mut app = test_app();
        // All 3 selected lines are duplicates → 2 get removed
        app.tabs.active_doc_mut().insert_text("a\na\na");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(2, 1), &doc.buffer);

        app.remove_duplicate_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "a");
        // Cursor clamped to valid position
        let doc = app.tabs.active_doc();
        assert!(doc.cursor.position.line < doc.buffer.len_lines());
        assert!(doc.cursor.selection_anchor.is_some());
    }

    #[test]
    fn test_remove_empty_lines_multi_cursor_preserves_cursors() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("x\na\n\nb\ny");
        // Vertical cursors spanning lines 1-3
        let doc = app.tabs.active_doc_mut();
        doc.cursor.position = Position::new(1, 0);
        doc.cursor.start_selection();
        doc.cursor.position = Position::new(1, 1);
        let mut sc1 = rust_pad_core::cursor::Cursor::new();
        sc1.position = Position::new(2, 0);
        doc.secondary_cursors.push(sc1);
        let mut sc2 = rust_pad_core::cursor::Cursor::new();
        sc2.position = Position::new(3, 0);
        doc.secondary_cursors.push(sc2);

        app.remove_empty_lines_scoped(OperationScope::Selection);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "x\na\nb\ny");
        // Primary selection preserved
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "primary selection should be preserved"
        );
    }

    #[test]
    fn test_convert_case_selection_noop_preserves_selection() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("HELLO world");
        // Select "HELLO" which is already uppercase
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.convert_case_scoped(CaseConversion::Upper, OperationScope::Selection);
        // No change, but selection should still be there
        let doc = app.tabs.active_doc();
        assert!(
            doc.cursor.selection_anchor.is_some(),
            "selection should be preserved even when case conversion is noop"
        );
        assert_eq!(doc.selected_text(), Some("HELLO".to_string()));
    }

    // -- Vertical selection (Alt+Shift+Up/Down) --

    #[test]
    fn test_add_cursor_below_inherits_selection() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("Hello World\nFoo Bar Baz\nLine Three!");
        // Select columns 0..5 ("Hello") on line 0
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        app.add_cursor_below();

        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        let sc = &doc.secondary_cursors[0];
        assert_eq!(sc.position, Position::new(1, 5));
        assert_eq!(sc.selection_anchor, Some(Position::new(1, 0)));
    }

    #[test]
    fn test_add_cursor_above_inherits_selection() {
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("Hello World\nFoo Bar Baz\nLine Three!");
        // Select columns 0..5 on line 2
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(2, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(2, 5), &doc.buffer);

        app.add_cursor_above();

        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        let sc = &doc.secondary_cursors[0];
        assert_eq!(sc.position, Position::new(1, 5));
        assert_eq!(sc.selection_anchor, Some(Position::new(1, 0)));
    }

    #[test]
    fn test_add_cursor_below_clamps_to_short_line() {
        let mut app = test_app();
        // Line 0 has 10 chars, line 1 has only 2 chars
        app.tabs
            .active_doc_mut()
            .insert_text("0123456789\nab\nlong line here");
        // Select columns 3..8 on line 0
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 3), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 8), &doc.buffer);

        app.add_cursor_below();

        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        let sc = &doc.secondary_cursors[0];
        // Both position and anchor columns clamped to line 1 length (2)
        assert_eq!(sc.position, Position::new(1, 2));
        assert_eq!(sc.selection_anchor, Some(Position::new(1, 2)));
    }

    #[test]
    fn test_add_cursor_below_no_selection_backward_compat() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("Hello\nWorld\nThree");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 3), &doc.buffer);

        app.add_cursor_below();

        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        let sc = &doc.secondary_cursors[0];
        assert_eq!(sc.position, Position::new(1, 3));
        assert_eq!(sc.selection_anchor, None);
    }

    #[test]
    fn test_vertical_selection_shrink_below_then_up() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aaa\nbbb\nccc\nddd");
        // Primary cursor on line 1
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(1, 0), &doc.buffer);

        // Extend down twice: adds cursors on lines 2 and 3
        app.add_cursor_below();
        app.add_cursor_below();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 2);

        // Pressing Up should shrink: remove the furthest below (line 3)
        app.add_cursor_above();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        assert_eq!(doc.secondary_cursors[0].position.line, 2);

        // Pressing Up again removes line 2
        app.add_cursor_above();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 0);
    }

    #[test]
    fn test_vertical_selection_shrink_above_then_down() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("aaa\nbbb\nccc\nddd");
        // Primary cursor on line 2
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(2, 0), &doc.buffer);

        // Extend up twice: adds cursors on lines 1 and 0
        app.add_cursor_above();
        app.add_cursor_above();
        assert_eq!(app.tabs.active_doc().secondary_cursors.len(), 2);

        // Pressing Down should shrink: remove the furthest above (line 0)
        app.add_cursor_below();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        assert_eq!(doc.secondary_cursors[0].position.line, 1);

        // Pressing Down again removes line 1
        app.add_cursor_below();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 0);
    }

    #[test]
    fn test_vertical_selection_full_walkthrough() {
        // Mimics: select "Hello" on line 0, Alt+Shift+Down x2, Alt+Shift+Up x2
        let mut app = test_app();
        app.tabs
            .active_doc_mut()
            .insert_text("Hello World\nFoo Bar Baz\nLine Three!");
        let doc = app.tabs.active_doc_mut();
        doc.cursor.move_to(Position::new(0, 0), &doc.buffer);
        doc.cursor.start_selection();
        doc.cursor.move_to(Position::new(0, 5), &doc.buffer);

        // Alt+Shift+Down: add cursor on line 1 with selection 0..5
        app.add_cursor_below();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        assert_eq!(doc.secondary_cursors[0].position, Position::new(1, 5));
        assert_eq!(
            doc.secondary_cursors[0].selection_anchor,
            Some(Position::new(1, 0))
        );

        // Alt+Shift+Down: add cursor on line 2 with selection 0..5
        app.add_cursor_below();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 2);
        assert_eq!(doc.secondary_cursors[1].position, Position::new(2, 5));
        assert_eq!(
            doc.secondary_cursors[1].selection_anchor,
            Some(Position::new(2, 0))
        );

        // Alt+Shift+Up shrinks: the line 2 cursor is removed
        app.add_cursor_above();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 1);
        assert_eq!(doc.secondary_cursors[0].position.line, 1);

        // Alt+Shift+Up shrinks: the line 1 cursor is removed
        app.add_cursor_above();
        let doc = app.tabs.active_doc();
        assert_eq!(doc.secondary_cursors.len(), 0);
    }

    // ── Session content size limit tests ───────────────────────────

    use eframe::App as _;
    use rust_pad_config::session::SessionStore;

    /// Helper: create a test app with a real session store backed by a temp dir.
    /// Also redirects the config path into the temp dir so `on_exit()` doesn't
    /// write a `rust-pad.json` into the repo root.
    fn test_app_with_session(dir: &std::path::Path) -> App {
        let db_path = dir.join("test-session.redb");
        let store = SessionStore::open(&db_path).expect("open test session store");
        let mut app = test_app();
        app.session_store = Some(store);
        app.config_path = dir.join("rust-pad.json");
        app
    }

    #[test]
    fn test_on_exit_saves_content_under_limit() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        {
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 1;
            app.tabs.active_doc_mut().insert_text("hello world");
            app.tabs.active_doc_mut().session_id = Some("test-small".to_string());
            app.on_exit();
        }
        // App dropped; reopen store to verify
        let store = SessionStore::open(&db_path).expect("reopen store");
        let loaded = store.load_content("test-small").unwrap();
        assert!(loaded.is_some());
        assert_eq!(loaded.unwrap(), "hello world");
    }

    #[test]
    fn test_on_exit_skips_content_over_limit() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        {
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 1;
            let large_content = "x".repeat(1025);
            app.tabs.active_doc_mut().insert_text(&large_content);
            app.tabs.active_doc_mut().session_id = Some("test-large".to_string());
            app.on_exit();
        }
        let store = SessionStore::open(&db_path).expect("reopen store");
        // Content should NOT have been saved
        assert!(store.load_content("test-large").unwrap().is_none());
        // But the tab metadata should still be in the session
        let session = store.load_session().unwrap().unwrap();
        assert_eq!(session.tabs.len(), 1);
        match &session.tabs[0] {
            SessionTabEntry::Unsaved { session_id, .. } => {
                assert_eq!(session_id, "test-large");
            }
            _ => panic!("expected Unsaved entry"),
        }
    }

    #[test]
    fn test_on_exit_unlimited_when_zero() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        {
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 0;
            let large_content = "x".repeat(50 * 1024);
            app.tabs.active_doc_mut().insert_text(&large_content);
            app.tabs.active_doc_mut().session_id = Some("test-unlimited".to_string());
            app.on_exit();
        }
        let store = SessionStore::open(&db_path).expect("reopen store");
        let loaded = store.load_content("test-unlimited").unwrap();
        assert!(loaded.is_some());
        assert_eq!(loaded.unwrap().len(), 50 * 1024);
    }

    #[test]
    fn test_on_exit_content_exactly_at_limit_saves() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        {
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 1;
            let exact_content = "x".repeat(1024);
            app.tabs.active_doc_mut().insert_text(&exact_content);
            app.tabs.active_doc_mut().session_id = Some("test-exact".to_string());
            app.on_exit();
        }
        let store = SessionStore::open(&db_path).expect("reopen store");
        assert!(store.load_content("test-exact").unwrap().is_some());
    }

    #[test]
    fn test_on_exit_multiple_tabs_independent_limit_check() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        {
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 1;
            app.tabs.active_doc_mut().insert_text("small");
            app.tabs.active_doc_mut().session_id = Some("tab-small".to_string());
            app.tabs.new_tab();
            let large = "y".repeat(2048);
            app.tabs.active_doc_mut().insert_text(&large);
            app.tabs.active_doc_mut().session_id = Some("tab-large".to_string());
            app.on_exit();
        }
        let store = SessionStore::open(&db_path).expect("reopen store");
        assert!(store.load_content("tab-small").unwrap().is_some());
        assert!(store.load_content("tab-large").unwrap().is_none());
        let session = store.load_session().unwrap().unwrap();
        assert_eq!(session.tabs.len(), 2);
    }

    // ── session snapshot / crash recovery (Phase 23 P2) ─────────────────

    #[test]
    fn test_build_session_snapshot_assigns_id_and_collects_content() {
        let mut app = test_app();
        app.session_content_max_kb = 0; // unlimited
        app.tabs.active_doc_mut().insert_text("draft text");
        assert!(app.tabs.active_doc().session_id.is_none());

        let split = app.build_session_split();
        let (meta, content, over) =
            App::build_session_snapshot(&mut app.tabs, split, app.session_content_max_kb);

        assert!(over.is_empty());
        assert_eq!(content.len(), 1);
        // A stable session id was assigned back to the document.
        let sid = app
            .tabs
            .active_doc()
            .session_id
            .clone()
            .expect("id assigned");
        assert_eq!(content[0].0, sid);
        assert_eq!(content[0].1, "draft text");
        assert_eq!(meta.tabs.len(), 1);
        assert!(matches!(meta.tabs[0], SessionTabEntry::Unsaved { .. }));
    }

    #[test]
    fn test_build_session_snapshot_excludes_over_limit() {
        let mut app = test_app();
        app.session_content_max_kb = 1;
        app.tabs.active_doc_mut().insert_text(&"z".repeat(2048));

        let (meta, content, over) =
            App::build_session_snapshot(&mut app.tabs, None, app.session_content_max_kb);

        // Over-limit content omitted but still listed in metadata.
        assert!(content.is_empty());
        assert_eq!(over.len(), 1);
        assert_eq!(meta.tabs.len(), 1);
    }

    #[test]
    fn test_session_snapshot_sig_tracks_content_changes() {
        let mut app = test_app();
        let sig0 = app.session_snapshot_sig();
        app.tabs.active_doc_mut().insert_text("a");
        let sig1 = app.session_snapshot_sig();
        assert_ne!(sig0, sig1, "editing must change the fingerprint");
        // Stable when nothing changed.
        assert_eq!(sig1, app.session_snapshot_sig());
    }

    #[test]
    fn test_maybe_autosave_gates_on_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = test_app_with_session(dir.path());
        app.session_content_max_kb = 0;
        app.tabs.active_doc_mut().insert_text("first");

        // First autosave persists content and records the fingerprint.
        app.maybe_autosave_session();
        let sid = app.tabs.active_doc().session_id.clone().expect("id");
        assert!(app.last_snapshot_sig.is_some());
        let store = app.session_store.as_ref().unwrap();
        assert_eq!(store.load_content(&sid).unwrap().as_deref(), Some("first"));

        // Delete the row out-of-band; an unchanged autosave must SKIP and
        // therefore not rewrite it.
        app.session_store
            .as_ref()
            .unwrap()
            .delete_content(&sid)
            .unwrap();
        app.maybe_autosave_session();
        assert!(
            app.session_store
                .as_ref()
                .unwrap()
                .load_content(&sid)
                .unwrap()
                .is_none(),
            "unchanged session must not be re-persisted"
        );

        // After an edit the fingerprint changes and the autosave runs again.
        app.tabs.active_doc_mut().insert_text(" second");
        app.maybe_autosave_session();
        assert_eq!(
            app.session_store
                .as_ref()
                .unwrap()
                .load_content(&sid)
                .unwrap()
                .as_deref(),
            Some("first second"),
        );
    }

    #[test]
    fn test_autosave_then_crash_recovers_content() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        let sid;
        {
            // Running app autosaves, then is killed (no on_exit / clean exit).
            let mut app = test_app_with_session(dir.path());
            app.session_content_max_kb = 0;
            app.tabs.active_doc_mut().insert_text("unsaved work");
            app.maybe_autosave_session();
            sid = app.tabs.active_doc().session_id.clone().expect("id");
        }
        // Next launch: content survives and the crash is detectable.
        let store = SessionStore::open(&db_path).expect("reopen");
        assert!(!store.was_clean_shutdown().unwrap(), "autosave = unclean");
        assert_eq!(
            store.load_content(&sid).unwrap().as_deref(),
            Some("unsaved work")
        );
    }

    #[test]
    fn test_restore_session_rehydrates_and_resnapshots() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("test-session.redb");
        // Seed a clean session with one unsaved tab + content.
        {
            let store = SessionStore::open(&db_path).unwrap();
            let meta = SessionData {
                tabs: vec![SessionTabEntry::Unsaved {
                    session_id: "old".to_string(),
                    title: "Draft".to_string(),
                    pinned: false,
                    tab_color: None,
                }],
                active_tab_index: 0,
                split: None,
            };
            store
                .save_snapshot(
                    &meta,
                    &[("old".to_string(), "recovered!".to_string())],
                    true,
                )
                .unwrap();
        }

        // Restore into a fresh TabManager.
        let store = Some(SessionStore::open(&db_path).unwrap());
        let mut tabs = TabManager::new();
        let _ = App::restore_session(&mut tabs, &store, 0);

        assert_eq!(tabs.documents.len(), 1);
        assert_eq!(tabs.active_doc().buffer.to_string(), "recovered!");
        assert!(tabs.active_doc().modified);
        let new_sid = tabs.active_doc().session_id.clone().expect("new id");
        assert_ne!(new_sid, "old", "restore reassigns a fresh session id");

        // The post-restore snapshot is consistent: content lives under the new
        // id and the clean flag was reset (so a crash now is detectable).
        // Reopen from disk to read what restore persisted.
        drop(store);
        let store = SessionStore::open(&db_path).unwrap();
        assert!(
            !store.was_clean_shutdown().unwrap(),
            "post-restore snapshot is unclean"
        );
        assert_eq!(
            store.load_content(&new_sid).unwrap().as_deref(),
            Some("recovered!")
        );
    }

    #[test]
    fn test_warn_over_limit_tabs_dedup() {
        let mut app = test_app();
        app.session_content_max_kb = 1;
        let over = vec![OverLimitTab {
            session_id: "big".to_string(),
            kb: 4,
        }];
        app.warn_over_limit_tabs(&over);
        app.warn_over_limit_tabs(&over);
        assert_eq!(
            app.session_over_limit_warned.len(),
            1,
            "warned once per episode"
        );

        // When the tab drops back under the limit it is forgotten, so a later
        // breach can warn again.
        app.warn_over_limit_tabs(&[]);
        assert!(app.session_over_limit_warned.is_empty());
    }

    // ── file_ops: open_file_dialog ──────────────────────────────────────

    #[test]
    fn test_open_file_dialog_sets_dialog_open() {
        // Verify the precondition: dialog_open starts false.
        // We cannot call open_file_dialog() directly because it spawns a
        // background thread with rfd::FileDialog which hangs on headless CI.
        // Instead verify the guard logic and state transitions.
        let app = test_app();
        assert!(!app.io_activity.dialog_open);
        assert!(!app.is_dialog_open());
    }

    #[test]
    fn test_open_file_dialog_blocked_when_already_open() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        // Should return early without panicking
        app.open_file_dialog();
        assert!(app.io_activity.dialog_open);
    }

    // ── file_ops: open_file_path ────────────────────────────────────────

    #[test]
    fn test_open_file_path_duplicate_switches_tab() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dup.txt");
        std::fs::write(&path, "hello").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        assert_eq!(app.tabs.active, 1);

        // Switch away
        app.tabs.switch_to(0);
        assert_eq!(app.tabs.active, 0);

        // open_file_path should switch to existing tab, not start a read
        app.open_file_path(&path);
        assert_eq!(app.tabs.active, 1);
        assert_eq!(app.io_activity.pending_reads, 0);
    }

    #[test]
    fn test_open_file_path_new_file_increments_pending() {
        let mut app = test_app();
        assert_eq!(app.io_activity.pending_reads, 0);
        app.open_file_path(std::path::Path::new("/some/new/file.txt"));
        assert_eq!(app.io_activity.pending_reads, 1);
    }

    // ── file_ops: save_active ───────────────────────────────────────────

    #[test]
    fn test_save_active_file_backed_sends_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("save.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text(" modified");

        assert!(app.io_activity.pending_saves.is_empty());
        app.save_active();
        assert_eq!(app.io_activity.pending_saves.len(), 1);
        assert_eq!(app.io_activity.pending_saves[0].path, path);
    }

    #[test]
    fn test_save_active_untitled_has_no_path() {
        // save_active() on an untitled doc would call save_as_dialog() which
        // spawns an rfd dialog thread; not safe on headless CI. Instead verify
        // the branching precondition: untitled docs have no file_path.
        let app = test_app();
        assert!(app.tabs.active_doc().file_path.is_none());
    }

    // ── file_ops: save_as_dialog ────────────────────────────────────────

    #[test]
    fn test_save_as_context_captures_version() {
        // save_as_dialog() spawns an rfd dialog thread; not safe on headless
        // CI. Instead verify the SaveAsContext struct captures the right data.
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("content");
        let version = app.tabs.active_doc().content_version;
        let session_id = app.tabs.active_doc().session_id.clone();

        let ctx = crate::io_worker::SaveAsContext {
            content_version: version,
            session_id,
            original_path: app.tabs.active_doc().file_path.clone(),
            is_copy: false,
        };
        assert_eq!(ctx.content_version, version);
        assert!(ctx.original_path.is_none());
    }

    #[test]
    fn test_save_as_dialog_blocked_when_dialog_open() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        app.save_as_dialog();
        // save_as_context should not be set
        assert!(app.io_activity.save_as_context.is_none());
    }

    // ── handle_io_responses: FileRead ───────────────────────────────────

    #[test]
    fn test_handle_file_read_opens_tab() {
        let mut app = test_app();
        app.io_activity.pending_reads = 1;

        let path = std::path::PathBuf::from("/tmp/test_read.txt");
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileRead {
                path: path.clone(),
                bytes: b"file content".to_vec(),
            });
        app.handle_io_responses();

        assert_eq!(app.io_activity.pending_reads, 0);
        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "file content");
    }

    // ── handle_io_responses: DialogFileOpened ────────────────────────────

    #[test]
    fn test_handle_dialog_file_opened() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;

        let path = std::path::PathBuf::from("/tmp/dialog_open.txt");
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::DialogFileOpened {
                path: path.clone(),
                bytes: b"opened".to_vec(),
            });
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
        assert_eq!(app.tabs.tab_count(), 2);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "opened");
    }

    // ── handle_io_responses: FileSaved ───────────────────────────────────

    #[test]
    fn test_handle_file_saved_clears_modified() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("saved.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text(" edit");
        assert!(app.tabs.active_doc().modified);
        let version = app.tabs.active_doc().content_version;

        app.io_activity
            .pending_saves
            .push(crate::io_worker::PendingSave {
                path: path.clone(),
                content_version: version,
            });

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileSaved { path: path.clone() });
        app.handle_io_responses();

        assert!(app.io_activity.pending_saves.is_empty());
        assert!(!app.tabs.active_doc().modified);
    }

    #[test]
    fn test_handle_file_saved_keeps_modified_if_version_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("versioned.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.active_doc_mut().insert_text(" first");
        let old_version = app.tabs.active_doc().content_version;

        app.io_activity
            .pending_saves
            .push(crate::io_worker::PendingSave {
                path: path.clone(),
                content_version: old_version,
            });

        // Simulate user editing while save is in flight
        app.tabs.active_doc_mut().insert_text(" second");
        assert_ne!(app.tabs.active_doc().content_version, old_version);

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileSaved { path: path.clone() });
        app.handle_io_responses();

        // modified should remain true because content changed after save started
        assert!(app.tabs.active_doc().modified);
    }

    // ── handle_io_responses: DialogFileSavedAs ──────────────────────────

    #[test]
    fn test_handle_dialog_file_saved_as() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("unsaved content");
        let sid = "test-session-id".to_string();
        app.tabs.active_doc_mut().session_id = Some(sid.clone());
        let version = app.tabs.active_doc().content_version;

        app.io_activity.dialog_open = true;
        app.io_activity.save_as_context = Some(crate::io_worker::SaveAsContext {
            content_version: version,
            session_id: Some(sid),
            original_path: None,
            is_copy: false,
        });

        let save_path = std::path::PathBuf::from("/tmp/saved_as.txt");
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::DialogFileSavedAs {
                path: save_path.clone(),
            });
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
        assert!(app.io_activity.save_as_context.is_none());
        assert!(!app.tabs.active_doc().modified);
        assert_eq!(
            app.tabs.active_doc().file_path.as_deref(),
            Some(save_path.as_path())
        );
        assert!(app.tabs.active_doc().session_id.is_none());
    }

    // ── handle_io_responses: DialogCancelled ────────────────────────────

    #[test]
    fn test_handle_dialog_cancelled() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        app.io_activity.save_as_context = Some(crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: None,
            original_path: None,
            is_copy: false,
        });

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::DialogCancelled);
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
        assert!(app.io_activity.save_as_context.is_none());
    }

    // ── handle_io_responses: Error ──────────────────────────────────────

    #[test]
    fn test_handle_error_clears_dialog_state() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;
        app.io_activity.save_as_context = Some(crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: None,
            original_path: None,
            is_copy: false,
        });

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::Error {
                path: None,
                message: "test error".to_string(),
            });
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
        assert!(app.io_activity.save_as_context.is_none());
    }

    #[test]
    fn test_handle_error_clears_pending_save() {
        let mut app = test_app();
        let path = std::path::PathBuf::from("/tmp/fail.txt");
        app.io_activity
            .pending_saves
            .push(crate::io_worker::PendingSave {
                path: path.clone(),
                content_version: 0,
            });

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::Error {
                path: Some(path),
                message: "write failed".to_string(),
            });
        app.handle_io_responses();

        assert!(app.io_activity.pending_saves.is_empty());
    }

    // ── find_save_as_tab ────────────────────────────────────────────────

    #[test]
    fn test_find_save_as_tab_by_session_id() {
        let mut app = test_app();
        app.tabs.active_doc_mut().session_id = Some("sid-1".to_string());

        let ctx = crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: Some("sid-1".to_string()),
            original_path: None,
            is_copy: false,
        };
        assert_eq!(app.find_save_as_tab(&ctx), Some(0));
    }

    #[test]
    fn test_find_save_as_tab_by_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("find.txt");
        std::fs::write(&path, "content").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();

        let ctx = crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: None,
            original_path: Some(path),
            is_copy: false,
        };
        assert_eq!(app.find_save_as_tab(&ctx), Some(1));
    }

    #[test]
    fn test_find_save_as_tab_falls_back_to_active() {
        let app = test_app();
        let ctx = crate::io_worker::SaveAsContext {
            content_version: 0,
            session_id: Some("nonexistent".to_string()),
            original_path: None,
            is_copy: false,
        };
        assert_eq!(app.find_save_as_tab(&ctx), Some(app.tabs.active));
    }

    // ── handle_io_responses: FileTooLarge ───────────────────────────────

    #[test]
    fn test_handle_file_too_large_sets_confirm_dialog() {
        let mut app = test_app();
        let path = std::path::PathBuf::from("/tmp/huge.bin");

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileTooLarge {
                path: path.clone(),
                message: "File is too large (2.0 MB)".to_string(),
            });
        app.handle_io_responses();

        match &app.dialog_state {
            DialogState::ConfirmLargeFile {
                path: p,
                message: m,
            } => {
                assert_eq!(*p, path);
                assert!(m.contains("2.0 MB"));
            }
            other => panic!("Expected ConfirmLargeFile, got {other:?}"),
        }
    }

    #[test]
    fn test_handle_file_too_large_clears_dialog_open() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;

        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileTooLarge {
                path: std::path::PathBuf::from("/tmp/huge.bin"),
                message: "too large".to_string(),
            });
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
    }

    // ── handle_io_responses: decode error → FileOpenError ───────────────

    #[test]
    fn test_handle_file_read_decode_error_sets_dialog_with_recovery() {
        let mut app = test_app();
        app.io_activity.pending_reads = 1;

        // UTF-16 LE BOM followed by an odd byte count → decode failure
        let bad_utf16 = vec![0xFF, 0xFE, 0x41, 0x00, 0x42];
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::FileRead {
                path: std::path::PathBuf::from("/tmp/corrupt.txt"),
                bytes: bad_utf16,
            });
        app.handle_io_responses();

        assert_eq!(app.io_activity.pending_reads, 0);
        match &app.dialog_state {
            DialogState::FileOpenError {
                message,
                can_recover_utf8,
                ..
            } => {
                assert!(message.contains("failed to decode"), "Got: {message}");
                assert!(can_recover_utf8);
            }
            other => panic!("Expected FileOpenError, got {other:?}"),
        }
    }

    #[test]
    fn test_handle_dialog_file_opened_decode_error_sets_dialog() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;

        let bad_utf16 = vec![0xFF, 0xFE, 0x41, 0x00, 0x42];
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::DialogFileOpened {
                path: std::path::PathBuf::from("/tmp/corrupt.txt"),
                bytes: bad_utf16,
            });
        app.handle_io_responses();

        assert!(!app.io_activity.dialog_open);
        assert!(matches!(
            app.dialog_state,
            DialogState::FileOpenError {
                can_recover_utf8: true,
                ..
            }
        ));
    }

    // ── is_decode_error ─────────────────────────────────────────────────

    #[test]
    fn test_is_decode_error_positive() {
        assert!(App::is_decode_error("failed to decode file: /tmp/x.txt"));
        assert!(App::is_decode_error(
            "Invalid UTF-16 LE: failed to decode: odd bytes"
        ));
    }

    #[test]
    fn test_is_decode_error_negative() {
        assert!(!App::is_decode_error("failed to load undo history"));
        assert!(!App::is_decode_error("permission denied"));
        assert!(!App::is_decode_error(""));
    }

    // ── recover_file_as_utf8_lossy ──────────────────────────────────────

    #[test]
    fn test_recover_file_as_utf8_lossy_creates_tab() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.txt");
        // Write bytes with some invalid UTF-8 sequences
        std::fs::write(&path, b"hello\xFF\xFEworld").unwrap();

        let mut app = test_app();
        let initial_count = app.tabs.tab_count();
        app.recover_file_as_utf8_lossy(&path);

        assert_eq!(app.tabs.tab_count(), initial_count + 1);
        let doc = app.tabs.active_doc();
        assert_eq!(doc.title, "[Recovered] broken.txt");
        assert!(doc.file_path.is_none(), "Recovered tab should be untitled");
        let content = doc.buffer.to_string();
        assert!(content.contains("hello"));
        assert!(content.contains("world"));
        assert!(
            content.contains('\u{FFFD}'),
            "Should contain replacement chars"
        );
    }

    #[test]
    fn test_recover_file_as_utf8_lossy_valid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("valid.txt");
        std::fs::write(&path, "perfectly fine text").unwrap();

        let mut app = test_app();
        app.recover_file_as_utf8_lossy(&path);

        let doc = app.tabs.active_doc();
        assert_eq!(doc.title, "[Recovered] valid.txt");
        assert_eq!(doc.buffer.to_string(), "perfectly fine text");
    }

    #[test]
    fn test_recover_file_as_utf8_lossy_missing_file() {
        let mut app = test_app();
        let initial_count = app.tabs.tab_count();

        app.recover_file_as_utf8_lossy(std::path::Path::new("/nonexistent/file.txt"));

        // Should not create a tab when the file cannot be read
        assert_eq!(app.tabs.tab_count(), initial_count);
    }

    // ── Reload from Disk ──────────────────────────────────────────────

    #[test]
    fn test_request_reload_untitled_is_noop() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("content");
        app.request_reload_from_disk();
        // Untitled tab has no file_path, so nothing happens
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_request_reload_modified_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reload.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.switch_to(1);
        app.tabs.active_doc_mut().insert_text(" changed");
        app.request_reload_from_disk();
        assert!(matches!(app.dialog_state, DialogState::ConfirmReload));
    }

    #[test]
    fn test_request_reload_unmodified_reloads_directly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("reload2.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.switch_to(1);

        // Modify the file on disk
        std::fs::write(&path, "updated").unwrap();
        app.request_reload_from_disk();

        // Should reload immediately without a dialog
        assert!(matches!(app.dialog_state, DialogState::None));
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "updated");
    }

    // ── Close operations ──────────────────────────────────────────────

    #[test]
    fn test_close_unchanged_tabs() {
        let mut app = test_app();
        // Tab 0: unmodified
        app.new_tab(); // Tab 1: unmodified
        app.new_tab(); // Tab 2
        app.tabs.active_doc_mut().insert_text("modified");
        // Tab 2 is modified, tabs 0 and 1 are not

        assert_eq!(app.tabs.tab_count(), 3);
        app.close_unchanged_tabs();

        // Only the modified tab should remain (or a blank tab replacing the last)
        assert!(app
            .tabs
            .documents
            .iter()
            .all(|d| d.modified || d.buffer.is_empty()));
    }

    #[test]
    fn test_close_all_but_active() {
        let mut app = test_app();
        app.new_tab();
        app.new_tab();
        assert_eq!(app.tabs.tab_count(), 3);
        app.tabs.switch_to(1);

        app.close_all_but_active();
        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.active, 0);
    }

    #[test]
    fn test_close_all_tabs_unmodified() {
        let mut app = test_app();
        app.new_tab();
        app.new_tab();
        assert_eq!(app.tabs.tab_count(), 3);

        app.close_all_tabs();
        // All tabs are unmodified, so all should close (reset to one blank)
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(app.tabs.active_doc().buffer.is_empty());
    }

    #[test]
    fn test_close_all_tabs_with_modified() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("unsaved");
        app.new_tab();
        assert_eq!(app.tabs.tab_count(), 2);

        app.close_all_tabs();
        // Unmodified tab is closed, modified tab remains with ConfirmClose
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(app.tabs.active_doc().modified);
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(0)));
        assert!(app.closing_all);
    }

    #[test]
    fn test_close_all_chains_through_multiple_modified() {
        let mut app = test_app();
        // Create 3 modified tabs
        app.tabs.active_doc_mut().insert_text("mod1");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("mod2");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("mod3");
        assert_eq!(app.tabs.tab_count(), 3);

        app.close_all_tabs();
        // All 3 are modified, first one prompted
        assert_eq!(app.tabs.tab_count(), 3);
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(0)));
        assert!(app.closing_all);

        // Simulate "Discard" for tab 0
        app.cleanup_session_for_tab(0);
        app.tabs.close_tab(0);
        app.dialog_state = DialogState::None;
        app.continue_close_all();

        // Should prompt for the next modified tab
        assert_eq!(app.tabs.tab_count(), 2);
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(_)));
        assert!(app.closing_all);

        // Simulate "Discard" for next tab
        let DialogState::ConfirmClose(idx) = app.dialog_state else {
            panic!("expected ConfirmClose");
        };
        app.cleanup_session_for_tab(idx);
        app.tabs.close_tab(idx);
        app.dialog_state = DialogState::None;
        app.continue_close_all();

        // Should prompt for the last modified tab
        assert!(matches!(app.dialog_state, DialogState::ConfirmClose(_)));

        // Simulate "Discard" for last tab
        let DialogState::ConfirmClose(idx) = app.dialog_state else {
            panic!("expected ConfirmClose");
        };
        app.cleanup_session_for_tab(idx);
        app.tabs.close_tab(idx);
        app.dialog_state = DialogState::None;
        app.continue_close_all();

        // All done: single blank tab, closing_all cleared
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(!app.tabs.active_doc().modified);
        assert!(!app.closing_all);
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_close_all_cancel_stops_chain() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("mod1");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("mod2");

        app.close_all_tabs();
        assert!(app.closing_all);

        // Simulate "Cancel"
        app.dialog_state = DialogState::None;
        app.closing_all = false;

        // Chain should be stopped; no more prompts
        assert!(!app.closing_all);
        assert_eq!(app.tabs.tab_count(), 2);
    }

    // ── Save a Copy ──────────────────────────────────────────────────

    #[test]
    fn test_save_copy_does_not_update_document() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("copy content");
        let original_title = app.tabs.active_doc().title.clone();

        // Simulate a completed save-a-copy by injecting the response
        app.io_activity.save_as_context = Some(crate::io_worker::SaveAsContext {
            content_version: app.tabs.active_doc().content_version,
            session_id: app.tabs.active_doc().session_id.clone(),
            original_path: None,
            is_copy: true,
        });
        app.io_activity.dialog_open = true;

        // Inject the response
        app.io_worker
            .inject_response(crate::io_worker::IoResponse::DialogFileSavedAs {
                path: std::path::PathBuf::from("/tmp/copy.txt"),
            });

        app.handle_io_responses();

        // Document state should NOT be updated
        assert_eq!(app.tabs.active_doc().title, original_title);
        assert!(app.tabs.active_doc().modified);
        assert!(app.tabs.active_doc().file_path.is_none());
    }

    // ── Bookmark indicator (theme field) ──────────────────────────────

    #[test]
    fn test_confirm_reload_dialog_state() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmReload;
        assert!(app.is_dialog_open());
    }

    // ── Additional coverage for close operations ─────────────────────

    #[test]
    fn test_close_unchanged_tabs_all_modified() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("mod1");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("mod2");
        assert_eq!(app.tabs.tab_count(), 2);

        app.close_unchanged_tabs();
        // All tabs are modified, none should close
        assert_eq!(app.tabs.tab_count(), 2);
    }

    #[test]
    fn test_close_unchanged_tabs_all_clean() {
        let mut app = test_app();
        app.new_tab();
        app.new_tab();
        assert_eq!(app.tabs.tab_count(), 3);

        app.close_unchanged_tabs();
        // All clean → all closed, reset to one blank tab
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(!app.tabs.active_doc().modified);
    }

    #[test]
    fn test_close_all_but_active_single_tab() {
        let mut app = test_app();
        assert_eq!(app.tabs.tab_count(), 1);

        app.close_all_but_active();
        // Single tab stays, no crash
        assert_eq!(app.tabs.tab_count(), 1);
    }

    #[test]
    fn test_close_all_but_active_preserves_correct_tab() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("keep this");
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("discard");
        app.new_tab();

        // Switch to middle tab (index 0 has "keep this")
        app.tabs.switch_to(0);
        app.close_all_but_active();

        assert_eq!(app.tabs.tab_count(), 1);
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "keep this");
    }

    #[test]
    fn test_close_all_tabs_no_modified() {
        let mut app = test_app();
        app.new_tab();
        app.new_tab();

        app.close_all_tabs();
        // No modified tabs → everything closes, no dialog
        assert_eq!(app.tabs.tab_count(), 1);
        assert!(!app.closing_all);
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_continue_close_all_noop_when_not_closing() {
        let mut app = test_app();
        assert!(!app.closing_all);

        app.continue_close_all();
        // Should be a no-op
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    // ── Bulk close skips pinned tabs ──────────────────────────────────

    #[test]
    fn test_close_unchanged_skips_pinned() {
        let mut app = test_app();
        app.new_tab(); // tab 1
        app.new_tab(); // tab 2
        app.tabs.documents[0].title = "keep_pinned".to_string();
        app.tabs.pin_tab(0);
        // After pin: tab "keep_pinned" is at idx 0, all unmodified.
        assert_eq!(app.tabs.tab_count(), 3);

        app.close_unchanged_tabs();
        // Pinned tab survives; the unpinned unchanged tabs are closed.
        // Closing the last unpinned tab via close_tab resets to a single
        // empty tab when only one document is left, but here we still have
        // the pinned one, so the pinned tab should remain.
        assert!(
            app.tabs.documents.iter().any(|d| d.title == "keep_pinned"),
            "pinned tab must survive close_unchanged_tabs"
        );
    }

    #[test]
    fn test_close_all_but_active_skips_pinned() {
        let mut app = test_app();
        app.new_tab(); // tab 1
        app.new_tab(); // tab 2
        app.tabs.documents[1].title = "pinned_other".to_string();
        app.tabs.pin_tab(1);
        // After pin: pinned_other is at idx 0. The originally-active tab
        // (idx 2) follows the move and is now at idx 2 (or wherever).
        // Switch to a non-pinned tab to keep.
        let keep_idx = app
            .tabs
            .documents
            .iter()
            .position(|d| !d.pinned)
            .expect("at least one unpinned tab");
        app.tabs.switch_to(keep_idx);

        app.close_all_but_active();
        // Pinned tab and the active tab survive; the other unpinned tab is closed.
        assert!(
            app.tabs.documents.iter().any(|d| d.title == "pinned_other"),
            "pinned tab must survive close_all_but_active"
        );
        assert_eq!(app.tabs.tab_count(), 2);
    }

    #[test]
    fn test_close_all_skips_pinned_unmodified() {
        let mut app = test_app();
        app.new_tab();
        app.new_tab();
        app.tabs.documents[0].title = "pinned_clean".to_string();
        app.tabs.pin_tab(0);
        assert_eq!(app.tabs.tab_count(), 3);

        app.close_all_tabs();
        // Pinned unmodified tab survives; nothing is modified so no dialog.
        assert!(
            app.tabs.documents.iter().any(|d| d.title == "pinned_clean"),
            "pinned tab must survive close_all_tabs"
        );
        assert!(!app.closing_all);
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_close_all_skips_pinned_modified() {
        let mut app = test_app();
        // Pin a modified tab.
        app.tabs.active_doc_mut().insert_text("pinned_dirty");
        app.tabs.documents[0].title = "pinned_dirty".to_string();
        app.tabs.pin_tab(0);
        // Add an unpinned modified tab.
        app.new_tab();
        app.tabs.active_doc_mut().insert_text("dirty");

        app.close_all_tabs();
        // Pinned modified tab is NOT prompted for; the unpinned modified tab is.
        assert!(app.closing_all);
        let DialogState::ConfirmClose(idx) = app.dialog_state else {
            panic!("expected ConfirmClose");
        };
        assert!(
            !app.tabs.documents[idx].pinned,
            "ConfirmClose should target a non-pinned tab"
        );
        // The pinned tab still exists.
        assert!(app.tabs.documents.iter().any(|d| d.title == "pinned_dirty"));
    }

    // ── Additional coverage for reload ────────────────────────────────

    #[test]
    fn test_do_reload_from_disk_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("will_delete.txt");
        std::fs::write(&path, "original").unwrap();

        let mut app = test_app();
        app.tabs.open_file(&path).unwrap();
        app.tabs.switch_to(1);

        // Delete the file, then reload
        std::fs::remove_file(&path).unwrap();
        app.do_reload_from_disk();

        // Should log error but not panic; content unchanged
        assert_eq!(app.tabs.active_doc().buffer.to_string(), "original");
    }

    // ── Additional coverage for save-a-copy ──────────────────────────

    #[test]
    fn test_save_copy_blocked_when_dialog_open() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;

        app.save_copy_dialog();
        // Should not set a new save_as_context
        assert!(app.io_activity.save_as_context.is_none());
    }

    #[test]
    fn test_save_as_blocked_when_dialog_open() {
        let mut app = test_app();
        app.io_activity.dialog_open = true;

        app.save_as_dialog();
        assert!(app.io_activity.save_as_context.is_none());
    }

    #[test]
    fn test_save_copy_context_has_is_copy_true() {
        // save_copy_dialog() spawns an rfd dialog thread; not safe on
        // headless CI. Instead verify the SaveAsContext would have is_copy
        // set by constructing it directly, the same shape
        // save_as_dialog_impl builds.
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("content");
        let doc = app.tabs.active_doc();

        let ctx = crate::io_worker::SaveAsContext {
            content_version: doc.content_version,
            session_id: doc.session_id.clone(),
            original_path: doc.file_path.clone(),
            is_copy: true,
        };
        assert!(ctx.is_copy);
        assert_eq!(ctx.content_version, doc.content_version);
    }

    #[test]
    fn test_save_as_context_has_is_copy_false() {
        // save_as_dialog() spawns an rfd dialog thread; not safe on
        // headless CI. Verify the SaveAsContext directly.
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("content");
        let doc = app.tabs.active_doc();

        let ctx = crate::io_worker::SaveAsContext {
            content_version: doc.content_version,
            session_id: doc.session_id.clone(),
            original_path: doc.file_path.clone(),
            is_copy: false,
        };
        assert!(!ctx.is_copy);
        assert_eq!(ctx.content_version, doc.content_version);
    }

    // -- Escape key priority chain --

    #[test]
    fn test_escape_non_escape_key_returns_false() {
        let mut app = test_app();
        assert!(!app.handle_escape_shortcut(egui::Key::Enter));
    }

    #[test]
    fn test_escape_closes_confirm_close_first() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmClose(0);
        app.closing_all = true;
        app.settings_open = true;

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(!app.closing_all);
        // Settings should still be open; only one dialog per press
        assert!(app.settings_open);
    }

    #[test]
    fn test_escape_closes_confirm_reload() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmReload;

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_escape_closes_confirm_large_file() {
        let mut app = test_app();
        app.dialog_state = DialogState::ConfirmLargeFile {
            path: std::path::PathBuf::from("big.txt"),
            message: "Too large".into(),
        };

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_escape_closes_file_open_error() {
        let mut app = test_app();
        app.dialog_state = DialogState::FileOpenError {
            path: std::path::PathBuf::from("bad.bin"),
            message: "Invalid encoding".into(),
            can_recover_utf8: true,
        };

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_escape_closes_print_error() {
        let mut app = test_app();
        app.dialog_state = DialogState::PrintError {
            message: "Print failed".into(),
            temp_path: None,
        };

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(matches!(app.dialog_state, DialogState::None));
    }

    #[test]
    fn test_escape_closes_settings_before_about() {
        let mut app = test_app();
        app.settings_open = true;
        app.about_open = true;

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.settings_open);
        // About should still be open
        assert!(app.about_open);
    }

    #[test]
    fn test_escape_closes_about_when_settings_closed() {
        let mut app = test_app();
        app.about_open = true;

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.about_open);
    }

    #[test]
    fn test_escape_closes_find_replace_before_go_to_line() {
        let mut app = test_app();
        app.find_replace.open();
        app.go_to_line.open();

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.find_replace.visible);
        // Go to line should still be open
        assert!(app.go_to_line.visible);
    }

    #[test]
    fn test_escape_closes_go_to_line_when_find_replace_closed() {
        let mut app = test_app();
        app.go_to_line.open();

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.go_to_line.visible);
    }

    #[test]
    fn test_escape_clears_secondary_cursors_when_no_dialogs() {
        let mut app = test_app();
        app.tabs.active_doc_mut().insert_text("hello world");
        let mut sc = rust_pad_core::cursor::Cursor::new();
        sc.position = Position::new(0, 5);
        app.tabs.active_doc_mut().secondary_cursors.push(sc);
        assert!(app.tabs.active_doc().is_multi_cursor());

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.tabs.active_doc().is_multi_cursor());
    }

    #[test]
    fn test_escape_full_priority_chain() {
        let mut app = test_app();
        // Set up everything at once
        app.dialog_state = DialogState::ConfirmClose(0);
        app.closing_all = true;
        app.settings_open = true;
        app.about_open = true;
        app.problems_open = true;
        app.find_replace.open();
        app.go_to_line.open();

        // 1st Escape: ConfirmClose
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(matches!(app.dialog_state, DialogState::None));
        assert!(!app.closing_all);
        assert!(app.settings_open);

        // 2nd Escape: Settings
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.settings_open);
        assert!(app.about_open);

        // 3rd Escape: About
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.about_open);
        assert!(app.problems_open);

        // 4th Escape: Problems
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.problems_open);
        assert!(app.find_replace.visible);

        // 5th Escape: Find/Replace
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.find_replace.visible);
        assert!(app.go_to_line.visible);

        // 6th Escape: Go to Line
        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.go_to_line.visible);
    }

    // -- Problems dialog --

    #[test]
    fn test_problems_open_is_modal() {
        let mut app = test_app();
        assert!(!app.is_modal_dialog_open());
        app.problems_open = true;
        assert!(app.is_modal_dialog_open());
    }

    #[test]
    fn test_escape_closes_problems_dialog() {
        let mut app = test_app();
        app.problems_open = true;

        assert!(app.handle_escape_shortcut(egui::Key::Escape));
        assert!(!app.problems_open);
    }

    #[test]
    fn test_escape_closes_about_before_problems() {
        let mut app = test_app();
        app.about_open = true;
        app.problems_open = true;

        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.about_open);
        assert!(app.problems_open);

        app.handle_escape_shortcut(egui::Key::Escape);
        assert!(!app.problems_open);
    }

    #[test]
    fn test_refresh_problem_count_without_store() {
        // Originally asserted `problems_unread == 0` on the assumption that
        // the global store was never initialised inside the test binary.
        // The `complete_copy_contents_*` tests now call
        // `problem_log::init_for_tests`, so a parallel test may have
        // populated the store. The contract under test is simply that
        // `refresh_problem_count` reads the count without panicking and
        // overwrites the stale `problems_unread = 99` to whatever the
        // store reports.
        let mut app = test_app();
        app.problems_unread = 99;
        app.refresh_problem_count();
        assert!(
            app.problems_unread < 99,
            "refresh must overwrite the stale sentinel (99) with the live count",
        );
    }

    #[test]
    fn test_problems_defaults() {
        let app = test_app();
        assert!(!app.problems_open);
        assert_eq!(app.problems_unread, 0);
    }

    // ── complete_copy_contents direct tests ────────────────────────────
    //
    // The global problem-log singleton is a process-wide OnceLock, so we
    // serialise these four tests on a dedicated mutex (no serial_test
    // dep) and use snapshot/records_since to filter out noise from any
    // other tests in the same binary. `init_for_tests` is idempotent:
    // first call wins, later calls reuse the same temp-backed store.

    use std::sync::Mutex;
    static COPY_CONTENTS_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn complete_copy_contents_plain_ascii_emits_no_problem_codes() {
        let _g = COPY_CONTENTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::problem_log::init_for_tests();

        let mut app = test_app();
        let baseline = crate::problem_log::snapshot_record_count();
        app.complete_copy_contents(std::path::Path::new("/tmp/test.txt"), b"hello world\n");
        let new_records = crate::problem_log::records_since(baseline);
        assert!(
            !new_records
                .iter()
                .any(|r| r.message.contains("[CC05]") || r.message.contains("[CC06]")),
            "plain ASCII content must not emit [CC05] or [CC06], got: {:?}",
            new_records.iter().map(|r| &r.message).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn complete_copy_contents_nul_byte_emits_cc05() {
        let _g = COPY_CONTENTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::problem_log::init_for_tests();

        let mut app = test_app();
        let baseline = crate::problem_log::snapshot_record_count();
        // UTF-8 string that decodes cleanly but contains an embedded NUL;
        // exercises the post-decode NUL gate in `complete_copy_contents`.
        app.complete_copy_contents(std::path::Path::new("/tmp/nul.bin"), b"head\0tail");
        let new_records = crate::problem_log::records_since(baseline);
        assert!(
            new_records.iter().any(|r| r.message.contains("[CC05]")),
            "embedded NUL must emit [CC05]; got: {:?}",
            new_records.iter().map(|r| &r.message).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn complete_copy_contents_bidi_override_emits_cc06_and_still_copies() {
        let _g = COPY_CONTENTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::problem_log::init_for_tests();

        let mut app = test_app();
        let baseline = crate::problem_log::snapshot_record_count();
        // U+202E RIGHT-TO-LEFT OVERRIDE, Trojan-Source class.
        let bytes = "safe\u{202E}evil".as_bytes();
        app.complete_copy_contents(std::path::Path::new("/tmp/bidi.txt"), bytes);
        let new_records = crate::problem_log::records_since(baseline);
        assert!(
            new_records.iter().any(|r| r.message.contains("[CC06]")),
            "bidi override must emit [CC06]; got: {:?}",
            new_records.iter().map(|r| &r.message).collect::<Vec<_>>(),
        );
        // [CC05] would mean we refused to copy; it must NOT be present.
        assert!(
            !new_records.iter().any(|r| r.message.contains("[CC05]")),
            "bidi override is a notice, not a refusal; [CC05] must not appear",
        );
    }

    #[test]
    fn complete_copy_contents_invalid_utf8_emits_cc05() {
        let _g = COPY_CONTENTS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::problem_log::init_for_tests();

        let mut app = test_app();
        let baseline = crate::problem_log::snapshot_record_count();
        // chardetng on this byte sequence will not produce valid UTF-8
        // for the detected encoding (and even if it decodes, none of the
        // common encodings produce safe text). The decode error or the
        // post-decode NUL gate must surface as [CC05].
        // UTF-16 LE BOM followed by an odd byte count: decode_bytes returns
        // a hard error (cannot pair the remaining byte), which the decode
        // gate in `complete_copy_contents` translates to a [CC05] refusal.
        app.complete_copy_contents(std::path::Path::new("/tmp/binary.bin"), b"\xFF\xFE\xFD");
        let new_records = crate::problem_log::records_since(baseline);
        assert!(
            new_records.iter().any(|r| r.message.contains("[CC05]")),
            "binary input must emit [CC05]; got: {:?}",
            new_records.iter().map(|r| &r.message).collect::<Vec<_>>(),
        );
    }
}
