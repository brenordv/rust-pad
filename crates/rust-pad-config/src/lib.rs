pub mod color;
pub mod config;
mod db_helpers;
mod file_sync;
pub mod paths;
pub mod permissions;
pub mod problem_log;
#[cfg(any(target_os = "macos", test))]
mod redb_sync_fallback;
pub mod session;
#[cfg(any(test, feature = "test-support"))]
pub mod test_storage;
pub mod theme;
pub mod view_state;
pub mod workspace;

pub use color::HexColor;
pub use config::{
    AppConfig, ConfigLoadReport, RecentFilesCleanup, SettingsMovedAsideUnsaved,
    SettingsSaveOutcome, WindowGeometry,
};
pub use db_helpers::{create_database, is_held_elsewhere};
pub use permissions::{set_owner_only_dir_permissions, set_owner_only_file_permissions};
pub use problem_log::{ProblemEntry, ProblemStore};
pub use session::{SessionData, SessionStore, SessionTabEntry};
pub use theme::{ChromeColors, ChromeStyle, EditorColors, ThemeDefinition, UiColors};
pub use view_state::{ViewState, ViewStateStore};
pub use workspace::{WorkspaceEntry, WorkspaceStore};
