//! [`Host`] on Linux.

use std::any::Any;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tao::event_loop::EventLoopProxy;

use super::pc::Pc;
use super::shortcuts::Shortcuts;
use super::vault::Vault;
use super::voice::{self, Speaker};
use super::{apps, autostart, http};
use crate::brainproc;
use crate::engine::{Host, MicChunk, Verdict, key_check};
use crate::hotkey::Hotkey;
use crate::platform::Platform;

/// What the thread with the windows is asked to do.
#[derive(Debug, Clone)]
pub enum Ui {
    /// JSON for every open window.
    Publish(String),
    Show(String),
    Shortcuts(Vec<String>),
    /// From a page: its window, and what it asked.
    Page(String, Value),
    CopyText(String),
    CopyPng(Vec<u8>),
    Quit,
}

pub struct LinuxHost {
    ui: EventLoopProxy<Ui>,
    vault: Vault,
    speaker: Speaker,
    shortcuts: Shortcuts,
    /// Asked again after a while: devices come and go.
    mics: Mutex<Option<(Instant, Vec<String>)>>,
    voices: Vec<String>,
}

impl LinuxHost {
    pub fn new(ui: EventLoopProxy<Ui>, shortcuts: Shortcuts, vault: Vault) -> LinuxHost {
        LinuxHost {
            ui,
            vault,
            speaker: Speaker::start(),
            shortcuts,
            mics: Mutex::default(),
            voices: voice::voices(),
        }
    }
}

impl Host for LinuxHost {
    fn platform(&self) -> Arc<dyn Platform> {
        Arc::new(Pc { ui: self.ui.clone() })
    }

    fn key(&self, name: &str) -> Option<String> {
        self.vault.get(name)
    }

    fn set_key(&self, name: &str, value: Option<&str>) -> Result<(), String> {
        self.vault.set(name, value)
    }

    fn check_key(&self, name: &str, key: &str) -> Verdict {
        let Some((url, headers)) = key_check(name, key) else {
            return Verdict::Unreachable;
        };
        Verdict::from_status(http::status(url, &headers))
    }

    fn python(&self) -> Option<PathBuf> {
        // A developer's own brain; the installed app finds its own.
        std::env::var_os("DRIVON_PYTHON")
            .map(PathBuf::from)
            .or_else(|| brainproc::bundled_python(&std::env::current_exe().ok()?))
    }

    fn mic(&self, device: &str, to: Box<dyn FnMut(MicChunk) + Send>) -> Result<Box<dyn Any + Send>, String> {
        voice::mic(device, to)
    }

    fn mics(&self) -> Vec<String> {
        let mut m = self.mics.lock().unwrap_or_else(|e| e.into_inner());
        if m.as_ref().is_none_or(|(t, _)| t.elapsed() > Duration::from_secs(15)) {
            *m = Some((Instant::now(), voice::mics()));
        }
        m.as_ref().map(|m| m.1.clone()).unwrap_or_default()
    }

    fn play(&self, pcm: Vec<u8>) {
        self.speaker.play(pcm);
    }

    fn speak(&self, text: &str, voice: &str, rate: f64) {
        self.speaker.speak(text, voice, rate);
    }

    fn hush(&self) {
        self.speaker.hush();
    }

    fn sounding(&self) -> bool {
        self.speaker.sounding()
    }

    fn voices(&self) -> Vec<String> {
        self.voices.clone()
    }

    fn shortcuts(&self, keys: [Option<Hotkey>; 3]) -> Vec<String> {
        let shown = keys
            .iter()
            .map(|k| k.as_ref().map(Hotkey::display).unwrap_or_default())
            .collect();
        let _ = self.ui.send_event(Ui::Shortcuts(shown));
        self.shortcuts.set(keys)
    }

    fn mic_allowed(&self) -> bool {
        true // no desktop keeps it from an app that is installed like this
    }

    fn autostart(&self, on: bool) -> Result<(), String> {
        autostart::set(on)
    }

    fn copy(&self, text: &str) -> Result<(), String> {
        self.ui
            .send_event(Ui::CopyText(text.into()))
            .map_err(|_| "copy_failed".into())
    }

    fn publish(&self, changed: &Value) {
        let _ = self.ui.send_event(Ui::Publish(changed.to_string()));
    }

    fn show(&self, page: &str) {
        let _ = self.ui.send_event(Ui::Show(page.into()));
    }

    fn open_url(&self, url: &str) {
        if let Err(e) = apps::open_uri(url) {
            eprintln!("open {url}: {e}");
        }
    }

    fn sound_settings(&self) {
        if let Err(e) = apps::sound_settings() {
            eprintln!("sound settings: {e}");
        }
    }

    fn quit(&self) {
        let _ = self.ui.send_event(Ui::Quit);
    }
}
