//! Loudness range, clipping and holes in the sound.

use std::collections::VecDeque;

/// DR as the "TT Dynamic Range Meter" defines it, for one channel: the second
/// highest peak against the loudest fifth, in blocks of 3 seconds.
#[derive(Default)]
pub struct DrMeter {
    block: usize,
    filled: usize,
    energy: f64,
    peak: f32,
    blocks: Vec<(f64, f32)>,
}

impl DrMeter {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            block: sample_rate as usize * 3,
            ..Self::default()
        }
    }

    pub fn add(&mut self, samples: &[f32]) {
        for &x in samples {
            self.energy += f64::from(x * x);
            self.peak = self.peak.max(x.abs());
            self.filled += 1;
            if self.filled == self.block {
                self.end_block();
            }
        }
    }

    fn end_block(&mut self) {
        let mean = self.energy / self.filled as f64;
        self.blocks.push(((2.0 * mean).sqrt(), self.peak));
        (self.filled, self.energy, self.peak) = (0, 0.0, 0.0);
    }

    /// Nothing for silence.
    pub fn finish(mut self) -> Option<f32> {
        if self.filled > self.block / 2 || (self.blocks.is_empty() && self.filled > 0) {
            self.end_block();
        }
        self.blocks.sort_by(|a, b| b.0.total_cmp(&a.0));
        let loud = &self.blocks[..self.blocks.len().div_ceil(5)];
        let mean = loud.iter().map(|b| b.0 * b.0).sum::<f64>() / loud.len() as f64;
        let mut peaks: Vec<f32> = self.blocks.iter().map(|b| b.1).collect();
        peaks.sort_by(|a, b| b.total_cmp(a));
        let peak = f64::from(*peaks.get(1).or(peaks.first())?);
        (mean > 0.0 && peak > 0.0).then(|| (20.0 * (peak / mean.sqrt()).log10()) as f32)
    }
}

/// Counts flat tops: several samples in a row at the highest level of the file.
#[derive(Default)]
pub struct ClipMeter {
    high: Side,
    low: Side,
}

#[derive(Default)]
struct Side {
    top: i32,
    run: u32,
    tops: u32,
}

impl Side {
    fn add(&mut self, x: i32) {
        if x > self.top {
            *self = Self {
                top: x,
                run: 1,
                tops: 0,
            };
        } else if x == self.top && x > 0 {
            self.run += 1;
            // Counted once, when the run is long enough.
            self.tops += u32::from(self.run == 4);
        } else {
            self.run = 0;
        }
    }
}

impl ClipMeter {
    pub fn add(&mut self, samples: &[i32]) {
        for &x in samples {
            self.high.add(x);
            self.low.add(x.saturating_neg());
        }
    }

    pub fn finish(&self) -> u32 {
        self.high.tops + self.low.tops
    }
}

/// Samples next to a hole that have to be loud.
const EDGE: usize = 64;
const SHORTEST_HOLE: u64 = 32;

/// Finds short stretches of exact silence that start and end in loud sound, as a
/// bad rip or a lost buffer leaves them.
#[derive(Default)]
pub struct HoleFinder {
    longest: u64,
    position: u64,
    zeros: u64,
    before: VecDeque<f32>,
    /// A hole waiting for enough sound after it: start, energy, samples.
    open: Option<(u64, f32, usize)>,
    holes: Vec<u64>,
}

impl HoleFinder {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            longest: u64::from(sample_rate),
            ..Self::default()
        }
    }

    /// `level` is the energy of one moment, over all channels.
    pub fn add(&mut self, level: f32) {
        // -40 dB on average.
        const LOUD: f32 = EDGE as f32 * 1e-4;
        if level == 0.0 {
            self.zeros += 1;
        } else {
            if (SHORTEST_HOLE..=self.longest).contains(&self.zeros)
                && self.before.len() == EDGE
                && self.before.iter().sum::<f32>() > LOUD
            {
                self.open = Some((self.position - self.zeros, 0.0, 0));
            }
            if self.zeros >= SHORTEST_HOLE {
                self.before.clear();
            }
            self.zeros = 0;
            if self.before.len() == EDGE {
                self.before.pop_front();
            }
            self.before.push_back(level);
        }
        if let Some((start, energy, samples)) = &mut self.open {
            *energy += level;
            *samples += 1;
            if *samples == EDGE {
                if *energy > LOUD {
                    self.holes.push(*start);
                }
                self.open = None;
            }
        }
        self.position += 1;
    }

    /// Goes on after `samples` that could not be read. They are no hole.
    pub fn skip(&mut self, samples: u64) {
        self.position += samples;
        self.zeros = 0;
        self.before.clear();
        self.open = None;
    }

    /// Where the holes start, in samples.
    pub fn finish(self) -> Vec<u64> {
        self.holes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(len: usize) -> impl Iterator<Item = f32> {
        (0..len).map(|i| (i as f32 * 0.05).sin() * 0.5)
    }

    #[test]
    fn a_sine_has_no_dynamics() {
        let mut meter = DrMeter::new(1000);
        meter.add(&sine(30_000).collect::<Vec<_>>());
        assert!(meter.finish().unwrap().abs() < 0.1);
    }

    #[test]
    fn silence_and_nothing_have_no_dr() {
        assert_eq!(DrMeter::new(1000).finish(), None);
        let mut meter = DrMeter::new(1000);
        meter.add(&[0.0; 5000]);
        assert_eq!(meter.finish(), None);
    }

    #[test]
    fn flat_tops_are_clipping() {
        let mut clipped = ClipMeter::default();
        let mut clean = ClipMeter::default();
        for x in sine(20_000) {
            clean.add(&[(x * 30_000.0) as i32]);
            clipped.add(&[(x * 60_000.0).clamp(-20_000.0, 20_000.0) as i32]);
        }
        assert!(clipped.finish() > 100);
        assert!(clean.finish() < 10);
    }

    #[test]
    fn finds_a_hole_but_not_a_pause() {
        let mut holes = HoleFinder::new(44_100);
        let mut fade = HoleFinder::new(44_100);
        for (i, x) in sine(20_000).enumerate() {
            let hole = (10_000..10_500).contains(&i);
            holes.add(if hole { 0.0 } else { x * x + 1e-9 });
            // Quiet around the same hole.
            let near = (i as f32 - 10_250.0).abs() < 1000.0;
            let x = if near { x * 0.001 } else { x };
            fade.add(if hole { 0.0 } else { x * x + 1e-9 });
        }
        assert_eq!(holes.finish(), [10_000]);
        assert!(fade.finish().is_empty());
    }
}
