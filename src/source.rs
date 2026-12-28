//! Opens any supported file. FLAC has readers of its own, the rest is decoded by
//! Symphonia.

use crate::reader::{Cancelled, Damage, Reader};
use std::fs::File;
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
pub const EXTENSIONS: [&str; 11] = [
    "flac", "wav", "aif", "aiff", "aifc", "m4a", "mp3", "mp2", "aac", "ogg", "oga",
];

/// Decoded lossy sound has no bits. It is turned into this many, with room above
/// for peaks beyond full scale.
const LOSSY_BITS: u32 = 24;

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
}

pub struct Source {
    pub info: Info,
    decoder: Decoder,
}

enum Decoder {
    Flac(Box<Reader>),
    Other(Box<Other>),
}

impl Source {
    pub fn open(path: &Path) -> Result<Self, String> {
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
            };
            let decoder = Decoder::Flac(Box::new(reader));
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
            Decoder::Other(other) => other.read(&self.info, cancel, each),
        }
    }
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
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(sound, &AudioDecoderOptions::default())
            .map_err(|e| unreadable(&e))?;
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
