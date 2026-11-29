use std::fs::File;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use uuid::Uuid;

use super::*;
use crate::app::tests::test_app;
use crate::single_instance::{FallbackReason, ForwardRequest, InstanceGuard};
use crate::test_support::publish_request;

/// Serializes the tests that look for a message in the shared problem log,
/// so one can't pass on a record another wrote.
static PROBLEM_LOG_TESTS: Mutex<()> = Mutex::new(());

fn problem_log_test() -> MutexGuard<'static, ()> {
    crate::problem_log::init_for_tests();
    PROBLEM_LOG_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn hold_lock(dir: &Path) -> File {
    match single_instance::try_acquire(dir) {
        LockOutcome::Acquired(lock) => lock,
        _ => panic!("lock not acquired"),
    }
}

fn is_held(dir: &Path) -> bool {
    matches!(single_instance::try_acquire(dir), LockOutcome::Held)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An app whose settings file and instance directory live in `dir`.
fn app_in(dir: &Path) -> App {
    let mut app = test_app();
    app.config_path = dir.join("rust-pad.json");
    app.instance_dir = Some(dir.join("data"));
    app
}

fn saved_on(app: &App) -> bool {
    AppConfig::peek_single_instance(&app.config_path)
}

fn logged_since(baseline: usize, needle: &str) -> bool {
    crate::problem_log::records_since(baseline)
        .iter()
        .any(|entry| entry.message.contains(needle))
}

#[test]
fn current_config_saves_off_only_for_standalone() {
    let mut app = test_app();
    let saved = |app: &App| app.current_config().single_instance;

    assert!(!saved(&app));
    for role in [
        InstanceRole::Wanting(WantingReason::ForwardFailed(FallbackReason::Timeout)),
        InstanceRole::Wanting(WantingReason::LockFailed("denied".to_string())),
        InstanceRole::Wanting(WantingReason::Unsupported),
        InstanceRole::Closing(None),
    ] {
        app.instance = role;
        assert!(saved(&app), "{:?} must save on", app.instance);
    }
}

#[test]
fn turning_on_accepts_launches_and_saves_on() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());

    app.set_single_instance(true);

    assert!(matches!(app.instance, InstanceRole::Accepting(_)));
    assert!(saved_on(&app));
    assert!(is_held(&dir.path().join("data")));
}

#[test]
fn turning_off_saves_off_before_the_lock_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut app = app_in(dir.path());
    app.set_single_instance(true);
    let config_path = app.config_path.clone();
    let watcher = {
        let data = data.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let LockOutcome::Acquired(_lock) = single_instance::try_acquire(&data) {
                    return Some(AppConfig::peek_single_instance(&config_path));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            None
        })
    };

    app.set_single_instance(false);

    assert!(matches!(app.instance, InstanceRole::Standalone));
    assert_eq!(
        watcher.join().unwrap(),
        Some(false),
        "the lock must come free, and only after off was saved"
    );
    assert!(!saved_on(&app));
}

#[test]
fn turning_off_keeps_requests_the_reader_already_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut app = app_in(dir.path());
    app.set_single_instance(true);
    let request = ForwardRequest {
        version: 1,
        files: Vec::new(),
        new_file_text: Some("in flight".to_string()),
    };
    let inbox = data.join("rust-pad-inbox");
    publish_request(
        &inbox,
        Uuid::new_v4(),
        &serde_json::to_vec(&request).unwrap(),
    );
    wait_until("the reader to claim the request", || {
        std::fs::read_dir(&inbox).unwrap().next().is_none()
    });

    app.set_single_instance(false);

    assert_eq!(app.pending_requests.len(), 1);
    assert_eq!(app.pending_requests[0].1, request);
}

#[test]
fn turning_off_when_the_save_fails_keeps_the_lock_and_the_setting() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.set_single_instance(true);
    std::fs::remove_file(&app.config_path).unwrap();
    std::fs::create_dir(&app.config_path).unwrap();

    app.set_single_instance(false);

    assert!(matches!(app.instance, InstanceRole::Accepting(_)));
    assert!(is_held(&dir.path().join("data")));
    assert!(logged_since(baseline, "so it stays on"));
}

#[test]
fn turning_off_while_saving_is_blocked_releases_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.set_single_instance(true);
    app.config_save_blocked = true;

    app.set_single_instance(false);

    assert!(matches!(app.instance, InstanceRole::Standalone));
    assert!(!is_held(&dir.path().join("data")));
}

#[test]
fn turning_on_while_another_window_accepts_wants_and_saves_on() {
    let dir = tempfile::tempdir().unwrap();
    let _other = hold_lock(&dir.path().join("data"));
    let mut app = app_in(dir.path());

    app.set_single_instance(true);

    assert!(matches!(
        app.instance,
        InstanceRole::Wanting(WantingReason::HeldByAnotherWindow)
    ));
    assert!(saved_on(&app));
}

#[test]
fn turning_on_with_a_lock_that_cant_be_opened_wants_with_the_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("data"), b"not a directory").unwrap();
    let mut app = app_in(dir.path());

    app.set_single_instance(true);

    assert!(matches!(
        app.instance,
        InstanceRole::Wanting(WantingReason::LockFailed(_))
    ));
}

#[test]
fn turning_on_without_an_instance_directory_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.instance_dir = None;

    app.set_single_instance(true);

    assert!(matches!(
        app.instance,
        InstanceRole::Wanting(WantingReason::Unsupported)
    ));
    assert!(saved_on(&app));
}

#[test]
fn a_closing_window_ignores_the_toggle_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.instance = InstanceRole::Closing(None);

    app.set_single_instance(false);
    app.set_single_instance(true);

    assert!(matches!(app.instance, InstanceRole::Closing(None)));
    assert!(!app.config_path.exists());
}

#[test]
fn a_failed_toggle_save_is_reported() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    std::fs::create_dir(&app.config_path).unwrap();
    app.instance_dir = None;

    app.set_single_instance(true);

    assert!(logged_since(baseline, "won't see the change"));
}

#[test]
fn a_blocked_toggle_save_is_reported_and_writes_nothing() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.config_save_blocked = true;
    app.instance_dir = None;

    app.set_single_instance(true);

    assert!(!app.config_path.exists());
    assert!(logged_since(baseline, "won't see the change"));
}

#[test]
fn an_accepting_guard_counts_as_on() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let mut app = test_app();
    app.instance = InstanceRole::Accepting(InstanceGuard::start(hold_lock(&data), &data).unwrap());

    assert!(app.current_config().single_instance);
}
