//! Opens any supported file. FLAC, WavPack and APE have readers of their own, the rest
//! is decoded by Symphonia.

use crate::ape::Ape;
use crate::reader::{Cancelled, Damage, Reader};
use crate::wavpack::WavPack;
use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use symphonia::core::audio::GenericAudioBufferRef;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known as codec;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, Track, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// What to look for in folders.
pub const EXTENSIONS: [&str; 13] = [
    "flac", "wv", "ape", "wav", "aif", "aiff", "aifc", "m4a", "mp3", "mp2", "aac", "ogg", "oga",
];

/// Decoded lossy sound has no bits. It is turned into this many, with room above
/// for peaks beyond full scale.
const LOSSY_BITS: u32 = 24;

/// More than any real file has. A broken header can say anything.
const HIGHEST_RATE: u32 = 2_000_000;

#[derive(Debug, Clone)]
pub struct Info {
    /// The name of the format, such as "MP3".
    pub format: &'static str,
    /// The format itself loses sound.
    pub lossy: bool,
    pub sample_rate: u32,
    pub channels: u32,
    pub bits: u32,
    /// For each channel, if known.
    pub samples: Option<u64>,
    /// `samples` is what the file says, and no estimate.
    pub sure: bool,
    /// Of the sound. All zero if the file has none.
    pub md5: [u8; 16],
    /// Every part has a checksum of its own, which stands in for a missing one of
    /// the whole sound.
    pub checked: bool,
}

pub struct Source {
    pub info: Info,
    decoder: Decoder,
}

enum Decoder {
    Flac(Box<Reader>),
    WavPack(Box<WavPack>),
    Ape(Box<Ape>),
    Other(Box<Other>),
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, String> {
        let source = Self::any(path)?;
        if source.info.sample_rate > HIGHEST_RATE {
            return Err("not a readable audio file: impossible sample rate".into());
        }
        Ok(source)
    }

    fn any(path: &Path) -> Result<Self, String> {
        if let Some(reader) = Reader::open(path)? {
            let info = Info {
                format: "FLAC",
                lossy: false,
                sample_rate: reader.info.sample_rate,
                channels: reader.info.channels,
                bits: reader.info.bits_per_sample,
                samples: reader.info.samples,
                sure: true,
                md5: reader.info.md5sum,
                checked: false,
            };
            let decoder = Decoder::Flac(Box::new(reader));
            return Ok(Self { info, decoder });
        }
        if let Some((info, wavpack)) = WavPack::open(path)? {
            let decoder = Decoder::WavPack(Box::new(wavpack));
            return Ok(Self { info, decoder });
        }
        if let Some((info, ape)) = Ape::open(path)? {
            let decoder = Decoder::Ape(Box::new(ape));
            return Ok(Self { info, decoder });
        }
        let (info, other) = Other::open(path)?;
        let decoder = Decoder::Other(Box::new(other));
        Ok(Self { info, decoder })
    }

    /// Calls `each` for every block, with its position and the samples of each
    /// channel. After a broken place the position jumps.
    pub fn read(
        &mut self,
        cancel: &AtomicBool,
        each: impl FnMut(u64, &[&[i32]]),
    ) -> Result<Option<Damage>, Cancelled> {
        match &mut self.decoder {
            Decoder::Flac(reader) => reader.read(cancel, each),
            Decoder::WavPack(wavpack) => wavpack.read(&self.info, cancel, each),
            Decoder::Ape(ape) => ape.read(&self.info, cancel, each),
            Decoder::Other(other) => other.read(&self.info, cancel, each),
        }
    }
}

/// Young decoders may panic on broken data. That is damage like any other.
pub fn caught<T>(decode: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(decode)).ok()
}

struct Other {
    container: Box<dyn FormatReader>,
    track: u32,
    decoder: Box<dyn AudioDecoder>,
}

fn unreadable(e: &Error) -> String {
    match e {
        Error::Unsupported(what) => format!("this kind of file is not supported: {what}"),
        e => format!("not a readable audio file: {e}"),
    }
}

fn container(path: &Path) -> Result<Box<dyn FormatReader>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(extension);
    }
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let (format, meta) = (FormatOptions::default(), MetadataOptions::default());
    symphonia::default::get_probe()
        .probe(&hint, stream, format, meta)
        .map_err(|e| unreadable(&e))
}

impl Other {
    fn open(path: &Path) -> Result<(Info, Self), String> {
        let container = container(path)?;
        let track = container
            .default_track(TrackType::Audio)
            .ok_or("there is no sound in this file")?
            .clone();
        let Some(CodecParameters::Audio(sound)) = &track.codec_params else {
            return Err("this kind of sound is not supported".into());
        };
        let aac = sound.codec == codec::CODEC_ID_AAC;
        if aac && is_he_aac(path, sound, track.id)? {
            return Err("HE-AAC (AAC+) is not supported, only plain AAC".into());
        }
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(sound, &AudioDecoderOptions::default())
            .map_err(|e| match e {
                Error::Unsupported(what) if aac => {
                    format!("only plain AAC in mono or stereo is supported: {what}")
                }
                e => unreadable(&e),
            })?;
        let (format, lossy) = format(sound, container.format_info().short_name);
        let extra = sound.extra_data.as_deref().unwrap_or_default();
        let bits = match sound.codec {
            _ if lossy => LOSSY_BITS,
            // The sixth byte of its header.
            codec::CODEC_ID_ALAC => extra.get(5).map_or(32, |&bits| bits.into()),
            _ => sound.bits_per_sample.unwrap_or(32),
        };
        // The decoder goes wrong with the difference of two such channels.
        if sound.codec == codec::CODEC_ID_FLAC && bits > 24 {
            return Err("FLAC with more than 24 bits is not supported inside Ogg".into());
        }
        let mut md5 = [0; 16];
        if let (codec::CODEC_ID_FLAC, Some(stored)) = (sound.codec, extra.get(18..34)) {
            md5.copy_from_slice(stored);
        }
        let (samples, sure) = length(path, container.as_ref(), &track, lossy)?;
        let info = Info {
            format,
            lossy,
            sample_rate: sound.sample_rate.unwrap_or(0),
            channels: sound.channels.as_ref().map_or(0, |c| c.count() as u32),
            bits: bits.clamp(1, 32),
            samples,
            sure,
            md5,
            checked: false,
        };
        let other = Self {
            container,
            track: track.id,
            decoder,
        };
        Ok((info, other))
    }

    fn read(
        &mut self,
        info: &Info,
        cancel: &AtomicBool,
        mut each: impl FnMut(u64, &[&[i32]]),
    ) -> Result<Option<Damage>, Cancelled> {
        let (mut at, mut end) = (0, 0);
        let mut damage: Option<Damage> = None;
        let mut planes: Vec<Vec<i32>> = Vec::new();
        let mut lossy: Vec<Vec<f32>> = Vec::new();
        // A file that ends too early is noticed by its length.
        while let Ok(Some(packet)) = self.container.next_packet() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            if packet.track_id != self.track {
                continue;
            }
            let sound = match self.decoder.decode(&packet) {
                Ok(sound) => sound,
                Err(e) => {
                    // An MP3 that was cut from a longer one starts like this.
                    if end > 0 || !info.lossy {
                        damage.get_or_insert(Damage {
                            what: e.to_string(),
                            at: end,
                            lost: 0,
                        });
                    }
                    at += packet.dur.get();
                    continue;
                }
            };
            if sound.frames() == 0 {
                continue;
            }
            if info.lossy {
                sound.copy_to_vecs_planar(&mut lossy);
                planes.resize(lossy.len(), Vec::new());
                let full = (1u32 << (LOSSY_BITS - 1)) as f32;
                for (out, plane) in planes.iter_mut().zip(&lossy) {
                    out.clear();
                    out.extend(plane.iter().map(|x| (x * full).round() as i32));
                }
            } else {
                // Always 32 bits here, with zeros below.
                sound.copy_to_vecs_planar(&mut planes);
                if !matches!(sound, GenericAudioBufferRef::F32(_)) {
                    for x in planes.iter_mut().flatten() {
                        *x >>= 32 - info.bits;
                    }
                }
            }
            if let Some(damage) = &mut damage {
                damage.lost += at - end;
            }
            let channels: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
            each(at, &channels);
            at += sound.frames() as u64;
            end = at;
        }
        Ok(damage)
    }
}

/// HE-AAC is AAC with half the sample rate, and a description of the upper half
/// (SBR) that older players skip. The decoder skips it too, without a word: the
/// picture would show half the frequencies of the real sound.
fn is_he_aac(path: &Path, sound: &AudioCodecParameters, track: u32) -> Result<bool, String> {
    const FRAMES: usize = 60;
    // An MP4 file may say so: the first five bits are the kind of AAC.
    let header = sound.extra_data.as_deref().unwrap_or_default();
    if header.first().is_some_and(|x| matches!(x >> 3, 5 | 29)) {
        return Ok(true);
    }
    let mut container = container(path)?;
    let (mut seen, mut with) = (0, 0);
    while let Ok(Some(packet)) = container.next_packet() {
        if packet.track_id == track {
            seen += 1;
            with += usize::from(ends_with_sbr(&packet.data));
        }
        if seen == FRAMES {
            break;
        }
    }
    // Measured: nearly all frames of HE-AAC, and by chance up to 4 in 100 of others.
    Ok(with * 2 > seen)
}

/// Whether an AAC frame ends with SBR, or with SBR and some padding. The length of
/// both is written in front of them, so they can be found from the end, without
/// decoding the rest.
fn ends_with_sbr(frame: &[u8]) -> bool {
    // A frame ends with three ones, and zeros up to the next byte.
    let Some(last) = frame.iter().rposition(|&x| x != 0) else {
        return false;
    };
    let end = last * 8 + 8 - frame[last].trailing_zeros() as usize;
    if end < 3 || bits(frame, end - 3, 3) != 7 {
        return false;
    }
    fillers(frame, end - 3).any(|(start, kind)| match kind {
        0xD | 0xE => true,
        0 | 1 => fillers(frame, start).any(|(_, kind)| matches!(kind, 0xD | 0xE)),
        _ => false,
    })
}

fn bits(data: &[u8], at: usize, count: usize) -> u32 {
    let bit = |i: usize| u32::from(data[i / 8] >> (7 - i % 8) & 1);
    (at..at + count).fold(0, |sum, i| sum << 1 | bit(i))
}

/// All "fill elements" that would end at this bit: where they start, and their kind.
fn fillers(frame: &[u8], end: usize) -> impl Iterator<Item = (usize, u32)> {
    // Number 6 (3 bits), the length in bytes (4 bits, 8 more from 15 on), the kind.
    (0..=269usize).filter_map(move |length| {
        let header = if length < 15 { 7 } else { 15 };
        let start = end.checked_sub(header + length * 8)?;
        let fits = bits(frame, start, 3) == 6
            && bits(frame, start + 3, 4) as usize == length.min(15)
            && (length < 15 || bits(frame, start + 7, 8) as usize == length - 14);
        let kind = if length == 0 {
            0
        } else {
            bits(frame, start + header, 4)
        };
        fits.then_some((start, kind))
    })
}

/// The name of the format, and whether it is lossy.
fn format(sound: &AudioCodecParameters, container: &str) -> (&'static str, bool) {
    match sound.codec {
        codec::CODEC_ID_MP3 => ("MP3", true),
        codec::CODEC_ID_MP2 => ("MP2", true),
        codec::CODEC_ID_MP1 => ("MP1", true),
        codec::CODEC_ID_AAC => ("AAC", true),
        codec::CODEC_ID_VORBIS => ("Ogg Vorbis", true),
        codec::CODEC_ID_PCM_ALAW | codec::CODEC_ID_PCM_MULAW => ("G.711", true),
        codec::CODEC_ID_ALAC => ("ALAC", false),
        codec::CODEC_ID_FLAC => ("Ogg FLAC", false),
        _ if container == "aiff" => ("AIFF", false),
        _ => ("WAV", false),
    }
}

/// MP3 and AAC files without a proper header only have a guess. For those, and
/// for files without a length, this adds up all packets, without decoding them.
/// Also tells whether the file itself says so.
fn length(
    path: &Path,
    open: &dyn FormatReader,
    track: &Track,
    lossy: bool,
) -> Result<(Option<u64>, bool), String> {
    let sure = !lossy
        || track.delay.is_some()
        || matches!(open.format_info().short_name, "isomp4" | "ogg");
    if let Some(samples) = track.num_frames.filter(|_| sure) {
        return Ok((Some(samples), true));
    }
    let mut container = container(path)?;
    let mut samples = 0;
    while let Ok(Some(packet)) = container.next_packet() {
        if packet.track_id == track.id {
            samples += packet.dur.get();
        }
    }
    Ok(((samples > 0).then_some(samples), false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frames of a plain AAC file, as strings of zeros and ones.
    fn frames() -> Vec<String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/lossy.m4a");
        let mut container = container(&path).unwrap();
        let mut frames = Vec::new();
        while let Ok(Some(packet)) = container.next_packet() {
            frames.push(packet.data.iter().map(|x| format!("{x:08b}")).collect());
        }
        assert!(frames.len() > 40);
        frames
    }

    /// Puts an SBR element of `length` bytes before the end of the frame.
    fn with_sbr(frame: &str, length: usize) -> String {
        let end = frame.trim_end_matches('0').len() - 3;
        assert_eq!(&frame[end..end + 3], "111");
        let count = if length < 15 {
            format!("{length:04b}")
        } else {
            format!("1111{:08b}", length - 14)
        };
        let content = "10".repeat(length * 4 - 2);
        let mut bits = format!("{}110{count}1101{content}111", &frame[..end]);
        while bits.len() % 8 > 0 {
            bits.push('0');
        }
        bits
    }

    fn bytes(bits: &str) -> Vec<u8> {
        let bits = bits.as_bytes().chunks(8);
        bits.map(|x| x.iter().fold(0, |sum, bit| sum << 1 | (bit - b'0')))
            .collect()
    }

    /// An .aac file with 44.1 kHz and two channels.
    fn adts(frames: &[Vec<u8>]) -> Vec<u8> {
        let mut file = Vec::new();
        for frame in frames {
            let length = frame.len() + 7;
            file.extend([0xFF, 0xF1, 0x50, 0x80 | (length >> 11) as u8]);
            file.extend([(length >> 3) as u8, (length << 5) as u8 | 0x1F, 0xFC]);
            file.extend(frame);
        }
        file
    }

    #[test]
    fn he_aac_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.aac");
        let plain: Vec<_> = frames().iter().map(|x| bytes(x)).collect();
        std::fs::write(&file, adts(&plain)).unwrap();
        assert_eq!(Source::open(&file).unwrap().info.sample_rate, 44_100);

        for length in [1, 14, 15, 60, 269] {
            let frames = frames();
            let he: Vec<_> = frames.iter().map(|x| bytes(&with_sbr(x, length))).collect();
            assert!(he.iter().all(|x| ends_with_sbr(x)), "{length}");
            std::fs::write(&file, adts(&he)).unwrap();
            let problem = Source::open(&file).err().unwrap();
            assert!(problem.contains("HE-AAC"), "{length}: {problem}");
            // Some encoders add padding: here an empty element, and one of two bytes.
            for padding in ["1100000", "11000100000000010100101"] {
                let padded = |x: &String| {
                    let bits = with_sbr(x, length);
                    let end = bits.trim_end_matches('0').len() - 3;
                    let mut bits = format!("{}{padding}111", &bits[..end]);
                    while bits.len() % 8 > 0 {
                        bits.push('0');
                    }
                    ends_with_sbr(&bytes(&bits))
                };
                assert!(frames.iter().all(padded), "{length} {padding}");
            }
        }
    }

    #[test]
    fn strange_frames_are_no_he_aac() {
        for frame in [
            &[][..],
            &[0],
            &[0, 0, 0],
            &[1],
            &[7],
            &[0xFF],
            &[0xDF, 0xE0],
        ] {
            assert!(!ends_with_sbr(frame), "{frame:?}");
        }
    }
}
