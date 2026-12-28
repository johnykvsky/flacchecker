//! Saves what the window shows as a PNG file.

use crate::atomic_file;
use eframe::egui::{Color32, ColorImage, Rect};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The part of the picture that `area` covers, in points of the window.
pub fn crop(image: &ColorImage, area: Rect, pixels_per_point: f32) -> ColorImage {
    let [width, height] = image.resolution();
    let pixel = |x: f32, most: usize| ((x * pixels_per_point).round().max(0.0) as usize).min(most);
    let (left, right) = (pixel(area.left(), width), pixel(area.right(), width));
    let (top, bottom) = (pixel(area.top(), height), pixel(area.bottom(), height));
    let rows = image.pixels().chunks_exact(width.max(1));
    let pixels: Vec<Color32> = rows
        .take(bottom)
        .skip(top)
        .flat_map(|row| &row[left..right.max(left)])
        .copied()
        .collect();
    let size = [right.saturating_sub(left), bottom.saturating_sub(top)];
    ColorImage::new(size, pixels)
}

pub fn png(image: &ColorImage) -> Result<Vec<u8>, png::EncodingError> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(
        &mut file,
        image.resolution()[0] as u32,
        image.resolution()[1] as u32,
    );
    // The window is not transparent.
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let colors = image.pixels().iter().flat_map(|p| [p.r(), p.g(), p.b()]);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&colors.collect::<Vec<u8>>())?;
    writer.finish()?;
    Ok(file)
}

/// Any other name gets `.png` added, so that a picture never replaces a music file.
/// The file dialog has not asked about the longer name.
pub fn write(chosen: &Path, png: &[u8]) -> Result<PathBuf, String> {
    let problem =
        |path: &Path, e: &dyn std::fmt::Display| format!("Cannot save {}: {e}", path.display());
    let is_png = chosen
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let mut path = chosen.to_path_buf();
    if !is_png {
        let mut name = OsString::from(chosen);
        name.push(".png");
        path = name.into();
        if path.exists() {
            return Err(problem(&path, &"it already exists"));
        }
    }
    atomic_file::write(&path, png).map_err(|e| problem(&path, &e))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    #[test]
    fn saves_the_right_part() {
        // Every pixel tells where it is.
        let pixel = |i: usize| Color32::from_rgb((i % 8) as u8, (i / 8) as u8, 7);
        let image = ColorImage::new([8, 6], (0..48).map(pixel).collect());
        let part = crop(
            &image,
            Rect::from_min_size(pos2(1.0, 1.0), vec2(2.0, 1.0)),
            2.0,
        );
        assert_eq!(part.resolution(), [4, 2]);
        assert_eq!(part.pixels()[0], Color32::from_rgb(2, 2, 7));
        assert_eq!(part.pixels()[7], Color32::from_rgb(5, 3, 7));
        // An area that sticks out is cut.
        let all = crop(
            &image,
            Rect::from_min_size(pos2(-5.0, -5.0), vec2(99.0, 99.0)),
            1.0,
        );
        assert_eq!(all, image);

        let file = png(&part).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(file))
            .read_info()
            .unwrap();
        let mut bytes = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut bytes).unwrap();
        assert_eq!((info.width, info.height), (4, 2));
        assert_eq!(bytes[..6], [2, 2, 7, 3, 2, 7]);
    }

    #[test]
    fn never_replaces_a_music_file() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("a.flac");
        std::fs::write(&song, "music").unwrap();
        let saved = write(&song, b"picture").unwrap();
        assert_eq!(saved, dir.path().join("a.flac.png"));
        assert_eq!(std::fs::read(&song).unwrap(), b"music");
        assert!(write(&song, b"again").unwrap_err().contains("exists"));
        assert_eq!(std::fs::read(&saved).unwrap(), b"picture");
        // Here the dialog has asked.
        write(&saved, b"again").unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"again");
    }
}
