//! Prints the raw measurements as JSON lines, for calibration.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn main() {
    let files: Vec<_> = std::env::args_os().skip(1).collect();
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(file) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let file = Path::new(file);
                    match spekinfo::analysis::measure(file, &AtomicBool::new(false), false) {
                        Ok(m) => println!("{}", serde_json::json!({"file": file, "m": m})),
                        Err(e) => eprintln!("{}: {e}", file.display()),
                    }
                }
            });
        }
    });
}
