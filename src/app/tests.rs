//! Uses the window like a person would. No display is needed.

use super::graphs::{LOUD, QUIET, SPACE_ABOVE, heat, level_at, time_ticks};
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
        .with_context_setup(move |ctx| *new.borrow_mut() = Some(App::new(ctx, paths, None, None)))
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

/// One good file, one damaged, one that is no music file at all.
fn files() -> tempfile::TempDir {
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
    dir
}

fn folder() -> (tempfile::TempDir, Window) {
    let dir = files();
    let mut window = start(vec![dir.path().to_path_buf()]);
    wait_until(&mut window, "checked", |app| {
        let done = |f: &Folder| f.scan.is_none() && f.rows.len() == 3;
        app.folder.as_ref().is_some_and(done)
    });
    (dir, window)
}

fn done(view: &View) -> bool {
    view.check.is_none() && matches!(view.picture, Picture::Ready(..))
}

fn shows(app: &App, name: &str) -> bool {
    app.pair.is_none()
        && app
            .view
            .as_ref()
            .is_some_and(|v| v.row.name == name && done(v))
}

fn compares(app: &App, names: [&str; 2]) -> bool {
    app.pair.as_ref().is_some_and(|pair| {
        let mut both = pair.iter().zip(names);
        both.all(|(view, name)| view.row.name == name && done(view))
    })
}

fn help_is_open(app: &App) -> bool {
    matches!(app.dialog, Some(Dialog::Help))
}

fn folder_is_open(app: &App) -> bool {
    matches!(app.dialog, Some(Dialog::Folder))
}

fn app(window: &mut Window) -> &mut App {
    window.state_mut().0.as_mut().unwrap()
}

fn click(window: &mut Window, label: &str) {
    window.get_by_label(label).click();
    window.run_steps(3);
}

fn press(window: &mut Window, key: Key) {
    window.key_press(key);
    window.run_steps(3);
}

fn names(app: &App) -> Vec<&str> {
    let folder = app.folder.as_ref().unwrap();
    let rows = folder.order.iter();
    rows.map(|&r| folder.rows[r].name.as_str()).collect()
}

#[test]
fn a_file_is_shown_at_once() {
    let dir = files();
    let mut window = start(vec![dir.path().join("good.flac")]);
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));
    for text in ["Looks lossless", "16bit/44.1kHz", "good.flac"] {
        assert!(window.query_by_label(text).is_some(), "{text}");
    }
    assert!(window.state().dialog.is_none());

    // The picture does not need the check.
    let view = app(&mut window).view.as_mut().unwrap();
    view.row.state = State::Waiting;
    window.run_steps(2);
    assert!(window.query_by_label("Checking…").is_some());

    // A new one takes its place.
    app(&mut window).add(vec![dir.path().join("cut.flac")]);
    wait_until(&mut window, "drawn", |app| shows(app, "cut.flac"));
    assert!(window.query_by_label("Damaged").is_some());

    app(&mut window).add(vec![dir.path().join("text.flac")]);
    wait_until(&mut window, "failed", |app| {
        let view = app.view.as_ref();
        view.is_some_and(|v| v.row.name == "text.flac" && v.check.is_none())
    });
    assert!(window.query_by_label_contains("Cannot check").is_some());
}

#[test]
fn a_folder_opens_its_dialog_and_draws_nothing() {
    let (_dir, mut window) = folder();
    assert!(folder_is_open(window.state()));
    assert!(window.state().view.is_none(), "no spectrogram");
    // The worst first.
    let sorted = ["cut.flac", "good.flac", "text.flac"];
    assert_eq!(names(window.state()), sorted);
    assert!(window.query_by_label("Damaged").is_some());
    click(&mut window, "File");
    click(&mut window, "File");
    let turned = ["text.flac", "good.flac", "cut.flac"];
    assert_eq!(names(window.state()), turned);

    // The result is still there after closing it.
    press(&mut window, Key::Escape);
    assert!(window.state().dialog.is_none());
    click(&mut window, "Check a folder…");
    assert!(folder_is_open(window.state()));
    assert_eq!(names(window.state()), turned);
}

#[test]
fn a_file_from_a_folder_can_be_opened() {
    let (_dir, mut window) = folder();
    // Nothing is selected yet.
    press(&mut window, Key::Enter);
    click(&mut window, "Open");
    assert!(folder_is_open(window.state()));

    click(&mut window, "good.flac");
    assert!(window.query_by_label_contains("No traces").is_some());
    click(&mut window, "Open");
    assert!(window.state().dialog.is_none());
    // It is not checked again.
    let view = window.state().view.as_ref().unwrap();
    assert!(view.check.is_none() && !view.curve.is_empty());
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));

    // With the keys: from the second to the first.
    click(&mut window, "Check a folder…");
    press(&mut window, Key::ArrowUp);
    press(&mut window, Key::Enter);
    wait_until(&mut window, "drawn", |app| shows(app, "cut.flac"));
}

#[test]
fn the_neighbours_in_the_folder_are_one_key_away() {
    let (dir, mut window) = folder();
    app(&mut window).open_from_folder(0);
    // In the order of the table, which has the worst first.
    wait_until(&mut window, "drawn", |app| shows(app, "cut.flac"));
    assert!(window.query_by_label("Previous file").is_none());
    click(&mut window, "Next file");
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));
    assert!(window.query_by_label("Previous file").is_some());
    let name = |window: &Window| window.state().view.as_ref().unwrap().row.name.clone();
    for (key, expected) in [
        (Key::ArrowLeft, "cut.flac"),
        (Key::ArrowLeft, "cut.flac"),
        (Key::ArrowRight, "good.flac"),
        (Key::ArrowUp, "cut.flac"),
        (Key::ArrowDown, "good.flac"),
        (Key::ArrowDown, "text.flac"),
        (Key::ArrowDown, "text.flac"),
    ] {
        press(&mut window, key);
        assert_eq!(name(&window), expected, "{key:?}");
    }
    // The table follows.
    click(&mut window, "Check a folder…");
    assert_eq!(window.state().folder.as_ref().unwrap().selected, Some(2));
    // A file from elsewhere has no neighbours.
    app(&mut window).add(vec![dir.path().join("good.flac")]);
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));
    assert!(window.query_by_label("Previous file").is_none());
}

#[test]
fn a_single_channel_can_be_shown() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("left.flac");
    // Only the left channel has sound.
    let mut sound = support::noise(200_000, 8000);
    sound.iter_mut().for_each(|x| x[1] = 0);
    support::write(&file, 44_100, 16, &sound);
    let mut window = start(vec![file.clone()]);
    wait_until(&mut window, "drawn", |app| shows(app, "left.flac"));
    let levels = |window: &Window| {
        let view = window.state().view.as_ref().unwrap();
        let Picture::Ready(drawn) = &view.picture else {
            panic!("not drawn")
        };
        (level_at(drawn, 2.0, 5.0).unwrap(), view.curve[100])
    };
    let (_, both) = levels(&window);
    click(&mut window, "Left");
    wait_until(&mut window, "drawn", |app| shows(app, "left.flac"));
    let (picture, left) = levels(&window);
    assert!(picture > 50);
    // Without the silent half it is 3 dB louder.
    assert!((left - both - 3.0).abs() < 0.1, "{left} {both}");
    click(&mut window, "Right");
    wait_until(&mut window, "drawn", |app| shows(app, "left.flac"));
    let (picture, right) = levels(&window);
    assert!(picture == 0 && right < -130.0, "{picture} {right}");
}

#[test]
fn two_files_from_a_folder_can_be_compared() {
    let (_dir, mut window) = folder();
    // The third click replaces the second.
    for name in ["cut.flac", "text.flac", "good.flac"] {
        let row = window.get_by_label(name);
        row.click_modifiers(egui::Modifiers::COMMAND);
        window.run_steps(3);
    }
    click(&mut window, "Compare");
    let both = ["cut.flac", "good.flac"];
    wait_until(&mut window, "drawn", |app| compares(app, both));
    assert!(window.query_by_label("Damaged").is_some());
    assert!(window.query_by_label("Looks lossless").is_some());
    // There was no file before: the first one stays.
    press(&mut window, Key::Escape);
    assert!(shows(window.state(), "cut.flac"));
}

#[test]
fn the_dialog_asks_for_two_files_to_compare() {
    let dir = tempfile::tempdir().unwrap();
    let [a, b] = ["a.flac", "b.flac"].map(|name| dir.path().join(name));
    support::write(&a, 44_100, 16, &support::noise(200_000, 8000));
    support::write(&b, 96_000, 16, &support::noise(200_000, 8000));
    let mut window = start(vec![a.clone()]);
    wait_until(&mut window, "drawn", |app| shows(app, "a.flac"));
    click(&mut window, "Compare two files…");
    let chosen = |app: &App| match &app.dialog {
        Some(Dialog::Choose(chosen)) => Some(chosen.clone()),
        _ => None,
    };
    // The file on the screen is the first one.
    let first = [Some(a.clone()), None];
    assert_eq!(chosen(window.state()), Some(first.clone()));
    // Nothing happens before there are two.
    let twice = [Some(a.clone()), Some(a.clone())];
    for (files, problem) in [([None, None], false), (first, false), (twice, true)] {
        app(&mut window).dialog = Some(Dialog::Choose(files.clone()));
        window.run_steps(2);
        click(&mut window, "Compare");
        press(&mut window, Key::Enter);
        assert_eq!(chosen(window.state()), Some(files));
        let shown = window.query_by_label_contains("the same file").is_some();
        assert_eq!(shown, problem);
    }
    app(&mut window).picked(Purpose::Slot(1), b.clone());
    window.run_steps(2);
    click(&mut window, "Compare");
    wait_until(&mut window, "compared", |app| {
        compares(app, ["a.flac", "b.flac"])
    });
    let pair = window.state().pair.as_ref().unwrap();
    assert!(pair.iter().all(|view| !view.curve.is_empty()));
    // Both are as high as the higher one, and as long as the longer one.
    let scale = Scale::of(pair);
    assert_eq!(scale.khz, 48.0 * SPACE_ABOVE);
    assert!((scale.seconds - 200_000.0 / 44_100.0).abs() < 0.1);
    // Back to the file from before.
    press(&mut window, Key::Escape);
    assert!(shows(window.state(), "a.flac"));

    // Two dropped files are compared, without the dialog.
    app(&mut window).add(vec![b.clone(), a.clone()]);
    wait_until(&mut window, "compared", |app| {
        compares(app, ["b.flac", "a.flac"])
    });
    // A single one ends that.
    app(&mut window).add(vec![b]);
    wait_until(&mut window, "drawn", |app| shows(app, "b.flac"));
}

#[test]
fn the_window_and_the_picture_are_named_after_the_files() {
    let dir = files();
    let mut window = start(Vec::new());
    window.run_steps(2);
    assert_eq!(window.state().title, "spekrust");
    assert!(!window.state().can_save(), "nothing to save");
    let [good, cut] = ["good.flac", "cut.flac"].map(|name| dir.path().join(name));
    app(&mut window).add(vec![good.clone()]);
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));
    assert_eq!(window.state().title, "good.flac – spekrust");
    assert_eq!(window.state().picture_name(), "good.png");
    assert!(window.state().can_save());
    // Below the toolbar, and inside the window.
    let content = window.state().content;
    assert!(content.top() > 25.0 && content.bottom() <= 700.0 && content.width() > 900.0);
    app(&mut window).add(vec![good, cut]);
    wait_until(&mut window, "drawn", |app| {
        compares(app, ["good.flac", "cut.flac"])
    });
    assert_eq!(window.state().title, "good.flac and cut.flac – spekrust");
    assert_eq!(window.state().picture_name(), "good vs cut.png");
}

#[test]
fn more_than_two_files_are_a_list() {
    let dir = files();
    let paths = ["good.flac", "cut.flac", "text.flac"].map(|name| dir.path().join(name));
    let mut window = start(paths.to_vec());
    wait_until(&mut window, "listed", |app| {
        app.folder.as_ref().is_some_and(|f| f.rows.len() == 3)
    });
    assert!(folder_is_open(window.state()));
}

#[test]
fn subfolders_are_only_checked_when_asked_for() {
    let dir = files();
    let inside = dir.path().join("inside");
    std::fs::create_dir(&inside).unwrap();
    std::fs::copy(dir.path().join("good.flac"), inside.join("deep.flac")).unwrap();
    let mut window = start(vec![dir.path().to_path_buf()]);
    let checked = |app: &App, count| {
        let done = |f: &Folder| f.scan.is_none() && f.rows.len() == count;
        app.folder.as_ref().is_some_and(done)
    };
    wait_until(&mut window, "checked", |app| checked(app, 3));
    // If it were checked again, it would fail now.
    let good = dir.path().join("good.flac");
    std::fs::write(&good, "no music").unwrap();
    click(&mut window, "Include subfolders");
    wait_until(&mut window, "checked", |app| checked(app, 4));
    let folder = window.state().folder.as_ref().unwrap();
    let report = |name| {
        let row = folder.rows.iter().find(|row| row.name == name);
        row.unwrap().report().is_some()
    };
    assert!(report("deep.flac") && report("good.flac"));
    assert!(!report("text.flac"));
    click(&mut window, "Include subfolders");
    wait_until(&mut window, "checked", |app| checked(app, 3));
}

#[test]
fn an_empty_folder_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut window = start(vec![dir.path().to_path_buf()]);
    wait_until(&mut window, "searched", |app| {
        app.folder.as_ref().is_some_and(|f| f.scan.is_none())
    });
    assert!(window.query_by_label_contains("No music files").is_some());
}

#[test]
fn the_help_opens_and_closes_with_mouse_and_keys() {
    let mut window = start(Vec::new());
    window.run_steps(2);
    click(&mut window, "Help (F1)");
    assert!(window.query_by_label(Verdict::Lossy.meaning()).is_some());
    click(&mut window, "Close");
    assert!(!help_is_open(window.state()));
    for close in [Key::Escape, Key::Enter, Key::F1] {
        press(&mut window, Key::F1);
        assert!(window.query_by_label("Close").is_some());
        press(&mut window, close);
        assert!(window.query_by_label("Close").is_none(), "{close:?}");
    }
}

/// Presses Escape, or holds it if it is down already. Whether the app wants to quit then.
fn escape_quits(window: &mut Window) -> bool {
    window.key_down(Key::Escape);
    window.step();
    let mut views = window.output().viewport_output.values();
    views.any(|view| view.commands.contains(&egui::ViewportCommand::Close))
}

#[test]
fn escape_quits_when_nothing_is_left_to_close() {
    let mut window = start(Vec::new());
    press(&mut window, Key::F1);
    assert!(!escape_quits(&mut window));
    assert!(!help_is_open(window.state()));
    assert!(!escape_quits(&mut window), "still held down");
    window.key_up(Key::Escape);
    window.run_steps(2);

    // A picture is being saved.
    let (_sender, result) = channel();
    app(&mut window).saving = Some(result);
    assert!(!escape_quits(&mut window));
    window.key_up(Key::Escape);
    window.run_steps(2);
    app(&mut window).saving = None;
    assert!(escape_quits(&mut window));
}

#[test]
fn enter_on_the_help_button_opens_the_help() {
    let mut window = start(Vec::new());
    window.run_steps(3);
    window.get_by_label("Help (F1)").focus();
    window.run_steps(3);
    window.key_press(Key::Enter);
    window.run_steps(3);
    assert!(help_is_open(window.state()));
    window.key_press(Key::Enter);
    window.run_steps(3);
    assert!(!help_is_open(window.state()));
}

#[test]
fn the_graphs_are_never_stretched_upwards() {
    for (width, height) in [
        (624.0, 260.0),
        (1084.0, 600.0),
        (1084.0, 2000.0),
        (624.0, 1300.0),
        (1900.0, 850.0),
        (2540.0, 500.0),
    ] {
        let (beside, picture, curve) = arrange(vec2(width, height), 3.0);
        let size = format!("{width} x {height}: {picture} {curve}");
        assert!(picture.y - 16.0 <= (picture.x - 108.0) * 0.57, "{size}");
        assert!(
            curve.y < curve.x && picture.y >= 80.0 && curve.y >= 60.0,
            "{size}"
        );
        // Everything fits.
        assert_eq!(beside, width > 3.0 * height);
        let (wide, high) = if beside {
            (picture.x + curve.x, picture.y.max(curve.y))
        } else {
            (picture.x.max(curve.x), picture.y + curve.y)
        };
        assert!(wide <= width && high <= height, "{size}");
    }
}

#[test]
fn the_values_under_the_mouse_are_from_the_right_place() {
    // The highest frequency comes first.
    let picture = Spectrogram {
        width: 2,
        height: 2,
        seconds: 10.0,
        sample_rate: 40_000,
        levels: vec![1, 2, 3, 4],
    };
    let drawn = paint(&Context::default(), picture);
    for (seconds, khz, level) in [
        (1.0, 19.0, Some(1)),
        (9.0, 19.0, Some(2)),
        (1.0, 1.0, Some(3)),
        (9.0, 1.0, Some(4)),
        (10.5, 1.0, None),
        (1.0, 20.5, None),
    ] {
        assert_eq!(level_at(&drawn, seconds, khz), level, "{seconds} s, {khz}");
    }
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
    let dir = files();
    let mut window = start(Vec::new());
    window.run_steps(3);
    assert!(window.query_by_label(VERSION).is_some());
    app(&mut window).add(vec![dir.path().join("good.flac")]);
    wait_until(&mut window, "drawn", |app| shows(app, "good.flac"));
    assert!(window.query_by_label(VERSION).is_some());
}

#[test]
fn the_font_has_the_icons() {
    let mut window = start(Vec::new());
    window.run_steps(2);
    let font = FontId::new(20.0, FontFamily::Name(ICONS.into()));
    for icon in [
        icon::FILE_AUDIO,
        icon::SQUARE_SPLIT_HORIZONTAL,
        icon::FOLDER_OPEN,
        icon::FLOPPY_DISK,
        icon::CARET_LEFT,
        icon::CARET_RIGHT,
        icon::QUESTION,
    ] {
        assert!(window.ctx.fonts_mut(|f| f.has_glyphs(&font, icon)));
    }
}

#[test]
fn the_icons_tell_their_names() {
    let mut window = start(Vec::new());
    window.run_steps(2);
    for name in [
        "Open a file…",
        "Compare two files…",
        "Check a folder…",
        "Save as a picture… (Ctrl+S)",
        "Help (F1)",
    ] {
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
fn the_empty_window_says_what_the_app_does() {
    let mut window = start(Vec::new());
    window.run_steps(3);
    assert!(window.query_by_label_contains(PURPOSE).is_some());
}
