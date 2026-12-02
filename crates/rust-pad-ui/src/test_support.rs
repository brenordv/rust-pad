//! Helpers shared by the crate's tests.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rust_pad_core::document::ExternalChange;
use uuid::Uuid;

use crate::app::App;
use crate::tabs::TabManager;

/// Writes "on disk" to `name` in `dir`, opens it in a new tab manager and
/// types "edited " at its start, so the tab is modified.
///
/// # Panics
///
/// Panics if the file can't be written or opened.
pub(crate) fn edited_file(dir: &Path, name: &str) -> (TabManager, PathBuf) {
    let path = dir.join(name);
    std::fs::write(&path, "on disk").unwrap();
    let mut tabs = TabManager::new();
    tabs.open_file(&path).unwrap();
    tabs.active_doc_mut().insert_text("edited ");
    (tabs, path)
}

/// Writes "on disk" to `name` in `dir`, opens it as a new active tab of `app`
/// and types "edited " at its start, then writes "changed on disk" to the
/// file and gives the tab a pending File Changed on Disk question. Returns the
/// tab's index, the file's path and the changed file's modification time.
///
/// # Panics
///
/// Panics if the file can't be written, opened or read.
pub(crate) fn changed_file_tab(
    app: &mut App,
    dir: &Path,
    name: &str,
) -> (usize, PathBuf, SystemTime) {
    let path = dir.join(name);
    std::fs::write(&path, "on disk").unwrap();
    app.tabs.open_file(&path).unwrap();
    app.tabs.active_doc_mut().insert_text("edited ");
    std::fs::write(&path, "changed on disk").unwrap();
    let on_disk = std::fs::metadata(&path).unwrap().modified().unwrap();
    app.tabs.active_doc_mut().external_change = Some(ExternalChange::Modified);
    (app.tabs.active, path, on_disk)
}

/// Publishes `body` into a launch-request `inbox` the way a launch does,
/// written to `<id>.tmp` and then renamed to `<id>.req`, so a running reader
/// never claims a half-written file.
///
/// # Panics
///
/// Panics if the file can't be written or renamed.
pub(crate) fn publish_request(inbox: &Path, id: Uuid, body: &[u8]) {
    let temp = inbox.join(format!("{id}.tmp"));
    std::fs::write(&temp, body).unwrap();
    std::fs::rename(&temp, inbox.join(format!("{id}.req"))).unwrap();
}

/// Counts the Help > Problems records added since `baseline` (a
/// [`crate::problem_log::snapshot_record_count`]) whose message contains
/// `needle`.
pub(crate) fn logged_count(baseline: usize, needle: &str) -> usize {
    crate::problem_log::records_since(baseline)
        .iter()
        .filter(|entry| entry.message.contains(needle))
        .count()
}

/// Maps the named UI weight families onto egui's default proportional list,
/// so chrome and tab painters lay out text in a bare test context.
pub(crate) fn register_ui_font_aliases(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let proportional = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for name in [
        crate::app::FONT_FAMILY_MEDIUM,
        crate::app::FONT_FAMILY_SEMIBOLD,
    ] {
        fonts
            .families
            .insert(egui::FontFamily::Name(name.into()), proportional.clone());
    }
    ctx.set_fonts(fonts);
}

/// Returns the platform's command modifier held alone: Ctrl on Windows and
/// Linux, Cmd on macOS, with `command` set as egui-winit sets it.
pub(crate) fn command_modifiers() -> egui::Modifiers {
    egui::Modifiers {
        ctrl: !cfg!(target_os = "macos"),
        mac_cmd: cfg!(target_os = "macos"),
        command: true,
        ..egui::Modifiers::NONE
    }
}

/// Returns a press of `key` with `modifiers` held; `repeat` marks it as a
/// key-repeat press.
pub(crate) fn key(key: egui::Key, modifiers: egui::Modifiers, repeat: bool) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat,
        modifiers,
    }
}

/// Returns one frame's input for an 800 by 600 screen carrying `events`.
pub(crate) fn raw_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(800.0, 600.0),
        )),
        events,
        ..Default::default()
    }
}

/// Returns a press of `key` with no modifiers.
pub(crate) fn key_press(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// Runs one headless egui pass and discards its output.
///
/// In debug builds egui asserts that a pass's texture uploads were applied
/// before its output is dropped. A headless test has no painter to apply
/// them, so they are dropped on purpose.
pub(crate) fn run_headless(
    ctx: &egui::Context,
    raw: egui::RawInput,
    run_ui: impl FnMut(&mut egui::Ui),
) {
    ctx.run_ui(raw, run_ui).drop_without_applying_deltas();
}

/// Runs one headless egui pass and returns its output with the texture
/// uploads dropped, so the output can be read (viewport commands, platform
/// output) and then dropped without a painter.
pub(crate) fn run_headless_output(
    ctx: &egui::Context,
    raw: egui::RawInput,
    run_ui: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(raw, run_ui);
    output.textures_delta.clear();
    output
}
