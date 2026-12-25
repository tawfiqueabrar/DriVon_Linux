//! Planned events to Linux input operations, and what background mode allows.
//!
//! Drive mode posts real input through XTest (X11) or the RemoteDesktop
//! portal (Wayland); both use the operations below. Linux has no way to send
//! a key to an app that is not in front that all apps accept, so background
//! mode uses AT-SPI alone.

use std::sync::atomic::{AtomicU64, Ordering};

use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::protocol::Mode;

use crate::keysyms;

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Absolute pointer position in global points (X11 root pixels).
    Motion {
        x: f64,
        y: f64,
    },
    Button {
        button: Button,
        press: bool,
    },
    /// X button 4 to 7, `count` clicks.
    Scroll {
        x_button: u8,
        count: u32,
    },
    Key {
        keysym: u32,
        press: bool,
    },
    Sleep {
        ms: u64,
    },
}

pub fn ops(events: &[PlannedEvent]) -> Result<Vec<Op>, String> {
    let mut out = Vec::new();
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => out.push(Op::Motion { x: *x, y: *y }),
            PlannedEvent::MouseDown { button } => out.push(Op::Button {
                button: *button,
                press: true,
            }),
            PlannedEvent::MouseUp { button } => out.push(Op::Button {
                button: *button,
                press: false,
            }),
            PlannedEvent::Scroll { dx, dy } => {
                for (b, n) in keysyms::scroll_buttons(*dx, *dy) {
                    out.push(Op::Scroll { x_button: b, count: n });
                }
            }
            PlannedEvent::KeyDown { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: true,
            }),
            PlannedEvent::KeyUp { key } => out.push(Op::Key {
                keysym: keysyms::keysym(key)?,
                press: false,
            }),
            PlannedEvent::Unicode { text } => {
                for c in text.chars() {
                    let keysym = keysyms::char_keysym(c).ok_or("bad_command: control character in text")?;
                    out.push(Op::Key { keysym, press: true });
                    out.push(Op::Key { keysym, press: false });
                }
            }
            PlannedEvent::Sleep { ms } => out.push(Op::Sleep { ms: *ms }),
        }
    }
    Ok(out)
}

/// What the app looks for to offer Drive ("need drive mode").
pub const BACKGROUND_REFUSAL: &str = "bad_command: mouse clicks here, keys and shortcuts need drive mode on Linux; in background mode only buttons and fields an app names can be used";

/// Only elements can be used without the user's pointer and keyboard, so
/// background mode posts nothing.
pub fn refuse(mode: Mode) -> Option<String> {
    match mode {
        Mode::Drive => None,
        Mode::Background => Some(BACKGROUND_REFUSAL.into()),
        Mode::DryRun | Mode::Guide => Some("bad_command: this mode posts nothing".into()),
    }
}

/// Goes up with every click, key and turn of the wheel of the user's.
/// `u64::MAX`: their input cannot be watched any more.
pub static USER_INPUT: AtomicU64 = AtomicU64::new(0);

/// Goes up when the user stops DriVon: whatever takes long ends then.
pub static HALTS: AtomicU64 = AtomicU64::new(0);

/// Tells something long that it was stopped after it began.
#[derive(Clone, Copy)]
pub struct Halt(u64);

impl Halt {
    pub fn begin() -> Halt {
        Halt(HALTS.load(Ordering::SeqCst))
    }

    pub fn stopped(self) -> bool {
        HALTS.load(Ordering::SeqCst) != self.0
    }
}

/// Watches a line being typed: it stops when the user takes over or another
/// window comes to the front.
pub struct TypingWatch {
    input: u64,
    halt: Halt,
    window: Option<u32>,
}

impl TypingWatch {
    pub fn new() -> TypingWatch {
        TypingWatch {
            input: USER_INPUT.load(Ordering::SeqCst),
            halt: Halt::begin(),
            window: None,
        }
    }

    /// The window in front is taken at the first check, after the first
    /// character, so a click just before may still bring one forward.
    pub fn check(&mut self, front: Option<u32>) -> Result<(), String> {
        if USER_INPUT.load(Ordering::SeqCst) != self.input {
            return Err("interrupted: user input while typing".into());
        }
        if self.halt.stopped() {
            return Err("interrupted: stopped while typing".into());
        }
        match (self.window, front) {
            (Some(w), Some(now)) if w != now => {
                Err("off_target_window: another window came to the front while typing".into())
            }
            (None, now) => {
                self.window = now;
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

impl Default for TypingWatch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_commands_keep_the_page_direction() {
        // Public #322: `scroll X Y DX DY` is in screenshot pixels, DY > 0
        // down. 120 px (the brain's NOTCH_PX) are one click.
        use freefall_client_core::lines::parse;
        use freefall_client_core::plan::{Mapping, plan};

        let map = Mapping {
            region: [0.0, 0.0, 128.0, 96.0],
            frame: [128, 96],
        };
        let scroll = |s: &str| ops(&plan(&parse(s).unwrap(), &map).unwrap()).unwrap();
        assert_eq!(
            scroll("scroll 64 48 0 360")[1..],
            [Op::Scroll { x_button: 5, count: 3 }]
        );
        assert_eq!(
            scroll("scroll 64 48 80 -120")[1..],
            [
                Op::Scroll { x_button: 4, count: 1 },
                Op::Scroll { x_button: 7, count: 1 },
            ]
        );
        assert_eq!(scroll("scroll 64 48 0 3")[1..], [Op::Scroll { x_button: 5, count: 1 }]);
        assert_eq!(
            scroll("scroll 64 48 -80000 0")[1..],
            [Op::Scroll {
                x_button: 6,
                count: 100
            }]
        );
    }

    #[test]
    fn events_to_ops() {
        let ev = vec![
            PlannedEvent::MouseMove { x: 10.5, y: 20.5 },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::Scroll { dx: 0, dy: -6 },
            PlannedEvent::KeyDown { key: "ctrl".into() },
            PlannedEvent::KeyUp { key: "ctrl".into() },
            PlannedEvent::Unicode { text: "é\n".into() },
            PlannedEvent::Sleep { ms: 5 },
        ];
        let o = ops(&ev).unwrap();
        assert_eq!(o[0], Op::Motion { x: 10.5, y: 20.5 });
        assert_eq!(o[3], Op::Scroll { x_button: 5, count: 2 });
        assert_eq!(
            o[4],
            Op::Key {
                keysym: 0xffe3,
                press: true
            }
        );
        assert_eq!(
            &o[6..10],
            &[
                Op::Key {
                    keysym: 0xe9,
                    press: true
                },
                Op::Key {
                    keysym: 0xe9,
                    press: false
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: true
                },
                Op::Key {
                    keysym: 0xff0d,
                    press: false
                },
            ]
        );
        assert!(ops(&[PlannedEvent::KeyDown { key: "hyper".into() }]).is_err());
        assert!(ops(&[PlannedEvent::Unicode { text: "\u{7}".into() }]).is_err());
    }

    #[test]
    fn background_posts_nothing_and_says_what_does() {
        assert!(refuse(Mode::Background).unwrap().contains("need drive mode"));
        assert!(refuse(Mode::Guide).is_some() && refuse(Mode::Drive).is_none());
    }

    #[test]
    fn typing_ends_when_another_window_comes_forward() {
        let mut w = TypingWatch::new();
        assert!(w.check(Some(5)).is_ok() && w.check(Some(5)).is_ok() && w.check(None).is_ok());
        assert!(w.check(Some(6)).unwrap_err().starts_with("off_target_window"));
    }
}
