//! Shortcut hints as the system writes them. Texts say "Ctrl+…" (German "Strg+…"); macOS shows
//! its symbols. The bindings themselves are in `view.rs` and `mac_menu.rs`.

use std::borrow::Cow;
use std::cell::Cell;

thread_local! {
    /// The fonts can draw ⌘, ⇧ and ⌃ (egui's own have none of them). Per thread like the UI
    /// itself: a test without the font must not get symbols from one that loaded it.
    static SYMBOLS: Cell<bool> = const { Cell::new(false) };
}

/// macOS: take the key symbols from the system's symbol font (read, not shipped). Without it
/// the hints spell the keys out.
#[cfg(target_os = "macos")]
pub fn install_symbols(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    let Ok(bytes) = std::fs::read("/System/Library/Fonts/Apple Symbols.ttf") else {
        return;
    };
    let families = [egui::FontFamily::Proportional, egui::FontFamily::Monospace];
    ctx.add_font(FontInsert::new(
        "apple-symbols",
        egui::FontData::from_owned(bytes),
        families
            .into_iter()
            .map(|family| InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            })
            .collect(),
    ));
    SYMBOLS.set(true);
}

/// A text with shortcut hints, for this system.
pub fn hint(text: &str) -> Cow<'_, str> {
    if cfg!(target_os = "macos") {
        Cow::Owned(mac(text, SYMBOLS.get()))
    } else {
        Cow::Borrowed(text)
    }
}

/// Control stays Control where it is bound as such (⌘Tab and ⌘Space belong to the system);
/// everything else is ⌘. Shift comes before ⌘, as Apple writes it.
pub fn mac(text: &str, symbols: bool) -> String {
    let [shift_cmd, ctrl, cmd] = if symbols {
        ["⇧⌘", "⌃", "⌘"]
    } else {
        ["Shift+Cmd+", "Ctrl+", "Cmd+"]
    };
    let mut s = text.to_string();
    for written in ["Ctrl+", "Strg+"] {
        // Marked first, so that a "Ctrl+" just written is not replaced again.
        s = s.replace(&format!("{written}Shift+"), "\u{1}");
        s = s.replace(&format!("{written}Tab"), "\u{2}Tab");
        s = s.replace(&format!("{written}Space"), "\u{2}Space");
        s = s.replace(written, "\u{3}");
    }
    s.replace('\u{1}', shift_cmd)
        .replace('\u{2}', ctrl)
        .replace('\u{3}', cmd)
}

#[cfg(test)]
mod tests {
    use super::mac;

    #[test]
    fn mac_writes_its_symbols() {
        assert_eq!(mac("Ctrl+N", true), "⌘N");
        assert_eq!(mac("Ctrl+Shift+Enter", true), "⇧⌘Enter");
        assert_eq!(mac("Ctrl+Tab", true), "⌃Tab");
        assert_eq!(mac("Ctrl+Space", true), "⌃Space");
        assert_eq!(mac("Neue Abfrage (Strg+T)", true), "Neue Abfrage (⌘T)");
        assert_eq!(mac("F5", true), "F5");
        assert_eq!(mac("Ctrl+Space", false), "Ctrl+Space");
        assert_eq!(mac("Ctrl+Shift+Enter", false), "Shift+Cmd+Enter");
    }
}
