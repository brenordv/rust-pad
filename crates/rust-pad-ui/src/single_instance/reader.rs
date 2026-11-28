//! The accepting side: a thread that claims launch requests from the inbox
//! and hands them to the UI thread.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use anyhow::Context;
use uuid::Uuid;

use super::{create_private_dir, ForwardRequest, INBOX_DIR_NAME, REQUEST_VERSION};

/// Pause between inbox passes.
const PASS_INTERVAL: Duration = Duration::from_millis(150);
/// A `.req` older than this when the reader starts was left by a launch that
/// already gave up (launches wait 5 s).
const STALE_REQUEST_AGE: Duration = Duration::from_secs(10);

/// A claimed request and its id.
pub type Delivery = (Uuid, ForwardRequest);

/// A running inbox reader. While it runs, its thread owns the instance lock,
/// so the lock is released whenever the reader ends, a panic included.
pub struct InstanceGuard {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<File>>,
    receiver: Option<Receiver<Delivery>>,
    repaint: Arc<OnceLock<egui::Context>>,
}

impl InstanceGuard {
    /// Starts the reader over `<dir>/rust-pad-inbox`, creating the inbox when
    /// it doesn't exist. The reader owns `lock` until it stops.
    ///
    /// # Errors
    ///
    /// Returns an error if the inbox can't be created or the thread can't be
    /// spawned; `lock` is dropped then, which releases it.
    pub fn start(lock: File, dir: &Path) -> anyhow::Result<Self> {
        let inbox = dir.join(INBOX_DIR_NAME);
        create_private_dir(&inbox)
            .with_context(|| format!("Failed to create the launch inbox {}", inbox.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let repaint = Arc::new(OnceLock::new());
        let (sender, receiver) = mpsc::channel();
        let thread = {
            let stop = Arc::clone(&stop);
            let repaint = Arc::clone(&repaint);
            std::thread::Builder::new()
                .name("rust-pad-inbox".to_string())
                .spawn(move || {
                    run_reader(&inbox, &sender, &stop, &repaint);
                    lock
                })
                .context("Failed to start the launch inbox reader")?
        };
        Ok(Self {
            stop,
            thread: Some(thread),
            receiver: Some(receiver),
            repaint,
        })
    }

    /// Lets the reader wake the UI when it delivers a request.
    pub fn set_repaint_context(&self, ctx: &egui::Context) {
        self.repaint.get_or_init(|| ctx.clone());
    }

    /// The next delivered request. `Disconnected` means the reader stopped.
    pub fn try_recv(&self) -> Result<Delivery, TryRecvError> {
        match &self.receiver {
            Some(receiver) => receiver.try_recv(),
            None => Err(TryRecvError::Disconnected),
        }
    }

    /// Stops the reader. Returns the lock, which is gone if the reader
    /// panicked, and every request it delivered that nobody received.
    pub fn shutdown(mut self) -> (Option<File>, Vec<Delivery>) {
        self.stop_and_drain()
    }

    fn stop_and_drain(&mut self) -> (Option<File>, Vec<Delivery>) {
        self.stop.store(true, Ordering::SeqCst);
        let lock = self.thread.take().and_then(|handle| {
            handle.thread().unpark();
            match handle.join() {
                Ok(lock) => Some(lock),
                Err(_) => {
                    tracing::error!("Launch inbox reader panicked; its lock was released");
                    None
                }
            }
        });
        let undelivered = self
            .receiver
            .take()
            .map(|receiver| receiver.try_iter().collect())
            .unwrap_or_default();
        (lock, undelivered)
    }
}

#[cfg(test)]
impl InstanceGuard {
    /// A guard whose reader has already stopped; its lock is `lock`.
    pub(crate) fn stopped_for_tests(lock: File) -> Self {
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        Self {
            stop: Arc::new(AtomicBool::new(false)),
            thread: Some(std::thread::spawn(move || lock)),
            receiver: Some(receiver),
            repaint: Arc::new(OnceLock::new()),
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        let (_lock, dropped) = self.stop_and_drain();
        if !dropped.is_empty() {
            let ids: Vec<Uuid> = dropped.iter().map(|(id, _)| *id).collect();
            tracing::warn!(
                count = ids.len(),
                ids = ?ids,
                "Dropped launch requests that were never applied"
            );
        }
    }
}

/// The reader thread's loop: one sweep of stale requests, then a pass every
/// [`PASS_INTERVAL`] until stopped or the receiver is gone.
fn run_reader(
    inbox: &Path,
    sender: &Sender<Delivery>,
    stop: &AtomicBool,
    repaint: &OnceLock<egui::Context>,
) {
    discard_stale(inbox, SystemTime::now());
    let mut failed_passes: u32 = 0;
    while !stop.load(Ordering::SeqCst) {
        match read_pass(inbox, sender, repaint) {
            PassOutcome::ReceiverGone => return,
            PassOutcome::Failed(e) => {
                if failed_passes == 0 {
                    tracing::warn!(
                        error = %e,
                        "Launch inbox can't be read; new launches may open their own windows"
                    );
                }
                failed_passes = failed_passes.saturating_add(1);
            }
            PassOutcome::Read => {
                if failed_passes > 0 {
                    tracing::info!(failed_passes, "Launch inbox readable again");
                    failed_passes = 0;
                }
            }
        }
        std::thread::park_timeout(PASS_INTERVAL);
    }
}

/// How one inbox pass went.
enum PassOutcome {
    /// Every entry was looked at.
    Read,
    /// The inbox or an entry couldn't be read or claimed; carries the first
    /// error. Unclaimed requests are tried again next pass.
    Failed(std::io::Error),
    /// The window stopped listening.
    ReceiverGone,
}

/// Claims, reads and delivers every `.req` in the inbox.
fn read_pass(
    inbox: &Path,
    sender: &Sender<Delivery>,
    repaint: &OnceLock<egui::Context>,
) -> PassOutcome {
    let entries = match std::fs::read_dir(inbox) {
        Ok(entries) => entries,
        Err(e) => return PassOutcome::Failed(e),
    };
    let mut first_error = None;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                first_error.get_or_insert(e);
                continue;
            }
        };
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => continue,
            Err(e) => {
                first_error.get_or_insert(e);
                continue;
            }
        }
        let path = entry.path();
        let Some(request_id) = request_id(&path, "req") else {
            continue;
        };
        let taken = path.with_extension("taken");
        match std::fs::rename(&path, &taken) {
            Ok(()) => tracing::debug!(request_id = %request_id, "Claimed a launch request"),
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => {
                first_error.get_or_insert(e);
                continue;
            }
        }
        let parsed = read_request(&taken);
        remove_taken(&taken, request_id);
        match parsed {
            Ok(request) => {
                if sender.send((request_id, request)).is_err() {
                    return PassOutcome::ReceiverGone;
                }
                tracing::debug!(request_id = %request_id, "Delivered a launch request");
                if let Some(ctx) = repaint.get() {
                    ctx.request_repaint();
                }
            }
            Err(e) => {
                tracing::warn!(
                    request_id = %request_id,
                    error = %format!("{e:#}"),
                    "Discarded a launch request that couldn't be read"
                );
                crate::problem_log::log_problem(
                    "A launch from another rust-pad start couldn't be read and was discarded.",
                );
            }
        }
    }
    match first_error {
        Some(e) => PassOutcome::Failed(e),
        None => PassOutcome::Read,
    }
}

/// The request id in `<uuid>.<extension>`, or `None` for any other name.
fn request_id(path: &Path, extension: &str) -> Option<Uuid> {
    if path.extension()? != extension {
        return None;
    }
    Uuid::parse_str(path.file_stem()?.to_str()?).ok()
}

/// Reads and checks a claimed request.
fn read_request(path: &Path) -> anyhow::Result<ForwardRequest> {
    let body = std::fs::read(path).context("Failed to read a claimed launch request")?;
    let request: ForwardRequest =
        serde_json::from_slice(&body).context("Failed to parse a claimed launch request")?;
    if request.version != REQUEST_VERSION {
        anyhow::bail!("Unsupported launch request version {}", request.version);
    }
    Ok(request)
}

/// Deletes a claimed request after it was read.
fn remove_taken(path: &Path, request_id: Uuid) {
    // Best-effort: the request was already read; the next reader start
    // deletes a leftover `.taken`.
    if let Err(e) = std::fs::remove_file(path) {
        tracing::warn!(
            request_id = %request_id,
            error = %e,
            "Failed to delete a claimed launch request"
        );
    }
}

/// Deletes requests that will never be applied: `.taken` files whose
/// claimer died, and `.req` files older than [`STALE_REQUEST_AGE`] whose
/// launcher gave up. Returns how many were deleted.
fn discard_stale(inbox: &Path, now: SystemTime) -> usize {
    let entries = match std::fs::read_dir(inbox) {
        Ok(entries) => entries,
        Err(e) => {
            // Best-effort: leftovers only cost disk space; the passes report
            // an inbox that can't be read.
            tracing::warn!(error = %e, "Couldn't look for stale launch requests");
            return 0;
        }
    };
    let mut removed = 0;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::debug!(error = %e, "Skipped an unreadable launch inbox entry");
                continue;
            }
        };
        let path = entry.path();
        let stale = if request_id(&path, "taken").is_some() {
            true
        } else if request_id(&path, "req").is_some() {
            // A request whose age can't be read is kept: it may still be live.
            entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|modified| is_stale(modified, now))
        } else {
            false
        };
        if !stale {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) => tracing::debug!(error = %e, "Couldn't delete a stale launch request"),
        }
    }
    if removed > 0 {
        tracing::warn!(removed, "Discarded stale launch requests");
        crate::problem_log::log_problem(&format!(
            "Discarded {removed} launch request(s) left over from earlier rust-pad starts."
        ));
    }
    removed
}

/// Whether a request modified at `modified` is stale at `now`. A time in the
/// future counts as fresh.
fn is_stale(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > STALE_REQUEST_AGE)
}

#[cfg(test)]
mod tests;
