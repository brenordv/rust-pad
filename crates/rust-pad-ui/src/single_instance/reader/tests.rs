use std::path::PathBuf;
use std::time::Instant;

use super::*;
use crate::single_instance::{try_acquire, LockOutcome};

fn sample_request() -> ForwardRequest {
    ForwardRequest {
        version: REQUEST_VERSION,
        files: vec![PathBuf::from("/notes/todo.txt")],
        new_file_text: None,
    }
}

fn inbox_with(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, body) in files {
        std::fs::write(dir.path().join(name), body).unwrap();
    }
    dir
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn request_body(request: &ForwardRequest) -> Vec<u8> {
    serde_json::to_vec(request).unwrap()
}

fn pass(inbox: &Path) -> (PassOutcome, Vec<Delivery>) {
    let (sender, receiver) = mpsc::channel();
    let outcome = read_pass(inbox, &sender, &OnceLock::new());
    (outcome, receiver.try_iter().collect())
}

fn set_modified(path: &Path, time: SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn held_lock(dir: &Path) -> File {
    match try_acquire(dir) {
        LockOutcome::Acquired(lock) => lock,
        _ => panic!("lock not acquired"),
    }
}

#[test]
fn is_stale_only_past_the_stale_age() {
    let now = SystemTime::now();

    assert!(is_stale(now - Duration::from_secs(60), now));
    assert!(!is_stale(now - Duration::from_secs(1), now));
    assert!(!is_stale(now + Duration::from_secs(60), now));
}

#[test]
fn request_id_needs_a_uuid_name_and_the_extension() {
    let id = Uuid::new_v4();

    assert_eq!(request_id(Path::new(&format!("{id}.req")), "req"), Some(id));
    assert_eq!(request_id(Path::new(&format!("{id}.tmp")), "req"), None);
    assert_eq!(request_id(Path::new("notes.req"), "req"), None);
}

#[test]
fn read_pass_delivers_a_valid_request_and_deletes_it() {
    let id = Uuid::new_v4();
    let inbox = inbox_with(&[(&format!("{id}.req"), &request_body(&sample_request()))]);

    let (outcome, delivered) = pass(inbox.path());

    assert!(matches!(outcome, PassOutcome::Read));
    assert_eq!(delivered, vec![(id, sample_request())]);
    assert!(names_in(inbox.path()).is_empty());
}

#[test]
fn read_pass_discards_a_malformed_request_and_still_delivers_the_next() {
    let bad = Uuid::new_v4();
    let good = Uuid::new_v4();
    let inbox = inbox_with(&[
        (&format!("{bad}.req"), b"{not json"),
        (&format!("{good}.req"), &request_body(&sample_request())),
    ]);

    let (outcome, delivered) = pass(inbox.path());

    assert!(matches!(outcome, PassOutcome::Read));
    assert_eq!(delivered, vec![(good, sample_request())]);
    assert!(names_in(inbox.path()).is_empty());
}

#[test]
fn read_pass_discards_a_request_with_another_version() {
    let id = Uuid::new_v4();
    let newer = ForwardRequest {
        version: REQUEST_VERSION + 1,
        ..sample_request()
    };
    let inbox = inbox_with(&[(&format!("{id}.req"), &request_body(&newer))]);

    let (_, delivered) = pass(inbox.path());

    assert!(delivered.is_empty());
    assert!(names_in(inbox.path()).is_empty());
}

#[test]
fn read_pass_ignores_temp_files_directories_and_other_names() {
    let id = Uuid::new_v4();
    let inbox = inbox_with(&[(&format!("{id}.tmp"), b"partial"), ("readme.txt", b"x")]);
    std::fs::create_dir(inbox.path().join(format!("{}.req", Uuid::new_v4()))).unwrap();

    let (outcome, delivered) = pass(inbox.path());

    assert!(matches!(outcome, PassOutcome::Read));
    assert!(delivered.is_empty());
    assert_eq!(names_in(inbox.path()).len(), 3);
}

#[test]
fn read_pass_fails_when_the_inbox_is_missing() {
    let dir = tempfile::tempdir().unwrap();

    let (outcome, _) = pass(&dir.path().join("missing"));

    assert!(matches!(outcome, PassOutcome::Failed(_)));
}

#[test]
fn read_pass_stops_when_the_receiver_is_gone() {
    let id = Uuid::new_v4();
    let inbox = inbox_with(&[(&format!("{id}.req"), &request_body(&sample_request()))]);
    let (sender, receiver) = mpsc::channel();
    drop(receiver);

    let outcome = read_pass(inbox.path(), &sender, &OnceLock::new());

    assert!(matches!(outcome, PassOutcome::ReceiverGone));
}

#[test]
fn discard_stale_removes_leftovers_and_keeps_live_requests() {
    let taken = Uuid::new_v4();
    let old = Uuid::new_v4();
    let fresh = Uuid::new_v4();
    let future = Uuid::new_v4();
    let inbox = inbox_with(&[
        (&format!("{taken}.taken"), b"{}"),
        (&format!("{old}.req"), b"{}"),
        (&format!("{fresh}.req"), b"{}"),
        (&format!("{future}.req"), b"{}"),
        ("readme.txt", b"x"),
    ]);
    let now = SystemTime::now();
    set_modified(
        &inbox.path().join(format!("{old}.req")),
        now - Duration::from_secs(60),
    );
    set_modified(
        &inbox.path().join(format!("{future}.req")),
        now + Duration::from_secs(60),
    );

    let removed = discard_stale(inbox.path(), now);

    assert_eq!(removed, 2);
    let mut expected = vec![
        format!("{fresh}.req"),
        format!("{future}.req"),
        "readme.txt".to_string(),
    ];
    expected.sort();
    assert_eq!(names_in(inbox.path()), expected);
}

#[test]
fn shutdown_returns_the_lock_and_requests_nobody_received() {
    let dir = tempfile::tempdir().unwrap();
    let guard = InstanceGuard::start(held_lock(dir.path()), dir.path()).unwrap();
    let id = Uuid::new_v4();
    let inbox = dir.path().join(INBOX_DIR_NAME);
    std::fs::write(
        inbox.join(format!("{id}.req")),
        request_body(&sample_request()),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !names_in(&inbox).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    let (lock, undelivered) = guard.shutdown();

    assert!(lock.is_some());
    assert_eq!(undelivered, vec![(id, sample_request())]);
}

#[test]
fn shutdown_after_a_reader_panic_returns_no_lock_and_doesnt_panic() {
    let (_sender, receiver) = mpsc::channel();
    let thread = std::thread::spawn(|| -> File { panic!("reader failed") });
    let guard = InstanceGuard {
        stop: Arc::new(AtomicBool::new(false)),
        thread: Some(thread),
        receiver: Some(receiver),
        repaint: Arc::new(OnceLock::new()),
    };

    let (lock, undelivered) = guard.shutdown();

    assert!(lock.is_none());
    assert!(undelivered.is_empty());
}

#[test]
fn try_recv_reports_disconnected_after_the_reader_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut guard = InstanceGuard::start(held_lock(dir.path()), dir.path()).unwrap();
    let _ = guard.stop_and_drain();

    assert!(matches!(guard.try_recv(), Err(TryRecvError::Disconnected)));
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

#[test]
fn the_reader_keeps_going_after_passes_fail() {
    let dir = tempfile::tempdir().unwrap();
    let guard = InstanceGuard::start(held_lock(dir.path()), dir.path()).unwrap();
    let inbox = dir.path().join(INBOX_DIR_NAME);
    std::fs::remove_dir(&inbox).unwrap();
    std::thread::sleep(PASS_INTERVAL * 3);
    std::fs::create_dir(&inbox).unwrap();
    let id = Uuid::new_v4();

    std::fs::write(
        inbox.join(format!("{id}.req")),
        request_body(&sample_request()),
    )
    .unwrap();

    assert_eq!(
        receive_within(&guard, Duration::from_secs(5)),
        Some((id, sample_request()))
    );
}

#[cfg(windows)]
#[test]
fn read_pass_leaves_a_request_it_cant_claim_for_the_next_pass() {
    use std::os::windows::fs::OpenOptionsExt;

    let id = Uuid::new_v4();
    let inbox = inbox_with(&[(&format!("{id}.req"), &request_body(&sample_request()))]);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(inbox.path().join(format!("{id}.req")))
        .unwrap();

    let (blocked, nothing) = pass(inbox.path());
    drop(held);
    let (_, delivered) = pass(inbox.path());

    assert!(matches!(blocked, PassOutcome::Failed(_)));
    assert!(nothing.is_empty());
    assert_eq!(delivered, vec![(id, sample_request())]);
}

#[test]
fn discard_stale_on_a_missing_inbox_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();

    assert_eq!(
        discard_stale(&dir.path().join("missing"), SystemTime::now()),
        0
    );
}

#[test]
fn dropping_a_guard_with_undelivered_requests_releases_the_lock() {
    let dir = tempfile::tempdir().unwrap();
    let guard = InstanceGuard::start(held_lock(dir.path()), dir.path()).unwrap();
    let inbox = dir.path().join(INBOX_DIR_NAME);
    std::fs::write(
        inbox.join(format!("{}.req", Uuid::new_v4())),
        request_body(&sample_request()),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !names_in(&inbox).is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    drop(guard);

    assert!(matches!(try_acquire(dir.path()), LockOutcome::Acquired(_)));
}
