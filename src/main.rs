mod app;
mod cli;
mod theme;

use eframe::egui::ViewportBuilder;
use std::path::PathBuf;
use std::process::ExitCode;

/// Also the name of the .desktop file and its StartupWMClass, so that desktops
/// find the icon.
const APP_ID: &str = "flac-checker";

/// For X11 when the app is not installed. Made from the .svg with
/// `rsvg-convert -w 128 -h 128`.
const ICON: &[u8] = include_bytes!("../data/flac-checker.png");

fn main() -> ExitCode {
    let (mut scan, mut json, mut only_paths) = (false, false, false);
    let mut paths = Vec::new();
    // `args()` would panic on a file name that is not UTF-8.
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            _ if only_paths => paths.push(PathBuf::from(arg)),
            Some("--") => only_paths = true,
            Some("--scan") => scan = true,
            Some("--json") => json = true,
            Some("-h" | "--help") => {
                print!("{}", cli::HELP);
                return ExitCode::SUCCESS;
            }
            Some("-V" | "--version") => {
                println!("{APP_ID} {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            Some(option) if option.starts_with('-') => {
                eprint!("Unknown option {option}\n\n{}", cli::HELP);
                return ExitCode::from(2);
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    if json && !scan || scan && paths.is_empty() {
        eprint!("{}", cli::HELP);
        return ExitCode::from(2);
    }
    if scan {
        return cli::run(&paths, json);
    }
    let mut viewport = ViewportBuilder::default()
        .with_title("FLAC Checker")
        .with_app_id(APP_ID)
        .with_inner_size([1100.0, 760.0])
        .with_min_inner_size([640.0, 480.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(ICON) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let result = eframe::run_native(
        APP_ID,
        options,
        Box::new(move |cc| {
            let theme = theme::System::follow(&cc.egui_ctx);
            Ok(Box::new(app::App::new(&cc.egui_ctx, paths, Some(theme))))
        }),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Cannot open the window: {e}");
            ExitCode::FAILURE
        }
    }
}
