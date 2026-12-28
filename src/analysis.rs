//! Reads one file from start to end and measures everything in one pass.

use crate::codec_grid::{self, Grid, SEGMENT_LEN, Segment};
use crate::dynamics::{ClipMeter, DrMeter, HoleFinder};
use crate::reader::Cancelled;
use crate::source::{Info, Source};
use crate::spectrum::{self, Analyser, Edge};
use crate::verdict::time;
use ebur128::{EbuR128, Mode};
use md5::{Digest, Md5};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// Pieces kept for the codec check. The loudest ones are used.
const KEPT_SEGMENTS: u64 = 16;
const USED_SEGMENTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Checksum {
    Matches,
    Differs,
    /// Every part of the sound has its own. Wrong ones are damage.
    InParts,
    /// The encoder did not store one.
    Missing,
}

/// Everything that was measured. What it means is decided in `verdict`.
#[derive(Debug, Clone, Serialize)]
pub struct Measurements {
    /// Such as "FLAC" or "MP3".
    pub format: &'static str,
    /// The format itself is lossy.
    pub lossy: bool,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// Without the lowest bits that are zero in every sample.
    pub used_bits: u32,
    pub seconds: f64,
    pub checksum: Checksum,
    /// What is broken or missing.
    pub damage: Option<String>,
    /// In dBFS.
    pub peak_db: Option<f32>,
    pub dr: Option<f32>,
    pub lufs: Option<f32>,
    pub loudness_range: Option<f32>,
    /// Flat tops at the highest level.
    pub clipped: u32,
    /// Where short holes of exact silence start, in seconds.
    pub holes: Vec<f64>,
    /// Both channels are the same.
    pub fake_stereo: bool,
    pub edge: Option<Edge>,
    pub grids: Vec<Grid>,
    /// Average spectrum in dB, from 0 to half the sample rate.
    #[serde(skip)]
    pub spectrum: Vec<f32>,
    /// The same for the left and the right channel alone, and where they end.
    #[serde(skip)]
    pub sides: [(Vec<f32>, Option<Edge>); 2],
}

/// Which part of the sound to look at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Channel {
    #[default]
    Both,
    Left,
    Right,
}

/// Fails if the file cannot be opened. Damage further on is a measurement.
/// With `threads` it uses several, which is only faster if there are idle cores.
pub fn measure(path: &Path, cancel: &AtomicBool, threads: bool) -> Result<Measurements, String> {
    let mut source = Source::open(path)?;
    let info = source.info.clone();
    let (rate, channels, bits) = (info.sample_rate, info.channels, info.bits);
    if rate == 0 || channels == 0 {
        return Err("not a readable audio file: no sample rate".into());
    }
    let mut meters = Meters::new(rate, channels, bits, info.samples)?;
    let mut damage = match source.read(cancel, |at, channels| meters.add(at, channels)) {
        Ok(damage) => damage.map(|d| {
            let seconds = |samples: u64| samples as f64 / f64::from(rate);
            let what = d.what.trim_end_matches('.');
            let lost = match d.lost {
                0 => String::new(),
                lost => format!(", {:.2} seconds are lost", seconds(lost)),
            };
            format!("{what}, at {}{lost}", time(seconds(d.at)))
        }),
        Err(Cancelled) => return Err("cancelled".into()),
    };
    if let (None, Some(expected), true) = (&damage, info.samples, info.sure)
        // The length of a lossy file can be off by a few frames.
        && expected.abs_diff(meters.samples) > if info.lossy { u64::from(rate) } else { 0 }
    {
        damage = Some(format!(
            "it ends after {:.1} of {:.1} seconds",
            meters.samples as f64 / f64::from(rate),
            expected as f64 / f64::from(rate),
        ));
    }
    Ok(meters.finish(&info, damage, threads))
}

struct Meters {
    rate: u32,
    channels: u32,
    bits: u32,
    samples: u64,
    all_bits: i32,
    peak: u32,
    same: bool,
    md5: Md5,
    bytes: Vec<u8>,
    dr: Vec<DrMeter>,
    clip: Vec<ClipMeter>,
    holes: HoleFinder,
    loudness: EbuR128,
    mixed: Vec<f32>,
    analyser: Analyser,
    /// Sound for the next FFT, the first two channels.
    waiting: Vec<[f32; 2]>,
    /// Of both channels, the left and the right one.
    power: [Vec<f64>; 3],
    frames: u32,
    segments: Vec<Segment>,
    /// Distance between the starts of two segments.
    spacing: u64,
}

impl Meters {
    fn new(rate: u32, channels: u32, bits: u32, samples: Option<u64>) -> Result<Self, String> {
        let analyser = Analyser::new(spectrum::fft_len(rate));
        let shortest = SEGMENT_LEN as u64;
        Ok(Self {
            rate,
            channels,
            bits,
            samples: 0,
            all_bits: 0,
            peak: 0,
            same: channels == 2,
            md5: Md5::new(),
            bytes: Vec::new(),
            dr: (0..channels).map(|_| DrMeter::new(rate)).collect(),
            clip: (0..channels).map(|_| ClipMeter::default()).collect(),
            holes: HoleFinder::new(rate),
            loudness: EbuR128::new(channels, rate, Mode::I | Mode::LRA)
                .map_err(|e| format!("cannot measure the loudness: {e}"))?,
            mixed: Vec::new(),
            waiting: Vec::new(),
            power: std::array::from_fn(|_| vec![0.0; analyser.len() / 2]),
            analyser,
            frames: 0,
            segments: Vec::new(),
            // Without a length in the file: one every 15 seconds.
            spacing: samples
                .map_or(u64::from(rate) * 15, |n| n / KEPT_SEGMENTS)
                .max(shortest),
        })
    }

    fn add(&mut self, at: u64, channels: &[&[i32]]) {
        // The format in the header holds for the whole file.
        if channels.len() != self.channels as usize {
            return;
        }
        if at > self.samples {
            // Sound from both sides of a broken place does not belong together.
            self.holes.skip(at - self.samples);
            self.waiting.clear();
            self.samples = at;
        }
        let len = channels[0].len();
        let width = self.bits.div_ceil(8) as usize;
        self.bytes.clear();
        for i in 0..len {
            for channel in channels {
                self.bytes
                    .extend_from_slice(&channel[i].to_le_bytes()[..width]);
            }
        }
        self.md5.update(&self.bytes);

        let scale = 1.0 / (1u64 << (self.bits - 1)) as f32;
        self.mixed.clear();
        self.mixed.resize(len * channels.len(), 0.0);
        let mut sound = Vec::with_capacity(len);
        for (c, channel) in channels.iter().enumerate() {
            sound.clear();
            for (i, &x) in channel.iter().enumerate() {
                self.all_bits |= x;
                self.peak = self.peak.max(x.unsigned_abs());
                sound.push(x as f32 * scale);
                self.mixed[i * channels.len() + c] = x as f32 * scale;
            }
            self.dr[c].add(&sound);
            self.clip[c].add(channel);
        }
        self.same = self.same && channels[0] == channels[channels.len() - 1];
        // Only fails for a wrong number of samples.
        let _ = self.loudness.add_frames_f32(&self.mixed);

        for frame in self.mixed.chunks_exact(channels.len()) {
            self.holes.add(frame.iter().map(|x| x * x).sum());
            self.waiting.push([frame[0], frame[frame.len().min(2) - 1]]);
        }
        let mut used = 0;
        while self.waiting.len() - used >= self.analyser.len() {
            let sound = &self.waiting[used..used + self.analyser.len()];
            used += self.analyser.len();
            // Quiet parts say nothing about the encoder.
            if sound.iter().map(|x| x[0] * x[0] + x[1] * x[1]).sum::<f32>()
                > 2e-6 * sound.len() as f32
            {
                let power = &mut self.power;
                self.analyser.run_apart(sound, |k, parts| {
                    for (power, part) in power.iter_mut().zip(parts) {
                        power[k] += f64::from(part);
                    }
                });
                self.frames += 1;
            }
        }
        self.waiting.drain(..used);

        self.keep_segments(channels, len as u64);
        self.samples += len as u64;
    }

    fn keep_segments(&mut self, channels: &[&[i32]], len: u64) {
        let scale = 32768.0 / (1u64 << (self.bits - 1)) as f32;
        let mut at = 0;
        while at < len {
            let position = self.samples + at;
            let index = position / self.spacing;
            let inside = position % self.spacing;
            let left = SEGMENT_LEN as u64 - inside.min(SEGMENT_LEN as u64);
            if left == 0 {
                at += self.spacing - inside;
                continue;
            }
            // A very long file without a length must not fill the memory.
            if inside == 0 && index < 256 {
                self.segments.push(Segment {
                    start: position,
                    left: Vec::with_capacity(SEGMENT_LEN),
                    right: Vec::new(),
                });
            }
            let range = at as usize..(at + left).min(len) as usize;
            at = range.end as u64;
            if let Some(segment) = self.segments.last_mut()
                // Without a part in a broken place, it is not used.
                && segment.start + inside == position
                && segment.left.len() as u64 == inside
            {
                let part = |c: &[i32]| {
                    c[range.clone()]
                        .iter()
                        .map(move |&x| x as f32 * scale)
                        .collect::<Vec<_>>()
                };
                segment.left.extend(part(channels[0]));
                if let Some(right) = channels.get(1) {
                    segment.right.extend(part(right));
                }
            }
        }
    }

    fn finish(mut self, info: &Info, damage: Option<String>, threads: bool) -> Measurements {
        let energy = |s: &Segment| {
            let sides = s.left.iter().chain(&s.right);
            sides.map(|x| x * x).sum::<f32>()
        };
        self.segments
            .sort_by(|a, b| energy(b).total_cmp(&energy(a)));
        self.segments.retain(|s| s.left.len() == SEGMENT_LEN);
        self.segments.truncate(USED_SEGMENTS);

        let frames = f64::from(self.frames.max(1));
        let [(spectrum, edge), left, right] = self.power.map(|power| {
            let lines = power.iter().map(|p| spectrum::to_db(p / frames));
            let spectrum: Vec<f32> = lines.collect();
            let edge = (self.frames > 0)
                .then(|| spectrum::steepest_edge(&spectrum, self.rate, 10_000.0, f32::MAX))
                .flatten();
            (spectrum, edge)
        });
        let drs: Vec<f32> = self.dr.into_iter().filter_map(DrMeter::finish).collect();
        let finite = |x: f64| x.is_finite().then_some(x as f32);
        let full = (1u64 << (self.bits - 1)) as f64;
        let rate = f64::from(self.rate);
        Measurements {
            format: info.format,
            lossy: info.lossy,
            sample_rate: self.rate,
            channels: self.channels,
            bits: self.bits,
            used_bits: match self.all_bits {
                0 => 0,
                bits => self.bits.saturating_sub(bits.trailing_zeros()),
            },
            seconds: self.samples as f64 / rate,
            checksum: if info.md5 == [0; 16] && info.checked {
                Checksum::InParts
            } else if info.md5 == [0; 16] {
                Checksum::Missing
            } else if self.md5.finalize()[..] == info.md5 {
                Checksum::Matches
            } else {
                Checksum::Differs
            },
            damage,
            peak_db: finite(20.0 * (f64::from(self.peak) / full).log10()),
            dr: (!drs.is_empty()).then(|| drs.iter().sum::<f32>() / drs.len() as f32),
            lufs: self.loudness.loudness_global().ok().and_then(finite),
            loudness_range: self.loudness.loudness_range().ok().and_then(finite),
            clipped: self.clip.iter().map(ClipMeter::finish).sum(),
            holes: self
                .holes
                .finish()
                .into_iter()
                .map(|s| s as f64 / rate)
                .collect(),
            fake_stereo: self.same && self.samples > 0,
            edge,
            // There is nothing to find out about a lossy file.
            grids: if info.lossy {
                Vec::new()
            } else {
                codec_grid::detect(&self.segments, threads)
            },
            spectrum,
            sides: [left, right],
        }
    }
}

/// Loudness over time and frequency, one byte per point: 0 is `FLOOR_DB`, 255 is
/// full scale.
pub struct Spectrogram {
    pub width: usize,
    pub height: usize,
    /// How much time all columns are together, also those that stay empty.
    pub seconds: f64,
    pub sample_rate: u32,
    /// Row by row, the highest frequency first.
    pub levels: Vec<u8>,
}

/// Reads the file again for a picture of about `width` columns. What could not be
/// read stays empty.
pub fn spectrogram(
    path: &Path,
    width: usize,
    height: usize,
    channel: Channel,
    cancel: &AtomicBool,
) -> Result<Spectrogram, String> {
    let mut source = Source::open(path)?;
    let info = source.info.clone();
    let len = (spectrum::fft_len(info.sample_rate) / 2).max((height * 2).next_power_of_two());
    let mut analyser = Analyser::new(len);
    let scale = 1.0 / (1u64 << (info.bits.max(1) - 1)) as f32;
    // A file without a length gets a column for every second.
    let samples = info
        .samples
        .unwrap_or(u64::from(info.sample_rate) * width as u64)
        .max(1);
    let column_at = |sample: u64| (sample as u128 * width as u128 / u128::from(samples)) as usize;
    // Pieces of a short file overlap, so that every column gets one.
    let step = (samples as usize / width).clamp(1, len);
    // For each column the sum of the levels in dB, and how many there are. A mean
    // of the power would hide short gaps, which encoders leave.
    let mut columns: Vec<(Vec<f32>, f32)> = Vec::new();
    let mut loudest = vec![0f32; height];
    let mut waiting: Vec<[f32; 2]> = Vec::new();
    // Where `waiting` starts, and where the sound ends.
    let (mut position, mut end) = (0, 0);
    let stopped = source.read(cancel, |at, channels| {
        if at > end {
            waiting.clear();
            position = at;
        }
        end = at + channels[0].len() as u64;
        let right = channels[1.min(channels.len() - 1)];
        for (&l, &r) in channels[0].iter().zip(right) {
            let (l, r) = match channel {
                Channel::Both => (l, r),
                Channel::Left => (l, l),
                Channel::Right => (r, r),
            };
            waiting.push([l as f32 * scale, r as f32 * scale]);
        }
        let mut used = 0;
        while waiting.len() >= used + len {
            let column = column_at(position + len as u64 / 2);
            // Four times the picture is plenty for a file with a wrong length.
            if column < width * 4 {
                if columns.len() <= column {
                    columns.resize(column + 1, (vec![0.0; height], 0.0));
                }
                loudest.fill(0.0);
                analyser.run(&waiting[used..used + len], |k, power| {
                    let row = k * height / (len / 2);
                    loudest[row] = loudest[row].max(power);
                });
                let (sums, count) = &mut columns[column];
                for (sum, power) in sums.iter_mut().zip(&loudest) {
                    *sum += spectrum::to_db(f64::from(*power));
                }
                *count += 1.0;
            }
            used += step;
            position += step as u64;
        }
        waiting.drain(..used);
    });
    let damage = stopped.map_err(|Cancelled| "cancelled")?;
    let (Some(first), Some(last)) = (
        columns.iter().position(|c| c.1 > 0.0),
        columns.last().cloned(),
    ) else {
        return Err(damage.map_or("too short".into(), |d| d.what));
    };
    // The middle of a piece is never quite at the start or the end.
    if first <= column_at(len as u64) {
        let copy = columns[first].clone();
        columns[..first].fill(copy);
    }
    let reached = column_at(end.saturating_sub(1)).min(width * 4 - 1) + 1;
    columns.resize(columns.len().max(reached), last);
    // Nothing for the part that is missing at the end.
    if info.samples.is_some() {
        columns.resize(columns.len().max(width), (vec![0.0; height], 0.0));
    }
    let mut levels = Vec::with_capacity(columns.len() * height);
    for row in (0..height).rev() {
        for (sums, count) in &columns {
            let db = if *count > 0.0 {
                sums[row] / count
            } else {
                spectrum::FLOOR_DB
            };
            levels.push((255.0 * (1.0 - db / spectrum::FLOOR_DB)).clamp(0.0, 255.0) as u8);
        }
    }
    let seconds = samples as f64 / f64::from(info.sample_rate.max(1));
    Ok(Spectrogram {
        width: columns.len(),
        height,
        seconds: seconds * columns.len() as f64 / width as f64,
        sample_rate: info.sample_rate,
        levels,
    })
}
