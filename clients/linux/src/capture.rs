//! Pictures of an X11 screen. DriVon's own windows are left out: where one
//! lies, the picture is put together from the windows under it. With one app
//! shared, only that app's windows are painted, on black.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

use crate::frame::{Bgra, Changes, MAX_EDGE, cover, fit, over};
use crate::x11::{Layer, X11, e};

/// Password fields, in screen pixels, that are painted black.
pub type Covers = Arc<Covered>;

#[derive(Default)]
pub struct Covered {
    pub areas: Mutex<Vec<[f64; 4]>>,
    /// Goes up with every picture that differs from the one before: only then
    /// can there be a new field.
    pub changes: AtomicU64,
    /// The `changes` that were looked at last.
    pub looked: AtomicU64,
}

impl Covered {
    /// The first picture after a pause: what was hidden before it says nothing
    /// about now, so wait until the fields were looked for again.
    fn look_again(&self) {
        let want = self.changes.fetch_add(1, Ordering::SeqCst) + 1;
        let start = Instant::now();
        while self.looked.load(Ordering::SeqCst) < want && start.elapsed() < LOOK {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn now(&self) -> Vec<[f64; 4]> {
        self.areas.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A window's own picture starts as a copy of what was on the screen there.
/// The app paints over it within this time; until then a private picture
/// waits.
const PAINTED: Duration = Duration::from_millis(500);

/// No picture for this long is a pause.
const PAUSE: Duration = Duration::from_secs(1);
/// The longest a picture waits for the look for password fields.
const LOOK: Duration = Duration::from_millis(900);

pub struct X11Capture {
    x: X11,
    target: Option<TargetBinding>,
    covers: Covers,
    changes: Changes,
    /// The windows have pictures of their own, so what lies under one can be read.
    layered: bool,
    /// Without a compositor: when each window was first seen at its size.
    seen: HashMap<u32, ([i32; 2], Instant)>,
    composited: bool,
    /// The last picture of a region, for spots no window covers.
    last: Option<([f64; 4], Bgra)>,
    grabbed: Option<Instant>,
}

impl X11Capture {
    pub fn new(target: Option<TargetBinding>, covers: Covers) -> Result<X11Capture, String> {
        let x = X11::connect()?;
        let layered = x.redirect_all();
        if let (Err(why), Some(_)) = (&layered, target) {
            return Err(format!("One app alone cannot be shown on this screen ({why})"));
        }
        Ok(X11Capture {
            composited: x.composited(),
            x,
            target,
            covers,
            changes: Changes::default(),
            layered: layered.is_ok(),
            seen: HashMap::new(),
            last: None,
            grabbed: None,
        })
    }

    /// Paint `layers` (bottom to top) into `out`, which shows `region`, only
    /// inside `clip` (pixels of `out`).
    fn paint(&self, out: &mut Bgra, region: [i32; 4], clip: [i32; 4], layers: &[&Layer]) -> usize {
        let on_screen = [clip[0] + region[0], clip[1] + region[1], clip[2], clip[3]];
        let mut painted = 0;
        for l in layers {
            let Some(part) = common(l.rect, on_screen) else {
                continue;
            };
            let inside = [part[0] - l.rect[0], part[1] - l.rect[1], part[2], part[3]];
            // A window that closed a moment ago is simply not there.
            let Ok(img) = self.x.window_image(l, inside) else {
                continue;
            };
            let at = [i64::from(part[0] - region[0]), i64::from(part[1] - region[1])];
            over(out, &img, at, clip.map(i64::from));
            painted += 1;
        }
        painted
    }

    /// The whole screen without DriVon's own windows.
    fn full(&mut self, region: [i32; 4]) -> Result<Bgra, String> {
        let mut img = self.x.image(self.x.root, self.x.root_visual(), region)?;
        let me = std::process::id();
        let layers = self.x.layers();
        // The frame around a window is the window manager's: ask who is in it.
        let frames: Vec<u32> = self
            .x
            .windows()
            .iter()
            .filter(|w| w.pid == me && w.frame != w.id && !self.x.is_marked(w.id))
            .map(|w| w.frame)
            .collect();
        let hidden = |l: &Layer| l.pid == me && !l.marked || frames.contains(&l.id);
        let own: Vec<[i32; 4]> = layers
            .iter()
            .filter(|l| hidden(l))
            .filter_map(|l| common(l.rect, region))
            .map(|r| [r[0] - region[0], r[1] - region[1], r[2], r[3]])
            .collect();
        if !own.is_empty() {
            let rest: Vec<&Layer> = layers.iter().filter(|l| !hidden(l)).collect();
            for clip in own {
                self.background(&mut img, region, clip);
                if self.layered {
                    self.paint(&mut img, region, clip, &rest);
                }
            }
        }
        self.last = Some((region.map(f64::from), img.clone()));
        Ok(img)
    }

    /// What is under every window: the wallpaper if the desktop says which
    /// picture it is, else what was seen there before, else grey.
    fn background(&self, img: &mut Bgra, region: [i32; 4], clip: [i32; 4]) {
        let there = clip.map(i64::from);
        if let Some((r, old)) = &self.last
            && *r == region.map(f64::from)
        {
            return over(img, old, [0, 0], there);
        }
        let paper = self
            .x
            .prop32(self.x.root, self.x.atoms._XROOTPMAP_ID, AtomEnum::PIXMAP, 1)
            .first()
            .copied()
            .filter(|p| *p != 0)
            .and_then(|p| {
                let part = [clip[0] + region[0], clip[1] + region[1], clip[2], clip[3]];
                self.x.image(p, self.x.root_visual(), part).ok()
            });
        let paper = paper.unwrap_or_else(|| {
            let mut g = Bgra::black(clip[2] as u32, clip[3] as u32);
            for p in g.data.as_chunks_mut::<4>().0 {
                *p = [96, 96, 96, 255];
            }
            g
        });
        over(img, &paper, [there[0], there[1]], there);
    }

    /// Only the target's windows, on black.
    fn private(&mut self, target: TargetBinding, plan: &CapturePlan, region: [i32; 4]) -> Result<Bgra, String> {
        let keep = plan.keep.as_deref().ok_or("Private mode without a window list")?;
        let layers = self.x.layers();
        // Which frame is whose: a window manager's frame belongs to the manager.
        let frames: Vec<u32> = self
            .x
            .windows()
            .iter()
            .filter(|w| w.pid == target.pid && w.shown)
            .map(|w| w.frame)
            .collect();
        let mine: Vec<&Layer> = layers.iter().filter(|l| frames.contains(&l.id)).collect();
        if !self.composited {
            let mut fresh = false;
            for l in &mine {
                let size = [l.rect[2], l.rect[3]];
                let s = self.seen.entry(l.id).or_insert_with(|| ([0, 0], Instant::now()));
                if s.0 != size {
                    *s = (size, Instant::now());
                    let _ = self.x.conn.clear_area(true, l.id, 0, 0, 0, 0);
                }
                fresh |= s.1.elapsed() < PAINTED;
            }
            if fresh {
                self.x.conn.sync_all();
                return Err("the app is still being drawn".into());
            }
        }
        let mut out = Bgra::black(region[2] as u32, region[3] as u32);
        let mut painted = 0;
        for k in keep {
            let k = k.map(|v| v.round() as i32);
            if let Some(r) = common(k, region) {
                let clip = [r[0] - region[0], r[1] - region[1], r[2], r[3]];
                painted += self.paint(&mut out, region, clip, &mine);
            }
        }
        if painted == 0 {
            return Err("no target pixels".into());
        }
        Ok(out)
    }
}

/// Flush what was asked, without caring for an answer.
trait SyncAll {
    fn sync_all(&self);
}
impl SyncAll for x11rb::rust_connection::RustConnection {
    fn sync_all(&self) {
        let _ = x11rb::connection::Connection::flush(self).map_err(e);
    }
}

fn common(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let (x, y) = (a[0].max(b[0]), a[1].max(b[1]));
    let (r, l) = ((a[0] + a[2]).min(b[0] + b[2]), (a[1] + a[3]).min(b[1] + b[3]));
    (r > x && l > y).then_some([x, y, r - x, l - y])
}

/// Every display of an X screen, as the session wants them.
pub fn displays(x: &X11) -> Vec<DisplayInfo> {
    x.monitors()
        .iter()
        .enumerate()
        .map(|(i, m)| DisplayInfo {
            id: i as u32 + 1,
            width_pt: m[2],
            height_pt: m[3],
            scale: 1.0,
            origin: [m[0], m[1]],
        })
        .collect()
}

impl Capture for X11Capture {
    fn refresh(&mut self) {
        self.composited = self.x.composited();
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        displays(&self.x)
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        self.x.monitors().get(display.checked_sub(1)? as usize).copied()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        self.x.infos()
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        if self.grabbed.is_none_or(|t| t.elapsed() > PAUSE) {
            self.covers.look_again();
        }
        self.grabbed = Some(Instant::now());
        let [sw, sh] = self.x.root_size();
        let region = common(plan.region.map(|v| v.round() as i32), [0, 0, sw, sh]).ok_or("no display")?;
        let (mut img, owner) = match (&plan.keep, self.target) {
            (None, None) => (self.full(region)?, None),
            // Any failure means no picture, never one of the whole screen.
            (Some(_), Some(t)) => (self.private(t, plan, region)?, Some(t)),
            _ => return Err("Private mode without a bound target".into()),
        };
        cover(&mut img, region.map(f64::from), &self.covers.now());
        let img = fit(img, MAX_EDGE);
        let changed = self.changes.next(&img);
        if !changed.is_empty() {
            self.covers.changes.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Frame {
            jpeg: img.jpeg()?,
            width: img.width,
            height: img.height,
            owner,
            changed: Some(changed),
            spots: self.changes.spots.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlaps_are_found() {
        assert_eq!(common([0, 0, 10, 10], [5, 6, 10, 10]), Some([5, 6, 5, 4]));
        assert_eq!(common([0, 0, 10, 10], [10, 0, 5, 5]), None);
    }
}
