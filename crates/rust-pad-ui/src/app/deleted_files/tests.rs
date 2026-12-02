//! Tests for the deleted-file prompt, its input filter and the sidebar Delete.

use std::time::{Duration, SystemTime};

use egui_kittest::kittest::Queryable;
use rust_pad_core::encoding::TextEncoding;

use super::*;
use crate::app::file_ops::CloseScope;
use crate::app::tests::test_app;
use crate::io_worker::{IoResponse, PendingSave, SaveAsContext};
use crate::test_support::{
    changed_file_tab, command_modifiers, key, logged_count, raw_input, run_headless,
};

/// Opens a file named `name` in `dir` as a new active tab of `app`, types
/// into it when `edited`, deletes the file, and flags the tab Deleted.
/// Returns the tab's index and the file's path.
fn flagged_tab(app: &mut App, dir: &Path, name: &str, edited: bool) -> (usize, PathBuf) {
    let path = dir.join(name);
    std::fs::write(&path, "on disk").unwrap();
    app.tabs.open_file(&path).unwrap();
    if edited {
        app.tabs.active_doc_mut().insert_text("edited ");
    }
    std::fs::remove_file(&path).unwrap();
    app.tabs.active_doc_mut().external_change = Some(ExternalChange::Deleted);
    (app.tabs.active, path)
}

fn press(k: egui::Key) -> egui::Event {
    key(k, egui::Modifiers::NONE, false)
}

/// One frame of `app`'s deleted-file prompt, with `events` passed through
/// the app's input filter first, as eframe's input hook does.
fn prompt_frame(app: &mut App, ctx: &egui::Context, events: Vec<egui::Event>) {
    let mut raw = raw_input(events);
    app.filter_input_for_file_prompts(&mut raw);
    run_headless(ctx, raw, |ui| app.show_deleted_file_prompt(ui.ctx()));
}

/// An egui_kittest harness rendering `app`'s deleted-file prompt, run until
/// it settles.
fn prompt_harness(app: App) -> egui_kittest::Harness<'static, App> {
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(800.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| app.show_deleted_file_prompt(ui.ctx()),
            app,
        );
    harness.run();
    harness
}

/// An egui_kittest harness running the whole of `app`, one frame stepped.
fn full_app_harness(app: App) -> egui_kittest::Harness<'static, App> {
    let mut harness = egui_kittest::Harness::builder()
        .with_size(egui::vec2(1000.0, 700.0))
        .build_eframe(move |cc| {
            App::install_fonts(&cc.egui_ctx);
            app
        });
    harness.step();
    harness
}

fn click(harness: &mut egui_kittest::Harness<'static, App>, label: &str) {
    harness.get_by_label(label).click();
    harness.run();
}

fn file_time(path: &Path) -> SystemTime {
    std::fs::metadata(path).unwrap().modified().unwrap()
}

// ── the input filter ───────────────────────────────────────────

#[test]
fn the_key_filter_drops_navigation_presses_and_keeps_releases_shortcuts_and_text() {
    let shift = egui::Modifiers::SHIFT;
    let alt = egui::Modifiers::ALT;
    let release = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    let kept = vec![
        release.clone(),
        key(egui::Key::S, command_modifiers(), false),
        key(egui::Key::W, command_modifiers(), false),
        key(egui::Key::Tab, command_modifiers(), false),
        key(egui::Key::ArrowLeft, alt, false),
        egui::Event::Text("a".to_string()),
        egui::Event::PointerMoved(egui::pos2(1.0, 2.0)),
    ];
    let mut events = vec![
        press(egui::Key::Tab),
        key(egui::Key::Tab, shift, false),
        press(egui::Key::ArrowUp),
        press(egui::Key::ArrowDown),
        key(egui::Key::ArrowLeft, shift, false),
        press(egui::Key::ArrowRight),
        press(egui::Key::Home),
        press(egui::Key::End),
        press(egui::Key::Enter),
        key(egui::Key::Enter, alt, false),
        key(egui::Key::Enter, command_modifiers(), false),
        key(egui::Key::Space, alt, false),
        key(egui::Key::Space, egui::Modifiers::NONE, true),
    ];
    events.extend(kept.clone());

    drop_navigation_presses(&mut events);

    assert_eq!(events, kept);
}

#[test]
fn the_input_filter_works_only_while_the_prompt_would_show() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let mut idle = raw_input(vec![press(egui::Key::Enter)]);
    app.filter_input_for_file_prompts(&mut idle);
    flagged_tab(&mut app, dir.path(), "filter-gate.txt", false);
    let mut child = raw_input(vec![press(egui::Key::Enter)]);
    child.viewport_id = egui::ViewportId::from_hash_of("child");
    app.filter_input_for_file_prompts(&mut child);
    app.settings_open = true;
    let mut gated = raw_input(vec![press(egui::Key::Enter)]);
    app.filter_input_for_file_prompts(&mut gated);
    app.settings_open = false;
    let mut shown = raw_input(vec![press(egui::Key::Enter)]);

    app.filter_input_for_file_prompts(&mut shown);

    assert_eq!(idle.events.len(), 1);
    assert_eq!(child.events.len(), 1);
    assert_eq!(gated.events.len(), 1);
    assert!(shown.events.is_empty());
}

// ── the input filter under File Changed on Disk ───────────────

#[test]
fn the_input_filter_takes_keys_for_file_changed_only_while_nothing_else_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let mut no_question = raw_input(vec![press(egui::Key::Enter)]);
    app.filter_input_for_file_prompts(&mut no_question);
    let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "filter-file-changed.txt");
    app.dialog_state = DialogState::ConfirmClose {
        idx,
        scope: CloseScope::Tab,
    };
    let mut under_unsaved_changes = raw_input(vec![press(egui::Key::Enter)]);
    app.filter_input_for_file_prompts(&mut under_unsaved_changes);
    app.dialog_state = DialogState::None;
    let mut alone = raw_input(vec![press(egui::Key::Enter)]);

    app.filter_input_for_file_prompts(&mut alone);

    assert_eq!(no_question.events.len(), 1);
    assert_eq!(under_unsaved_changes.events.len(), 1);
    assert!(alone.events.is_empty());
}

#[test]
fn typed_keys_reach_nothing_while_file_changed_shows() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "typed-file-changed.txt");
    let mut harness = full_app_harness(app);
    let focused_before = harness.ctx.memory(|m| m.focused());
    let shift_tab = key(egui::Key::Tab, egui::Modifiers::SHIFT, false);
    let typed = [
        shift_tab.clone(),
        shift_tab,
        press(egui::Key::Enter),
        press(egui::Key::Tab),
        press(egui::Key::Space),
        press(egui::Key::ArrowUp),
        press(egui::Key::ArrowLeft),
        press(egui::Key::Home),
        press(egui::Key::End),
        key(egui::Key::Enter, egui::Modifiers::ALT, false),
    ];

    type_one_per_frame(&mut harness, typed);

    let doc = &harness.state().tabs.documents[idx];
    assert_eq!(doc.buffer.to_string(), "edited on disk");
    assert!(doc.modified);
    assert_eq!(doc.external_change, Some(ExternalChange::Modified));
    assert_eq!(harness.ctx.memory(|m| m.focused()), focused_before);
}

#[test]
fn enter_that_confirms_a_sidebar_name_field_answers_no_file_changed_question() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "sidebar-enter-changed.txt");
    app.workspace_sidebar.visible = true;
    app.workspace_sidebar.workspace_name = "Work".to_string();
    app.workspace_sidebar.rename_buffer = Some("Work".to_string());
    let mut harness = full_app_harness(app);
    harness.step();

    type_one_per_frame(&mut harness, [press(egui::Key::Enter)]);

    let app = harness.state();
    let doc = &app.tabs.documents[idx];
    assert_eq!(app.workspace_sidebar.rename_buffer, None);
    assert_eq!(doc.buffer.to_string(), "edited on disk");
    assert!(doc.modified);
    assert_eq!(doc.external_change, Some(ExternalChange::Modified));
}

#[test]
fn a_click_on_reload_answers_file_changed_with_the_file_on_disk() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "click-reload.txt");
    let mut harness = full_app_harness(app);
    let baseline = crate::problem_log::snapshot_record_count();

    harness.get_by_label("Reload").click();
    harness.step();

    let doc = &harness.state().tabs.documents[idx];
    assert_eq!(doc.buffer.to_string(), "changed on disk");
    assert!(!doc.modified);
    assert_eq!(doc.external_change, None);
    assert_eq!(
        logged_count(baseline, "Saving 'click-reload.txt' kept your version"),
        0
    );
}

#[test]
fn a_click_on_keep_my_version_answers_file_changed_with_the_tab_text() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, _path, _) = changed_file_tab(&mut app, dir.path(), "click-keep-mine.txt");
    let mut harness = full_app_harness(app);
    let baseline = crate::problem_log::snapshot_record_count();

    harness.get_by_label("Keep My Version").click();
    harness.step();

    let doc = &harness.state().tabs.documents[idx];
    assert_eq!(doc.buffer.to_string(), "edited on disk");
    assert!(doc.modified);
    assert_eq!(doc.external_change, None);
    assert_eq!(
        logged_count(baseline, "Saving 'click-keep-mine.txt' kept your version"),
        0
    );
}

// ── Keep ───────────────────────────────────────────────────────

#[test]
fn a_click_on_keep_writes_the_file_and_answers_the_question() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "click-keep.txt", true);
    let mut harness = prompt_harness(app);

    click(&mut harness, "Keep");

    let doc = &harness.state().tabs.documents[idx];
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited on disk");
    assert_eq!(doc.external_change, None);
    assert!(!doc.modified);
}

/// Steps `harness` once per event in `events`, each passed through the app's
/// input filter first, as eframe's input hook does.
fn type_one_per_frame<const N: usize>(
    harness: &mut egui_kittest::Harness<'_, App>,
    events: [egui::Event; N],
) {
    for event in events {
        let mut raw = harness.input().clone();
        raw.events.push(event);
        harness.state().filter_input_for_file_prompts(&mut raw);
        *harness.input_mut() = raw;
        harness.step();
    }
}

/// Steps `harness` `times` times, each frame carrying a primary click at
/// `pos` whose move, press and release all arrive in that frame.
fn click_in_one_frame_each(
    harness: &mut egui_kittest::Harness<'_, App>,
    pos: egui::Pos2,
    times: usize,
) {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    for _ in 0..times {
        harness.input_mut().events.extend([
            egui::Event::PointerMoved(pos),
            button(true),
            button(false),
        ]);
        harness.step();
    }
}

#[test]
fn typed_keys_reach_nothing_while_the_prompt_shows() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "typed-keys.txt", true);
    let mut harness = full_app_harness(app);
    let focused_before = harness.ctx.memory(|m| m.focused());
    let typed = [
        press(egui::Key::Tab),
        press(egui::Key::Home),
        press(egui::Key::Enter),
        key(egui::Key::Tab, egui::Modifiers::SHIFT, false),
        press(egui::Key::ArrowUp),
        press(egui::Key::Space),
        press(egui::Key::ArrowLeft),
        press(egui::Key::End),
        press(egui::Key::Enter),
        key(egui::Key::Home, egui::Modifiers::ALT, false),
        key(egui::Key::Enter, egui::Modifiers::ALT, false),
    ];

    type_one_per_frame(&mut harness, typed);

    let app = harness.state();
    assert_eq!(app.tabs.tab_count(), 2);
    assert_eq!(app.tabs.active, idx);
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert!(!path.exists());
    assert_eq!(harness.ctx.memory(|m| m.focused()), focused_before);
}

#[test]
fn enter_that_confirms_a_sidebar_name_field_answers_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "sidebar-enter.txt", true);
    app.workspace_sidebar.visible = true;
    app.workspace_sidebar.workspace_name = "Work".to_string();
    app.workspace_sidebar.rename_buffer = Some("Work".to_string());
    let mut harness = full_app_harness(app);
    harness.step();

    type_one_per_frame(&mut harness, [press(egui::Key::Enter)]);

    let app = harness.state();
    assert_eq!(app.workspace_sidebar.rename_buffer, None);
    assert_eq!(app.tabs.tab_count(), 2);
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert!(!path.exists());
}

#[test]
fn keys_that_reach_the_prompt_unfiltered_answer_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "unfiltered-keys.txt", true);
    let ctx = egui::Context::default();
    let typed = vec![
        press(egui::Key::Home),
        press(egui::Key::ArrowLeft),
        press(egui::Key::Enter),
        press(egui::Key::Space),
        key(egui::Key::Enter, egui::Modifiers::ALT, false),
    ];
    run_headless(&ctx, raw_input(Vec::new()), |ui| {
        app.show_deleted_file_prompt(ui.ctx())
    });

    run_headless(&ctx, raw_input(typed), |ui| {
        app.show_deleted_file_prompt(ui.ctx())
    });

    assert!(matches!(app.dialog_state, DialogState::None));
    assert_eq!(app.tabs.tab_count(), 2);
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert!(!path.exists());
}

#[test]
fn ctrl_w_on_a_dirty_flagged_tab_asks_unsaved_changes_with_cancel_highlighted() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, _path) = flagged_tab(&mut app, dir.path(), "ctrl-w-dirty.txt", true);
    let ctx = egui::Context::default();
    let raw = raw_input(vec![
        egui::Event::ModifiersChanged(command_modifiers()),
        key(egui::Key::W, command_modifiers(), false),
    ]);

    run_headless(&ctx, raw, |ui| app.handle_global_shortcuts(ui.ctx()));

    assert!(matches!(
        app.dialog_state,
        DialogState::ConfirmClose { idx: asked, scope: CloseScope::Tab } if asked == idx
    ));
    assert_eq!(
        app.confirm_focus,
        crate::app::CONFIRM_CLOSE_CHOICES.len() - 1
    );
    assert_eq!(app.tabs.tab_count(), 2);
}

#[test]
fn ctrl_s_on_a_flagged_tab_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "ctrl-s-keep.txt", true);

    app.save_active();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited on disk");
    assert_eq!(app.tabs.documents[idx].external_change, None);
    assert!(app.io_activity.pending_saves.is_empty());
}

#[test]
fn ctrl_s_on_a_flagged_tab_leaves_a_file_that_came_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "ctrl-s-back.txt", true);
    std::fs::write(&path, "another program").unwrap();
    app.tabs.documents[idx].last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));

    app.save_active();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "another program");
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Modified)
    );
}

#[test]
fn a_held_ctrl_s_acts_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "held-ctrl-s.txt", true);
    std::fs::write(&path, "another program").unwrap();
    app.tabs.documents[idx].last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));
    let ctx = egui::Context::default();
    let raw = raw_input(vec![
        egui::Event::ModifiersChanged(command_modifiers()),
        key(egui::Key::S, command_modifiers(), false),
        key(egui::Key::S, command_modifiers(), true),
    ]);

    run_headless(&ctx, raw, |ui| app.handle_global_shortcuts(ui.ctx()));

    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Modified)
    );
    assert!(app.io_activity.pending_saves.is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "another program");
}

#[test]
fn keep_with_the_folder_gone_keeps_the_question_and_points_to_save_as() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    let (idx, _path) = flagged_tab(&mut app, &folder, "keep-folder-gone.txt", true);
    std::fs::remove_dir_all(&folder).unwrap();
    let baseline = crate::problem_log::snapshot_record_count();

    app.keep_deleted_file(idx, "keep");
    app.keep_deleted_file(idx, "keep");

    assert!(!folder.exists());
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert_eq!(
        logged_count(
            baseline,
            "Keep couldn't write 'keep-folder-gone.txt' back: its folder can't be found either"
        ),
        1
    );
    let line = keep_failure_text(&KeepFailure::FolderMissing);
    assert!(line.contains("Save As (Ctrl+Shift+S)"));
}

#[test]
fn a_failing_ctrl_s_keep_under_settings_records_once() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    flagged_tab(&mut app, &folder, "ctrl-s-under-settings.txt", true);
    std::fs::remove_dir_all(&folder).unwrap();
    app.settings_open = true;
    let baseline = crate::problem_log::snapshot_record_count();

    app.save_active();
    app.save_active();

    assert_eq!(
        logged_count(baseline, "'ctrl-s-under-settings.txt' back"),
        1
    );
}

#[cfg(unix)]
#[test]
fn keep_on_a_dangling_link_keeps_the_question() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "keep-dangling.txt", true);
    let target = dir.path().join("target.txt");
    std::os::unix::fs::symlink(&target, &path).unwrap();

    app.keep_deleted_file(idx, "keep");

    assert!(!target.exists());
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert_eq!(
        app.deleted_prompt.as_ref().unwrap().keep_failure,
        Some(KeepFailure::DanglingLink)
    );
}

#[cfg(unix)]
#[test]
fn keep_on_a_link_loop_keeps_the_question_with_the_check_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "keep-loop.txt", true);
    std::os::unix::fs::symlink(&path, &path).unwrap();

    app.keep_deleted_file(idx, "keep");

    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    let failure = app.deleted_prompt.as_ref().unwrap().keep_failure.clone();
    assert!(
        matches!(failure, Some(KeepFailure::Write(chain)) if chain.contains("couldn't check what is at"))
    );
}

#[test]
fn keep_with_text_the_encoding_cannot_hold_points_to_the_encoding_menu() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "keep-encoding.txt", true);
    let doc = &mut app.tabs.documents[idx];
    doc.encoding = TextEncoding::Legacy("windows-1252");
    doc.insert_text("\u{1F600}");
    let baseline = crate::problem_log::snapshot_record_count();

    app.keep_deleted_file(idx, "keep");

    assert!(!path.exists());
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Deleted)
    );
    assert_eq!(
        logged_count(baseline, "'keep-encoding.txt' back: failed to encode"),
        1
    );
    assert_eq!(logged_count(baseline, "in the Encoding menu"), 1);
}

#[cfg(unix)]
#[test]
fn keep_in_a_read_only_folder_reports_the_write_error() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("locked");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, &folder, "keep-read-only.txt", true);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap();

    app.keep_deleted_file(idx, "keep");

    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!path.exists());
    let failure = app.deleted_prompt.as_ref().unwrap().keep_failure.clone();
    assert!(
        matches!(failure, Some(KeepFailure::Write(chain)) if chain.contains("failed to create file"))
    );
}

#[test]
fn keep_on_a_file_that_came_back_writes_nothing_and_applies_the_file_back_rule() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "keep-came-back.txt", true);
    std::fs::write(&path, "another program").unwrap();
    app.tabs.documents[idx].last_known_mtime = Some(file_time(&path) - Duration::from_secs(10));
    let baseline = crate::problem_log::snapshot_record_count();

    app.keep_deleted_file(idx, "keep");

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "another program");
    assert_eq!(
        app.tabs.documents[idx].external_change,
        Some(ExternalChange::Modified)
    );
    assert_eq!(
        logged_count(baseline, "'keep-came-back.txt' is back on disk"),
        1
    );
}

// ── Discard ────────────────────────────────────────────────────

#[test]
fn a_click_on_discard_closes_a_clean_tab_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (_idx, path) = flagged_tab(&mut app, dir.path(), "discard-clean.txt", false);
    let mut harness = prompt_harness(app);

    click(&mut harness, "Discard");

    let app = harness.state();
    assert!(!path.exists());
    assert!(app
        .tabs
        .documents
        .iter()
        .all(|doc| doc.file_path.as_deref() != Some(path.as_path())));
}

#[test]
fn discard_on_a_dirty_tab_asks_unsaved_changes_with_cancel_highlighted() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "discard-dirty.txt", true);
    let mut harness = prompt_harness(app);

    click(&mut harness, "Discard");

    let app = harness.state();
    assert!(matches!(
        app.dialog_state,
        DialogState::ConfirmClose { idx: asked, scope: CloseScope::Tab } if asked == idx
    ));
    assert_eq!(
        app.confirm_focus,
        crate::app::CONFIRM_CLOSE_CHOICES.len() - 1
    );
    assert_eq!(
        app.tabs.documents[idx].file_path.as_deref(),
        Some(path.as_path())
    );
    assert_eq!(app.pending_deleted_prompt_idx(), None);
}

#[test]
fn a_click_carried_into_the_next_tabs_prompt_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    flagged_tab(&mut app, dir.path(), "carried-first.txt", false);
    let (_second, second_path) = flagged_tab(&mut app, dir.path(), "carried-second.txt", false);
    app.tabs.switch_to(1);
    let mut harness = prompt_harness(app);
    let discard = harness.get_by_label("Discard").rect().center();

    click_in_one_frame_each(&mut harness, discard, 2);

    let app = harness.state();
    assert!(app
        .tabs
        .documents
        .iter()
        .any(|doc| doc.file_path.as_deref() == Some(second_path.as_path())));
}

#[test]
fn discard_in_split_view_closes_the_tab_in_its_pane() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (_idx, path) = flagged_tab(&mut app, dir.path(), "split-discard.txt", false);
    app.tabs.enable_split();
    let idx = app
        .tabs
        .documents
        .iter()
        .position(|doc| doc.file_path.as_deref() == Some(path.as_path()))
        .unwrap();
    app.tabs.switch_to(idx);
    let mut harness = prompt_harness(app);

    click(&mut harness, "Discard");

    let app = harness.state();
    assert!(app
        .tabs
        .documents
        .iter()
        .all(|doc| doc.file_path.as_deref() != Some(path.as_path())));
    assert!(!app.tabs.is_split());
}

// ── when the prompt shows ──────────────────────────────────────

#[test]
fn the_prompt_waits_for_other_dialogs_and_a_save_in_flight() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "waits.txt", false);
    let shown = app.pending_deleted_prompt_idx();
    app.dialog_state = DialogState::ConfirmReload;
    let under_confirm = app.pending_deleted_prompt_idx();
    app.dialog_state = DialogState::None;
    app.io_activity.dialog_open = true;
    let under_file_dialog = app.pending_deleted_prompt_idx();
    app.io_activity.dialog_open = false;
    app.go_to_line.visible = true;
    let under_go_to_line = app.pending_deleted_prompt_idx();
    app.go_to_line.visible = false;
    app.pending_copy_contents = Some((path.clone(), 1));
    let under_copy_contents = app.pending_deleted_prompt_idx();
    app.pending_copy_contents = None;
    app.about_open = true;
    let under_about = app.pending_deleted_prompt_idx();
    app.about_open = false;
    app.problems_open = true;
    let under_problems = app.pending_deleted_prompt_idx();
    app.problems_open = false;
    let under_sidebar_fields = sidebar_name_fields_gate(&mut app, dir.path());
    app.io_activity.pending_saves.push(PendingSave {
        path,
        content_version: 0,
    });
    let during_save = app.pending_deleted_prompt_idx();

    assert_eq!(shown, Some(idx));
    assert_eq!(under_confirm, None);
    assert_eq!(under_file_dialog, None);
    assert_eq!(under_go_to_line, None);
    assert_eq!(under_copy_contents, None);
    assert_eq!(under_about, None);
    assert_eq!(under_problems, None);
    assert_eq!(under_sidebar_fields, [None, None, None]);
    assert_eq!(during_save, None);
}

/// What [`App::pending_deleted_prompt_idx`] gives while each sidebar name
/// field is open in turn (workspace rename, new entry in `dir`, entry
/// rename), each closed again afterwards.
fn sidebar_name_fields_gate(app: &mut App, dir: &Path) -> [Option<usize>; 3] {
    use crate::workspace::sidebar::{NewEntryState, RenameEntryState};
    app.workspace_sidebar.rename_buffer = Some("Workspace".to_string());
    let workspace_rename = app.pending_deleted_prompt_idx();
    app.workspace_sidebar.rename_buffer = None;
    app.workspace_sidebar.new_entry = Some(NewEntryState {
        parent: dir.to_path_buf(),
        name: "new.txt".to_string(),
        is_dir: false,
        select_on_focus: false,
    });
    let new_entry = app.pending_deleted_prompt_idx();
    app.workspace_sidebar.new_entry = None;
    app.workspace_sidebar.rename_entry = Some(RenameEntryState {
        original_path: dir.join("old.txt"),
        root_index: 0,
        name: "old.txt".to_string(),
        is_dir: false,
        select_on_focus: false,
    });
    let entry_rename = app.pending_deleted_prompt_idx();
    app.workspace_sidebar.rename_entry = None;
    [workspace_rename, new_entry, entry_rename]
}

#[test]
fn a_failure_reason_survives_a_cancelled_save_as_and_a_tab_switch() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    let (idx, _path) = flagged_tab(&mut app, &folder, "reason-kept.txt", true);
    std::fs::remove_dir_all(&folder).unwrap();
    let ctx = egui::Context::default();
    prompt_frame(&mut app, &ctx, Vec::new());
    app.keep_deleted_file(idx, "keep");
    app.io_activity.dialog_open = true;
    prompt_frame(&mut app, &ctx, Vec::new());
    app.io_activity.dialog_open = false;
    app.tabs.switch_to(0);
    prompt_frame(&mut app, &ctx, Vec::new());
    app.tabs.switch_to(idx);

    prompt_frame(&mut app, &ctx, Vec::new());

    assert_eq!(
        app.deleted_prompt.as_ref().unwrap().keep_failure,
        Some(KeepFailure::FolderMissing)
    );
}

#[test]
fn the_prompts_memory_goes_once_the_question_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("gone");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    let (idx, _path) = flagged_tab(&mut app, &folder, "memory-goes.txt", true);
    std::fs::remove_dir_all(&folder).unwrap();
    let ctx = egui::Context::default();
    app.keep_deleted_file(idx, "keep");
    app.tabs.documents[idx].external_change = None;

    prompt_frame(&mut app, &ctx, Vec::new());

    assert!(app.deleted_prompt.is_none());
}

#[test]
fn save_as_answers_the_deleted_question() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let (idx, path) = flagged_tab(&mut app, dir.path(), "save-as-answers.txt", true);
    let new_path = dir.path().join("saved-elsewhere.txt");
    std::fs::write(&new_path, "edited on disk").unwrap();
    app.io_activity.dialog_open = true;
    app.io_activity.save_as_context = Some(SaveAsContext {
        content_version: app.tabs.documents[idx].content_version,
        session_id: None,
        original_path: Some(path),
        is_copy: false,
    });
    app.io_worker
        .inject_response(IoResponse::DialogFileSavedAs {
            path: new_path.clone(),
        });

    app.handle_io_responses();

    let doc = &app.tabs.documents[idx];
    assert_eq!(doc.file_path.as_deref(), Some(new_path.as_path()));
    assert_eq!(doc.external_change, None);
}

// ── the text ───────────────────────────────────────────────────

#[test]
fn the_prompt_names_unsaved_changes_only_for_a_modified_tab() {
    let clean = deleted_prompt_text("clean.txt", false);
    let dirty = deleted_prompt_text("dirty.txt", true);

    assert!(clean.contains("rust-pad can't find 'clean.txt' on disk."));
    assert!(!clean.contains("unsaved changes"));
    assert!(dirty.contains("with your unsaved changes, back to it"));
    assert!(dirty.contains("loses your unsaved changes, after asking you to confirm"));
    assert!(clean.contains("Ctrl+S keeps it and Ctrl+W discards it."));
    assert!(dirty.contains("Ctrl+S keeps it and Ctrl+W discards it."));
}

#[test]
fn the_failure_record_is_the_prompt_line_naming_the_file() {
    let failures = [
        KeepFailure::FolderMissing,
        KeepFailure::DanglingLink,
        KeepFailure::Encoding("bad char".to_string()),
        KeepFailure::Write("disk full".to_string()),
    ];

    let texts = failures.clone().map(|failure| keep_failure_text(&failure));
    let records = failures.map(|failure| keep_failure_record("named.txt", &failure));

    let expected = texts
        .clone()
        .map(|text| text.replacen("write it back", "write 'named.txt' back", 1));
    assert!(texts
        .iter()
        .all(|text| text.starts_with("Keep couldn't write it back: ")));
    assert_eq!(records, expected);
}

// ── the sidebar Delete ─────────────────────────────────────────

/// Writes "on disk" to `name` in `dir`, opens it in `app` and returns its
/// path.
fn open_file(app: &mut App, dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, "on disk").unwrap();
    app.tabs.open_file(&path).unwrap();
    path
}

fn open_paths(app: &App) -> Vec<PathBuf> {
    app.tabs
        .documents
        .iter()
        .filter_map(|doc| doc.file_path.clone())
        .collect()
}

fn remove(path: &Path) -> anyhow::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[test]
fn deleting_an_open_clean_file_closes_its_tab_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let path = open_file(&mut app, dir.path(), "sidebar-clean.txt");

    app.delete_workspace_entry_with(&path, remove);

    assert!(!path.exists());
    assert!(open_paths(&app).is_empty());
}

#[test]
fn deleting_a_folder_closes_the_tabs_under_it_pinned_ones_too() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("docs");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    let outside = open_file(&mut app, dir.path(), "outside.txt");
    open_file(&mut app, &folder, "a.txt");
    app.tabs.active_doc_mut().pinned = true;
    open_file(&mut app, &folder, "b.txt");

    app.delete_workspace_entry_with(&folder, remove);

    assert_eq!(open_paths(&app), vec![outside]);
}

#[test]
fn a_delete_with_unsaved_changes_open_is_refused_and_moves_nothing() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("refused-folder");
    std::fs::create_dir(&folder).unwrap();
    let mut app = test_app();
    open_file(&mut app, &folder, "dirty-one.txt");
    app.tabs.active_doc_mut().insert_text("edit");
    open_file(&mut app, &folder, "dirty-two.txt");
    app.tabs.active_doc_mut().insert_text("edit");
    let baseline = crate::problem_log::snapshot_record_count();

    app.delete_workspace_entry_with(&folder, remove);

    assert!(folder.exists());
    assert_eq!(open_paths(&app).len(), 2);
    assert_eq!(
        logged_count(
            baseline,
            "2 open tabs under it have unsaved changes, 'dirty-one.txt' among them"
        ),
        1
    );
}

#[test]
fn the_refusal_for_one_unsaved_tab_names_it_alone() {
    let text = dirty_refusal_text(Path::new("notes.txt"), "notes.txt", 1);

    assert_eq!(
        text,
        "Didn't delete 'notes.txt': 'notes.txt' is open with unsaved changes. Save or close it \
         first."
    );
}

#[test]
fn a_delete_while_a_prompt_or_file_dialog_is_open_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let path = open_file(&mut app, dir.path(), "sidebar-under-prompt.txt");
    app.dialog_state = DialogState::ConfirmReload;
    app.delete_workspace_entry_with(&path, remove);
    app.dialog_state = DialogState::None;
    app.io_activity.dialog_open = true;

    app.delete_workspace_entry_with(&path, remove);

    assert!(path.exists());
    assert_eq!(open_paths(&app), vec![path]);
}

#[test]
fn a_failed_delete_keeps_the_tabs() {
    crate::problem_log::init_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let path = open_file(&mut app, dir.path(), "sidebar-fails.txt");
    let baseline = crate::problem_log::snapshot_record_count();

    app.delete_workspace_entry_with(&path, |_| Err(anyhow::anyhow!("no trash here")));

    assert_eq!(open_paths(&app), vec![path]);
    assert_eq!(logged_count(baseline, "no trash here"), 1);
}

#[test]
fn a_tab_opened_through_the_canonical_path_is_closed_too() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let raw = dir.path().join("canonical.txt");
    std::fs::write(&raw, "on disk").unwrap();
    let canonical = std::fs::canonicalize(dir.path())
        .unwrap()
        .join("canonical.txt");
    app.tabs.open_file(&canonical).unwrap();

    app.delete_workspace_entry_with(&raw, remove);

    assert!(open_paths(&app).is_empty());
}

#[cfg(unix)]
#[test]
fn deleting_a_symlink_leaves_tabs_on_its_target_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = test_app();
    let target = open_file(&mut app, dir.path(), "link-target.txt");
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&target, &link).unwrap();

    app.delete_workspace_entry_with(&link, remove);

    assert!(target.exists());
    assert_eq!(open_paths(&app), vec![target]);
}

#[test]
fn the_spelling_falls_back_to_the_raw_path_when_the_parent_cannot_be_resolved() {
    let path = Path::new("raw").join("entry.txt");

    let spelled = canonical_entry_path(&path, Some(Err(std::io::Error::other("gone"))));

    assert_eq!(spelled, path);
}
