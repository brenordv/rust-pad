use std::fs::File;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rust_pad_config::WorkspaceStore;
use uuid::Uuid;

use super::*;
use crate::app::activity_bar::ActivityAction;
use crate::app::tests::test_app;
use crate::app::StartupArgs;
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

fn logged_count(baseline: usize, needle: &str) -> usize {
    crate::problem_log::records_since(baseline)
        .iter()
        .filter(|entry| entry.message.contains(needle))
        .count()
}

/// An app in `dir` whose current settings count as saved, as after a launch.
fn launched_in(dir: &Path) -> App {
    let mut app = app_in(dir);
    app.settings_save = SettingsSaveState::after_load(app.current_config(), None);
    app
}

fn read_saved(path: &Path) -> AppConfig {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

const SAVE_FAILED: &str = "Couldn't save settings:";
const SAVING_AGAIN: &str = "Settings are being saved again.";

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

#[test]
fn flush_tick_saves_a_workspace_opened_since_the_last_clean_exit() {
    let dir = tempfile::tempdir().unwrap();
    let store_path = dir.path().join("workspace.redb");
    let mut app = app_in(dir.path());
    app.current_config().save(&app.config_path).unwrap();
    app.workspace_store = Some(WorkspaceStore::open(&store_path).unwrap());
    app.create_workspace("Work");
    let workspace_id = app.workspace_sidebar.workspace_id.clone();
    let config_path = app.config_path.clone();
    app.last_flush = Instant::now()
        .checked_sub(Duration::from_secs(crate::app::FLUSH_INTERVAL_SECS + 1))
        .unwrap();

    let harness = egui_kittest::Harness::builder().build_eframe(move |cc| {
        App::install_fonts(&cc.egui_ctx);
        app
    });
    drop(harness);

    let store = WorkspaceStore::open(&store_path).unwrap();
    assert!(AppConfig::load_or_create(&config_path).workspace_sidebar_visible);
    assert_eq!(store.get_active_workspace_id().unwrap(), workspace_id);
}

#[test]
fn maybe_save_settings_writes_nothing_when_settings_are_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = launched_in(dir.path());

    app.maybe_save_settings();

    assert!(!app.config_path.exists());
}

#[test]
fn maybe_save_settings_writes_nothing_while_saving_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.config_save_blocked = true;

    app.maybe_save_settings();

    assert!(!app.config_path.exists());
}

#[test]
fn a_failing_settings_save_is_reported_once() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    std::fs::create_dir(&app.config_path).unwrap();

    app.maybe_save_settings();
    app.maybe_save_settings();

    assert_eq!(
        logged_count(
            baseline,
            "Couldn't save settings: Couldn't write the settings file"
        ),
        1
    );
    assert!(app.config_path.is_dir());
}

#[test]
fn a_settings_save_after_a_failure_retries_and_reports_recovery() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    std::fs::create_dir(&app.config_path).unwrap();
    app.maybe_save_settings();
    std::fs::remove_dir(&app.config_path).unwrap();

    app.maybe_save_settings();

    assert_eq!(read_saved(&app.config_path), app.current_config());
    assert_eq!(logged_count(baseline, SAVING_AGAIN), 1);
}

#[test]
fn a_second_window_keeps_the_first_windows_open_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = launched_in(dir.path());
    first.workspace_store = Some(WorkspaceStore::open(&dir.path().join("workspace.redb")).unwrap());
    first.create_workspace("Work");
    first.maybe_save_settings();
    let mut second = launched_in(dir.path());
    second.word_wrap = true;

    second.maybe_save_settings();

    let saved = read_saved(&second.config_path);
    assert!(saved.workspace_sidebar_visible);
    assert!(saved.word_wrap);
}

#[test]
fn a_window_without_the_workspace_store_never_saves_the_sidebar_flag() {
    let dir = tempfile::tempdir().unwrap();
    let mut first = launched_in(dir.path());
    first.workspace_store = Some(WorkspaceStore::open(&dir.path().join("workspace.redb")).unwrap());
    first.create_workspace("Work");
    first.maybe_save_settings();
    let mut second = launched_in(dir.path());
    second.handle_activity_action(ActivityAction::ToggleWorkspace);
    second.maybe_save_settings();
    second.handle_activity_action(ActivityAction::ToggleWorkspace);
    second.word_wrap = true;

    second.maybe_save_settings();

    let saved = read_saved(&second.config_path);
    assert!(saved.workspace_sidebar_visible);
    assert!(saved.word_wrap);
}

#[test]
fn a_launched_window_counts_its_loaded_settings_as_saved() {
    let harness = egui_kittest::Harness::builder().build_eframe(|cc| {
        App::new(
            cc,
            StartupArgs {
                portable: true,
                ..Default::default()
            },
        )
    });

    let app = harness.state();
    assert_eq!(app.settings_save.last_saved, Some(app.current_config()));
}

#[test]
fn a_second_window_closing_keeps_the_first_windows_open_workspace() {
    use eframe::App as _;

    let dir = tempfile::tempdir().unwrap();
    let mut first = launched_in(dir.path());
    first.workspace_store = Some(WorkspaceStore::open(&dir.path().join("workspace.redb")).unwrap());
    first.create_workspace("Work");
    first.maybe_save_settings();
    let mut second = launched_in(dir.path());
    second.word_wrap = true;

    second.on_exit();

    let saved = read_saved(&second.config_path);
    assert!(saved.workspace_sidebar_visible);
    assert!(saved.word_wrap);
}

#[test]
fn single_instance_turned_off_stays_off_when_a_wanting_window_saves() {
    let dir = tempfile::tempdir().unwrap();
    let mut accepting = launched_in(dir.path());
    accepting.set_single_instance(true);
    let mut wanting = launched_in(dir.path());
    wanting.set_single_instance(true);
    accepting.set_single_instance(false);
    wanting.word_wrap = true;

    wanting.maybe_save_settings();

    assert!(matches!(
        wanting.instance,
        InstanceRole::Wanting(WantingReason::HeldByAnotherWindow)
    ));
    assert!(!saved_on(&wanting));
    assert!(read_saved(&wanting.config_path).word_wrap);
}

#[test]
fn a_theme_reset_at_load_reaches_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    let on_disk = AppConfig {
        current_theme: "Gone".to_string(),
        ..app.current_config()
    };
    on_disk.save(&app.config_path).unwrap();
    app.settings_save = SettingsSaveState::after_load(app.current_config(), Some("Gone"));

    app.maybe_save_settings();

    assert_eq!(
        read_saved(&app.config_path).current_theme,
        app.current_config().current_theme
    );
}

#[test]
fn a_toggle_save_after_a_failing_tick_reports_recovery() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.instance_dir = None;
    std::fs::create_dir(&app.config_path).unwrap();
    app.maybe_save_settings();
    std::fs::remove_dir(&app.config_path).unwrap();

    app.set_single_instance(true);

    assert!(saved_on(&app));
    assert_eq!(logged_count(baseline, SAVING_AGAIN), 1);
}

#[test]
fn a_failed_save_on_exit_is_reported() {
    use eframe::App as _;

    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    std::fs::create_dir(&app.config_path).unwrap();

    app.on_exit();

    assert_eq!(logged_count(baseline, "Failed to save config on exit"), 1);
}

#[test]
fn a_failed_toggle_save_counts_as_the_start_of_a_failing_streak() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = app_in(dir.path());
    app.instance_dir = None;
    std::fs::create_dir(&app.config_path).unwrap();
    app.set_single_instance(true);
    app.maybe_save_settings();
    std::fs::remove_dir(&app.config_path).unwrap();

    app.maybe_save_settings();

    assert_eq!(logged_count(baseline, SAVE_FAILED), 0);
    assert_eq!(logged_count(baseline, SAVING_AGAIN), 1);
}

#[test]
fn a_tick_with_nothing_to_save_ends_a_failing_streak() {
    let _serial = problem_log_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = launched_in(dir.path());
    std::fs::create_dir(&app.config_path).unwrap();
    app.word_wrap = !app.word_wrap;
    app.maybe_save_settings();
    app.word_wrap = !app.word_wrap;
    app.maybe_save_settings();
    app.show_line_numbers = !app.show_line_numbers;

    app.maybe_save_settings();

    assert_eq!(logged_count(baseline, SAVE_FAILED), 2);
}
