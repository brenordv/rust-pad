//! The launching side: write a request to the inbox and wait for the window
//! that accepts launches to claim it.

use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use uuid::Uuid;

use super::{
    create_private_dir, private_file_options, try_acquire, FallbackReason, ForwardRequest,
    LockOutcome, INBOX_DIR_NAME, REQUEST_VERSION,
};

/// How often and how long a launch waits for its request to be claimed.
#[derive(Debug, Clone, Copy)]
pub struct ForwardTiming {
    /// Pause between checks.
    pub poll: Duration,
    /// Total wait before the launch takes its request back.
    pub timeout: Duration,
}

impl Default for ForwardTiming {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(50),
            timeout: Duration::from_secs(5),
        }
    }
}

/// How a hand-off ended.
pub enum ForwardOutcome {
    /// The window that accepts launches claimed the request.
    Accepted,
    /// No window accepts launches any more and this launch now holds the
    /// lock; the request was taken back, or will reach this launch's own
    /// reader.
    AcquiredWhileWaiting(File),
    /// The request wasn't claimed; carries the reason and the error, if any.
    NotAccepted(FallbackReason, Option<anyhow::Error>),
}

/// Builds the request for a launch, resolving each file against the current
/// directory.
///
/// # Errors
///
/// Returns an error if a path can't be made absolute (an empty path, or a
/// current directory that can't be read).
pub fn build_request(
    files: &[PathBuf],
    new_file_text: Option<String>,
) -> anyhow::Result<ForwardRequest> {
    let files = files
        .iter()
        .map(|file| {
            std::path::absolute(file)
                .context("Failed to resolve a launch path against the current directory")
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok(ForwardRequest {
        version: REQUEST_VERSION,
        files,
        new_file_text,
    })
}

/// Hands `request` to the window holding the instance lock in `dir` and
/// waits for it to be claimed.
pub fn forward(
    dir: &Path,
    request_id: Uuid,
    request: &ForwardRequest,
    timing: ForwardTiming,
) -> ForwardOutcome {
    let inbox = dir.join(INBOX_DIR_NAME);
    let pending = match write_request(&inbox, request_id, request) {
        Ok(path) => path,
        Err(e) => return ForwardOutcome::NotAccepted(FallbackReason::Write, Some(e)),
    };
    let started = Instant::now();
    loop {
        // A request that is gone was claimed. An error checking is retried
        // on the next poll; the timeout bounds the wait either way.
        if matches!(pending.try_exists(), Ok(false)) {
            return ForwardOutcome::Accepted;
        }
        match try_acquire(dir) {
            LockOutcome::Acquired(lock) => return take_over(&pending, lock),
            LockOutcome::Held => {}
            LockOutcome::Unavailable(e) => tracing::debug!(
                error = %format!("{e:#}"),
                "Instance lock unavailable while waiting for a hand-off"
            ),
        }
        if started.elapsed() >= timing.timeout {
            return withdraw(&inbox, &pending);
        }
        std::thread::sleep(timing.poll);
    }
}

/// Writes the request as `<id>.tmp`, then renames it to `<id>.req` so the
/// reader never sees a partial file. Returns the `.req` path.
fn write_request(
    inbox: &Path,
    request_id: Uuid,
    request: &ForwardRequest,
) -> anyhow::Result<PathBuf> {
    create_private_dir(inbox)
        .with_context(|| format!("Failed to create the launch inbox {}", inbox.display()))?;
    let body = serde_json::to_vec(request).context("Failed to encode a launch request")?;
    let temp = inbox.join(format!("{request_id}.tmp"));
    let pending = inbox.join(format!("{request_id}.req"));
    let written = private_file_options()
        .write(true)
        .create_new(true)
        .open(&temp)
        .and_then(|mut file| file.write_all(&body))
        .and_then(|()| std::fs::rename(&temp, &pending));
    if let Err(e) = written {
        // Best-effort: the write already failed; a leftover `.tmp` is never
        // read and only costs a few bytes.
        if let Err(cleanup) = std::fs::remove_file(&temp) {
            if cleanup.kind() != ErrorKind::NotFound {
                tracing::debug!(error = %cleanup, "Failed to remove a launch request temp file");
            }
        }
        return Err(anyhow::Error::new(e).context(format!(
            "Failed to write a launch request to {}",
            inbox.display()
        )));
    }
    Ok(pending)
}

/// The lock came free while the request waited: the accepting window exited
/// or turned the setting off. Takes the request back unless that window
/// claimed it first.
fn take_over(pending: &Path, lock: File) -> ForwardOutcome {
    match std::fs::remove_file(pending) {
        Ok(()) => ForwardOutcome::AcquiredWhileWaiting(lock),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            drop(lock);
            ForwardOutcome::Accepted
        }
        Err(e) => {
            tracing::debug!(
                error = %e,
                "Couldn't take a launch request back; this window's reader will open it"
            );
            ForwardOutcome::AcquiredWhileWaiting(lock)
        }
    }
}

/// Takes the request back after the wait. A request that is already gone
/// was claimed.
fn withdraw(inbox: &Path, pending: &Path) -> ForwardOutcome {
    match std::fs::remove_file(pending) {
        Ok(()) => ForwardOutcome::NotAccepted(FallbackReason::Timeout, None),
        Err(e) if e.kind() == ErrorKind::NotFound => ForwardOutcome::Accepted,
        Err(e) => match pending.try_exists() {
            Ok(false) => ForwardOutcome::Accepted,
            Ok(true) | Err(_) => ForwardOutcome::NotAccepted(
                FallbackReason::Withdraw,
                Some(anyhow::Error::new(e).context(format!(
                    "Failed to take a launch request back from {}",
                    inbox.display()
                ))),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock_in(dir: &Path) -> File {
        match try_acquire(dir) {
            LockOutcome::Acquired(lock) => lock,
            _ => panic!("lock not acquired"),
        }
    }

    #[test]
    fn take_over_of_a_request_already_claimed_is_accepted_and_drops_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let lock = lock_in(dir.path());

        let outcome = take_over(&dir.path().join("claimed.req"), lock);

        assert!(matches!(outcome, ForwardOutcome::Accepted));
        assert!(matches!(try_acquire(dir.path()), LockOutcome::Acquired(_)));
    }

    #[test]
    fn withdraw_of_a_request_already_claimed_is_accepted() {
        let dir = tempfile::tempdir().unwrap();

        let outcome = withdraw(dir.path(), &dir.path().join("claimed.req"));

        assert!(matches!(outcome, ForwardOutcome::Accepted));
    }

    #[cfg(windows)]
    #[test]
    fn take_over_keeps_the_lock_when_the_request_cant_be_deleted() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let pending = dir.path().join("held.req");
        std::fs::write(&pending, b"{}").unwrap();
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&pending)
            .unwrap();

        let outcome = take_over(&pending, lock_in(dir.path()));

        assert!(matches!(outcome, ForwardOutcome::AcquiredWhileWaiting(_)));
    }
}
