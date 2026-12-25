//! One X connection with what every part asks of it: the windows and whose
//! they are, the screens, the pointer, pictures of windows, and the requests
//! a window manager takes.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use freefall_client_core::privacy::{ProcessProbe, TargetBinding, WindowInfo};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::shape::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, EventMask,
    ImageFormat, ImageOrder, InputFocus, MapState, PropMode, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use crate::frame::{Bgra, PixelFormat, from_rows, x11_stride};
use crate::proc::ProcProbe;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        _NET_CLIENT_LIST_STACKING,
        _NET_CLIENT_LIST,
        _NET_ACTIVE_WINDOW,
        _NET_RESTACK_WINDOW,
        _NET_WORKAREA,
        _NET_CURRENT_DESKTOP,
        _NET_WM_DESKTOP,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_PING,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _GTK_FRAME_EXTENTS,
        _XROOTPMAP_ID,
        WM_PROTOCOLS,
        UTF8_STRING,
        _DRIVON_SHOWN,
    }
}

pub fn e<E: std::fmt::Display>(err: E) -> String {
    format!("x11: {err}")
}

/// A window an app put on the screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Win {
    /// The app's own window.
    pub id: Window,
    /// Its ancestor right under the root: the window manager's frame, or itself.
    pub frame: Window,
    pub pid: u32,
    /// The app's own window on the screen: `[x, y, width, height]`.
    pub rect: [i32; 4],
    /// The shadow an app draws around itself, inside `rect`: left, right,
    /// top, bottom.
    pub shadow: [i32; 4],
    /// It can be seen (not minimized, not on another workspace).
    pub shown: bool,
    /// The window manager lists it: an app's window, not a menu or a tooltip.
    pub managed: bool,
    /// A panel, a dock or the desktop itself.
    pub shell: bool,
}

impl Win {
    /// The rect without the shadow.
    pub fn visible_rect(&self) -> [f64; 4] {
        let [l, r, t, b] = self.shadow;
        [
            self.rect[0] + l,
            self.rect[1] + t,
            (self.rect[2] - l - r).max(0),
            (self.rect[3] - t - b).max(0),
        ]
        .map(f64::from)
    }
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let r = self.visible_rect();
        x >= r[0] && y >= r[1] && x < r[0] + r[2] && y < r[1] + r[3]
    }
}

/// A child of the root as it lies on the screen, for rebuilding a picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub id: Window,
    pub pid: u32,
    /// With its border.
    pub rect: [i32; 4],
    pub depth: u8,
    pub visual: u32,
    /// Set on DriVon's own windows that a picture may show.
    pub marked: bool,
}

pub struct X11 {
    pub conn: RustConnection,
    pub screen: usize,
    pub root: Window,
    pub atoms: Atoms,
    res: bool,
}

impl X11 {
    pub fn connect() -> Result<X11, String> {
        let (conn, screen) = RustConnection::connect(None).map_err(e)?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn).map_err(e)?.reply().map_err(e)?;
        let res = conn
            .extension_information(x11rb::protocol::res::X11_EXTENSION_NAME)
            .ok()
            .flatten()
            .is_some()
            && conn.res_query_version(1, 2).ok().and_then(|c| c.reply().ok()).is_some();
        Ok(X11 {
            conn,
            screen,
            root,
            atoms,
            res,
        })
    }

    pub fn prop32(&self, w: Window, prop: u32, kind: impl Into<u32>, max: u32) -> Vec<u32> {
        self.conn
            .get_property(false, w, prop, kind.into(), 0, max)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|v| v.collect()))
            .unwrap_or_default()
    }

    fn bytes(&self, w: Window, prop: u32) -> Vec<u8> {
        self.conn
            .get_property(false, w, prop, AtomEnum::ANY, 0, 1024)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.value)
            .unwrap_or_default()
    }

    /// The process behind a window. The X server knows it for programs on this
    /// computer; what a window says about itself can be a sandbox's own number.
    pub fn pid(&self, w: Window) -> u32 {
        let known = || {
            let spec = ClientIdSpec {
                client: w,
                mask: ClientIdMask::LOCAL_CLIENT_PID,
            };
            let r = self.conn.res_query_client_ids(&[spec]).ok()?.reply().ok()?;
            r.ids.first()?.value.first().copied().filter(|p| *p != 0)
        };
        self.res
            .then(known)
            .flatten()
            .or_else(|| {
                self.prop32(w, self.atoms._NET_WM_PID, AtomEnum::CARDINAL, 1)
                    .first()
                    .copied()
            })
            .unwrap_or(0)
    }

    /// The child of the root that holds `w`.
    pub fn frame_of(&self, mut w: Window) -> Option<Window> {
        for _ in 0..32 {
            let tree = self.conn.query_tree(w).ok()?.reply().ok()?;
            if tree.parent == self.root || tree.parent == x11rb::NONE {
                return Some(w);
            }
            w = tree.parent;
        }
        None
    }

    fn describe(&self, id: Window, managed: bool) -> Option<Win> {
        let c = &self.conn;
        // Asked together, answered together.
        let attrs = c.get_window_attributes(id).ok()?;
        let geo = c.get_geometry(id).ok()?;
        let at = c.translate_coordinates(id, self.root, 0, 0).ok()?;
        let state = c
            .get_property(false, id, self.atoms._NET_WM_STATE, AtomEnum::ATOM, 0, 64)
            .ok()?;
        let kind = c
            .get_property(false, id, self.atoms._NET_WM_WINDOW_TYPE, AtomEnum::ATOM, 0, 16)
            .ok()?;
        let shadow = c
            .get_property(false, id, self.atoms._GTK_FRAME_EXTENTS, AtomEnum::CARDINAL, 0, 4)
            .ok()?;
        let (attrs, geo, at) = (attrs.reply().ok()?, geo.reply().ok()?, at.reply().ok()?);
        let state: Vec<u32> = state.reply().ok()?.value32().map(|v| v.collect()).unwrap_or_default();
        let kind: Vec<u32> = kind.reply().ok()?.value32().map(|v| v.collect()).unwrap_or_default();
        let shadow: Vec<i32> = shadow
            .reply()
            .ok()?
            .value32()
            .map(|v| v.map(|n| n as i32).collect())
            .unwrap_or_default();
        let a = &self.atoms;
        Some(Win {
            id,
            frame: self.frame_of(id)?,
            pid: self.pid(id),
            rect: [
                i32::from(at.dst_x),
                i32::from(at.dst_y),
                i32::from(geo.width),
                i32::from(geo.height),
            ],
            shadow: shadow.try_into().unwrap_or_default(),
            shown: attrs.map_state == MapState::VIEWABLE && !state.contains(&a._NET_WM_STATE_HIDDEN),
            managed,
            shell: kind
                .iter()
                .any(|k| [a._NET_WM_WINDOW_TYPE_DOCK, a._NET_WM_WINDOW_TYPE_DESKTOP].contains(k)),
        })
    }

    /// Every app window, topmost first: menus and tooltips, then the windows
    /// the window manager lists. Without a window manager, all of the root's
    /// children.
    pub fn windows(&self) -> Vec<Win> {
        let a = &self.atoms;
        let mut ids = self.prop32(self.root, a._NET_CLIENT_LIST_STACKING, AtomEnum::WINDOW, 4096);
        if ids.is_empty() {
            ids = self.prop32(self.root, a._NET_CLIENT_LIST, AtomEnum::WINDOW, 4096);
        }
        let managed: HashSet<Window> = ids.iter().copied().collect();
        let children = self.children();
        let loose: Vec<_> = children
            .iter()
            .filter(|c| !managed.contains(c))
            .filter_map(|c| Some((*c, self.conn.get_window_attributes(*c).ok()?)))
            .collect();
        for (c, attrs) in loose {
            if attrs
                .reply()
                .is_ok_and(|r| r.map_state == MapState::VIEWABLE && (managed.is_empty() || r.override_redirect))
            {
                ids.push(c);
            }
        }
        let mut out: Vec<Win> = ids
            .into_iter()
            .filter_map(|id| self.describe(id, managed.contains(&id) || managed.is_empty()))
            .filter(|w| w.pid != 0 && w.rect[2] > 1 && w.rect[3] > 1)
            .collect();
        // The real order of the frames on the screen, menus and all.
        let order: HashMap<Window, usize> = children.iter().enumerate().map(|(i, c)| (*c, i)).collect();
        out.sort_by_key(|w| std::cmp::Reverse(order.get(&w.frame).copied().unwrap_or(0)));
        out
    }

    /// The root's children, bottom to top.
    fn children(&self) -> Vec<Window> {
        self.conn
            .query_tree(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|t| t.children)
            .unwrap_or_default()
    }

    /// What lies on the screen, bottom to top.
    pub fn layers(&self) -> Vec<Layer> {
        let c = &self.conn;
        let asked: Vec<_> = self
            .children()
            .into_iter()
            .filter_map(|w| Some((w, c.get_window_attributes(w).ok()?, c.get_geometry(w).ok()?)))
            .collect();
        let seen: Vec<_> = asked
            .into_iter()
            .filter_map(|(w, a, g)| {
                let (a, g) = (a.reply(), g.reply());
                let (a, g) = (a.ok()?, g.ok()?);
                (a.map_state == MapState::VIEWABLE && a.class == x11rb::protocol::xproto::WindowClass::INPUT_OUTPUT)
                    .then_some((w, a, g))
            })
            .collect();
        seen.into_iter()
            .map(|(id, a, g)| {
                let b = i32::from(g.border_width);
                Layer {
                    id,
                    pid: self.pid(id),
                    rect: [
                        i32::from(g.x),
                        i32::from(g.y),
                        i32::from(g.width) + 2 * b,
                        i32::from(g.height) + 2 * b,
                    ],
                    depth: g.depth,
                    visual: a.visual,
                    marked: self.is_marked(id),
                }
            })
            .collect()
    }

    /// Screens from RandR, primary first; the whole screen without RandR.
    pub fn monitors(&self) -> Vec<[f64; 4]> {
        let mut out: Vec<(bool, [f64; 4])> = self
            .conn
            .randr_get_monitors(self.root, true)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| {
                r.monitors
                    .iter()
                    .filter(|m| m.width > 0 && m.height > 0)
                    .map(|m| {
                        (
                            m.primary,
                            [f64::from(m.x), f64::from(m.y), f64::from(m.width), f64::from(m.height)],
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        out.sort_by_key(|(primary, _)| !*primary);
        if out.is_empty() {
            let g = self.conn.get_geometry(self.root).ok().and_then(|c| c.reply().ok());
            let (w, h) = g.map_or((1920, 1080), |g| (g.width, g.height));
            out.push((true, [0.0, 0.0, f64::from(w), f64::from(h)]));
        }
        out.into_iter().map(|(_, r)| r).collect()
    }

    pub fn root_size(&self) -> [i32; 2] {
        self.conn
            .get_geometry(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or([0, 0], |g| [i32::from(g.width), i32::from(g.height)])
    }

    /// The pointer does not go through this window at that point of the screen.
    pub fn takes_clicks(&self, w: &Win, px: f64, py: f64) -> bool {
        let (x, y) = (px as i32 - w.rect[0], py as i32 - w.rect[1]);
        self.conn
            .shape_get_rectangles(w.id, shape::SK::INPUT)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_none_or(|r| {
                r.rectangles.iter().any(|r| {
                    let (dx, dy) = (x - i32::from(r.x), y - i32::from(r.y));
                    (0..i32::from(r.width)).contains(&dx) && (0..i32::from(r.height)).contains(&dy)
                })
            })
    }

    /// Did `show_in_pictures` mark this window?
    pub fn is_marked(&self, w: Window) -> bool {
        !self
            .prop32(w, self.atoms._DRIVON_SHOWN, AtomEnum::CARDINAL, 1)
            .is_empty()
    }

    /// Let captures show this window of DriVon's own.
    pub fn show_in_pictures(&self, w: Window) {
        let mark = self.atoms._DRIVON_SHOWN;
        let _ = self
            .conn
            .change_property32(PropMode::REPLACE, w, mark, AtomEnum::CARDINAL, &[1u32]);
        let _ = self.conn.flush();
    }

    /// The part of the screen panels leave free: `[x, y, width, height]`.
    pub fn work_area(&self) -> Option<[i32; 4]> {
        let v = self.prop32(self.root, self.atoms._NET_WORKAREA, AtomEnum::CARDINAL, 256);
        let desk = self
            .prop32(self.root, self.atoms._NET_CURRENT_DESKTOP, AtomEnum::CARDINAL, 1)
            .first()
            .map_or(0, |d| *d as usize);
        let r = v.chunks_exact(4).nth(desk).or(v.chunks_exact(4).next())?;
        Some([r[0] as i32, r[1] as i32, r[2] as i32, r[3] as i32])
    }

    pub fn pointer(&self) -> (f64, f64) {
        self.conn
            .query_pointer(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map_or((0.0, 0.0), |p| (f64::from(p.root_x), f64::from(p.root_y)))
    }

    /// The window that has the keyboard, as the window manager says.
    pub fn active(&self) -> Option<Window> {
        self.prop32(self.root, self.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 1)
            .first()
            .copied()
            .filter(|w| *w != 0)
    }

    pub fn title(&self, id: Window) -> String {
        let mut t = self.bytes(id, self.atoms._NET_WM_NAME);
        if t.is_empty() {
            t = self.bytes(id, AtomEnum::WM_NAME.into());
        }
        String::from_utf8_lossy(&t).into_owned()
    }

    /// WM_CLASS: the instance and the class of the window's app.
    pub fn class(&self, id: Window) -> (String, String) {
        let v = self.bytes(id, AtomEnum::WM_CLASS.into());
        let mut p = v.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
        (p.next().unwrap_or_default(), p.next().unwrap_or_default())
    }

    fn ask_manager(&self, w: Window, kind: u32, data: [u32; 5]) -> Result<(), String> {
        self.conn
            .send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                ClientMessageEvent::new(32, w, kind, data),
            )
            .map_err(e)?;
        self.conn.flush().map_err(e)
    }

    /// Ask the window manager to bring a window to the front, minimized or on
    /// another workspace too, as a taskbar does.
    pub fn activate(&self, w: Window) -> bool {
        let front = self.active().unwrap_or(0);
        if front == w {
            return true;
        }
        if self
            .ask_manager(w, self.atoms._NET_ACTIVE_WINDOW, [2, 0, front, 0, 0])
            .is_err()
        {
            return false;
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(600) {
            if self.active() == Some(w) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    /// Be sure that the keyboard goes to a window of DriVon's own that is the
    /// active one. Some window managers leave the last step to the window, and
    /// the X server drops it if it comes late. True: it was so already.
    pub fn focus_own(&self, w: Window) -> bool {
        let now = self.conn.get_input_focus().ok().and_then(|c| c.reply().ok());
        // Usually the window itself, or one inside it.
        if now.is_some_and(|f| f.focus == w || self.pid(f.focus) == std::process::id()) {
            return true;
        }
        let _ = self.conn.set_input_focus(InputFocus::PARENT, w, x11rb::CURRENT_TIME);
        let _ = self.conn.flush();
        false
    }

    /// Put a window above the others and leave the keyboard where it is.
    pub fn raise(&self, w: Window) {
        // Detail 0 is "above", source 2 a pager: what a taskbar may ask.
        let _ = self.ask_manager(w, self.atoms._NET_RESTACK_WINDOW, [2, 0, 0, 0, 0]);
        let _ = self
            .conn
            .configure_window(w, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
        let _ = self.conn.flush();
    }

    /// Wait until the app has done all it was sent so far: it answers a ping
    /// after everything before it. False: it did not in time. True at once for
    /// an app that takes no pings.
    pub fn ping(&self, w: Window, wait: Duration) -> bool {
        let a = &self.atoms;
        if !self
            .prop32(w, a.WM_PROTOCOLS, AtomEnum::ATOM, 32)
            .contains(&a._NET_WM_PING)
        {
            return true;
        }
        let _ = self.conn.change_window_attributes(
            self.root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
        );
        // A time of our own tells our answer from the window manager's.
        let mark = std::process::id() ^ 0x5a5a_0000 ^ w;
        let ping = ClientMessageEvent::new(32, w, a.WM_PROTOCOLS, [a._NET_WM_PING, mark, w, 0, 0]);
        let sent = self.conn.send_event(false, w, EventMask::NO_EVENT, ping).is_ok() && self.conn.flush().is_ok();
        let start = Instant::now();
        let mut answered = false;
        while sent && !answered && start.elapsed() < wait {
            match self.conn.poll_for_event() {
                Ok(Some(Event::ClientMessage(m))) if m.window == self.root && m.type_ == a.WM_PROTOCOLS => {
                    answered = m.data.as_data32()[..2] == [a._NET_WM_PING, mark];
                }
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(4)),
                Err(_) => break,
            }
        }
        let _ = self.conn.change_window_attributes(
            self.root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
        );
        let _ = self.conn.flush();
        while let Ok(Some(_)) = self.conn.poll_for_event() {}
        answered
    }

    /// A compositor paints the windows, so see-through ones work.
    pub fn composited(&self) -> bool {
        let name = format!("_NET_WM_CM_S{}", self.screen);
        let owner = || {
            let a = self.conn.intern_atom(false, name.as_bytes()).ok()?.reply().ok()?.atom;
            Some(self.conn.get_selection_owner(a).ok()?.reply().ok()?.owner)
        };
        owner().is_some_and(|o| o != x11rb::NONE)
    }

    fn format(&self, depth: u8, visual: u32) -> Result<(PixelFormat, u8), String> {
        let setup = self.conn.setup();
        let pf = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .ok_or("no pixmap format for the depth")?;
        let v = setup
            .roots
            .iter()
            .flat_map(|s| s.allowed_depths.iter())
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.visual_id == visual)
            .ok_or("unknown visual")?;
        let format = PixelFormat {
            bits_per_pixel: pf.bits_per_pixel,
            red_mask: v.red_mask,
            green_mask: v.green_mask,
            blue_mask: v.blue_mask,
            lsb_first: setup.image_byte_order == ImageOrder::LSB_FIRST,
        };
        Ok((format, pf.scanline_pad))
    }

    /// One rectangle of a window or pixmap.
    pub fn image(&self, drawable: u32, visual: u32, r: [i32; 4]) -> Result<Bgra, String> {
        let (w, h) = (r[2].clamp(1, 32767) as u16, r[3].clamp(1, 32767) as u16);
        let i = self
            .conn
            .get_image(ImageFormat::Z_PIXMAP, drawable, r[0] as i16, r[1] as i16, w, h, !0)
            .map_err(e)?
            .reply()
            .map_err(e)?;
        let visual = if i.visual != x11rb::NONE { i.visual } else { visual };
        let (f, pad) = self.format(i.depth, visual)?;
        let stride = x11_stride(u32::from(w), f.bits_per_pixel, pad);
        from_rows(&i.data, u32::from(w), u32::from(h), stride, f, i.depth == 32)
    }

    /// What a window shows, also where others cover it. Works for redirected
    /// windows: all of them under a compositor.
    pub fn window_image(&self, l: &Layer, part: [i32; 4]) -> Result<Bgra, String> {
        let pixmap = self.conn.generate_id().map_err(e)?;
        self.conn
            .composite_name_window_pixmap(l.id, pixmap)
            .map_err(e)?
            .check()
            .map_err(e)?;
        let r = self.image(pixmap, l.visual, part);
        let _ = self.conn.free_pixmap(pixmap);
        r
    }

    /// Keep every window's own picture, for as long as this connection lives.
    pub fn redirect_all(&self) -> Result<(), String> {
        self.conn.composite_query_version(0, 4).map_err(e)?.reply().map_err(e)?;
        self.conn
            .composite_redirect_subwindows(self.root, composite::Redirect::AUTOMATIC)
            .map_err(e)?
            .check()
            .map_err(e)
    }

    pub fn root_visual(&self) -> u32 {
        self.conn.setup().roots[self.screen].root_visual
    }

    /// The windows as Private mode wants them.
    pub fn infos(&self) -> Vec<WindowInfo> {
        self.windows()
            .into_iter()
            .filter_map(|w| {
                Some(WindowInfo {
                    owner: TargetBinding {
                        pid: w.pid,
                        start_time: ProcProbe.start_time(w.pid)?,
                    },
                    rect: w.visible_rect(),
                    on_screen: w.shown && !w.shell,
                })
            })
            .collect()
    }
}
