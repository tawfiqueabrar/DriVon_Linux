//! What the app keeps between runs: settings, the task history and the task
//! memory. Plain JSON in the user's own profile. Keys are never here: they
//! live in the desktop's password store.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub const HISTORY: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub onboarded: bool,
    /// `dry-run`, `background` or `drive`.
    pub mode: String,
    pub drive_consent: bool,
    pub provider: String,
    pub model: String,
    pub live_provider: String,
    /// The companies the user agreed to send the screen and voice to. None:
    /// never asked.
    pub consent: Option<Vec<String>>,
    /// Ask before every send, delete, purchase and similar step. Off: what the
    /// user asked for just runs.
    pub ask_first: bool,
    /// Private mode: only this app is seen and used. Empty: the whole screen.
    pub private_app: String,
    pub show_companion: bool,
    pub follow_pointer: bool,
    pub drawings_visible: bool,
    pub speak_replies: bool,
    pub live_voice: bool,
    pub voice: String,
    pub voice_rate: f64,
    pub voice_language: String,
    pub microphone: String,
    pub talk_key: String,
    pub open_key: String,
    pub live_key: String,
    pub memory: bool,
    pub autostart: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            onboarded: false,
            // Background reaches only buttons and fields on Linux.
            mode: "drive".into(),
            drive_consent: false,
            provider: "Gemini".into(),
            model: String::new(),
            live_provider: crate::providers::LIVE_MODELS[0].0.into(),
            consent: None,
            ask_first: false,
            private_app: String::new(),
            show_companion: true,
            follow_pointer: true,
            drawings_visible: true,
            speak_replies: false,
            live_voice: false,
            voice: String::new(),
            voice_rate: 1.0,
            voice_language: String::new(),
            microphone: String::new(),
            talk_key: "ctrl+space".into(),
            open_key: "ctrl+shift+space".into(),
            live_key: "ctrl+alt+l".into(),
            memory: true,
            autostart: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Step {
    pub id: String,
    pub line: String,
    pub ok: bool,
    pub error: Option<String>,
    pub via: String,
    /// See, Send, Think, Act, App, Check: milliseconds, None when unknown.
    pub clocks: [Option<f64>; 6],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub mode: String,
    /// `active`, `done`, `stopped`, `failed`.
    pub state: String,
    pub live: bool,
    /// Seconds since 1970.
    pub started: f64,
    pub ended: Option<f64>,
    pub answer: Option<String>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Memory {
    pub tasks: Vec<String>,
    pub preferences: Vec<String>,
}

const MAX_ENTRIES: usize = 12;
const MAX_ENTRY: usize = 200;
const MAX_CONTEXT: usize = 1500;

impl Memory {
    pub fn record(&mut self, task: &str) {
        let Some(t) = clean(task) else { return };
        put(&mut self.tasks, t);
        if let Some(p) = preference(task).and_then(|p| clean(&p)) {
            put(&mut self.preferences, p);
        }
    }

    /// What the brain is told, or nothing.
    pub fn context(&self) -> String {
        let mut lines = vec![];
        if !self.preferences.is_empty() {
            lines.push(format!("Stated preferences: {}", self.preferences.join(" | ")));
        }
        if !self.tasks.is_empty() {
            lines.push(format!("Recent tasks (newest first): {}", self.tasks.join(" | ")));
        }
        lines.join("\n").chars().take(MAX_CONTEXT).collect()
    }
}

fn put(list: &mut Vec<String>, t: String) {
    list.retain(|x| !x.eq_ignore_ascii_case(&t));
    list.insert(0, t);
    list.truncate(MAX_ENTRIES);
}

/// A preference the user states in a request, as they said it.
fn preference(text: &str) -> Option<String> {
    let t = text.trim();
    let starts = |p: &str| t.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    for p in ["remember that ", "remember: ", "remember "] {
        if starts(p) {
            return Some(t[p.len()..].into());
        }
    }
    [
        "i prefer ",
        "i always ",
        "i never ",
        "i like ",
        "i use ",
        "call me ",
        "always ",
        "never ",
        "my name is ",
    ]
    .iter()
    .any(|p| starts(p))
    .then(|| t.into())
}

/// The text without anything that looks like a secret.
fn clean(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if ["password", "passcode", "api key", "secret", "token"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return None;
    }
    let secret = |w: &str| {
        let core = w.trim_matches(|c: char| c.is_ascii_punctuation());
        core.chars().count() >= 20
            && core.chars().all(|c| c.is_alphanumeric() || "-_./+=".contains(c))
            && core.contains(|c: char| c.is_numeric())
            && core.contains(char::is_alphabetic)
    };
    let t: Vec<&str> = text.split_whitespace().filter(|w| !secret(w)).collect();
    let t: String = t.join(" ").chars().take(MAX_ENTRY).collect();
    (!t.is_empty()).then_some(t)
}

pub fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

pub struct Store {
    dir: PathBuf,
    pub settings: Settings,
    /// Newest first.
    pub history: Vec<Task>,
    pub memory: Memory,
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> T {
    let Ok(text) = fs::read(path) else {
        return T::default();
    };
    serde_json::from_slice(&text).unwrap_or_else(|_| {
        // Keep the damaged file: the user may want what is in it.
        let _ = fs::rename(path, path.with_extension("damaged.json"));
        T::default()
    })
}

/// Written whole, then renamed over the old one: a crash leaves one of them.
fn write(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let run = || -> std::io::Result<()> {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("tmp");
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(value)?)?;
        f.sync_all()?;
        fs::rename(tmp, path)
    };
    run().map_err(|e| format!("Could not save {}: {e}", path.display()))
}

impl Store {
    pub fn open(dir: &Path) -> Store {
        let mut history: Vec<Task> = read(&dir.join("history.json"));
        for t in history.iter_mut().filter(|t| t.state == "active") {
            t.state = "stopped".into(); // the app closed while it ran
        }
        Store {
            settings: read(&dir.join("settings.json")),
            memory: read(&dir.join("memory.json")),
            history,
            dir: dir.into(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn save_settings(&self) -> Result<(), String> {
        write(&self.dir.join("settings.json"), &self.settings)
    }

    pub fn save_history(&mut self) -> Result<(), String> {
        self.history.truncate(HISTORY);
        write(&self.dir.join("history.json"), &self.history)
    }

    pub fn save_memory(&self) -> Result<(), String> {
        write(&self.dir.join("memory.json"), &self.memory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("drivon-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn keeps_what_was_saved_and_survives_a_damaged_file() {
        let d = dir("keep");
        let mut s = Store::open(&d);
        assert_eq!(s.settings, Settings::default());
        s.settings.mode = "drive".into();
        s.history.push(Task {
            state: "active".into(),
            ..Task::default()
        });
        s.save_settings().unwrap();
        s.save_history().unwrap();
        let s = Store::open(&d);
        assert_eq!(
            (s.settings.mode.as_str(), s.history[0].state.as_str()),
            ("drive", "stopped")
        );
        fs::write(d.join("settings.json"), "{oops").unwrap();
        assert_eq!(Store::open(&d).settings, Settings::default());
        assert!(d.join("settings.damaged.json").exists());
        // An older file without the newer settings still loads.
        fs::write(d.join("settings.json"), r#"{"mode":"dry-run"}"#).unwrap();
        assert_eq!(Store::open(&d).settings.talk_key, "ctrl+space");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn remembers_tasks_and_preferences_but_no_secrets() {
        let mut m = Memory::default();
        m.record("Open Notepad");
        m.record("I prefer dark mode");
        m.record("Remember that my editor is Vim");
        m.record("open notepad");
        m.record("log in with password hunter2");
        m.record("use sk1234567890abcdefghijkl now");
        assert_eq!(
            m.tasks,
            [
                "use now",
                "open notepad",
                "Remember that my editor is Vim",
                "I prefer dark mode"
            ]
        );
        assert_eq!(m.preferences, ["my editor is Vim", "I prefer dark mode"]);
        assert!(m.context().starts_with("Stated preferences: my editor is Vim | "));
        for i in 0..50 {
            m.record(&format!("task {i} {}", "x".repeat(300)));
        }
        assert_eq!(m.tasks.len(), 12);
        assert!(m.context().chars().count() <= 1500);
    }
}
