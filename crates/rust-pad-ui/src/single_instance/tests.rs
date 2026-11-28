use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::reader::Delivery;
use super::*;

fn quick() -> ForwardTiming {
    ForwardTiming {
        poll: Duration::from_millis(10),
        timeout: Duration::from_secs(5),
    }
}

fn short() -> ForwardTiming {
    ForwardTiming {
        poll: Duration::from_millis(10),
        timeout: Duration::from_millis(200),
    }
}

fn sample_request() -> ForwardRequest {
    ForwardRequest {
        version: REQUEST_VERSION,
        files: vec![PathBuf::from("/notes/todo.txt")],
        new_file_text: Some("hello".to_string()),
    }
}

fn hold_lock(dir: &Path) -> File {
    match try_acquire(dir) {
        LockOutcome::Acquired(lock) => lock,
        LockOutcome::Held => panic!("lock already held"),
        LockOutcome::Unavailable(e) => panic!("lock unavailable: {e:#}"),
    }
}

fn is_held(dir: &Path) -> bool {
    matches!(try_acquire(dir), LockOutcome::Held)
}

fn inbox_names(dir: &Path) -> Vec<String> {
    match std::fs::read_dir(dir.join(INBOX_DIR_NAME)) {
        Ok(entries) => entries
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

fn receive_within(guard: &InstanceGuard, wait: Duration) -> Option<Delivery> {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if let Ok(delivery) = guard.try_recv() {
            return Some(delivery);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

fn accepting_guard(dir: &Path) -> InstanceGuard {
    InstanceGuard::start(hold_lock(dir), dir).unwrap()
}

fn open_window(launch: Launch) -> OpenWindow {
    match launch {
        Launch::Open(window) => window,
        Launch::HandedOff => panic!("expected a window, the launch was handed off"),
    }
}

fn release_after(lock: File, delay: Duration) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        drop(lock);
    })
}

// ── try_acquire ─────────────────────────────────────────────────────

#[test]
fn try_acquire_takes_a_free_lock_and_creates_the_directory() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("data");

    let outcome = try_acquire(&dir);

    assert!(matches!(outcome, LockOutcome::Acquired(_)));
    assert!(dir.join(LOCK_FILE_NAME).is_file());
}

#[test]
fn try_acquire_reports_held_for_a_second_handle() {
    let dir = tempfile::tempdir().unwrap();
    let _first = hold_lock(dir.path());

    assert!(is_held(dir.path()));
}

#[test]
fn try_acquire_takes_the_lock_once_the_holder_drops_it() {
    let dir = tempfile::tempdir().unwrap();
    drop(hold_lock(dir.path()));

    assert!(matches!(try_acquire(dir.path()), LockOutcome::Acquired(_)));
}

#[test]
fn try_acquire_is_unavailable_when_a_file_sits_where_the_directory_goes() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("data");
    std::fs::write(&dir, b"not a directory").unwrap();

    assert!(matches!(try_acquire(&dir), LockOutcome::Unavailable(_)));
}

// ── roles ───────────────────────────────────────────────────────────

#[test]
fn saved_setting_is_off_only_for_standalone() {
    let dir = tempfile::tempdir().unwrap();
    let accepting = InstanceRole::Accepting(accepting_guard(dir.path()));

    assert!(!InstanceRole::Standalone.saved_setting());
    assert!(accepting.saved_setting());
    assert!(InstanceRole::Wanting(WantingReason::Unsupported).saved_setting());
    assert!(InstanceRole::Closing(None).saved_setting());
}

// ── build_request and forward ───────────────────────────────────────

#[test]
fn build_request_makes_relative_paths_absolute() {
    let request = build_request(&[PathBuf::from("notes.txt")], None).unwrap();

    assert!(request.files[0].is_absolute());
    assert!(request.files[0].ends_with("notes.txt"));
    assert_eq!(request.version, REQUEST_VERSION);
}

#[test]
fn build_request_fails_for_an_empty_path() {
    assert!(build_request(&[PathBuf::new()], None).is_err());
}

#[test]
fn forward_hands_the_request_to_a_running_reader() {
    let dir = tempfile::tempdir().unwrap();
    let guard = accepting_guard(dir.path());
    let request_id = Uuid::new_v4();

    let outcome = forward(dir.path(), request_id, &sample_request(), quick());

    assert!(matches!(outcome, ForwardOutcome::Accepted));
    assert_eq!(
        receive_within(&guard, Duration::from_secs(5)),
        Some((request_id, sample_request()))
    );
}

#[test]
fn forward_times_out_and_takes_the_request_back_without_a_reader() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());

    let outcome = forward(dir.path(), Uuid::new_v4(), &sample_request(), short());

    assert!(matches!(
        outcome,
        ForwardOutcome::NotAccepted(FallbackReason::Timeout, None)
    ));
    assert!(inbox_names(dir.path()).is_empty());
}

#[test]
fn forward_takes_the_lock_when_the_holder_releases_it_mid_wait() {
    let dir = tempfile::tempdir().unwrap();
    let releaser = release_after(hold_lock(dir.path()), Duration::from_millis(100));

    let outcome = forward(dir.path(), Uuid::new_v4(), &sample_request(), quick());
    releaser.join().unwrap();

    assert!(matches!(outcome, ForwardOutcome::AcquiredWhileWaiting(_)));
    assert!(inbox_names(dir.path()).is_empty());
}

#[test]
fn forward_counts_a_request_claimed_before_the_lock_freed_as_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let lock = hold_lock(dir.path());
    let request_id = Uuid::new_v4();
    let pending = dir
        .path()
        .join(INBOX_DIR_NAME)
        .join(format!("{request_id}.req"));
    let claimer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !pending.exists() {
            assert!(Instant::now() < deadline, "the request never appeared");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::fs::rename(&pending, pending.with_extension("taken")).unwrap();
        drop(lock);
    });

    let outcome = forward(dir.path(), request_id, &sample_request(), quick());
    claimer.join().unwrap();

    assert!(matches!(outcome, ForwardOutcome::Accepted));
}

#[test]
fn forward_reports_a_write_failure_and_leaves_no_temp_file() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());
    let request_id = Uuid::new_v4();
    let inbox = dir.path().join(INBOX_DIR_NAME);
    std::fs::create_dir_all(inbox.join(format!("{request_id}.req"))).unwrap();

    let outcome = forward(dir.path(), request_id, &sample_request(), short());

    assert!(matches!(
        outcome,
        ForwardOutcome::NotAccepted(FallbackReason::Write, Some(_))
    ));
    assert_eq!(inbox_names(dir.path()), vec![format!("{request_id}.req")]);
}

#[test]
fn forward_reports_a_write_failure_when_the_inbox_is_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());
    std::fs::write(dir.path().join(INBOX_DIR_NAME), b"not a directory").unwrap();

    let outcome = forward(dir.path(), Uuid::new_v4(), &sample_request(), short());

    assert!(matches!(
        outcome,
        ForwardOutcome::NotAccepted(FallbackReason::Write, Some(_))
    ));
}

#[cfg(windows)]
#[test]
fn forward_reports_a_failed_withdraw_when_the_request_is_held_open() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());
    let request_id = Uuid::new_v4();
    let pending = dir
        .path()
        .join(INBOX_DIR_NAME)
        .join(format!("{request_id}.req"));
    let (opened_tx, opened_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let file = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&pending)
            {
                Ok(file) => break file,
                Err(_) => {
                    assert!(Instant::now() < deadline, "the request never appeared");
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        };
        opened_tx.send(()).unwrap();
        done_rx.recv().unwrap();
        drop(file);
    });
    let forwarder = {
        let dir = dir.path().to_path_buf();
        std::thread::spawn(move || {
            forward(
                &dir,
                request_id,
                &sample_request(),
                ForwardTiming {
                    poll: Duration::from_millis(10),
                    timeout: Duration::from_millis(500),
                },
            )
        })
    };
    opened_rx.recv().unwrap();

    let outcome = forwarder.join().unwrap();
    done_tx.send(()).unwrap();
    holder.join().unwrap();

    assert!(matches!(
        outcome,
        ForwardOutcome::NotAccepted(FallbackReason::Withdraw, Some(_))
    ));
}

// ── resolve_launch ──────────────────────────────────────────────────

fn resolve(on: bool, dir: Option<&Path>, timing: ForwardTiming) -> Launch {
    resolve_launch(on, dir, || Ok(sample_request()), || true, timing)
}

#[test]
fn resolve_launch_off_opens_a_standalone_window_and_touches_nothing() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("data");

    let role = open_window(resolve(false, Some(&dir), quick())).into_role();

    assert!(matches!(role, InstanceRole::Standalone));
    assert!(!dir.exists());
}

#[test]
fn resolve_launch_without_an_instance_directory_wants_but_is_unsupported() {
    let role = open_window(resolve(true, None, quick())).into_role();

    assert!(matches!(
        role,
        InstanceRole::Wanting(WantingReason::Unsupported)
    ));
}

#[test]
fn resolve_launch_with_a_free_lock_accepts_launches() {
    let dir = tempfile::tempdir().unwrap();

    let window = open_window(resolve(true, Some(dir.path()), quick()));
    let role = window.into_role();

    assert!(matches!(role, InstanceRole::Accepting(_)));
    assert!(is_held(dir.path()));
}

#[test]
fn resolve_launch_with_a_free_lock_opens_standalone_when_the_setting_was_just_turned_off() {
    let dir = tempfile::tempdir().unwrap();

    let launch = resolve_launch(
        true,
        Some(dir.path()),
        || Ok(sample_request()),
        || false,
        quick(),
    );

    assert!(matches!(
        open_window(launch).into_role(),
        InstanceRole::Standalone
    ));
    assert!(!is_held(dir.path()));
}

#[test]
fn resolve_launch_hands_off_to_a_running_window() {
    let dir = tempfile::tempdir().unwrap();
    let guard = accepting_guard(dir.path());

    let launch = resolve(true, Some(dir.path()), quick());

    assert!(matches!(launch, Launch::HandedOff));
    let (_, delivered) = receive_within(&guard, Duration::from_secs(5)).unwrap();
    assert_eq!(delivered, sample_request());
}

#[test]
fn resolve_launch_opens_a_fallback_window_when_nobody_claims_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());

    let role = open_window(resolve(true, Some(dir.path()), short())).into_role();

    assert!(matches!(
        role,
        InstanceRole::Wanting(WantingReason::ForwardFailed(FallbackReason::Timeout))
    ));
}

#[test]
fn resolve_launch_opens_a_fallback_window_when_the_request_cant_be_built() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = hold_lock(dir.path());

    let launch = resolve_launch(
        true,
        Some(dir.path()),
        || Err(anyhow::anyhow!("no current directory")),
        || true,
        quick(),
    );

    assert!(matches!(
        open_window(launch).into_role(),
        InstanceRole::Wanting(WantingReason::ForwardFailed(FallbackReason::Build))
    ));
    assert!(inbox_names(dir.path()).is_empty());
}

#[test]
fn resolve_launch_wants_but_reports_a_lock_that_cant_be_opened() {
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("data");
    std::fs::write(&dir, b"not a directory").unwrap();

    let role = open_window(resolve(true, Some(&dir), quick())).into_role();

    assert!(matches!(
        role,
        InstanceRole::Wanting(WantingReason::LockFailed(_))
    ));
}

#[test]
fn resolve_launch_takes_over_from_a_window_that_exits_while_it_waits() {
    let dir = tempfile::tempdir().unwrap();
    let releaser = release_after(hold_lock(dir.path()), Duration::from_millis(100));

    let window = open_window(resolve(true, Some(dir.path()), quick()));
    releaser.join().unwrap();

    assert!(window.took_over_from_exiting_window);
    assert!(matches!(window.into_role(), InstanceRole::Accepting(_)));
}

#[test]
fn resolve_launch_after_a_take_over_reads_the_setting_again() {
    let dir = tempfile::tempdir().unwrap();
    let releaser = release_after(hold_lock(dir.path()), Duration::from_millis(100));

    let launch = resolve_launch(
        true,
        Some(dir.path()),
        || Ok(sample_request()),
        || false,
        quick(),
    );
    releaser.join().unwrap();

    let window = open_window(launch);
    assert!(window.took_over_from_exiting_window);
    assert!(matches!(window.into_role(), InstanceRole::Standalone));
    assert!(!is_held(dir.path()));
}

#[test]
fn into_role_wants_and_releases_the_lock_when_the_reader_cant_start() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(INBOX_DIR_NAME), b"not a directory").unwrap();

    let role = open_window(resolve(true, Some(dir.path()), quick())).into_role();

    assert!(matches!(
        role,
        InstanceRole::Wanting(WantingReason::LockFailed(_))
    ));
    assert!(!is_held(dir.path()));
}
