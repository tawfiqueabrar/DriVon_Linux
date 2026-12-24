//! The user's own input, watched without taking it: XInput2 raw events on the
//! root window see every key, button and movement, whatever window has the
//! keyboard. Events from an XTest device are DriVon's own and carry its tag.
//!
//! On Wayland no app can see global keys; there the stop shortcut comes
//! through the GlobalShortcuts portal (`portal_dbus`).

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Instant;

use freefall_client_core::safety::{EVENT_TAG, UserEvent, UserEventKind};
use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xinput::{ConnectionExt as _, Device, EventMask, XIEventMask};
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::input::USER_INPUT;
use crate::keysyms::ESCAPE;
use crate::x11::{X11, e};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Raw {
    KeyDown(u32),
    KeyUp,
    ButtonDown(u32),
    ButtonUp(u32),
    Motion,
}

/// One raw event to a user event. `escape`: the keycodes with Escape on them.
pub fn from_raw(raw: Raw, ours: bool, escape: &[u32], t: f64) -> Option<UserEvent> {
    let kind = match raw {
        Raw::KeyDown(c) => UserEventKind::KeyDown {
            escape: escape.contains(&c),
        },
        Raw::KeyUp => UserEventKind::KeyUp,
        Raw::ButtonDown(4..=7) => UserEventKind::Scroll,
        Raw::ButtonDown(_) => UserEventKind::MouseDown,
        Raw::ButtonUp(4..=7) => return None,
        Raw::ButtonUp(_) => UserEventKind::MouseUp,
        Raw::Motion => UserEventKind::MouseMove,
    };
    let tag = if ours { EVENT_TAG } else { 0 };
    Some(UserEvent { kind, tag, t })
}

/// XTest devices are named "Virtual core XTEST pointer" / "... keyboard".
pub fn is_xtest(name: &[u8]) -> bool {
    String::from_utf8_lossy(name).contains("XTEST")
}

/// Two Escape presses at once: "Esc twice", which stops everything.
pub fn stop_events(t: f64) -> [UserEvent; 2] {
    let esc = UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    [esc, esc]
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    start: Instant,
    lost: bool,
}

impl Monitor {
    pub fn start() -> Result<Monitor, String> {
        let x = X11::connect()?;
        x.conn.xinput_xi_query_version(2, 2).map_err(e)?.reply().map_err(e)?;
        let mask = XIEventMask::RAW_KEY_PRESS
            | XIEventMask::RAW_KEY_RELEASE
            | XIEventMask::RAW_BUTTON_PRESS
            | XIEventMask::RAW_BUTTON_RELEASE
            | XIEventMask::RAW_MOTION;
        let masks = [EventMask {
            deviceid: Device::ALL_MASTER.into(),
            mask: vec![mask],
        }];
        x.conn
            .xinput_xi_select_events(x.root, &masks)
            .map_err(e)?
            .check()
            .map_err(e)?;
        let ours: Vec<u16> = x
            .conn
            .xinput_xi_query_device(Device::ALL)
            .map_err(e)?
            .reply()
            .map_err(e)?
            .infos
            .iter()
            .filter(|d| is_xtest(&d.name))
            .map(|d| d.deviceid)
            .collect();
        let mut escape = escape_codes(&x)?;
        let (tx, rx) = channel();
        let start = Instant::now();
        std::thread::Builder::new()
            .name("user-input-x11".into())
            .spawn(move || {
                // Ends with the connection, or when nobody listens.
                while let Ok(event) = x.conn.wait_for_event() {
                    let (raw, source) = match event {
                        Event::XinputRawKeyPress(k) => (Raw::KeyDown(k.detail), k.sourceid),
                        Event::XinputRawKeyRelease(k) => (Raw::KeyUp, k.sourceid),
                        Event::XinputRawButtonPress(b) => (Raw::ButtonDown(b.detail), b.sourceid),
                        Event::XinputRawButtonRelease(b) => (Raw::ButtonUp(b.detail), b.sourceid),
                        Event::XinputRawMotion(m) => (Raw::Motion, m.sourceid),
                        Event::MappingNotify(_) => {
                            escape = escape_codes(&x).unwrap_or(escape);
                            continue;
                        }
                        _ => continue,
                    };
                    let mine = ours.contains(&source);
                    if !mine && matches!(raw, Raw::KeyDown(_) | Raw::ButtonDown(_)) {
                        USER_INPUT.fetch_add(1, Ordering::SeqCst);
                    }
                    if let Some(e) = from_raw(raw, mine, &escape, start.elapsed().as_secs_f64())
                        && tx.send(e).is_err()
                    {
                        return;
                    }
                }
                USER_INPUT.store(u64::MAX, Ordering::SeqCst);
            })
            .map_err(|e| format!("monitor: {e}"))?;
        Ok(Monitor { rx, start, lost: false })
    }

    /// Everything the user did since the last call. If the watching ended, Esc
    /// twice can no longer be seen: it is reported as pressed, once.
    pub fn drain(&mut self) -> Vec<UserEvent> {
        let mut out = vec![];
        loop {
            match self.rx.try_recv() {
                Ok(e) => out.push(e),
                Err(TryRecvError::Empty) => return out,
                Err(TryRecvError::Disconnected) => {
                    if !std::mem::replace(&mut self.lost, true) {
                        out.extend(stop_events(self.start.elapsed().as_secs_f64()));
                    }
                    return out;
                }
            }
        }
    }
}

fn escape_codes(x: &X11) -> Result<Vec<u32>, String> {
    let s = x.conn.setup();
    let (min, max) = (s.min_keycode, s.max_keycode);
    let r = x
        .conn
        .get_keyboard_mapping(min, max - min + 1)
        .map_err(e)?
        .reply()
        .map_err(e)?;
    Ok(r.keysyms
        .chunks(usize::from(r.keysyms_per_keycode).max(1))
        .enumerate()
        .filter(|(_, row)| row.contains(&ESCAPE))
        .map(|(i, _)| u32::from(min) + i as u32)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::safety::{Decision, InputArbiter};

    #[test]
    fn raw_events_map_and_our_own_are_tagged() {
        let kind = |r| from_raw(r, false, &[9], 1.0).map(|e| (e.kind, e.tag));
        assert_eq!(
            kind(Raw::KeyDown(9)),
            Some((UserEventKind::KeyDown { escape: true }, 0))
        );
        assert_eq!(
            kind(Raw::KeyDown(38)),
            Some((UserEventKind::KeyDown { escape: false }, 0))
        );
        assert_eq!(kind(Raw::ButtonDown(4)), Some((UserEventKind::Scroll, 0)));
        assert_eq!(kind(Raw::ButtonUp(5)), None);
        assert_eq!(kind(Raw::ButtonDown(1)), Some((UserEventKind::MouseDown, 0)));
        assert_eq!(from_raw(Raw::KeyDown(9), true, &[9], 1.0).unwrap().tag, EVENT_TAG);
        assert!(is_xtest(b"Virtual core XTEST keyboard") && !is_xtest(b"AT Translated Set 2 keyboard"));
    }

    #[test]
    fn a_stop_is_esc_twice_to_the_core() {
        let mut a = InputArbiter::new();
        assert!(
            stop_events(1.0)
                .iter()
                .any(|e| a.observe(*e, true) == Decision::KillAll)
        );
    }
}
