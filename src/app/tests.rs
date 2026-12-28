//! Uses the window like a person would. No display is needed.

use super::*;
use eframe::App as _;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

#[path = "../../tests/support/mod.rs"]
mod support;

/// The app in a test window. It is there from the first frame on.
///
/// `build_eframe` of `egui_kittest` would do the same, but it turns accesskit on, and that brings in zbus 5.
struct TestApp(Option<App>);

impl std::ops::Deref for TestApp {
    type Target = App;
    fn deref(&self) -> &App {
        self.0.as_ref().unwrap()
    }
}

type Window = Harness<'static, TestApp>;

fn start(paths: Vec<PathBuf>) -> Window {
    let made = Rc::new(RefCell::new(None));
    let new = made.clone();
    let mut frame = eframe::Frame::_new_kittest();
    Harness::builder()
        .with_size([1000.0, 700.0])
        .with_context_setup(move |ctx| *new.borrow_mut() = Some(App::new(ctx, paths, None)))
        .build_ui_state(
            move |ui, app: &mut TestApp| {
                let app = app.0.get_or_insert_with(|| made.take().unwrap());
                app.logic(ui, &mut frame);
                // The whole window, as in the real one: `ui` has a margin.
                let window = egui::UiBuilder::new().max_rect(ui.ctx().viewport_rect());
                let mut root = egui::Ui::new(ui.ctx().clone(), egui::Id::unique("window"), window);
                app.ui(&mut root, &mut frame);
            },
            TestApp(None),
        )
}

/// Waits for background work, however slow the machine is.
fn wait_until(window: &mut Window, what: &str, ready: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready(window.state()) {
        assert!(Instant::now() < deadline, "never {what}");
        std::thread::sleep(Duration::from_millis(5));
        window.step();
    }
    window.run_steps(3);
}

/// One good file, one damaged, one that is no FLAC file at all.
fn folder() -> (tempfile::TempDir, Window) {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name);
    support::write(
        &path("good.flac"),
        44_100,
        16,
        &support::noise(200_000, 8000),
    );
    let mut bytes = std::fs::read(path("good.flac")).unwrap();
    bytes.truncate(bytes.len() / 2);
    std::fs::write(path("cut.flac"), bytes).unwrap();
    std::fs::write(path("text.flac"), "hello").unwrap();
    let mut window = start(vec![dir.path().to_path_buf()]);
    wait_until(&mut window, "checked", |app| {
        app.scan.is_none() && app.rows.len() == 3
    });
    (dir, window)
}

fn names(app: &App) -> Vec<&str> {
    app.order
        .iter()
        .map(|&r| app.rows[r].name.as_str())
        .collect()
}

#[test]
fn shows_the_worst_first_and_sorts_by_name() {
    let (_dir, mut window) = folder();
    assert_eq!(
        names(window.state()),
        ["cut.flac", "good.flac", "text.flac"]
    );
    assert!(window.query_by_label("Damaged").is_some());
    window.get_by_label("File").click();
    window.run_steps(3);
    window.get_by_label("File").click();
    window.run_steps(3);
    assert_eq!(
        names(window.state()),
        ["text.flac", "good.flac", "cut.flac"]
    );
}

#[test]
fn the_arrow_keys_open_the_details() {
    let (_dir, mut window) = folder();
    for _ in 0..2 {
        window.key_press(Key::ArrowDown);
        window.run_steps(2);
    }
    wait_until(&mut window, "drawn", |app| {
        matches!(app.picture, Picture::Ready(..))
    });
    assert!(window.query_by_label_contains("No traces").is_some());
    window.key_press(Key::ArrowDown);
    window.run_steps(3);
    assert!(window.query_by_label_contains("Cannot check").is_some());
}

#[test]
fn the_times_below_the_picture_are_round() {
    let ticks = |seconds, width| time_ticks(seconds, width).collect::<Vec<_>>();
    assert_eq!(ticks(0.4, 600.0), [0]);
    assert_eq!(ticks(3.0, 600.0), [0, 1, 2, 3]);
    assert_eq!(
        ticks(245.0, 600.0),
        [0, 30, 60, 90, 120, 150, 180, 210, 240]
    );
    assert_eq!(ticks(245.0, 200.0), [0, 120, 240]);
    // Never too many, whatever the length.
    for seconds in [1.0, 59.0, 4000.0, 1e5, 1e9] {
        assert!(ticks(seconds, 600.0).len() <= 13);
    }
    assert_eq!(ticks(10.0, 0.0), [0]);
}

#[test]
fn louder_is_brighter_over_the_whole_scale() {
    let light = |db| {
        heat(db).to_array()[..3]
            .iter()
            .map(|&c| u32::from(c))
            .sum::<u32>()
    };
    let steps: Vec<u32> = (0..=11).map(|i| light(QUIET + 10.0 * i as f32)).collect();
    assert!(steps.is_sorted_by(|a, b| a < b), "{steps:?}");
    // Nothing changes outside.
    assert_eq!(heat(spectrum::FLOOR_DB), heat(QUIET));
    assert_eq!(heat(0.0), heat(LOUD));
}

#[test]
fn the_version_is_shown_with_and_without_files() {
    let (_dir, mut window) = folder();
    assert!(window.query_by_label(VERSION).is_some());
    window.get_by_label("Clear list").click();
    window.run_steps(3);
    assert!(window.query_by_label(VERSION).is_some());
}

#[test]
fn the_font_has_the_icons() {
    let (_dir, window) = folder();
    let font = FontId::new(20.0, FontFamily::Name(ICONS.into()));
    for icon in [
        icon::FOLDER_PLUS,
        icon::FILE_PLUS,
        icon::BROOM,
        icon::STOP,
        icon::QUESTION,
    ] {
        assert!(window.ctx.fonts_mut(|f| f.has_glyphs(&font, icon)));
    }
}

#[test]
fn the_icons_tell_their_names() {
    let (_dir, mut window) = folder();
    for name in ["Add folder…", "Add files…", "Clear list", "Help (F1)"] {
        window.get_by_label(name).hover();
        let deadline = Instant::now() + Duration::from_secs(20);
        // The button and its tooltip, which takes a moment.
        while window.query_all_by_label(name).count() < 2 {
            assert!(Instant::now() < deadline, "no tooltip: {name}");
            std::thread::sleep(Duration::from_millis(5));
            window.step();
        }
    }
}

#[test]
fn clearing_the_list_starts_over() {
    let (dir, mut window) = folder();
    window.key_press(Key::ArrowDown);
    window.run_steps(2);
    window.get_by_label("Clear list").click();
    window.run_steps(3);
    assert!(window.state().rows.is_empty() && window.state().selected.is_none());
    assert!(window.query_by_label_contains("Drop FLAC files").is_some());
    drop(dir);
}

#[test]
fn the_help_opens_and_closes_with_mouse_and_keys() {
    let (_dir, mut window) = folder();
    let press = |window: &mut Window, key| {
        window.key_press(key);
        window.run_steps(3);
    };
    window.get_by_label("Help (F1)").click();
    window.run_steps(3);
    assert!(window.query_by_label(Verdict::Lossy.meaning()).is_some());
    press(&mut window, Key::ArrowDown);
    assert!(window.state().selected.is_none(), "the list is behind it");
    window.get_by_label("Close").click();
    window.run_steps(3);
    assert!(!window.state().help);
    for close in [Key::Escape, Key::Enter, Key::F1] {
        press(&mut window, Key::F1);
        assert!(window.query_by_label("Close").is_some());
        press(&mut window, close);
        assert!(window.query_by_label("Close").is_none(), "{close:?}");
    }
}

#[test]
fn enter_on_the_help_button_opens_the_help() {
    let mut window = start(Vec::new());
    window.run_steps(3);
    window.get_by_label("Help (F1)").focus();
    window.run_steps(3);
    window.key_press(Key::Enter);
    window.run_steps(3);
    assert!(window.state().help);
    window.key_press(Key::Enter);
    window.run_steps(3);
    assert!(!window.state().help);
}

#[test]
fn the_empty_window_says_what_the_app_does() {
    let mut window = start(Vec::new());
    window.run_steps(3);
    assert!(window.query_by_label_contains(PURPOSE).is_some());
}
