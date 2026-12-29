//! Finds music files and checks many at once.

use crate::analysis;
use crate::source::EXTENSIONS;
use crate::verdict::{self, Report};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub enum Event {
    /// All files, before the first one is checked.
    Found(Vec<PathBuf>),
    /// A folder that could not be read.
    Skipped(String),
    Checked(PathBuf, Result<Box<Report>, String>),
}

/// `threads`: see [`analysis::measure`].
pub fn check(path: &Path, cancel: &AtomicBool, threads: bool) -> Result<Report, String> {
    analysis::measure(path, cancel, threads).map(verdict::judge)
}

/// Checks files and folders. Returns when everything is done or cancelled.
///
/// `deep`: also the folders inside. Files in `known` are found, but not checked again.
pub fn run(
    paths: &[PathBuf],
    deep: bool,
    known: &HashSet<PathBuf>,
    cancel: &AtomicBool,
    report: impl Fn(Event) + Sync,
) {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            find(path, deep, cancel, &mut files, &report);
        } else {
            // Named by the user: check it whatever it is called.
            files.push(path.clone());
        }
    }
    files.sort();
    files.dedup();
    report(Event::Found(files.clone()));
    files.retain(|file| !known.contains(file));
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    // One or two files leave most cores idle.
    let idle = files.len() <= threads / 4;
    std::thread::scope(|scope| {
        for _ in 0..threads.min(files.len()) {
            scope.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    // A crash on one strange file must not end the whole scan.
                    let result = std::panic::catch_unwind(|| check(file, cancel, idle))
                        .unwrap_or_else(|_| Err("the check crashed on this file".into()));
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    report(Event::Checked(file.clone(), result.map(Box::new)));
                }
            });
        }
    });
}

/// Links to folders are not followed: they can form a circle.
fn find(
    folder: &Path,
    deep: bool,
    cancel: &AtomicBool,
    files: &mut Vec<PathBuf>,
    report: &impl Fn(Event),
) {
    let skipped = |e: std::io::Error| {
        report(Event::Skipped(format!(
            "Cannot read {}: {e}",
            folder.display()
        )));
    };
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) => return skipped(e),
    };
    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => return skipped(e),
        };
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            if deep {
                find(&path, deep, cancel, files, report);
            }
        } else if path
            .extension()
            .is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
            && path.is_file()
        {
            files.push(path);
        }
    }
}
