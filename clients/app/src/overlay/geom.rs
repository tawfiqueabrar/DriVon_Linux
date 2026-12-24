//! Points and rectangles in global screen pixels, and where a drawing goes.

use freefall_client_core::plan::Mapping;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Pt {
    pub x: f64,
    pub y: f64,
}

pub fn pt(x: f64, y: f64) -> Pt {
    Pt { x, y }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn center(&self) -> Pt {
        pt(self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
    /// Grown by `dx`, `dy` on every side (negative shrinks).
    pub fn grow(&self, dx: f64, dy: f64) -> Rect {
        rect(self.x - dx, self.y - dy, self.w + 2.0 * dx, self.h + 2.0 * dy)
    }
    pub fn contains(&self, p: Pt) -> bool {
        p.x >= self.x && p.x < self.right() && p.y >= self.y && p.y < self.bottom()
    }
    pub fn intersects(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        rect(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }
    pub fn clip(&self, o: &Rect) -> Option<Rect> {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (w, h) = (self.right().min(o.right()) - x, self.bottom().min(o.bottom()) - y);
        (w > 0.0 && h > 0.0).then(|| rect(x, y, w, h))
    }
}

pub fn bounding(pts: &[Pt]) -> Rect {
    let Some(first) = pts.first() else {
        return Rect::default();
    };
    let (mut a, mut b) = (*first, *first);
    for p in pts {
        a = pt(a.x.min(p.x), a.y.min(p.y));
        b = pt(b.x.max(p.x), b.y.max(p.y));
    }
    rect(a.x, a.y, b.x - a.x, b.y - a.y)
}

pub fn length(pts: &[Pt]) -> f64 {
    pts.windows(2).map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y)).sum()
}

/// The point at `fraction` of the way along `pts`.
pub fn along(pts: &[Pt], fraction: f64) -> Option<Pt> {
    let first = *pts.first()?;
    let total = length(pts);
    if total <= 0.0 {
        return Some(first);
    }
    if fraction >= 1.0 {
        return pts.last().copied();
    }
    let mut left = fraction.clamp(0.0, 1.0) * total;
    for w in pts.windows(2) {
        let d = (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
        if left <= d {
            let k = if d == 0.0 { 0.0 } else { left / d };
            return Some(pt(w[0].x + (w[1].x - w[0].x) * k, w[0].y + (w[1].y - w[0].y) * k));
        }
        left -= d;
    }
    pts.last().copied()
}

/// The first `fraction` of a polyline.
pub fn trim(pts: &[Pt], fraction: f64) -> Vec<Pt> {
    if fraction >= 1.0 || pts.len() < 2 {
        return pts.to_vec();
    }
    let mut left = fraction.max(0.0) * length(pts);
    let mut out = vec![pts[0]];
    for w in pts.windows(2) {
        let d = (w[1].x - w[0].x).hypot(w[1].y - w[0].y);
        if left <= d {
            let k = if d == 0.0 { 0.0 } else { left / d };
            out.push(pt(w[0].x + (w[1].x - w[0].x) * k, w[0].y + (w[1].y - w[0].y) * k));
            break;
        }
        left -= d;
        out.push(w[1]);
    }
    out
}

/// Where the line from the rectangle's centre to `p` leaves it.
pub fn edge_point(r: &Rect, p: Pt) -> Pt {
    let c = r.center();
    let (dx, dy) = (p.x - c.x, p.y - c.y);
    if dx == 0.0 && dy == 0.0 {
        return c;
    }
    let tx = if dx == 0.0 { f64::INFINITY } else { r.w / 2.0 / dx.abs() };
    let ty = if dy == 0.0 { f64::INFINITY } else { r.h / 2.0 / dy.abs() };
    let t = tx.min(ty).min(1.0);
    pt(c.x + dx * t, c.y + dy * t)
}

/// The control point that bends an arrow upwards.
pub fn arrow_control(a: Pt, b: Pt, straight: bool) -> Option<Pt> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let d = dx.hypot(dy);
    if straight || d <= 1.0 {
        return None;
    }
    let mut n = pt(-dy / d, dx / d);
    if n.y > 0.0 || (n.y == 0.0 && n.x > 0.0) {
        n = pt(-n.x, -n.y);
    }
    let bend = (d * 0.2).min(80.0);
    Some(pt((a.x + b.x) / 2.0 + n.x * bend, (a.y + b.y) / 2.0 + n.y * bend))
}

/// A quadratic curve as a polyline.
pub fn quad(a: Pt, c: Pt, b: Pt) -> Vec<Pt> {
    (0..=32)
        .map(|i| {
            let t = f64::from(i) / 32.0;
            let u = 1.0 - t;
            pt(
                u * u * a.x + 2.0 * u * t * c.x + t * t * b.x,
                u * u * a.y + 2.0 * u * t * c.y + t * t * b.y,
            )
        })
        .collect()
}

/// A Catmull-Rom curve through `pts`, as a polyline.
pub fn smooth(pts: &[Pt]) -> Vec<Pt> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut out = vec![pts[0]];
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let (p1, p2) = (pts[i], pts[i + 1]);
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        let c1 = pt(p1.x + (p2.x - p0.x) / 6.0, p1.y + (p2.y - p0.y) / 6.0);
        let c2 = pt(p2.x - (p3.x - p1.x) / 6.0, p2.y - (p3.y - p1.y) / 6.0);
        for s in 1..=10 {
            let t = f64::from(s) / 10.0;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            out.push(pt(
                a * p1.x + b * c1.x + c * c2.x + d * p2.x,
                a * p1.y + b * c1.y + c * c2.y + d * p2.y,
            ));
        }
    }
    out
}

/// Where a drawing sits on the screen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Placement {
    pub rect: Rect,
    pub points: Vec<Pt>,
    pub anchor: Pt,
}

fn placed(r: Rect) -> Placement {
    Placement {
        rect: r,
        points: vec![],
        anchor: pt(r.x + r.w / 2.0, r.bottom()),
    }
}

fn path(pts: Vec<Pt>) -> Placement {
    let r = bounding(&pts);
    Placement {
        rect: r,
        anchor: *pts.first().unwrap_or(&Pt::default()),
        points: pts,
    }
}

fn spot(p: Pt) -> Placement {
    Placement {
        rect: rect(p.x - 13.0, p.y - 13.0, 26.0, 26.0),
        points: vec![],
        anchor: p,
    }
}

/// Frame pixels to the screen, without the half-pixel centring a click uses.
fn global(m: &Mapping, x: f64, y: f64) -> Pt {
    let [rx, ry, rw, rh] = m.region;
    pt(
        rx + x * rw / f64::from(m.frame[0].max(1)),
        ry + y * rh / f64::from(m.frame[1].max(1)),
    )
}

/// Place `shape` from a parsed drawing line's arguments. `element`: the
/// screen rectangle of the element it names. None: the drawing has no place
/// of its own (a plain `answer`), or the numbers are missing.
pub fn place(
    shape: &str,
    a: &Map<String, Value>,
    m: &Mapping,
    element: Option<Rect>,
    bounds: Rect,
) -> Option<Placement> {
    if let Some(el) = element {
        return on_element(shape, el, bounds);
    }
    let n = |k: &str| a.get(k).and_then(Value::as_f64);
    let at = |x: &str, y: &str| Some(global(m, n(x)?, n(y)?));
    Some(match shape {
        "box" | "highlight" | "ellipse" | "erase" => {
            let p = at("x", "y")?;
            let q = global(m, n("x")? + n("w")?, n("y")? + n("h")?);
            placed(rect(p.x, p.y, q.x - p.x, q.y - p.y))
        }
        "circle" => {
            let c = at("x", "y")?;
            let r = n("r")? * m.region[2] / f64::from(m.frame[0].max(1));
            placed(rect(c.x - r, c.y - r, 2.0 * r, 2.0 * r))
        }
        "line" | "arrow" => path(vec![at("x1", "y1")?, at("x2", "y2")?]),
        "stroke" => path(
            a.get("pts")?
                .as_array()?
                .iter()
                .filter_map(|p| Some(global(m, p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                .collect(),
        ),
        "pen" | "marker" => {
            let (mut x, mut y) = (n("x")?, n("y")?);
            let mut pts = vec![global(m, x, y)];
            for step in a.get("moves")?.as_array()? {
                x += step.get(0)?.as_f64()?;
                y += step.get(1)?.as_f64()?;
                pts.push(global(m, x, y));
            }
            path(pts)
        }
        "step" | "label" | "card" | "text" | "answer" => spot(at("x", "y")?),
        _ => return None,
    })
}

fn on_element(shape: &str, el: Rect, bounds: Rect) -> Option<Placement> {
    let c = el.center();
    Some(match shape {
        "box" | "highlight" => placed(el.grow(4.0, 4.0)),
        "ellipse" => placed(el.grow(10.0, 8.0)),
        "circle" => {
            let r = el.w.hypot(el.h) / 2.0 + 4.0;
            placed(rect(c.x - r, c.y - r, 2.0 * r, 2.0 * r))
        }
        "arrow" => {
            let reach = 90.0;
            let start = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)]
                .into_iter()
                .map(|(dx, dy): (f64, f64)| {
                    pt(
                        if dx < 0.0 { el.x } else { el.right() } + dx * reach,
                        if dy < 0.0 { el.y } else { el.bottom() } + dy * reach * 0.6,
                    )
                })
                .find(|p| bounds.grow(-12.0, -12.0).contains(*p))
                .unwrap_or(pt(el.x - reach, el.y - reach * 0.6));
            path(vec![start, edge_point(&el.grow(6.0, 6.0), start)])
        }
        "step" => spot(pt(el.x - 4.0, c.y)),
        "label" => Placement {
            rect: el,
            points: vec![],
            anchor: pt(c.x, el.bottom() + 6.0),
        },
        "card" | "answer" => Placement {
            rect: el,
            points: vec![],
            anchor: pt(el.right() + 12.0, el.y),
        },
        _ => return None,
    })
}

/// A card of `size` next to `near` (or in the top right corner), inside `area`.
pub fn place_card(size: (f64, f64), near: Option<Rect>, area: Rect) -> Rect {
    let (w, h) = size;
    let mut r = match near {
        Some(a) => [
            rect(a.right() + 14.0, a.y, w, h),
            rect(a.x - 14.0 - w, a.y, w, h),
            rect(a.x, a.bottom() + 14.0, w, h),
        ]
        .into_iter()
        .find(|r| r.x >= area.x && r.right() <= area.right() && r.y >= area.y && r.y <= area.bottom())
        .unwrap_or(rect(a.right() + 14.0, a.y, w, h)),
        None => rect(area.right() - w, area.y, w, h),
    };
    r.x = r.x.max(area.x).min((area.right() - w).max(area.x));
    r.y = r.y.max(area.y).min((area.bottom() - h).max(area.y));
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map() -> Mapping {
        Mapping {
            region: [100.0, 50.0, 1920.0, 1080.0],
            frame: [960, 540],
        }
    }

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    const SCREEN: Rect = Rect {
        x: 100.0,
        y: 50.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn frame_pixels_land_on_the_screen() {
        let p = place(
            "box",
            &args(json!({"x": 10, "y": 20, "w": 30, "h": 40})),
            &map(),
            None,
            SCREEN,
        )
        .unwrap();
        assert_eq!(p.rect, rect(120.0, 90.0, 60.0, 80.0));
        let p = place(
            "circle",
            &args(json!({"x": 100, "y": 100, "r": 10})),
            &map(),
            None,
            SCREEN,
        )
        .unwrap();
        assert_eq!(p.rect, rect(280.0, 230.0, 40.0, 40.0));
        let p = place(
            "pen",
            &args(json!({"x": 0, "y": 0, "moves": [[5, 0], [0, 5]]})),
            &map(),
            None,
            SCREEN,
        )
        .unwrap();
        assert_eq!(p.points.last(), Some(&pt(110.0, 60.0)));
        assert!(place("answer", &args(json!({"text": "hi"})), &map(), None, SCREEN).is_none());
    }

    #[test]
    fn an_arrow_to_an_element_starts_on_screen_and_ends_at_its_edge() {
        let el = rect(110.0, 60.0, 100.0, 30.0);
        let p = place("arrow", &Map::new(), &map(), Some(el), SCREEN).unwrap();
        assert!(SCREEN.contains(p.points[0]), "{p:?}");
        assert!(
            !el.contains(p.points[1]) && el.grow(8.0, 8.0).contains(p.points[1]),
            "{p:?}"
        );
    }

    #[test]
    fn cards_stay_inside() {
        let area = rect(0.0, 0.0, 800.0, 600.0);
        let r = place_card((300.0, 200.0), Some(rect(780.0, 590.0, 1.0, 1.0)), area);
        assert!(r.x >= 0.0 && r.right() <= 800.0 && r.bottom() <= 600.0, "{r:?}");
        assert_eq!(place_card((300.0, 200.0), None, area), rect(500.0, 0.0, 300.0, 200.0));
    }

    #[test]
    fn trims_by_length() {
        let l = [pt(0.0, 0.0), pt(10.0, 0.0), pt(10.0, 10.0)];
        assert_eq!(trim(&l, 0.75).last(), Some(&pt(10.0, 5.0)));
        assert_eq!(along(&l, 0.25), Some(pt(5.0, 0.0)));
    }
}
