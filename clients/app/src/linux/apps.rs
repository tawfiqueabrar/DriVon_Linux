//! The installed apps, from their `.desktop` files, and what opens links,
//! mail drafts and folders. Never a file path, a command or a script: see
//! [`crate::platform::Target`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_linux::proc;
use freefall_linux::x11::Win;
use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use super::desktop;
use crate::platform::app_score;

/// One installed app.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    /// `org.gnome.gedit.desktop`
    pub id: String,
    pub name: String,
    /// Its other names: in English, and what kind of app it is.
    pub also: Vec<String>,
    /// The program file, `gedit`.
    pub exe: String,
    /// What its windows say they are (WM_CLASS).
    pub class: String,
    /// It is in the app menu.
    pub listed: bool,
    /// It runs in a terminal window: nobody means it by "text editor".
    pub terminal: bool,
    /// It is a terminal itself, whatever it is called: QTerminal, Konsole.
    pub emulator: bool,
    /// It opens web links.
    pub browser: bool,
}

fn stem(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

/// The program an `Exec` line starts, without the helpers in front of it.
fn exe_of(line: &str) -> String {
    let mut words = line.split_whitespace().map(|w| w.trim_matches('"'));
    let mut first = words.next().unwrap_or_default();
    if first.ends_with("env") {
        first = words
            .find(|w| !w.contains('=') && !w.starts_with('-'))
            .unwrap_or_default();
    }
    if first.ends_with("flatpak") || first.ends_with("snap") {
        return String::new(); // every such app starts the same way
    }
    proc::exe_name(first).unwrap_or_default().to_lowercase()
}

impl Entry {
    fn read(a: &gio::AppInfo) -> Option<Entry> {
        let id = a.id()?.to_string();
        let keys = glib::KeyFile::new();
        let _ = keys.load_from_data_dirs(format!("applications/{id}"), glib::KeyFileFlags::NONE);
        let get = |k: &str| keys.string("Desktop Entry", k).map(String::from).unwrap_or_default();
        let local = |k: &str| {
            keys.locale_string("Desktop Entry", k, None)
                .map(String::from)
                .unwrap_or_default()
        };
        let name = a.name().to_string();
        let mut also = vec![
            get("Name"),
            get("GenericName"),
            local("GenericName"),
            local("X-GNOME-FullName"),
        ];
        also.retain(|n| !n.is_empty() && *n != name);
        also.dedup();
        let line = a
            .commandline()
            .map(|c| c.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some(Entry {
            exe: exe_of(&line),
            class: get("StartupWMClass"),
            listed: a.should_show(),
            terminal: keys.boolean("Desktop Entry", "Terminal").unwrap_or(false),
            emulator: get("Categories").split(';').any(|c| c == "TerminalEmulator"),
            browser: get("MimeType").split(';').any(|m| m == "x-scheme-handler/https"),
            id,
            name,
            also,
        })
    }

    /// How well this app fits what the user called it.
    pub fn score(&self, asked: &str) -> u32 {
        let id = stem(&self.id);
        // Its own name counts most, then its file names, then its kind.
        let short = id.rsplit('.').next().unwrap_or(id).replace('-', " ");
        app_score(&self.name, asked)
            .max(app_score(&short, asked).min(90))
            .max(app_score(&self.exe.replace('-', " "), asked).min(88))
            .max(
                self.also
                    .iter()
                    .filter(|_| !self.terminal)
                    .map(|n| app_score(n, asked).min(85))
                    .max()
                    .unwrap_or(0),
            )
    }

    /// Whether a window with this class, of a process with these names, is
    /// one of this app's. Higher is surer.
    fn owns(&self, class: &(String, String), names: &[String]) -> u32 {
        let same = |a: &str, b: &str| !a.is_empty() && a.eq_ignore_ascii_case(b);
        let id = stem(&self.id);
        let short = id.rsplit('.').next().unwrap_or(id);
        let any = |s: &str| same(s, &class.0) || same(s, &class.1);
        let sure = if any(&self.class) {
            40
        } else if any(id) {
            30
        } else if any(short) {
            25
        } else if any(&self.exe) {
            20
        } else if names.iter().any(|n| same(n, &self.exe) || same(n, short)) {
            10
        } else {
            return 0;
        };
        // Actions of an app ("New window") have files of their own.
        sure + u32::from(self.listed) * 2 + u32::from(self.exe == short.to_lowercase())
    }
}

/// "Terminal" is any of them: the user means the one that is there.
pub fn means_terminal(asked: &str) -> bool {
    let a = asked.trim().to_lowercase();
    let a = a.strip_prefix("the ").unwrap_or(&a);
    [
        "terminal",
        "terminal emulator",
        "terminal window",
        "console",
        "command line",
        "command prompt",
        "shell",
        "cmd",
    ]
    .contains(&a)
}

type Known = Option<(Instant, Arc<Vec<Entry>>)>;

/// Every installed app. Read again now and then: apps come and go.
pub fn all() -> Arc<Vec<Entry>> {
    static KNOWN: Mutex<Known> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, apps)) = &*known
        && t.elapsed() < Duration::from_secs(120)
    {
        return apps.clone();
    }
    let apps = Arc::new(gio::AppInfo::all().iter().filter_map(Entry::read).collect::<Vec<_>>());
    *known = Some((Instant::now(), apps.clone()));
    apps
}

/// Kinds of apps, as people name them, and what the user's own choice for
/// that kind opens.
const KINDS: [(&str, &str); 12] = [
    ("text editor", "text/plain"),
    ("notepad", "text/plain"),
    ("editor", "text/plain"),
    ("browser", "https"),
    ("web browser", "https"),
    ("internet", "https"),
    ("mail", "mailto"),
    ("email", "mailto"),
    ("files", "inode/directory"),
    ("file manager", "inode/directory"),
    ("file explorer", "inode/directory"),
    ("explorer", "inode/directory"),
];

/// The installed app that fits `asked` best.
pub fn find(asked: &str) -> Option<Entry> {
    let apps = all();
    let kind = asked.trim().to_lowercase();
    // An app with just that name comes first, then the user's own choice.
    if let Some((_, what)) = KINDS.iter().find(|k| k.0 == kind)
        && !apps.iter().any(|a| a.listed && app_score(&a.name, &kind) == 100)
        && let Some(id) = opener(what)
        && let Some(a) = apps.iter().find(|a| a.id == id && a.listed && !a.terminal)
    {
        return Some(a.clone());
    }
    apps.iter()
        .filter(|a| a.listed)
        .map(|a| (a.score(asked), a))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, a)| (*s, std::cmp::Reverse(a.name.len())))
        .map(|(_, a)| a.clone())
}

fn owner(class: &(String, String), names: &[String]) -> Option<Entry> {
    all()
        .iter()
        .map(|a| (a.owns(class, names), a))
        .filter(|(s, _)| *s > 0)
        .max_by_key(|(s, _)| *s)
        .map(|(_, a)| a.clone())
}

/// The app a window belongs to, from its class; remembered, since it is asked
/// for every step of a task.
pub fn of_window(w: &Win) -> Option<Entry> {
    /// By window and process.
    type Seen = HashMap<(u32, u32), Option<Entry>>;
    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_default();
    if seen.len() > 200 {
        seen.clear();
    }
    seen.entry((w.id, w.pid))
        .or_insert_with(|| {
            let class = desktop::x().map(|x| x.class(w.id)).unwrap_or_default();
            owner(&class, &proc::names(w.pid))
        })
        .clone()
}

/// The app of a process, when nothing is known about its windows.
pub fn of_process(pid: u32) -> Option<Entry> {
    owner(&Default::default(), &proc::names(pid))
}

/// Apps get the user's own settings back, not the ones DriVon runs with.
fn context() -> gio::AppLaunchContext {
    let c = gio::AppLaunchContext::new();
    for (k, was) in super::app::CHANGED {
        match std::env::var_os(was) {
            Some(v) if !v.is_empty() => c.setenv(k, v),
            _ => c.unsetenv(k),
        }
        c.unsetenv(was);
    }
    c
}

pub fn launch(id: &str) -> Result<(), String> {
    let app = gio::AppInfo::all()
        .into_iter()
        .find(|a| a.id().is_some_and(|i| i == id))
        .ok_or("open_not_found")?;
    app.launch(&[], Some(&context())).map_err(|e| {
        eprintln!("launch {id}: {e}");
        "open_failed".to_string()
    })
}

pub fn by_id(id: &str) -> Option<Entry> {
    all().iter().find(|e| e.id == id).cloned()
}

/// A link in one browser.
pub fn open_in(id: &str, uri: &str) -> Result<(), String> {
    let app = gio::AppInfo::all()
        .into_iter()
        .find(|a| a.id().is_some_and(|i| i == id))
        .ok_or("open_not_found")?;
    app.launch_uris(&[uri], Some(&context())).map_err(|e| {
        eprintln!("open {uri} in {id}: {e}");
        "open_failed".to_string()
    })
}

/// A link, a mail draft or a folder, in the app the user chose for it.
pub fn open_uri(uri: &str) -> Result<(), String> {
    gio::AppInfo::launch_default_for_uri(uri, Some(&context())).map_err(|e| {
        eprintln!("open {uri}: {e}");
        "open_failed".to_string()
    })
}

/// The sound page of the desktop's settings, or a mixer.
pub fn sound_settings() -> Result<(), String> {
    let ids = [
        "gnome-sound-panel.desktop",
        "cinnamon-settings-sound.desktop",
        "mate-volume-control.desktop",
        "kcm_pulseaudio.desktop",
        "org.pulseaudio.pavucontrol.desktop",
        "pavucontrol.desktop",
    ];
    ids.iter()
        .find(|id| launch(id).is_ok())
        .map(|_| ())
        .ok_or("not found".into())
}

/// What `open_uri` gets for one of the folders in `platform::FOLDERS`.
pub fn folder(name: &str) -> Result<String, String> {
    use glib::UserDirectory as D;
    let special = |d| glib::user_special_dir(d);
    let path = match name {
        "home" => Some(glib::home_dir()),
        "desktop" => special(D::Desktop),
        "documents" => special(D::Documents),
        "downloads" => special(D::Downloads),
        "pictures" => special(D::Pictures),
        "music" => special(D::Music),
        "videos" => special(D::Videos),
        "computer" => Some("/".into()),
        "trash" => return Ok("trash:///".into()),
        _ => None,
    };
    // A desktop that never set these up still has them in English.
    let path = path.unwrap_or_else(|| {
        let mut n = name.to_string();
        n[..1].make_ascii_uppercase();
        glib::home_dir().join(n)
    });
    if !path.is_dir() {
        return Err("open_not_found".into());
    }
    glib::filename_to_uri(&path, None)
        .map(String::from)
        .map_err(|_| "open_not_found".into())
}

/// The app that opens such a file, or such an address.
pub fn opener(what: &str) -> Option<String> {
    let a = match what {
        s if s.contains('/') => gio::AppInfo::default_for_type(s, false),
        s => gio::AppInfo::default_for_uri_scheme(s),
    };
    a?.id().map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, also: &[&str], line: &str, class: &str) -> Entry {
        Entry {
            id: id.into(),
            name: name.into(),
            also: also.iter().map(|s| s.to_string()).collect(),
            exe: exe_of(line),
            class: class.into(),
            listed: true,
            terminal: false,
            emulator: false,
            browser: false,
        }
    }

    #[test]
    fn the_program_of_an_exec_line() {
        assert_eq!(exe_of("/usr/bin/google-chrome-stable %U"), "google-chrome-stable");
        assert_eq!(exe_of("env GDK_BACKEND=x11 gedit %U"), "gedit");
        assert_eq!(exe_of("\"/opt/a/Zoom\" %U"), "zoom");
        assert_eq!(exe_of("/usr/bin/flatpak run org.x.Y"), "");
    }

    #[test]
    fn apps_answer_to_what_people_call_them() {
        let gedit = entry("org.gnome.gedit.desktop", "Text Editor", &["gedit"], "gedit %U", "");
        let files = entry(
            "org.gnome.Nautilus.desktop",
            "Files",
            &["File Manager"],
            "nautilus --new-window",
            "",
        );
        let writer = entry(
            "libreoffice-writer.desktop",
            "LibreOffice Writer",
            &["Word Processor"],
            "libreoffice --writer %U",
            "libreoffice-writer",
        );
        assert_eq!(gedit.score("text editor"), 100);
        assert!(gedit.score("gedit") > 80);
        assert!(files.score("file manager") > files.score("text editor"));
        assert!(writer.score("writer") > 0 && gedit.score("writer") == 0);
    }

    #[test]
    fn a_window_finds_its_app() {
        let writer = entry(
            "libreoffice-writer.desktop",
            "W",
            &[],
            "libreoffice --writer",
            "libreoffice-writer",
        );
        let start = entry(
            "libreoffice-startcenter.desktop",
            "L",
            &[],
            "libreoffice",
            "libreoffice-startcenter",
        );
        let class = ("libreoffice".to_string(), "libreoffice-writer".to_string());
        assert!(writer.owns(&class, &[]) > start.owns(&class, &[]));
        let none = (String::new(), String::new());
        assert_eq!(writer.owns(&none, &["bash".into()]), 0);
        assert!(start.owns(&none, &["libreoffice".into()]) > 0);
    }
}
