//! Whole files, from reading to the verdict.

mod support;

use flac_checker::analysis::{Checksum, spectrogram};
use flac_checker::scan::{self, Event};
use flac_checker::verdict::{Report, Verdict};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use support::{noise, write};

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
    assert!(picture.levels.iter().all(|&l| l > 100));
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
