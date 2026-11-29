//! Opening a link the user Ctrl+Clicked (Cmd+Clicked on macOS) in the editor
//! with the system's default handler.
//!
//! The link text is untrusted document content. Before it reaches the OS it
//! must parse as a URL and must not also name an existing file or folder,
//! because `opener` hands an unparsable string to the shell as a path under
//! WSL, and on Windows retries a failed launch as a path when that path
//! exists. The URL itself is never logged or stored: log fields carry its
//! length and scheme, and error text has it replaced by `<link>`.

use std::path::Path;
use std::time::Instant;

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
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;

    use egui::{Event, Modifiers, Pos2, Rect};

    use super::*;
    use crate::tabs::PaneId;
    use crate::test_support::{command_modifiers, register_ui_font_aliases, run_headless};
    use rust_pad_core::cursor::Position;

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
            self.time += 0.05;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000.0, 700.0))),
                time: Some(self.time),
                focused: true,
                events,
                ..Default::default()
            };
            run_headless(&self.ctx, raw, |ui| render(app, ui));
        }

        fn ctrl_click(&mut self, app: &mut App, pos: Pos2, render: fn(&mut App, &mut egui::Ui)) {
            let button = |pressed| Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: command_modifiers(),
            };
            self.run(
                app,
                vec![
                    Event::ModifiersChanged(command_modifiers()),
                    Event::PointerMoved(pos),
                ],
                render,
            );
            self.run(app, vec![button(true)], render);
            self.run(app, vec![button(false)], render);
            self.run(app, vec![Event::ModifiersChanged(Modifiers::NONE)], render);
            self.time += 1.0;
        }
    }

    fn single_pane(app: &mut App, ui: &mut egui::Ui) {
        app.render_single_pane(ui, false, false);
    }

    fn split_panes(app: &mut App, ui: &mut egui::Ui) {
        app.render_split_panes(ui, false, false);
    }

    fn on_first_line(editor_rect: Rect) -> Pos2 {
        editor_rect.min + egui::vec2(60.0, 8.0)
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
}
