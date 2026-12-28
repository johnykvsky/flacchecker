//! What the measurements mean.
//!
//! The limits come from `calibration/`: run it again after changing them, or
//! after changing how something is measured.

use crate::analysis::{Checksum, Measurements};
use serde::Serialize;

/// A frame grid this clear is proof. Untouched files stay below 5.5.
const GRID_PROOF: f32 = 8.0;
const GRID_HINT: f32 = 6.5;
/// Untouched files fall by up to 14 dB, except near the end of the spectrum,
/// where the filter of every converter shows.
const EDGE_DROP: f32 = 18.0;
const CONVERTER_HZ: f32 = 20_600.0;
/// The edges that CD and 48 kHz sources leave in a file with a higher rate. The
/// filter of a resampler reaches a little beyond the 24 kHz.
const UPSAMPLED_HZ: std::ops::Range<f32> = 19_000.0..28_000.0;
const UPSAMPLED_DROP: f32 = 15.0;
const MANY_CLIPS: u32 = 10;

/// From worst to best, then those that were not judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum Verdict {
    Lossy,
    Damaged,
    FakeHiRes,
    Suspicious,
    Unclear,
    Clean,
    /// No fake: it does not claim to be lossless.
    LossyFormat,
}

impl Verdict {
    /// From worst to best.
    pub const ALL: [Self; 7] = [
        Self::Lossy,
        Self::Damaged,
        Self::FakeHiRes,
        Self::Suspicious,
        Self::Unclear,
        Self::Clean,
        Self::LossyFormat,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Lossy => "Fake: was lossy",
            Self::Damaged => "Damaged",
            Self::FakeHiRes => "Fake hi-res",
            Self::Suspicious => "Suspicious",
            Self::Unclear => "Cannot tell",
            Self::Clean => "Looks lossless",
            Self::LossyFormat => "Lossy format",
        }
    }

    /// One line for the help.
    pub fn meaning(self) -> &'static str {
        match self {
            Self::Lossy => "Made from an MP3, AAC or Ogg Vorbis file. Strong evidence.",
            Self::Damaged => "Broken, incomplete, or changed after encoding.",
            Self::FakeHiRes => "CD quality, upsampled or padded to 24 bits.",
            Self::Suspicious => "Weak signs of a lossy source. Look at the spectrogram.",
            Self::Unclear => "Too short, too quiet or too heavily clipped.",
            Self::Clean => "No traces found. This is not a proof.",
            Self::LossyFormat => "An MP3, AAC or Ogg Vorbis file. Nothing to find out.",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    /// The reasons for the verdict, most important first.
    pub reasons: Vec<String>,
    /// About the mastering and the rip. They do not change the verdict.
    pub notes: Vec<String>,
    pub measured: Measurements,
}

pub fn judge(m: Measurements) -> Report {
    if m.lossy {
        return lossy(m);
    }
    let mut found: Vec<(Verdict, String)> = Vec::new();
    let grid = m.grids.first();
    if let Some(grid) = grid.filter(|g| g.score >= GRID_HINT) {
        let name = grid.codec.name();
        found.push(if grid.score >= GRID_PROOF {
            let text = format!(
                "The sound carries the frame grid of an {name} encoder: it was decoded \
                 from {name}. (Strength {:.0}; untouched files stay below 6.)",
                grid.score
            );
            (Verdict::Lossy, text)
        } else {
            let text = format!("There is a weak trace of an {name} frame grid.");
            (Verdict::Suspicious, text)
        });
    }
    let hi_res = m.sample_rate > 50_000;
    if let Some(edge) = m.edge {
        let khz = edge.hz / 1000.0;
        let drop = edge.drop_db;
        if hi_res && edge.drop_db >= UPSAMPLED_DROP && UPSAMPLED_HZ.contains(&edge.hz) {
            let text = format!(
                "The sound ends at {khz:.1} kHz ({drop:.0} dB drop), although {} kHz files \
                 reach {} kHz. It was probably upsampled.",
                f64::from(m.sample_rate) / 1000.0,
                f64::from(m.sample_rate) / 2000.0,
            );
            found.push((Verdict::FakeHiRes, text));
        } else if edge.drop_db >= EDGE_DROP && edge.hz < CONVERTER_HZ {
            let text = format!(
                "The sound is cut off at {khz:.1} kHz ({drop:.0} dB drop). Lossy encoders do \
                 that, but so do some old recorders and 32 kHz sources."
            );
            found.push((Verdict::Suspicious, text));
        }
    }
    if m.used_bits > 0 && m.used_bits <= 16 && m.bits > 16 {
        let text = format!(
            "Only {} of {} bits are used: a {0}-bit source was padded.",
            m.used_bits, m.bits
        );
        found.push((Verdict::FakeHiRes, text));
    }
    if let Some(damage) = &m.damage {
        // Some messages of the decoder end with a full stop, some do not.
        let damage = damage.trim_end_matches('.');
        found.push((Verdict::Damaged, format!("The file is damaged: {damage}.")));
    } else if m.checksum == Checksum::Differs {
        let text = "The sound does not match the checksum in the file: it changed after encoding.";
        found.push((Verdict::Damaged, text.into()));
    }
    // Clear findings hold for a short file too.
    if grid.is_none() {
        let text = "Too short to look for traces of an encoder.";
        found.push((Verdict::Unclear, text.into()));
    } else if m.lufs.is_none_or(|l| l < -60.0) {
        found.push((Verdict::Unclear, "Too quiet to judge.".into()));
    }
    // Every counted peak is at least 4 samples long.
    let samples = m.seconds * f64::from(m.sample_rate * m.channels);
    if f64::from(m.clipped) * 4.0 > samples * 0.1 {
        let text = "Clipped so heavily that it would hide the traces of an encoder.";
        found.push((Verdict::Unclear, text.into()));
    }
    found.sort_by_key(|(verdict, _)| *verdict);
    let verdict = found.first().map_or(Verdict::Clean, |f| f.0);
    let mut reasons: Vec<String> = found.into_iter().map(|f| f.1).collect();
    if reasons.is_empty() {
        reasons.push("No traces of lossy compression, upsampling or damage.".into());
    }
    Report {
        verdict,
        reasons,
        notes: notes(&m),
        measured: m,
    }
}

/// Only whether it is damaged: the rest is known from the format.
fn lossy(m: Measurements) -> Report {
    let about = format!("{} is a lossy format.", m.format);
    let (verdict, reasons) = match &m.damage {
        Some(damage) => {
            let damage = damage.trim_end_matches('.');
            let text = format!("The file is damaged: {damage}.");
            (Verdict::Damaged, vec![text, about])
        }
        None => (Verdict::LossyFormat, vec![about]),
    };
    Report {
        verdict,
        reasons,
        notes: notes(&m),
        measured: m,
    }
}

fn notes(m: &Measurements) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(dr) = m.dr {
        let word = match dr.round() as i32 {
            12.. => "wide dynamics",
            8..12 => "average dynamics",
            _ => "strongly compressed dynamics",
        };
        notes.push(format!("DR{:.0}: {word}.", dr.max(0.0)));
    }
    if m.clipped >= MANY_CLIPS {
        notes.push(format!("Clipping: {} flat peaks.", m.clipped));
    }
    if !m.holes.is_empty() && !m.lossy {
        let times: Vec<_> = m.holes.iter().take(5).map(|s| time(*s)).collect();
        let more = if m.holes.len() > 5 { ", …" } else { "" };
        notes.push(format!(
            "Possible rip errors, sudden holes in the sound: {} (at {}{more}).",
            m.holes.len(),
            times.join(", ")
        ));
    }
    if m.fake_stereo {
        notes.push("Both channels are identical: mono stored as stereo.".into());
    }
    if m.checksum == Checksum::Missing && !m.lossy {
        notes.push("The file has no checksum, so silent damage would not show.".into());
    }
    notes
}

/// Such as "24bit/96kHz". Files other than FLAC start with their format.
pub fn format_name(m: &Measurements) -> String {
    let rate = f64::from(m.sample_rate) / 1000.0;
    match m.format {
        // The bits of a decoder say nothing about the file.
        format if m.lossy => format!("{format} {rate}kHz"),
        "FLAC" => format!("{}bit/{rate}kHz", m.bits),
        format => format!("{format} {}bit/{rate}kHz", m.bits),
    }
}

pub fn time(seconds: f64) -> String {
    let seconds = seconds as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec_grid::{Codec, Grid};
    use crate::spectrum::Edge;

    fn clean() -> Measurements {
        Measurements {
            format: "FLAC",
            lossy: false,
            sample_rate: 44_100,
            channels: 2,
            bits: 16,
            used_bits: 16,
            seconds: 200.0,
            checksum: Checksum::Matches,
            damage: None,
            peak_db: Some(-0.1),
            dr: Some(12.0),
            lufs: Some(-14.0),
            loudness_range: Some(6.0),
            clipped: 0,
            holes: vec![],
            fake_stereo: false,
            edge: edge(21_400.0, 40.0),
            grids: grid(4.0),
            spectrum: vec![],
            sides: Default::default(),
        }
    }

    fn edge(hz: f32, drop_db: f32) -> Option<Edge> {
        Some(Edge {
            hz,
            drop_db,
            above_db: -120.0,
        })
    }

    fn grid(score: f32) -> Vec<Grid> {
        vec![Grid {
            codec: Codec::Mp3,
            score,
            offset: 0,
        }]
    }

    #[test]
    fn the_filter_of_a_converter_is_fine() {
        assert_eq!(judge(clean()).verdict, Verdict::Clean);
    }

    #[test]
    fn a_grid_is_proof_and_a_cutoff_is_not() {
        let mut m = clean();
        m.edge = edge(16_000.0, 40.0);
        assert_eq!(judge(m.clone()).verdict, Verdict::Suspicious);
        m.grids = grid(90.0);
        let report = judge(m);
        assert_eq!(report.verdict, Verdict::Lossy);
        assert!(report.reasons[0].contains("MP3") && report.reasons.len() == 2);
    }

    #[test]
    fn a_lossy_format_is_no_fake() {
        let mut m = clean();
        (m.format, m.lossy) = ("MP3", true);
        (m.edge, m.checksum) = (edge(16_000.0, 40.0), Checksum::Missing);
        let report = judge(m.clone());
        assert_eq!(report.verdict, Verdict::LossyFormat);
        assert_eq!(report.reasons, ["MP3 is a lossy format."]);
        assert!(!report.notes.iter().any(|n| n.contains("checksum")));
        m.damage = Some("it ends early".into());
        assert_eq!(judge(m).verdict, Verdict::Damaged);
    }

    #[test]
    fn recognises_fake_hi_res() {
        let mut m = clean();
        (m.bits, m.used_bits) = (24, 16);
        assert_eq!(judge(m).verdict, Verdict::FakeHiRes);
        let mut m = clean();
        m.sample_rate = 96_000;
        m.edge = edge(22_000.0, 40.0);
        assert_eq!(judge(m).verdict, Verdict::FakeHiRes);
    }

    #[test]
    fn a_resampler_may_reach_beyond_the_old_limit() {
        let mut m = clean();
        m.sample_rate = 96_000;
        m.edge = edge(25_500.0, 20.0);
        assert_eq!(judge(m.clone()).verdict, Verdict::FakeHiRes);
        // The converter of a real 96 kHz recording, and one made from a tape.
        for (hz, drop) in [(45_000.0, 40.0), (14_300.0, 16.6)] {
            m.edge = edge(hz, drop);
            assert_eq!(judge(m.clone()).verdict, Verdict::Clean);
        }
    }

    #[test]
    fn the_format_has_units() {
        let mut m = clean();
        assert_eq!(format_name(&m), "16bit/44.1kHz");
        (m.bits, m.sample_rate) = (24, 48_000);
        assert_eq!(format_name(&m), "24bit/48kHz");
        m.format = "ALAC";
        assert_eq!(format_name(&m), "ALAC 24bit/48kHz");
        (m.format, m.lossy) = ("MP3", true);
        assert_eq!(format_name(&m), "MP3 48kHz");
    }

    #[test]
    fn a_damage_message_ends_with_one_full_stop() {
        for text in ["one more byte", "one more byte."] {
            let mut m = clean();
            m.damage = Some(text.into());
            assert_eq!(judge(m).reasons, ["The file is damaged: one more byte."]);
        }
    }

    #[test]
    fn damage_and_silence_are_told() {
        let mut m = clean();
        m.checksum = Checksum::Differs;
        assert_eq!(judge(m).verdict, Verdict::Damaged);
        let mut m = clean();
        m.clipped = 1_000_000;
        assert_eq!(judge(m).verdict, Verdict::Unclear);
        let mut m = clean();
        m.grids.clear();
        assert_eq!(judge(m).verdict, Verdict::Unclear);
    }
}
