//! The macOS menu bar, built from the same [`MENUS`] as the menu inside the window elsewhere.
//!
//! A key equivalent of a menu item never reaches the window, so only ⌘ combinations that mean
//! the same everywhere get one. All others stay with `App::shortcuts`.

use std::sync::mpsc;

use dbcraft_i18n::{Lang, tr};
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};

use crate::app::{App, MENUS, command_meta};

/// Commands that live in the application menu.
const APP_MENU: [&str; 3] = ["app.about", "app.settings", "app.quit"];

pub struct MacMenu {
    events: mpsc::Receiver<String>,
    /// The entries with their command and whether they are greyed out.
    items: Vec<(&'static str, MenuItem, bool)>,
    /// Kept alive for as long as it is shown.
    menu: Menu,
    lang: Lang,
}

fn accelerator(id: &str) -> Option<Accelerator> {
    let meta = Modifiers::META;
    let (mods, key) = match id {
        "conn.new" => (meta, Code::KeyN),
        "query.new" => (meta, Code::KeyT),
        "query.run" => (meta, Code::Enter),
        "query.runAll" => (meta | Modifiers::SHIFT, Code::Enter),
        "query.explain" => (meta, Code::KeyE),
        "data.filter" => (meta, Code::KeyF),
        "data.addRow" => (meta, Code::KeyI),
        "table.design" => (meta, Code::KeyD),
        "view.toggleSidebar" => (meta, Code::KeyB),
        "view.toggleBottom" => (meta, Code::KeyJ),
        "app.palette" => (meta, Code::KeyK),
        "app.settings" => (meta, Code::Comma),
        "app.quit" => (meta, Code::KeyQ),
        _ => return None,
    };
    Some(Accelerator::new(mods, key))
}

impl MacMenu {
    /// Build the menu bar and show it; `wake` asks for a frame after a click.
    pub fn install(lang: Lang, wake: impl Fn() + Send + Sync + 'static) -> muda::Result<Self> {
        let (tx, events) = mpsc::channel();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            // A closed channel means the window is gone.
            if tx.send(e.id.0).is_ok() {
                wake();
            }
        })));
        let (menu, items) = build()?;
        menu.init_for_nsapp();
        Ok(Self {
            events,
            items,
            menu,
            lang,
        })
    }

    /// Run what was clicked and keep labels and greying out up to date.
    pub fn update(&mut self, app: &mut App) -> muda::Result<()> {
        if self.lang != app.lang {
            let (menu, items) = build()?;
            self.menu.remove_for_nsapp();
            menu.init_for_nsapp();
            (self.menu, self.items, self.lang) = (menu, items, app.lang);
        }
        while let Ok(clicked) = self.events.try_recv() {
            if let Some((id, ..)) = self.items.iter().find(|(_, item, _)| item.id().0 == clicked) {
                app.menu_command(id);
            }
        }
        let free = app.dialog.is_none() && app.palette.is_none();
        for (id, item, enabled) in &mut self.items {
            let now = free && app.enabled(id);
            if *enabled != now {
                item.set_enabled(now);
                *enabled = now;
            }
        }
        Ok(())
    }
}

type Items = Vec<(&'static str, MenuItem, bool)>;

fn item(into: &Submenu, id: &'static str, items: &mut Items) -> muda::Result<()> {
    let Some((label, _)) = command_meta(id) else {
        return Ok(());
    };
    let entry = MenuItem::new(tr(label), true, accelerator(id));
    into.append(&entry)?;
    items.push((id, entry, true));
    Ok(())
}

fn build() -> muda::Result<(Menu, Items)> {
    let menu = Menu::new();
    let mut items = Items::new();

    // The first submenu is the application menu; macOS names it after the app.
    let app = Submenu::new("DBCraft", true);
    item(&app, "app.about", &mut items)?;
    app.append(&PredefinedMenuItem::separator())?;
    item(&app, "app.settings", &mut items)?;
    app.append(&PredefinedMenuItem::separator())?;
    app.append(&PredefinedMenuItem::hide(Some(tr("Hide DBCraft"))))?;
    app.append(&PredefinedMenuItem::hide_others(Some(tr("Hide others"))))?;
    app.append(&PredefinedMenuItem::show_all(Some(tr("Show all"))))?;
    app.append(&PredefinedMenuItem::separator())?;
    // Our own "Quit": it asks about unsaved changes first.
    item(&app, "app.quit", &mut items)?;
    menu.append(&app)?;

    for (title, ids) in MENUS {
        let sub = Submenu::new(tr(title), true);
        // Separators only between entries, after the moved ones are left out.
        let mut separate = false;
        let mut filled = false;
        for &id in *ids {
            if id == "-" {
                separate = filled;
            } else if !APP_MENU.contains(&id) {
                if std::mem::take(&mut separate) {
                    sub.append(&PredefinedMenuItem::separator())?;
                }
                item(&sub, id, &mut items)?;
                filled = true;
            }
        }
        if filled {
            menu.append(&sub)?;
        }
    }

    let window = Submenu::new(tr("Window"), true);
    window.append(&PredefinedMenuItem::minimize(Some(tr("Minimize"))))?;
    window.append(&PredefinedMenuItem::maximize(Some(tr("Zoom"))))?;
    menu.append(&window)?;
    window.set_as_windows_menu_for_nsapp();
    Ok((menu, items))
}
