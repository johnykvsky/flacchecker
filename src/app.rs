//! The window. Checking and drawing the spectrogram happen on other threads.

mod folder;
mod graphs;
#[cfg(test)]
mod tests;

use crate::save;
use crate::state::{State as Remembered, Stored, WindowSize};
use crate::theme::System;
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, Context, FontData, FontDefinitions, FontFamily,
    FontId, Grid, Id, Key, Layout, Modal, Modifiers, Panel, Rect, RichText, ScrollArea, Sense,
    ThemePreference, Ui, vec2,
};
use egui_phosphor::regular as icon;
use folder::{Action, Folder};
use graphs::{
    Drawn, Scale, curve_colors, highest_curve, highest_picture, paint, show_curves, show_picture,
    show_values,
};
use spekrust::analysis::{self, Channel, Measurements, Spectrogram};
use spekrust::scan::{self, Event};
use spekrust::source::EXTENSIONS;
use spekrust::spectrum::{self, Edge};
use spekrust::verdict::{Report, Verdict, format_name, time};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

/// The font family of the icons.
const ICONS: &str = "icons";
const PICTURE: [usize; 2] = [900, 512];
/// Points of the spectrum curve.
const CURVE: usize = 600;
const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const PURPOSE: &str = "Finds fake lossless music files and measures their dynamics.";
/// The columns that need an explanation.
const COLUMN_HELP: [(&str, &str); 3] = [
    (
        "Cutoff",
        "Where the sound suddenly ends. Lossy files often stop early.",
    ),
    ("DR", "Dynamic range. Higher means less compressed."),
    ("Loudness", "Average loudness. Closer to 0 is louder."),
];

#[derive(Clone)]
enum State {
    Waiting,
    Checked(Box<Report>),
    Failed(String),
}

impl From<Result<Box<Report>, String>> for State {
    fn from(result: Result<Box<Report>, String>) -> Self {
        match result {
            Ok(report) => Self::Checked(report),
            Err(problem) => Self::Failed(problem),
        }
    }
}

#[derive(Clone)]
struct Row {
    path: PathBuf,
    name: String,
    state: State,
}

impl Row {
    fn new(path: PathBuf) -> Self {
        let name = path.file_name().unwrap_or(path.as_os_str());
        Self {
            name: name.to_string_lossy().into_owned(),
            path,
            state: State::Waiting,
        }
    }

    fn report(&self) -> Option<&Report> {
        match &self.state {
            State::Checked(report) => Some(report),
            _ => None,
        }
    }
}

/// A check in progress. Dropping it stops the threads.
struct Scan {
    events: Receiver<Event>,
    cancel: Arc<AtomicBool>,
}

impl Scan {
    fn start(ctx: &Context, paths: Vec<PathBuf>, deep: bool, known: HashSet<PathBuf>) -> Self {
        let (sender, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, stop) = (ctx.clone(), cancel.clone());
        std::thread::spawn(move || {
            scan::run(&paths, deep, &known, &stop, |event| {
                let _ = sender.send(event);
                ctx.request_repaint_after(Duration::from_millis(60));
            });
            drop(sender);
            ctx.request_repaint();
        });
        Self { events, cancel }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct Loading {
    result: Receiver<Result<Spectrogram, String>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Loading {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Picture {
    Loading(Loading),
    Ready(Drawn),
    Failed(String),
}

/// Starts to draw a picture.
fn draw(ctx: &Context, path: &Path, side: Channel) -> Picture {
    let (sender, result) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let (ctx, stop) = (ctx.clone(), cancel.clone());
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let picture = analysis::spectrogram(&path, PICTURE[0], PICTURE[1], side, &stop);
        let _ = sender.send(picture);
        ctx.request_repaint();
    });
    Picture::Loading(Loading { result, cancel })
}

/// A file on the screen. The picture does not wait for the check.
struct View {
    row: Row,
    check: Option<Scan>,
    picture: Picture,
    channel: Channel,
    /// Empty until the file is checked.
    curve: Vec<f32>,
    cutoff: Option<f32>,
}

impl View {
    fn new(ctx: &Context, mut row: Row, channel: Channel) -> Self {
        // One from a folder may be checked already.
        let check = row.report().is_none().then(|| {
            row.state = State::Waiting;
            Scan::start(ctx, vec![row.path.clone()], false, HashSet::new())
        });
        let mut view = Self {
            picture: draw(ctx, &row.path, channel),
            row,
            check,
            channel,
            curve: Vec::new(),
            cutoff: None,
        };
        view.update_curve();
        view
    }

    fn set_channel(&mut self, ctx: &Context, channel: Channel) {
        self.channel = channel;
        self.picture = draw(ctx, &self.row.path, channel);
        self.update_curve();
    }

    fn update_curve(&mut self) {
        if let Some(report) = self.row.report() {
            let m = &report.measured;
            let (spectrum, edge) = match self.channel {
                Channel::Both => (&m.spectrum, m.edge),
                Channel::Left => (&m.sides[0].0, m.sides[0].1),
                Channel::Right => (&m.sides[1].0, m.sides[1].1),
            };
            self.curve = spectrum::shrink(spectrum, CURVE);
            self.cutoff = clear_edge(edge);
        }
    }

    fn receive(&mut self, ctx: &Context) {
        while let Some(check) = &self.check {
            match check.events.try_recv() {
                Ok(Event::Checked(_, result)) => {
                    self.row.state = State::from(result);
                    self.update_curve();
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.check = None;
                    if matches!(self.row.state, State::Waiting) {
                        self.row.state = State::Failed("the check stopped".into());
                    }
                }
            }
        }
        if let Picture::Loading(loading) = &self.picture {
            self.picture = match loading.result.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(picture)) => Picture::Ready(paint(ctx, picture)),
                Ok(Err(problem)) => Picture::Failed(problem),
                Err(TryRecvError::Disconnected) => {
                    Picture::Failed("the spectrogram could not be drawn".into())
                }
            };
        }
    }
}

enum Dialog {
    Help,
    /// Asks for two files to compare.
    Choose([Option<PathBuf>; 2]),
    Folder,
}

/// What a file dialog was opened for.
enum Purpose {
    File,
    /// One of the two files to compare.
    Slot(usize),
    Folder,
}

struct Picking {
    result: Receiver<Option<PathBuf>>,
    purpose: Purpose,
}

/// What to do with files from the command line or dropped on the window.
enum Given {
    One(PathBuf),
    Two([PathBuf; 2]),
    Many(Vec<PathBuf>),
}

pub struct App {
    ctx: Context,
    system: Option<System>,
    view: Option<View>,
    /// Shown instead of `view`.
    pair: Option<[View; 2]>,
    folder: Option<Folder>,
    /// The row in `folder` that `view` came from.
    place: Option<usize>,
    channel: Channel,
    dialog: Option<Dialog>,
    given: Option<Receiver<Given>>,
    picking: Option<Picking>,
    message: Option<String>,
    /// A picture on its way into a file: the path, or nothing if cancelled.
    saving: Option<Receiver<Result<Option<PathBuf>, String>>>,
    saved: Option<String>,
    /// Where the results are in the window, for saving them as a picture.
    content: Rect,
    title: String,
    window: WindowSize,
    state: Option<Stored<Remembered>>,
}

impl App {
    pub fn new(
        ctx: &Context,
        paths: Vec<PathBuf>,
        system: Option<System>,
        state: Option<Stored<Remembered>>,
    ) -> Self {
        ctx.set_fonts(fonts());
        let mut app = Self {
            ctx: ctx.clone(),
            system,
            view: None,
            pair: None,
            folder: None,
            place: None,
            channel: Channel::Both,
            dialog: None,
            given: None,
            picking: None,
            message: None,
            saving: None,
            saved: None,
            content: Rect::NOTHING,
            title: String::new(),
            window: state
                .as_ref()
                .map_or_else(WindowSize::default, |s| s.value.window),
            state,
        };
        app.add(paths);
        app
    }

    /// One file is shown, two are compared, anything else is a folder.
    fn add(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let (sender, given) = channel();
        let ctx = self.ctx.clone();
        // A slow disk must not stop the window.
        std::thread::spawn(move || {
            let folder = paths.iter().any(|path| path.is_dir());
            let _ = sender.send(match <[PathBuf; 2]>::try_from(paths) {
                Ok(two) if !folder && two[0] != two[1] => Given::Two(two),
                Ok(two) => Given::Many(two.into()),
                Err(mut paths) if !folder && paths.len() == 1 => Given::One(paths.remove(0)),
                Err(paths) => Given::Many(paths),
            });
            ctx.request_repaint();
        });
        self.given = Some(given);
    }

    fn open(&mut self, row: Row) {
        self.message = None;
        self.saved = None;
        self.dialog = None;
        self.pair = None;
        self.place = None;
        // First stop the old one: it reads the disk.
        self.view = None;
        self.view = Some(View::new(&self.ctx, row, self.channel));
    }

    fn open_from_folder(&mut self, row: usize) {
        if let Some(folder) = &mut self.folder {
            let file = folder.go_to(row);
            self.open(file);
            self.place = Some(row);
        }
    }

    /// The files before and after the one on the screen, if it is from a folder.
    fn neighbours(&self) -> [Option<usize>; 2] {
        match (&self.pair, &self.folder, self.place) {
            (None, Some(folder), Some(place)) => folder.neighbours(place),
            _ => [None, None],
        }
    }

    fn set_channel(&mut self, channel: Channel) {
        if self.channel == channel {
            return;
        }
        self.channel = channel;
        for view in self.view.iter_mut().chain(self.pair.iter_mut().flatten()) {
            view.set_channel(&self.ctx, channel);
        }
    }

    fn compare(&mut self, rows: [Row; 2]) {
        self.message = None;
        self.saved = None;
        self.dialog = None;
        self.pair = None;
        self.pair = Some(rows.map(|row| View::new(&self.ctx, row, self.channel)));
    }

    fn close_pair(&mut self) {
        if let Some([first, _]) = self.pair.take()
            && self.view.is_none()
        {
            self.view = Some(first);
        }
    }

    fn check_folder(&mut self, paths: Vec<PathBuf>) {
        self.folder = None;
        self.place = None;
        self.folder = Some(Folder::new(&self.ctx, paths));
        self.show(Dialog::Folder);
    }

    /// The same folder with the folders inside, or without. Keeps what is checked already.
    fn include_subfolders(&mut self, deep: bool) {
        if let Some(mut old) = self.folder.take() {
            old.stop();
            self.place = None;
            self.folder = Some(old.again(&self.ctx, deep));
            self.ctx.request_repaint();
        }
    }

    fn show(&mut self, dialog: Dialog) {
        self.dialog = Some(dialog);
        // Dialogs are drawn before the toolbar, so it appears in the next frame.
        self.ctx.request_repaint();
    }

    fn pick(&mut self, purpose: Purpose) {
        let folder = matches!(purpose, Purpose::Folder);
        let (sender, result) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let picked = if folder {
                rfd::FileDialog::new().pick_folder()
            } else {
                // Some dialogs tell apart upper and lower case.
                let upper = EXTENSIONS.map(str::to_uppercase);
                let both = upper.iter().map(String::as_str).chain(EXTENSIONS);
                let both: Vec<_> = both.collect();
                let dialog = rfd::FileDialog::new().add_filter("Music", &both);
                dialog.pick_file()
            };
            let _ = sender.send(picked);
            ctx.request_repaint();
        });
        self.picking = Some(Picking { result, purpose });
    }

    fn receive(&mut self) {
        if let Some(picking) = &self.picking {
            match picking.result.try_recv() {
                Ok(path) => {
                    let purpose = self.picking.take().map(|picking| picking.purpose);
                    if let (Some(purpose), Some(path)) = (purpose, path) {
                        self.picked(purpose, path);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.picking = None;
                    self.message = Some("The file dialog could not be opened.".into());
                }
            }
        }
        if let Some(given) = &self.given {
            match given.try_recv() {
                Ok(Given::One(path)) => self.open(Row::new(path)),
                Ok(Given::Two(paths)) => self.compare(paths.map(Row::new)),
                Ok(Given::Many(paths)) => self.check_folder(paths),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.given = None,
            }
        }
        for view in self.view.iter_mut().chain(self.pair.iter_mut().flatten()) {
            view.receive(&self.ctx);
        }
        if let Some(folder) = &mut self.folder {
            folder.receive();
        }
        if let Some(saving) = &self.saving {
            let result = match saving.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(result) => result,
                Err(TryRecvError::Disconnected) => Err("The picture could not be saved.".into()),
            };
            self.saving = None;
            match result {
                Ok(path) => self.saved = path.map(|path| format!("Saved as {}", path.display())),
                Err(problem) => self.message = Some(problem),
            }
        }
    }

    /// The files on the screen.
    fn views(&self) -> &[View] {
        match (&self.pair, &self.view) {
            (Some(pair), _) => pair,
            (None, Some(view)) => std::slice::from_ref(view),
            (None, None) => &[],
        }
    }

    /// Everything is drawn, and nothing is being saved.
    fn can_save(&self) -> bool {
        let views = self.views();
        let done = |view: &View| view.check.is_none() && matches!(view.picture, Picture::Ready(_));
        self.saving.is_none() && !views.is_empty() && views.iter().all(done)
    }

    /// Below everything: the file before on the left, the one after on the right.
    fn neighbour_bar(&mut self, ui: &mut Ui) {
        let Some(folder) = &self.folder else {
            return;
        };
        let mut open = None;
        let width = (ui.available_width() - 16.0) / 2.0;
        ui.columns(2, |sides| {
            let layouts = [
                Layout::left_to_right(Align::Center),
                Layout::right_to_left(Align::Center),
            ];
            let parts = sides.iter_mut().zip(layouts).zip(self.neighbours());
            for (i, ((ui, layout), row)) in parts.enumerate() {
                let Some(row) = row else {
                    continue;
                };
                ui.with_layout(layout, |ui| {
                    let file = &folder.rows[row];
                    let (mark, what) = [
                        (icon::CARET_LEFT, "Previous file"),
                        (icon::CARET_RIGHT, "Next file"),
                    ][i];
                    let font = FontId::new(14.0, FontFamily::Name(ICONS.into()));
                    let mark = RichText::new(mark).font(font);
                    let name = RichText::new(&file.name);
                    let button = if i == 0 {
                        Button::new((mark, name))
                    } else {
                        Button::new((name, mark))
                    };
                    ui.set_max_width(width);
                    let button = ui.add(button.truncate().frame_when_inactive(false));
                    if button
                        .accessible_name(what)
                        .on_hover_text(format!("{what}: {}", file.path.display()))
                        .clicked()
                    {
                        open = Some(row);
                    }
                });
            }
        });
        if let Some(row) = open {
            self.open_from_folder(row);
        }
    }

    fn picture_name(&self) -> String {
        let stem = |view: &View| {
            let path = &view.row.path;
            let stem = path.file_stem().unwrap_or(path.as_os_str());
            stem.to_string_lossy().into_owned()
        };
        let names: Vec<_> = self.views().iter().map(stem).collect();
        format!("{}.png", names.join(" vs "))
    }

    fn save_picture(&mut self) {
        self.message = None;
        self.saved = None;
        let (sender, result) = channel();
        let (area, scale, name) = (
            self.content,
            self.ctx.pixels_per_point(),
            self.picture_name(),
        );
        let ctx = self.ctx.clone();
        // Called when this frame is on the screen, before the file dialog.
        let taken = egui::ScreenshotCallback::new(move |image| {
            std::thread::spawn(move || {
                let file = save::png(&save::crop(&image, area, scale));
                let result = match file {
                    Err(e) => Err(format!("Cannot make a picture: {e}")),
                    Ok(file) => rfd::FileDialog::new()
                        .set_title("Save as a picture")
                        .add_filter("PNG picture", &["png"])
                        .set_file_name(name)
                        .save_file()
                        .map(|path| save::write(&path, &file))
                        .transpose(),
                };
                let _ = sender.send(result);
                ctx.request_repaint();
            });
        });
        self.ctx
            .send_viewport_cmd(egui::ViewportCommand::Screenshot(taken));
        self.saving = Some(result);
    }

    /// The window is named after its files, to tell several apart.
    fn update_title(&mut self) {
        let names = self.views().iter().map(|view| view.row.name.as_str());
        let mut parts = names.collect::<Vec<_>>().join(" and ");
        if !parts.is_empty() {
            parts.push_str(" – ");
        }
        let title = parts + "spekrust";
        if self.title != title {
            self.ctx
                .send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn picked(&mut self, purpose: Purpose, path: PathBuf) {
        match purpose {
            Purpose::File => self.open(Row::new(path)),
            Purpose::Folder => self.check_folder(vec![path]),
            // The dialog may be closed by now.
            Purpose::Slot(slot) => {
                if let Some(Dialog::Choose(chosen)) = &mut self.dialog {
                    chosen[slot] = Some(path);
                }
            }
        }
    }

    fn compare_clicked(&mut self) {
        if self.pair.is_some() {
            self.close_pair();
        } else {
            // Most likely one of the two is the file on the screen.
            let shown = self.view.as_ref().map(|view| view.row.path.clone());
            self.show(Dialog::Choose([shown, None]));
        }
    }

    fn show_dialog(&mut self, ctx: &Context) {
        match &self.dialog {
            None => {}
            Some(Dialog::Help) => self.help(ctx),
            Some(Dialog::Choose(chosen)) => self.choose(ctx, chosen.clone()),
            Some(Dialog::Folder) => {
                match folder::dialog(ctx, &mut self.folder, self.picking.is_none()) {
                    None => {}
                    Some(Action::Pick) => self.pick(Purpose::Folder),
                    Some(Action::Deep(deep)) => self.include_subfolders(deep),
                    Some(Action::Open(row)) => self.open_from_folder(row),
                    Some(Action::Compare(rows)) => self.compare(rows),
                    Some(Action::Close) => self.dialog = None,
                }
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        // The row starts as high as the icon buttons, so that all is centred in it.
        ui.spacing_mut().interact_size.y = 28.0;
        ui.horizontal(|ui| {
            // The right side first: the rest gets the space that is left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, true, false, icon::QUESTION, "Help (F1)") {
                    self.show(Dialog::Help);
                }
                ui.weak(VERSION);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.toolbar_left(ui);
                });
            });
        });
    }

    fn help(&mut self, ctx: &Context) {
        let modal = Modal::new(Id::unique("help")).show(ctx, |ui| {
            ui.set_max_width(540.0);
            ui.heading("spekrust");
            ui.label(PURPOSE);
            ui.label("Reads FLAC, WavPack, APE, ALAC, WAV, AIFF, MP3, AAC and Ogg Vorbis.");
            ui.label("Files are only read, never changed.");
            ui.add_space(8.0);
            Grid::new("explained").num_columns(2).show(ui, |ui| {
                for verdict in Verdict::ALL {
                    ui.colored_label(verdict_color(ui, verdict), verdict.name());
                    ui.label(verdict.meaning());
                    ui.end_row();
                }
                ui.end_row();
                for (column, meaning) in COLUMN_HELP {
                    ui.strong(column);
                    ui.label(meaning);
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            ui.label(
                "In a folder, click a column title to sort. Ctrl+click selects a second file to compare.",
            );
            ui.label("With a file from a folder open, the arrow keys go to the next one.");
            ui.label("Escape closes a dialog or a comparison. If there is none, it quits.");
            ui.add_space(8.0);
            let close = ui
                .with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.add(Button::new("Close").selected(true))
                })
                .inner;
            close.clicked()
                || ui.input_mut(|i| {
                    i.consume_key(Modifiers::NONE, Key::Enter)
                        || i.consume_key(Modifiers::NONE, Key::F1)
                })
        });
        if modal.inner || modal.should_close() {
            self.dialog = None;
        }
    }

    fn choose(&mut self, ctx: &Context, chosen: [Option<PathBuf>; 2]) {
        let can_pick = self.picking.is_none();
        let same = chosen[0].is_some() && chosen[0] == chosen[1];
        let ready = !same && chosen.iter().all(Option::is_some);
        let mut pick = None;
        let modal = Modal::new(Id::unique("choose")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading("Compare two files");
            ui.add_space(8.0);
            let titles = ["Select first file…", "Select second file…"];
            for (slot, title) in titles.into_iter().enumerate() {
                ui.horizontal(|ui| {
                    let button = Button::new(title).min_size(vec2(140.0, 26.0));
                    if ui.add_enabled(can_pick, button).clicked() {
                        pick = Some(slot);
                    }
                    if let Some(path) = &chosen[slot] {
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        let name = RichText::new(name.to_string_lossy()).strong();
                        ui.add(egui::Label::new(name).truncate())
                            .on_hover_text(path.display().to_string());
                    } else {
                        ui.weak("No file selected");
                    }
                });
            }
            // Always there, so that the dialog keeps its size.
            let problem = if same {
                "This is twice the same file."
            } else {
                ""
            };
            ui.colored_label(ui.visuals().warn_fg_color, problem);
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                let compare = ui.add_enabled(ready, Button::new("Compare").selected(ready));
                let cancel = ui.button("Cancel");
                // On a button that has the focus, Enter presses that one.
                let enter = ready
                    && ui.memory(|m| m.focused().is_none())
                    && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                (compare.clicked() || enter, cancel.clicked())
            })
            .inner
        });
        if let Some(slot) = pick {
            self.pick(Purpose::Slot(slot));
        }
        let (compare, cancel) = modal.inner;
        if let (true, [Some(a), Some(b)]) = (compare, chosen) {
            self.compare([Row::new(a), Row::new(b)]);
        } else if cancel || modal.should_close() {
            self.dialog = None;
        }
    }

    fn toolbar_left(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let can_pick = self.picking.is_none();
        if icon_button(ui, can_pick, false, icon::FILE_AUDIO, "Open a file…") {
            self.pick(Purpose::File);
        }
        let comparing = self.pair.is_some();
        let name = if comparing {
            "Stop comparing (Esc)"
        } else {
            "Compare two files…"
        };
        if icon_button(ui, true, comparing, icon::SQUARE_SPLIT_HORIZONTAL, name) {
            self.compare_clicked();
        }
        if icon_button(ui, true, false, icon::FOLDER_OPEN, "Check a folder…") {
            self.show(Dialog::Folder);
        }
        let can_save = self.can_save();
        if icon_button(
            ui,
            can_save,
            false,
            icon::FLOPPY_DISK,
            "Save as a picture… (Ctrl+S)",
        ) {
            self.save_picture();
        }
        // With one channel there is nothing to choose.
        let stereo = |view: &View| view.row.report().is_some_and(|r| r.measured.channels > 1);
        if self.views().iter().any(stereo) {
            ui.add_space(6.0);
            for (channel, name) in [
                (Channel::Both, "Both channels"),
                (Channel::Left, "Left"),
                (Channel::Right, "Right"),
            ] {
                if ui.selectable_label(self.channel == channel, name).clicked() {
                    self.set_channel(channel);
                }
            }
        }
        // The check goes on when its dialog is closed.
        if let Some(folder) = &self.folder
            && folder.scan.is_some()
        {
            ui.add_space(6.0);
            folder.progress(ui);
        }
        if let Some(message) = &self.message {
            let text = RichText::new(message).color(ui.visuals().warn_fg_color);
            ui.add(egui::Label::new(text).truncate());
        } else if let Some(saved) = &self.saved {
            ui.add(egui::Label::new(saved).truncate());
        }
    }
}

impl eframe::App for App {
    /// Also called while the window is hidden. Nothing may be drawn here.
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if let Some(system) = &self.system {
            let theme = system.theme().unwrap_or(egui::Theme::Dark);
            ctx.set_theme(ThemePreference::from(theme));
        }
        self.receive();
        self.update_title();
        let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        self.add(dropped.iter().map(|f| f.path().to_path_buf()).collect());
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.window.remember(ui.ctx());
        // Before the rest: the key that opens it must not close it in the same frame.
        if self.dialog.is_some() {
            self.show_dialog(ui.ctx());
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            self.show(Dialog::Help);
        } else if self.can_save() && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            self.save_picture();
        } else if self.pair.is_some()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.close_pair();
        } else if self.saving.is_none() && ui.input(|i| newly_pressed(i, Key::Escape)) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        } else if !ui.ctx().egui_wants_keyboard_input() {
            // As in the table, and as the names are placed at the bottom.
            let keys = [
                [Key::ArrowLeft, Key::ArrowUp],
                [Key::ArrowRight, Key::ArrowDown],
            ];
            for (row, keys) in self.neighbours().into_iter().zip(keys) {
                let mut pressed = |key| ui.input_mut(|i| i.consume_key(Modifiers::NONE, key));
                if let (Some(row), true) = (row, keys.into_iter().any(&mut pressed)) {
                    self.open_from_folder(row);
                    break;
                }
            }
        }
        Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        if self.neighbours() != [None, None] {
            Panel::bottom("neighbours").show(ui, |ui| self.neighbour_bar(ui));
        }
        CentralPanel::default().show(ui, |ui| {
            if self.pair.is_none() && self.view.is_none() {
                let text = format!(
                    "{PURPOSE}\n\n\
                     Drop a file here, two files to compare them, or a folder.\n\
                     Or use the buttons above."
                );
                ui.centered_and_justified(|ui| ui.label(text));
                return;
            }
            let shown = ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                match (&self.pair, &self.view) {
                    (Some(pair), _) => show_pair(ui, pair),
                    (None, Some(view)) => show_single(ui, view),
                    (None, None) => {}
                }
            });
            // Without the empty space below, which a high window has.
            let seen = shown.inner_rect;
            let end = (seen.top() + shown.content_size.y).min(seen.bottom());
            self.content = seen.with_max_y(end).expand2(vec2(8.0, 6.0));
        });
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        let window = self.window;
        if let Some(state) = &mut self.state
            && state.value.window != window
            && let Err(problem) = state.change(|state| state.window = window)
        {
            eprintln!("Cannot remember the window size: {problem}");
        }
    }
}

/// Not true for a key that is held down: closing a dialog must not go on to quit.
fn newly_pressed(input: &egui::InputState, wanted: Key) -> bool {
    input.events.iter().any(|event| {
        matches!(event, egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. }
            if *key == wanted && modifiers.is_none())
    })
}

/// Whether the curve is beside the picture and not below it, and the size of both.
fn arrange(size: egui::Vec2, gap: f32) -> (bool, egui::Vec2, egui::Vec2) {
    // Only a very wide and low window has more room beside it.
    if size.x > 3.0 * size.y {
        let picture = vec2((size.x * 0.6).floor(), size.y.max(80.0));
        let rest = size.x - picture.x - 2.0 * gap - 8.0;
        let picture = vec2(picture.x, picture.y.min(highest_picture(picture.x)));
        return (true, picture, vec2(rest, picture.y));
    }
    let high = (size.y - gap).max(160.0);
    let picture = (high * 0.62).floor().min(highest_picture(size.x));
    let curve = (high - picture).min(highest_curve(size.x));
    (false, vec2(size.x, picture), vec2(size.x, curve))
}

/// One file in the whole window.
fn show_single(ui: &mut Ui, view: &View) {
    let row = &view.row;
    ui.horizontal(|ui| {
        big_verdict(ui, row);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let name = egui::Label::new(RichText::new(&row.name).strong()).truncate();
            ui.add(name).on_hover_text(row.path.display().to_string());
        });
    });
    explain(ui, row);
    ui.add_space(4.0);
    facts(ui, row, None);
    ui.add_space(8.0);
    // The check says it already.
    if let (State::Failed(_), Picture::Failed(_)) = (&row.state, &view.picture) {
        return;
    }
    let views = std::slice::from_ref(view);
    let scale = Scale::of(views);
    let (beside, picture, curve) = arrange(ui.available_size(), ui.spacing().item_spacing.y);
    let graphs = |ui: &mut Ui| {
        let place = show_picture(ui, picture, view, &scale);
        show_values(ui, views, &[place], &scale);
        show_curves(ui, curve, views, &scale);
    };
    if beside {
        ui.horizontal_top(graphs);
    } else {
        graphs(ui);
    }
}

fn show_pair(ui: &mut Ui, pair: &[View; 2]) {
    let rows = pair.each_ref().map(|view| &view.row);
    let colors = curve_colors(ui);
    ui.columns(2, |columns| {
        for (i, ui) in columns.iter_mut().enumerate() {
            big_verdict(ui, rows[i]);
            ui.horizontal(|ui| {
                // The colour of its curve.
                let (line, _) = ui.allocate_exact_size(vec2(18.0, 3.0), Sense::hover());
                ui.painter().rect_filled(line, 1.0, colors[i]);
                let name = RichText::new(&rows[i].name).strong();
                ui.add(egui::Label::new(name).truncate())
                    .on_hover_text(rows[i].path.display().to_string());
            });
            // One line, so that the pictures stay side by side.
            let why = match &rows[i].state {
                State::Waiting => String::new(),
                State::Checked(report) => report.reasons.join("  "),
                State::Failed(problem) => problem.clone(),
            };
            ui.add(egui::Label::new(why).truncate());
            facts(ui, rows[i], Some(rows[1 - i]));
        }
    });
    ui.add_space(8.0);
    let scale = Scale::of(pair);
    let height = ui.available_height() - ui.spacing().item_spacing.y;
    let half = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
    let high = (height * 0.55).floor().max(80.0).min(highest_picture(half));
    let places = ui.columns(2, |columns| {
        let places = pair
            .iter()
            .zip(columns)
            .map(|(view, ui)| show_picture(ui, vec2(ui.available_width(), high), view, &scale));
        places.collect::<Vec<_>>()
    });
    show_values(ui, pair, &places, &scale);
    let width = ui.available_width();
    let rest = (height - high).max(80.0).min(highest_curve(width));
    show_curves(ui, vec2(width, rest), pair, &scale);
}

/// The reasons for the verdict.
fn explain(ui: &mut Ui, row: &Row) {
    match &row.state {
        // As high as most results, so that the picture does not jump.
        State::Waiting => {
            ui.label("");
            ui.label("");
        }
        State::Failed(problem) => {
            ui.label(format!("Cannot check {}: {problem}", row.path.display()));
        }
        State::Checked(report) => {
            for line in &report.reasons {
                ui.label(line);
            }
            if !report.notes.is_empty() {
                ui.weak(report.notes.join("  "));
            }
        }
    }
}

/// Which of the `cells` are clearly different. Small steps in DR and loudness say
/// nothing: any encoder makes them.
fn differences(a: &Measurements, b: &Measurements) -> [bool; 5] {
    let far = |a: Option<f32>, b: Option<f32>, least: f32| match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() >= least,
        (a, b) => a.is_some() != b.is_some(),
    };
    [
        format_name(a) != format_name(b),
        far(cutoff(a), cutoff(b), 500.0),
        far(a.dr, b.dr, 2.0),
        far(a.lufs, b.lufs, 1.5),
        (a.seconds - b.seconds).abs() >= 1.0,
    ]
}

/// The numbers from the list in one row. What `other` has different stands out.
fn facts(ui: &mut Ui, row: &Row, other: Option<&Row>) {
    let differs = match (row.report(), other.and_then(Row::report)) {
        (Some(a), Some(b)) => differences(&a.measured, &b.measured),
        _ => [false; 5],
    };
    let titles = ["", "Cutoff ", "DR ", "", ""];
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 18.0;
        if row.report().is_none() {
            ui.label("");
            return;
        }
        for (i, value) in cells(row).into_iter().enumerate() {
            let mut text = RichText::new(format!("{}{value}", titles[i]));
            if differs[i] {
                let behind = ui.visuals().widgets.inactive.bg_fill;
                text = text.strong().background_color(behind);
            }
            ui.label(text);
        }
    });
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let data = FontData::from_static(egui_phosphor::Variant::Regular.font_bytes());
    fonts.font_data.insert(ICONS.into(), Arc::new(data));
    let family = FontFamily::Name(ICONS.into());
    fonts.families.insert(family, vec![ICONS.into()]);
    fonts
}

/// The name is shown when the mouse rests on it, and read by screen readers.
fn icon_button(ui: &mut Ui, enabled: bool, on: bool, icon: &str, name: &str) -> bool {
    let font = FontId::new(20.0, FontFamily::Name(ICONS.into()));
    let button = Button::new(RichText::new(icon).font(font))
        .frame_when_inactive(on)
        .selected(on);
    ui.add_enabled(enabled, button)
        .accessible_name(name)
        .on_hover_text(name)
        .on_disabled_hover_text(name)
        .clicked()
}

fn big_verdict(ui: &mut Ui, row: &Row) {
    let (text, color) = verdict_text(ui, row, "Checking…");
    ui.label(RichText::new(text).color(color).size(24.0));
}

fn verdict_text(ui: &Ui, row: &Row, waiting: &'static str) -> (&'static str, Color32) {
    match &row.state {
        State::Waiting => (waiting, ui.visuals().weak_text_color()),
        // Yellow, as something to look at.
        State::Failed(_) => ("Not checked", verdict_color(ui, Verdict::Suspicious)),
        State::Checked(report) => (report.verdict.name(), verdict_color(ui, report.verdict)),
    }
}

fn verdict_color(ui: &Ui, verdict: Verdict) -> Color32 {
    let dark = ui.visuals().dark_mode;
    let pick = |on_dark, on_light| if dark { on_dark } else { on_light };
    match verdict {
        Verdict::Lossy | Verdict::Damaged | Verdict::FakeHiRes => pick(
            Color32::from_rgb(255, 120, 110),
            Color32::from_rgb(180, 30, 20),
        ),
        Verdict::Suspicious => pick(
            Color32::from_rgb(240, 190, 80),
            Color32::from_rgb(140, 90, 0),
        ),
        Verdict::Unclear | Verdict::LossyFormat => ui.visuals().text_color(),
        Verdict::Clean => pick(
            Color32::from_rgb(120, 210, 130),
            Color32::from_rgb(20, 115, 40),
        ),
    }
}

/// Everything after the name.
fn cells(row: &Row) -> [String; 5] {
    let Some(m) = row.report().map(|r| &r.measured) else {
        return Default::default();
    };
    let number = |x: Option<f32>, unit| x.map_or("–".into(), |x| format!("{x:.0}{unit}"));
    [
        format_name(m),
        cutoff(m).map_or("–".into(), |hz| format!("{:.1} kHz", hz / 1000.0)),
        number(m.dr.map(|dr| dr.max(0.0)), ""),
        number(m.lufs, " LUFS"),
        time(m.seconds),
    ]
}

/// Only if there is a real edge: every spectrum has a steepest place.
fn cutoff(m: &Measurements) -> Option<f32> {
    clear_edge(m.edge)
}

fn clear_edge(edge: Option<Edge>) -> Option<f32> {
    edge.filter(|e| e.drop_db >= 18.0).map(|e| e.hz)
}
