//! hdrview: a fast image viewer that shows HDR photos in HDR.

mod app;
mod convert;
mod decode;
mod details;
mod files;
mod gallery;
mod headroom;
mod icons;
mod keys;
mod loader;
mod perf;
mod present;
mod settings;
mod title;
#[cfg(all(unix, not(target_os = "macos")))]
mod wayland;

use std::path::PathBuf;
use std::process::ExitCode;

use decode::DecodeTarget;

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("hdrview=info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--check") {
        return check(&args[1..]);
    }
    let start = args.into_iter().find(|a| !a.starts_with("--")).map(PathBuf::from);

    let settings = settings::Settings::load();
    let mut options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        viewport: egui::ViewportBuilder::default().with_title("hdrview").with_app_id("hdrview").with_inner_size([1400.0, 900.0]).with_maximized(settings.start_maximized),
        ..Default::default()
    };
    // an scRGB (Rgba16Float) surface when the system offers one; winit's default backend is
    // native Wayland, which HDR needs (X11/XWayland windows never get an HDR surface)
    options.wgpu_options.surface.prefer_hdr = std::env::var("HDRVIEW_HDR").as_deref() != Ok("0");
    match eframe::run_native("hdrview", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, start, settings))))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hdrview: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `--check [--fit-only] [--raw-hdr | --raw-sdr] <file|dir>…`: decode headlessly at screen size (and full size), report
/// kind and timings.
fn check(args: &[String]) -> ExitCode {
    let fit_only = args.iter().any(|a| a == "--fit-only");
    let flag = |name: &str| args.iter().any(|a| a == name);
    let raw = decode::RawMode::new(flag("--raw-hdr"), flag("--raw-sdr"), decode::RawLook::default());
    let mut paths: Vec<PathBuf> = Vec::new();
    for a in args.iter().filter(|a| !a.starts_with("--")) {
        let p = PathBuf::from(a);
        if p.is_dir() {
            paths.extend(files::list(&p).0);
        } else {
            paths.push(p);
        }
    }
    let mut failed = 0;
    for p in &paths {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let fit = DecodeTarget { fit: Some((2880, 1800)), max_side: 16384, raw };
        let full = DecodeTarget { fit: None, ..fit };
        let full_res = if fit_only { decode::decode_file(p, &fit) } else { decode::decode_file(p, &full) };
        match (decode::decode_file(p, &fit), full_res) {
            (Ok(a), Ok(b)) => println!(
                "{name:<28} {:<5} {:<24} {:>5}x{:<5} peak {:>6.2}  fit {:>4}x{:<4} {:>6.0} ms  full {:>6.0} ms",
                a.format,
                a.kind.label(),
                b.source_width,
                b.source_height,
                b.peak,
                a.width,
                a.height,
                a.decode_ms,
                b.decode_ms
            ),
            (Err(e), _) | (_, Err(e)) => {
                failed += 1;
                println!("{name:<28} ERROR {e}");
            }
        }
    }
    if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
