//! The window. Checking and drawing the spectrogram happen on other threads.

use crate::theme::System;
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ColorImage, Context, FontData, FontDefinitions,
    FontFamily, FontId, Grid, Id, Key, Layout, Modal, Modifiers, Panel, ProgressBar, Rect,
    RichText, ScrollArea, Sense, Stroke, TextureHandle, TextureOptions, ThemePreference, Ui, pos2,
    vec2,
};
use egui_extras::{Column, TableBuilder};
use egui_phosphor::regular as icon;
use spekrust::analysis::{self, Measurements, Spectrogram};
use spekrust::scan::{self, Event};
use spekrust::source::EXTENSIONS;
use spekrust::spectrum;
use spekrust::verdict::{Report, Verdict, format_name, time};
use std::cmp::Ordering as Order;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

#[cfg(test)]
mod tests;

/// The font family of the icons.
const ICONS: &str = "icons";
const PICTURE: [usize; 2] = [900, 512];
/// What the colours of the picture show, in dB. Below there is only rounding
/// noise, above nearly nothing.
const QUIET: f32 = -130.0;
const LOUD: f32 = -20.0;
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
const COLUMNS: [&str; 7] = [
    "Verdict", "File", "Format", "Cutoff", "DR", "Loudness", "Length",
];

enum State {
    Waiting,
    Checked(Box<Report>),
    Failed(String),
}

struct Row {
    path: PathBuf,
    name: String,
    state: State,
}

impl Row {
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
    None,
    Loading(Loading),
    /// With its length in seconds.
    Ready(TextureHandle, f64),
    Failed(String),
}

pub struct App {
    ctx: Context,
    system: Option<System>,
    rows: Vec<Row>,
    by_path: HashMap<PathBuf, usize>,
    /// Row numbers as shown.
    order: Vec<usize>,
    sort: (usize, bool),
    selected: Option<usize>,
    scroll_to_selected: bool,
    picture: Picture,
    curve: Vec<f32>,
    scan: Option<Scan>,
    /// Added while a check was running.
    queue: Vec<PathBuf>,
    picking: Option<Receiver<Option<Vec<PathBuf>>>>,
    message: Option<String>,
    help: bool,
}

impl App {
    pub fn new(ctx: &Context, paths: Vec<PathBuf>, system: Option<System>) -> Self {
        ctx.set_fonts(fonts());
        let mut app = Self {
            ctx: ctx.clone(),
            system,
            rows: Vec::new(),
            by_path: HashMap::new(),
            order: Vec::new(),
            sort: (0, true),
            selected: None,
            scroll_to_selected: false,
            picture: Picture::None,
            curve: Vec::new(),
            scan: None,
            queue: Vec::new(),
            picking: None,
            message: None,
            help: false,
        };
        app.add(paths);
        app
    }

    fn add(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.message = None;
        self.queue.extend(paths);
        self.start_scan();
    }

    fn start_scan(&mut self) {
        if self.scan.is_some() || self.queue.is_empty() {
            return;
        }
        let paths = std::mem::take(&mut self.queue);
        let (sender, events) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, stop) = (self.ctx.clone(), cancel.clone());
        std::thread::spawn(move || {
            scan::run(&paths, &stop, |event| {
                let _ = sender.send(event);
                ctx.request_repaint_after(Duration::from_millis(60));
            });
            drop(sender);
            ctx.request_repaint();
        });
        self.scan = Some(Scan { events, cancel });
    }

    fn pick(&mut self, folder: bool) {
        let (sender, receiver) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let picked = if folder {
                rfd::FileDialog::new().pick_folders()
            } else {
                // Some dialogs tell apart upper and lower case.
                let upper = EXTENSIONS.map(str::to_uppercase);
                let both = upper.iter().map(String::as_str).chain(EXTENSIONS);
                let both: Vec<_> = both.collect();
                let dialog = rfd::FileDialog::new().add_filter("Music", &both);
                dialog.pick_files()
            };
            let _ = sender.send(picked);
            ctx.request_repaint();
        });
        self.picking = Some(receiver);
    }

    fn receive(&mut self) {
        if let Some(picking) = &self.picking {
            match picking.try_recv() {
                Ok(paths) => {
                    self.picking = None;
                    self.add(paths.unwrap_or_default());
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.picking = None;
                    self.message = Some("The file dialog could not be opened.".into());
                }
            }
        }
        self.receive_scan();
        if let Picture::Loading(loading) = &self.picture {
            self.picture = match loading.result.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(Ok(picture)) => Picture::Ready(self.paint(&picture), picture.seconds),
                Ok(Err(problem)) => Picture::Failed(problem),
                Err(TryRecvError::Disconnected) => {
                    Picture::Failed("the spectrogram could not be drawn".into())
                }
            };
        }
    }

    fn receive_scan(&mut self) {
        let mut changed = false;
        while let Some(scan) = &self.scan {
            match scan.events.try_recv() {
                Ok(event) => {
                    changed = true;
                    self.handle(event);
                }
                Err(TryRecvError::Empty) => break,
                // The end, also if the thread crashed.
                Err(TryRecvError::Disconnected) => {
                    changed = true;
                    self.scan = None;
                    for row in &mut self.rows {
                        if matches!(row.state, State::Waiting) {
                            row.state = State::Failed("not checked".into());
                        }
                    }
                    self.start_scan();
                }
            }
        }
        if changed {
            self.sort_rows();
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Found(files) => {
                if files.is_empty() {
                    self.message = Some("No music files found there.".into());
                }
                for path in files {
                    if let Some(&row) = self.by_path.get(&path) {
                        self.rows[row].state = State::Waiting;
                        continue;
                    }
                    self.by_path.insert(path.clone(), self.rows.len());
                    let name = path.file_name().unwrap_or(path.as_os_str());
                    self.rows.push(Row {
                        name: name.to_string_lossy().into_owned(),
                        path,
                        state: State::Waiting,
                    });
                }
            }
            Event::Skipped(problem) => self.message = Some(problem),
            Event::Checked(path, result) => {
                let Some(&row) = self.by_path.get(&path) else {
                    return;
                };
                self.rows[row].state = match result {
                    Ok(report) => State::Checked(report),
                    Err(problem) => State::Failed(problem),
                };
                if self.selected == Some(row) {
                    self.select(row);
                }
            }
        }
    }

    fn sort_rows(&mut self) {
        let (column, ascending) = self.sort;
        self.order = (0..self.rows.len()).collect();
        let rows = &self.rows;
        self.order.sort_by(|&a, &b| {
            let (a, b) = (&rows[a], &rows[b]);
            let order = compare(a, b, column);
            let order = if ascending { order } else { order.reverse() };
            order.then_with(|| a.path.cmp(&b.path))
        });
    }

    fn select(&mut self, row: usize) {
        self.selected = Some(row);
        // First stop the old one: it reads the disk.
        self.picture = Picture::None;
        self.curve.clear();
        let Some(report) = self.rows[row].report() else {
            return;
        };
        self.curve = spectrum::shrink(&report.measured.spectrum, CURVE);
        let (sender, result) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (ctx, stop) = (self.ctx.clone(), cancel.clone());
        let path = self.rows[row].path.clone();
        std::thread::spawn(move || {
            let picture = analysis::spectrogram(&path, PICTURE[0], PICTURE[1], &stop);
            let _ = sender.send(picture);
            ctx.request_repaint();
        });
        self.picture = Picture::Loading(Loading { result, cancel });
    }

    fn paint(&self, picture: &Spectrogram) -> TextureHandle {
        let db = |level: u8| spectrum::FLOOR_DB * (1.0 - f32::from(level) / 255.0);
        let pixels = picture.levels.iter().map(|&l| heat(db(l))).collect();
        let image = ColorImage::new([picture.width, picture.height], pixels);
        self.ctx
            .load_texture("spectrogram", image, TextureOptions::LINEAR)
    }

    fn clear(&mut self) {
        self.scan = None;
        self.queue.clear();
        self.rows.clear();
        self.by_path.clear();
        self.order.clear();
        self.selected = None;
        self.picture = Picture::None;
        self.curve.clear();
        self.message = None;
    }

    fn stop(&mut self) {
        self.scan = None;
        self.queue.clear();
        for row in &mut self.rows {
            if matches!(row.state, State::Waiting) {
                row.state = State::Failed("not checked".into());
            }
        }
        self.sort_rows();
    }

    fn move_selection(&mut self, step: isize) {
        let now = self
            .selected
            .and_then(|s| self.order.iter().position(|&r| r == s));
        let next = match now {
            Some(at) => at.saturating_add_signed(step),
            None => 0,
        };
        if let Some(&row) = self.order.get(next.min(self.order.len().saturating_sub(1)))
            && self.selected != Some(row)
        {
            self.select(row);
            self.scroll_to_selected = true;
        }
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        // The row starts as high as the icon buttons, so that all is centred in it.
        ui.spacing_mut().interact_size.y = 28.0;
        ui.horizontal(|ui| {
            // The right side first: the rest gets the space that is left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icon_button(ui, true, icon::QUESTION, "Help (F1)") {
                    self.open_help();
                }
                ui.weak(VERSION);
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    self.toolbar_left(ui);
                });
            });
        });
    }

    fn open_help(&mut self) {
        self.help = true;
        // The dialog is drawn before the toolbar, so it appears in the next frame.
        self.ctx.request_repaint();
    }

    fn help(&mut self, ctx: &Context) {
        let modal = Modal::new(Id::unique("help")).show(ctx, |ui| {
            ui.set_max_width(540.0);
            ui.heading("Spekrust");
            ui.label(PURPOSE);
            ui.label("Reads FLAC, ALAC, WAV, AIFF, MP3, AAC and Ogg Vorbis.");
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
                "Click a column title to sort. The arrow and page keys move through the list.",
            );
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
            self.help = false;
        }
    }

    fn toolbar_left(&mut self, ui: &mut Ui) {
        let can_pick = self.picking.is_none();
        ui.spacing_mut().item_spacing.x = 4.0;
        if icon_button(ui, can_pick, icon::FOLDER_PLUS, "Add folder…") {
            self.pick(true);
        }
        if icon_button(ui, can_pick, icon::FILE_PLUS, "Add files…") {
            self.pick(false);
        }
        let some = !self.rows.is_empty();
        // Not a bin: that would look like deleting the files.
        if icon_button(ui, some, icon::BROOM, "Clear list") {
            self.clear();
        }
        if self.scan.is_some() {
            if icon_button(ui, true, icon::STOP, "Stop") {
                self.stop();
            }
            ui.add_space(6.0);
            let waiting = |r: &&Row| matches!(r.state, State::Waiting);
            let done = self.rows.len() - self.rows.iter().filter(waiting).count();
            let part = done as f32 / self.rows.len().max(1) as f32;
            let text = format!("{done} of {}", self.rows.len());
            ui.add(
                ProgressBar::new(part)
                    .desired_width(180.0)
                    .desired_height(18.0)
                    .text(text),
            );
        } else if some {
            ui.add_space(6.0);
            ui.add(egui::Label::new(self.summary()).truncate());
        }
        if let Some(message) = &self.message {
            let text = RichText::new(message).color(ui.visuals().warn_fg_color);
            ui.add(egui::Label::new(text).truncate());
        }
    }

    fn summary(&self) -> String {
        let mut counts: HashMap<Verdict, usize> = HashMap::new();
        for report in self.rows.iter().filter_map(Row::report) {
            *counts.entry(report.verdict).or_default() += 1;
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        counts.sort();
        let parts = counts.iter().map(|(v, n)| format!("{}: {n}", v.name()));
        parts.collect::<Vec<_>>().join("   ")
    }

    fn table(&mut self, ui: &mut Ui) {
        let mut clicked = None;
        let mut sort = None;
        let height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let mut table = TableBuilder::new(ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink(false)
            .column(Column::exact(130.0))
            .column(Column::remainder().at_least(150.0).clip(true))
            .column(Column::exact(150.0))
            .columns(Column::exact(80.0), 4);
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(at) = self
                .selected
                .and_then(|s| self.order.iter().position(|&r| r == s))
        {
            table = table.scroll_to_row(at, None);
        }
        table
            .header(height + 4.0, |mut header| {
                for (i, title) in COLUMNS.iter().enumerate() {
                    header.col(|ui| {
                        let text = RichText::new(*title).strong();
                        let button = ui.add(Button::new(text).frame_when_inactive(false));
                        if self.sort.0 == i {
                            sort_arrow(ui, button.rect.right_center(), self.sort.1);
                        }
                        if button.clicked() {
                            sort = Some(i);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(height, self.order.len(), |mut line| {
                    let index = self.order[line.index()];
                    let row = &self.rows[index];
                    line.set_selected(self.selected == Some(index));
                    line.col(|ui| verdict_label(ui, row));
                    line.col(|ui| {
                        let name = egui::Label::new(&row.name).truncate().selectable(false);
                        ui.add(name).on_hover_text(row.path.display().to_string());
                    });
                    for text in cells(row) {
                        line.col(|ui| {
                            ui.add(egui::Label::new(text).selectable(false));
                        });
                    }
                    if line.response().clicked() {
                        clicked = Some(index);
                    }
                });
            });
        if let Some(column) = sort {
            self.sort = (column, self.sort.0 != column || !self.sort.1);
            self.sort_rows();
        }
        if let Some(row) = clicked {
            self.select(row);
        }
    }

    fn details(&self, ui: &mut Ui) {
        let Some(row) = self.selected.and_then(|s| self.rows.get(s)) else {
            ui.label("Select a file to see its details.");
            return;
        };
        ui.horizontal(|ui| {
            verdict_label(ui, row);
            ui.add(egui::Label::new(RichText::new(&row.name).strong()).truncate());
        });
        let report = match &row.state {
            State::Checked(report) => report,
            State::Waiting => {
                ui.label("Not checked yet.");
                return;
            }
            State::Failed(problem) => {
                ui.label(format!("Cannot check {}: {problem}", row.path.display()));
                return;
            }
        };
        for line in &report.reasons {
            ui.label(line);
        }
        if !report.notes.is_empty() {
            ui.weak(report.notes.join("  "));
        }
        ui.add_space(4.0);
        let size = ui.available_size();
        let wide = vec2((size.x * 0.6).floor(), size.y.max(80.0));
        ui.horizontal_top(|ui| {
            self.show_picture(ui, wide, &report.measured);
            let rest = vec2(ui.available_width(), wide.y);
            self.show_curve(ui, rest, &report.measured);
        });
    }

    fn show_picture(&self, ui: &mut Ui, size: egui::Vec2, m: &Measurements) {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let rect = rect
            .with_min_x(rect.left() + 44.0)
            .with_max_y(rect.bottom() - 16.0)
            .with_max_x(rect.right() - 64.0);
        colour_scale(ui, rect);
        match &self.picture {
            Picture::Ready(texture, seconds) => {
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter()
                    .image(texture.id(), rect, whole, Color32::WHITE);
                time_axis(ui, rect, *seconds);
            }
            Picture::Failed(problem) => {
                let text = format!("No spectrogram: {problem}");
                note(ui, rect.center(), egui::Align2::CENTER_CENTER, &text);
            }
            Picture::Loading(_) => {
                note(ui, rect.center(), egui::Align2::CENTER_CENTER, "Drawing…");
            }
            Picture::None => {}
        }
        let top = m.sample_rate as f32 / 2000.0;
        for khz in ticks(top) {
            let y = rect.bottom() - khz / top * rect.height();
            let at = pos2(rect.left() - 4.0, y);
            note(ui, at, egui::Align2::RIGHT_CENTER, &format!("{khz} kHz"));
        }
    }

    fn show_curve(&self, ui: &mut Ui, size: egui::Vec2, m: &Measurements) {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let rect = rect
            .with_max_y(rect.bottom() - 16.0)
            .shrink2(vec2(8.0, 0.0));
        let painter = ui.painter();
        let visuals = ui.visuals();
        painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
        let top = m.sample_rate as f32 / 2000.0;
        let grid = Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.3));
        for khz in ticks(top) {
            let x = rect.left() + khz / top * rect.width();
            painter.vline(x, rect.y_range(), grid);
            let at = pos2(x, rect.bottom() + 2.0);
            note(ui, at, egui::Align2::CENTER_TOP, &format!("{khz}"));
        }
        for db in [-120.0f32, -90.0, -60.0, -30.0] {
            let y = rect.top() + rect.height() * db / spectrum::FLOOR_DB;
            painter.hline(rect.x_range(), y, grid);
            let at = pos2(rect.left() + 3.0, y);
            note(ui, at, egui::Align2::LEFT_BOTTOM, &format!("{db} dB"));
        }
        let step = rect.width() / self.curve.len().max(1) as f32;
        let points = self.curve.iter().enumerate().map(|(i, db)| {
            let y = rect.top() + rect.height() * (db / spectrum::FLOOR_DB).clamp(0.0, 1.0);
            pos2(rect.left() + (i as f32 + 0.5) * step, y)
        });
        let color = visuals.hyperlink_color;
        painter.line(points.collect(), Stroke::new(1.5, color));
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
        let dropped = ctx.input_mut(|i| std::mem::take(&mut i.raw.dropped_files));
        self.add(dropped.iter().map(|f| f.path().to_path_buf()).collect());
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        // Before the rest: the key that opens it must not close it in the same frame.
        if self.help {
            self.help(ui.ctx());
        } else if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F1)) {
            self.open_help();
        }
        if !self.help && !ui.ctx().egui_wants_keyboard_input() {
            for (key, step) in [
                (Key::ArrowDown, 1),
                (Key::ArrowUp, -1),
                (Key::PageDown, 15),
                (Key::PageUp, -15),
            ] {
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                    self.move_selection(step);
                }
            }
        }
        Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        if !self.rows.is_empty() {
            Panel::bottom("details")
                .resizable(true)
                .default_size(330.0)
                .min_size(180.0)
                .show(ui, |ui| {
                    ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| self.details(ui));
                });
        }
        CentralPanel::default().show(ui, |ui| {
            if self.rows.is_empty() {
                let text = if self.scan.is_some() {
                    "Looking for music files…".to_owned()
                } else {
                    format!(
                        "{PURPOSE}\n\n\
                         Drop files or folders here, or add them with the buttons above."
                    )
                };
                ui.centered_and_justified(|ui| ui.label(text));
            } else {
                self.table(ui);
            }
        });
    }
}

/// The icons get a family of their own: text fonts can have other signs at their places.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let data = FontData::from_static(egui_phosphor::Variant::Regular.font_bytes());
    fonts.font_data.insert(ICONS.into(), Arc::new(data));
    let family = FontFamily::Name(ICONS.into());
    fonts.families.insert(family, vec![ICONS.into()]);
    fonts
}

/// The name is shown when the mouse rests on it, and read by screen readers.
fn icon_button(ui: &mut Ui, enabled: bool, icon: &str, name: &str) -> bool {
    let font = FontId::new(20.0, FontFamily::Name(ICONS.into()));
    let button = Button::new(RichText::new(icon).font(font)).frame_when_inactive(false);
    ui.add_enabled(enabled, button)
        .accessible_name(name)
        .on_hover_text(name)
        .on_disabled_hover_text(name)
        .clicked()
}

/// Drawn, because the fonts of egui have no such character.
fn sort_arrow(ui: &Ui, at: egui::Pos2, up: bool) {
    let (center, tip) = (at + vec2(5.0, 0.0), if up { -3.0 } else { 3.0 });
    let points = vec![
        center + vec2(-4.0, -tip),
        center + vec2(4.0, -tip),
        center + vec2(0.0, tip),
    ];
    let color = ui.visuals().text_color();
    ui.painter()
        .add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

fn note(ui: &Ui, at: egui::Pos2, align: egui::Align2, text: &str) {
    let color = ui.visuals().text_color();
    ui.painter()
        .text(at, align, text, FontId::proportional(11.0), color);
}

/// To the right of the picture, which fills `rect`: how loud each colour is.
fn colour_scale(ui: &Ui, rect: Rect) {
    const PARTS: u32 = 64;
    let left = rect.right() + 8.0;
    let right = left + 10.0;
    let y = |db: f32| rect.top() + (LOUD - db) / (LOUD - QUIET) * rect.height();
    // One shape: separate ones would show gaps between them.
    let mut strip = egui::Mesh::default();
    for i in 0..=PARTS {
        let db = LOUD + (QUIET - LOUD) * i as f32 / PARTS as f32;
        strip.colored_vertex(pos2(left, y(db)), heat(db));
        strip.colored_vertex(pos2(right, y(db)), heat(db));
    }
    for i in 0..PARTS {
        let first = i * 2;
        strip.add_triangle(first, first + 1, first + 2);
        strip.add_triangle(first + 1, first + 2, first + 3);
    }
    ui.painter().add(strip);
    let line = Stroke::new(1.0, ui.visuals().weak_text_color());
    for db in [-30.0, -60.0, -90.0, -120.0] {
        ui.painter().hline(right..=right + 3.0, y(db), line);
        let at = pos2(right + 5.0, y(db));
        note(ui, at, egui::Align2::LEFT_CENTER, &format!("{db} dB"));
    }
}

/// Below the picture, which fills `rect`.
fn time_axis(ui: &Ui, rect: Rect, seconds: f64) {
    let line = Stroke::new(1.0, ui.visuals().weak_text_color());
    for second in time_ticks(seconds, rect.width()) {
        let x = rect.left() + (f64::from(second) / seconds) as f32 * rect.width();
        ui.painter()
            .vline(x, rect.bottom()..=rect.bottom() + 3.0, line);
        let at = pos2(x, rect.bottom() + 3.0);
        note(ui, at, egui::Align2::CENTER_TOP, &time(second.into()));
    }
}

/// Round times in seconds, with room for the text between them.
fn time_ticks(seconds: f64, width: f32) -> impl Iterator<Item = u32> {
    const STEPS: [u32; 12] = [1, 2, 5, 10, 20, 30, 60, 120, 300, 600, 1200, 1800];
    let least = seconds * 50.0 / f64::from(width.max(1.0));
    let step = STEPS.into_iter().find(|s| f64::from(*s) >= least);
    // Whole hours for very long files.
    let step = step.unwrap_or((least / 3600.0).ceil() as u32 * 3600);
    (0..)
        .step_by(step.max(1) as usize)
        .take_while(move |t| f64::from(*t) <= seconds)
}

/// Round frequencies in kHz up to `top`.
fn ticks(top: f32) -> impl Iterator<Item = f32> {
    let step = if top > 60.0 {
        20.0
    } else if top > 30.0 {
        10.0
    } else {
        5.0
    };
    (1..)
        .map(move |i| i as f32 * step)
        .take_while(move |t| *t < top)
}

fn verdict_label(ui: &mut Ui, row: &Row) {
    let (text, color) = match &row.state {
        State::Waiting => ("Waiting…", ui.visuals().weak_text_color()),
        // Yellow, as something to look at.
        State::Failed(_) => ("Not checked", verdict_color(ui, Verdict::Suspicious)),
        State::Checked(report) => (report.verdict.name(), verdict_color(ui, report.verdict)),
    };
    ui.add(egui::Label::new(RichText::new(text).color(color)).selectable(false));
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
    m.edge.filter(|e| e.drop_db >= 18.0).map(|e| e.hz)
}

fn compare(a: &Row, b: &Row, column: usize) -> Order {
    let number = |get: fn(&Measurements) -> Option<f32>| {
        let value = |r: &Row| {
            let value = r.report().and_then(|r| get(&r.measured));
            value.unwrap_or(f32::INFINITY)
        };
        value(a).total_cmp(&value(b))
    };
    match column {
        0 => {
            let rank = |r: &Row| match &r.state {
                State::Checked(report) => (0, Some(report.verdict)),
                State::Failed(_) => (1, None),
                State::Waiting => (2, None),
            };
            rank(a).cmp(&rank(b))
        }
        1 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
        2 => number(|m| Some(m.bits as f32 * 1e6 + m.sample_rate as f32)),
        3 => number(cutoff),
        4 => number(|m| m.dr),
        5 => number(|m| m.lufs),
        _ => number(|m| Some(m.seconds as f32)),
    }
}

/// From black over purple and orange to white, like most spectrograms.
fn heat(db: f32) -> Color32 {
    const STOPS: [[f32; 3]; 6] = [
        [0.0, 0.0, 8.0],
        [40.0, 12.0, 90.0],
        [140.0, 30.0, 110.0],
        [225.0, 75.0, 50.0],
        [250.0, 180.0, 40.0],
        [255.0, 255.0, 220.0],
    ];
    let x = ((db - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0) * 5.0;
    let i = (x as usize).min(4);
    let part = x - i as f32;
    let [r, g, b] =
        std::array::from_fn(|c| (STOPS[i][c] + (STOPS[i + 1][c] - STOPS[i][c]) * part) as u8);
    Color32::from_rgb(r, g, b)
}
