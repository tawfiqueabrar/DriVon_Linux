//! Wayland through xdg-desktop-portal: the desktop asks the user once what
//! DriVon may see and use, then gives pictures (PipeWire) and takes input
//! (RemoteDesktop). One session serves every part of the app; it ends when
//! none of them needs it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use freefall_client_core::backend::{Capture, Frame, Input};
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{DisplayInfo, Mode};
use zbus::blocking::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::capture::Covers;
use crate::frame::{self, Changes, MAX_EDGE, PixelFormat, cover, crop, fit};
use crate::input::{self, Op, TypingWatch};
use crate::keysyms;
use crate::portal::{self, DESTINATION, OBJECT, Stream};
use crate::pw::PipeWireFrames;

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("portal: {err}")
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

const SC: &str = "org.freedesktop.portal.ScreenCast";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";
const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
/// The name of DriVon's `.desktop` file, by which portals know an app.
pub const APP_ID: &str = "drivon";

/// A portal method call itself (not the user's answer) must not hang.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an answer may take: the user may be looking at a dialog.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

/// The newest picture PipeWire delivered.
#[derive(Debug, Clone)]
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

struct Portal {
    conn: Connection,
    tokens: u32,
}

impl Portal {
    fn connect() -> Result<Portal, String> {
        let conn = zbus::blocking::connection::Builder::session()
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        // Portals name an app by its `.desktop` file. Older ones have no
        // registry and find it by themselves, so a refusal does not matter.
        let _ = conn.call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(APP_ID, Options::new()),
        );
        Ok(Portal { conn, tokens: 0 })
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("drivon_{}_{}", std::process::id(), self.tokens)
    }

    /// Call a method that answers through a Request object, and wait for it.
    fn request<B>(
        &self,
        iface: &str,
        method: &str,
        token: &str,
        body: &B,
    ) -> Result<HashMap<String, OwnedValue>, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let unique = self.conn.unique_name().ok_or("no name on the session bus")?.to_string();
        let proxy = proxy(
            &self.conn,
            &portal::request_path(&unique, token),
            "org.freedesktop.portal.Request",
        )?;
        // Listen before the call so the answer cannot be missed.
        let mut answers = proxy.receive_signal("Response").map_err(e)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("portal-answer".into())
            .spawn(move || {
                let _ = tx.send(answers.next());
            })
            .map_err(e)?;
        self.conn
            .call_method(Some(DESTINATION), OBJECT, Some(iface), method, body)
            .map_err(e)?;
        let msg = rx
            .recv_timeout(ANSWER_TIMEOUT)
            .map_err(|_| format!("the desktop's question was not answered ({method})"))?
            .ok_or("the portal went away")?;
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(e)?;
        portal::response(code)?;
        Ok(results)
    }

    fn create_session(&mut self, iface: &str) -> Result<OwnedObjectPath, String> {
        let (token, session) = (self.token(), self.token());
        let o = Options::from([
            ("handle_token", Value::from(token.as_str())),
            ("session_handle_token", Value::from(session.as_str())),
        ]);
        let r = self.request(iface, "CreateSession", &token, &(o,))?;
        let s: String = match r.get("session_handle").map(|v| &**v) {
            Some(Value::Str(s)) => s.to_string(),
            Some(Value::ObjectPath(p)) => p.to_string(),
            _ => return Err("the portal gave no session".into()),
        };
        OwnedObjectPath::try_from(s).map_err(e)
    }

    /// `saved`: what the portal gave last time, so it need not ask again.
    fn start(&mut self, remote: bool, saved: Option<&str>) -> Result<(Session, Option<String>), String> {
        let main = if remote { RD } else { SC };
        let handle = self.create_session(main)?;
        let mut session = Session {
            conn: self.conn.clone(),
            handle: handle.clone(),
            stream: Stream::default(),
            remote,
            frames: None,
        };
        let path = ObjectPath::from(&handle);
        // On which call the choice is remembered depends on the kind.
        let keep = |o: &mut Options<'_>, here: bool| {
            if here {
                o.insert("persist_mode", Value::from(2u32)); // until the user takes it back
                if let Some(t) = saved {
                    o.insert("restore_token", Value::from(t.to_string()));
                }
            }
        };
        if remote {
            let token = self.token();
            let mut o = Options::from([
                ("handle_token", Value::from(token.as_str())),
                ("types", Value::from(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER)),
            ]);
            keep(&mut o, true);
            self.request(RD, "SelectDevices", &token, &(&path, o))?;
        }
        let mut chosen = Err(String::new());
        for cursor in [true, false] {
            let token = self.token();
            let mut o = Options::from([
                ("handle_token", Value::from(token.clone())),
                ("types", Value::from(portal::SOURCE_MONITOR)),
                ("multiple", Value::from(false)),
            ]);
            if cursor {
                // Some desktops cannot draw the pointer into the picture.
                o.insert("cursor_mode", Value::from(portal::CURSOR_EMBEDDED));
            }
            keep(&mut o, !remote);
            chosen = self.request(SC, "SelectSources", &token, &(&path, o));
            if chosen.is_ok() {
                break;
            }
        }
        chosen?;
        let token = self.token();
        let o = Options::from([("handle_token", Value::from(token.as_str()))]);
        let results = self.request(main, "Start", &token, &(&path, "", o))?;
        session.stream = results
            .get("streams")
            .map(|v| parse_streams(v))
            .unwrap_or_default()
            .into_iter()
            .next()
            .ok_or("no screen was shared")?;
        let new = results.get("restore_token").and_then(|v| match &**v {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        });
        let fd: OwnedFd = self
            .conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some(SC),
                "OpenPipeWireRemote",
                &(&path, Options::new()),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        session.frames = Some(PipeWireFrames::start(fd, &session.stream)?);
        Ok((session, new))
    }
}

fn proxy<'a>(conn: &Connection, path: &str, iface: &'a str) -> Result<zbus::blocking::Proxy<'a>, String> {
    zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(conn)
        .destination(DESTINATION)
        .map_err(e)?
        .path(path.to_string())
        .map_err(e)?
        .interface(iface)
        .map_err(e)?
        .cache_properties(CacheProperties::No)
        .build()
        .map_err(e)
}

/// `v` without the variants around it.
fn bare<'a, 'b>(mut v: &'a Value<'b>) -> &'a Value<'b> {
    while let Value::Value(inner) = v {
        v = inner;
    }
    v
}

fn entries<'a, 'b>(v: &'a Value<'b>) -> Vec<(&'a Value<'b>, HashMap<String, &'a Value<'b>>)> {
    let Value::Array(items) = bare(v) else { return vec![] };
    let mut out = vec![];
    for item in items.iter() {
        let Value::Structure(s) = bare(item) else { continue };
        let [first, second] = s.fields() else { continue };
        let Value::Dict(props) = bare(second) else { continue };
        let map = props
            .iter()
            .filter_map(|(k, v)| match k {
                Value::Str(k) => Some((k.to_string(), bare(v))),
                _ => None,
            })
            .collect();
        out.push((bare(first), map));
    }
    out
}

fn parse_streams(v: &Value) -> Vec<Stream> {
    let pair = |v: Option<&&Value>| match v {
        Some(Value::Structure(p)) => match p.fields() {
            [Value::I32(a), Value::I32(b)] => Some([*a, *b]),
            _ => None,
        },
        _ => None,
    };
    entries(v)
        .into_iter()
        .filter_map(|(node, p)| {
            let Value::U32(node) = node else { return None };
            Some(Stream {
                node: *node,
                position: pair(p.get("position")),
                size: pair(p.get("size")),
                source_type: match p.get("source_type") {
                    Some(Value::U32(t)) => Some(*t),
                    _ => None,
                },
                serial: match p.get("pipewire-serial") {
                    Some(Value::U64(n)) => Some(*n),
                    _ => None,
                },
            })
        })
        .collect()
}

/// A screen the user shared, and the keyboard and mouse if they allowed it.
pub struct Session {
    conn: Connection,
    handle: OwnedObjectPath,
    stream: Stream,
    remote: bool,
    frames: Option<PipeWireFrames>,
}

impl Session {
    fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        self.conn
            .call_method(Some(DESTINATION), OBJECT, Some(RD), method, body)
            .map(|_| ())
            .map_err(e)
    }

    fn latest(&self) -> Option<RawFrame> {
        self.frames.as_ref()?.latest()
    }

    fn bounds(&self) -> Option<[f64; 4]> {
        self.stream.bounds(self.latest().map(|f| [f.width, f.height]))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.frames = None;
        let _ = self.conn.call_method(
            Some(DESTINATION),
            &self.handle,
            Some("org.freedesktop.portal.Session"),
            "Close",
            &(),
        );
    }
}

/// Where the portal's own token is kept, so it asks only the first time.
static TOKENS: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn keep_tokens_in(dir: &Path) {
    *TOKENS.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
}

fn token_file(remote: bool) -> Option<PathBuf> {
    let dir = TOKENS.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    Some(dir.join(if remote { "portal-desktop" } else { "portal-screen" }))
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let _ = std::fs::remove_file(path); // so the mode below is the file's
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?
        .write_all(text.as_bytes())
}

/// The session every part shares: the running one, else a new one.
pub fn session() -> Result<Arc<Session>, String> {
    static ONE: Mutex<Weak<Session>> = Mutex::new(Weak::new());
    // Held while the user looks at the dialog: the others wait for the answer.
    let mut one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = one.upgrade() {
        return Ok(s);
    }
    let mut p = Portal::connect()?;
    let mut last = String::new();
    // With mouse and keyboard; a desktop without that still shows its screen.
    for remote in [true, false] {
        let file = token_file(remote);
        let saved = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok());
        let mut got = p.start(remote, saved.as_deref());
        if saved.is_some() && got.as_ref().is_err_and(|e| !e.contains("cancelled")) {
            got = p.start(remote, None);
        }
        match got {
            Ok((s, token)) => {
                if let Some(f) = file {
                    match token {
                        Some(t) => {
                            if let Err(why) = write_private(&f, &t) {
                                eprintln!("the desktop will ask again next time: {why}");
                            }
                        }
                        None => drop(std::fs::remove_file(f)),
                    }
                }
                let s = Arc::new(s);
                *one = Arc::downgrade(&s);
                return Ok(s);
            }
            Err(why) if why.contains("cancelled") => {
                return Err("You did not let DriVon see the screen. Start again and choose Share.".into());
            }
            Err(why) => last = why,
        }
    }
    Err(format!("This desktop did not share its screen ({last})"))
}

pub struct WaylandCapture {
    session: Arc<Session>,
    covers: Covers,
    changes: Changes,
}

impl WaylandCapture {
    pub fn new(target: Option<TargetBinding>, covers: Covers) -> Result<WaylandCapture, String> {
        if target.is_some() {
            return Err("Showing one app alone is not possible on Wayland yet. Choose the whole screen.".into());
        }
        Ok(WaylandCapture {
            session: session()?,
            covers,
            changes: Changes::default(),
        })
    }
}

impl Capture for WaylandCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        let Some(b) = self.session.bounds() else { return vec![] };
        vec![DisplayInfo {
            id: 1,
            width_pt: b[2],
            height_pt: b[3],
            scale: self.session.latest().map_or(1.0, |f| f64::from(f.width) / b[2]),
            origin: [b[0], b[1]],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| self.session.bounds()).flatten()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        vec![]
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        if plan.keep.is_some() {
            return Err("Private mode without a window list".into());
        }
        let f = self.session.latest().ok_or("no picture of the screen yet")?;
        let b = self.session.bounds().ok_or("unknown screen size")?;
        let whole = frame::from_rows(&f.data, f.width, f.height, f.stride, f.format, false)?;
        // A high-density screen has more pixels than the desktop counts.
        let k = [f64::from(f.width) / b[2], f64::from(f.height) / b[3]];
        let scaled = |r: [f64; 4]| [(r[0] - b[0]) * k[0], (r[1] - b[1]) * k[1], r[2] * k[0], r[3] * k[1]];
        let mut img = if plan.region == b {
            whole
        } else {
            crop(&whole, [0.0, 0.0], scaled(plan.region))?
        };
        let covers = self.covers.now();
        let covers: Vec<[f64; 4]> = covers.into_iter().map(scaled).collect();
        cover(&mut img, scaled(plan.region), &covers);
        let img = fit(img, MAX_EDGE);
        let changed = self.changes.next(&img);
        Ok(Frame {
            jpeg: img.jpeg()?,
            width: img.width,
            height: img.height,
            owner: None,
            changed: Some(changed),
            spots: self.changes.spots.clone(),
        })
    }
}

/// Mouse and keyboard through the portal.
#[derive(Default)]
pub struct WaylandInput {
    session: Option<Arc<Session>>,
    held: Held,
    at: Option<(f64, f64)>,
}

impl WaylandInput {
    fn one(&mut self, event: &PlannedEvent) -> Result<(), String> {
        let s = match &self.session {
            Some(s) => s.clone(),
            None => {
                let s = session()?;
                self.session = Some(s.clone());
                s
            }
        };
        if !s.remote {
            return Err("bad_command: this desktop does not let apps use the mouse and keyboard".into());
        }
        let h = ObjectPath::from(&s.handle);
        let o = || Options::new();
        let [ox, oy] = s.stream.position.unwrap_or([0, 0]).map(f64::from);
        let to = |x: f64, y: f64| s.notify("NotifyPointerMotionAbsolute", &(&h, o(), s.stream.node, x - ox, y - oy));
        let nap = |ms| std::thread::sleep(Duration::from_millis(ms));
        let typing = matches!(event, PlannedEvent::Unicode { .. });
        let mut watch = TypingWatch::new();
        for op in input::ops(std::slice::from_ref(event))? {
            match op {
                Op::Motion { x, y } => {
                    let dragging = self.held.names().iter().any(|n| n.starts_with("mouse_"));
                    if let (true, Some((fx, fy))) = (dragging, self.at) {
                        for i in 1..12 {
                            let k = f64::from(i) / 12.0;
                            to(fx + (x - fx) * k, fy + (y - fy) * k)?;
                            nap(12);
                        }
                    }
                    to(x, y)?;
                    self.at = Some((x, y));
                    nap(if dragging { 60 } else { 25 });
                }
                Op::Button { button, press } => {
                    let b = keysyms::evdev_button(button);
                    s.notify("NotifyPointerButton", &(&h, o(), b, u32::from(press)))?;
                    nap(20);
                }
                Op::Scroll { x_button, count } => {
                    let (axis, one) = match x_button {
                        4 => (0u32, -1i32),
                        5 => (0, 1),
                        6 => (1, -1),
                        _ => (1, 1),
                    };
                    for _ in 0..count {
                        s.notify("NotifyPointerAxisDiscrete", &(&h, o(), axis, one))?;
                        nap(8);
                    }
                }
                Op::Key { keysym, press } => {
                    s.notify("NotifyKeyboardKeysym", &(&h, o(), keysym as i32, u32::from(press)))?;
                    nap(if typing { 4 } else { 10 });
                    if typing && !press {
                        watch.check(None)?;
                    }
                }
                Op::Sleep { ms } => nap(ms),
            }
        }
        Ok(())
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

impl Input for WaylandInput {
    fn name(&self) -> &'static str {
        "portal-remote-desktop"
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

/// A shortcut to bind: its id, what it does, and the keys DriVon would like
/// (`CTRL+space`).
pub struct Wanted {
    pub id: &'static str,
    pub what: &'static str,
    pub keys: String,
}

/// Ask the desktop for shortcuts that work in every app. `to` gets an id and
/// whether its keys went down or up, until the binding is dropped.
pub struct Shortcuts {
    conn: Connection,
    session: OwnedObjectPath,
    /// The ids the desktop gave keys, and which keys.
    pub bound: Vec<(String, String)>,
}

impl Shortcuts {
    pub fn bind(wanted: &[Wanted], to: Sender<(String, bool)>) -> Result<Shortcuts, String> {
        let mut p = Portal::connect()?;
        let session = p.create_session(GS)?;
        let token = p.token();
        let list: Vec<(&str, Options)> = wanted
            .iter()
            .map(|w| {
                let mut o = Options::from([("description", Value::from(w.what))]);
                if !w.keys.is_empty() {
                    o.insert("preferred_trigger", Value::from(w.keys.as_str()));
                }
                (w.id, o)
            })
            .collect();
        let o = Options::from([("handle_token", Value::from(token.as_str()))]);
        let results = p.request(GS, "BindShortcuts", &token, &(ObjectPath::from(&session), list, "", o))?;
        let bound = results.get("shortcuts").map(|v| parse_shortcuts(v)).unwrap_or_default();
        for (signal, down) in [("Activated", true), ("Deactivated", false)] {
            let presses = proxy(&p.conn, OBJECT, GS)?.receive_signal(signal).map_err(e)?;
            let (to, session) = (to.clone(), session.clone());
            std::thread::Builder::new()
                .name("portal-shortcuts".into())
                .spawn(move || {
                    for m in presses {
                        type Press = (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>);
                        if let Ok((handle, id, _, _)) = m.body().deserialize::<Press>()
                            && handle == session
                            && to.send((id, down)).is_err()
                        {
                            return;
                        }
                    }
                })
                .map_err(e)?;
        }
        Ok(Shortcuts {
            conn: p.conn,
            session,
            bound,
        })
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        let _ = self.conn.call_method(
            Some(DESTINATION),
            &self.session,
            Some("org.freedesktop.portal.Session"),
            "Close",
            &(),
        );
        // The signal threads end with the connection.
        let _ = self.conn.clone().close();
    }
}

/// `a(sa{sv})`: each id with the keys that trigger it.
fn parse_shortcuts(v: &Value) -> Vec<(String, String)> {
    entries(v)
        .into_iter()
        .filter_map(|(id, p)| {
            let Value::Str(id) = id else { return None };
            match p.get("trigger_description") {
                Some(Value::Str(t)) if !t.trim().is_empty() => Some((id.to_string(), t.trim().to_string())),
                _ => None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_read_with_all_it_says() {
        let props = HashMap::from([
            ("source_type", Value::from(portal::SOURCE_MONITOR)),
            ("pipewire-serial", Value::from(4242u64)),
            ("size", Value::from((1920i32, 1080i32))),
        ]);
        let got = parse_streams(&Value::Value(Box::new(Value::from(vec![(99u32, props)]))));
        let want = Stream {
            node: 99,
            size: Some([1920, 1080]),
            source_type: Some(portal::SOURCE_MONITOR),
            serial: Some(4242),
            ..Default::default()
        };
        assert_eq!(got, vec![want]);
    }

    #[test]
    fn a_shortcut_without_keys_does_not_count() {
        let with = |t: &'static str| HashMap::from([("trigger_description", Value::from(t))]);
        let v = Value::from(vec![("talk", with("Ctrl+Space")), ("live", with(" "))]);
        assert_eq!(parse_shortcuts(&v), [("talk".to_string(), "Ctrl+Space".to_string())]);
    }
}
