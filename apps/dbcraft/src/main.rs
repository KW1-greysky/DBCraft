// No console window behind the app on Windows (release builds).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! DBCraft desktop app.
//!
//! ```text
//! dbcraft [--demo] [--theme light|dark|system] [--scene NAME] [--screenshot out.png] [--size 1440x900] [--native-frame] [--lang de|en]
//! ```
//! Scenes: empty, main, edits, filter, readonly, live, query, complete, mssql, explain, design, ddl,
//! connect, ssh, agents, drop, export, palette, jobs, history, log.

use dbcraft_ui_egui::{DbCraftApp, Lang, Options, ThemeMode};

const USAGE: &str = "dbcraft [--demo] [--theme light|dark|system] [--scene NAME] [--screenshot out.png] [--size WxH] [--native-frame] [--lang de|en]";

fn main() -> eframe::Result {
    let mut opts = Options::default();
    let mut size = [1440.0_f32, 900.0];
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--theme" => {
                opts.theme = match args.next().as_deref() {
                    Some("light") => Some(ThemeMode::Light),
                    Some("dark") => Some(ThemeMode::Dark),
                    _ => Some(ThemeMode::System),
                }
            }
            "--scene" => opts.scene = args.next(),
            "--demo" => opts.demo = true,
            "--native-frame" => opts.native_frame = true,
            "--lang" => {
                opts.lang = match args.next().as_deref() {
                    Some("de") => Some(Lang::De),
                    Some("en") => Some(Lang::En),
                    _ => None,
                }
            }
            "--screenshot" => opts.screenshot = args.next().map(Into::into),
            "--size" => {
                if let Some((w, h)) = args.next().as_deref().and_then(|s| s.split_once('x'))
                    && let (Ok(w), Ok(h)) = (w.parse(), h.parse())
                {
                    size = [w, h];
                }
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => eprintln!("unknown option: {other}\n{USAGE}"),
        }
    }

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("DBCraft")
        .with_app_id("dbcraft")
        .with_inner_size(size)
        .with_min_inner_size([1024.0, 640.0]);
    if !opts.native_frame {
        viewport = viewport.with_decorations(false);
    }
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "DBCraft",
        native,
        Box::new(move |cc| Ok(Box::new(DbCraftApp::new(cc, opts)))),
    )
}
