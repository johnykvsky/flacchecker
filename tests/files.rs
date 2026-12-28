//! Whole files, from reading to the verdict.

mod support;

use spekrust::analysis::{Checksum, Spectrogram, spectrogram};
use spekrust::scan::{self, Event};
use spekrust::verdict::{Report, Verdict};
use std::f64::consts::TAU;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use support::{noise, write, write_with};

const SECONDS: usize = 44_100;

fn check(path: &Path) -> Result<Report, String> {
    scan::check(path, &AtomicBool::new(false))
}

#[test]
fn noise_is_clean_and_measured_right() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    write(&file, 44_100, 16, &noise(10 * SECONDS, 8000));
    let report = check(&file).unwrap();
    let m = &report.measured;
    assert_eq!(report.verdict, Verdict::Clean, "{:?}", report.reasons);
    assert_eq!((m.sample_rate, m.bits, m.used_bits), (44_100, 16, 16));
    assert_eq!(m.checksum, Checksum::Matches);
    assert!((m.seconds - 10.0).abs() < 1e-9);
    assert!((m.peak_db.unwrap() + 12.2).abs() < 0.2);
    assert!(!m.fake_stereo && m.holes.is_empty() && m.damage.is_none());
}

#[test]
fn padded_bits_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    let sound: Vec<_> = noise(6 * SECONDS, 8000)
        .iter()
        .map(|x| x.map(|x| x << 8))
        .collect();
    write(&file, 48_000, 24, &sound);
    let report = check(&file).unwrap();
    assert_eq!(report.verdict, Verdict::FakeHiRes, "{:?}", report.reasons);
    assert_eq!(report.measured.used_bits, 16);
}

/// Made with `flac -8` from a 32-bit WAV file. Its loud, nearly opposite channels need 33 bits
/// for their difference, where decoders go wrong. The checksum tells.
#[test]
fn a_32_bit_file_is_decoded_exactly() {
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/32bit.flac");
    let m = check(&file).unwrap().measured;
    assert_eq!((m.bits, m.used_bits, m.channels), (32, 32, 2));
    assert_eq!((m.checksum, m.damage), (Checksum::Matches, None));
    assert!(m.peak_db.unwrap().abs() < 0.1);
}

#[test]
fn verdicts_work_with_32_bits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    let shifted = |by: u32| -> Vec<_> {
        let sound = noise(6 * SECONDS, 8000 << (16 - by));
        sound.iter().map(|x| x.map(|x| x << by)).collect()
    };
    write(&file, 44_100, 32, &shifted(0));
    let report = check(&file).unwrap();
    assert_eq!(report.verdict, Verdict::Clean, "{:?}", report.reasons);
    assert!((report.measured.peak_db.unwrap() + 12.2).abs() < 0.2);
    assert!(spectrogram(&file, 100, 64, &AtomicBool::new(false)).is_ok());
    let whole = std::fs::read(&file).unwrap();

    write(&file, 44_100, 32, &shifted(16));
    let report = check(&file).unwrap();
    assert_eq!(report.verdict, Verdict::FakeHiRes, "{:?}", report.reasons);

    // Cut off, and a flipped bit.
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    assert_eq!(check(&file).unwrap().verdict, Verdict::Damaged);
    let mut flipped = whole.clone();
    flipped[whole.len() / 2] ^= 1;
    std::fs::write(&file, flipped).unwrap();
    assert_eq!(check(&file).unwrap().verdict, Verdict::Damaged);
}

#[test]
fn damage_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    write(&file, 44_100, 16, &noise(6 * SECONDS, 8000));
    let whole = std::fs::read(&file).unwrap();
    // Cut off, a flipped bit, and a wrong checksum.
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    assert_eq!(check(&file).unwrap().verdict, Verdict::Damaged);
    let mut flipped = whole.clone();
    flipped[whole.len() / 2] ^= 1;
    std::fs::write(&file, flipped).unwrap();
    assert_eq!(check(&file).unwrap().verdict, Verdict::Damaged);
    let mut wrong = whole.clone();
    wrong[30] ^= 1;
    std::fs::write(&file, wrong).unwrap();
    let report = check(&file).unwrap();
    assert_eq!(report.verdict, Verdict::Damaged);
    assert_eq!(report.measured.damage, None);
}

#[test]
fn an_mp3_tag_in_front_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    write(&file, 44_100, 16, &noise(SECONDS, 8000));
    let mut tagged = b"ID3\x04\0\0\0\0\x01\x02".to_vec();
    tagged.extend([7; 130]);
    tagged.extend(std::fs::read(&file).unwrap());
    std::fs::write(&file, tagged).unwrap();
    assert_eq!(check(&file).unwrap().measured.checksum, Checksum::Matches);
}

#[test]
fn odd_files_give_an_answer_and_no_crash() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    for content in [&b""[..], b"fLaC", b"ID3", b"RIFF1234WAVE"] {
        std::fs::write(&file, content).unwrap();
        assert!(check(&file).is_err());
    }
    for sound in [vec![[5, 5]; 10], vec![[0, 0]; 5 * SECONDS]] {
        write(&file, 44_100, 16, &sound);
        assert_eq!(check(&file).unwrap().verdict, Verdict::Unclear);
    }
    assert!(check(&dir.path().join("missing.flac")).is_err());
}

#[test]
fn the_picture_has_the_wanted_size() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    write(&file, 44_100, 16, &noise(10 * SECONDS, 8000));
    let picture = spectrogram(&file, 100, 64, &AtomicBool::new(false)).unwrap();
    assert_eq!((picture.width, picture.height), (100, 64));
    assert_eq!(picture.levels.len(), 6400);
    assert!((picture.seconds - 10.0).abs() < 1e-9);
    assert!(picture.levels.iter().all(|&l| l > 100));
}

fn is_empty(picture: &Spectrogram, column: usize) -> bool {
    (0..picture.height).all(|row| picture.levels[row * picture.width + column] == 0)
}

#[test]
fn a_short_file_has_no_empty_columns() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    for len in [5000, SECONDS, 3 * SECONDS + 7] {
        write(&file, 44_100, 16, &noise(len, 8000));
        let picture = spectrogram(&file, 900, 256, &AtomicBool::new(false)).unwrap();
        assert_eq!(picture.width, 900);
        assert!((0..900).all(|column| !is_empty(&picture, column)));
    }
}

#[test]
fn the_picture_is_sharp() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    let sine = |i: usize| (20_000.0 * (i as f64 * 10_000.0 * TAU / 44_100.0).sin()) as i32;
    let sound: Vec<_> = (0..3 * SECONDS).map(|i| [sine(i); 2]).collect();
    write(&file, 44_100, 16, &sound);
    let picture = spectrogram(&file, 100, 512, &AtomicBool::new(false)).unwrap();
    let level = |hz: f32| {
        let row = 511 - (hz / 22_050.0 * 512.0) as usize;
        picture.levels[row * picture.width + 50]
    };
    // 255 levels are 150 dB: at least 60 dB less just 150 Hz away.
    assert!(level(10_000.0) > level(9_850.0) + 102);
    assert!(level(10_000.0) > level(10_150.0) + 102);
}

#[test]
fn reading_goes_on_after_a_broken_place() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    for bits in [16, 32] {
        write(&file, 44_100, bits, &noise(10 * SECONDS, 8000));
        let whole = std::fs::read(&file).unwrap();
        let place = |tenths: usize| whole.len() * tenths / 10;
        // A flipped bit, and a second of nonsense.
        let mut broken = whole.clone();
        broken[place(3)] ^= 1;
        broken[place(6)..place(7)].fill(0xFF);
        std::fs::write(&file, broken).unwrap();
        let report = check(&file).unwrap();
        let m = &report.measured;
        assert_eq!(report.verdict, Verdict::Damaged);
        assert!((m.seconds - 10.0).abs() < 1e-9, "{}", m.seconds);
        assert!(m.holes.is_empty() && m.grids.len() > 1);
        let damage = m.damage.as_ref().unwrap();
        assert!(damage.contains("at 0:02, 1."), "{damage}");

        let picture = spectrogram(&file, 100, 64, &AtomicBool::new(false)).unwrap();
        assert_eq!(picture.width, 100);
        for (column, empty) in [(10, false), (50, false), (65, true), (90, false)] {
            assert_eq!(is_empty(&picture, column), empty, "column {column}");
        }

        // Cut off: the rest of the picture stays empty.
        std::fs::write(&file, &whole[..place(5)]).unwrap();
        assert!((check(&file).unwrap().measured.seconds - 5.0).abs() < 0.1);
        let picture = spectrogram(&file, 100, 64, &AtomicBool::new(false)).unwrap();
        assert_eq!(picture.width, 100);
        assert!((picture.seconds - 10.0).abs() < 1e-9);
        assert!(!is_empty(&picture, 45) && is_empty(&picture, 55));
    }
}

/// The bits are not in the header of the blocks, which claxon cannot read.
#[test]
fn a_rare_kind_of_flac_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.flac");
    write_with(&file, 44_100, 16, 0x10, &noise(6 * SECONDS, 8000));
    let report = check(&file).unwrap();
    assert_eq!(report.verdict, Verdict::Clean, "{:?}", report.reasons);
    assert_eq!(report.measured.checksum, Checksum::Matches);
}

#[test]
fn a_scan_finds_files_in_folders_once() {
    let dir = tempfile::tempdir().unwrap();
    let deep = dir.path().join("x/y");
    std::fs::create_dir_all(&deep).unwrap();
    std::os::unix::fs::symlink(dir.path(), deep.join("circle")).unwrap();
    std::fs::write(deep.join("cover.jpg"), "").unwrap();
    let file = deep.join("B.FLAC");
    write(&file, 44_100, 16, &noise(1000, 8000));
    let (found, checked) = (Mutex::new(vec![]), Mutex::new(vec![]));
    let paths = [dir.path().to_path_buf(), file.clone()];
    scan::run(&paths, &AtomicBool::new(false), |event| match event {
        Event::Found(files) => *found.lock().unwrap() = files,
        Event::Checked(path, _) => checked.lock().unwrap().push(path),
        Event::Skipped(problem) => panic!("{problem}"),
    });
    assert_eq!(found.into_inner().unwrap(), std::slice::from_ref(&file));
    assert_eq!(checked.into_inner().unwrap(), [file]);
}
