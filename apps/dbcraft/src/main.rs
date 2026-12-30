// No console window behind the app on Windows (release builds).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! DBCraft desktop app.
//!
//! ```text
//! dbcraft [--demo] [--theme light|dark|system] [--scene NAME] [--screenshot out.png] [--size 1440x900] [--native-frame] [--lang de|en] [--write-icon file.png|file.ico]
//! ```
//! Scenes: empty, main, edits, filter, readonly, live, query, complete, mssql, explain, design, ddl,
//! connect, ssh, agents, drop, export, palette, jobs, history, log.

use dbcraft_ui_egui::{DbCraftApp, Lang, Options, ThemeMode};

const USAGE: &str = "dbcraft [--demo] [--theme light|dark|system] [--scene NAME] [--screenshot out.png] [--size WxH] [--native-frame] [--lang de|en] [--write-icon file.png|file.ico] [--control PORT]";

/// The icon set while running. Inside a Mac app bundle there is none: macOS already shows the
/// bundle's own icon, and one set at runtime appears larger in the Dock than that.
fn window_icon() -> eframe::egui::IconData {
    let bundled = cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|exe| exe.parent().is_some_and(|p| p.ends_with("Contents/MacOS")));
    if bundled {
        // eframe leaves the system's icon alone for an empty one.
        eframe::egui::IconData::default()
    } else {
        dbcraft_ui_egui::app_icon::icon_data()
    }
}

/// The start options that should survive an update.
fn keep_args() -> Vec<std::ffi::OsString> {
    let mut kept = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--native-frame") => kept.push(a),
            Some("--lang" | "--theme" | "--control") => {
                kept.push(a);
                kept.extend(args.next());
            }
            _ => {}
        }
    }
    kept
}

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
            "--control" => {
                let port = args.next().and_then(|p| p.parse().ok());
                if port.is_none() {
                    eprintln!("--control needs a port number\n{USAGE}");
                    std::process::exit(2);
                }
                opts.control = port;
            }
            "--demo" => opts.demo = true,
            "--version" => {
                // The updater checks this line before it installs a new version.
                println!("dbcraft {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            dbcraft_ui_egui::selfupdate::CONFIRM_ARG => {
                opts.update_confirm = args.next().map(Into::into);
                if let Some(path) = &opts.update_confirm {
                    dbcraft_ui_egui::selfupdate::announce(path);
                    // A test build that fails right after an update, to see the way back.
                    #[cfg(feature = "update-test")]
                    if option_env!("DBCRAFT_TEST_CRASH").is_some() {
                        std::process::exit(1);
                    }
                }
            }
            dbcraft_ui_egui::selfupdate::FAILED_ARG => opts.update_failed = true,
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
            "--write-icon" => {
                let path = args.next().unwrap_or_else(|| "dbcraft.png".into());
                if let Err(e) = dbcraft_ui_egui::app_icon::write_icon(std::path::Path::new(&path), 512) {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
                return Ok(());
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
        .with_icon(std::sync::Arc::new(window_icon()))
        .with_inner_size(size)
        .with_min_inner_size([1024.0, 640.0]);
    if !opts.native_frame {
        viewport = if cfg!(target_os = "macos") {
            // Keep the system's window buttons and resizing, draw our title bar below them.
            viewport
                .with_fullsize_content_view(true)
                .with_titlebar_shown(false)
                .with_title_shown(false)
        } else {
            viewport.with_decorations(false)
        };
    }
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let handover = opts.handover.clone();
    let result = eframe::run_native(
        "DBCraft",
        native,
        Box::new(move |cc| Ok(Box::new(DbCraftApp::new(cc, opts)))),
    );
    // The window is gone and everything is closed: now the apps can be exchanged.
    let staged = handover.lock().ok().and_then(|mut slot| slot.take());
    if let Some(staged) = staged {
        dbcraft_ui_egui::leave_dock();
        dbcraft_ui_egui::selfupdate::apply(staged, &keep_args());
    }
    result
}
