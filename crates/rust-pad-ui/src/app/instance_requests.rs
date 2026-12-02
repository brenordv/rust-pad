//! Single-instance work on the app side: the startup report, the per-frame
//! tick (close guard, keeping the instance lock through a close), and
//! applying launches handed over by the inbox reader.

use std::sync::mpsc::TryRecvError;

use eframe::egui;
use uuid::Uuid;

use super::App;
use crate::single_instance::{ForwardRequest, InstanceGuard, InstanceRole, WantingReason};

impl App {
    /// Records in Help > Problems why a launch whose setting is on didn't
    /// get a window that accepts launches, for the failures the user can't
    /// otherwise see.
    pub(crate) fn report_single_instance_fallback(role: &InstanceRole) {
        let message = match role {
            InstanceRole::Wanting(WantingReason::LockFailed(_)) => {
                "Single instance couldn't be set up; new launches open their own windows. \
                 See Settings > General."
            }
            InstanceRole::Wanting(WantingReason::ForwardFailed(_)) => {
                "This launch couldn't hand its files to the running rust-pad window, so it \
                 opened its own window."
            }
            InstanceRole::Wanting(
                WantingReason::HeldByAnotherWindow
                | WantingReason::Unsupported
                | WantingReason::ReaderStopped,
            )
            | InstanceRole::Standalone
            | InstanceRole::Accepting(_)
            | InstanceRole::Closing(_) => return,
        };
        crate::problem_log::log_problem(message);
    }

    /// Runs on every frame, also while the window is minimized or occluded.
    pub(crate) fn instance_tick(&mut self, ctx: &egui::Context) {
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        let cancelled = self.guard_unpersisted_close(ctx);
        if close_requested && !cancelled {
            self.let_close_through();
            return;
        }
        if matches!(self.instance, InstanceRole::Closing(_)) {
            return;
        }
        self.receive_requests(ctx);
        self.apply_pending_requests();
    }

    /// Prepares a window whose close goes through. An accepting window stops
    /// its inbox reader but keeps the lock until it is dropped, after its
    /// databases have closed. Requests that were never applied, in any role,
    /// are lost; their count is reported.
    fn let_close_through(&mut self) {
        let undelivered = match self.take_accepting_guard() {
            Some(guard) => {
                let (lock, undelivered) = guard.shutdown();
                self.instance = InstanceRole::Closing(lock);
                undelivered
            }
            None => Vec::new(),
        };
        let lost: Vec<Uuid> = undelivered
            .iter()
            .map(|(id, _)| *id)
            .chain(self.pending_requests.drain(..).map(|(id, _)| id))
            .collect();
        if !lost.is_empty() {
            tracing::warn!(
                count = lost.len(),
                ids = ?lost,
                "Window closing with launch requests it never applied"
            );
            crate::problem_log::log_problem(&format!(
                "{} launch(es) handed to this window arrived as it closed and weren't opened.",
                lost.len()
            ));
        }
    }

    /// Takes the inbox reader out of an `Accepting` role, leaving
    /// `Standalone` in its place for the caller to replace. Any other role is
    /// left as it is.
    fn take_accepting_guard(&mut self) -> Option<InstanceGuard> {
        match std::mem::take(&mut self.instance) {
            InstanceRole::Accepting(guard) => Some(guard),
            role @ (InstanceRole::Standalone
            | InstanceRole::Wanting(_)
            | InstanceRole::Closing(_)) => {
                self.instance = role;
                None
            }
        }
    }

    /// Moves delivered requests to the pending queue and brings the window
    /// forward when any arrived.
    fn receive_requests(&mut self, ctx: &egui::Context) {
        let InstanceRole::Accepting(guard) = &self.instance else {
            return;
        };
        guard.set_repaint_context(ctx);
        let mut arrived = false;
        let mut stopped = false;
        loop {
            match guard.try_recv() {
                Ok(delivery) => {
                    self.pending_requests.push_back(delivery);
                    arrived = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stopped = true;
                    break;
                }
            }
        }
        if arrived {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
            if self.is_modal_dialog_open() {
                for (request_id, _) in &self.pending_requests {
                    tracing::debug!(request_id = %request_id, "Request waiting for the open dialog");
                }
            }
        }
        if stopped {
            self.reader_stopped();
        }
    }

    /// The inbox reader ended on its own: stop accepting launches and keep
    /// the requests it already delivered.
    fn reader_stopped(&mut self) {
        let Some(guard) = self.take_accepting_guard() else {
            return;
        };
        let (_lock, undelivered) = guard.shutdown();
        self.pending_requests.extend(undelivered);
        self.instance = InstanceRole::Wanting(WantingReason::ReaderStopped);
        crate::problem_log::warn_problem(
            "This window stopped opening files from new launches; new launches open their own \
             windows. Turn the setting off and on in Settings to try again.",
        );
    }

    /// Applies queued requests in order, unless a modal dialog is open.
    fn apply_pending_requests(&mut self) {
        if self.pending_requests.is_empty() || self.is_modal_dialog_open() {
            return;
        }
        while let Some((request_id, request)) = self.pending_requests.pop_front() {
            self.apply_request(request_id, request);
        }
    }

    /// Opens a request's files and adds its `--new-file` tab.
    fn apply_request(&mut self, request_id: Uuid, request: ForwardRequest) {
        for path in &request.files {
            self.open_file_path(path);
        }
        let new_file = request.new_file_text.is_some();
        if let Some(text) = request.new_file_text {
            self.new_tab();
            self.tabs.active_doc_mut().insert_text(&text);
        }
        tracing::info!(
            request_id = %request_id,
            files = request.files.len(),
            new_file,
            "Applied a request from another launch"
        );
    }
}

#[cfg(test)]
mod tests;
