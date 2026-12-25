//! What apps say about their own buttons and fields: AT-SPI over D-Bus.
//!
//! - Only the app asked about is read: another app's bus connection is asked
//!   for its process number and nothing else.
//! - Nothing under a password field is read, nor its text.
//! - Hidden parts are skipped, and a read has a time limit: a slow app gives
//!   what it said so far.
//! - Questions go out level by level, all of a level at once, so a window with
//!   hundreds of elements takes a few round trips, not thousands.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, ProcessProbe, TargetBinding};
use freefall_client_core::protocol::AxElement;
use futures_util::future::{join, join_all, join4};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{Connection, block_on};

use crate::display::{DisplayServer, server};
use crate::proc::{self, ProcProbe};
use crate::x11::{Win, X11};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
const APPLICATION: &str = "org.a11y.atspi.Application";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// ATSPI_COORD_TYPE_SCREEN.
const SCREEN: u32 = 0;
const WINDOW: u32 = 1;

/// One call may take this long, a whole read this long.
const CALL: Duration = Duration::from_millis(900);
const READ: Duration = Duration::from_millis(1200);
const MAX_NODES: usize = 1500;
const MAX_DEPTH: usize = 50;
/// Children looked at of one parent: lists of thousands show a few dozen.
const MAX_CHILDREN: usize = 400;
/// With more children than this, only those on the screen are read: a long
/// page has its questions after hundreds of paragraphs that nobody sees.
const FEW_CHILDREN: usize = 60;
const MAX_LISTED: usize = 6000;
const MAX_TEXT: i32 = 500;
/// Elements asked about at once. An app answers in the thread that draws it:
/// with more, it could do nothing else until it had answered them all.
const AT_ONCE: usize = 24;
/// An app that did not answer is left alone for this long.
const LEFT_ALONE: Duration = Duration::from_secs(3);

/// Apps that did not answer, by bus name, and since when.
static SILENT: Mutex<Vec<(String, Instant)>> = Mutex::new(vec![]);

fn silent(bus: &str) -> bool {
    let mut s = SILENT.lock().unwrap_or_else(|e| e.into_inner());
    s.retain(|(_, t)| t.elapsed() < LEFT_ALONE);
    s.iter().any(|(b, _)| b == bus)
}

fn fell_silent(bus: &str) {
    if !silent(bus) {
        let mut s = SILENT.lock().unwrap_or_else(|e| e.into_inner());
        s.push((bus.into(), Instant::now()));
    }
}

fn timed_out(why: &str) -> bool {
    why.contains("timed out") || why.contains("timeout")
}

/// `join_all`, a few at a time.
async fn in_turns<F: Future>(all: impl IntoIterator<Item = F>) -> Vec<F::Output> {
    let mut all = all.into_iter();
    let mut out = vec![];
    loop {
        let some: Vec<F> = all.by_ref().take(AT_ONCE).collect();
        if some.is_empty() {
            return out;
        }
        out.extend(join_all(some).await);
    }
}

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("at-spi: {err}")
}

/// An accessible object: its app's bus name and its path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Obj {
    pub bus: String,
    pub path: String,
}

fn obj((bus, path): (String, OwnedObjectPath)) -> Obj {
    Obj {
        bus,
        path: path.as_str().to_string(),
    }
}

/// AtspiStateType bits used here.
pub mod state {
    pub const ACTIVE: u32 = 1;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const FOCUSED: u32 = 12;
    pub const MULTI_LINE: u32 = 17;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const MANAGES_DESCENDANTS: u32 = 31;
}

/// Whether `bit` is in a state set (`au`, 32 states a word).
pub fn has(states: &[u32], bit: u32) -> bool {
    states
        .get((bit / 32) as usize)
        .is_some_and(|w| w & (1 << (bit % 32)) != 0)
}

/// GTK 4 tells the text of a password field, and says that it is one only for
/// its own kind of them. The others have a label that says it.
fn hide_passwords(level: &mut [Node]) {
    let says = |n: &Node| {
        let name = n.name.to_lowercase();
        PASSWORD_WORDS.iter().any(|w| name.contains(w))
    };
    let by: Vec<usize> = level.iter().filter(|n| says(n)).map(|n| n.parent).collect();
    for n in level {
        if matches!(role(n.role, &n.states), "field" | "combobox") && (says(n) || by.contains(&n.parent)) {
            n.role = PASSWORD;
            n.text = None;
        }
    }
}

const PASSWORD_WORDS: [&str; 18] = [
    "password",
    "passphrase",
    "passcode",
    "kennwort",
    "passwort",
    "mot de passe",
    "contraseña",
    "senha",
    "wachtwoord",
    "lösenord",
    "hasło",
    "пароль",
    "密码",
    "密碼",
    "パスワード",
    "암호",
    "পাসওয়ার্ড",
    "पासवर्ड",
];

/// The text of a password field: one sign again and again, never a letter.
fn is_dots(text: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|c| "●•∙·⚫*".contains(c) && text.chars().all(|d| d == c))
}

/// Where the window of an app is on the screen, if the app does not know.
type Origin = Option<[i32; 2]>;

const PASSWORD: u32 = 40;
const PARAGRAPH: u32 = 73;
const SECTION: u32 = 85;
const LABEL: u32 = 29;

/// An AtspiRole to the words the brain knows.
pub fn role(role: u32, states: &[u32]) -> &'static str {
    let editable = has(states, state::EDITABLE);
    match role {
        43 | 62 | 129 | 130 => "button", // push, toggle, one with a menu, a switch
        61 | 77 | 79 | 40 if editable || role == PASSWORD || role == 79 => "field",
        61 => "text",
        60 => "terminal",
        6 => "canvas",
        82 | 92..=96 => "document",
        88 => "link",
        37 => "tab",
        8 | 33 | 35 | 45 => "menuitem",
        56 => "cell",
        32 | 90 | 91 | 13 => "row",
        7 => "checkbox",
        44 => "radio",
        11 => "combobox",
        51 | 52 => "slider",
        10 | 47 | 57 | 58 => "button", // column and row headers sort and select
        29 | 73 | 81 | 83 | 116 => "text",
        26 | 27 => "image",
        2 | 16 | 19 | 23 | 69 => "window",
        _ => "group",
    }
}

/// A dialog, an alert or a file chooser.
fn is_dialog(role: u32) -> bool {
    matches!(role, 2 | 16 | 19)
}

/// Actions that mean "press", best first.
pub const PRESS: [&str; 7] = ["click", "press", "activate", "toggle", "jump", "open", "dodefault"];

/// The best press-like action by its untranslated name.
pub fn press_index(names: &[String]) -> Option<i32> {
    let clean: Vec<String> = names
        .iter()
        .map(|n| n.to_lowercase().replace([' ', '-', '_'], ""))
        .collect();
    PRESS
        .iter()
        .find_map(|p| clean.iter().position(|n| n == p || *n == format!("{p}s")))
        .or_else(|| {
            clean
                .iter()
                .position(|n| n.starts_with("click") || n.starts_with("press"))
        })
        .map(|i| i as i32)
}

#[derive(Debug, Clone, Default)]
struct Node {
    obj: Option<Obj>,
    parent: usize,
    role: u32,
    states: Vec<u32>,
    name: String,
    description: String,
    text: Option<String>,
    /// On the screen.
    rect: [i32; 4],
    kids: Vec<Obj>,
}

/// The accessibility bus.
#[derive(Clone)]
pub struct Bus {
    conn: Connection,
    /// The size of the whole screen. [0, 0]: not known.
    screen: [i32; 2],
}

impl Bus {
    /// Its address comes from the session bus. Apps that wait to be asked are
    /// told that something listens.
    pub fn connect() -> Result<Bus, String> {
        block_on(async {
            let session = Connection::session().await.map_err(e)?;
            let _ = session
                .call_method(
                    Some("org.a11y.Bus"),
                    "/org/a11y/bus",
                    Some(PROPERTIES),
                    "Set",
                    &("org.a11y.Status", "IsEnabled", Value::from(true)),
                )
                .await;
            let address: String = session
                .call_method(
                    Some("org.a11y.Bus"),
                    "/org/a11y/bus",
                    Some("org.a11y.Bus"),
                    "GetAddress",
                    &(),
                )
                .await
                .map_err(e)?
                .body()
                .deserialize()
                .map_err(e)?;
            let conn = zbus::connection::Builder::address(address.as_str())
                .map_err(e)?
                .method_timeout(CALL)
                .build()
                .await
                .map_err(e)?;
            Ok(Bus { conn, screen: [0, 0] })
        })
    }

    async fn call<B, R>(&self, o: &Obj, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        if silent(&o.bus) {
            return Err("the app does not answer".into());
        }
        let answer = self
            .conn
            .call_method(Some(o.bus.as_str()), o.path.as_str(), Some(iface), method, body)
            .await
            .map_err(e);
        // A press that opened a dialog may answer only when it closes.
        if iface != ACTION && answer.as_ref().is_err_and(|why| timed_out(why)) {
            fell_silent(&o.bus);
        }
        answer?.body().deserialize::<R>().map_err(e)
    }

    async fn prop<T>(&self, o: &Obj, iface: &str, name: &str) -> Option<T>
    where
        T: TryFrom<OwnedValue>,
    {
        let v: OwnedValue = self.call(o, PROPERTIES, "Get", &(iface, name)).await.ok()?;
        T::try_from(v).ok()
    }

    async fn children(&self, o: &Obj) -> Vec<Obj> {
        self.call::<_, Vec<(String, OwnedObjectPath)>>(o, ACCESSIBLE, "GetChildren", &())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(obj)
            .collect()
    }

    /// `window`: where the window is, for an app that knows only its inside.
    async fn extents(&self, o: &Obj, window: Origin) -> Option<[i32; 4]> {
        let kind = if window.is_some() { WINDOW } else { SCREEN };
        let [dx, dy] = window.unwrap_or_default();
        self.call::<_, (i32, i32, i32, i32)>(o, COMPONENT, "GetExtents", &(kind,))
            .await
            .ok()
            .map(|(x, y, w, h)| [x + dx, y + dy, w, h])
    }

    /// The text of an element, its beginning if it is long. Firefox answers
    /// with nothing when asked for more than there is.
    async fn read_text(&self, o: &Obj) -> Option<String> {
        let long = self.prop::<i32>(o, TEXT, "CharacterCount").await?;
        self.call::<_, String>(o, TEXT, "GetText", &(0i32, long.clamp(0, MAX_TEXT)))
            .await
            .ok()
    }

    /// Something with a size of its own that lies outside the screen.
    fn off_screen(&self, r: [i32; 4]) -> bool {
        let [w, h] = self.screen;
        w > 0 && r[2] > 0 && r[3] > 0 && (r[0] >= w || r[1] >= h || r[0] + r[2] <= 0 || r[1] + r[3] <= 0)
    }

    /// Of many children, those on the screen.
    async fn seen_kids(&self, mut kids: Vec<Obj>, window: Origin) -> Vec<Obj> {
        if kids.len() > FEW_CHILDREN && self.screen[0] > 0 {
            kids.truncate(MAX_LISTED);
            let at = in_turns(kids.iter().map(|k| self.extents(k, window))).await;
            let mut at = at.into_iter();
            kids.retain(|_| at.next().flatten().is_none_or(|r| !self.off_screen(r)));
        }
        kids.truncate(MAX_CHILDREN);
        kids
    }

    async fn basics(&self, o: Obj) -> Option<Node> {
        let (a, b) = join(
            self.call::<_, Vec<u32>>(&o, ACCESSIBLE, "GetState", &()),
            self.call::<_, u32>(&o, ACCESSIBLE, "GetRole", &()),
        )
        .await;
        Some(Node {
            states: a.ok()?,
            role: b.ok()?,
            obj: Some(o),
            ..Default::default()
        })
    }

    async fn details(&self, mut n: Node, window: Origin) -> Node {
        let Some(o) = n.obj.clone() else { return n };
        let secret = n.role == PASSWORD;
        let lists_itself = has(&n.states, state::MANAGES_DESCENDANTS);
        let name = async {
            if secret {
                None
            } else {
                self.prop::<String>(&o, ACCESSIBLE, "Name").await
            }
        };
        let kids = async {
            // A sheet of a million cells says so: its children are never listed.
            if secret || lists_itself {
                vec![]
            } else {
                self.children(&o).await
            }
        };
        let text = async {
            let wanted = !secret && matches!(role(n.role, &n.states), "field" | "combobox" | "terminal");
            if wanted { self.read_text(&o).await } else { None }
        };
        let (name, rect, kids, text) = join4(name, self.extents(&o, window), kids, text).await;
        n.name = name.unwrap_or_default();
        n.rect = rect.unwrap_or_default();
        n.kids = kids;
        if self.off_screen(n.rect) {
            n.kids.clear();
        }
        n.kids = self.seen_kids(std::mem::take(&mut n.kids), window).await;
        n.text = text;
        // GTK 4 calls a password field a plain text field: it shows dots.
        if n.text.as_deref().is_some_and(is_dots) {
            n.role = PASSWORD;
            n.text = None;
        }
        // An icon button without a name may have a description.
        if n.name.trim().is_empty() && !secret && role(n.role, &n.states) != "group" {
            n.description = self.prop(&o, ACCESSIBLE, "Description").await.unwrap_or_default();
        }
        // Firefox gives a paragraph and a plain block no name: what they say is
        // their text, where a picture or a link is one odd sign.
        let block = n.role == SECTION;
        if n.name.trim().is_empty()
            && !secret
            && (block || role(n.role, &n.states) == "text")
            && !self.off_screen(n.rect)
        {
            let says = self.read_text(&o).await.unwrap_or_default().replace('\u{fffc}', " ");
            n.name = says.trim().to_string();
            if block && !n.name.is_empty() {
                n.role = LABEL;
            }
        }
        n
    }

    /// Read what is under `roots`. `inside`: only what holds this point.
    async fn walk(&self, roots: Vec<Obj>, inside: Option<(f64, f64)>, window: Origin) -> Vec<Node> {
        let start = Instant::now();
        let mut out: Vec<Node> = vec![];
        let mut level: Vec<(usize, Obj)> = roots.into_iter().map(|o| (usize::MAX, o)).collect();
        for _ in 0..MAX_DEPTH {
            if level.is_empty() || out.len() >= MAX_NODES || start.elapsed() > READ {
                break;
            }
            level.truncate(MAX_NODES - out.len());
            let parents: Vec<usize> = level.iter().map(|l| l.0).collect();
            let seen = in_turns(level.into_iter().map(|(_, o)| self.basics(o))).await;
            let shown = seen
                .into_iter()
                .zip(parents)
                .filter_map(|(n, p)| Some((n?, p)))
                .filter(|(n, _)| has(&n.states, state::SHOWING))
                .map(|(mut n, p)| {
                    n.parent = p;
                    self.details(n, window)
                });
            let mut nodes = in_turns(shown).await;
            if window.is_some() {
                hide_passwords(&mut nodes);
            }
            level = vec![];
            for mut n in nodes {
                if let Some((x, y)) = inside {
                    let r = n.rect.map(f64::from);
                    let bare = r[2] <= 0.0 || r[3] <= 0.0; // a container that has no size of its own
                    if !bare && !(x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]) {
                        continue;
                    }
                }
                let at = out.len();
                level.extend(n.kids.drain(..).map(|k| (at, k)));
                out.push(n);
            }
        }
        out
    }

    /// The password fields under `root`. Asks for nothing else, so it costs the
    /// app far less than `walk`.
    async fn passwords(&self, root: Obj) -> Vec<[i32; 4]> {
        let start = Instant::now();
        let (mut out, mut level, mut seen) = (vec![], vec![root], 0);
        for _ in 0..MAX_DEPTH {
            level.truncate(MAX_NODES - seen);
            if level.is_empty() || start.elapsed() > READ {
                break;
            }
            seen += level.len();
            let kids = in_turns(level.into_iter().map(|o| async move {
                let n = self.basics(o).await.filter(|n| has(&n.states, state::SHOWING))?;
                let o = n.obj.as_ref()?;
                if n.role == PASSWORD {
                    return Some((self.extents(o, None).await, vec![]));
                }
                let kids = if has(&n.states, state::MANAGES_DESCENDANTS) {
                    vec![]
                } else {
                    self.children(o).await
                };
                Some((None, self.seen_kids(kids, None).await))
            }))
            .await;
            level = vec![];
            for (found, kids) in kids.into_iter().flatten() {
                out.extend(found);
                level.extend(kids);
            }
        }
        out
    }

    async fn pid(&self, bus: &str) -> Option<u32> {
        let o = Obj {
            bus: "org.freedesktop.DBus".into(),
            path: "/org/freedesktop/DBus".into(),
        };
        self.call(&o, "org.freedesktop.DBus", "GetConnectionUnixProcessID", &(bus,))
            .await
            .ok()
    }

    async fn apps(&self) -> Vec<Obj> {
        let root = Obj {
            bus: REGISTRY.into(),
            path: ROOT.into(),
        };
        self.children(&root).await
    }

    fn press(&self, o: &Obj) -> Result<(), String> {
        block_on(async {
            let listed: Vec<(String, String, String)> = self
                .call(o, ACTION, "GetActions", &())
                .await
                .map_err(|_| "bad_command: the element has no action")?;
            // GetActions gives the names in the desktop's language; GetName
            // the one every app shares.
            let names = join_all(
                (0..listed.len() as i32)
                    .map(|i| async move { self.call::<_, String>(o, ACTION, "GetName", &(i,)).await.ok() }),
            )
            .await;
            let names: Vec<String> = names
                .into_iter()
                .zip(&listed)
                .map(|(n, l)| n.filter(|n| !n.is_empty()).unwrap_or_else(|| l.0.clone()))
                .collect();
            let i = press_index(&names).ok_or("bad_command: the element has no press action")?;
            match self.call::<_, bool>(o, ACTION, "DoAction", &(i,)).await {
                Ok(true) => Ok(()),
                Ok(false) => Err("bad_command: the app refused the press".into()),
                // A press that opened a dialog may answer only when it closes.
                Err(why) if timed_out(&why) => Ok(()),
                Err(why) => Err(why),
            }
        })
    }

    fn focus(&self, o: &Obj) -> Result<(), String> {
        match block_on(self.call::<_, bool>(o, COMPONENT, "GrabFocus", &())) {
            Ok(true) => Ok(()),
            _ => Err("bad_command: the app refused the focus".into()),
        }
    }

    fn text(&self, o: &Obj) -> Option<String> {
        block_on(self.call(o, TEXT, "GetText", &(0i32, -1i32))).ok()
    }

    /// Put `text` at the caret. An app may say yes and do nothing, so the
    /// field is read again.
    fn insert(&self, o: &Obj, text: &str) -> Result<(), String> {
        let before = self.text(o);
        block_on(async {
            let caret: Option<i32> = self.prop(o, TEXT, "CaretOffset").await;
            let at = match caret.filter(|c| *c >= 0) {
                Some(c) => c,
                None => self.prop(o, TEXT, "CharacterCount").await.unwrap_or(0),
            };
            // GTK wants the length in bytes, Qt in characters.
            let app = Obj {
                bus: o.bus.clone(),
                path: ROOT.into(),
            };
            let kit: Option<String> = self.prop(&app, APPLICATION, "ToolkitName").await;
            let n = if kit.is_some_and(|k| k.starts_with("Qt")) {
                text.chars().count()
            } else {
                text.len()
            } as i32;
            let ok: bool = self.call(o, EDITABLE, "InsertText", &(at, text, n)).await?;
            if ok {
                Ok(())
            } else {
                Err("bad_command: the field refused the text".to_string())
            }
        })?;
        for _ in 0..12 {
            let now = self.text(o);
            if now.is_none() || now != before {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Err("bad_command: the field took no text".into())
    }
}

/// Whether an app's bus connection belongs to `target`. A Flatpak app talks
/// through a proxy, which runs in the same sandbox group.
fn same_app(connection: u32, target: u32) -> bool {
    connection == target
        || proc::names(connection).iter().any(|n| n == "xdg-dbus-proxy") && {
            let group = |p: u32| std::fs::read_to_string(format!("/proc/{p}/cgroup")).unwrap_or_default();
            let (a, b) = (group(connection), group(target));
            a == b && a.contains("flatpak")
        }
}

/// Something listed in the last table, to act on it.
struct Listed {
    role: &'static str,
    title: Option<String>,
    label: Option<String>,
    rect: [i64; 4],
    obj: Obj,
}

pub struct Atspi {
    bus: Bus,
    /// None on Wayland, where no app knows where its window is.
    x: Option<X11>,
    /// Whose connection each bus name is.
    pids: HashMap<String, u32>,
    /// App roots that give places inside their window, not on the screen.
    local: HashMap<String, bool>,
    listed: Vec<Listed>,
    last: Option<TargetBinding>,
}

fn some(s: &str) -> Option<String> {
    let s = s.trim();
    (!s.is_empty()).then(|| s.chars().take(300).collect())
}

/// Where something at `r` on the screen is in a frame that shows `region`.
pub fn to_frame(r: [i32; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = f64::from(frame[0]) / region[2];
    let sy = f64::from(frame[1]) / region[3];
    [
        ((f64::from(r[0]) - region[0]) * sx).round() as i64,
        ((f64::from(r[1]) - region[1]) * sy).round() as i64,
        (f64::from(r[2]) * sx).round() as i64,
        (f64::from(r[3]) * sy).round() as i64,
    ]
}

impl Atspi {
    pub fn new() -> Result<Atspi, String> {
        Ok(Atspi {
            bus: Bus::connect()?,
            x: match server() {
                DisplayServer::X11 => Some(X11::connect()?),
                _ => None,
            },
            pids: HashMap::new(),
            local: HashMap::new(),
            listed: vec![],
            last: None,
        })
    }

    /// The app's root objects.
    fn roots(&mut self, pid: u32) -> Vec<Obj> {
        let bus = self.bus.clone();
        let apps = block_on(bus.apps());
        self.pids.retain(|k, _| apps.iter().any(|a| a.bus == *k));
        for a in &apps {
            if !self.pids.contains_key(&a.bus)
                && let Some(p) = block_on(bus.pid(&a.bus))
            {
                self.pids.insert(a.bus.clone(), p);
            }
        }
        apps.into_iter()
            .filter(|a| self.pids.get(&a.bus).is_some_and(|p| same_app(*p, pid)))
            .collect()
    }

    /// The app's windows, and where they are for GTK 4 apps: those know only
    /// where things are inside their window.
    fn frames(&mut self, pid: u32) -> Vec<(Obj, Origin)> {
        let mut out = vec![];
        self.bus.screen = self.x.as_ref().map_or([0, 0], X11::root_size);
        for root in self.roots(pid) {
            let bus = self.bus.clone();
            let local = *self.local.entry(root.bus.clone()).or_insert_with(|| {
                block_on(async {
                    let (name, version) = join(
                        bus.prop::<String>(&root, APPLICATION, "ToolkitName"),
                        bus.prop::<String>(&root, APPLICATION, "Version"),
                    )
                    .await;
                    name.is_some_and(|n| n.eq_ignore_ascii_case("gtk")) && version.is_some_and(|v| v.starts_with('4'))
                })
            });
            let frames = block_on(bus.children(&root));
            let wins: Vec<Win> = match (&self.x, local) {
                (Some(x), true) => x.windows().into_iter().filter(|w| w.pid == pid && w.shown).collect(),
                _ => vec![],
            };
            for f in frames {
                let mut origin = None;
                if let (true, Some(x)) = (local, &self.x) {
                    let name = block_on(bus.prop::<String>(&f, ACCESSIBLE, "Name")).unwrap_or_default();
                    let w = wins.iter().find(|w| x.title(w.id) == name).or(wins.first());
                    let Some(w) = w else { continue };
                    origin = Some([w.rect[0] + w.shadow[0], w.rect[1] + w.shadow[2]]);
                }
                out.push((f, origin));
            }
        }
        out
    }

    fn describe(&self, n: &Node, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> AxNode {
        let secure = n.role == PASSWORD;
        AxNode {
            role: role(n.role, &n.states).into(),
            title: some(&n.name),
            label: some(&n.description),
            value: n.text.clone().filter(|t| !t.is_empty()),
            enabled: has(&n.states, state::ENABLED) || has(&n.states, state::SENSITIVE),
            secure,
            owner: Some(target),
            rect: to_frame(n.rect, region, frame),
            dialog: is_dialog(n.role),
            ..Default::default()
        }
    }

    /// The deepest thing the app has at a point of the screen, and what it is in.
    fn chain(&mut self, pid: u32, x: f64, y: f64) -> Vec<Node> {
        let mut best: Vec<Node> = vec![];
        for (f, origin) in self.frames(pid) {
            let nodes = block_on(self.bus.walk(vec![f], Some((x, y)), origin));
            // The last one drawn is on top; the smallest holds the point best.
            let area = |n: &Node| i64::from(n.rect[2].max(0)) * i64::from(n.rect[3].max(0));
            let Some(mut i) = nodes
                .iter()
                .enumerate()
                .filter(|(_, n)| area(n) > 0)
                .min_by_key(|(i, n)| (area(n), std::cmp::Reverse(*i)))
                .map(|(i, _)| i)
            else {
                continue;
            };
            let mut chain = vec![nodes[i].clone()];
            while nodes[i].parent != usize::MAX {
                i = nodes[i].parent;
                chain.push(nodes[i].clone());
            }
            if best.is_empty() || area(&chain[0]) < area(&best[0]) {
                best = chain;
            }
        }
        best
    }
}

impl Accessibility for Atspi {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.listed.clear();
        self.last = None;
        if self.x.is_none() {
            return Err("places on the screen are not known on Wayland".into());
        }
        if ProcProbe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let mut nodes = vec![];
        for (f, origin) in self.frames(target.pid) {
            let base = nodes.len();
            for mut n in block_on(self.bus.walk(vec![f], None, origin)) {
                n.parent = if n.parent == usize::MAX {
                    n.parent
                } else {
                    n.parent + base
                };
                nodes.push(n);
            }
        }
        // What another window covers cannot be used by its place.
        let wins: Vec<Win> = self
            .x
            .as_ref()
            .map(|x| x.windows().into_iter().filter(|w| w.shown).collect())
            .unwrap_or_default();
        let me = std::process::id();
        let covered = |r: [i32; 4]| {
            let c = (
                f64::from(r[0]) + f64::from(r[2]) / 2.0,
                f64::from(r[1]) + f64::from(r[3]) / 2.0,
            );
            wins.iter()
                .find(|w| w.pid != me && w.contains(c.0, c.1))
                .is_some_and(|w| w.pid != target.pid)
        };
        let mut made: Vec<AxNode> = nodes.iter().map(|n| self.describe(n, target, region, frame)).collect();
        for (n, a) in nodes.iter().zip(&mut made) {
            if a.role != "group" && a.role != "window" && covered(n.rect) {
                a.role = "group".into();
            }
            if !a.secure
                && a.role != "group"
                && let Some(o) = &n.obj
            {
                self.listed.push(Listed {
                    role: role(n.role, &n.states),
                    title: a.title.clone(),
                    label: a.label.clone(),
                    rect: a.rect,
                    obj: o.clone(),
                });
            }
        }
        // Children come after their parents, so building from the end works.
        let mut roots = vec![];
        for i in (0..made.len()).rev() {
            let mut n = std::mem::take(&mut made[i]);
            n.children.reverse();
            match nodes[i].parent {
                usize::MAX => roots.push(n),
                p => made[p].children.push(n),
            }
        }
        roots.reverse();
        self.last = Some(target);
        Ok(roots)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if self.last != Some(target) || ProcProbe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let rect = [element.x, element.y, element.w, element.h];
        let o = self
            .listed
            .iter()
            .find(|l| l.role == element.role && l.title == element.title && l.label == element.label && l.rect == rect)
            .ok_or("stale_target")?
            .obj
            .clone();
        match action {
            AxAction::Press if matches!(element.role.as_str(), "field" | "document") => {
                self.bus.focus(&o).map(|()| "ax-focus")
            }
            AxAction::Press => self.bus.press(&o).map(|()| "ax-press"),
            AxAction::Focus => self.bus.focus(&o).map(|()| "ax-focus"),
            AxAction::Insert(text) => {
                let _ = self.bus.focus(&o);
                self.bus.insert(&o, text).map(|()| "ax-insert")
            }
        }
    }
}

/// What has the keyboard, or lies at a point.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Seen {
    pub role: &'static str,
    pub title: String,
    pub secret: bool,
    pub pid: u32,
}

impl Atspi {
    fn seen(&mut self, n: &Node) -> Seen {
        let bus = n.obj.as_ref().map(|o| o.bus.clone()).unwrap_or_default();
        let pid = match self.pids.get(&bus) {
            Some(p) => *p,
            None => block_on(self.bus.pid(&bus)).unwrap_or(0),
        };
        let secret = n.role == PASSWORD;
        let r = role(n.role, &n.states);
        // Where Return starts a new line, a "field" is a page of text.
        let page =
            r == "field" && has(&n.states, state::MULTI_LINE) || n.role == PARAGRAPH && has(&n.states, state::EDITABLE);
        Seen {
            role: if secret {
                "secure field"
            } else if page {
                "document"
            } else {
                r
            },
            title: if secret {
                String::new()
            } else {
                some(&n.name).unwrap_or_default()
            },
            secret,
            pid,
        }
    }

    /// Press what is at a point. None: nothing there can be pressed that way.
    /// A field is given the keyboard and comes back to be typed into.
    pub fn press_at(&mut self, target: TargetBinding, x: f64, y: f64) -> Option<(&'static str, Option<Obj>)> {
        self.x.as_ref()?;
        if ProcProbe.start_time(target.pid) != Some(target.start_time) {
            return None;
        }
        // A label or an icon sits a few levels under the button that takes the click.
        for n in self.chain(target.pid, x, y).into_iter().take(6) {
            let o = n.obj.clone()?;
            if n.role == PASSWORD || !(has(&n.states, state::ENABLED) || has(&n.states, state::SENSITIVE)) {
                return None;
            }
            match role(n.role, &n.states) {
                "field" => return self.bus.focus(&o).ok().map(|()| ("ax-focus", Some(o))),
                "document" | "window" => return None,
                _ => {}
            }
            if self.bus.press(&o).is_ok() {
                return Some(("ax-press", None));
            }
        }
        None
    }

    pub fn type_into(&mut self, o: &Obj, text: &str) -> bool {
        self.bus.insert(o, text).is_ok()
    }

    pub fn at(&mut self, pid: u32, x: f64, y: f64) -> Option<Seen> {
        self.x.as_ref()?;
        let chain = self.chain(pid, x, y);
        // A button's label or picture is a part of the button.
        let named = |n: &&Node| !matches!(role(n.role, &n.states), "text" | "image" | "group");
        let n = chain
            .iter()
            .take(6)
            .find(named)
            .filter(|n| !matches!(role(n.role, &n.states), "document" | "window"))
            .or(chain.first())?
            .clone();
        Some(self.seen(&n))
    }

    /// What has the keyboard in the app in front.
    pub fn focused(&mut self, pid: u32) -> Option<Seen> {
        if let Some(o) = last_focus(&self.bus) {
            let bus = self.bus.clone();
            if let Some(mut n) = block_on(bus.basics(o.clone()))
                && has(&n.states, state::FOCUSED)
                && block_on(bus.pid(&o.bus)).is_some_and(|p| same_app(p, pid))
            {
                if n.role != PASSWORD {
                    n.name = block_on(bus.prop(&o, ACCESSIBLE, "Name")).unwrap_or_default();
                }
                return Some(self.seen(&n));
            }
        }
        // Not heard of yet: the app had it before DriVon listened.
        for (f, origin) in self.frames(pid) {
            let bus = self.bus.clone();
            if !block_on(bus.basics(f.clone())).is_some_and(|n| has(&n.states, state::ACTIVE)) {
                continue;
            }
            let nodes = block_on(bus.walk(vec![f], None, origin));
            if let Some(n) = nodes.iter().rev().find(|n| has(&n.states, state::FOCUSED)) {
                return Some(self.seen(&n.clone()));
            }
        }
        None
    }

    /// Password fields of an app. None: it does not answer now.
    pub fn secrets(&mut self, pid: u32) -> Option<Vec<[f64; 4]>> {
        let mut out: Vec<[i32; 4]> = vec![];
        let frames = self.frames(pid);
        for (f, origin) in frames {
            let bus = f.bus.clone();
            if origin.is_some() {
                // GTK 4 does not say which fields are secret: their text shows it.
                let nodes = block_on(self.bus.walk(vec![f], None, origin));
                out.extend(nodes.iter().filter(|n| n.role == PASSWORD).map(|n| n.rect));
            } else {
                out.extend(block_on(self.bus.passwords(f)));
            }
            if silent(&bus) {
                return None;
            }
        }
        if self.pids.iter().any(|(bus, p)| same_app(*p, pid) && silent(bus)) {
            return None;
        }
        Some(
            out.into_iter()
                .filter(|r| r[2] > 0 && r[3] > 0)
                .map(|r| r.map(f64::from))
                .collect(),
        )
    }

    /// The process whose window says it is the active one: how the app in
    /// front is found on Wayland.
    pub fn active_pid(&mut self) -> Option<(u32, String)> {
        let bus = self.bus.clone();
        let me = std::process::id();
        block_on(async {
            let apps = bus.apps().await;
            let looks = join_all(apps.iter().map(|a| async {
                for f in bus.children(a).await.into_iter().take(20) {
                    if bus.basics(f).await.is_some_and(|n| has(&n.states, state::ACTIVE)) {
                        let pid = bus.pid(&a.bus).await?;
                        let name: String = bus.prop(a, ACCESSIBLE, "Name").await.unwrap_or_default();
                        return Some((pid, name));
                    }
                }
                None
            }))
            .await;
            looks
                .into_iter()
                .flatten()
                .find(|(p, n)| *p != me && n != "gnome-shell")
        })
    }
}

type Last = Arc<Mutex<Option<Obj>>>;

/// The object that last said it has the keyboard. The first call starts to
/// listen; apps send this only while someone does.
fn last_focus(bus: &Bus) -> Option<Obj> {
    static LAST: OnceLock<Last> = OnceLock::new();
    let last = LAST.get_or_init(|| {
        let last = Last::default();
        let (out, bus) = (last.clone(), bus.clone());
        let listening = std::thread::Builder::new().name("focus".into()).spawn(move || {
            if let Err(why) = listen(&bus, &out) {
                eprintln!("focus: {why}");
            }
        });
        if let Err(why) = listening {
            eprintln!("focus: {why}");
        }
        last
    });
    last.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Start to listen for the keyboard's place before it is asked for.
pub fn watch_focus() {
    if let Ok(bus) = Bus::connect() {
        last_focus(&bus);
    }
}

fn listen(bus: &Bus, out: &Last) -> Result<(), String> {
    let registry = Obj {
        bus: REGISTRY.into(),
        path: "/org/a11y/atspi/registry".into(),
    };
    let conn = zbus::blocking::Connection::from(bus.conn.clone());
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.a11y.atspi.Event.Object")
        .map_err(e)?
        .member("StateChanged")
        .map_err(e)?
        .arg(0, "focused")
        .map_err(e)?
        .build();
    let events = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(256)).map_err(e)?;
    let name = "object:state-changed:focused";
    block_on(async {
        let new = bus
            .call::<_, ()>(&registry, REGISTRY, "RegisterEvent", &(name, Vec::<&str>::new(), ""))
            .await;
        if new.is_err() {
            bus.call::<_, ()>(&registry, REGISTRY, "RegisterEvent", &(name,))
                .await?;
        }
        Ok::<(), String>(())
    })?;
    for m in events {
        let Ok(m) = m else { continue };
        let h = m.header();
        let (Some(sender), Some(path)) = (h.sender(), h.path()) else {
            continue;
        };
        let body = m.body();
        // Two layouts exist; both begin with the state's name and 1 for "on".
        let on = body
            .deserialize::<(String, i32, i32, OwnedValue, HashMap<String, OwnedValue>)>()
            .map(|b| b.1)
            .or_else(|_| {
                body.deserialize::<(String, i32, i32, OwnedValue, (String, OwnedObjectPath))>()
                    .map(|b| b.1)
            });
        if on.is_ok_and(|on| on == 1) {
            *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(Obj {
                bus: sender.to_string(),
                path: path.to_string(),
            });
        }
    }
    Err("the accessibility bus closed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(bits: &[u32]) -> Vec<u32> {
        let mut s = vec![0, 0];
        for b in bits {
            s[(*b / 32) as usize] |= 1 << (b % 32);
        }
        s
    }

    #[test]
    fn roles_are_the_brains_words() {
        let on = states(&[state::EDITABLE]);
        assert_eq!(role(43, &[]), "button");
        assert_eq!((role(61, &on), role(61, &[0, 0])), ("field", "text"));
        assert_eq!((role(PASSWORD, &[]), role(79, &[])), ("field", "field"));
        assert_eq!(
            (role(33, &[]), role(94, &[]), role(39, &[])),
            ("menuitem", "document", "group")
        );
        assert!(has(&states(&[43]), 43) && !has(&states(&[43]), 11));
    }

    #[test]
    fn only_a_press_is_pressed() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(press_index(&names(&["show-menu", "Press"])), Some(1));
        assert_eq!(press_index(&names(&["activate", "click"])), Some(1));
        assert_eq!(press_index(&names(&["do default"])), Some(0));
        assert_eq!(press_index(&names(&["delete", "expand or contract"])), None);
    }

    #[test]
    fn a_field_beside_a_password_label_is_one() {
        let n = |role: u32, name: &str, parent| Node {
            role,
            name: name.into(),
            states: vec![1 << state::EDITABLE],
            text: Some("hunter2".into()),
            parent,
            ..Default::default()
        };
        let mut level = [
            n(29, "Password:", 1),
            n(61, "", 1),
            n(61, "", 2),
            n(61, "Your password", 3),
        ];
        hide_passwords(&mut level);
        assert_eq!(level[1].role, PASSWORD);
        assert_eq!(level[1].text, None);
        assert_eq!(level[2].text.as_deref(), Some("hunter2"));
        assert_eq!(level[3].role, PASSWORD);
    }

    #[test]
    fn a_field_of_dots_is_a_password() {
        assert!(is_dots("●●●●●●") && is_dots("•") && is_dots("***"));
        assert!(!is_dots("") && !is_dots("●a") && !is_dots("aaaa") && !is_dots("*•"));
    }

    #[test]
    fn places_are_in_the_frames_pixels() {
        assert_eq!(
            to_frame([110, 120, 50, 40], [100.0, 100.0, 200.0, 100.0], [400, 200]),
            [20, 40, 100, 80]
        );
    }
}
