//! Optional single instance: while a window accepts launches, a new launch
//! hands its files and `--new-file` text to that window and exits.
//!
//! A window accepts launches while it holds an exclusive lock on
//! `rust-pad-instance.lock` in the platform data directory and runs a reader
//! over the `rust-pad-inbox/` directory beside it. A launch writes one request
//! file to the inbox and waits for the reader to claim it. Only the platform
//! data directory is used: it belongs to the user, while a portable folder may
//! be one that other local accounts can write to.

mod forward;
mod reader;

pub use forward::{build_request, forward, ForwardOutcome, ForwardTiming};
pub use reader::{Delivery, InstanceGuard};

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Lock file a window holds while it accepts launches.
const LOCK_FILE_NAME: &str = "rust-pad-instance.lock";
/// Directory launches write their requests to.
const INBOX_DIR_NAME: &str = "rust-pad-inbox";
/// The request format version this build writes and reads.
const REQUEST_VERSION: u32 = 1;

/// A launch's files and text, handed to the window that accepts launches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardRequest {
    /// Request format version; only the current one is applied.
    pub version: u32,
    /// Absolute paths of the files to open.
    pub files: Vec<PathBuf>,
    /// Text for a new tab (`--new-file`), if any.
    pub new_file_text: Option<String>,
}

/// Why a launch that should have handed off opened its own window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    /// The running window didn't claim the request in time.
    Timeout,
    /// The request couldn't be built (a path couldn't be made absolute).
    Build,
    /// The request couldn't be written to the inbox.
    Write,
    /// The request couldn't be taken back after the wait.
    Withdraw,
}

impl FallbackReason {
    /// Short name for logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Build => "build",
            Self::Write => "write",
            Self::Withdraw => "withdraw",
        }
    }
}

/// Why a window whose setting is on doesn't accept launches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WantingReason {
    /// Another window accepts launches.
    HeldByAnotherWindow,
    /// This launch tried to hand off to a running window and failed.
    ForwardFailed(FallbackReason),
    /// Portable mode, or the platform has no data directory.
    Unsupported,
    /// The lock or the reader couldn't be set up; carries the error text.
    LockFailed(String),
    /// The reader stopped while this window accepted launches.
    ReaderStopped,
}

impl WantingReason {
    /// The note shown under the setting.
    pub fn note(&self) -> String {
        match self {
            Self::HeldByAnotherWindow => "Another rust-pad window opens new launches.".to_string(),
            Self::ForwardFailed(_) => "The rust-pad window that opens new launches didn't \
                 answer, so this launch opened its own window."
                .to_string(),
            Self::Unsupported => "Not available in portable mode or without a standard \
                 data folder."
                .to_string(),
            Self::LockFailed(error) => format!("Couldn't set up single instance: {error}"),
            Self::ReaderStopped => "This window stopped opening new launches. Turn the \
                 setting off and on to try again."
                .to_string(),
        }
    }
}

/// This window's part in single instance.
#[derive(Default)]
pub enum InstanceRole {
    /// The setting is off.
    #[default]
    Standalone,
    /// The setting is on and this window opens new launches.
    Accepting(InstanceGuard),
    /// The setting is on but this window doesn't open new launches.
    Wanting(WantingReason),
    /// The window is closing. It keeps the lock it had, if any, until it is
    /// dropped, so no launch becomes the primary while its databases are
    /// still open.
    Closing(Option<File>),
}

impl InstanceRole {
    /// The `single_instance` value to save: on in every role but `Standalone`.
    pub fn saved_setting(&self) -> bool {
        match self {
            Self::Standalone => false,
            Self::Accepting(_) | Self::Wanting(_) | Self::Closing(_) => true,
        }
    }
}

impl std::fmt::Debug for InstanceRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Standalone => f.write_str("Standalone"),
            Self::Accepting(_) => f.write_str("Accepting"),
            Self::Wanting(reason) => f.debug_tuple("Wanting").field(reason).finish(),
            Self::Closing(lock) => f
                .debug_struct("Closing")
                .field("holds_lock", &lock.is_some())
                .finish(),
        }
    }
}

/// Result of trying to take the instance lock.
pub enum LockOutcome {
    /// This handle now holds the lock.
    Acquired(File),
    /// Another handle holds the lock.
    Held,
    /// The lock file couldn't be opened or locked.
    Unavailable(anyhow::Error),
}

/// Tries to take the instance lock in `dir`, creating the directory and the
/// lock file (owner-only on Unix) when they don't exist.
pub fn try_acquire(dir: &Path) -> LockOutcome {
    let lock_path = dir.join(LOCK_FILE_NAME);
    let opened = create_private_dir(dir).and_then(|()| {
        private_file_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
    });
    let file = match opened {
        Ok(file) => file,
        Err(e) => return LockOutcome::Unavailable(lock_error(dir, e)),
    };
    match file.try_lock() {
        Ok(()) => LockOutcome::Acquired(file),
        Err(TryLockError::WouldBlock) => LockOutcome::Held,
        Err(TryLockError::Error(e)) => LockOutcome::Unavailable(lock_error(dir, e)),
    }
}

fn lock_error(dir: &Path, error: std::io::Error) -> anyhow::Error {
    anyhow::Error::new(error).context(format!(
        "Failed to take the instance lock in {}",
        dir.display()
    ))
}

/// Creates `path` and its parents, owner-only on Unix.
fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Open options that create files owner-only on Unix.
fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    restrict_to_owner(&mut options);
    options
}

#[cfg(unix)]
fn restrict_to_owner(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
}

#[cfg(not(unix))]
fn restrict_to_owner(_options: &mut OpenOptions) {}

/// How a launch ends.
pub enum Launch {
    /// The running window took the launch; exit without opening a window.
    HandedOff,
    /// Open a window.
    Open(OpenWindow),
}

/// The window a launch opens, before its inbox reader (if any) starts.
pub struct OpenWindow {
    plan: OpenPlan,
    /// The launch took the lock while it waited for a window that was
    /// exiting, whose problem log may still be open for a moment.
    pub took_over_from_exiting_window: bool,
}

enum OpenPlan {
    Standalone,
    Accept { lock: File, dir: PathBuf },
    Want(WantingReason),
}

impl OpenWindow {
    /// Starts the inbox reader when this window accepts launches and returns
    /// the window's role.
    pub fn into_role(self) -> InstanceRole {
        match self.plan {
            OpenPlan::Standalone => InstanceRole::Standalone,
            OpenPlan::Want(reason) => InstanceRole::Wanting(reason),
            OpenPlan::Accept { lock, dir } => start_accepting(lock, &dir),
        }
    }
}

/// Starts accepting launches with `lock`, or explains why not.
pub fn start_accepting(lock: File, dir: &Path) -> InstanceRole {
    match InstanceGuard::start(lock, dir) {
        Ok(guard) => InstanceRole::Accepting(guard),
        Err(e) => {
            tracing::warn!(
                dir = %dir.display(),
                error = %format!("{e:#}"),
                "Single-instance lock unavailable; opening a normal window"
            );
            InstanceRole::Wanting(WantingReason::LockFailed(format!("{e:#}")))
        }
    }
}

/// Decides how a launch ends: hands it to the window that accepts launches,
/// or says which window to open.
///
/// `on` is the saved setting and `dir` the platform instance directory
/// (`None` in portable mode or without a platform data directory). `build`
/// makes the request when one is needed, and `reread_on` reads the setting
/// again once this launch holds the lock.
pub fn resolve_launch(
    on: bool,
    dir: Option<&Path>,
    build: impl FnOnce() -> anyhow::Result<ForwardRequest>,
    reread_on: impl FnOnce() -> bool,
    timing: ForwardTiming,
) -> Launch {
    let open = |plan| {
        Launch::Open(OpenWindow {
            plan,
            took_over_from_exiting_window: false,
        })
    };
    if !on {
        return open(OpenPlan::Standalone);
    }
    let Some(dir) = dir else {
        return open(OpenPlan::Want(WantingReason::Unsupported));
    };
    match try_acquire(dir) {
        // The setting is read again under the lock: a window that turns it
        // off saves before it releases the lock, so this read is current.
        LockOutcome::Acquired(lock) => {
            if reread_on() {
                open(OpenPlan::Accept {
                    lock,
                    dir: dir.to_path_buf(),
                })
            } else {
                open(OpenPlan::Standalone)
            }
        }
        LockOutcome::Unavailable(e) => {
            tracing::warn!(
                dir = %dir.display(),
                error = %format!("{e:#}"),
                "Single-instance lock unavailable; opening a normal window"
            );
            open(OpenPlan::Want(WantingReason::LockFailed(format!("{e:#}"))))
        }
        LockOutcome::Held => hand_off(dir, build, reread_on, timing),
    }
}

/// Forwards the launch to the window holding the lock in `dir`.
fn hand_off(
    dir: &Path,
    build: impl FnOnce() -> anyhow::Result<ForwardRequest>,
    reread_on: impl FnOnce() -> bool,
    timing: ForwardTiming,
) -> Launch {
    let request_id = Uuid::new_v4();
    let started = Instant::now();
    let fallback = |reason: FallbackReason, error: Option<anyhow::Error>| {
        tracing::warn!(
            request_id = %request_id,
            reason = reason.as_str(),
            waited_ms = started.elapsed().as_millis(),
            error = ?error.map(|e| format!("{e:#}")),
            "Running window didn't take the launch; opening a new window"
        );
        Launch::Open(OpenWindow {
            plan: OpenPlan::Want(WantingReason::ForwardFailed(reason)),
            took_over_from_exiting_window: false,
        })
    };
    let request = match build() {
        Ok(request) => request,
        Err(e) => return fallback(FallbackReason::Build, Some(e)),
    };
    match forward(dir, request_id, &request, timing) {
        ForwardOutcome::Accepted => {
            tracing::info!(
                request_id = %request_id,
                files = request.files.len(),
                new_file = request.new_file_text.is_some(),
                waited_ms = started.elapsed().as_millis(),
                "Launch handed to the running window"
            );
            Launch::HandedOff
        }
        ForwardOutcome::AcquiredWhileWaiting(lock) => {
            let plan = if reread_on() {
                OpenPlan::Accept {
                    lock,
                    dir: dir.to_path_buf(),
                }
            } else {
                OpenPlan::Standalone
            };
            Launch::Open(OpenWindow {
                plan,
                took_over_from_exiting_window: true,
            })
        }
        ForwardOutcome::NotAccepted(reason, error) => fallback(reason, error),
    }
}

#[cfg(test)]
mod tests;
