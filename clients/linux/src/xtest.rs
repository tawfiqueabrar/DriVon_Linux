//! Real mouse and keyboard input on X11, through XTest.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use freefall_client_core::backend::Input;
use freefall_client_core::lines::Button;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use x11rb::connection::Connection as _;
use x11rb::protocol::xkb::{ConnectionExt as _, ID};
use x11rb::protocol::xproto::{
    BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
    MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::wrapper::ConnectionExt as _;

use crate::input::{self, Op, TypingWatch};
use crate::keysyms::{self, MODIFIERS, char_keysym};
use crate::x11::{X11, e};

/// Between typed characters: apps that react to every one keep up.
const TYPE_GAP: Duration = Duration::from_millis(6);
/// The user still holds the keys of the shortcut they started this with.
const LET_GO: Duration = Duration::from_millis(1500);
/// An app that is still reading keys looks them up in the map as it is now,
/// so a borrowed key keeps its letter for this long.
const SETTLE: Duration = Duration::from_millis(150);

/// The keyboard as the server has it: rows of keysyms, one per keycode.
#[derive(Debug, Clone, Default)]
pub struct Keymap {
    pub min: u8,
    pub per: usize,
    pub syms: Vec<u32>,
}

/// How to type a character: its key, and whether Shift goes with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    pub code: u8,
    pub shift: bool,
}

impl Keymap {
    fn rows(&self) -> impl Iterator<Item = (u8, &[u32])> {
        let min = self.min;
        self.syms
            .chunks(self.per.max(1))
            .enumerate()
            .map(move |(i, r)| (min.saturating_add(i as u8), r))
    }

    /// The key that gives `sym` in the active layout (`group`), if one does
    /// with nothing or Shift alone.
    pub fn stroke(&self, sym: u32, group: usize, caps: bool) -> Option<Stroke> {
        let col = group * 2;
        let find = |sym: u32, off: usize| self.rows().find(|(_, r)| r.get(col + off) == Some(&sym)).map(|r| r.0);
        let hit = find(sym, 0)
            .map(|code| Stroke { code, shift: false })
            .or_else(|| find(sym, 1).map(|code| Stroke { code, shift: true }))?;
        // Caps Lock turns letters around, and only letters.
        let letter = char::from_u32(if sym >= 0x0100_0000 { sym - 0x0100_0000 } else { sym })
            .is_some_and(|c| c.is_alphabetic() && (c.is_lowercase() != c.is_uppercase()));
        Some(Stroke {
            shift: hit.shift ^ (caps && letter && sym < 0xfd00),
            ..hit
        })
    }

    /// The key that has `sym` anywhere: for shortcuts, which go by the key.
    pub fn key(&self, sym: u32) -> Option<u8> {
        (0..self.per).find_map(|c| self.rows().find(|(_, r)| r.get(c) == Some(&sym)).map(|r| r.0))
    }

    /// Keys no letter is on.
    pub fn spare(&self) -> Vec<u8> {
        self.rows()
            .filter(|(c, r)| *c > 8 && r.iter().all(|s| *s == 0))
            .map(|r| r.0)
            .collect()
    }
}

pub struct XTest {
    x: X11,
    held: Held,
    map: Keymap,
    /// Letters the layout does not have (another script, an emoji) borrow a
    /// spare key: which, for what, and when it was last pressed.
    borrowed: HashMap<u8, (u32, Instant)>,
    at: Option<(f64, f64)>,
}

impl XTest {
    pub fn new() -> Result<XTest, String> {
        let x = X11::connect()?;
        x.conn.xtest_get_version(2, 2).map_err(e)?.reply().map_err(e)?;
        let _ = x.conn.xkb_use_extension(1, 0).ok().and_then(|c| c.reply().ok());
        let _ = x.conn.xtest_grab_control(true); // also while a menu has grabbed the server
        let mut t = XTest {
            x,
            held: Held::default(),
            map: Keymap::default(),
            borrowed: HashMap::new(),
            at: None,
        };
        t.read_map()?;
        Ok(t)
    }

    fn read_map(&mut self) -> Result<(), String> {
        let s = self.x.conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let r = self
            .x
            .conn
            .get_keyboard_mapping(min, max - min + 1)
            .map_err(e)?
            .reply()
            .map_err(e)?;
        self.map = Keymap {
            min,
            per: usize::from(r.keysyms_per_keycode),
            syms: r.keysyms,
        };
        // The user changed the layout: what was borrowed is gone.
        let map = &self.map;
        self.borrowed
            .retain(|code, (sym, _)| map.rows().any(|(c, r)| c == *code && r.first() == Some(sym)));
        Ok(())
    }

    /// The active layout, and whether Caps Lock is on.
    fn state(&self) -> (usize, bool) {
        self.x
            .conn
            .xkb_get_state(ID::USE_CORE_KBD.into())
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0, false), |s| {
                (usize::from(u8::from(s.group)), u16::from(s.locked_mods) & 2 != 0)
            })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
        self.x
            .conn
            .xtest_fake_input(kind, detail, 0, self.x.root, x, y, 0)
            .map(|_| ())
            .map_err(e)
    }

    fn sync(&self) -> Result<(), String> {
        self.x.conn.sync().map_err(e)
    }

    fn key(&self, code: u8, down: bool) -> Result<(), String> {
        self.fake(if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT }, code, 0, 0)
    }

    /// The user holds Ctrl, Alt, Shift or Super: input would mix with it.
    fn modifiers_free(&self) -> Result<(), String> {
        let mine: Vec<u8> = self
            .held
            .keys()
            .iter()
            .filter_map(|k| self.map.key(keysyms::keysym(k).ok()?))
            .collect();
        let codes: Vec<u8> = MODIFIERS
            .iter()
            .filter_map(|m| self.map.key(*m))
            .filter(|c| !mine.contains(c))
            .collect();
        let start = Instant::now();
        loop {
            let down = self.x.conn.query_keymap().map_err(e)?.reply().map_err(e)?.keys;
            if !codes.iter().any(|c| down[usize::from(c / 8)] & (1 << (c % 8)) != 0) {
                return Ok(());
            }
            if start.elapsed() > LET_GO {
                return Err("bad_command: release Shift, Ctrl, Alt and Super before DriVon types".into());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Give characters the layout lacks a key of their own, as many as there
    /// are spare keys. The rest waits for the next round.
    fn borrow(&mut self, wanted: &[u32]) -> Result<(), String> {
        let missing: Vec<u32> = wanted
            .iter()
            .copied()
            .filter(|s| !self.borrowed.values().any(|(b, _)| b == s))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let mut free = self.map.spare();
        // Then the ones whose letter was needed longest ago.
        let mut old: Vec<(Instant, u8)> = self
            .borrowed
            .iter()
            .filter(|(_, (s, _))| !wanted.contains(s))
            .map(|(c, (_, t))| (*t, *c))
            .collect();
        old.sort();
        if free.len() < missing.len()
            && let Some((last, _)) = old.get((missing.len() - free.len()).min(old.len()).saturating_sub(1))
        {
            std::thread::sleep(SETTLE.saturating_sub(last.elapsed()));
        }
        free.extend(old.iter().map(|o| o.1));
        if free.is_empty() {
            return Err("bad_command: this keyboard has no spare key for that character".into());
        }
        let per = self.map.per.max(2);
        for (code, sym) in free.into_iter().zip(missing) {
            self.x
                .conn
                .change_keyboard_mapping(1, code, per as u8, &vec![sym; per])
                .map_err(e)?;
            self.borrowed.insert(code, (sym, Instant::now()));
            let at = usize::from(code - self.map.min) * self.map.per;
            if let Some(row) = self.map.syms.get_mut(at..at + self.map.per) {
                row.fill(sym);
            }
        }
        self.sync()?;
        // Every app hears of the new keys and reads the map again.
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), String> {
        self.read_map()?;
        let syms: Vec<u32> = text
            .chars()
            .map(|c| char_keysym(c).ok_or("bad_command: control character in text"))
            .collect::<Result<_, _>>()?;
        let shift = self.map.key(MODIFIERS[0]).ok_or("no Shift key")?;
        let mut watch = TypingWatch::new();
        let mut ready: Vec<u32> = vec![];
        for (i, sym) in syms.iter().enumerate() {
            let (group, caps) = self.state();
            let own = self
                .map
                .stroke(*sym, group, caps)
                .filter(|s| !self.borrowed.contains_key(&s.code));
            let stroke = match own {
                Some(s) => s,
                None => {
                    if !ready.contains(sym) {
                        // This one and what comes next, as far as spare keys go.
                        let room = (self.map.spare().len() + self.borrowed.len()).max(1);
                        ready.clear();
                        for s in &syms[i..] {
                            if ready.len() >= room {
                                break;
                            }
                            let known = self.map.stroke(*s, group, caps);
                            let lacks = known.is_none_or(|k| self.borrowed.contains_key(&k.code));
                            if lacks && !ready.contains(s) {
                                ready.push(*s);
                            }
                        }
                        self.borrow(&ready.clone())?;
                    }
                    let code = self
                        .borrowed
                        .iter()
                        .find(|(_, (s, _))| s == sym)
                        .map(|(c, _)| *c)
                        .ok_or("bad_command: a character has no key")?;
                    self.borrowed.insert(code, (*sym, Instant::now()));
                    Stroke { code, shift: false }
                }
            };
            if stroke.shift {
                self.key(shift, true)?;
            }
            self.key(stroke.code, true)?;
            self.key(stroke.code, false)?;
            if stroke.shift {
                self.key(shift, false)?;
            }
            self.sync()?;
            std::thread::sleep(TYPE_GAP);
            watch.check(self.x.active())?;
        }
        Ok(())
    }

    fn motion(&mut self, x: f64, y: f64) -> Result<(), String> {
        let to = |x: f64, y: f64| self.fake(MOTION_NOTIFY_EVENT, 0, x.floor() as i16, y.floor() as i16);
        // A drag has to be seen moving: a jump is no drag to most apps.
        let dragging = self.held.names().iter().any(|n| n.starts_with("mouse_"));
        if let (true, Some((fx, fy))) = (dragging, self.at) {
            for i in 1..12 {
                let k = f64::from(i) / 12.0;
                to(fx + (x - fx) * k, fy + (y - fy) * k)?;
                self.sync()?;
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        to(x, y)?;
        self.sync()?;
        self.at = Some((x, y));
        // What is under the pointer gets ready for the click.
        std::thread::sleep(Duration::from_millis(if dragging { 60 } else { 15 }));
        Ok(())
    }

    fn one(&mut self, event: &PlannedEvent) -> Result<(), String> {
        if let PlannedEvent::Unicode { text } = event {
            return self.type_text(text);
        }
        for op in input::ops(std::slice::from_ref(event))? {
            match op {
                Op::Motion { x, y } => self.motion(x, y)?,
                Op::Button { button, press } => {
                    let kind = if press {
                        BUTTON_PRESS_EVENT
                    } else {
                        BUTTON_RELEASE_EVENT
                    };
                    self.fake(kind, self.button(button), 0, 0)?;
                    self.sync()?;
                    std::thread::sleep(Duration::from_millis(if press { 18 } else { 8 }));
                }
                Op::Scroll { x_button, count } => {
                    for _ in 0..count {
                        self.fake(BUTTON_PRESS_EVENT, x_button, 0, 0)?;
                        self.fake(BUTTON_RELEASE_EVENT, x_button, 0, 0)?;
                        self.sync()?;
                        std::thread::sleep(Duration::from_millis(6));
                    }
                }
                Op::Key { keysym, press } => {
                    let code = match self.map.key(keysym) {
                        Some(c) => c,
                        None => {
                            self.borrow(&[keysym])?;
                            self.map
                                .key(keysym)
                                .ok_or("bad_command: this keyboard has no such key")?
                        }
                    };
                    self.key(code, press)?;
                    self.sync()?;
                    std::thread::sleep(Duration::from_millis(8));
                }
                Op::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
            }
        }
        Ok(())
    }

    /// The physical button for a left-handed mouse, too.
    fn button(&self, b: Button) -> u8 {
        let wanted = keysyms::x_button(b);
        self.x
            .conn
            .get_pointer_mapping()
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|m| m.map.iter().position(|n| *n == wanted))
            .map_or(wanted, |i| i as u8 + 1)
    }

    fn undo(&mut self, events: Vec<PlannedEvent>) -> Vec<String> {
        let names = self.held.names();
        for e in &events {
            if let Err(why) = self.one(e) {
                eprintln!("let go: {why}");
            }
        }
        self.held.clear();
        names
    }
}

impl Input for XTest {
    fn name(&self) -> &'static str {
        "xtest"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        _target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if let Some(why) = input::refuse(mode) {
            return Err(why);
        }
        self.read_map()?;
        self.modifiers_free()?;
        for e in events {
            if let Err(why) = self.one(e) {
                self.let_go()?;
                return Err(why);
            }
            self.held.apply(e);
        }
        Ok("hid-events")
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let events = self.held.release_events();
        Ok(self.undo(events))
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let events = self.held.let_go_events();
        Ok(self.undo(events))
    }
}

impl Drop for XTest {
    fn drop(&mut self) {
        let _ = self.let_go();
        let per = self.map.per.max(1);
        if !self.borrowed.is_empty() {
            std::thread::sleep(SETTLE);
        }
        for code in self.borrowed.keys() {
            let _ = self.x.conn.change_keyboard_mapping(1, *code, per as u8, &vec![0; per]);
        }
        let _ = self.x.conn.sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map() -> Keymap {
        // min 8: nothing, a/A with Cyrillic ф/Ф, 1/!, Shift, nothing.
        Keymap {
            min: 8,
            per: 4,
            syms: vec![
                0, 0, 0, 0, //
                0x61, 0x41, 0x6c6, 0x6e6, //
                0x31, 0x21, 0x31, 0x21, //
                0xffe1, 0, 0xffe1, 0, //
                0, 0, 0, 0,
            ],
        }
    }

    #[test]
    fn a_character_is_typed_in_the_layout_that_is_on() {
        let m = map();
        let s = |sym, g, caps| m.stroke(sym, g, caps).map(|s| (s.code, s.shift));
        assert_eq!(s(0x61, 0, false), Some((9, false)));
        assert_eq!(s(0x41, 0, false), Some((9, true)));
        assert_eq!(s(0x61, 1, false), None, "no Latin letters in the second layout");
        assert_eq!(s(0x6c6, 1, false), Some((9, false)));
        assert_eq!(s(0x61, 0, true), Some((9, true)), "Caps Lock turns letters around");
        assert_eq!(s(0x31, 0, true), Some((10, false)), "but not digits");
    }

    #[test]
    fn shortcuts_go_by_the_key_and_spare_keys_are_empty() {
        assert_eq!(map().key(0x61), Some(9));
        assert_eq!(map().key(0xffe1), Some(11));
        assert_eq!(map().spare(), [12]);
    }
}
