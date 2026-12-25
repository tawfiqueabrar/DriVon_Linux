//! The three shortcuts that work in every app. Talking lasts as long as its
//! key is held.

use std::os::fd::AsRawFd;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use freefall_linux::display::{DisplayServer, server};
use freefall_linux::wayland;
use freefall_linux::x11::X11;
use freefall_linux::xtest::Keymap;
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt as _, GrabMode, ModMask};

use super::wake::{Sleeper, Wake, pair};
use crate::engine::{Hot, In};
use crate::hotkey::Hotkey;

type Keys = [Option<Hotkey>; 3];
type Change = (Keys, Sender<Vec<String>>);

pub struct Shortcuts {
    change: Sender<Change>,
    wake: Wake,
}

const SLOTS: [(&str, &str, Hot); 3] = [
    ("talk", "Hold to talk to DriVon", Hot::TalkDown),
    ("open", "Open DriVon", Hot::Open),
    ("live", "Start or stop DriVon Live", Hot::Live),
];

impl Shortcuts {
    pub fn start(to: Sender<In>) -> Result<Shortcuts, String> {
        let (change, changes) = channel::<Change>();
        let (wake, sleeper) = pair().map_err(|e| format!("shortcuts: {e}"))?;
        let own = std::thread::Builder::new().name("shortcuts".into());
        if server() == DisplayServer::X11 {
            let x = X11::connect().map_err(|e| format!("shortcuts: {e}"))?;
            own.spawn(move || run_x11(&x, &changes, sleeper, &to))
        } else {
            own.spawn(move || run_portal(&changes, &to))
        }
        .map_err(|e| format!("shortcuts: {e}"))?;
        Ok(Shortcuts { change, wake })
    }

    /// Replace all three; the names of the ones that do not work.
    pub fn set(&self, keys: Keys) -> Vec<String> {
        let (tx, rx) = channel();
        let _ = self.change.send((keys, tx));
        self.wake.set();
        rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default()
    }
}

/// A shortcut as X knows it: the key and its modifiers.
type Grabbed = (u8, u16, Hot);

fn keymap(x: &X11) -> Keymap {
    let s = x.conn.setup();
    let (min, max) = (s.min_keycode, s.max_keycode);
    x.conn
        .get_keyboard_mapping(min, max - min + 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .map(|r| Keymap {
            min,
            per: usize::from(r.keysyms_per_keycode),
            syms: r.keysyms,
        })
        .unwrap_or_default()
}

/// How long after a change of the keyboard the keys are looked up again.
const MOVED: Duration = Duration::from_millis(300);

const LOCKS: [u16; 4] = [0, 2, 16, 18]; // Caps Lock, Num Lock, both

fn mask(k: &Hotkey) -> u16 {
    [
        (k.shift, ModMask::SHIFT),
        (k.ctrl, ModMask::CONTROL),
        (k.alt, ModMask::M1),
        (k.win, ModMask::M4),
    ]
    .into_iter()
    .filter(|p| p.0)
    .fold(0, |m, p| m | u16::from(p.1))
}

fn grab(x: &X11, keys: &Keys, had: &mut Vec<Grabbed>) -> Vec<String> {
    for (code, m, _) in had.drain(..) {
        for l in LOCKS {
            let _ = x.conn.ungrab_key(code, x.root, ModMask::from(m | l));
        }
    }
    let map = keymap(x);
    let mut failed = vec![];
    for (k, slot) in keys.iter().zip(SLOTS) {
        let Some(k) = k else { continue };
        let Some(code) = k.keysym().and_then(|s| map.key(s)) else {
            failed.push(k.display()); // this keyboard has no such key
            continue;
        };
        let m = mask(k);
        let ok = LOCKS.iter().all(|l| {
            x.conn
                .grab_key(
                    true,
                    x.root,
                    ModMask::from(m | l),
                    code,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )
                .is_ok_and(|c| c.check().is_ok())
        });
        // Also after a failure: some of the four may be ours.
        had.push((code, m, slot.2));
        if !ok {
            failed.push(k.display());
        }
    }
    let _ = x.conn.flush();
    failed
}

/// Whether the shortcuts are on other keys now than those that were taken.
fn moved(x: &X11, keys: &Keys, had: &[Grabbed]) -> bool {
    let map = keymap(x);
    let now: Vec<(u8, u16)> = keys
        .iter()
        .flatten()
        .filter_map(|k| Some((map.key(k.keysym()?)?, mask(k))))
        .collect();
    now != had.iter().map(|g| (g.0, g.1)).collect::<Vec<_>>()
}

fn is_down(x: &X11, code: u8) -> bool {
    x.conn
        .query_keymap()
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.keys[usize::from(code / 8)] & (1 << (code % 8)) != 0)
}

fn run_x11(x: &X11, changes: &Receiver<Change>, mut sleeper: Sleeper, to: &Sender<In>) {
    let mut keys: Keys = [None, None, None];
    let mut had = vec![];
    // The keyboard changed: look then whether the keys moved.
    let mut check: Option<Instant> = None;
    loop {
        for (new, answer) in changes.try_iter() {
            keys = new;
            let _ = answer.send(grab(x, &keys, &mut had));
        }
        loop {
            match x.conn.poll_for_event() {
                Ok(Some(Event::KeyPress(e))) => {
                    // Typing works again at once, also while the key is held.
                    let _ = x.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
                    let _ = x.conn.flush();
                    let m = u16::from(e.state) & 0x4d; // Shift, Ctrl, Alt, Super
                    let Some((code, _, hot)) = had.iter().find(|g| g.0 == e.detail && g.1 == m) else {
                        continue;
                    };
                    if to.send(In::Hot(*hot)).is_err() {
                        return;
                    }
                    while is_down(x, *code) {
                        std::thread::sleep(Duration::from_millis(12));
                    }
                    if *hot == Hot::TalkDown {
                        let _ = to.send(In::Hot(Hot::TalkUp));
                    }
                    // The key repeated while it was held: not new presses.
                    while let Ok(Some(e)) = x.conn.poll_for_event() {
                        if matches!(e, Event::MappingNotify(_)) {
                            check.get_or_insert_with(|| Instant::now() + MOVED);
                        }
                    }
                }
                // Another layout: the keys may have moved. Many of these come
                // at once, and DriVon's own typing makes some. A press that
                // comes with them counts like any other.
                Ok(Some(Event::MappingNotify(m))) if m.request != x11rb::protocol::xproto::Mapping::POINTER => {
                    check.get_or_insert_with(|| Instant::now() + MOVED);
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => return eprintln!("shortcuts: {e}"),
            }
        }
        if check.is_some_and(|t| Instant::now() >= t) {
            check = None;
            if moved(x, &keys, &had) {
                grab(x, &keys, &mut had);
                continue;
            }
        }
        let wait = check.map(|t| t.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
        sleeper.wait(x.conn.stream().as_raw_fd(), wait);
    }
}

/// On Wayland the desktop owns the shortcuts and asks the user about them.
/// Where it cannot, `drivon --live` can be a shortcut in the
/// desktop's own settings.
fn run_portal(changes: &Receiver<Change>, to: &Sender<In>) {
    let (tx, rx) = channel::<(String, bool)>();
    let out = to.clone();
    std::thread::spawn(move || {
        for (id, down) in rx {
            let hot = match (id.as_str(), down) {
                ("talk", true) => Hot::TalkDown,
                ("talk", false) => Hot::TalkUp,
                ("open", true) => Hot::Open,
                ("live", true) => Hot::Live,
                _ => continue,
            };
            if out.send(In::Hot(hot)).is_err() {
                return;
            }
        }
    });
    let mut bound: Option<(Vec<String>, wayland::Shortcuts)> = None;
    while let Ok(mut c) = changes.recv() {
        while let Ok(later) = changes.try_recv() {
            c = later;
        }
        let (keys, answer) = c;
        let names: Vec<String> = keys.iter().flatten().map(Hotkey::display).collect();
        if bound.as_ref().is_some_and(|b| b.0 == names) {
            let _ = answer.send(vec![]);
            continue;
        }
        bound = None; // the desktop takes one set at a time
        let wanted: Vec<wayland::Wanted> = keys
            .iter()
            .zip(SLOTS)
            .filter_map(|(k, (id, what, _))| {
                Some(wayland::Wanted {
                    id,
                    what,
                    keys: k.as_ref()?.portal(),
                })
            })
            .collect();
        if wanted.is_empty() {
            let _ = answer.send(vec![]);
            continue;
        }
        match wayland::Shortcuts::bind(&wanted, tx.clone()) {
            Ok(b) => {
                let _ = answer.send(vec![]);
                bound = Some((names, b));
            }
            Err(e) => {
                eprintln!("shortcuts: {e}");
                let _ = answer.send(names);
            }
        }
    }
}
