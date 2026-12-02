//! Global problem-log accessor.
//!
//! The problem store is initialized once at startup (before `App::new`) and
//! is available to any code in the process via the free functions in this
//! module. When the store is unavailable (init failed or was never called),
//! all operations degrade to no-ops.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use rust_pad_config::problem_log::ProblemStore;

/// Process-wide problem store singleton.
static STORE: OnceLock<Arc<ProblemStore>> = OnceLock::new();

/// Set while the store's unread count can't be read.
static UNREAD_COUNT_WARNED: AtomicBool = AtomicBool::new(false);

/// Set once recording a new problem in the problem store has failed this
/// run; never cleared.
static RECORDING_FAILED: AtomicBool = AtomicBool::new(false);

/// Set when the store couldn't open because another handle held it,
/// which means another rust-pad window is using the same data folder.
static HELD_ELSEWHERE: AtomicBool = AtomicBool::new(false);

/// How long [`init`] keeps retrying an open that another window still holds,
/// when asked to.
const HELD_RETRY_LIMIT: Duration = Duration::from_secs(1);
/// Pause between those retries.
const HELD_RETRY_PAUSE: Duration = Duration::from_millis(50);

/// Initializes the global problem store.
///
/// When `portable` is true the database is created next to the executable;
/// otherwise it uses the platform-standard data directory.
///
/// Must be called exactly once, before any other function in this module.
/// If the database cannot be opened the global remains empty and all
/// subsequent operations fall back to tracing-only logging.
///
/// With `retry_while_held`, an open that fails because another handle holds
/// the database is retried for up to a second: a window that just exited
/// closes its problem log a moment after it releases the instance lock.
pub fn init(portable: bool, retry_while_held: bool) {
    let path = if portable {
        rust_pad_config::paths::portable_problem_log_file_path()
    } else {
        ProblemStore::default_path()
    };
    let opened =
        retry_while_held_elsewhere(retry_while_held, HELD_RETRY_LIMIT, HELD_RETRY_PAUSE, || {
            ProblemStore::open(&path)
        });
    match opened {
        Ok(store) => {
            let _ = STORE.set(Arc::new(store));
        }
        Err(e) => {
            HELD_ELSEWHERE.store(rust_pad_config::is_held_elsewhere(&e), Ordering::Relaxed);
            tracing::warn!(
                path = %path.display(),
                error = %format!("{e:#}"),
                "Problem log unavailable; problems go to the log only"
            );
        }
    }
}

/// Runs `open`, and while `retry` is set and it fails because another
/// handle holds the database, runs it again every `pause` until `limit` has
/// passed. Returns the last result.
fn retry_while_held_elsewhere<T>(
    retry: bool,
    limit: Duration,
    pause: Duration,
    mut open: impl FnMut() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let started = Instant::now();
    loop {
        match open() {
            Err(e)
                if retry && rust_pad_config::is_held_elsewhere(&e) && started.elapsed() < limit =>
            {
                std::thread::sleep(pause);
            }
            result => return result,
        }
    }
}

/// Returns `true` when the problem log couldn't open because another
/// rust-pad window holds it.
pub fn held_elsewhere() -> bool {
    HELD_ELSEWHERE.load(Ordering::Relaxed)
}

/// Returns a reference to the global problem store, if available.
pub fn store() -> Option<&'static Arc<ProblemStore>> {
    STORE.get()
}

/// Records a problem entry. Does nothing when the store is unavailable. A
/// failed record marks the problem log degraded for the rest of the run.
pub fn log_problem(message: &str) {
    if let Some(s) = STORE.get() {
        note_record_result(s.add_entry(message), message, &RECORDING_FAILED);
    }
}

/// Sets `failed` and logs a warning carrying `problem` when `result` holds
/// an error; does nothing on success, so `failed` is never cleared here.
///
/// Calls only `tracing`, never [`log_problem`], so a failed record can't
/// recurse into another one.
fn note_record_result(result: anyhow::Result<()>, problem: &str, failed: &AtomicBool) {
    // Best-effort: no caller's result depends on the record. The warning
    // carries the problem text because, with the store refusing it, that
    // line is the only copy.
    if let Err(e) = result {
        failed.store(true, Ordering::Relaxed);
        tracing::warn!(
            error = %format!("{e:#}"),
            problem,
            "Failed to record a problem"
        );
    }
}

/// Returns `true` once recording a new problem has failed this run.
pub fn recording_failed() -> bool {
    RECORDING_FAILED.load(Ordering::Relaxed)
}

/// Emits `message` at warn level via `tracing` and also persists it to
/// the problem store. Pairs the two operations that appeared together
/// at dozens of call sites across the UI layer.
///
/// Use this when the user should see the message in Help > Problems
/// and operators should see it in the structured log. Use bare
/// `tracing::warn!` when the message is purely diagnostic and would
/// only add noise to the user-facing problem list.
pub fn warn_problem(message: &str) {
    tracing::warn!("{message}");
    log_problem(message);
}

/// Same as [`warn_problem`] at info level. Used for routine outcomes
/// the user might want to acknowledge (e.g. "duplicate folder ignored").
pub fn info_problem(message: &str) {
    tracing::info!("{message}");
    log_problem(message);
}

/// Returns the number of unread problem entries (0 when the store is
/// unavailable or can't be read).
pub fn unread_count() -> usize {
    match STORE.get() {
        Some(store) => unread_count_or_zero(store.unread_count(), &UNREAD_COUNT_WARNED),
        None => 0,
    }
}

/// Returns `true` when the problem store is missing, its unread count can't
/// currently be read, or recording a new problem has failed this run.
pub fn is_degraded() -> bool {
    degraded(
        STORE.get().is_some(),
        UNREAD_COUNT_WARNED.load(Ordering::Relaxed),
        RECORDING_FAILED.load(Ordering::Relaxed),
    )
}

/// Returns `true` unless the store is open, its reads work and no record
/// has failed.
fn degraded(store_open: bool, reads_failing: bool, recording_failed: bool) -> bool {
    !store_open || reads_failing || recording_failed
}

/// Returns the count in `result`, or 0 when it holds an error.
///
/// `warned` is set while reads fail: the first failure of a run is logged at
/// warn level, and the first success after a run is logged at info level.
fn unread_count_or_zero(result: anyhow::Result<usize>, warned: &AtomicBool) -> usize {
    match result {
        Ok(count) => {
            if warned.swap(false, Ordering::Relaxed) {
                tracing::info!("Problem log readable again");
            }
            count
        }
        // Best-effort: the count is display-only, so a failed read shows 0
        // and sets `warned` instead of failing the caller.
        Err(e) => {
            if !warned.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    error = %format!("{e:#}"),
                    "Problem log can't be read; showing 0 unread"
                );
            }
            0
        }
    }
}

/// Returns the total number of records currently in the store. Used by
/// tests as a baseline for [`records_since`].
///
/// Returns 0 when the store is unavailable so test assertions don't have
/// to special-case the uninitialized state.
pub fn snapshot_record_count() -> usize {
    STORE
        .get()
        .and_then(|s| s.load_all().ok())
        .map(|v| v.len())
        .unwrap_or(0)
}

/// Returns the records that were appended after `baseline` was captured
/// via [`snapshot_record_count`]. Records are returned newest-first to
/// match the underlying `load_all` ordering.
///
/// Returns an empty vector when the store is unavailable.
pub fn records_since(baseline: usize) -> Vec<rust_pad_config::problem_log::ProblemEntry> {
    let Some(s) = STORE.get() else {
        return Vec::new();
    };
    let Ok(all) = s.load_all() else {
        return Vec::new();
    };
    let total = all.len();
    if total <= baseline {
        return Vec::new();
    }
    // `load_all` returns newest-first; the newest `total - baseline`
    // entries are the ones added since the baseline.
    all.into_iter().take(total - baseline).collect()
}

/// Initialises an in-memory problem store for unit tests so later
/// calls to [`warn_problem`] / [`info_problem`] actually persist.
///
/// Idempotent: the store is opened once, and a call made while another
/// thread is opening it waits for that open to finish. The store lives in
/// memory, so it starts empty in every test process and leaves no file
/// behind. Tests that need an isolated store should not rely on this; they
/// should construct a `ProblemStore` directly and inspect it. This helper
/// exists so tests can observe what the code under test logs to the shared
/// process-wide store.
///
/// # Panics
///
/// Panics if the in-memory store can't be opened.
#[cfg(test)]
pub fn init_for_tests() {
    use rust_pad_config::test_storage::SharedMemoryStorage;
    STORE.get_or_init(|| {
        let db = SharedMemoryStorage::new()
            .open_database()
            .expect("open the in-memory test database");
        Arc::new(ProblemStore::from_database(db).expect("open the test problem log"))
    });
}

/// Extracts a human-readable message from a panic payload.
///
/// Handles the two common payload types (`&str` and `String`) and falls
/// back to `"unknown panic"` for anything else.
pub fn format_panic_payload(payload: &dyn std::any::Any) -> String {
    match payload.downcast_ref::<&str>() {
        Some(s) => (*s).to_string(),
        None => match payload.downcast_ref::<String>() {
            Some(s) => s.clone(),
            None => "unknown panic".to_string(),
        },
    }
}

/// Formats a full panic message from a payload and an optional source location.
///
/// Returns a string like `"Panic at src/main.rs:42:5: something broke"`
/// or `"Panic: something broke"` when the location is unavailable.
pub fn format_panic_message(
    payload: &dyn std::any::Any,
    location: Option<(&str, u32, u32)>,
) -> String {
    let message = format_panic_payload(payload);
    let loc = location
        .map(|(file, line, col)| format!(" at {file}:{line}:{col}"))
        .unwrap_or_default();
    format!("Panic{loc}: {message}")
}

/// Installs a panic hook that logs crash information to the problem
/// store so users can review it in Help > Problems after a restart.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map(|l| (l.file(), l.line(), l.column()));
        let msg = format_panic_message(info.payload(), location);
        log_problem(&msg);
        default_hook(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held_error() -> anyhow::Error {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("problems.redb");
        let _first = ProblemStore::open(&path).unwrap();
        ProblemStore::open(&path).unwrap_err()
    }

    #[test]
    fn retry_while_held_elsewhere_opens_once_the_holder_lets_go() {
        let mut attempts = 0;

        let result = retry_while_held_elsewhere(
            true,
            Duration::from_secs(5),
            Duration::from_millis(1),
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(held_error())
                } else {
                    Ok(attempts)
                }
            },
        );

        assert_eq!(result.unwrap(), 3);
    }

    #[test]
    fn retry_while_held_elsewhere_tries_once_without_retry() {
        let mut attempts = 0;

        let result = retry_while_held_elsewhere(
            false,
            Duration::from_secs(5),
            Duration::from_millis(1),
            || -> anyhow::Result<()> {
                attempts += 1;
                Err(held_error())
            },
        );

        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }

    #[test]
    fn retry_while_held_elsewhere_returns_other_errors_at_once() {
        let mut attempts = 0;

        let result = retry_while_held_elsewhere(
            true,
            Duration::from_secs(5),
            Duration::from_millis(1),
            || -> anyhow::Result<()> {
                attempts += 1;
                Err(anyhow::anyhow!("disk full"))
            },
        );

        assert!(result.is_err());
        assert_eq!(attempts, 1);
    }

    #[test]
    fn retry_while_held_elsewhere_gives_up_after_the_limit() {
        let result = retry_while_held_elsewhere(
            true,
            Duration::from_millis(30),
            Duration::from_millis(5),
            || -> anyhow::Result<()> { Err(held_error()) },
        );

        assert!(rust_pad_config::is_held_elsewhere(&result.unwrap_err()));
    }

    #[test]
    fn unread_count_or_zero_shows_zero_and_sets_the_flag_while_reads_fail() {
        let warned = AtomicBool::new(false);

        let first = unread_count_or_zero(Err(anyhow::anyhow!("read failed")), &warned);
        let second = unread_count_or_zero(Err(anyhow::anyhow!("read failed")), &warned);

        assert_eq!((first, second), (0, 0));
        assert!(warned.load(Ordering::Relaxed));
    }

    #[test]
    fn unread_count_or_zero_returns_the_count_and_clears_the_flag_on_success() {
        let warned = AtomicBool::new(true);

        let count = unread_count_or_zero(Ok(3), &warned);

        assert_eq!(count, 3);
        assert!(!warned.load(Ordering::Relaxed));
    }

    #[test]
    fn note_record_result_sets_the_flag_and_keeps_it() {
        let failed = AtomicBool::new(false);

        note_record_result(Err(anyhow::anyhow!("disk full")), "problem", &failed);
        let after_failure = failed.load(Ordering::Relaxed);
        note_record_result(Ok(()), "problem", &failed);

        assert_eq!(
            (after_failure, failed.load(Ordering::Relaxed)),
            (true, true)
        );
    }

    #[test]
    fn degraded_reports_each_cause() {
        let rows = [
            degraded(true, false, false),
            degraded(true, true, false),
            degraded(true, false, true),
            degraded(false, false, false),
        ];

        assert_eq!(rows, [false, true, true, true]);
    }

    #[test]
    fn format_panic_payload_str() {
        let payload: &str = "something went wrong";
        let msg = format_panic_payload(&payload as &dyn std::any::Any);
        assert_eq!(msg, "something went wrong");
    }

    #[test]
    fn format_panic_payload_string() {
        let payload = String::from("owned error message");
        let msg = format_panic_payload(&payload as &dyn std::any::Any);
        assert_eq!(msg, "owned error message");
    }

    #[test]
    fn format_panic_payload_unknown_type() {
        let payload: i32 = 42;
        let msg = format_panic_payload(&payload as &dyn std::any::Any);
        assert_eq!(msg, "unknown panic");
    }

    #[test]
    fn format_panic_message_with_location() {
        let payload: &str = "index out of bounds";
        let msg = format_panic_message(
            &payload as &dyn std::any::Any,
            Some(("src/editor/widget.rs", 1603, 37)),
        );
        assert_eq!(
            msg,
            "Panic at src/editor/widget.rs:1603:37: index out of bounds"
        );
    }

    #[test]
    fn format_panic_message_without_location() {
        let payload = String::from("something failed");
        let msg = format_panic_message(&payload as &dyn std::any::Any, None);
        assert_eq!(msg, "Panic: something failed");
    }

    #[test]
    fn format_panic_message_unknown_payload_with_location() {
        let payload: f64 = 42.5;
        let msg = format_panic_message(&payload as &dyn std::any::Any, Some(("main.rs", 1, 1)));
        assert_eq!(msg, "Panic at main.rs:1:1: unknown panic");
    }
}
