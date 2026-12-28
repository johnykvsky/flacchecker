//! Looks at the audio inside FLAC files for traces of lossy compression,
//! upsampling, padding and damage, and measures the dynamics.

pub mod analysis;
pub mod codec_grid;
pub mod dynamics;
mod mp3_window;
mod reader;
pub mod scan;
pub mod spectrum;
pub mod verdict;
