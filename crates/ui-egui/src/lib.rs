//! DBCraft user interface (egui). A client of the engine: database work goes through engine
//! commands (`bridge.rs`), so the CLI can do the same things.

pub mod app;
pub mod app_icon;
mod bridge;
mod compare;
pub mod control;
mod datasync;
mod design;
mod diagram;
mod dialogs;
mod editor;
mod grid;
pub mod icons;
mod keys;
#[cfg(target_os = "macos")]
mod mac_menu;
pub mod theme;
mod updates;
mod view;
pub mod widgets;

#[cfg(test)]
mod ui_tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dbcraft_engine::agent::{Agent, AgentSource};

pub use app::App;
pub use dbcraft_engine::selfupdate;
pub use dbcraft_i18n::Lang;
pub use theme::ThemeMode;

/// macOS: take this process out of the Dock. After the window is closed it still waits for the
/// new version to confirm, and the Dock would show that one as a second app.
pub fn leave_dock() {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        // Without success the icon stays; the update goes on either way.
        let _ = NSApplication::sharedApplication(mtm).setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
}

/// Options from the command line.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub theme: Option<ThemeMode>,
    pub lang: Option<Lang>,
    /// Demo connections served by the in-memory database (implied by `scene`).
    pub demo: bool,
    /// Named demo state, see [`App::apply_scene`].
    pub scene: Option<String>,
    /// Save a PNG of the window after a few frames and quit.
    /// Port of the control channel ([`control`]); `None` = closed.
    pub control: Option<u16>,
    pub screenshot: Option<PathBuf>,
    /// Use the operating system's window frame instead of DBCraft's own title bar.
    pub native_frame: bool,
    /// File to write once the window is up: the previous version waits for it.
    pub update_confirm: Option<PathBuf>,
    /// The previous version was started again because an update did not work.
    pub update_failed: bool,
    pub handover: Handover,
}

/// Where a downloaded update waits for the window to close; see [`selfupdate::apply`].
pub type Handover = Arc<std::sync::Mutex<Option<selfupdate::Staged>>>;

pub struct DbCraftApp {
    app: App,
    shot: Option<Shot>,
    control: Option<control::Control>,
    #[cfg(target_os = "macos")]
    menu: Option<mac_menu::MacMenu>,
    frame: u64,
    update_confirm: Option<PathBuf>,
    /// The app bundle whose left-over previous versions can go once this window works.
    cleanup_due: Option<PathBuf>,
}

struct Shot {
    path: PathBuf,
    requested: bool,
    done: Arc<AtomicBool>,
}

impl DbCraftApp {
    pub fn new(cc: &eframe::CreationContext<'_>, opts: Options) -> Self {
        let mode = opts.theme.unwrap_or(ThemeMode::System);
        theme::install(&cc.egui_ctx, mode);
        let session = if opts.demo || opts.scene.is_some() {
            dbcraft_engine::demo::session()
        } else if opts.update_confirm.is_some() {
            // Until this version has shown its window, the previous one may come back.
            dbcraft_engine::Session::load_unconfirmed()
        } else {
            dbcraft_engine::Session::load()
        };
        let load_error = session.load_error.clone();
        let mut app = App::new(session, mode, opts.lang.unwrap_or_else(Lang::from_env));
        app.custom_frame = !opts.native_frame;
        app.handover = Some(opts.handover);
        // Only a real window asks or looks on its own: not the demo, not screenshots.
        if !opts.demo && opts.scene.is_none() && opts.screenshot.is_none() {
            app.s.update.app = std::env::current_exe().ok().and_then(|exe| selfupdate::target(&exe));
            if opts.update_failed {
                app.dialog = Some(app::Dialog::UpdateFailed);
            } else if app.s.update_needs_consent() {
                app.dialog = Some(app::Dialog::UpdateConsent);
            }
            app.s.update_autocheck();
        }
        // Never right after an update: the previous version is still needed then.
        let cleanup_due = opts
            .update_confirm
            .is_none()
            .then(|| app.s.update.app.clone())
            .flatten();
        if let Some(scene) = &opts.scene {
            app.apply_scene(scene);
        }
        if let Some(e) = load_error {
            app.notify(dbcraft_i18n::trf(
                "Saved connections could not be read: {error}",
                &[("error", &e)],
            ));
        }
        let shot = opts.screenshot.map(|path| Shot {
            path,
            requested: false,
            done: Arc::new(AtomicBool::new(false)),
        });
        let demo = opts.demo || opts.scene.is_some();
        let control = opts
            .control
            .and_then(|port| open_control(port, demo, cc.egui_ctx.clone()));
        // The macOS menu bar replaces the menu inside the window. A screenshot keeps the latter,
        // it could not show the former.
        #[cfg(target_os = "macos")]
        let menu = (app.custom_frame && shot.is_none()).then(|| {
            let ctx = cc.egui_ctx.clone();
            mac_menu::MacMenu::install(app.lang, move || ctx.request_repaint())
        });
        #[cfg(target_os = "macos")]
        let menu = match menu {
            Some(Ok(m)) => {
                app.native_menu = true;
                Some(m)
            }
            Some(Err(e)) => {
                eprintln!("menu bar: {e}");
                None
            }
            None => None,
        };
        Self {
            app,
            #[cfg(target_os = "macos")]
            menu,
            shot,
            control,
            frame: 0,
            update_confirm: opts.update_confirm,
            cleanup_due,
        }
    }
}

fn open_control(port: u16, demo: bool, ctx: egui::Context) -> Option<control::Control> {
    let source = if demo { AgentSource::Demo } else { AgentSource::User };
    let token = std::env::var("DBCRAFT_CONTROL_TOKEN").ok();
    let dir = dbcraft_engine::store::config_dir();
    match control::start(port, token, dir, Agent::new(source), move || ctx.request_repaint()) {
        Ok(c) => {
            match &c.token_file {
                Some(f) => eprintln!("control: 127.0.0.1:{} (token in {})", c.port, f.display()),
                None => eprintln!("control: 127.0.0.1:{} (token from DBCRAFT_CONTROL_TOKEN)", c.port),
            }
            Some(c)
        }
        Err(e) => {
            eprintln!("control: {e}");
            None
        }
    }
}

/// Write a PNG into a new file readable by the user only: a screenshot may show data.
fn write_new_png(path: &std::path::Path, img: &image::RgbaImage) -> Result<(), String> {
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut file, &png.into_inner()).map_err(|e| e.to_string())
}

/// Answer `ui.screenshot`: a new `.png` file only, so nothing can be overwritten.
fn control_screenshot(ctx: &egui::Context, request: control::Request) {
    let path = PathBuf::from(request.params["path"].as_str().unwrap_or(""));
    let png = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
    if !path.is_absolute() || !png || path.symlink_metadata().is_ok() {
        let _ = request
            .reply
            .send(Err("path: an absolute .png file that does not exist yet".into()));
        return;
    }
    let reply = request.reply;
    ctx.request_screenshot(move |img| {
        let [w, h] = img.size;
        let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
        let saved = image::RgbaImage::from_raw(w as u32, h as u32, bytes)
            .ok_or_else(|| "invalid image buffer".to_string())
            .and_then(|buf| write_new_png(&path, &buf));
        let _ = reply.send(saved.map(|()| serde_json::json!({ "path": path })));
    });
}

impl DbCraftApp {
    /// Answer control requests between frames.
    fn handle_control(&mut self, ctx: &egui::Context) {
        let Some(c) = &self.control else { return };
        while let Ok(request) = c.requests.try_recv() {
            let answer = match request.method.as_str() {
                "ui.screenshot" => {
                    control_screenshot(ctx, request);
                    continue;
                }
                "ui.state" => Ok(self.app.control_state()),
                "ui.run" => self.app.control_run(request.params["id"].as_str().unwrap_or("")),
                _ => Err("unknown method".into()),
            };
            let _ = request.reply.send(answer);
            ctx.request_repaint();
        }
    }
}

impl eframe::App for DbCraftApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame += 1;
        // "It works" needs one whole frame drawn before: this is at least the second.
        if ui.ctx().cumulative_frame_nr() >= 2 {
            if self.update_confirm.as_deref().is_some_and(selfupdate::confirm) {
                self.update_confirm = None;
                self.app.s.release_private_data();
            }
            if let Some(bundle) = self.cleanup_due.take() {
                selfupdate::cleanup(&bundle);
            }
        }
        if self.update_confirm.is_some() || self.cleanup_due.is_some() {
            ui.ctx().request_repaint();
        }
        self.handle_control(ui.ctx());
        #[cfg(target_os = "macos")]
        if let Some(menu) = &mut self.menu
            && let Err(e) = menu.update(&mut self.app)
        {
            eprintln!("menu bar: {e}");
        }
        self.app.show(ui);

        if let Some(shot) = &mut self.shot {
            let ctx = ui.ctx().clone();
            ctx.request_repaint();
            if shot.done.load(Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else if !shot.requested && self.frame > 12 {
                shot.requested = true;
                let path = shot.path.clone();
                let done = shot.done.clone();
                let repaint = ctx.clone();
                ctx.request_screenshot(move |img| {
                    let [w, h] = img.size;
                    let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                    match image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                        Some(buf) => match buf.save(&path) {
                            Ok(()) => eprintln!("screenshot: {}", path.display()),
                            Err(e) => eprintln!("screenshot: {e}"),
                        },
                        None => eprintln!("screenshot: invalid image buffer"),
                    }
                    done.store(true, Ordering::SeqCst);
                    repaint.request_repaint();
                });
            }
        }
    }
}
