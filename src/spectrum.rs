//! The average spectrum, where it ends, and the picture over time.

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};
use serde::Serialize;
use std::f32::consts::PI;
use std::sync::Arc;

/// Nothing in a FLAC file is quieter than this.
pub const FLOOR_DB: f32 = -150.0;

/// The FFT length that gives about 11 Hz per line, whatever the sample rate.
pub fn fft_len(sample_rate: u32) -> usize {
    (sample_rate as usize / 12).next_power_of_two().max(1024)
}

/// Turns pieces of sound into power per frequency.
pub struct Analyser {
    window: Vec<f32>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
    fft: Arc<dyn Fft<f32>>,
}

impl Analyser {
    pub fn new(len: usize) -> Self {
        // Blackman-Harris: a steep edge must not smear into its surroundings.
        let window: Vec<f32> = (0..len)
            .map(|i| {
                let x = 2.0 * PI * i as f32 / len as f32;
                0.35875 - 0.48829 * x.cos() + 0.14128 * (2.0 * x).cos() - 0.01168 * (3.0 * x).cos()
            })
            .collect();
        // A full scale sine reads 0 dB.
        let scale = 2.0 / window.iter().sum::<f32>();
        let fft = FftPlanner::new().plan_fft_forward(len);
        Self {
            window: window.iter().map(|w| w * scale).collect(),
            buffer: vec![Complex32::default(); len],
            scratch: vec![Complex32::default(); fft.get_inplace_scratch_len()],
            fft,
        }
    }

    pub fn len(&self) -> usize {
        self.window.len()
    }

    pub fn is_empty(&self) -> bool {
        self.window.is_empty()
    }

    /// Calls `each` with the power of every line, the mean of two channels.
    pub fn run(&mut self, sound: &[[f32; 2]], mut each: impl FnMut(usize, f32)) {
        self.transform(sound);
        let len = self.buffer.len();
        for k in 0..len / 2 {
            let mirror = self.buffer[(len - k) % len];
            each(k, (self.buffer[k].norm_sqr() + mirror.norm_sqr()) / 4.0);
        }
    }

    /// Like `run`, but with the mean, the first and the second channel.
    pub fn run_apart(&mut self, sound: &[[f32; 2]], mut each: impl FnMut(usize, [f32; 3])) {
        self.transform(sound);
        let len = self.buffer.len();
        for k in 0..len / 2 {
            let (line, mirror) = (self.buffer[k], self.buffer[(len - k) % len]);
            let mean = (line.norm_sqr() + mirror.norm_sqr()) / 4.0;
            // Both channels went through one FFT, as the two parts of a complex
            // number. This takes them apart again.
            let first = (line + mirror.conj()).norm_sqr() / 4.0;
            let second = (line - mirror.conj()).norm_sqr() / 4.0;
            each(k, [mean, first, second]);
        }
    }

    fn transform(&mut self, sound: &[[f32; 2]]) {
        for ((out, x), window) in self.buffer.iter_mut().zip(sound).zip(&self.window) {
            *out = Complex32::new(x[0], x[1]) * window;
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
    }
}

pub fn to_db(power: f64) -> f32 {
    ((10.0 * power.max(1e-30).log10()) as f32).max(FLOOR_DB)
}

/// The place where the spectrum falls off most steeply.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Edge {
    pub hz: f32,
    /// How much quieter it is just above than just below.
    pub drop_db: f32,
    /// Level just above, in dBFS per line.
    pub above_db: f32,
}

/// Looks for the steepest edge between `from` and `to` Hz. `spectrum` is in dB
/// and evenly spaced from 0 to half the sample rate.
pub fn steepest_edge(spectrum: &[f32], sample_rate: u32, from: f32, to: f32) -> Option<Edge> {
    let step = sample_rate as f32 / 2.0 / spectrum.len() as f32;
    let line = |hz: f32| (hz / step).round() as usize;
    // The gap leaves room for the slope of an encoder's filter.
    let (gap, width) = (line(150.0), line(500.0).max(1));
    let mut sums = vec![0f64];
    for db in spectrum {
        sums.push(sums.last().unwrap_or(&0.0) + f64::from(*db));
    }
    let mean = |a: usize, b: usize| ((sums[b] - sums[a]) / (b - a) as f64) as f32;
    let first = line(from).max(gap + width);
    let last = line(to).min(spectrum.len().saturating_sub(gap + width));
    (first..last)
        .map(|k| {
            let above_db = mean(k + gap, k + gap + width);
            Edge {
                hz: k as f32 * step,
                drop_db: mean(k - gap - width, k - gap) - above_db,
                above_db,
            }
        })
        .max_by(|a, b| a.drop_db.total_cmp(&b.drop_db))
}

/// Shrinks a spectrum for drawing. The loudest line of each group stays visible.
pub fn shrink(spectrum: &[f32], points: usize) -> Vec<f32> {
    let group = spectrum.len().div_ceil(points).max(1);
    spectrum
        .chunks(group)
        .map(|c| c.iter().copied().fold(FLOOR_DB, f32::max))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_scale_sine_reads_zero_db() {
        let mut analyser = Analyser::new(4096);
        let sound: Vec<_> = (0..4096)
            .map(|i| [(2.0 * PI * i as f32 * 100.0 / 4096.0).sin(); 2])
            .collect();
        let mut lines = vec![0.0; 2048];
        analyser.run(&sound, |k, power| lines[k] = to_db(f64::from(power)));
        assert!(lines[100].abs() < 0.1, "{}", lines[100]);
        assert!(lines[200] < -85.0);
    }

    #[test]
    fn finds_the_edge() {
        let spectrum: Vec<f32> = (0..2048)
            .map(|k| if k < 1486 { -60.0 } else { -110.0 })
            .collect();
        let edge = steepest_edge(&spectrum, 44_100, 10_000.0, 22_000.0).unwrap();
        assert!((edge.hz - 16_000.0).abs() < 200.0, "{edge:?}");
        assert!((edge.drop_db - 50.0).abs() < 1.0);
    }

    #[test]
    fn short_input_is_no_problem() {
        assert!(steepest_edge(&[], 44_100, 1.0, 2.0).is_none());
        assert!(steepest_edge(&[0.0; 2], 8000, 1.0, 20_000.0).is_none());
        let flat = steepest_edge(&[0.0; 3], 8000, 1.0, 20_000.0);
        assert!(flat.is_none_or(|e| e.drop_db == 0.0));
    }
}
