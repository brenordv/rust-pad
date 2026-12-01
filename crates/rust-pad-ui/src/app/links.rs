//! Opening and copying editor links: `open_editor_link` hands a link to the
//! system's default handler, and `copy_editor_link` puts one on the system
//! clipboard as the document has it.
//!
//! The link text is untrusted document content. Before it reaches the OS
//! launcher it must parse as a URL and must not also name an existing file or
//! folder, because `opener` hands an unparsable string to the shell as a path
//! under WSL, and on Windows retries a failed launch as a path when that path
//! exists. The URL itself never reaches a log or Help > Problems: log fields
//! carry its length and scheme, and error text has it replaced by `<link>`.

use std::path::Path;
use std::time::Instant;

use super::clipboard::ContentKind;
use super::App;

/// Hands a link to the program that opens it.
pub(super) type LinkLauncher = fn(&str) -> Result<(), opener::OpenError>;

/// Opens `url` with the system's default handler for its scheme. `Ok` means
/// the launch was dispatched, not that a program finished opening it.
///
/// # Errors
///
/// Returns the `opener` error when the launch can't be dispatched.
pub(super) fn launch_with_default_app(url: &str) -> Result<(), opener::OpenError> {
    opener::open(url)
}

impl App {
    /// Opens `url` through the app's link launcher, after checking that it
    /// parses as a URL and that its text doesn't name an existing local path.
    /// A refusal or a failed launch is reported in Help > Problems.
    pub(crate) fn open_editor_link(&self, url: &str) {
        let url_chars = url.chars().count();
        let parsed = match url::Url::parse(url) {
            Ok(parsed) => parsed,
            Err(e) => {
                tracing::warn!(url_chars, error = %e, "Refused to open a link: not a valid URL");
                crate::problem_log::log_problem(&format!(
                    "Didn't open the link: it isn't a valid web address ({e})."
                ));
                return;
            }
        };
        let scheme = parsed.scheme();
        if Path::new(url).exists() {
            tracing::warn!(
                scheme,
                url_chars,
                "Refused to open a link: its text names a local path"
            );
            crate::problem_log::log_problem(
                "Didn't open the link: its text also names a file or folder on this computer.",
            );
            return;
        }

        tracing::debug!(url_chars, "Opening a link");
        let started = Instant::now();
        let launched = (self.link_launcher)(url);
        let elapsed_ms = started.elapsed().as_millis();
        match launched {
            Ok(()) => tracing::debug!(elapsed_ms, "Link handed to the default app"),
            Err(e) => {
                let detail = format!("{:#}", anyhow::Error::new(e)).replace(url, "<link>");
                tracing::warn!(
                    scheme,
                    url_chars,
                    elapsed_ms,
                    error = %detail,
                    "Failed to open a link"
                );
                crate::problem_log::log_problem(&format!(
                    "Couldn't open the link in its default app: {detail}"
                ));
            }
        }
    }

    /// Puts `link` on the system clipboard exactly as the document has it. A
    /// copy that doesn't happen is reported in Help > Problems, without the
    /// link.
    pub(super) fn copy_editor_link(&mut self, link: &str) {
        if !self.copy_text_to_clipboard(link, ContentKind::FileContent) {
            crate::problem_log::log_problem("Couldn't copy the link to the clipboard.");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;

    use egui::{Color32, CursorIcon, Event, Modifiers, PointerButton, Pos2, Rect, Shape};

    use super::*;
    use crate::dialogs::{FindReplaceAction, SearchScope};
    use crate::editor::{EditorTheme, EditorWidget};
    use crate::tabs::PaneId;
    use crate::test_support::{command_modifiers, register_ui_font_aliases, run_headless_output};
    use rust_pad_core::cursor::Position;
    use rust_pad_core::links::find_links;

    const URL: &str = "https://example.com/some/long/path";

    thread_local! {
        static LAUNCHED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    fn recording_launcher(url: &str) -> Result<(), opener::OpenError> {
        LAUNCHED.with(|launched| launched.borrow_mut().push(url.to_owned()));
        Ok(())
    }

    fn failing_launcher(url: &str) -> Result<(), opener::OpenError> {
        LAUNCHED.with(|launched| launched.borrow_mut().push(url.to_owned()));
        Err(opener::OpenError::Io(io::Error::other(format!(
            "no handler for {url} (clickable-links A3)"
        ))))
    }

    fn launched() -> Vec<String> {
        LAUNCHED.with(|launched| launched.borrow().clone())
    }

    fn clear_launched() {
        LAUNCHED.with(|launched| launched.borrow_mut().clear());
    }

    fn problem_since(baseline: usize, needle: &str) -> Option<String> {
        crate::problem_log::records_since(baseline)
            .into_iter()
            .map(|entry| entry.message)
            .find(|message| message.contains(needle))
    }

    fn link_test_app() -> App {
        let mut app = crate::app::tests::test_app();
        app.show_line_numbers = false;
        app.link_launcher = recording_launcher;
        app.tabs.documents[0].buffer = URL.into();
        app
    }

    struct Frames {
        ctx: egui::Context,
        time: f64,
    }

    impl Frames {
        fn new() -> Self {
            let ctx = egui::Context::default();
            register_ui_font_aliases(&ctx);
            Self { ctx, time: 0.0 }
        }

        fn run(&mut self, app: &mut App, events: Vec<Event>, render: fn(&mut App, &mut egui::Ui)) {
            self.run_output(app, events, render);
        }

        fn run_output(
            &mut self,
            app: &mut App,
            events: Vec<Event>,
            render: fn(&mut App, &mut egui::Ui),
        ) -> egui::FullOutput {
            self.time += 0.05;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 700.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            run_headless_output(&self.ctx, raw, |ui| render(app, ui))
        }

        fn press_and_release(
            &mut self,
            app: &mut App,
            pos: Pos2,
            button: PointerButton,
            modifiers: Modifiers,
            render: fn(&mut App, &mut egui::Ui),
        ) {
            let event = |pressed| Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            };
            self.run(
                app,
                vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(pos)],
                render,
            );
            self.run(app, vec![event(true)], render);
            self.run(app, vec![event(false)], render);
            self.run(app, vec![Event::ModifiersChanged(Modifiers::NONE)], render);
            self.time += 1.0;
        }

        fn ctrl_click(&mut self, app: &mut App, pos: Pos2, render: fn(&mut App, &mut egui::Ui)) {
            self.press_and_release(
                app,
                pos,
                PointerButton::Primary,
                command_modifiers(),
                render,
            );
        }

        fn right_click(&mut self, app: &mut App, pos: Pos2, render: fn(&mut App, &mut egui::Ui)) {
            self.press_and_release(app, pos, PointerButton::Secondary, Modifiers::NONE, render);
        }

        fn click(&mut self, app: &mut App, pos: Pos2, render: fn(&mut App, &mut egui::Ui)) {
            self.press_and_release(app, pos, PointerButton::Primary, Modifiers::NONE, render);
        }

        fn menu_item_rect(
            &mut self,
            app: &mut App,
            label: &str,
            render: fn(&mut App, &mut egui::Ui),
        ) -> Option<Rect> {
            self.run_output(app, vec![], render)
                .shapes
                .into_iter()
                .find_map(|clipped| match clipped.shape {
                    Shape::Text(text) if text.galley.text() == label => {
                        Some(text.galley.rect.translate(text.pos.to_vec2()))
                    }
                    _ => None,
                })
        }
    }

    fn single_pane(app: &mut App, ui: &mut egui::Ui) {
        app.render_single_pane(ui, false, false);
    }

    fn single_pane_under_modal(app: &mut App, ui: &mut egui::Ui) {
        app.render_single_pane(ui, false, true);
    }

    fn split_panes(app: &mut App, ui: &mut egui::Ui) {
        app.render_split_panes(ui, false, false);
    }

    fn split_panes_under_modal(app: &mut App, ui: &mut egui::Ui) {
        app.render_split_panes(ui, false, true);
    }

    /// An editor over the active document with clickable links on, no line
    /// numbers and the default editor theme.
    fn editor_with_links(app: &mut App, ui: &mut egui::Ui) {
        let theme = EditorTheme::default();
        let mut editor = EditorWidget::new(app.tabs.active_doc_mut(), &theme, None);
        editor.show_line_numbers = false;
        editor.clickable_links = true;
        editor.show(ui);
    }

    /// The line segments one `render` frame draws in `link_color`.
    fn link_underlines(
        app: &mut App,
        frames: &mut Frames,
        render: fn(&mut App, &mut egui::Ui),
        link_color: Color32,
    ) -> Vec<[Pos2; 2]> {
        frames
            .run_output(app, vec![], render)
            .shapes
            .into_iter()
            .filter_map(|clipped| match clipped.shape {
                Shape::LineSegment { points, stroke } if stroke.color == link_color => Some(points),
                _ => None,
            })
            .collect()
    }

    /// The link underlines one `editor_with_links` frame draws.
    fn editor_link_underlines(app: &mut App, frames: &mut Frames) -> Vec<[Pos2; 2]> {
        link_underlines(
            app,
            frames,
            editor_with_links,
            EditorTheme::default().link_color,
        )
    }

    fn on_first_line(editor_rect: Rect) -> Pos2 {
        editor_rect.min + egui::vec2(60.0, 8.0)
    }

    fn single_pane_editor_rect(app: &mut App, frames: &mut Frames) -> Rect {
        frames.run(app, vec![], single_pane);
        frames.run(app, vec![], single_pane);
        app.test_single_pane_editor_rect
            .expect("the single pane rendered its editor")
    }

    fn link_menu_test_app(text: &str) -> App {
        let mut app = link_test_app();
        app.clickable_links = true;
        app.tabs.documents[0].buffer = text.into();
        app
    }

    #[test]
    fn single_pane_ctrl_click_opens_a_link_only_with_the_setting_on() {
        clear_launched();
        let mut app = link_test_app();
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], single_pane);
        frames.run(&mut app, vec![], single_pane);
        let editor_rect = app
            .test_single_pane_editor_rect
            .expect("the single pane rendered its editor");
        let pos = on_first_line(editor_rect);

        frames.ctrl_click(&mut app, pos, single_pane);
        let launched_while_off = launched();
        app.clickable_links = true;
        frames.ctrl_click(&mut app, pos, single_pane);

        assert!(launched_while_off.is_empty(), "{launched_while_off:?}");
        assert_eq!(launched(), vec![URL.to_string()]);
    }

    #[test]
    fn ctrl_click_on_a_link_takes_the_keyboard_back_from_the_sidebar_and_keeps_the_caret() {
        clear_launched();
        let mut app = link_test_app();
        app.clickable_links = true;
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], single_pane);
        frames.run(&mut app, vec![], single_pane);
        let pos = on_first_line(
            app.test_single_pane_editor_rect
                .expect("the single pane rendered its editor"),
        );
        app.workspace_sidebar.kbd_active = true;

        frames.ctrl_click(&mut app, pos, single_pane);

        assert_eq!(launched(), vec![URL.to_string()]);
        assert!(!app.workspace_sidebar.kbd_active);
        assert_eq!(app.tabs.documents[0].cursor.position, Position::new(0, 0));
    }

    #[test]
    fn split_pane_ctrl_click_opens_a_link() {
        clear_launched();
        let mut app = link_test_app();
        app.clickable_links = true;
        app.tabs.new_tab();
        app.tabs.switch_to(1);
        app.toggle_split_vertical();
        assert!(app.is_split());
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], split_panes);
        frames.run(&mut app, vec![], split_panes);
        let editor_rect = app
            .test_pane_probe
            .iter()
            .find(|(pane, _, _, _)| *pane == PaneId::Left)
            .map(|(_, _, editor_rect, _)| *editor_rect)
            .expect("the left pane rendered its editor");

        frames.ctrl_click(&mut app, on_first_line(editor_rect), split_panes);

        assert_eq!(launched(), vec![URL.to_string()]);
    }

    #[test]
    fn a_failed_launch_is_reported_without_the_link() {
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        clear_launched();
        let mut app = link_test_app();
        app.link_launcher = failing_launcher;
        let url = "https://example.com/report?t=SECRET";

        app.open_editor_link(url);

        assert_eq!(launched(), vec![url.to_string()]);
        let message = problem_since(baseline, "(clickable-links A3)")
            .expect("a Problems entry for the failed launch");
        assert!(message.contains("no handler"), "{message}");
        assert!(!message.contains(url), "{message}");
        assert!(!message.contains("SECRET"), "{message}");
    }

    #[cfg(windows)]
    #[test]
    fn a_link_whose_text_names_an_existing_file_is_not_opened() {
        use std::path::Path;

        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        clear_launched();
        let dir = tempfile::tempdir_in(".").unwrap();
        std::fs::write(dir.path().join("target.txt"), b"x").unwrap();
        let dir_name = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let shape =
            |ups: usize, file: &str| format!("https://x/{}{dir_name}/{file}", "../".repeat(ups));
        let ups = (2..=4)
            .find(|&ups| Path::new(&shape(ups, "target.txt")).exists())
            .expect("a https://x/../ shape that names the file through the path retry");
        let existing = shape(ups, "target.txt");
        let missing = shape(ups, "missing.txt");
        let app = link_test_app();

        app.open_editor_link(&existing);
        let launched_for_existing = launched();
        app.open_editor_link(&missing);

        assert!(
            launched_for_existing.is_empty(),
            "{launched_for_existing:?}"
        );
        assert_eq!(launched(), vec![missing]);
        assert!(
            problem_since(baseline, "its text also names a file or folder").is_some(),
            "a Problems entry for the refused link"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_whose_text_names_an_existing_file_is_not_opened_on_unix() {
        use std::path::Path;

        use tempfile::Builder;

        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        clear_launched();
        let https_dir = Builder::new()
            .prefix("https:")
            .rand_bytes(0)
            .tempdir_in(".")
            .expect("create ./https: (delete a https: folder left behind by a killed test run)");
        let x_dir = https_dir.path().join("x");
        std::fs::create_dir(&x_dir).unwrap();
        std::fs::write(x_dir.join("target.txt"), b"x").unwrap();
        let existing = "https://x/target.txt";
        let missing = "https://x/missing.txt";
        assert!(Path::new(existing).exists(), "{existing} names the file");
        assert!(!Path::new(missing).exists(), "{missing} names no file");
        let app = link_test_app();

        app.open_editor_link(existing);
        let launched_for_existing = launched();
        app.open_editor_link(missing);

        assert!(
            launched_for_existing.is_empty(),
            "{launched_for_existing:?}"
        );
        assert_eq!(launched(), vec![missing.to_string()]);
        assert!(
            problem_since(baseline, "its text also names a file or folder").is_some(),
            "a Problems entry for the refused link"
        );
        https_dir
            .close()
            .expect("remove the https: folder this test created");
    }

    #[test]
    fn a_link_the_url_parser_rejects_is_not_opened() {
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        clear_launched();
        let app = link_test_app();

        app.open_editor_link("https://a.org:99999");

        assert!(launched().is_empty());
        let message = problem_since(baseline, "isn't a valid web address (invalid port number)")
            .expect("a Problems entry for the rejected link");
        assert!(message.starts_with("Didn't open the link"), "{message}");
    }

    #[test]
    fn right_click_on_a_link_shows_open_link_and_copy_link_above_the_usual_entries() {
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.right_click(&mut app, pos, single_pane);
        let open_link = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        let copy_link = frames.menu_item_rect(&mut app, "Copy Link", single_pane);
        let cut = frames.menu_item_rect(&mut app, "Cut", single_pane);

        let open_link = open_link.expect("Open Link in the menu");
        assert!(copy_link.is_some());
        let cut = cut.expect("Cut in the menu");
        assert!(open_link.max.y <= cut.min.y, "{open_link:?} {cut:?}");
    }

    #[test]
    fn right_click_on_a_link_with_the_setting_off_shows_the_usual_menu() {
        let mut app = link_test_app();
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.right_click(&mut app, pos, single_pane);
        let cut = frames.menu_item_rect(&mut app, "Cut", single_pane);
        let open_link = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        let copy_link = frames.menu_item_rect(&mut app, "Copy Link", single_pane);

        assert!(cut.is_some());
        assert_eq!(open_link, None);
        assert_eq!(copy_link, None);
    }

    #[test]
    fn link_entries_leave_the_menu_while_a_modal_dialog_is_open_and_return_after_it_closes() {
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.right_click(&mut app, pos, single_pane);
        let open_before_the_modal = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        let open_under_the_modal =
            frames.menu_item_rect(&mut app, "Open Link", single_pane_under_modal);
        let cut_under_the_modal = frames.menu_item_rect(&mut app, "Cut", single_pane_under_modal);
        let open_after_the_modal = frames.menu_item_rect(&mut app, "Open Link", single_pane);

        assert!(open_before_the_modal.is_some());
        assert_eq!(open_under_the_modal, None);
        assert!(cut_under_the_modal.is_some());
        assert!(open_after_the_modal.is_some());
    }

    #[test]
    fn single_pane_underlines_links_behind_settings_only() {
        let mut app = link_menu_test_app(URL);
        let link_color = app.theme_ctrl.theme.link_color;
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], single_pane_under_modal);

        let under_another_modal =
            link_underlines(&mut app, &mut frames, single_pane_under_modal, link_color);
        app.settings_open = true;
        let behind_settings =
            link_underlines(&mut app, &mut frames, single_pane_under_modal, link_color);
        app.clickable_links = false;
        let unticked_behind_settings =
            link_underlines(&mut app, &mut frames, single_pane_under_modal, link_color);

        assert!(under_another_modal.is_empty(), "{under_another_modal:?}");
        assert_eq!(behind_settings.len(), 1);
        assert!(
            unticked_behind_settings.is_empty(),
            "{unticked_behind_settings:?}"
        );
    }

    #[test]
    fn split_panes_underline_links_behind_settings_only() {
        let mut app = link_menu_test_app(URL);
        app.tabs.new_tab();
        app.tabs.switch_to(1);
        app.toggle_split_vertical();
        assert!(app.is_split());
        let link_color = app.theme_ctrl.theme.link_color;
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], split_panes_under_modal);

        let under_another_modal =
            link_underlines(&mut app, &mut frames, split_panes_under_modal, link_color);
        app.settings_open = true;
        let behind_settings =
            link_underlines(&mut app, &mut frames, split_panes_under_modal, link_color);

        assert!(under_another_modal.is_empty(), "{under_another_modal:?}");
        assert_eq!(behind_settings.len(), 1);
    }

    #[test]
    fn single_pane_ctrl_click_on_a_link_behind_settings_opens_nothing() {
        clear_launched();
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));
        app.settings_open = true;

        frames.ctrl_click(&mut app, pos, single_pane_under_modal);
        let launched_behind_settings = launched();
        app.settings_open = false;
        frames.ctrl_click(&mut app, pos, single_pane);

        assert!(
            launched_behind_settings.is_empty(),
            "{launched_behind_settings:?}"
        );
        assert_eq!(launched(), vec![URL.to_string()]);
    }

    #[test]
    fn link_entries_leave_the_menu_when_clickable_links_turns_off_while_it_is_open() {
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.right_click(&mut app, pos, single_pane);
        let open_while_on = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        app.clickable_links = false;
        let open_while_off = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        let cut_while_off = frames.menu_item_rect(&mut app, "Cut", single_pane);

        assert!(open_while_on.is_some());
        assert_eq!(open_while_off, None);
        assert!(cut_while_off.is_some());
    }

    #[test]
    fn a_right_click_off_a_link_drops_the_link_an_earlier_right_click_offered() {
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let editor_rect = single_pane_editor_rect(&mut app, &mut frames);
        let below_the_text = editor_rect.max - egui::vec2(40.0, 40.0);

        frames.right_click(&mut app, on_first_line(editor_rect), single_pane);
        let open_on_the_link = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        frames.right_click(&mut app, below_the_text, single_pane);
        let link_after_the_second = app.context_menu_link.clone();
        let cut_after_the_second = frames.menu_item_rect(&mut app, "Cut", single_pane);
        frames.right_click(&mut app, below_the_text, single_pane);
        let cut_after_the_third = frames.menu_item_rect(&mut app, "Cut", single_pane);
        let open_after_the_third = frames.menu_item_rect(&mut app, "Open Link", single_pane);

        assert!(open_on_the_link.is_some());
        assert_eq!(link_after_the_second, None);
        assert_eq!(cut_after_the_second, None);
        assert!(cut_after_the_third.is_some());
        assert_eq!(open_after_the_third, None);
    }

    #[test]
    fn open_link_in_the_menu_launches_the_right_clicked_link() {
        clear_launched();
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));
        frames.right_click(&mut app, pos, single_pane);
        let open_link = frames
            .menu_item_rect(&mut app, "Open Link", single_pane)
            .expect("Open Link in the menu");

        frames.click(&mut app, open_link.center(), single_pane);

        assert_eq!(launched(), vec![URL.to_string()]);
    }

    #[test]
    fn open_link_in_the_menu_refuses_a_link_the_url_parser_rejects() {
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        clear_launched();
        let text = "https://[x]";
        assert_eq!(find_links(text), vec![0..text.len()]);
        let mut app = link_menu_test_app(text);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));
        frames.right_click(&mut app, pos, single_pane);
        let open_link = frames
            .menu_item_rect(&mut app, "Open Link", single_pane)
            .expect("Open Link in the menu");

        frames.click(&mut app, open_link.center(), single_pane);

        assert!(launched().is_empty(), "{:?}", launched());
        assert!(
            problem_since(baseline, "isn't a valid web address (invalid IPv6 address)").is_some(),
            "a Problems entry for the rejected link"
        );
    }

    #[test]
    fn copy_link_without_a_clipboard_is_reported_in_problems_without_the_link() {
        crate::problem_log::init_for_tests();
        let baseline = crate::problem_log::snapshot_record_count();
        let url = "https://example.com/report?t=SECRET";
        let mut app = link_menu_test_app(url);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));
        frames.right_click(&mut app, pos, single_pane);
        let copy_link = frames
            .menu_item_rect(&mut app, "Copy Link", single_pane)
            .expect("Copy Link in the menu");

        frames.click(&mut app, copy_link.center(), single_pane);

        let message = problem_since(baseline, "Couldn't copy the link to the clipboard.")
            .expect("a Problems entry for the failed copy");
        assert!(!message.contains(url), "{message}");
        assert!(!message.contains("SECRET"), "{message}");
    }

    #[test]
    fn split_pane_right_click_on_a_link_offers_open_link() {
        let mut app = link_menu_test_app(URL);
        app.tabs.new_tab();
        app.tabs.switch_to(1);
        app.toggle_split_vertical();
        assert!(app.is_split());
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], split_panes);
        frames.run(&mut app, vec![], split_panes);
        let editor_rect = app
            .test_pane_probe
            .iter()
            .find(|(pane, _, _, _)| *pane == PaneId::Left)
            .map(|(_, _, editor_rect, _)| *editor_rect)
            .expect("the left pane rendered its editor");
        let left_doc_id = app.tabs.pane_active_doc_ref(PaneId::Left).id;

        frames.right_click(&mut app, on_first_line(editor_rect), split_panes);
        let open_link = frames.menu_item_rect(&mut app, "Open Link", split_panes);

        assert_eq!(app.context_menu_link, Some((left_doc_id, URL.to_string())));
        assert!(open_link.is_some());
    }

    #[test]
    fn split_pane_open_link_drawn_over_the_other_pane_opens_the_right_clicked_link() {
        clear_launched();
        let long_url = format!("{URL}/{}", "a".repeat(200));
        let mut app = link_menu_test_app(&long_url);
        app.tabs.new_tab();
        app.tabs.switch_to(1);
        app.toggle_split_vertical();
        let mut frames = Frames::new();
        frames.run(&mut app, vec![], split_panes);
        frames.run(&mut app, vec![], split_panes);
        let left_editor = app
            .test_pane_probe
            .iter()
            .find(|(pane, _, _, _)| *pane == PaneId::Left)
            .map(|(_, _, editor_rect, _)| *editor_rect)
            .expect("the left pane rendered its editor");
        let right_pane = app
            .test_pane_probe
            .iter()
            .find(|(pane, _, _, _)| *pane == PaneId::Right)
            .map(|(_, pane_rect, _, _)| *pane_rect)
            .expect("the right pane rendered");
        let right_doc_version = app.tabs.pane_active_doc_ref(PaneId::Right).content_version;
        let near_the_divider = Pos2::new(left_editor.max.x - 30.0, on_first_line(left_editor).y);
        frames.right_click(&mut app, near_the_divider, split_panes);
        let open_link = frames
            .menu_item_rect(&mut app, "Open Link", split_panes)
            .expect("Open Link in the menu");
        assert!(
            right_pane.contains(open_link.center()),
            "{open_link:?} {right_pane:?}"
        );

        frames.click(&mut app, open_link.center(), split_panes);

        assert_eq!(launched(), vec![long_url]);
        assert_eq!(
            app.tabs.pane_active_doc_ref(PaneId::Right).content_version,
            right_doc_version
        );
    }

    #[test]
    fn single_pane_ctrl_hover_on_a_link_shows_the_pointing_hand() {
        let mut app = link_menu_test_app(URL);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.run(
            &mut app,
            vec![
                Event::ModifiersChanged(command_modifiers()),
                Event::PointerMoved(pos),
            ],
            single_pane,
        );
        let output = frames.run_output(&mut app, vec![], single_pane);

        assert_eq!(output.platform_output.cursor_icon, CursorIcon::PointingHand);
    }

    #[test]
    fn replace_all_inside_a_link_moves_its_underline() {
        let long_link = "https://example.com/long";
        let mut app = crate::app::tests::test_app();
        app.tabs
            .active_doc_mut()
            .insert_text(&format!("see {long_link} now"));
        app.find_replace.find_text = "/long".to_string();
        app.find_replace.options.query = "/long".to_string();
        app.find_replace.replace_text = String::new();
        app.find_replace.scope = SearchScope::CurrentTab;
        let mut frames = Frames::new();
        let before = editor_link_underlines(&mut app, &mut frames);
        let [before_start, before_end] = before[0];
        let char_width = (before_end.x - before_start.x) / long_link.len() as f32;

        app.handle_search_action(FindReplaceAction::ReplaceAll);
        let after = editor_link_underlines(&mut app, &mut frames);

        assert_eq!(
            app.tabs.active_doc().buffer.to_string(),
            "see https://example.com now"
        );
        assert_eq!(after.len(), 1);
        let [after_start, after_end] = after[0];
        assert!(
            (after_start.x - before_start.x).abs() < 0.5,
            "{after_start:?}"
        );
        assert!(
            (before_end.x - after_end.x - 5.0 * char_width).abs() < 0.5,
            "{before_end:?} {after_end:?}"
        );
    }

    #[test]
    fn link_entries_leave_the_menu_when_the_editor_shows_another_document() {
        let mut app = link_menu_test_app(URL);
        app.tabs.new_tab();
        app.tabs.switch_to(0);
        let mut frames = Frames::new();
        let pos = on_first_line(single_pane_editor_rect(&mut app, &mut frames));

        frames.right_click(&mut app, pos, single_pane);
        let open_on_the_link = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        app.tabs.switch_to(1);
        let open_on_the_other_tab = frames.menu_item_rect(&mut app, "Open Link", single_pane);
        let cut_on_the_other_tab = frames.menu_item_rect(&mut app, "Cut", single_pane);
        app.tabs.switch_to(0);
        let open_back_on_the_link = frames.menu_item_rect(&mut app, "Open Link", single_pane);

        assert!(open_on_the_link.is_some());
        assert_eq!(open_on_the_other_tab, None);
        assert!(cut_on_the_other_tab.is_some());
        assert!(open_back_on_the_link.is_some());
    }
}
