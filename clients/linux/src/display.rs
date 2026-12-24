//! Which display server the session runs on, and which backends that means.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServer {
    X11,
    Wayland,
    /// No graphical session: DriVon cannot start.
    None,
}

/// From the session environment. Wayland wins when both are set (XWayland
/// sessions export DISPLAY too, but X11 capture there sees only X clients).
pub fn detect(env: &dyn Fn(&str) -> Option<String>) -> DisplayServer {
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    let kind = env("XDG_SESSION_TYPE").unwrap_or_default().to_ascii_lowercase();
    if kind == "wayland" || set("WAYLAND_DISPLAY") {
        DisplayServer::Wayland
    } else if kind == "x11" || set("DISPLAY") {
        DisplayServer::X11
    } else {
        DisplayServer::None
    }
}

/// The display server of this session. `DRIVON_DISPLAY=x11` or `wayland`
/// decides instead, for tests.
pub fn server() -> DisplayServer {
    static SERVER: std::sync::OnceLock<DisplayServer> = std::sync::OnceLock::new();
    *SERVER.get_or_init(|| match std::env::var("DRIVON_DISPLAY").as_deref() {
        Ok("x11") => DisplayServer::X11,
        Ok("wayland") => DisplayServer::Wayland,
        _ => detect(&|k| std::env::var(k).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn detects_the_session() {
        assert_eq!(
            detect(&env(&[("XDG_SESSION_TYPE", "wayland"), ("DISPLAY", ":0")])),
            DisplayServer::Wayland
        );
        assert_eq!(
            detect(&env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])),
            DisplayServer::Wayland
        );
        assert_eq!(detect(&env(&[("DISPLAY", ":0")])), DisplayServer::X11);
        assert_eq!(detect(&env(&[("XDG_SESSION_TYPE", "x11")])), DisplayServer::X11);
        assert_eq!(detect(&env(&[("DISPLAY", "")])), DisplayServer::None);
    }
}
