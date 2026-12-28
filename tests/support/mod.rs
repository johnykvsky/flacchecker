//! Writes small FLAC files without compression, so that the tests need no tools.

#![allow(
    clippy::unwrap_used,
    reason = "clippy sees that it is a test only in one of two places"
)]

use md5::{Digest, Md5};
use std::path::Path;

const BLOCK: usize = 4096;

fn crc(data: &[u8], bits: u32, polynomial: u32) -> u32 {
    let top = 1 << (bits - 1);
    data.iter().fold(0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte) << (bits - 8), |crc, _| {
            let next = crc << 1;
            (if crc & top != 0 {
                next ^ polynomial
            } else {
                next
            }) & ((top << 1) - 1)
        })
    })
}

/// Stereo, with `bits` of 16, 24 or 32.
pub fn write(path: &Path, rate: u32, bits: u32, sound: &[[i32; 2]]) {
    let size = match bits {
        16 => 0x18,
        24 => 0x1C,
        _ => 0x1E,
    };
    write_with(path, rate, bits, size, sound);
}

/// `format_byte` is the byte with the channels and bits in the header of every block.
pub fn write_with(path: &Path, rate: u32, bits: u32, format_byte: u8, sound: &[[i32; 2]]) {
    let bytes = (bits / 8) as usize;
    let mut md5 = Md5::new();
    for x in sound.iter().flatten() {
        md5.update(&x.to_le_bytes()[..bytes]);
    }
    let mut file = b"fLaC\x80\0\0\x22".to_vec();
    let block = (BLOCK as u16).to_be_bytes();
    file.extend([block, block].concat());
    file.extend([0; 6]);
    // 20 bits rate, 3 bits channels - 1, 5 bits depth - 1, 36 bits length.
    let format = u64::from(rate) << 44 | 1 << 41 | u64::from(bits - 1) << 36 | sound.len() as u64;
    file.extend(format.to_be_bytes());
    file.extend(md5.finalize());
    for (number, block) in sound.chunks(BLOCK).enumerate() {
        let mut frame = vec![0xFF, 0xF8, 0x70, format_byte];
        let number = char::from_u32(number as u32).unwrap();
        frame.extend(number.to_string().as_bytes());
        frame.extend((block.len() as u16 - 1).to_be_bytes());
        frame.push(crc(&frame, 8, 0x07) as u8);
        for channel in 0..2 {
            frame.push(0x02);
            for x in block {
                frame.extend(&x[channel].to_be_bytes()[4 - bytes..]);
            }
        }
        let sum = crc(&frame, 16, 0x8005) as u16;
        frame.extend(sum.to_be_bytes());
        file.extend(frame);
    }
    std::fs::write(path, file).unwrap();
}

/// Noise, which no check can object to.
pub fn noise(len: usize, level: i32) -> Vec<[i32; 2]> {
    let mut state = 1u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 40) as i32 % (2 * level) - level
    };
    (0..len).map(|_| [next(), next()]).collect()
}
