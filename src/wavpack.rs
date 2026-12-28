//! Reads the sound of a WavPack file, block by block, and goes on after a broken one.

use crate::reader::{Cancelled, Damage, id3_len};
use crate::source::{Info, caught};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use wavicle::block::HEADER_LEN;
use wavicle::error::Scope;
use wavicle::{BlockHeader, DecodedStream, Error, decode_stream};

/// How far to look for the first block.
const JUNK: u64 = 1 << 20;

pub struct WavPack {
    file: BufReader<File>,
    /// The current block.
    block: Vec<u8>,
}

impl WavPack {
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
        if magic != b"wvpk"
            && !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wv"))
        {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(tag)).map_err(|e| e.to_string())?;
        let mut wavpack = Self {
            file: BufReader::new(file),
            block: Vec::new(),
        };
        // A broken first block says nothing about the format: take the next one.
        let mut problem = "not a readable WavPack file".to_string();
        for _ in 0..8 {
            let header = match wavpack.next(JUNK, &AtomicBool::new(false)) {
                Ok(Some(header)) => header,
                Ok(None) => break,
                Err(Stop::Unsupported(what)) => return Err(what),
                Err(_) => return Err(problem),
            };
            if header.block_samples == 0 {
                continue;
            }
            let sound = match wavpack.decode() {
                Ok(sound) => sound,
                Err(e) => {
                    if let Some(what) = unsupported(&e) {
                        return Err(what);
                    }
                    problem = format!("not a readable WavPack file: {e}");
                    continue;
                }
            };
            let info = Info {
                format: "WavPack",
                lossy: false,
                sample_rate: sound.sample_rate,
                channels: sound.channels,
                bits: sound.bits_per_sample,
                samples: header.total_samples,
                sure: true,
                md5: [0; 16],
                checked: true,
            };
            wavpack
                .file
                .seek(SeekFrom::Start(tag))
                .map_err(|e| e.to_string())?;
            return Ok(Some((info, wavpack)));
        }
        Err(problem)
    }

    pub fn read(
        &mut self,
        info: &Info,
        cancel: &AtomicBool,
        mut each: impl FnMut(u64, &[&[i32]]),
    ) -> Result<Option<Damage>, Cancelled> {
        let mut damage: Option<Damage> = None;
        // The end of the last good block, and whether something broken came after it.
        let (mut end, mut broken) = (0, false);
        let mut planes = vec![Vec::new(); info.channels as usize];
        loop {
            let header = match self.next(u64::MAX, cancel) {
                Ok(Some(header)) => header,
                Ok(None) => return Ok(damage),
                Err(Stop::Cancelled) => return Err(Cancelled),
                Err(Stop::Unsupported(what) | Stop::Broken(what)) => {
                    let at = end;
                    damage.get_or_insert(Damage { what, at, lost: 0 });
                    return Ok(damage);
                }
            };
            if header.block_samples == 0 {
                continue;
            }
            let mut report = |what: String| {
                let at = end;
                damage.get_or_insert(Damage { what, at, lost: 0 });
            };
            let sound = match self.decode() {
                Ok(sound) => sound,
                Err(e) => {
                    report(e.to_string());
                    broken = true;
                    continue;
                }
            };
            if (sound.channels, sound.sample_rate, sound.bits_per_sample)
                != (info.channels, info.sample_rate, info.bits)
            {
                report("the format changes inside the file".into());
                broken = true;
                continue;
            }
            let len = sound.samples.len() as u64 / u64::from(info.channels);
            // Its place is not covered by a checksum. A jump is only believed where
            // something is missing.
            let mut at = header.block_index;
            if at != end {
                report("a part is missing or in the wrong place".into());
                let last = info.samples.map_or(u64::MAX, |n| n.saturating_sub(len));
                if !broken || at < end || at > last {
                    at = end;
                }
            }
            if let Some(damage) = &mut damage {
                damage.lost += at - end;
            }
            for (c, plane) in planes.iter_mut().enumerate() {
                plane.clear();
                let samples = sound.samples[c..].iter().step_by(info.channels as usize);
                if sound.is_float {
                    // Full scale is 1. Louder sound is cut, as in WAV files.
                    let float = |&x: &i32| (f32::from_bits(x as u32) * 2f32.powi(31)) as i32;
                    plane.extend(samples.map(float));
                } else {
                    plane.extend(samples);
                }
            }
            let channels: Vec<&[i32]> = planes.iter().map(Vec::as_slice).collect();
            each(at, &channels);
            (end, broken) = (at + len, false);
        }
    }

    /// Reads the next whole block into `block`. Skips up to `junk` bytes in front.
    fn next(&mut self, junk: u64, cancel: &AtomicBool) -> Result<Option<BlockHeader>, Stop> {
        let mut head = [0; HEADER_LEN];
        if !self.fill(&mut head)? {
            return Ok(None);
        }
        let mut skipped = 0;
        let header = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            match BlockHeader::parse(&head) {
                Ok(header) => break header,
                Err(e) => {
                    if let Some(what) = unsupported(&e) {
                        return Err(Stop::Unsupported(what));
                    }
                }
            }
            // Something else, such as a tag, or a broken header: look further.
            if skipped == junk {
                return Ok(None);
            }
            skipped += 1;
            head.copy_within(1.., 0);
            if !self.fill(&mut head[HEADER_LEN - 1..])? {
                return Ok(None);
            }
        };
        self.block.clear();
        self.block.extend(head);
        // Not more than 1 MB: `parse` has checked it.
        self.block.resize(header.block_len(), 0);
        let mut block = std::mem::take(&mut self.block);
        let whole = self.fill(&mut block[HEADER_LEN..]);
        self.block = block;
        if !whole? {
            return Err(Stop::Broken("the file ends too early".into()));
        }
        Ok(Some(header))
    }

    /// Whether there was enough left in the file.
    fn fill(&mut self, buffer: &mut [u8]) -> Result<bool, Stop> {
        match self.file.read_exact(buffer) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
            Err(e) => Err(Stop::Broken(e.to_string())),
        }
    }

    fn decode(&self) -> Result<DecodedStream, Error> {
        caught(|| decode_stream(&self.block)).unwrap_or(Err(Error::OverMagnitude))
    }
}

enum Stop {
    Cancelled,
    Unsupported(String),
    Broken(String),
}

/// A message for whole files that the decoder leaves out on purpose.
fn unsupported(e: &Error) -> Option<String> {
    let what = match e {
        Error::OutOfScope(Scope::Hybrid | Scope::CorrectionFile) => "lossy (hybrid) WavPack",
        Error::OutOfScope(Scope::Dsd) => "WavPack with DSD sound",
        Error::OutOfScope(_) => "WavPack with more than two channels",
        Error::NotYetImplemented(_) => "WavPack with 8 bits",
        _ => return None,
    };
    Some(format!("{what} is not supported"))
}
