//! Helpers shared by the crate's tests.

use std::path::Path;

use uuid::Uuid;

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
