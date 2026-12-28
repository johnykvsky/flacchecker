//! Reads one FLAC file from start to end and measures everything in one pass.

use crate::codec_grid::{self, Grid, SEGMENT_LEN, Segment};
use crate::dynamics::{ClipMeter, DrMeter, HoleFinder};
use crate::spectrum::{self, Analyser, Edge};
use claxon::frame::Block;
use claxon::{FlacReader, input::BufferedReader};
use ebur128::{EbuR128, Mode};
use md5::{Digest, Md5};
use serde::Serialize;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pieces kept for the codec check. The loudest ones are used.
const KEPT_SEGMENTS: u64 = 16;
const USED_SEGMENTS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Checksum {
    Matches,
    Differs,
    /// The encoder did not store one.
    Missing,
}

/// Everything that was measured. What it means is decided in `verdict`.
#[derive(Debug, Clone, Serialize)]
pub struct Measurements {
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// Without the lowest bits that are zero in every sample.
    pub used_bits: u32,
    pub seconds: f64,
    pub checksum: Checksum,
    /// Why reading stopped before the end.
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
}

type Reader = FlacReader<File>;

fn open(path: &Path) -> Result<Reader, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    skip_id3(&mut file).map_err(|e| e.to_string())?;
    FlacReader::new(file).map_err(|e| format!("not a readable FLAC file: {e}"))
}

/// Some taggers put an MP3 tag in front. Players skip it, claxon does not.
fn skip_id3(file: &mut File) -> std::io::Result<()> {
    let mut head = Vec::new();
    file.by_ref().take(10).read_to_end(&mut head)?;
    let size = match head[..] {
        [b'I', b'D', b'3', _, _, flags, a, b, c, d] => {
            let size = [a, b, c, d]
                .iter()
                .fold(0, |n, x| n << 7 | u64::from(x & 127));
            // The tag, its header, and a footer if there is one.
            10 + size + if flags & 16 != 0 { 10 } else { 0 }
        }
        _ => 0,
    };
    file.seek(SeekFrom::Start(size)).map(drop)
}

/// Why reading stopped before the end.
enum Stop {
    Cancelled,
    Damage(String),
    Unsupported(&'static str),
}

/// Calls `each` for every block.
fn read(
    reader: &mut Reader,
    cancel: &AtomicBool,
    mut each: impl FnMut(&Block),
) -> Result<(), Stop> {
    let mut blocks: claxon::frame::FrameReader<&mut BufferedReader<File>> = reader.blocks();
    let mut buffer = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        match blocks.read_next_or_eof(buffer) {
            Ok(Some(block)) => {
                each(&block);
                buffer = block.into_buffer();
            }
            Ok(None) => return Ok(()),
            Err(claxon::Error::Unsupported(what)) => return Err(Stop::Unsupported(what)),
            Err(e) => return Err(Stop::Damage(e.to_string())),
        }
    }
}

/// Fails if the file cannot be opened. Damage further on is a measurement.
pub fn measure(path: &Path, cancel: &AtomicBool) -> Result<Measurements, String> {
    let mut reader = open(path)?;
    let info = reader.streaminfo();
    let (rate, channels, bits) = (info.sample_rate, info.channels, info.bits_per_sample);
    if rate == 0 || channels == 0 {
        return Err("not a readable FLAC file: no sample rate".into());
    }
    let mut meters = Meters::new(rate, channels, bits, info.samples)?;
    let mut damage = match read(&mut reader, cancel, |block| meters.add(block)) {
        Ok(()) => None,
        Err(Stop::Damage(damage)) => Some(damage),
        // Nothing wrong with the file, but the measurements would be.
        Err(Stop::Unsupported(what)) => {
            return Err(format!(
                "it uses a rare kind of FLAC that is not supported: {what}"
            ));
        }
        Err(Stop::Cancelled) => return Err("cancelled".into()),
    };
    if let (None, Some(expected)) = (&damage, info.samples)
        && expected != meters.samples
    {
        damage = Some(format!(
            "it ends after {:.1} of {:.1} seconds",
            meters.samples as f64 / f64::from(rate),
            expected as f64 / f64::from(rate),
        ));
    }
    Ok(meters.finish(info.md5sum, damage))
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
    power: Vec<f64>,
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
            power: vec![0.0; analyser.len() / 2],
            analyser,
            frames: 0,
            segments: Vec::new(),
            // Without a length in the file: one every 15 seconds.
            spacing: samples
                .map_or(u64::from(rate) * 15, |n| n / KEPT_SEGMENTS)
                .max(shortest),
        })
    }

    fn add(&mut self, block: &Block) {
        let len = block.duration() as usize;
        // The format in the header holds for the whole file.
        if block.channels() != self.channels {
            return;
        }
        let channels: Vec<&[i32]> = (0..self.channels).map(|c| block.channel(c)).collect();
        let width = self.bits.div_ceil(8) as usize;
        self.bytes.clear();
        for i in 0..len {
            for channel in &channels {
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
                self.analyser.run(sound, |k, p| power[k] += f64::from(p));
                self.frames += 1;
            }
        }
        self.waiting.drain(..used);

        self.keep_segments(&channels, len as u64);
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
            if let Some(segment) = self.segments.last_mut().filter(|_| index < 256) {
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

    fn finish(mut self, md5: [u8; 16], damage: Option<String>) -> Measurements {
        let energy = |s: &Segment| {
            let sides = s.left.iter().chain(&s.right);
            sides.map(|x| x * x).sum::<f32>()
        };
        self.segments
            .sort_by(|a, b| energy(b).total_cmp(&energy(a)));
        self.segments.retain(|s| s.left.len() == SEGMENT_LEN);
        self.segments.truncate(USED_SEGMENTS);

        let frames = f64::from(self.frames.max(1));
        let spectrum: Vec<f32> = self
            .power
            .iter()
            .map(|p| spectrum::to_db(p / frames))
            .collect();
        let edge = (self.frames > 0)
            .then(|| spectrum::steepest_edge(&spectrum, self.rate, 10_000.0, f32::MAX))
            .flatten();
        let drs: Vec<f32> = self.dr.into_iter().filter_map(DrMeter::finish).collect();
        let finite = |x: f64| x.is_finite().then_some(x as f32);
        let full = (1u64 << (self.bits - 1)) as f64;
        let rate = f64::from(self.rate);
        Measurements {
            sample_rate: self.rate,
            channels: self.channels,
            bits: self.bits,
            used_bits: match self.all_bits {
                0 => 0,
                bits => self.bits.saturating_sub(bits.trailing_zeros()),
            },
            seconds: self.samples as f64 / rate,
            checksum: if md5 == [0; 16] {
                Checksum::Missing
            } else if self.md5.finalize()[..] == md5 {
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
            grids: codec_grid::detect(&self.segments),
            spectrum,
        }
    }
}

/// Loudness over time and frequency, one byte per point: 0 is `FLOOR_DB`, 255 is
/// full scale.
pub struct Spectrogram {
    pub width: usize,
    pub height: usize,
    /// Row by row, the highest frequency first.
    pub levels: Vec<u8>,
}

/// Reads the file again for a picture of about `width` columns.
pub fn spectrogram(
    path: &Path,
    width: usize,
    height: usize,
    cancel: &AtomicBool,
) -> Result<Spectrogram, String> {
    let mut reader = open(path)?;
    let info = reader.streaminfo();
    let len = (height * 2).next_power_of_two();
    let mut analyser = Analyser::new(len);
    let scale = 1.0 / (1u64 << (info.bits_per_sample.max(1) - 1)) as f32;
    // A file without a length gets a column for every second.
    let samples = info
        .samples
        .unwrap_or(u64::from(info.sample_rate) * width as u64);
    let per_column = (samples as usize / width).max(1);
    let mut columns: Vec<Vec<f32>> = Vec::new();
    let mut waiting: Vec<[f32; 2]> = Vec::new();
    let mut position = 0;
    let stopped = read(&mut reader, cancel, |block| {
        let right = block.channel(1.min(block.channels() - 1));
        for (&l, &r) in block.channel(0).iter().zip(right) {
            waiting.push([l as f32 * scale, r as f32 * scale]);
        }
        let mut used = 0;
        while waiting.len() - used >= len {
            let column = position / per_column;
            // Four times the picture is plenty for a file with a wrong length.
            if column < width * 4 {
                columns.resize(columns.len().max(column + 1), vec![0.0; height]);
                let out = &mut columns[column];
                analyser.run(&waiting[used..used + len], |k, power| {
                    let row = k * height / (len / 2);
                    out[row] = out[row].max(power);
                });
            }
            used += len;
            position += len;
        }
        waiting.drain(..used);
    });
    if columns.is_empty() {
        return Err(match stopped {
            Err(Stop::Cancelled) => "cancelled".into(),
            Err(Stop::Damage(what)) => what,
            Err(Stop::Unsupported(what)) => format!("not supported: {what}"),
            Ok(()) => "too short".into(),
        });
    }
    let mut levels = Vec::with_capacity(columns.len() * height);
    for row in (0..height).rev() {
        for column in &columns {
            let db = spectrum::to_db(f64::from(column[row]));
            levels.push((255.0 * (1.0 - db / spectrum::FLOOR_DB)).clamp(0.0, 255.0) as u8);
        }
    }
    Ok(Spectrogram {
        width: columns.len(),
        height,
        levels,
    })
}
