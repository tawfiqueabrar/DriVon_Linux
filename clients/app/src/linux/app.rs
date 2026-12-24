//! Puts the app together and runs it.

use std::fs::OpenOptions;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use freefall_client_core::safety::UserEventKind;
use freefall_linux::display::{DisplayServer, server};
use freefall_linux::monitor::Monitor;
use freefall_linux::{a11y, wayland};
use tao::event_loop::EventLoopBuilder;

use super::host::{LinuxHost, Ui};
use super::instance::{self, Start, Wish};
use super::shortcuts::Shortcuts;
use super::vault::Vault;
use super::{overlay, windows as pages};
use crate::clock;
use crate::engine::{Engine, Hot, In};
use crate::overlay::scene::Scene;
use crate::store::Store;

/// What DriVon changes for itself, and where the user's own value is kept
/// for the apps it opens.
pub const CHANGED: [(&str, &str); 2] = [
    ("GDK_BACKEND", "DRIVON_WAS_GDK_BACKEND"),
    ("WEBKIT_DISABLE_DMABUF_RENDERER", "DRIVON_WAS_WEBKIT_DMABUF"),
];

fn folder() -> PathBuf {
    std::env::var_os("DRIVON_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| gtk::glib::user_data_dir().join("drivon"))
}

/// What goes wrong is written down: the app has no terminal.
fn log_to(dir: &std::path::Path) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("app.log");
    let _ = std::fs::rename(&path, dir.join("app.1.log")); // the first run has none
    if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
        // SAFETY: two descriptors of this process; the copy stays open.
        unsafe { libc::dup2(f.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

fn settle_environment() {
    // SAFETY: the first thing the program does, before any other thread.
    unsafe {
        for (k, was) in CHANGED {
            std::env::set_var(was, std::env::var_os(k).unwrap_or_default());
        }
        // Wayland lets no program place its windows or keep one on top.
        // XWayland does, and every desktop has it.
        std::env::set_var("GDK_BACKEND", "x11");
        // With some graphics drivers this leaves the page empty.
        if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
}

pub fn main() {
    let wish = instance::wish(std::env::args().skip(1));
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("DriVon {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    // SAFETY: a plain query.
    if unsafe { libc::geteuid() } == 0 && std::env::var_os("DRIVON_ROOT").is_none() {
        eprintln!("Start DriVon as yourself, not as root.");
        return;
    }
    settle_environment();
    let data = folder();
    // One DriVon at a time: a second start tells the first one what to do.
    let starts = match instance::claim(&data, wish) {
        Ok(Start::Told) => return,
        Ok(Start::First(_)) if matches!(wish, Wish::Quit | Wish::Stop) => return, // nothing runs
        Ok(Start::First(l)) => Some(l),
        Err(e) => {
            eprintln!("another start will not find this one: {e}");
            None
        }
    };
    if gtk::init().is_err() {
        eprintln!("DriVon needs a desktop: no screen was found.");
        return;
    }
    log_to(&data.join("logs"));
    clock::now();
    wayland::keep_tokens_in(&data);
    gtk::glib::set_prgname(Some("drivon"));
    a11y::watch_focus();

    let events = EventLoopBuilder::<Ui>::with_user_event().build();
    let (hits_tx, hits) = channel();
    let overlay = match overlay::start(Scene::default(), hits_tx) {
        Ok(o) => o,
        Err(e) => return pages::failed(&format!("DriVon could not start: {e}")),
    };
    let (hot_tx, hot) = channel::<In>();
    let shortcuts = match Shortcuts::start(hot_tx) {
        Ok(s) => s,
        Err(e) => return pages::failed(&format!("DriVon could not start: {e}")),
    };
    let store = Store::open(&data);
    let first = !store.settings.onboarded;
    let host = Arc::new(LinuxHost::new(events.create_proxy(), shortcuts, Vault::open(&data)));
    let engine = Engine::start(store, host, overlay, vec![]);

    let forward = |name: &str, f: Box<dyn FnOnce() + Send>| {
        if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
            eprintln!("cannot start the {name} thread: {e}");
        }
    };
    let to = engine.clone();
    forward(
        "overlay-clicks",
        Box::new(move || {
            for h in hits {
                let _ = to.send(In::Hit(h));
            }
        }),
    );
    let to = engine.clone();
    forward(
        "shortcut-presses",
        Box::new(move || {
            for h in hot {
                let _ = to.send(h);
            }
        }),
    );
    let ask = |to: &std::sync::mpsc::Sender<In>, w: Wish| {
        let what = match w {
            Wish::Open => In::Hot(Hot::Open),
            Wish::Live => In::Hot(Hot::Live),
            Wish::Stop => In::Ui(serde_json::json!({"do": "stop"})),
            Wish::Quit => In::Quit,
            Wish::Nothing => return,
        };
        let _ = to.send(what);
    };
    if let Some(l) = starts {
        let to = engine.clone();
        forward(
            "second-start",
            Box::new(move || {
                loop {
                    match instance::next(&l) {
                        Some(w) => ask(&to, w),
                        None => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            }),
        );
    }
    let to = engine.clone();
    forward(
        "user-input",
        Box::new(move || {
            if server() == DisplayServer::Wayland {
                // Wayland shows no program the keys of others: DriVon's Stop
                // buttons and its shortcuts work, Esc twice does not.
                let _ = to.send(In::NoStopKey("Wayland does not share the keyboard".into()));
                return;
            }
            let mut monitor = match Monitor::start() {
                Ok(m) => m,
                Err(e) => {
                    // Without it Esc cannot stop anything, so the app says so.
                    let _ = to.send(In::NoStopKey(e));
                    return;
                }
            };
            let mut moved = 0.0;
            loop {
                let mut last_move = None;
                for mut e in monitor.drain() {
                    e.t = clock::now();
                    if e.kind == UserEventKind::MouseMove {
                        last_move = Some(e);
                    } else if to.send(In::User(e)).is_err() {
                        return;
                    }
                }
                // A moving mouse sends hundreds of events a second; a few will do.
                if let Some(e) = last_move
                    && e.t - moved > 0.05
                {
                    moved = e.t;
                    let _ = to.send(In::User(e));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }),
    );

    if !first {
        ask(&engine, wish);
    }
    let show_in_captures = std::env::var_os("DRIVON_SHOW_IN_CAPTURES").is_some();
    pages::run(events, engine, show_in_captures);
}
