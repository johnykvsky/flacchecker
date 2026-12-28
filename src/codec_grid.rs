//! Finds the frame grid that a lossy codec leaves behind.
//!
//! MP3, AAC and Vorbis cut the sound into frames, turn each into frequency
//! coefficients and round most of the weak ones to zero. Doing the same
//! transform again brings those zeros back, but only if it starts at exactly the
//! sample where the encoder did. So every start is tried: untouched sound gives
//! about the same result everywhere, decoded sound has one start that stands out.
//!
//! This needs no cutoff in the spectrum and survives a change of volume. It does
//! not survive resampling.

use crate::mp3_window;
use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::f32::consts::PI;
use std::sync::Arc;

/// Samples in one [`Segment`]: enough for both transforms at every start.
pub const SEGMENT_LEN: usize = 12_288;

const GRANULE: usize = 576;
const BANDS: usize = 32;
const SLOTS: usize = 18;
const MP3_GRANULES: usize = 18;
/// The filter bank bands to look at, about 1.4 to 16 kHz. Lower ones are rarely
/// rounded to zero, higher ones are often empty anyway.
const MP3_BANDS: std::ops::Range<usize> = 2..23;

const AAC_HOP: usize = 1024;
const AAC_FRAMES: usize = 9;
const AAC_BINS: std::ops::Range<usize> = 64..743;

const ENOUGH_SEGMENTS: usize = 3;
const CLEAR_SCORE: f32 = 30.0;

/// Energy of rounding to 16 bits, in units of one 16-bit step. Everything below
/// counts as equally empty.
const NOISE: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Codec {
    Mp3,
    Aac,
    Vorbis,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::Aac => "AAC",
            Self::Vorbis => "Ogg Vorbis",
        }
    }
}

/// How far the best start stands out from the others.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Grid {
    pub codec: Codec,
    /// In units of the usual spread between starts.
    pub score: f32,
    /// First sample of a frame, modulo the frame length.
    pub offset: usize,
}

/// A piece of the file, in units of one 16-bit step.
pub struct Segment {
    /// Position in the file, in samples.
    pub start: u64,
    pub left: Vec<f32>,
    /// Empty for mono.
    pub right: Vec<f32>,
}

/// The best grid for each codec, strongest first. With `threads` it uses several,
/// with the same result.
pub fn detect(segments: &[Segment], threads: bool) -> Vec<Grid> {
    let segments: Vec<_> = segments
        .iter()
        .filter(|s| s.left.len() == SEGMENT_LEN)
        .collect();
    if segments.is_empty() {
        return Vec::new();
    }
    let mp3 = Mp3Bank::new();
    let sine = Mdct::new(|x| (PI * x / 2.0).sin());
    let kaiser = Mdct::kaiser(4.0);
    let vorbis = Mdct::new(|x| (PI / 2.0 * (PI * x / 2.0).sin().powi(2)).sin());

    // Left and middle: joint stereo rounds the middle, plain stereo the left.
    let mut sums = [vec![[0f32; 2]; GRANULE]]
        .into_iter()
        .chain((0..3).map(|_| vec![[0f32; 2]; AAC_HOP]))
        .collect::<Vec<_>>();
    for (done, segment) in segments.into_iter().enumerate() {
        // A clear case needs no more proof.
        if done == ENOUGH_SEGMENTS && best(&sums).first().is_some_and(|g| g.score > CLEAR_SCORE) {
            break;
        }
        let middle: Vec<f32> = if segment.right.is_empty() {
            segment.left.clone()
        } else {
            let pairs = segment.left.iter().zip(&segment.right);
            pairs
                .map(|(l, r)| (l + r) * std::f32::consts::FRAC_1_SQRT_2)
                .collect()
        };
        let fill = &|codec: usize, channel: usize| {
            let sound = [&segment.left, &middle][channel];
            match codec {
                0 => mp3.fill(sound),
                1 => sine.fill(sound),
                2 => kaiser.fill(sound),
                _ => vorbis.fill(sound),
            }
        };
        let jobs = (0..sums.len()).flat_map(|codec| [(codec, 0), (codec, 1)]);
        if threads {
            std::thread::scope(|scope| {
                let jobs = jobs.map(|(codec, channel)| {
                    let job = scope.spawn(move || fill(codec, channel));
                    (codec, channel, job)
                });
                // All have to start before the first one is waited for.
                for (codec, channel, job) in jobs.collect::<Vec<_>>() {
                    match job.join() {
                        Ok(fill) => add(&mut sums[codec], channel, segment.start, &fill),
                        Err(crash) => std::panic::resume_unwind(crash),
                    }
                }
            });
        } else {
            for (codec, channel) in jobs {
                let fill = fill(codec, channel);
                add(&mut sums[codec], channel, segment.start, &fill);
            }
        }
    }
    best(&sums)
}

fn best(sums: &[Vec<[f32; 2]>]) -> Vec<Grid> {
    let mut grids = Vec::new();
    let codecs = [Codec::Mp3, Codec::Aac, Codec::Aac, Codec::Vorbis];
    for (codec, sums) in codecs.into_iter().zip(sums) {
        for channel in 0..2 {
            let fill: Vec<f32> = sums.iter().map(|s| s[channel]).collect();
            let (offset, score) = outlier(&fill);
            grids.push(Grid {
                codec,
                score,
                offset,
            });
        }
    }
    grids.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut seen = Vec::new();
    grids.retain(|g| !seen.contains(&g.codec) && (seen.push(g.codec), true).1);
    grids
}

/// Adds up the segments by position in the file, so that only a grid that runs
/// through the whole file adds up.
fn add(sums: &mut [[f32; 2]], channel: usize, start: u64, fill: &[f32]) {
    let len = sums.len();
    let shift = (start % len as u64) as usize;
    for (i, value) in fill.iter().enumerate() {
        sums[(i + shift) % len][channel] += value;
    }
}

/// `fill` has one start more than the grid: the first one again, a frame later.
/// The sound changed a little in between. Spreading that change over all starts
/// avoids a jump where the end meets the beginning, which would look like a grid.
fn close(mut fill: Vec<f32>) -> Vec<f32> {
    let Some(last) = fill.pop() else { return fill };
    let slope = (last - fill[0]) / fill.len() as f32;
    for (i, value) in fill.iter_mut().enumerate() {
        *value -= slope * i as f32;
    }
    fill
}

/// The base 2 logarithm, off by less than 0.09. Unlike `ln` it runs on several
/// numbers at once.
#[inline]
fn rough_log2(x: f32) -> f32 {
    x.to_bits() as f32 / (1u32 << 23) as f32 - 127.0
}

fn mean_log(lines: &[f32]) -> f32 {
    let mut sums = [0f32; 8];
    let (groups, rest) = lines.as_chunks::<8>();
    for group in groups {
        for (sum, x) in sums.iter_mut().zip(group) {
            *sum += rough_log2(x * x + NOISE);
        }
    }
    let rest: f32 = rest.iter().map(|x| rough_log2(x * x + NOISE)).sum();
    (sums.iter().sum::<f32>() + rest) / lines.len() as f32
}

/// The start with the emptiest coefficients, compared with the starts around it,
/// and by how many times the usual spread.
fn outlier(fill: &[f32]) -> (usize, f32) {
    let n = fill.len();
    let mut around = Vec::with_capacity(28);
    let dips: Vec<f32> = (0..n)
        .map(|i| {
            around.clear();
            // Not the direct neighbours: they are partly aligned too.
            around.extend((3..=16).flat_map(|d| [fill[(i + d) % n], fill[(i + n - d) % n]]));
            median(&mut around) - fill[i]
        })
        .collect();
    let mut sizes: Vec<f32> = dips.iter().map(|d| d.abs()).collect();
    let spread = (median(&mut sizes) * 1.48).max(1e-6);
    let best = (0..n)
        .max_by(|&a, &b| dips[a].total_cmp(&dips[b]))
        .unwrap_or(0);
    (best, dips[best] / spread)
}

fn median(values: &mut [f32]) -> f32 {
    let middle = values.len() / 2;
    *values.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// The first half of an MP3 encoder: 32 bands, then an MDCT in each.
struct Mp3Bank {
    window: [f32; 512],
    /// Per folded input the share of every band.
    bands: [[f32; BANDS]; 33],
    /// Per input the share of every line: this order needs no sums across.
    mdct: [[f32; SLOTS]; SLOTS],
    slope: [f32; 2 * SLOTS],
    butterflies: [(f32, f32); 8],
}

impl Mp3Bank {
    fn new() -> Self {
        let mut window = [0f32; 512];
        for (i, &value) in mp3_window::HALF.iter().enumerate() {
            let value = value as f32 / 65536.0;
            window[i] = value;
            if i > 0 {
                window[512 - i] = if i % 64 == 0 { value } else { -value };
            }
        }
        // White noise has to come out as loud as it went in, so that `NOISE` fits.
        let power: f32 = window.iter().map(|w| w * w).sum::<f32>() / 2.0;
        let scale = 1.0 / power.sqrt();
        window.iter_mut().for_each(|w| *w *= scale);
        let bands = std::array::from_fn(|i| {
            std::array::from_fn(|k| ((2 * k + 1) as f32 * i as f32 * PI / 64.0).cos())
        });
        let mdct = std::array::from_fn(|n| {
            std::array::from_fn(|k| {
                let phase = PI / (4 * SLOTS) as f32 * ((2 * n + 1) * (2 * k + 1)) as f32;
                phase.cos() * (2.0 / SLOTS as f32).sqrt()
            })
        });
        let slope = std::array::from_fn(|n| (PI / 36.0 * (n as f32 + 0.5)).sin());
        let butterflies = [
            -0.6f32, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037,
        ]
        .map(|c| (1.0 / (1.0 + c * c).sqrt(), c / (1.0 + c * c).sqrt()));
        Self {
            window,
            bands,
            mdct,
            slope,
            butterflies,
        }
    }

    /// One step of the filter bank for the 512 samples in `sound`.
    fn split(&self, sound: &[f32], out: &mut [f32; BANDS]) {
        let mut folded = [0f32; 64];
        // Both run backwards in time, so that whole groups can be added at once.
        let groups = self
            .window
            .as_chunks::<64>()
            .0
            .iter()
            .zip(sound.as_rchunks::<64>().1.iter().rev());
        for (window, sound) in groups {
            for ((sum, w), x) in folded.iter_mut().zip(window).zip(sound.iter().rev()) {
                *sum += w * x;
            }
        }
        // The cosine is the same on both sides of 16, and changes its sign at 48.
        let mut inputs = [0f32; 33];
        for (i, x) in folded.iter().enumerate() {
            match i {
                0..=48 => inputs[i.abs_diff(16)] += x,
                _ => inputs[80 - i] -= x,
            }
        }
        out.fill(0.0);
        for (x, band) in inputs.iter().zip(&self.bands) {
            for (out, share) in out.iter_mut().zip(band) {
                *out += x * share;
            }
        }
    }

    /// How full the coefficients are for each of the 576 possible starts.
    fn fill(&self, sound: &[f32]) -> Vec<f32> {
        let mut fill = vec![0f32; GRANULE + 1];
        let slots = (MP3_GRANULES + 2) * SLOTS;
        let mut split = vec![[0f32; BANDS]; slots];
        for fine in 0..BANDS {
            for (slot, out) in split.iter_mut().enumerate() {
                let at = fine + slot * BANDS;
                self.split(&sound[at..at + 512], out);
            }
            for coarse in 0..if fine == 0 { SLOTS + 1 } else { SLOTS } {
                let mut sum = 0.0;
                for granule in 0..MP3_GRANULES {
                    let at = coarse + granule * SLOTS;
                    sum += self.granule(&split[at..at + 2 * SLOTS]);
                }
                fill[coarse * BANDS + fine] = sum / MP3_GRANULES as f32;
            }
        }
        close(fill)
    }

    fn granule(&self, slots: &[[f32; BANDS]]) -> f32 {
        let mut lines = [[0f32; SLOTS]; BANDS];
        let first = MP3_BANDS.start - 1;
        for band in first..=MP3_BANDS.end {
            let mut input = [0f32; 2 * SLOTS];
            for (n, (x, slot)) in input.iter_mut().zip(slots).enumerate() {
                // Odd bands come out mirrored.
                *x = if band % 2 == 1 && n % 2 == 1 {
                    -slot[band]
                } else {
                    slot[band]
                };
            }
            let mut folded = [0f32; SLOTS];
            for (x, slope) in input.iter_mut().zip(&self.slope) {
                *x *= slope;
            }
            fold(&input, &mut folded);
            for (x, row) in folded.iter().zip(&self.mdct) {
                for (line, share) in lines[band].iter_mut().zip(row) {
                    *line += x * share;
                }
            }
        }
        for band in first..MP3_BANDS.end {
            for (i, (cs, ca)) in self.butterflies.iter().enumerate() {
                let (down, up) = (lines[band][SLOTS - 1 - i], lines[band + 1][i]);
                lines[band][SLOTS - 1 - i] = down * cs + up * ca;
                lines[band + 1][i] = up * cs - down * ca;
            }
        }
        mean_log(lines[MP3_BANDS].as_flattened())
    }
}

/// Folds two halves of an MDCT frame into one, so that a DCT-IV finishes it.
#[inline]
fn fold(frame: &[f32], out: &mut [f32]) {
    let half = out.len() / 2;
    let (rising, falling) = frame.split_at(2 * half);
    let (first, second) = out.split_at_mut(half);
    let pairs = falling[..half].iter().rev().zip(&falling[half..]);
    for (out, (a, b)) in first.iter_mut().zip(pairs) {
        *out = -a - b;
    }
    let pairs = rising[..half].iter().zip(rising[half..].iter().rev());
    for (out, (a, b)) in second.iter_mut().zip(pairs) {
        *out = a - b;
    }
}

/// The transform of AAC and Vorbis; they differ in the window.
struct Mdct {
    window: Vec<f32>,
    /// Turns the numbers before and after the FFT.
    twist: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
}

impl Mdct {
    /// `window` gives the rising half: its argument runs from 0 to 1.
    fn new(window: impl Fn(f32) -> f32) -> Self {
        let half: Vec<f32> = (0..AAC_HOP)
            .map(|n| window((n as f32 + 0.5) / AAC_HOP as f32))
            .collect();
        Self::with(&half)
    }

    fn kaiser(alpha: f64) -> Self {
        let bessel = |x: f64| {
            let (mut sum, mut term) = (1.0, 1.0);
            for k in 1..50 {
                term *= (x / 2.0 / f64::from(k)).powi(2);
                sum += term;
            }
            sum
        };
        let mut total = 0.0;
        let sums: Vec<f64> = (0..=AAC_HOP)
            .map(|n| {
                let x = 2.0 * n as f64 / AAC_HOP as f64 - 1.0;
                total += bessel(std::f64::consts::PI * alpha * (1.0 - x * x).max(0.0).sqrt());
                total
            })
            .collect();
        let half: Vec<f32> = sums[..AAC_HOP]
            .iter()
            .map(|s| (s / total).sqrt() as f32)
            .collect();
        Self::with(&half)
    }

    fn with(half: &[f32]) -> Self {
        let scale = (2.0 / AAC_HOP as f32).sqrt();
        let quarter = AAC_HOP / 2;
        Self {
            window: half
                .iter()
                .chain(half.iter().rev())
                .map(|w| w * scale)
                .collect(),
            twist: (0..quarter)
                .map(|n| {
                    Complex32::from_polar(1.0, -PI * (4 * n + 1) as f32 / (4 * AAC_HOP) as f32)
                })
                .collect(),
            fft: FftPlanner::new().plan_fft_forward(quarter),
        }
    }

    /// The coefficients of one frame of `2 * AAC_HOP` samples.
    fn transform(&self, sound: &[f32], work: &mut Work) {
        // The steps around the FFT take longer than the FFT itself. Iterators let
        // the compiler work on several numbers at once, indexes do not.
        let inputs = sound.iter().zip(&self.window);
        for (out, (x, w)) in work.windowed.iter_mut().zip(inputs) {
            *out = x * w;
        }
        fold(&work.windowed, &mut work.folded);
        let front = work.folded.as_chunks::<2>().0.iter();
        let back = work.folded.as_chunks::<2>().0.iter().rev();
        let twisted = work.fft.iter_mut().zip(&self.twist);
        for ((z, twist), (front, back)) in twisted.zip(front.zip(back)) {
            *z = Complex32::new(front[0], back[1]) * twist;
        }
        self.fft
            .process_with_scratch(&mut work.fft, &mut work.scratch);
        for (z, twist) in work.fft.iter_mut().zip(&self.twist) {
            *z *= twist;
        }
        let lines = work.lines.as_chunks_mut::<2>().0.iter_mut();
        for (line, (z, mirror)) in lines.zip(work.fft.iter().zip(work.fft.iter().rev())) {
            *line = [z.re, -mirror.im];
        }
    }

    /// How full the coefficients are for each of the 1024 possible starts.
    fn fill(&self, sound: &[f32]) -> Vec<f32> {
        let mut work = Work {
            windowed: vec![0.0; 2 * AAC_HOP],
            folded: vec![0.0; AAC_HOP],
            fft: vec![Complex32::default(); AAC_HOP / 2],
            scratch: vec![Complex32::default(); self.fft.get_inplace_scratch_len()],
            lines: vec![0.0; AAC_HOP],
        };
        let frames = (0..=AAC_HOP).map(|start| {
            let sum: f32 = (0..AAC_FRAMES)
                .map(|frame| {
                    self.transform(&sound[start + frame * AAC_HOP..], &mut work);
                    mean_log(&work.lines[AAC_BINS])
                })
                .sum();
            sum / AAC_FRAMES as f32
        });
        close(frames.collect())
    }
}

/// Memory that every transform needs.
struct Work {
    windowed: Vec<f32>,
    folded: Vec<f32>,
    fft: Vec<Complex32>,
    scratch: Vec<Complex32>,
    lines: Vec<f32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(len: usize) -> Vec<f32> {
        let mut state = 1u32;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                state as f32 / u32::MAX as f32 * 2000.0 - 1000.0
            })
            .collect()
    }

    /// The textbook formula.
    fn slow_mdct(mdct: &Mdct, sound: &[f32], k: usize) -> f32 {
        let n0 = AAC_HOP as f64 / 2.0 + 0.5;
        let each = sound.iter().zip(&mdct.window).enumerate();
        each.map(|(n, (x, w))| {
            let phase = std::f64::consts::PI / AAC_HOP as f64 * (n as f64 + n0) * (k as f64 + 0.5);
            f64::from(x * w) * phase.cos()
        })
        .sum::<f64>() as f32
    }

    fn work(mdct: &Mdct) -> Work {
        Work {
            windowed: vec![0.0; 2 * AAC_HOP],
            folded: vec![0.0; AAC_HOP],
            fft: vec![Complex32::default(); AAC_HOP / 2],
            scratch: vec![Complex32::default(); mdct.fft.get_inplace_scratch_len()],
            lines: vec![0.0; AAC_HOP],
        }
    }

    #[test]
    fn the_fast_transform_matches_the_formula() {
        let mdct = Mdct::kaiser(4.0);
        let sound = noise(2 * AAC_HOP);
        let mut work = work(&mdct);
        mdct.transform(&sound, &mut work);
        for k in [0, 1, 77, 500, 1023] {
            let slow = slow_mdct(&mdct, &sound, k);
            assert!(
                (work.lines[k] - slow).abs() < 1.0,
                "{k}: {} {slow}",
                work.lines[k]
            );
        }
    }

    /// Codes noise the way AAC does and finds out where it started.
    #[test]
    fn finds_rounded_coefficients_and_their_start() {
        let mdct = Mdct::new(|x| (PI * x / 2.0).sin());
        let source = noise(SEGMENT_LEN + 4 * AAC_HOP);
        let mut decoded = vec![0f32; source.len()];
        let mut work = work(&mdct);
        for start in (0..source.len() - 2 * AAC_HOP).step_by(AAC_HOP) {
            mdct.transform(&source[start..], &mut work);
            // Most lines are lost, as at a low bitrate.
            work.lines.iter_mut().for_each(|x| {
                if x.abs() < 700.0 {
                    *x = 0.0;
                }
            });
            // The inverse, straight from the formula, for the lines that are left.
            for (k, line) in work.lines.iter().enumerate().filter(|(_, x)| **x != 0.0) {
                let step = std::f64::consts::PI / AAC_HOP as f64 * (k as f64 + 0.5);
                let first = step * (AAC_HOP as f64 / 2.0 + 0.5);
                for (n, w) in mdct.window.iter().enumerate() {
                    decoded[start + n] += line * w * (first + step * n as f64).cos() as f32;
                }
            }
        }
        // Cut somewhere, and rounded to whole steps like any 16-bit file.
        let cut = AAC_HOP + 300;
        let piece = |sound: &[f32]| Segment {
            start: 5000,
            left: sound[cut..cut + SEGMENT_LEN]
                .iter()
                .map(|x| x.round())
                .collect(),
            right: Vec::new(),
        };
        let grids = |threads| {
            let grids = detect(&[piece(&decoded)], threads);
            let exact = |g: &Grid| (g.codec, g.score.to_bits(), g.offset);
            grids.iter().map(exact).collect::<Vec<_>>()
        };
        assert_eq!(grids(true), grids(false));
        let best = detect(&[piece(&decoded)], true)[0];
        assert_eq!(best.codec, Codec::Aac);
        assert!(best.score > 50.0, "{best:?}");
        assert_eq!(best.offset, (5000 + AAC_HOP - 300) % AAC_HOP);
        let clean = detect(&[piece(&source)], false)[0];
        assert!(clean.score < 7.0, "{clean:?}");
    }

    #[test]
    fn too_little_sound_is_no_problem() {
        assert!(detect(&[], false).is_empty());
        let short = Segment {
            start: 0,
            left: vec![1.0; 100],
            right: vec![],
        };
        assert!(detect(&[short], false).is_empty());
    }
}
