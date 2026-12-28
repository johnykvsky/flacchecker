//! Looks at the audio inside music files for traces of lossy compression,
//! upsampling, padding and damage, and measures the dynamics.

pub mod analysis;
mod ape;
pub mod codec_grid;
pub mod dynamics;
mod mp3_window;
mod reader;
pub mod scan;
pub mod source;
pub mod spectrum;
pub mod verdict;
mod wavpack;
