//! Helpers shared by the crate's headless egui tests.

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
