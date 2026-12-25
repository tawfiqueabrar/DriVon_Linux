//! The computer the session acts on.

use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, Capture, Input};
use freefall_client_core::privacy::{ProcessProbe, TargetBinding};
use freefall_linux::a11y::Atspi;
use freefall_linux::capture::X11Capture;
use freefall_linux::display::{DisplayServer, server};
use freefall_linux::input::{HALTS, Halt};
use freefall_linux::proc::{self, ProcProbe};
use freefall_linux::wayland::{WaylandCapture, WaylandInput};
use freefall_linux::x11::{Win, X11};
use freefall_linux::xtest::XTest;
use tao::event_loop::EventLoopProxy;

use super::apps::{self, Entry};
use super::desktop;
use super::host::Ui;
use super::passwords;
use super::points::LinuxPoints;
use crate::platform::{App, Opened, Platform, Points, Target, app_score};

pub struct Pc {
    /// The clipboard belongs to the thread with the windows.
    pub ui: EventLoopProxy<Ui>,
}

fn x11() -> bool {
    server() == DisplayServer::X11
}

fn start_time(pid: u32) -> Option<u64> {
    ProcProbe.start_time(pid)
}

fn app(pid: u32, entry: Option<Entry>, or: String) -> Option<App> {
    Some(App {
        binding: TargetBinding {
            pid,
            start_time: start_time(pid)?,
        },
        name: entry.map(|e| e.name).filter(|n| !n.is_empty()).unwrap_or(or),
    })
}

fn app_of(w: &Win) -> Option<App> {
    let or = || {
        let (_, class) = desktop::x().map(|x| x.class(w.id)).unwrap_or_default();
        [class, proc::program(w.pid).unwrap_or_default(), "this app".into()]
            .into_iter()
            .find(|n| !n.is_empty())
            .unwrap_or_default()
    };
    app(w.pid, apps::of_window(w), or())
}

/// The windows a person would call an app's, topmost first. Not DriVon's own.
fn app_windows() -> Vec<Win> {
    let me = std::process::id();
    desktop::x()
        .map(X11::windows)
        .unwrap_or_default()
        .into_iter()
        .filter(|w| w.managed && !w.shell && w.pid != me && w.pid != 0)
        .collect()
}

/// The window the user works in: the one with the keyboard, or, while that is
/// one of DriVon's or a panel, the topmost of the others.
pub fn front_window() -> Option<Win> {
    let active = desktop::x()?.active();
    let all = app_windows();
    all.iter()
        .find(|w| Some(w.id) == active)
        .or_else(|| {
            all.iter().find(|w| {
                let r = w.visible_rect();
                w.shown && r[2] > 60.0 && r[3] > 40.0
            })
        })
        .cloned()
}

/// The topmost window at a point of the screen, whoever's it is. The pointer
/// goes through DriVon's own drawings, so they do not count.
pub fn window_at(px: f64, py: f64) -> Option<Win> {
    let x = desktop::x()?;
    let me = std::process::id();
    x.windows()
        .into_iter()
        .filter(|w| w.shown && w.contains(px, py))
        .find(|w| w.managed || w.pid != me || x.takes_clicks(w, px, py))
}

fn windows_of(a: TargetBinding) -> Vec<Win> {
    app_windows()
        .into_iter()
        .filter(|w| w.pid == a.pid && start_time(w.pid) == Some(a.start_time))
        .collect()
}

/// A running app that `asked` names, also when it is minimized.
fn running(asked: &str) -> Option<(App, Win)> {
    let mut best: Option<(u32, Win)> = None;
    for w in app_windows() {
        let entry = apps::of_window(&w).map_or(0, |e| {
            let any = apps::means_terminal(asked) && e.emulator;
            if any { 100 } else { e.score(asked) }
        });
        // The program's own names too: people say "chrome" and "gimp".
        let class = desktop::x().map(|x| x.class(w.id).1).unwrap_or_default();
        let own = app_score(&class, asked).max(
            proc::names(w.pid)
                .iter()
                .map(|n| app_score(n, asked))
                .max()
                .unwrap_or(0),
        );
        let score = entry.max(own);
        if score > best.as_ref().map_or(0, |b| b.0) {
            best = Some((score, w));
        }
    }
    let (_, w) = best?;
    Some((app_of(&w)?, w))
}

/// Open a link in the browser that was `asked` for, else in the one in use,
/// else in the user's default. Returns which one it is.
fn open_link(link: &str, asked: Option<&str>, used: Option<Entry>) -> Result<Option<String>, String> {
    let named = match asked {
        Some(name) => Some(apps::find(name).filter(|e| e.browser).ok_or("open_not_found")?),
        None => used,
    };
    match named {
        Some(e) => apps::open_in(&e.id, link).map(|()| Some(e.id)),
        None => apps::open_uri(link).map(|()| apps::opener("https")),
    }
}

/// Wait for the window something just opened, and say whose it is.
fn opened_window(before: &[u32], fits: &dyn Fn(&Win) -> bool) -> Option<Win> {
    let start = Instant::now();
    let halt = Halt::begin();
    let mut any: Option<Win> = None;
    // A big app that starts cold needs its time, on a slow computer a lot of it.
    while start.elapsed() < Duration::from_secs(30) && !halt.stopped() {
        any = None;
        for w in app_windows().into_iter().filter(|w| w.shown) {
            let new = !before.contains(&w.id);
            if fits(&w) {
                return Some(w);
            }
            if any.is_none() && new {
                any = Some(w);
            }
        }
        // A new window of some other name: a launcher, or a splash screen.
        if any.is_some() && start.elapsed() > Duration::from_millis(2500) {
            return any;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    any
}

/// Is the page in this browser window still an empty area of one colour? The
/// tabs, the address, the bookmarks and a notice above it and the "Waiting for …"
/// below it don't count, and neither does what the browser shows over the page
/// at the right, such as "Restore pages?" after it was ended the hard way.
fn blank_page(x: &X11, id: u32) -> Option<bool> {
    const TOP: i32 = 230;
    const BOTTOM: i32 = 48;
    const SIDE: i32 = 24;
    const BUBBLE: i32 = 460;
    let w = x.windows().into_iter().find(|w| w.id == id && w.shown)?;
    let l = x.layers().into_iter().find(|l| l.id == w.frame)?;
    let [left, top, width, height] = w.visible_rect().map(|v| v as i32);
    let right = if width > 2 * BUBBLE { BUBBLE } else { SIDE };
    let part = [
        left - l.rect[0] + SIDE,
        top - l.rect[1] + TOP,
        width - SIDE - right,
        height - TOP - BOTTOM,
    ];
    if part[2] < 100 || part[3] < 100 {
        return None;
    }
    Some(one_colour(&x.window_image(&l, part).ok()?.data))
}

fn one_colour(bgra: &[u8]) -> bool {
    let (dots, _) = bgra.as_chunks::<4>();
    dots.iter().filter(|d| d[..3] != dots[0][..3]).nth(200).is_none()
}

/// A browser's window is there long before its page, and keys pressed until
/// then are lost. `was` is the window's title before the link was opened, if it
/// had been there already.
fn page_loaded(id: u32, was: Option<String>) {
    let Ok(x) = X11::connect() else { return };
    let _ = x.redirect_all();
    let (start, halt) = (Instant::now(), Halt::begin());
    let (mut title, mut changed) = (was.clone().unwrap_or_else(|| x.title(id)), start);
    // The title goes from the old page's, if any, to a stand-in, to the new page's.
    let mut left = if was.is_some() { 2 } else { 1 };
    let mut calm = 0;
    while calm < 3 && start.elapsed() < Duration::from_secs(8) && !halt.stopped() {
        std::thread::sleep(Duration::from_millis(100));
        let now = x.title(id);
        if now != title {
            // A window that is still starting has no title at all.
            left -= i32::from(left > 0 && !title.is_empty());
            (title, changed, calm) = (now, Instant::now(), 0);
        }
        // Until the title changes, this may still be the page from before.
        let old = was.as_ref() == Some(&title) && left == 2 && start.elapsed() < Duration::from_millis(2500);
        let there = match blank_page(&x, id) {
            _ if old => false,
            Some(false) => true,
            // A page can be empty, or nearly so.
            _ => {
                left == 0 && changed.elapsed() > Duration::from_millis(1500)
                    || left == 1 && changed.elapsed() > Duration::from_secs(3)
            }
        };
        calm = if there { calm + 1 } else { 0 };
    }
}

/// On Wayland no program sees the windows. AT-SPI knows the active one.
mod wayland {
    use super::*;

    static AX: Mutex<Option<Atspi>> = Mutex::new(None);

    fn active() -> Option<u32> {
        let mut ax = AX.lock().unwrap_or_else(|e| e.into_inner());
        if ax.is_none() {
            *ax = Atspi::new().map_err(|e| eprintln!("the app in front: {e}")).ok();
        }
        ax.as_mut()?.active_pid().map(|p| p.0)
    }

    pub fn frontmost() -> Option<App> {
        // While DriVon's own window has the keyboard: the one before it.
        static LAST: Mutex<Option<u32>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pid) = active() {
            *last = Some(pid);
        }
        let pid = (*last)?;
        app(pid, apps::of_process(pid), proc::program(pid)?)
    }

    /// The newest process of an app.
    pub fn process(e: &Entry) -> Option<u32> {
        std::fs::read_dir("/proc")
            .ok()?
            .filter_map(|d| d.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|p| *p != std::process::id())
            .filter(|p| apps::of_process(*p).is_some_and(|o| o.id == e.id))
            .max_by_key(|p| start_time(*p))
    }

    /// Wait until what was opened is in front.
    pub fn opened(was: Option<u32>, id: Option<&str>) -> Option<App> {
        let (start, halt) = (Instant::now(), Halt::begin());
        while start.elapsed() < Duration::from_secs(10) && !halt.stopped() {
            if let Some(pid) = active() {
                let fits = id.is_some_and(|id| apps::of_process(pid).is_some_and(|e| e.id == id));
                if fits || (Some(pid) != was && start.elapsed() > Duration::from_secs(2)) {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        frontmost()
    }
}

impl Pc {
    fn open_wayland(&self, what: &Target) -> Result<Opened, String> {
        let was = wayland::frontmost().map(|a| a.binding.pid);
        let id = match what {
            Target::Url(u, asked) => open_link(u, asked.as_deref(), None)?,
            Target::Mail(m) => {
                apps::open_uri(m)?;
                apps::opener("mailto")
            }
            Target::Folder(f) => {
                apps::open_uri(&apps::folder(f)?)?;
                apps::opener("inode/directory")
            }
            // Starting an app again is how it comes to the front here.
            Target::App(asked) => {
                let e = apps::find(asked).ok_or("open_not_found")?;
                apps::launch(&e.id)?;
                Some(e.id)
            }
        };
        Ok(Opened {
            kind: what.kind(),
            app: wayland::opened(was, id.as_deref()),
        })
    }

    fn open_x11(&self, x: &X11, what: &Target, front: bool) -> Result<Opened, String> {
        let was = front_window();
        let before: Vec<u32> = app_windows().iter().map(|w| w.id).collect();
        let by = |id: Option<String>| move |w: &Win| id.is_some() && apps::of_window(w).map(|e| e.id) == id;
        let titles: Vec<String> = before.iter().map(|w| x.title(*w)).collect();
        let is_new = |w: &Win| !before.contains(&w.id);
        let win = match what {
            Target::Url(u, asked) => {
                // The browser the user is in, not the one set up for links.
                let used = app_windows().iter().filter_map(apps::of_window).find(|e| e.browser);
                let id = open_link(u, asked.as_deref(), used)?;
                // Chrome installs two entries, and its window may be the other's.
                let exe = id
                    .as_ref()
                    .and_then(|id| apps::by_id(id))
                    .map(|e| e.exe)
                    .unwrap_or_default();
                opened_window(&before, &|w| {
                    apps::of_window(w).is_some_and(|e| Some(&e.id) == id.as_ref() || !exe.is_empty() && e.exe == exe)
                })
            }
            Target::Mail(m) => {
                apps::open_uri(m)?;
                let mail = by(apps::opener("mailto"));
                opened_window(&before, &|w| is_new(w) && mail(w))
            }
            Target::Folder(f) => {
                apps::open_uri(&apps::folder(f)?)?;
                let files = by(apps::opener("inode/directory"));
                opened_window(&before, &|w| is_new(w) && files(w))
            }
            Target::App(asked) => {
                // "new terminal": one more, not the one that is there.
                let (asked, more) = match asked.to_lowercase().strip_prefix("new ") {
                    Some(name) => (name.to_string(), true),
                    None => (asked.clone(), false),
                };
                let asked = asked.as_str();
                let known = apps::find(asked);
                let shell = apps::means_terminal(asked);
                // "Writer" is not the "WordPad" that runs, if Writer is installed.
                let runs = running(asked).filter(|(_, w)| {
                    known.as_ref().is_none_or(|k| {
                        apps::of_window(w)
                            .is_none_or(|e| e.id == k.id || shell && e.emulator || e.score(asked) >= k.score(asked))
                    })
                });
                let runs = runs.filter(|_| !more);
                if let Some((_, w)) = runs {
                    if !w.shown && !front {
                        // A minimized window has no picture and takes no input:
                        // up with it, then back to where the user was.
                        x.activate(w.id);
                        if let Some(b) = &was {
                            x.activate(b.id);
                        }
                    }
                    Some(w)
                } else {
                    let e = known.ok_or("open_not_found")?;
                    apps::launch(&e.id)?;
                    let own = by(Some(e.id.clone()));
                    opened_window(&before, &|w| {
                        own(w) || is_new(w) && app_of(w).is_some_and(|a| app_score(&a.name, &e.name) >= 80)
                    })
                }
            }
        };
        if let Some(w) = &win {
            if front {
                // Keys that follow go to the window in front, so be sure of it.
                let start = Instant::now();
                while start.elapsed() < Duration::from_secs(2) && x.active() != Some(w.id) {
                    // One of its own dialogs may have come first.
                    if front_window().is_some_and(|f| f.pid == w.pid && f.id != w.id && is_new(&f)) {
                        break;
                    }
                    x.activate(w.id);
                }
                let now = front_window();
                if was.is_some() && now == was && now.as_ref().map(|n| n.pid) != Some(w.pid) {
                    // Typing now would go into the app that is still there.
                    return Err("open_not_in_front".into());
                }
            } else {
                x.raise(w.id);
            }
            if matches!(what, Target::Url(..)) {
                page_loaded(w.id, before.iter().position(|b| *b == w.id).map(|i| titles[i].clone()));
            }
        } else if front && was.is_some() && front_window() == was {
            // Nothing came. What is typed next is not for the app still there.
            return Err("open_not_in_front".into());
        }
        Ok(Opened {
            kind: what.kind(),
            app: win.as_ref().and_then(app_of),
        })
    }
}

impl Platform for Pc {
    fn capture(&self, target: Option<TargetBinding>) -> Result<Box<dyn Capture>, String> {
        let covers = passwords::watch();
        Ok(if x11() {
            Box::new(X11Capture::new(target, covers)?)
        } else {
            Box::new(WaylandCapture::new(target, covers)?)
        })
    }

    fn accessibility(&self, _background: bool) -> Result<Box<dyn Accessibility>, String> {
        Ok(Box::new(Atspi::new()?))
    }

    fn input(&self) -> Result<Box<dyn Input>, String> {
        Ok(if x11() {
            Box::new(XTest::new()?)
        } else {
            Box::new(WaylandInput::default())
        })
    }

    fn points(&self) -> Result<Box<dyn Points>, String> {
        Ok(Box::new(LinuxPoints::new()?))
    }

    fn start_time(&self, pid: u32) -> Option<u64> {
        start_time(pid)
    }

    fn frontmost(&self) -> Option<App> {
        if x11() {
            front_window().as_ref().and_then(app_of)
        } else {
            wayland::frontmost()
        }
    }

    fn owner_at(&self, x: f64, y: f64) -> Option<App> {
        if x11() {
            app_of(&window_at(x, y)?)
        } else {
            wayland::frontmost()
        }
    }

    fn find_app(&self, name: &str) -> Option<App> {
        if x11() {
            return running(name).map(|(a, _)| a);
        }
        let e = apps::find(name)?;
        let pid = wayland::process(&e)?;
        app(pid, Some(e), String::new())
    }

    fn activate(&self, a: TargetBinding) -> bool {
        if x11() {
            return match (desktop::x(), windows_of(a).first()) {
                (Some(x), Some(w)) => x.activate(w.id),
                _ => false,
            };
        }
        if wayland::frontmost().is_some_and(|f| f.binding == a) {
            return true;
        }
        // An app that is started again shows the window it has.
        apps::of_process(a.pid).is_some_and(|e| {
            apps::launch(&e.id).is_ok() && wayland::opened(None, Some(&e.id)).is_some_and(|f| f.binding == a)
        })
    }

    fn hand_over(&self) -> Result<(), String> {
        let Some(x) = desktop::x() else { return Ok(()) };
        let me = std::process::id();
        let ours = || x.active().is_some_and(|a| x.pid(a) == me);
        if !ours() {
            return Ok(());
        }
        let close = Ui::Page("popover".into(), serde_json::json!({"do": "close"}));
        let _ = self.ui.send_event(close);
        if let Some(w) = front_window().filter(|_| x11()) {
            x.activate(w.id);
        }
        let start = Instant::now();
        while ours() {
            if start.elapsed() > Duration::from_secs(1) {
                return Err("off_target_app: DriVon's own window has the keyboard".into());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Ok(())
    }

    fn pointer(&self) -> (f64, f64) {
        desktop::pointer()
    }

    fn open(&self, what: &Target, front: bool) -> Result<Opened, String> {
        match desktop::x() {
            Some(x) if x11() => self.open_x11(x, what, front),
            _ => self.open_wayland(what),
        }
    }

    fn halt(&self) {
        HALTS.fetch_add(1, Ordering::SeqCst);
    }

    fn capture_can_rest(&self) -> bool {
        x11()
    }

    fn settle(&self) {
        // A connection of its own: an answer to a ping comes as an event.
        static OWN: Mutex<Option<X11>> = Mutex::new(None);
        let start = Instant::now();
        if !x11() {
            std::thread::sleep(Duration::from_millis(250));
            return;
        }
        let mut own = OWN.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            *own = X11::connect().ok();
        }
        let Some(x) = own.as_ref() else { return };
        let (mut last, mut calm) = (None, 0);
        while calm < 3 && start.elapsed() < Duration::from_millis(2500) {
            std::thread::sleep(Duration::from_millis(40));
            // An app that is busy opening a dialog does not answer.
            let front = x.active();
            let answers = front.is_none_or(|w| x.ping(w, Duration::from_millis(500)));
            calm = if answers && front == last { calm + 1 } else { 0 };
            last = front;
        }
    }

    fn copy_png(&self, png: &[u8]) -> Result<(), String> {
        self.ui
            .send_event(Ui::CopyPng(png.to_vec()))
            .map_err(|_| "copy_failed".into())
    }

    fn windows_of(&self, a: TargetBinding) -> Vec<[f64; 4]> {
        windows_of(a)
            .into_iter()
            .filter(|w| w.shown)
            .map(|w| w.visible_rect())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_page_has_one_colour() {
        let mut page = [250, 250, 250, 255].repeat(10_000);
        assert!(one_colour(&page));
        assert!(one_colour(&[]));
        // A cursor or a spinner is no page yet; a line of text is.
        page[4000..4400].fill(0);
        assert!(one_colour(&page));
        page[4000..6000].fill(0);
        assert!(!one_colour(&page));
    }
}
