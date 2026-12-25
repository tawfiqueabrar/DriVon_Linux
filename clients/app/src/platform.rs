//! What a session needs from the computer. `linux` is the real one; `fake`
//! stands in for it in tests, so the whole session runs on any OS.

use freefall_client_core::backend::{Accessibility, Capture, Input};
use freefall_client_core::privacy::TargetBinding;

/// A running app.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    pub binding: TargetBinding,
    pub name: String,
}

/// The control that has the keyboard.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Focus {
    pub role: String,
    pub title: String,
    pub context: Option<String>,
    /// The app's program file, such as `gedit`.
    pub program: Option<String>,
}

/// What `open` opened.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    /// `app`, `folder`, `url` or `draft`.
    pub kind: &'static str,
    /// The app that receives what is typed next, when it is known.
    pub app: Option<App>,
}

/// Clicks and types through AT-SPI at a point of the screen, without
/// the pointer. None: nothing there can be used that way, so post input.
pub trait Points {
    fn click(&mut self, x: f64, y: f64, target: TargetBinding) -> Option<&'static str>;
    /// Add `text` to the field the last click chose, if there is one.
    fn type_text(&mut self, text: &str, target: TargetBinding) -> Option<&'static str>;
    fn focus(&mut self) -> Option<Focus>;
    /// The control under a point of the screen.
    fn at(&mut self, x: f64, y: f64) -> Option<Focus>;
}

pub trait Platform: Send + Sync {
    /// Called first on every thread that uses the backends.
    fn thread(&self) {}
    fn capture(&self, target: Option<TargetBinding>) -> Result<Box<dyn Capture>, String>;
    fn accessibility(&self, background: bool) -> Result<Box<dyn Accessibility>, String>;
    fn input(&self) -> Result<Box<dyn Input>, String>;
    fn points(&self) -> Result<Box<dyn Points>, String>;
    fn start_time(&self, pid: u32) -> Option<u64>;
    /// The app in front, never this one.
    fn frontmost(&self) -> Option<App>;
    /// Who owns the window at a point. This app's own windows count.
    fn owner_at(&self, x: f64, y: f64) -> Option<App>;
    fn find_app(&self, name: &str) -> Option<App>;
    fn activate(&self, app: TargetBinding) -> bool;
    fn pointer(&self) -> (f64, f64);
    /// Wait until the last click or key has done its work: the app answers
    /// again and no other window is coming to the front.
    fn settle(&self) {}
    /// The user stopped: end what waits or types on another thread.
    fn halt(&self) {}
    /// Whether taking pictures can end and begin again unseen. On Wayland the
    /// desktop would ask the user again.
    fn capture_can_rest(&self) -> bool {
        false
    }
    /// Give the keyboard back to the user's app if one of DriVon's own windows
    /// has it, so that nothing is typed into DriVon itself.
    fn hand_over(&self) -> Result<(), String> {
        Ok(())
    }
    /// `front`: bring what was opened to the front (Drive).
    fn open(&self, what: &Target, front: bool) -> Result<Opened, String>;
    fn copy_png(&self, png: &[u8]) -> Result<(), String>;
    fn windows_of(&self, app: TargetBinding) -> Vec<[f64; 4]>;
}

/// What an `open` line names, checked before anything runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A link, and the browser the user named for it.
    Url(String, Option<String>),
    Mail(String),
    Folder(&'static str),
    App(String),
}

const FOLDERS: [(&str, &str); 13] = [
    ("home", "home"),
    ("desktop", "desktop"),
    ("documents", "documents"),
    ("downloads", "downloads"),
    ("pictures", "pictures"),
    ("photos folder", "pictures"),
    ("music", "music"),
    ("movies", "videos"),
    ("videos", "videos"),
    ("this pc", "computer"),
    ("computer", "computer"),
    ("recycle bin", "trash"),
    ("trash", "trash"),
];

impl Target {
    /// Web links, mail drafts, the user's folders and installed apps, nothing
    /// else: never a file path, a script, a command or another scheme.
    pub fn parse(text: &str) -> Result<Target, String> {
        let t = text.trim();
        if t.is_empty() || t.chars().count() > 200 || t.chars().any(char::is_control) {
            return Err("open_invalid_url".into());
        }
        let lower = t.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://")) {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            let ok = !host.is_empty() && !host.contains('@') && !t.contains([' ', '"', '\\', '<', '>', '`', '^']);
            return if ok {
                Ok(Target::Url(t.into(), None))
            } else {
                Err("open_invalid_url".into())
            };
        }
        if lower.starts_with("mailto:") {
            // An attachment is a file of the user's: a link may not pick one.
            let bad = t.contains([' ', '"', '\\', '<', '>']) || lower.contains("attach");
            return if bad {
                Err("open_invalid_url".into())
            } else {
                Ok(Target::Mail(t.into()))
            };
        }
        // "Firefox https://example.com": the link in that browser.
        if let Some((browser, link)) = t.rsplit_once(' ')
            && !browser.contains([':', '/', '\\'])
            && let Ok(Target::Url(u, None)) = Target::parse(link)
            && link.contains("://")
        {
            return Ok(Target::Url(u, Some(browser.trim().into())));
        }
        let folder = lower
            .trim_end_matches(" folder")
            .trim_start_matches("the ")
            .trim_start_matches("my ");
        if let Some((_, f)) = FOLDERS.iter().find(|(n, _)| *n == folder || *n == lower) {
            return Ok(Target::Folder(f));
        }
        if let Some((scheme, _)) = t.split_once(':')
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            return Err("open_scheme_refused".into());
        }
        if t.contains(['/', '\\', '"', '<', '>', '|', '*', '?', '%', ';', '&', '^', '`', '$']) {
            return Err("open_not_found".into());
        }
        // A bare site name, as people say it.
        if !t.contains(' ')
            && let Some((name, tld)) = t.rsplit_once('.')
            && !name.is_empty()
            && [
                "com", "org", "net", "io", "ai", "dev", "app", "co", "tv", "me", "edu", "gov",
            ]
            .contains(&tld.to_ascii_lowercase().as_str())
        {
            return Ok(Target::Url(format!("https://{t}"), None));
        }
        Ok(Target::App(t.into()))
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Target::Url(..) => "url",
            Target::Mail(_) => "draft",
            Target::Folder(_) => "folder",
            Target::App(_) => "app",
        }
    }
}

/// How well an installed app's name fits what was asked: 0 is not at all.
pub fn app_score(name: &str, asked: &str) -> u32 {
    let clean = |s: &str| {
        let s = s.to_lowercase();
        let s = s.strip_suffix(".exe").unwrap_or(&s).trim();
        let s = s.strip_suffix(" app").or(s.strip_suffix(" browser")).unwrap_or(s);
        // People coming from Windows say "Microsoft Edge", the menu may say "Edge".
        s.strip_prefix("microsoft ")
            .or(s.strip_prefix("ms "))
            .unwrap_or(s)
            .trim()
            .to_string()
    };
    let (n, a) = (clean(name), clean(asked));
    // Names people use for what Linux desktops call something else.
    let alias = [
        ("vs code", "visual studio code"),
        ("vscode", "visual studio code"),
        ("chrome", "google chrome"),
        ("explorer", "files"),
        ("file explorer", "files"),
        ("finder", "files"),
        ("file manager", "files"),
        ("calc", "calculator"),
        ("system settings", "settings"),
        ("system preferences", "settings"),
        ("control panel", "settings"),
        ("textedit", "text editor"),
        ("notepad", "text editor"),
        ("wordpad", "text editor"),
        ("cmd", "terminal"),
        ("command prompt", "terminal"),
        ("task manager", "system monitor"),
        ("word", "libreoffice writer"),
        ("excel", "libreoffice calc"),
        ("powerpoint", "libreoffice impress"),
        ("photos app", "photos"),
    ]
    .iter()
    .find(|(said, _)| a == *said)
    .map_or(0, |(_, real)| words_score(&n, real).min(95));
    alias.max(words_score(&n, &a))
}

fn words_score(n: &str, a: &str) -> u32 {
    if a.is_empty() || n.is_empty() {
        return 0;
    }
    if n == a {
        return 100;
    }
    // Heard as two words: "power point", "one note".
    if n.replace(' ', "") == a.replace(' ', "") {
        return 98;
    }
    // Uninstallers and help pages sit next to the apps in the Start menu.
    if ["uninstall", "help", "readme", "manual", "website", "documentation"]
        .iter()
        .any(|w| n.contains(w) && !a.contains(w))
    {
        return 0;
    }
    let words: Vec<&str> = n
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let asked: Vec<&str> = a
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if asked.is_empty() || !asked.iter().all(|w| words.contains(w)) {
        return 0;
    }
    // Every asked word is there: fewer extra words is closer.
    80u32.saturating_sub(5 * (words.len() - asked.len()) as u32).max(10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_links_folders_and_apps() {
        assert_eq!(
            Target::parse("https://a.example/x"),
            Ok(Target::Url("https://a.example/x".into(), None))
        );
        assert_eq!(
            Target::parse("youtube.com"),
            Ok(Target::Url("https://youtube.com".into(), None))
        );
        assert_eq!(
            Target::parse("Firefox https://a.example/x"),
            Ok(Target::Url("https://a.example/x".into(), Some("Firefox".into())))
        );
        assert_eq!(Target::parse("Downloads"), Ok(Target::Folder("downloads")));
        assert_eq!(Target::parse("the documents folder"), Ok(Target::Folder("documents")));
        assert_eq!(Target::parse("Notepad"), Ok(Target::App("Notepad".into())));
        assert_eq!(Target::parse("mailto:a@b.example?subject=Hi").unwrap().kind(), "draft");
        for bad in [
            "file:///c:/x",
            "ms-settings:privacy",
            "javascript:alert(1)",
            "C:\\Windows\\System32\\cmd.exe",
            "https://user@evil.example/",
            "cmd /c del x",
            "mailto:a@b.example?attach=c",
            "..\\x",
            "calc & notepad",
            "Firefox file:///etc/passwd",
            "-x https://a.example/ https://user@evil.example/",
        ] {
            assert!(Target::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn finds_the_app_people_mean() {
        assert_eq!(app_score("Notepad", "notepad"), 100);
        assert!(app_score("Google Chrome", "chrome") > app_score("Chrome Remote Desktop", "chrome"));
        assert!(app_score("Visual Studio Code", "vs code") > app_score("Visual Studio 2022", "vs code"));
        assert!(app_score("Text Editor", "notepad") > 90 && app_score("LibreOffice Calc", "excel") > 90);
        assert!(app_score("Notepad", "notepad") > app_score("Text Editor", "notepad"));
        assert_eq!(app_score("Uninstall Zoom", "zoom"), 0);
        assert_eq!(app_score("Paint", "word"), 0);
        assert!(app_score("Word", "word") > app_score("WordPad", "word"));
        assert_eq!(app_score("Excel", "Microsoft Excel"), 100);
        assert_eq!(app_score("EXCEL.EXE", "ms excel"), 100);
        assert_eq!(app_score("Microsoft Excel", "excel"), 100);
        assert_eq!(app_score("Microsoft Edge", "Edge browser"), 100);
        assert_eq!(app_score("PowerPoint", "Microsoft Power Point"), 98);
        assert!(app_score("Google Chrome", "chrome browser") > 90);
    }
}
