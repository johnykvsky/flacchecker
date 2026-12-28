//! Reads the sound of a FLAC file, and goes on after a broken place.

use claxon::FlacReader;
use claxon::metadata::StreamInfo;
use flac_codec::decode::FlacChannelReader;
use std::cell::Cell;
use std::fs::File;
use std::io::{BufReader, Chain, Cursor, Read, Seek, SeekFrom};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What claxon can decode.
const CLAXON_BITS: u32 = 24;
/// No decoder reads further ahead than this.
const AHEAD: u64 = 1 << 16;
/// The longest header of a frame.
const HEADER: usize = 16;
/// `fLaC`, the header of the first block, and that block: the format.
const START: usize = 4 + 4 + 34;

#[derive(Debug, PartialEq)]
pub struct Cancelled;

/// What is wrong with the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Damage {
    /// The first problem.
    pub what: String,
    /// The first sample that is missing.
    pub at: u64,
    /// Samples between the first and the last good one that are missing.
    pub lost: u64,
}

/// A file that counts how far it was read.
struct Counted {
    file: File,
    position: Rc<Cell<u64>>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let len = self.file.read(buffer)?;
        self.position.set(self.position.get() + len as u64);
        Ok(len)
    }
}

type Source = Chain<Cursor<Vec<u8>>, Counted>;

enum Decoder {
    Claxon(FlacReader<Source>),
    /// For more than 24 bits and rare kinds of FLAC. Not for all files, as it is
    /// slower.
    Wide(Box<FlacChannelReader<BufReader<Source>>>),
}

enum Problem {
    Cancelled,
    /// Only from claxon.
    Unsupported(&'static str),
    Damage(String),
}

impl Decoder {
    /// `start` is put in front of the rest of the file.
    fn new(start: Vec<u8>, file: Counted, wide: bool) -> Result<Self, String> {
        let source = Cursor::new(start).chain(file);
        if wide {
            let source = BufReader::with_capacity(AHEAD as usize, source);
            let reader = FlacChannelReader::new(source).map_err(|e| e.to_string())?;
            return Ok(Self::Wide(Box::new(reader)));
        }
        let reader = FlacReader::new(source).map_err(|e| e.to_string())?;
        Ok(Self::Claxon(reader))
    }

    /// Calls `each` for every block, until the end or a problem.
    fn run(&mut self, cancel: &AtomicBool, mut each: impl FnMut(&[&[i32]])) -> Result<(), Problem> {
        let check = || match cancel.load(Ordering::Relaxed) {
            true => Err(Problem::Cancelled),
            false => Ok(()),
        };
        match self {
            Self::Claxon(reader) => {
                let mut blocks = reader.blocks();
                let mut buffer = Vec::new();
                loop {
                    check()?;
                    let block = blocks.read_next_or_eof(buffer).map_err(|e| match e {
                        claxon::Error::Unsupported(what) => Problem::Unsupported(what),
                        e => Problem::Damage(e.to_string()),
                    })?;
                    let Some(block) = block else {
                        return Ok(());
                    };
                    let channels: Vec<_> =
                        (0..block.channels()).map(|c| block.channel(c)).collect();
                    each(&channels);
                    buffer = block.into_buffer();
                }
            }
            Self::Wide(reader) => loop {
                check()?;
                // It may panic on broken data. The reader is not used after that.
                let decoded = catch_unwind(AssertUnwindSafe(|| {
                    let channels = reader.fill_buf()?;
                    Ok(channels.first().map_or(0, |c| c.len()))
                }))
                .map_err(|_| Problem::Damage("invalid data".into()))?;
                let damage = |e: flac_codec::Error| Problem::Damage(e.to_string());
                let len = decoded.map_err(damage)?;
                if len == 0 {
                    return Ok(());
                }
                // Already decoded: this only looks at it again.
                let channels = reader.fill_buf().map_err(damage)?;
                each(&channels);
                reader.consume(len);
            },
        }
    }
}

pub struct Reader {
    pub info: StreamInfo,
    file: File,
    /// How far the decoder has read the file.
    position: Rc<Cell<u64>>,
    /// The beginning of the file, for starting again further on.
    start: Vec<u8>,
    /// Where the first block of sound starts.
    sound: u64,
    /// Which decoder to use.
    wide: bool,
    decoder: Decoder,
}

impl Reader {
    /// Nothing if it is another kind of file.
    pub fn open(path: &Path) -> Result<Option<Self>, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let tag = id3_len(&mut file).map_err(|e| e.to_string())?;
        let mut kind = Vec::new();
        file.seek(SeekFrom::Start(tag))
            .and_then(|_| (&file).take(4).read_to_end(&mut kind))
            .map_err(|e| e.to_string())?;
        if kind != b"fLaC" {
            return Ok(None);
        }
        let position = Rc::new(Cell::new(0));
        let from = |at| {
            // A handle of its own: clones would share their place in the file.
            let mut file = File::open(path)?;
            file.seek(SeekFrom::Start(at))?;
            position.set(at);
            Ok(Counted {
                file,
                position: position.clone(),
            })
        };
        let from = |at| from(at).map_err(|e: std::io::Error| e.to_string());
        let unreadable = |e: String| format!("not a readable FLAC file: {e}");
        let mut decoder = Decoder::new(Vec::new(), from(tag)?, false).map_err(unreadable)?;
        let info = match &decoder {
            Decoder::Claxon(reader) => reader.streaminfo(),
            Decoder::Wide(_) => return Err("not a readable FLAC file".into()),
        };
        let wide = info.bits_per_sample > CLAXON_BITS;
        if wide {
            decoder = Decoder::new(Vec::new(), from(tag)?, true).map_err(unreadable)?;
        }
        let mut start = vec![0; START];
        file.seek(SeekFrom::Start(tag))
            .and_then(|_| file.read_exact(&mut start))
            .map_err(|e| e.to_string())?;
        // Each block before the sound has its length in front. The highest bit of
        // the first byte marks the last one.
        let mut sound = tag + 4;
        loop {
            let mut head = [0; 4];
            file.seek(SeekFrom::Start(sound))
                .and_then(|_| file.read_exact(&mut head))
                .map_err(|e| e.to_string())?;
            let [kind, a, b, c] = head;
            sound += 4 + u64::from(u32::from_be_bytes([0, a, b, c]));
            if kind & 0x80 != 0 {
                break;
            }
        }
        // No more blocks before the sound, and an unknown length: a decoder that
        // starts in the middle must not count.
        start[4] |= 0x80;
        start[21] &= 0xF0;
        start[22..26].fill(0);
        Ok(Some(Self {
            info,
            file,
            position,
            start,
            sound,
            wide,
            decoder,
        }))
    }

    /// Calls `each` for every block, with its position and the samples of each
    /// channel. After a broken place the position jumps.
    pub fn read(
        &mut self,
        cancel: &AtomicBool,
        mut each: impl FnMut(u64, &[&[i32]]),
    ) -> Result<Option<Damage>, Cancelled> {
        // The end of the last good block, and a place in the file before it.
        let (mut expected, mut before) = (0, self.sound);
        let mut damage: Option<Damage> = None;
        // Where the running decoder has started.
        let mut next = 0;
        loop {
            let mut started = None;
            let (position, sound) = (&self.position, self.sound);
            let result = self.decoder.run(cancel, |channels| {
                let at = *started.get_or_insert(next);
                if let Some(damage) = damage.as_mut().filter(|_| at == next) {
                    damage.lost += next - expected;
                }
                each(at, channels);
                expected = at + channels.first().map_or(0, |c| c.len()) as u64;
                started = Some(expected);
                before = position.get().saturating_sub(AHEAD).max(sound);
            });
            let (what, unsupported) = match result {
                Ok(()) => return Ok(damage),
                Err(Problem::Cancelled) => return Err(Cancelled),
                Err(Problem::Damage(what)) => (what, false),
                Err(Problem::Unsupported(what)) => (what.into(), true),
            };
            // The rest of a file that cannot be read any more is lost.
            let mut found = None;
            if unsupported {
                // Perhaps the other decoder can read this block. If not, it is broken:
                // claxon says so before it looks at the checksum.
                self.wide = true;
                let same = expected.max(next);
                found = self.find(before, same..same + 1, cancel).unwrap_or(None);
            }
            if found.is_none() {
                self.wide = self.info.bits_per_sample > CLAXON_BITS;
                damage.get_or_insert(Damage {
                    what,
                    at: expected,
                    lost: 0,
                });
                // If the first block was broken, look behind it.
                let from = before + u64::from(started.is_none());
                let end = self.info.samples.unwrap_or(u64::MAX);
                found = self.find(from, expected..end, cancel).unwrap_or(None);
            }
            let Some((offset, sample)) = found else {
                return if cancel.load(Ordering::Relaxed) {
                    Err(Cancelled)
                } else {
                    Ok(damage)
                };
            };
            (next, before) = (sample, offset);
            let Ok(decoder) = self.restart(offset) else {
                return Ok(damage);
            };
            self.decoder = decoder;
        }
    }

    fn restart(&mut self, offset: u64) -> Result<Decoder, String> {
        let mut file = self.file.try_clone().map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        self.position.set(offset);
        let position = self.position.clone();
        Decoder::new(self.start.clone(), Counted { file, position }, self.wide)
    }

    /// The next frame from `offset` on that starts with one of `samples`.
    fn find(
        &mut self,
        mut offset: u64,
        samples: Range<u64>,
        cancel: &AtomicBool,
    ) -> std::io::Result<Option<(u64, u64)>> {
        let block = u64::from(self.info.max_block_size);
        let mut data = Vec::new();
        while !cancel.load(Ordering::Relaxed) {
            data.clear();
            self.file.seek(SeekFrom::Start(offset))?;
            (&self.file).take(AHEAD).read_to_end(&mut data)?;
            let found = (0..data.len()).find_map(|i| {
                let start = frame_start(&data[i..], block)?;
                samples.contains(&start).then_some((i as u64, start))
            });
            if let Some((i, start)) = found {
                return Ok(Some((offset + i, start)));
            }
            if data.len() <= HEADER {
                break;
            }
            // A header may lie across the border.
            offset += (data.len() - HEADER) as u64;
        }
        Ok(None)
    }
}

/// The number of the first sample, if `data` starts with a valid frame header.
/// `block` is the length of a block where all have the same.
fn frame_start(data: &[u8], block: u64) -> Option<u64> {
    let [0xFF, sync @ (0xF8 | 0xF9), sizes, format, first, ..] = *data else {
        return None;
    };
    // Longer numbers have as many ones in front as they have bytes.
    let bytes = match first.leading_ones() as usize {
        0 => 1,
        1 | 8 => return None,
        n => n,
    };
    // The first byte: without its ones and the zero after them.
    let mut number = u64::from(first) & (0x7F >> (bytes - usize::from(bytes == 1)));
    for byte in data.get(5..4 + bytes)? {
        if byte & 0xC0 != 0x80 {
            return None;
        }
        number = number << 6 | u64::from(byte & 0x3F);
    }
    let size = match sizes >> 4 {
        0 => return None,
        6 => 1,
        7 => 2,
        _ => 0,
    };
    let rate = match sizes & 15 {
        15 => return None,
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let len = 4 + bytes + size + rate;
    if format & 1 != 0 || format >> 4 > 10 || crc8(data.get(..len)?) != *data.get(len)? {
        return None;
    }
    Some(if sync == 0xF9 { number } else { number * block })
}

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ byte, |crc: u8, _| {
            crc << 1 ^ if crc & 0x80 != 0 { 7 } else { 0 }
        })
    })
}

/// Some taggers put an MP3 tag in front. Players skip it, claxon does not.
pub fn id3_len(file: &mut File) -> std::io::Result<u64> {
    let mut head = Vec::new();
    file.take(10).read_to_end(&mut head)?;
    Ok(match head[..] {
        [b'I', b'D', b'3', _, _, flags, a, b, c, d] => {
            let size = [a, b, c, d]
                .iter()
                .fold(0, |n, x| n << 7 | u64::from(x & 127));
            // The tag, its header, and a footer if there is one.
            10 + size + if flags & 16 != 0 { 10 } else { 0 }
        }
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(start: &[u8]) -> Vec<u8> {
        let mut header = start.to_vec();
        header.push(crc8(start));
        header
    }

    #[test]
    fn reads_the_number_of_a_frame() {
        let start = |bytes: &[u8]| frame_start(&header(bytes), 4096);
        assert_eq!(start(&[0xFF, 0xF8, 0xC9, 0x18, 5]), Some(5 * 4096));
        assert_eq!(start(&[0xFF, 0xF9, 0xC9, 0x18, 5]), Some(5));
        // As in UTF-8: two and three bytes.
        assert_eq!(start(&[0xFF, 0xF9, 0xC9, 0x18, 0xC2, 0xA2]), Some(0xA2));
        let long = [0xFF, 0xF9, 0xC9, 0x18, 0xE2, 0x82, 0xAC];
        assert_eq!(start(&long), Some(0x20AC));
        // Block size and rate after the number.
        let more = [0xFF, 0xF8, 0x7D, 0x18, 1, 0, 9, 1, 2];
        assert_eq!(start(&more), Some(4096));
    }

    #[test]
    fn rejects_what_is_no_frame() {
        let good = header(&[0xFF, 0xF8, 0xC9, 0x18, 5]);
        for i in 0..good.len() {
            assert_eq!(frame_start(&good[..i], 4096), None);
            let mut bad = good.clone();
            bad[i] ^= 4;
            assert_eq!(frame_start(&bad, 4096), None);
        }
    }
}
