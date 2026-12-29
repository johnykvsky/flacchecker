//! `spekrust --scan`: the same checks without a window.

use spekrust::scan::{self, Event};
use spekrust::verdict::{Report, Verdict, format_name, time};
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const HELP: &str = "\
Finds fake lossless music files and measures their dynamics.
Reads FLAC, WavPack, APE, ALAC, WAV, AIFF, MP3, AAC and Ogg Vorbis.

  spekrust [FILE or FOLDER]...           open the window
  spekrust --scan FILE or FOLDER...      print the results
  spekrust --scan --json FILE or FOLDER...
                                         one JSON object per line

Exit code of --scan: 0 all fine, 1 something was found, 2 a file could not be
checked.
";

pub fn run(paths: &[PathBuf], json: bool) -> ExitCode {
    let (found, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let running = AtomicBool::new(false);
    scan::run(
        paths,
        true,
        &HashSet::new(),
        &running,
        |event| match event {
            Event::Found(files) if files.is_empty() => {
                eprintln!("No music files found.");
                failed.fetch_add(1, Ordering::Relaxed);
            }
            Event::Found(_) => {}
            Event::Skipped(problem) => {
                eprintln!("{problem}");
                failed.fetch_add(1, Ordering::Relaxed);
            }
            Event::Checked(path, Ok(report)) => {
                if !matches!(
                    report.verdict,
                    Verdict::Clean | Verdict::Unclear | Verdict::LossyFormat
                ) {
                    found.fetch_add(1, Ordering::Relaxed);
                }
                let text = if json {
                    let path = path.to_string_lossy();
                    serde_json::json!({ "file": path, "report": report }).to_string() + "\n"
                } else {
                    describe(&path.display().to_string(), &report)
                };
                // In one piece, as several threads print. A closed pipe is the
                // reader's choice.
                let _ = std::io::stdout().write_all(text.as_bytes());
            }
            Event::Checked(path, Err(problem)) => {
                eprintln!("Cannot check {}: {problem}", path.display());
                failed.fetch_add(1, Ordering::Relaxed);
            }
        },
    );
    if failed.into_inner() > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::from(u8::from(found.into_inner() > 0))
    }
}

fn describe(path: &str, report: &Report) -> String {
    let m = &report.measured;
    let mut text = format!(
        "{:<16} {path}\n    {}, {}\n",
        report.verdict.name(),
        format_name(m),
        time(m.seconds)
    );
    for line in report.reasons.iter().chain(&report.notes) {
        text += &format!("    {line}\n");
    }
    text
}
