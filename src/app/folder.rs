//! The dialog for a whole folder: a table with the verdicts, without pictures.

use super::{Row, Scan, State, cells, cutoff, verdict_text};
use eframe::egui::{
    self, Align, Button, Context, Id, Key, Label, Layout, Modal, Modifiers, ProgressBar, RichText,
    Sense, Stroke, Ui, vec2,
};
use egui_extras::{Column, TableBuilder};
use spekinfo::analysis::Measurements;
use spekinfo::scan::Event;
use spekinfo::verdict::Verdict;
use std::cmp::Ordering as Order;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::TryRecvError;

const COLUMNS: [&str; 7] = [
    "Verdict", "File", "Format", "Cutoff", "DR", "Loudness", "Length",
];

/// The files of a folder. They stay while the dialog is closed, and the check
/// goes on.
pub(super) struct Folder {
    /// The path, or how many files it is.
    pub(super) name: String,
    paths: Vec<PathBuf>,
    /// Whether the folders inside are checked as well. Not at first: it may be a whole disk.
    deep: bool,
    /// Results from before `deep` was changed.
    known: HashMap<PathBuf, State>,
    pub(super) rows: Vec<Row>,
    by_path: HashMap<PathBuf, usize>,
    /// Row numbers as shown.
    pub(super) order: Vec<usize>,
    sort: (usize, bool),
    pub(super) selected: Option<usize>,
    /// Another one, for comparing.
    pub(super) second: Option<usize>,
    scroll_to_selected: bool,
    pub(super) scan: Option<Scan>,
    pub(super) message: Option<String>,
}

/// What the user wants from the dialog.
pub(super) enum Action {
    Pick,
    /// With the folders inside, or without.
    Deep(bool),
    /// The number of the row.
    Open(usize),
    Compare([Row; 2]),
    Close,
}

impl Folder {
    pub(super) fn new(ctx: &Context, paths: Vec<PathBuf>) -> Self {
        Self::start(ctx, paths, false, HashMap::new())
    }

    /// The same paths, without checking again what is done.
    pub(super) fn again(self, ctx: &Context, deep: bool) -> Self {
        let mut known = self.known;
        let done = |row: &Row| matches!(row.state, State::Checked(_));
        let rows = self.rows.into_iter().filter(done);
        known.extend(rows.map(|row| (row.path, row.state)));
        let sort = self.sort;
        Self {
            sort,
            ..Self::start(ctx, self.paths, deep, known)
        }
    }

    fn start(
        ctx: &Context,
        paths: Vec<PathBuf>,
        deep: bool,
        known: HashMap<PathBuf, State>,
    ) -> Self {
        let name = match paths.as_slice() {
            [path] => path.display().to_string(),
            _ => format!("{} files or folders", paths.len()),
        };
        let done: HashSet<_> = known.keys().cloned().collect();
        Self {
            name,
            paths: paths.clone(),
            deep,
            rows: Vec::new(),
            by_path: HashMap::new(),
            order: Vec::new(),
            sort: (0, true),
            selected: None,
            second: None,
            scroll_to_selected: false,
            scan: Some(Scan::start(ctx, paths, deep, done)),
            known,
            message: None,
        }
    }

    pub(super) fn receive(&mut self) {
        let mut changed = false;
        while let Some(scan) = &self.scan {
            changed = true;
            match scan.events.try_recv() {
                Ok(event) => self.handle(event),
                Err(TryRecvError::Empty) => break,
                // The end, also if the thread crashed.
                Err(TryRecvError::Disconnected) => self.stop(),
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
                    let deeper = " There may be some in subfolders.";
                    let more = if self.deep { "" } else { deeper };
                    self.message = Some(format!("No music files found there.{more}"));
                }
                for path in files {
                    self.by_path.insert(path.clone(), self.rows.len());
                    let known = self.known.get(&path).cloned();
                    let mut row = Row::new(path);
                    row.state = known.unwrap_or(State::Waiting);
                    self.rows.push(row);
                }
            }
            Event::Skipped(problem) => self.message = Some(problem),
            Event::Checked(path, result) => {
                if let Some(&row) = self.by_path.get(&path) {
                    self.rows[row].state = State::from(result);
                }
            }
        }
    }

    /// The files before and after this one in the table.
    pub(super) fn neighbours(&self, row: usize) -> [Option<usize>; 2] {
        let Some(at) = self.order.iter().position(|&r| r == row) else {
            return [None, None];
        };
        let before = at.checked_sub(1).map(|at| self.order[at]);
        [before, self.order.get(at + 1).copied()]
    }

    /// Selects the row, also for the next time the dialog opens.
    pub(super) fn go_to(&mut self, row: usize) -> Row {
        self.selected = Some(row);
        self.second = None;
        self.scroll_to_selected = true;
        self.rows[row].clone()
    }

    pub(super) fn stop(&mut self) {
        self.scan = None;
        for row in &mut self.rows {
            if matches!(row.state, State::Waiting) {
                row.state = State::Failed("not checked".into());
            }
        }
        self.sort_rows();
    }

    /// How many are done.
    pub(super) fn progress(&self, ui: &mut Ui) {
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

    /// Ctrl+click: selects a second file, or takes one of the two away.
    fn select_second(&mut self, row: usize) {
        if self.selected.is_none() {
            self.selected = Some(row);
        } else if self.selected == Some(row) {
            if self.second.is_some() {
                self.selected = self.second.take();
            }
        } else if self.second == Some(row) {
            self.second = None;
        } else {
            self.second = Some(row);
        }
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
            self.selected = Some(row);
            self.second = None;
            self.scroll_to_selected = true;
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

    /// Returns whether a row was clicked twice.
    fn table(&mut self, ui: &mut Ui) -> bool {
        let mut clicked = None;
        let mut opened = false;
        let mut sort = None;
        let height = ui.text_style_height(&egui::TextStyle::Body) + 6.0;
        let mut table = TableBuilder::new(&mut *ui)
            .striped(true)
            .sense(Sense::click())
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink(false)
            .column(Column::exact(106.0))
            .column(Column::remainder().at_least(80.0).clip(true))
            .column(Column::exact(136.0))
            .column(Column::exact(68.0))
            .column(Column::exact(42.0))
            .column(Column::exact(82.0))
            .column(Column::exact(62.0));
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
                    line.set_selected([self.selected, self.second].contains(&Some(index)));
                    line.col(|ui| verdict_label(ui, row));
                    line.col(|ui| {
                        let name = Label::new(&row.name).truncate().selectable(false);
                        ui.add(name).on_hover_text(row.path.display().to_string());
                    });
                    for text in cells(row) {
                        line.col(|ui| {
                            ui.add(Label::new(text).selectable(false));
                        });
                    }
                    if line.response().clicked() {
                        clicked = Some(index);
                    }
                    opened |= line.response().double_clicked();
                });
            });
        if let Some(column) = sort {
            self.sort = (column, self.sort.0 != column || !self.sort.1);
            self.sort_rows();
        }
        if let Some(row) = clicked {
            if ui.input(|i| i.modifiers.command) {
                self.select_second(row);
            } else {
                self.selected = Some(row);
                self.second = None;
            }
        }
        opened
    }

    /// The keys work on the list, as nothing else needs them here.
    fn keys(&mut self, ui: &Ui) -> bool {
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
        // On a button that has the focus, Enter presses that one.
        ui.memory(|m| m.focused().is_none())
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))
    }

    fn contents(&mut self, ui: &mut Ui, height: f32) -> Option<Action> {
        ui.horizontal(|ui| {
            ui.set_min_height(22.0);
            if self.scan.is_some() {
                self.progress(ui);
                if ui.button("Stop").clicked() {
                    self.stop();
                }
            } else {
                ui.add(Label::new(self.summary()).truncate());
            }
            if let Some(message) = &self.message {
                let text = RichText::new(message).color(ui.visuals().warn_fg_color);
                ui.add(Label::new(text).truncate());
            }
        });
        let enter = self.keys(ui);
        let size = vec2(ui.available_width(), height);
        let twice = ui
            .allocate_ui(size, |ui| {
                ui.set_min_size(size);
                self.table(ui)
            })
            .inner;
        // Why the selected one got its verdict.
        let why = match self.selected.map(|row| &self.rows[row].state) {
            Some(State::Checked(report)) => report.reasons.join("  "),
            Some(State::Failed(problem)) => problem.clone(),
            _ => String::new(),
        };
        ui.add(Label::new(why).truncate());
        let row = |row: usize| self.rows[row].clone();
        let (one, two) = match (self.selected, self.second) {
            (Some(one), None) => (Some(one), None),
            (Some(one), Some(two)) => (None, Some([one, two])),
            _ => (None, None),
        };
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            let mut button = |on: bool, text| {
                let button = Button::new(text).selected(on);
                ui.add_enabled(on, button).clicked()
            };
            let open = button(one.is_some(), "Open") || enter || twice;
            let compare = button(two.is_some(), "Compare") || enter;
            if let (true, Some(one)) = (open, one) {
                return Some(Action::Open(one));
            }
            if let (true, Some(two)) = (compare, two) {
                return Some(Action::Compare(two.map(row)));
            }
            ui.button("Close").clicked().then_some(Action::Close)
        })
        .inner
    }
}

/// Without a folder it only asks for one.
pub(super) fn dialog(ctx: &Context, folder: &mut Option<Folder>, can_pick: bool) -> Option<Action> {
    let screen = ctx.viewport_rect().size();
    let modal = Modal::new(Id::unique("folder")).show(ctx, |ui| {
        let width = if folder.is_some() { 900.0 } else { 460.0 };
        ui.set_width((screen.x - 36.0).min(width));
        ui.heading("Check a folder");
        ui.add_space(4.0);
        let top = ui.horizontal(|ui| {
            let button = Button::new("Select folder…").min_size(vec2(120.0, 26.0));
            let pick = ui.add_enabled(can_pick, button).clicked();
            let mut action = pick.then_some(Action::Pick);
            match folder {
                Some(folder) => {
                    let mut deep = folder.deep;
                    if ui.checkbox(&mut deep, "Include subfolders").changed() {
                        action = Some(Action::Deep(deep));
                    }
                    ui.add(Label::new(RichText::new(&folder.name).strong()).truncate());
                }
                None => {
                    ui.weak("No folder selected");
                }
            }
            action
        });
        if top.inner.is_some() {
            return top.inner;
        }
        if let Some(folder) = folder {
            // What is above and below the table needs about 170.
            return folder.contents(ui, (screen.y - 170.0).clamp(80.0, 480.0));
        }
        ui.label("Checks all music files in it. Its subfolders can be included afterwards.");
        ui.add_space(8.0);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            ui.button("Close").clicked().then_some(Action::Close)
        })
        .inner
    });
    let close = modal.should_close();
    modal.inner.or(close.then_some(Action::Close))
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

fn verdict_label(ui: &mut Ui, row: &Row) {
    let (text, color) = verdict_text(ui, row, "Waiting…");
    ui.add(egui::Label::new(RichText::new(text).color(color)).selectable(false));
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
