//! Reads the sound of an APE file (Monkey's Audio), frame by frame, and goes on after
//! a broken one.

use crate::reader::{Cancelled, Damage, id3_len};
use crate::source::{Info, caught};
use ape_decoder::{ApeDecoder, ApeError};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct Ape {
    decoder: ApeDecoder<BufReader<File>>,
}

impl Ape {
    /// Nothing if it is another kind of file.
    pub fn open(path: &Path) -> Result<Option<(Info, Self)>, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let tag = id3_len(&mut file).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(tag)).map_err(|e| e.to_string())?;
        let mut magic = Vec::new();
        (&file)
            .take(4)
            .read_to_end(&mut magic)
            .map_err(|e| e.to_string())?;
        let named = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("ape"));
        if magic != b"MAC " && !named {
            return Ok(None);
        }
        let decoder = caught(|| ApeDecoder::new(BufReader::new(file)))
            .unwrap_or(Err(ApeError::InvalidFormat("invalid data")))
            .map_err(|e| match e {
                ApeError::UnsupportedVersion(version) => format!(
                    "made by a too old version of Monkey's Audio ({}.{:02}), 3.95 or newer is needed",
                    version / 1000,
                    version % 1000 / 10
                ),
                e => format!("not a readable APE file: {e}"),
            })?;
        let ape = decoder.info();
        // The decoder would return the numbers behind them.
        if ape.is_floating_point {
            return Err("APE with floating point sound is not supported".into());
        }
        if !matches!(ape.bits_per_sample, 8 | 16 | 24 | 32) {
            return Err("not a readable APE file: wrong number of bits".into());
        }
        // Without a place in the file, each of them would be decoded from anywhere.
        if decoder.file_info().seek_table.len() < ape.total_frames as usize {
            return Err("not a readable APE file: wrong number of frames".into());
        }
        let info = Info {
            format: "APE",
            lossy: false,
            sample_rate: ape.sample_rate,
            channels: ape.channels.into(),
            bits: ape.bits_per_sample.into(),
            samples: Some(ape.total_samples),
            sure: true,
            md5: [0; 16],
            checked: true,
        };
        Ok(Some((info, Self { decoder })))
    }

    pub fn read(
        &mut self,
        info: &Info,
        cancel: &AtomicBool,
        mut each: impl FnMut(u64, &[&[i32]]),
    ) -> Result<Option<Damage>, Cancelled> {
        let mut damage: Option<Damage> = None;
        // The end of the last good frame.
        let mut end = 0;
        let frame_len = u64::from(self.decoder.info().blocks_per_frame);
        let width = info.bits as usize / 8;
        let mut planes = vec![Vec::new(); info.channels as usize];
        for frame in 0..self.decoder.total_frames() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            let sound = caught(|| self.decoder.decode_frame(frame))
                .unwrap_or(Err(ApeError::DecodingError("invalid data")));
            let sound = match sound {
                Ok(sound) => sound,
                Err(e) => {
                    let (what, at) = (e.to_string(), end);
                    damage.get_or_insert(Damage { what, at, lost: 0 });
                    continue;
                }
            };
            for (c, plane) in planes.iter_mut().enumerate() {
                plane.clear();
                let samples = sound.chunks_exact(width * info.channels as usize);
                plane.extend(samples.map(|all| sample(&all[c * width..][..width])));
            }
            let at = u64::from(frame) * frame_len;
            if let Some(damage) = &mut damage {
                damage.lost += at - end;
            }
            let channels: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
            each(at, &channels);
            end = at + channels.first().map_or(0, |c| c.len()) as u64;
        }
        Ok(damage)
    }
}

/// The lowest byte comes first. With 8 bits, silence is 128, as in WAV files.
fn sample(bytes: &[u8]) -> i32 {
    match *bytes {
        [a] => i32::from(a) - 128,
        [a, b] => i16::from_le_bytes([a, b]).into(),
        [a, b, c] => i32::from_le_bytes([0, a, b, c]) >> 8,
        [a, b, c, d] => i32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}
