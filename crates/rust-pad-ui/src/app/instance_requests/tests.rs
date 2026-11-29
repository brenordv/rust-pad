use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{ViewportCommand, ViewportId};

use super::*;
use crate::app::tests::test_app;
use crate::single_instance::{try_acquire, InstanceGuard, LockOutcome};
use crate::test_support::publish_request;

fn tick(app: &mut App, raw: &egui::RawInput) -> Vec<ViewportCommand> {
    let ctx = egui::Context::default();
    let output = ctx.run_logic(raw, |ctx| app.instance_tick(ctx));
    output
        .viewport_commands
        .get(&ViewportId::ROOT)
        .cloned()
        .unwrap_or_default()
}

fn close_request() -> egui::RawInput {
    let mut raw = egui::RawInput::default();
    raw.viewports.insert(
        ViewportId::ROOT,
        egui::ViewportInfo {
            events: vec![egui::ViewportEvent::Close],
            minimized: Some(false),
            occluded: Some(false),
            ..Default::default()
        },
    );
    raw
}

fn hold_lock(dir: &Path) -> File {
    match try_acquire(dir) {
        LockOutcome::Acquired(lock) => lock,
        _ => panic!("lock not acquired"),
    }
}

fn is_held(dir: &Path) -> bool {
    matches!(try_acquire(dir), LockOutcome::Held)
}

fn text_request(text: &str) -> ForwardRequest {
    ForwardRequest {
        version: 1,
        files: Vec::new(),
        new_file_text: Some(text.to_string()),
    }
}

fn accepting_app(dir: &Path) -> App {
    let mut app = test_app();
    app.instance = InstanceRole::Accepting(InstanceGuard::start(hold_lock(dir), dir).unwrap());
    app
}

fn drop_request(dir: &Path, request: &ForwardRequest) -> Uuid {
    let id = Uuid::new_v4();
    publish_request(
        &dir.join("rust-pad-inbox"),
        id,
        &serde_json::to_vec(request).unwrap(),
    );
    id
}

fn tick_until_received(app: &mut App) -> Vec<ViewportCommand> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let commands = tick(app, &egui::RawInput::default());
        if !commands.is_empty() || Instant::now() >= deadline {
            return commands;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn logged_since(baseline: usize, needle: &str) -> bool {
    crate::problem_log::records_since(baseline)
        .iter()
        .any(|entry| entry.message.contains(needle))
}

/// Serializes the tests that look for the same message in the shared
/// problem log, so one can't pass on a record another wrote.
static LOST_REQUEST_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lost_request_test() -> std::sync::MutexGuard<'static, ()> {
    crate::problem_log::init_for_tests();
    LOST_REQUEST_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn a_pending_request_opens_its_file() {
    let mut app = test_app();
    app.pending_requests.push_back((
        Uuid::new_v4(),
        ForwardRequest {
            version: 1,
            files: vec![PathBuf::from("/notes/todo.txt")],
            new_file_text: None,
        },
    ));

    tick(&mut app, &egui::RawInput::default());

    assert_eq!(app.io_activity.pending_reads, 1);
    assert!(app.pending_requests.is_empty());
}

#[test]
fn a_pending_request_adds_a_tab_with_its_text() {
    let mut app = test_app();
    let tabs_before = app.tabs.tab_count();
    app.pending_requests
        .push_back((Uuid::new_v4(), text_request("hello")));

    tick(&mut app, &egui::RawInput::default());

    assert_eq!(app.tabs.tab_count(), tabs_before + 1);
    assert_eq!(app.tabs.active_doc().buffer.to_string(), "hello");
}

#[test]
fn a_delivered_request_brings_the_window_forward_and_waits_behind_a_modal() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = accepting_app(dir.path());
    app.settings_open = true;
    let tabs_before = app.tabs.tab_count();
    drop_request(dir.path(), &text_request("from a launch"));

    let commands = tick_until_received(&mut app);

    assert_eq!(
        commands,
        vec![
            ViewportCommand::Minimized(false),
            ViewportCommand::Focus,
            ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational),
        ]
    );
    assert_eq!(app.pending_requests.len(), 1);
    assert_eq!(app.tabs.tab_count(), tabs_before);
}

#[test]
fn a_waiting_request_is_applied_once_the_modal_closes() {
    let mut app = test_app();
    app.settings_open = true;
    app.pending_requests
        .push_back((Uuid::new_v4(), text_request("later")));
    tick(&mut app, &egui::RawInput::default());
    app.settings_open = false;

    tick(&mut app, &egui::RawInput::default());

    assert!(app.pending_requests.is_empty());
    assert_eq!(app.tabs.active_doc().buffer.to_string(), "later");
}

#[test]
fn a_close_keeps_the_lock_and_the_saved_setting() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = accepting_app(dir.path());

    let commands = tick(&mut app, &close_request());

    assert!(commands.is_empty());
    assert!(matches!(app.instance, InstanceRole::Closing(Some(_))));
    assert!(is_held(dir.path()));
    assert!(app.current_config().single_instance);
}

#[test]
fn a_closing_window_drops_its_pending_requests_and_reports_them() {
    let _serial = lost_request_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = accepting_app(dir.path());
    let tabs_before = app.tabs.tab_count();
    app.pending_requests
        .push_back((Uuid::new_v4(), text_request("too late")));

    tick(&mut app, &close_request());
    tick(&mut app, &egui::RawInput::default());

    assert!(app.pending_requests.is_empty());
    assert_eq!(app.tabs.tab_count(), tabs_before);
    assert!(logged_since(baseline, "arrived as it closed"));
}

#[test]
fn a_closing_window_applies_nothing() {
    let mut app = test_app();
    app.instance = InstanceRole::Closing(None);
    let tabs_before = app.tabs.tab_count();
    app.pending_requests
        .push_back((Uuid::new_v4(), text_request("ignored")));

    tick(&mut app, &egui::RawInput::default());

    assert_eq!(app.tabs.tab_count(), tabs_before);
}

#[test]
fn a_stopped_reader_leaves_the_window_wanting_and_reports_it() {
    crate::problem_log::init_for_tests();
    let baseline = crate::problem_log::snapshot_record_count();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    app.instance = InstanceRole::Accepting(InstanceGuard::stopped_for_tests(hold_lock(dir.path())));

    tick(&mut app, &egui::RawInput::default());

    assert!(matches!(
        app.instance,
        InstanceRole::Wanting(WantingReason::ReaderStopped)
    ));
    assert!(!is_held(dir.path()));
    assert!(logged_since(baseline, "stopped opening files"));
}

#[test]
fn report_single_instance_fallback_logs_a_lock_failure() {
    crate::problem_log::init_for_tests();
    let baseline = crate::problem_log::snapshot_record_count();

    App::report_single_instance_fallback(&InstanceRole::Wanting(WantingReason::LockFailed(
        "denied".to_string(),
    )));

    assert!(logged_since(baseline, "Single instance couldn't be set up"));
}

#[test]
fn report_single_instance_fallback_logs_a_failed_hand_off() {
    crate::problem_log::init_for_tests();
    let baseline = crate::problem_log::snapshot_record_count();

    App::report_single_instance_fallback(&InstanceRole::Wanting(WantingReason::ForwardFailed(
        crate::single_instance::FallbackReason::Timeout,
    )));

    assert!(logged_since(baseline, "couldn't hand its files"));
}

#[test]
fn a_standalone_window_reports_queued_requests_it_drops_on_close() {
    let _serial = lost_request_test();
    let baseline = crate::problem_log::snapshot_record_count();
    let mut app = test_app();
    app.settings_open = true;
    app.pending_requests
        .push_back((Uuid::new_v4(), text_request("carried over")));

    tick(&mut app, &close_request());

    assert!(app.pending_requests.is_empty());
    assert!(logged_since(baseline, "arrived as it closed"));
}

#[test]
fn an_accepting_window_whose_close_is_cancelled_keeps_accepting() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = accepting_app(dir.path());
    app.tabs.active_doc_mut().insert_text("unsaved");

    let commands = tick(&mut app, &close_request());
    app.dialog_state = crate::app::DialogState::None;
    drop_request(dir.path(), &text_request("after the cancel"));
    tick_until_received(&mut app);

    assert_eq!(commands, vec![ViewportCommand::CancelClose]);
    assert!(matches!(app.instance, InstanceRole::Accepting(_)));
    assert!(is_held(dir.path()));
    assert_eq!(app.tabs.active_doc().buffer.to_string(), "after the cancel");
}

#[test]
fn a_standalone_window_closes_without_changing_its_role() {
    let mut app = test_app();

    let commands = tick(&mut app, &close_request());

    assert!(commands.is_empty());
    assert!(matches!(app.instance, InstanceRole::Standalone));
}

#[test]
fn a_wanting_window_closes_and_keeps_saving_on() {
    let mut app = test_app();
    app.instance = InstanceRole::Wanting(WantingReason::HeldByAnotherWindow);

    tick(&mut app, &close_request());

    assert!(matches!(
        app.instance,
        InstanceRole::Wanting(WantingReason::HeldByAnotherWindow)
    ));
    assert!(app.current_config().single_instance);
}
