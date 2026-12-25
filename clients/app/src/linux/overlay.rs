//! The overlay's windows. Each surface of the scene is a see-through X window
//! that no window manager handles and that never takes the focus; the pointer
//! goes through all but the buttons.

use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::sync::LazyLock;
use std::sync::mpsc::Sender;
use std::time::Duration;

use freefall_linux::x11::X11;
use tiny_skia::Pixmap;
use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::Event;
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClipOrdering, ColormapAlloc, ConfigureWindowAux, ConnectionExt as _,
    CreateGCAux, CreateWindowAux, EventMask, ImageFormat, PropMode, Rectangle, StackMode, VisualClass, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

use super::desktop;
use super::wake::{Sleeper, pair};
use crate::clock;
use crate::overlay::geom::{Rect, pt};
use crate::overlay::scene::{Hit, Key, Scene, Surface};
use crate::session::Overlay;

/// A pixel at least this solid is drawn where nothing can be see-through.
const SOLID: u8 = 110;

/// What all windows here share.
struct Screen {
    x: X11,
    visual: u32,
    colormap: u32,
    gc: u32,
    hand: u32,
    /// See-through windows work: a compositor runs.
    blends: bool,
}

impl Screen {
    fn open() -> Result<Screen, String> {
        let x = X11::connect()?;
        let e = |e: &dyn std::fmt::Display| format!("overlay: {e}");
        let root = &x.conn.setup().roots[x.screen];
        let visual = root
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| &d.visuals)
            .find(|v| v.class == VisualClass::TRUE_COLOR && v.red_mask == 0xff_0000 && v.blue_mask == 0xff)
            .ok_or("overlay: this screen has no colors with transparency")?
            .visual_id;
        let id = || x.conn.generate_id().map_err(|why| e(&why));
        let (colormap, gc, pixmap, font, hand) = (id()?, id()?, id()?, id()?, id()?);
        x.conn
            .create_colormap(ColormapAlloc::NONE, colormap, x.root, visual)
            .map_err(|why| e(&why))?;
        // A drawing context belongs to a depth: make it on a pixmap of 32.
        x.conn.create_pixmap(32, pixmap, x.root, 1, 1).map_err(|why| e(&why))?;
        x.conn
            .create_gc(gc, pixmap, &CreateGCAux::new().graphics_exposures(0))
            .map_err(|why| e(&why))?;
        let _ = x.conn.free_pixmap(pixmap);
        // The hand of the core cursor font, which every server has.
        let _ = x.conn.open_font(font, b"cursor");
        let _ = x
            .conn
            .create_glyph_cursor(hand, font, font, 60, 61, 0, 0, 0, 0xffff, 0xffff, 0xffff);
        let _ = x.conn.shape_query_version();
        let blends = x.composited();
        Ok(Screen {
            visual,
            colormap,
            gc,
            hand,
            blends,
            x,
        })
    }
}

struct Window {
    id: u32,
    interactive: Option<bool>,
    /// The parts that take clicks, once set. None: all of it.
    takes: Option<Option<Vec<[i32; 4]>>>,
    shown: bool,
    in_pictures: bool,
    pointing: bool,
    /// Position and size in pixels.
    at: [i32; 4],
    hits: Vec<(Rect, Hit)>,
}

impl Window {
    fn new(s: &Screen) -> Option<Window> {
        let c = &s.x.conn;
        let id = c.generate_id().ok()?;
        let how = CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(0)
            .border_pixel(0)
            .colormap(s.colormap)
            .event_mask(EventMask::BUTTON_RELEASE | EventMask::BUTTON_PRESS);
        c.create_window(
            32,
            id,
            s.x.root,
            -10,
            -10,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            s.visual,
            &how,
        )
        .ok()?;
        let a = &s.x.atoms;
        let set = |p: u32, kind: AtomEnum, v: &[u8]| c.change_property8(PropMode::REPLACE, id, p, kind, v);
        set(AtomEnum::WM_NAME.into(), AtomEnum::STRING, b"DriVon overlay").ok()?;
        set(AtomEnum::WM_CLASS.into(), AtomEnum::STRING, b"drivon-overlay\0DriVon\0").ok()?;
        c.change_property32(
            PropMode::REPLACE,
            id,
            a._NET_WM_PID,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )
        .ok()?;
        // A compositor draws no shadow and no fade for this kind.
        c.change_property32(
            PropMode::REPLACE,
            id,
            a._NET_WM_WINDOW_TYPE,
            AtomEnum::ATOM,
            &[a._NET_WM_WINDOW_TYPE_NOTIFICATION],
        )
        .ok()?;
        Some(Window {
            id,
            interactive: None,
            takes: None,
            shown: false,
            in_pictures: false,
            pointing: false,
            at: [-10, -10, 1, 1],
            hits: vec![],
        })
    }

    fn show(&mut self, scr: &Screen, s: &Surface, in_pictures: bool) {
        let c = &scr.x.conn;
        // For tests that take pictures of the screen, as for the app's windows.
        static PICTURED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("DRIVON_SHOW_IN_CAPTURES").is_some());
        let in_pictures = in_pictures || *PICTURED;
        if self.in_pictures != in_pictures {
            // The model must not read the app's own words as the screen's: the
            // capture leaves out DriVon's windows without this mark.
            let mark = scr.x.atoms._DRIVON_SHOWN;
            let _ = if in_pictures {
                c.change_property32(PropMode::REPLACE, self.id, mark, AtomEnum::CARDINAL, &[1])
            } else {
                c.delete_property(self.id, mark)
            };
            self.in_pictures = in_pictures;
        }
        // The label at the arrow takes clicks on its Stop button alone: the rest
        // of it lies over the very thing DriVon is about to click.
        let takes = match s.interactive {
            false => Some(vec![]),
            true if s.key == Key::Buddy => Some(s.hits.iter().map(|h| within(h.0, s.rect)).collect()),
            true => None,
        };
        if self.takes.as_ref() != Some(&takes) {
            let (set, input) = (shape::SO::SET, shape::SK::INPUT);
            let _ = match &takes {
                None => c.shape_mask(set, input, self.id, 0, 0, x11rb::NONE),
                Some(parts) => {
                    let parts: Vec<Rectangle> = parts
                        .iter()
                        .map(|p| Rectangle {
                            x: p[0] as i16,
                            y: p[1] as i16,
                            width: p[2] as u16,
                            height: p[3] as u16,
                        })
                        .collect();
                    c.shape_rectangles(set, input, ClipOrdering::UNSORTED, self.id, 0, 0, &parts)
                }
            };
            self.takes = Some(takes);
        }
        self.interactive = Some(s.interactive);
        let (x, y) = (s.rect.x.round() as i32, s.rect.y.round() as i32);
        let (w, h) = s
            .pixels
            .as_ref()
            .map_or((self.at[2], self.at[3]), |p| (p.width() as i32, p.height() as i32));
        if self.at != [x, y, w, h] {
            let to = ConfigureWindowAux::new()
                .x(x)
                .y(y)
                .width(w.max(1) as u32)
                .height(h.max(1) as u32);
            let _ = c.configure_window(self.id, &to);
            self.at = [x, y, w, h];
        }
        if let Some(p) = &s.pixels {
            put(scr, self.id, p);
        }
        if !self.shown {
            let _ = c.map_window(self.id);
            let _ = c.configure_window(self.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            self.shown = true;
        }
        self.hits = s.hits.clone();
    }

    fn hide(&mut self, s: &Screen) {
        if self.shown {
            let _ = s.x.conn.unmap_window(self.id);
            self.shown = false;
        }
    }

    fn hit(&self, x: f64, y: f64) -> Option<&Hit> {
        self.hits.iter().find(|(r, _)| r.contains(pt(x, y))).map(|h| &h.1)
    }

    /// A hand over what can be clicked.
    fn point(&mut self, s: &Screen, x: f64, y: f64) {
        let on = self.shown && self.interactive == Some(true) && self.hit(x, y).is_some();
        if on != self.pointing {
            let cursor = if on { s.hand } else { x11rb::NONE };
            let _ =
                s.x.conn
                    .change_window_attributes(self.id, &ChangeWindowAttributesAux::new().cursor(cursor));
            self.pointing = on;
        }
    }
}

/// A part of the screen as a part of the window at `window`.
fn within(part: Rect, window: Rect) -> [i32; 4] {
    let at = |a: f64, b: f64| (a - b).floor() as i32;
    [
        at(part.x, window.x),
        at(part.y, window.y),
        part.w.ceil() as i32,
        part.h.ceil() as i32,
    ]
}

/// The parts of a picture that are drawn where nothing can be see-through,
/// a row at a time.
fn solid(p: &Pixmap) -> Vec<Rectangle> {
    let w = p.width() as usize;
    let mut out = vec![];
    for (y, row) in p.data().chunks_exact(w * 4).enumerate() {
        let mut start = None;
        for x in 0..=w {
            let on = x < w && row[x * 4 + 3] >= SOLID;
            match (on, start) {
                (true, None) => start = Some(x),
                (false, Some(s)) => {
                    out.push(Rectangle {
                        x: s as i16,
                        y: y as i16,
                        width: (x - s) as u16,
                        height: 1,
                    });
                    start = None;
                }
                _ => {}
            }
        }
    }
    out
}

/// The picture becomes the window's background: the server draws it again
/// whenever it has to, without asking.
fn put(s: &Screen, window: u32, p: &Pixmap) {
    let c = &s.x.conn;
    let (w, h) = (p.width() as usize, p.height() as usize);
    let Ok(pixmap) = c.generate_id() else { return };
    let mut data = Vec::with_capacity(p.data().len());
    for i in p.data().as_chunks::<4>().0 {
        data.extend_from_slice(&[i[2], i[1], i[0], i[3]]);
    }
    let _ = c.create_pixmap(32, pixmap, window, w as u16, h as u16);
    // A request has a largest size: send as many rows as fit.
    let rows = ((c.maximum_request_bytes().min(1 << 20) - 64) / (w * 4)).max(1);
    for (i, part) in data.chunks(rows * w * 4).enumerate() {
        let _ = c.put_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            s.gc,
            w as u16,
            (part.len() / (w * 4)) as u16,
            0,
            (i * rows) as i16,
            0,
            32,
            part,
        );
    }
    if s.blends {
        let _ = c.shape_mask(shape::SO::SET, shape::SK::BOUNDING, window, 0, 0, x11rb::NONE);
    } else {
        let _ = c.shape_rectangles(
            shape::SO::SET,
            shape::SK::BOUNDING,
            ClipOrdering::YX_BANDED,
            window,
            0,
            0,
            &solid(p),
        );
    }
    let _ = c.change_window_attributes(window, &ChangeWindowAttributesAux::new().background_pixmap(pixmap));
    let _ = c.clear_area(false, window, 0, 0, 0, 0);
    let _ = c.free_pixmap(pixmap); // the window keeps it for as long as it needs it
}

/// Show `scene` on a thread of its own. Clicks on its buttons go to `hits`.
pub fn start(mut scene: Scene, hits: Sender<Hit>) -> Result<Overlay, String> {
    let (wake, sleeper) = pair().map_err(|e| format!("overlay: {e}"))?;
    let screen = Screen::open()?;
    scene.displays = desktop::displays();
    scene.dark = desktop::dark();
    let (x, y) = desktop::pointer();
    scene.buddy.tip = pt(x + 24.0, y + 20.0);
    let overlay = Overlay::new(scene, move || wake.set());
    let shared = overlay.clone();
    std::thread::Builder::new()
        .name("overlay".into())
        .spawn(move || run(&shared, screen, sleeper, hits))
        .map_err(|e| format!("overlay: {e}"))?;
    Ok(overlay)
}

/// Menus and new windows may come above these: put them back on top, in the
/// order they have among each other.
fn keep_on_top(s: &Screen, order: &[u32]) {
    let c = &s.x.conn;
    let Some(tree) = c.query_tree(s.x.root).ok().and_then(|c| c.reply().ok()) else {
        return;
    };
    if !order.is_empty() && !tree.children.ends_with(order) {
        for w in order {
            let _ = c.configure_window(*w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        }
    }
}

fn run(overlay: &Overlay, mut screen: Screen, mut sleeper: Sleeper, hits: Sender<Hit>) {
    let mut windows: HashMap<Key, Window> = HashMap::new();
    let mut order: Vec<u32> = vec![];
    let (mut seen, mut due, mut looked, mut topped) = ((f64::NAN, 0.0), 0.0, 0.0, 0.0);
    let mut woken = true;
    let fd = screen.x.conn.stream().as_raw_fd();
    loop {
        loop {
            match screen.x.conn.poll_for_event() {
                Ok(Some(Event::ButtonRelease(b))) if b.detail == 1 => {
                    let hit = windows
                        .values()
                        .find(|w| w.id == b.event)
                        .and_then(|w| w.hit(f64::from(b.root_x), f64::from(b.root_y)));
                    if let Some(h) = hit {
                        let _ = hits.send(h.clone());
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => return eprintln!("overlay: {e}"),
            }
        }
        let now = clock::now();
        let pointer = desktop::pointer();
        let mut moving = false;
        if now - looked > 2.0 {
            looked = now;
            let (screens, dark) = (desktop::displays(), desktop::dark());
            let blends = screen.x.composited();
            let mut s = overlay.lock();
            if s.displays != screens || s.dark != dark || screen.blends != blends {
                s.displays = screens;
                s.dark = dark;
                s.dirty = true;
                screen.blends = blends;
                woken = true;
            }
        }
        if woken || pointer != seen || now >= due {
            seen = pointer;
            let (surfaces, still, next, share) = {
                let mut s = overlay.lock();
                s.pointer = pt(pointer.0, pointer.1);
                let (out, moving) = s.frame(now);
                (out, moving, s.next_change(now), s.share_ink)
            };
            moving = still;
            due = now + next;
            windows.retain(|k, w| {
                let keep = surfaces.iter().any(|s| s.key == *k);
                if !keep {
                    w.hide(&screen);
                    if matches!(k, Key::Card(_)) {
                        let _ = screen.x.conn.destroy_window(w.id);
                    }
                }
                keep || !matches!(k, Key::Card(_))
            });
            for s in &surfaces {
                if !windows.contains_key(&s.key)
                    && let Some(w) = Window::new(&screen)
                {
                    windows.insert(s.key, w);
                }
                if let Some(w) = windows.get_mut(&s.key) {
                    w.show(&screen, s, share && s.key == Key::Ink);
                }
            }
            for w in windows.values_mut() {
                w.point(&screen, pointer.0, pointer.1);
            }
            order.clear();
            order.extend(surfaces.iter().filter_map(|s| windows.get(&s.key)).map(|w| w.id));
        }
        if now - topped > 0.3 {
            topped = now;
            keep_on_top(&screen, &order);
        }
        let _ = screen.x.conn.flush();
        // 60 pictures a second while something moves, else a look at the
        // pointer 30 times a second.
        let wait = if moving {
            due = 0.0;
            Duration::from_millis(16).saturating_sub(Duration::from_secs_f64((clock::now() - now).max(0.0)))
        } else {
            Duration::from_millis(33)
        };
        woken = sleeper.wait(fd, Some(wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_compositor_only_solid_parts_are_drawn() {
        let mut p = Pixmap::new(4, 2).unwrap();
        for x in [1, 2] {
            p.pixels_mut()[x] = tiny_skia::PremultipliedColorU8::from_rgba(9, 9, 9, 255).unwrap();
        }
        p.pixels_mut()[4] = tiny_skia::PremultipliedColorU8::from_rgba(9, 9, 9, 20).unwrap();
        let r = solid(&p);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].x, r[0].y, r[0].width, r[0].height), (1, 0, 2, 1));
    }
}
