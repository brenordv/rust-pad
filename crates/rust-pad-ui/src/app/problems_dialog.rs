//! Problems dialog showing application error log entries.
//!
//! Entries are stored in a crash-safe redb database and survive unexpected
//! termination. Users can mark individual entries or all entries as read,
//! and clear the entire log.

use eframe::egui;
use rust_pad_config::problem_log::{ProblemEntry, ProblemStore};

use super::App;
use crate::app::chrome::{self, DialogOptions};
use crate::app::resolved_theme::ChromeTheme;

/// Notice shown above the entries once recording a new problem has failed.
const RECORDING_FAILED_NOTICE: &str =
    "A problem couldn't be saved to this log earlier in this session, so the list may be \
     missing entries.";

/// What a window whose problem log another rust-pad window holds says about
/// its own problems.
pub(crate) const PROBLEM_LOG_HELD_ELSEWHERE: &str =
    "Another rust-pad window is using this data folder's problem log; this window's problems \
     aren't recorded.";

impl App {
    /// Renders the Problems dialog window.
    pub(crate) fn show_problems_dialog(&mut self, ctx: &egui::Context) {
        if !self.problems_open {
            return;
        }

        let mut open = true;
        let mut action = ProblemAction::None;
        let chrome_theme = self.theme_ctrl.chrome.clone();
        let metrics = self.theme_ctrl.metrics.clone();

        chrome::show_dialog(
            ctx,
            "Problems",
            &mut open,
            &chrome_theme,
            &metrics,
            DialogOptions {
                resizable: true,
                default_width: 520.0,
                default_height: Some(400.0),
                center: true,
                ..Default::default()
            },
            |ui| {
                let view = ProblemsView::load(
                    crate::problem_log::store().map(|s| s.as_ref()),
                    crate::problem_log::held_elsewhere(),
                    crate::problem_log::recording_failed(),
                );
                action = show_problems_body(ui, &view, &chrome_theme);
            },
        );

        // Process actions after the UI pass to avoid borrow conflicts.
        match action {
            ProblemAction::None => {}
            ProblemAction::MarkRead(id) => {
                if let Some(store) = crate::problem_log::store() {
                    if let Err(e) = store.mark_as_read(id) {
                        tracing::warn!("Failed to mark problem as read: {e}");
                    }
                }
                self.refresh_problem_count();
            }
            ProblemAction::MarkAllRead => {
                if let Some(store) = crate::problem_log::store() {
                    if let Err(e) = store.mark_all_as_read() {
                        tracing::warn!("Failed to mark all problems as read: {e}");
                    }
                }
                self.refresh_problem_count();
            }
            ProblemAction::CopyText(text) => {
                if let Some(ref mut clipboard) = self.clipboard {
                    let _ = clipboard.set_text(text);
                }
            }
            ProblemAction::ClearAll => {
                if let Some(store) = crate::problem_log::store() {
                    if let Err(e) = store.clear_all() {
                        tracing::warn!("Failed to clear problem log: {e}");
                    }
                }
                self.refresh_problem_count();
            }
        }

        if !open {
            self.problems_open = false;
        }
    }
}

/// Returns the Help menu label for the Problems item: the unread count, and
/// "log unavailable" when the problem log is degraded.
pub(crate) fn problems_menu_label(unread: usize, degraded: bool) -> String {
    match (unread, degraded) {
        (0, false) => "Problems".to_string(),
        (n, false) => format!("Problems ({n})"),
        (0, true) => "Problems (log unavailable)".to_string(),
        (n, true) => format!("Problems ({n}, log unavailable)"),
    }
}

/// What the Problems dialog body shows.
enum ProblemsView {
    /// There is no problem store in this window. `held_elsewhere` is true
    /// when another rust-pad window holds it.
    Unavailable { held_elsewhere: bool },
    /// The store is open but its entries couldn't be read; holds the error
    /// chain.
    ReadFailed(String),
    /// The entries, newest first, and whether recording a new problem has
    /// failed this run.
    Entries {
        entries: Vec<ProblemEntry>,
        recording_failed: bool,
    },
}

impl ProblemsView {
    /// Builds the view from the store, or from why there is none.
    fn load(store: Option<&ProblemStore>, held_elsewhere: bool, recording_failed: bool) -> Self {
        match store {
            None => Self::Unavailable { held_elsewhere },
            Some(store) => Self::from_result(store.load_all(), recording_failed),
        }
    }

    /// Builds the view from the result of reading the entries.
    fn from_result(result: anyhow::Result<Vec<ProblemEntry>>, recording_failed: bool) -> Self {
        match result {
            Ok(entries) => Self::Entries {
                entries,
                recording_failed,
            },
            Err(e) => Self::ReadFailed(format!("{e:#}")),
        }
    }
}

/// Renders the dialog body for `view` and returns the action the user
/// picked this frame.
fn show_problems_body(
    ui: &mut egui::Ui,
    view: &ProblemsView,
    chrome_theme: &ChromeTheme,
) -> ProblemAction {
    match view {
        ProblemsView::Entries {
            entries,
            recording_failed,
        } => {
            if *recording_failed {
                ui.label(egui::RichText::new(RECORDING_FAILED_NOTICE).color(chrome_theme.warn));
            }
            show_entries(ui, entries, chrome_theme)
        }
        ProblemsView::ReadFailed(cause) => {
            show_centered_message(
                ui,
                &format!(
                    "Couldn't read the problem log. If this keeps happening, restart rust-pad \
                     to reopen it. Cause: {cause}"
                ),
            );
            ProblemAction::None
        }
        ProblemsView::Unavailable { held_elsewhere } => {
            let text = if *held_elsewhere {
                PROBLEM_LOG_HELD_ELSEWHERE
            } else {
                "The problem log isn't open in this window, so problems aren't recorded or \
                 listed here."
            };
            show_centered_message(ui, text);
            ProblemAction::None
        }
    }
}

/// Renders `text` as one wrapping line centered in the dialog body.
fn show_centered_message(ui: &mut egui::Ui, text: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(40.0);
        ui.add(egui::Label::new(text).wrap());
        ui.add_space(40.0);
    });
}

/// Renders the toolbar and the entry list, or "No problems recorded." for
/// an empty list, and returns the action the user picked this frame.
fn show_entries(
    ui: &mut egui::Ui,
    entries: &[ProblemEntry],
    chrome_theme: &ChromeTheme,
) -> ProblemAction {
    let mut action = ProblemAction::None;

    // Toolbar: totals on the left (unread count in accent),
    // bulk actions on the right.
    ui.horizontal(|ui| {
        let unread = entries.iter().filter(|e| !e.read).count();
        ui.label(format!("{} total,", entries.len()));
        let unread_color = if unread > 0 {
            chrome_theme.accent
        } else {
            chrome_theme.text_muted
        };
        ui.label(egui::RichText::new(format!("{unread} unread")).color(unread_color));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(!entries.is_empty(), egui::Button::new("Clear All"))
                .clicked()
            {
                action = ProblemAction::ClearAll;
            }
            if ui
                .add_enabled(unread > 0, egui::Button::new("Mark All Read"))
                .clicked()
            {
                action = ProblemAction::MarkAllRead;
            }
        });
    });

    ui.separator();

    if entries.is_empty() {
        show_centered_message(ui, "No problems recorded.");
    } else {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for entry in entries {
                    show_entry(ui, entry, chrome_theme, &mut action);
                    ui.add_space(2.0);
                }
            });
    }

    action
}

/// Renders one entry: its time, Mark Read and Copy buttons, and its message.
fn show_entry(
    ui: &mut egui::Ui,
    entry: &ProblemEntry,
    chrome_theme: &ChromeTheme,
    action: &mut ProblemAction,
) {
    let datetime = chrono::DateTime::from_timestamp(entry.timestamp, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| "Unknown time".to_string());

    let frame = egui::Frame::NONE
        .inner_margin(egui::Margin::same(6))
        .corner_radius(egui::CornerRadius::same(4))
        .fill(if entry.read {
            ui.visuals().faint_bg_color
        } else {
            ui.visuals().extreme_bg_color
        });

    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            if !entry.read {
                ui.colored_label(chrome_theme.accent, "\u{25CF}");
            }

            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&datetime).small().weak());

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !entry.read && ui.small_button("Mark Read").clicked() {
                            *action = ProblemAction::MarkRead(entry.id);
                        }
                        if ui.small_button("Copy").clicked() {
                            *action = ProblemAction::CopyText(entry.message.clone());
                        }
                    });
                });

                ui.label(&entry.message);
            });
        });
    });
}

/// Deferred action from the problems dialog UI.
enum ProblemAction {
    None,
    MarkRead(u64),
    CopyText(String),
    MarkAllRead,
    ClearAll,
}

#[cfg(test)]
mod tests {
    use super::*;

    use egui_kittest::kittest::{NodeT, Queryable};

    fn render_body(view: ProblemsView) -> egui_kittest::Harness<'static> {
        let chrome_theme = ChromeTheme::default();
        let mut harness = egui_kittest::Harness::new_ui(move |ui| {
            let _ = show_problems_body(ui, &view, &chrome_theme);
        });
        harness.run();
        harness
    }

    fn entry(message: &str) -> ProblemEntry {
        ProblemEntry {
            id: 1,
            timestamp: chrono::Utc::now().timestamp(),
            message: message.to_string(),
            read: false,
        }
    }

    #[test]
    fn from_result_keeps_the_read_error_and_its_cause() {
        let result = Err(anyhow::anyhow!("disk full").context("Failed to open table"));

        let view = ProblemsView::from_result(result, false);

        let ProblemsView::ReadFailed(text) = view else {
            panic!("expected ReadFailed");
        };
        assert!(text.contains("Failed to open table") && text.contains("disk full"));
    }

    #[test]
    fn from_result_keeps_the_entries_and_the_recording_flag() {
        let view = ProblemsView::from_result(Ok(vec![entry("Failed to open 'a.txt'")]), true);

        let ProblemsView::Entries {
            entries,
            recording_failed,
        } = view
        else {
            panic!("expected Entries");
        };
        assert_eq!(entries.len(), 1);
        assert!(recording_failed);
    }

    #[test]
    fn load_without_a_store_is_unavailable() {
        let view = ProblemsView::load(None, true, false);

        assert!(matches!(
            view,
            ProblemsView::Unavailable {
                held_elsewhere: true
            }
        ));
    }

    #[test]
    fn read_failure_shows_the_cause_and_no_empty_claim() {
        let harness = render_body(ProblemsView::ReadFailed("disk full".to_string()));

        let text = harness
            .query_by_label_contains("Couldn't read the problem log")
            .and_then(|node| node.accesskit_node().value());
        assert!(text.is_some_and(|t| t.contains("disk full") && t.contains("restart rust-pad")));
        assert!(harness.query_by_label("No problems recorded.").is_none());
        assert!(harness.query_by_label("Clear All").is_none());
        assert!(harness.query_by_label("Mark All Read").is_none());
    }

    #[test]
    fn missing_store_text_names_the_cause() {
        let held = render_body(ProblemsView::Unavailable {
            held_elsewhere: true,
        });
        let not_open = render_body(ProblemsView::Unavailable {
            held_elsewhere: false,
        });

        assert!(held
            .query_by_label_contains("Another rust-pad window")
            .is_some());
        assert!(not_open
            .query_by_label_contains("isn't open in this window")
            .is_some());
        assert!(held.query_by_label("No problems recorded.").is_none());
        assert!(not_open.query_by_label("No problems recorded.").is_none());
    }

    #[test]
    fn empty_log_still_says_no_problems_recorded() {
        let harness = render_body(ProblemsView::Entries {
            entries: Vec::new(),
            recording_failed: false,
        });

        assert!(harness.query_by_label("No problems recorded.").is_some());
        assert!(harness.query_by_label_contains("0 total,").is_some());
        assert!(harness.query_by_label(RECORDING_FAILED_NOTICE).is_none());
    }

    #[test]
    fn recording_failure_adds_a_notice_above_the_list() {
        let harness = render_body(ProblemsView::Entries {
            entries: vec![entry("Failed to open 'notes.txt'")],
            recording_failed: true,
        });

        let notice = harness.get_by_label_contains("couldn't be saved to this log earlier");
        let message = harness.get_by_label("Failed to open 'notes.txt'");
        assert!(notice.rect().max.y <= message.rect().min.y);
    }

    #[test]
    fn problems_menu_label_covers_count_and_degraded() {
        let labels = [
            problems_menu_label(0, false),
            problems_menu_label(2, false),
            problems_menu_label(0, true),
            problems_menu_label(2, true),
        ];

        assert_eq!(
            labels,
            [
                "Problems",
                "Problems (2)",
                "Problems (log unavailable)",
                "Problems (2, log unavailable)",
            ]
        );
    }
}
