//! Shortcuts as text ("ctrl+space"), as X key symbols, and the ones that
//! are a bad idea.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// Lowercase: `space`, `k`, `f5`.
    pub key: String,
}

const NAMED: [(&str, u32, &str); 17] = [
    ("space", 0x20, "Space"),
    ("enter", 0xff0d, "Enter"),
    ("tab", 0xff09, "Tab"),
    ("backspace", 0xff08, "Backspace"),
    ("escape", 0xff1b, "Esc"),
    ("delete", 0xffff, "Del"),
    ("insert", 0xff63, "Insert"),
    ("home", 0xff50, "Home"),
    ("end", 0xff57, "End"),
    ("pageup", 0xff55, "Page Up"),
    ("pagedown", 0xff56, "Page Down"),
    ("left", 0xff51, "Left"),
    ("up", 0xff52, "Up"),
    ("right", 0xff53, "Right"),
    ("down", 0xff54, "Down"),
    ("pause", 0xff13, "Pause"),
    ("scrolllock", 0xff14, "Scroll Lock"),
];

impl Hotkey {
    pub fn parse(s: &str) -> Option<Hotkey> {
        let mut h = Hotkey {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            key: String::new(),
        };
        for part in s.to_ascii_lowercase().split('+').map(str::trim) {
            match part {
                "ctrl" | "control" => h.ctrl = true,
                "alt" => h.alt = true,
                "shift" => h.shift = true,
                "win" | "super" | "meta" => h.win = true,
                key if h.key.is_empty() && !key.is_empty() => h.key = key.into(),
                _ => return None,
            }
        }
        h.keysym().is_some().then_some(h)
    }

    /// What X calls the key.
    pub fn keysym(&self) -> Option<u32> {
        if let Some((_, sym, _)) = NAMED.iter().find(|n| n.0 == self.key) {
            return Some(*sym);
        }
        if let Some(n) = self.key.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
            return (1..=24).contains(&n).then_some(0xffbd + n);
        }
        let mut c = self.key.chars();
        match (c.next(), c.next()) {
            (Some(c), None) if c.is_ascii_alphanumeric() => Some(c as u32),
            _ => None,
        }
    }

    /// As the desktop portal reads it: `CTRL+LOGO+space`.
    pub fn portal(&self) -> String {
        let key = match self.key.as_str() {
            "enter" => "Return".into(),
            "pageup" => "Page_Up".into(),
            "pagedown" => "Page_Down".into(),
            "scrolllock" => "Scroll_Lock".into(),
            "backspace" => "BackSpace".into(),
            k if k.len() == 1 || k == "space" => k.to_string(),
            k => k[..1].to_uppercase() + &k[1..],
        };
        [
            (self.ctrl, "CTRL"),
            (self.alt, "ALT"),
            (self.shift, "SHIFT"),
            (self.win, "LOGO"),
        ]
        .into_iter()
        .filter(|p| p.0)
        .map(|p| p.1.to_string())
        .chain([key])
        .collect::<Vec<_>>()
        .join("+")
    }

    pub fn text(&self) -> String {
        self.join(|m| m.to_ascii_lowercase(), self.key.clone(), "+")
    }

    /// As people read it: `Ctrl + Space`.
    pub fn display(&self) -> String {
        let key = NAMED
            .iter()
            .find(|n| n.0 == self.key)
            .map_or_else(|| self.key.to_uppercase(), |n| n.2.to_string());
        self.join(|m| m.to_string(), key, " + ")
    }

    fn join(&self, m: impl Fn(&str) -> String, key: String, by: &str) -> String {
        let mut out: Vec<String> = [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Super"),
        ]
        .into_iter()
        .filter(|p| p.0)
        .map(|p| m(p.1))
        .collect();
        out.push(key);
        out.join(by)
    }

    /// Why this shortcut cannot be used, or None.
    pub fn problem(&self) -> Option<String> {
        if self.key == "escape" {
            return Some("Esc is kept for stopping: Esc twice always stops everything.".into());
        }
        let function =
            self.key.starts_with('f') && self.key.len() > 1 || matches!(self.key.as_str(), "pause" | "scrolllock");
        if !(self.ctrl || self.alt || self.win || function) {
            return Some("Add Ctrl, Alt or Super so normal typing never triggers it.".into());
        }
        let used = [
            ("ctrl+c", "Copy"),
            ("ctrl+v", "Paste"),
            ("ctrl+x", "Cut"),
            ("ctrl+z", "Undo"),
            ("ctrl+y", "Redo"),
            ("ctrl+a", "Select all"),
            ("ctrl+s", "Save"),
            ("ctrl+p", "Print"),
            ("ctrl+n", "New"),
            ("ctrl+o", "Open"),
            ("ctrl+f", "Find"),
            ("ctrl+t", "New tab"),
            ("ctrl+w", "Close tab"),
            ("alt+tab", "switching windows"),
            ("alt+f4", "Close window"),
            ("alt+space", "the window menu"),
            ("alt+f1", "the app menu"),
            ("alt+f2", "running a command"),
            ("ctrl+alt+t", "the terminal"),
            ("ctrl+alt+delete", "logging out"),
            ("super+l", "locking the screen"),
            ("super+d", "showing the desktop"),
            ("super+a", "the list of apps"),
            ("super+s", "the overview"),
            ("super+v", "notifications"),
            ("super+space", "the keyboard language"),
            ("super+tab", "switching apps"),
        ];
        let me = self.text();
        used.iter()
            .find(|(k, _)| *k == me)
            .map(|(_, what)| format!("{} is used for {what}. Pick another one.", self.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_shows_shortcuts() {
        let h = Hotkey::parse("Ctrl+Shift+K").unwrap();
        assert_eq!(
            (h.keysym(), h.text().as_str(), h.display().as_str()),
            (Some(0x6b), "ctrl+shift+k", "Ctrl + Shift + K")
        );
        assert_eq!(Hotkey::parse("ctrl+space").unwrap().keysym(), Some(0x20));
        assert_eq!(Hotkey::parse("f13").unwrap().keysym(), Some(0xffca));
        assert_eq!(Hotkey::parse("ctrl+win+pageup").unwrap().portal(), "CTRL+LOGO+Page_Up");
        for bad in ["", "ctrl", "ctrl+", "ctrl+foo", "a+b", "f25"] {
            assert_eq!(Hotkey::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn refuses_shortcuts_that_break_other_things() {
        let p = |s: &str| Hotkey::parse(s).unwrap().problem();
        assert!(p("ctrl+space").is_none() && p("f8").is_none() && p("ctrl+alt+l").is_none());
        for bad in ["k", "shift+k", "escape", "ctrl+c", "super+l"] {
            assert!(p(bad).is_some(), "{bad}");
        }
    }
}
