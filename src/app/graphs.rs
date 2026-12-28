//! The spectrogram and the curve of the average loudness.

use super::{Channel, Picture, State, View};
use eframe::egui::{
    self, Align, Color32, ColorImage, Context, FontId, Rect, Sense, Stroke, TextureHandle,
    TextureOptions, Ui, pos2, vec2,
};
use spekrust::analysis::Spectrogram;
use spekrust::spectrum;
use spekrust::verdict::time;

/// What the colours of the picture show, in dB. Below there is only rounding
/// noise, above nearly nothing.
pub(super) const QUIET: f32 = -130.0;
pub(super) const LOUD: f32 = -20.0;

/// The graphs go a bit higher than the sound can: to 24 kHz for a CD. Without this
/// space a good file looks cut off at the top.
pub(super) const SPACE_ABOVE: f32 = 24.0 / 22.05;

pub(super) struct Drawn {
    texture: TextureHandle,
    /// For the values under the mouse.
    picture: Spectrogram,
    pub(super) seconds: f64,
    /// The highest frequency.
    pub(super) khz: f32,
}

/// How much the graphs show. Two files share it, or the same sound would be at
/// different places.
pub(super) struct Scale {
    /// The top of the graphs, with `SPACE_ABOVE`.
    pub(super) khz: f32,
    pub(super) seconds: f64,
}

impl Scale {
    pub(super) fn of(views: &[View]) -> Self {
        let mut scale = Self {
            khz: 0.0,
            seconds: 0.0,
        };
        for view in views {
            if let Some(report) = view.row.report() {
                scale.khz = scale.khz.max(report.measured.sample_rate as f32 / 2000.0);
            }
            if let Picture::Ready(drawn) = &view.picture {
                scale.khz = scale.khz.max(drawn.khz);
                scale.seconds = scale.seconds.max(drawn.seconds);
            }
        }
        scale.khz *= SPACE_ABOVE;
        scale
    }
}

/// Of a picture, and of the mouse if it is there.
pub(super) type Place = (Rect, Option<egui::Pos2>);

fn db(level: u8) -> f32 {
    spectrum::FLOOR_DB * (1.0 - f32::from(level) / 255.0)
}

pub(super) fn paint(ctx: &Context, picture: Spectrogram) -> Drawn {
    let pixels = picture.levels.iter().map(|&l| heat(db(l))).collect();
    let image = ColorImage::new([picture.width, picture.height], pixels);
    Drawn {
        texture: ctx.load_texture("spectrogram", image, TextureOptions::LINEAR),
        seconds: picture.seconds,
        khz: picture.sample_rate as f32 / 2000.0,
        picture,
    }
}

/// In a high window the graphs leave space below them, or they would look stretched.
pub(super) fn highest_picture(width: f32) -> f32 {
    // Without the texts around it: as the picture was drawn.
    let [wide, high] = super::PICTURE;
    ((width - 108.0) * high as f32 / wide as f32 + 16.0).max(80.0)
}

pub(super) fn highest_curve(width: f32) -> f32 {
    (width * 0.4).max(80.0)
}

/// Returns where the picture is, and the mouse if it is there.
pub(super) fn show_picture(ui: &mut Ui, size: egui::Vec2, view: &View, scale: &Scale) -> Place {
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let rect = rect
        .with_min_x(rect.left() + 44.0)
        .with_max_y(rect.bottom() - 16.0)
        .with_max_x(rect.right() - 64.0);
    colour_scale(ui, rect);
    match &view.picture {
        Picture::Ready(drawn) => {
            // The rest stays empty: beside a longer file, or one with a higher
            // sample rate.
            ui.painter()
                .rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
            let width = rect.width() * (drawn.seconds / scale.seconds) as f32;
            let height = rect.height() * drawn.khz / scale.khz;
            let part = rect
                .with_max_x(rect.left() + width)
                .with_min_y(rect.bottom() - height);
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            ui.painter()
                .image(drawn.texture.id(), part, whole, Color32::WHITE);
            limit(ui, rect, part.top(), drawn.khz * 2.0);
            time_axis(ui, rect, scale.seconds);
        }
        Picture::Failed(problem) => {
            let text = format!("No spectrogram: {problem}");
            note(ui, rect.center(), egui::Align2::CENTER_CENTER, &text);
        }
        Picture::Loading(_) => {
            note(ui, rect.center(), egui::Align2::CENTER_CENTER, "Drawing…");
        }
    }
    for khz in ticks(scale.khz) {
        let y = rect.bottom() - khz / scale.khz * rect.height();
        let at = pos2(rect.left() - 4.0, y);
        note(ui, at, egui::Align2::RIGHT_CENTER, &format!("{khz} kHz"));
    }
    let mouse = response.hover_pos().filter(|at| rect.contains(*at));
    (rect, mouse)
}

/// Time, frequency and loudness under the mouse. Beside another file also for the
/// same place there.
pub(super) fn show_values(ui: &Ui, views: &[View], places: &[Place], scale: &Scale) {
    let Some((on, mouse)) = places.iter().find_map(|(rect, at)| Some((rect, (*at)?))) else {
        return;
    };
    if scale.khz <= 0.0 || scale.seconds <= 0.0 {
        return;
    }
    // From the top left corner, 0 to 1.
    let part = (mouse - on.min) / on.size();
    let seconds = f64::from(part.x) * scale.seconds;
    let khz = (1.0 - part.y) * scale.khz;
    let cross = Stroke::new(1.0, Color32::from_white_alpha(110));
    for (view, (rect, _)) in views.iter().zip(places) {
        let Picture::Ready(drawn) = &view.picture else {
            continue;
        };
        let at = rect.min + part * rect.size();
        ui.painter().vline(at.x, rect.y_range(), cross);
        ui.painter().hline(rect.x_range(), at.y, cross);
        let loud = match level_at(drawn, seconds, khz) {
            None => "no sound".into(),
            Some(0) => format!("below {} dB", spectrum::FLOOR_DB),
            Some(level) => format!("{:.0} dB", db(level)),
        };
        let text = format!("{}   {khz:.1} kHz   {loud}", time(seconds));
        // Towards the middle, so that it is never cut off, and beside the pointer.
        let (x, horizontal) = if part.x > 0.5 {
            (-8.0, Align::Max)
        } else {
            (14.0, Align::Min)
        };
        let (y, vertical) = if part.y > 0.5 {
            (-6.0, Align::Max)
        } else {
            (10.0, Align::Min)
        };
        let align = egui::Align2([horizontal, vertical]);
        tag(ui, at + vec2(x, y), align, &text, ui.visuals().text_color());
    }
}

/// `None` after the end, or above what the sample rate can hold.
pub(super) fn level_at(drawn: &Drawn, seconds: f64, khz: f32) -> Option<u8> {
    let picture = &drawn.picture;
    let column = (seconds / drawn.seconds * picture.width as f64) as usize;
    let up = (khz / drawn.khz * picture.height as f32) as usize;
    if column >= picture.width || up >= picture.height {
        return None;
    }
    let row = picture.height - 1 - up;
    picture.levels.get(row * picture.width + column).copied()
}

pub(super) fn show_curves(ui: &mut Ui, size: egui::Vec2, views: &[View], scale: &Scale) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let rect = rect
        .with_max_y(rect.bottom() - 16.0)
        .with_min_x(rect.left() + 44.0)
        .with_max_x(rect.right() - 8.0);
    let painter = ui.painter();
    let visuals = ui.visuals();
    painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
    let top = scale.khz;
    let grid = Stroke::new(1.0, visuals.weak_text_color().gamma_multiply(0.3));
    for khz in ticks(top) {
        let x = rect.left() + khz / top * rect.width();
        painter.vline(x, rect.y_range(), grid);
        let at = pos2(x, rect.bottom() + 2.0);
        note(ui, at, egui::Align2::CENTER_TOP, &format!("{khz} kHz"));
    }
    for db in [-120.0f32, -90.0, -60.0, -30.0] {
        let y = rect.top() + rect.height() * db / spectrum::FLOOR_DB;
        painter.hline(rect.x_range(), y, grid);
        let at = pos2(rect.left() - 4.0, y);
        note(ui, at, egui::Align2::RIGHT_CENTER, &format!("{db} dB"));
    }
    let colors = curve_colors(ui);
    for (view, color) in views.iter().zip(colors) {
        let Some(m) = view.row.report().map(|r| &r.measured) else {
            continue;
        };
        let width = rect.width() * m.sample_rate as f32 / 2000.0 / top;
        let step = width / view.curve.len().max(1) as f32;
        let points = view.curve.iter().enumerate().map(|(i, db)| {
            let y = rect.top() + rect.height() * (db / spectrum::FLOOR_DB).clamp(0.0, 1.0);
            pos2(rect.left() + (i as f32 + 0.5) * step, y)
        });
        painter.line(points.collect(), Stroke::new(1.5, color));
    }
    if views.iter().all(|view| view.curve.is_empty()) {
        let waiting = |view: &View| matches!(view.row.state, State::Waiting);
        if views.iter().any(waiting) {
            note(ui, rect.center(), egui::Align2::CENTER_CENTER, "Checking…");
        }
    }
    // The texts come last, so that the curve does not cross them.
    let corner = rect.right_top() + vec2(-4.0, 3.0);
    // Also for a saved picture: which channel it is.
    let title = match views.first().map(|view| view.channel) {
        Some(Channel::Left) => "Average loudness by frequency, left channel",
        Some(Channel::Right) => "Average loudness by frequency, right channel",
        _ => "Average loudness by frequency",
    };
    tag(
        ui,
        corner,
        egui::Align2::RIGHT_TOP,
        title,
        visuals.text_color(),
    );
    let mut below = rect.top() + 21.0;
    for (view, color) in views.iter().zip(colors) {
        let Some(hz) = view.cutoff else {
            continue;
        };
        // Two files: the colour tells which one it belongs to.
        let color = if views.len() > 1 {
            color
        } else {
            visuals.warn_fg_color
        };
        let x = rect.left() + hz / 1000.0 / top * rect.width();
        let ends = [pos2(x, below), pos2(x, rect.bottom())];
        let line = Stroke::new(1.0, color);
        painter.extend(egui::Shape::dashed_line(&ends, line, 4.0, 4.0));
        // On the side with more room.
        let (side, align) = if x > rect.center().x {
            (-5.0, egui::Align2::RIGHT_TOP)
        } else {
            (5.0, egui::Align2::LEFT_TOP)
        };
        let at = pos2(x + side, below);
        let label = format!("Cutoff {:.1} kHz", hz / 1000.0);
        tag(ui, at, align, &label, color);
        below += 17.0;
    }
}

/// Marks where the sound has to end, or it could be taken for a cutoff.
fn limit(ui: &Ui, rect: Rect, y: f32, rate: f32) {
    let line = Stroke::new(1.0, ui.visuals().weak_text_color());
    ui.painter().hline(rect.x_range(), y, line);
    // A very low graph has no room for it.
    if y - rect.top() >= 13.0 {
        let at = pos2(rect.right() - 4.0, y - 1.0);
        let text = format!("Limit of {rate} kHz files");
        note(ui, at, egui::Align2::RIGHT_BOTTOM, &text);
    }
}

/// Easy to tell apart, also for the colour-blind.
pub(super) fn curve_colors(ui: &Ui) -> [Color32; 2] {
    [ui.visuals().hyperlink_color, ui.visuals().warn_fg_color]
}

/// A text on the graph, with something behind it to keep it readable.
fn tag(ui: &Ui, at: egui::Pos2, align: egui::Align2, text: &str, color: Color32) {
    let font = FontId::proportional(11.0);
    let text = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let rect = align.anchor_size(at, text.size());
    let behind = ui.visuals().extreme_bg_color.gamma_multiply(0.85);
    ui.painter().rect_filled(rect.expand(1.0), 2.0, behind);
    ui.painter().galley(rect.min, text, color);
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
pub(super) fn time_ticks(seconds: f64, width: f32) -> impl Iterator<Item = u32> {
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

/// From black over purple and orange to white, like most spectrograms.
pub(super) fn heat(db: f32) -> Color32 {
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
