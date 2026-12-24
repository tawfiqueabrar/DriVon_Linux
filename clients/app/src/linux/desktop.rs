//! The screens, the pointer and the light or dark look.

use std::sync::OnceLock;

use freefall_linux::x11::X11;
use gtk::gio;
use gtk::gio::prelude::*;

use crate::overlay::geom::{Rect, rect};

/// The connection for plain questions, shared by every thread. On Wayland it
/// is XWayland's, which DriVon's own windows use.
pub fn x() -> Option<&'static X11> {
    static X: OnceLock<Option<X11>> = OnceLock::new();
    X.get_or_init(|| {
        X11::connect()
            .map_err(|e| eprintln!("no connection to the screen: {e}"))
            .ok()
    })
    .as_ref()
}

pub fn pointer() -> (f64, f64) {
    x().map_or((0.0, 0.0), X11::pointer)
}

/// How much bigger than usual things are drawn: what the desktop tells X
/// programs (96 dots an inch is 1).
fn scale() -> f64 {
    let dpi = x()
        .and_then(|x| x11rb::resource_manager::new_from_default(&x.conn).ok())
        .and_then(|db| db.get_value::<f64>("Xft.dpi", "").ok().flatten())
        .unwrap_or(96.0);
    (dpi / 96.0).clamp(1.0, 4.0)
}

/// Every screen: its area in pixels and its scale.
pub fn displays() -> Vec<(Rect, f64)> {
    let k = scale();
    x().map(X11::monitors)
        .unwrap_or_default()
        .into_iter()
        .map(|m| (rect(m[0], m[1], m[2], m[3]), k))
        .collect()
}

fn setting(schema: &str, key: &str) -> Option<String> {
    // A setting that is not installed would end the program, so look first.
    let known = gio::SettingsSchemaSource::default()?.lookup(schema, true)?;
    known
        .has_key(key)
        .then(|| gio::Settings::new(schema).value(key))
        .and_then(|v| v.str().map(str::to_string))
}

/// Apps are dark: GNOME's switch, else a theme with "dark" in its name.
pub fn dark() -> bool {
    let gnome = "org.gnome.desktop.interface";
    match setting(gnome, "color-scheme").as_deref() {
        Some("prefer-dark") => return true,
        Some("prefer-light") => return false,
        _ => {}
    }
    ["org.cinnamon.desktop.interface", "org.mate.interface", gnome]
        .iter()
        .find_map(|s| setting(s, "gtk-theme"))
        .is_some_and(|t| t.to_lowercase().contains("dark"))
}
