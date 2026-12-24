//! Painting into a pixel buffer: rounded shapes, strokes, soft shadows and
//! text in any script, in the colours of the app.

use cosmic_text::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Style, SwashCache, Weight};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PremultipliedColorU8, Rect as SkRect, Stroke,
    StrokeDash, Transform,
};

use super::geom::{Pt, Rect, bounding, pt, rect};

/// A colour, 0 to 1, not premultiplied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

pub const fn hex(v: u32) -> Rgba {
    Rgba(
        ((v >> 16) & 0xff) as f32 / 255.0,
        ((v >> 8) & 0xff) as f32 / 255.0,
        (v & 0xff) as f32 / 255.0,
        1.0,
    )
}

impl Rgba {
    pub fn a(self, k: f64) -> Rgba {
        Rgba(self.0, self.1, self.2, (f64::from(self.3) * k).clamp(0.0, 1.0) as f32)
    }
    fn sk(self) -> Color {
        Color::from_rgba(self.0, self.1, self.2, self.3).unwrap_or(Color::TRANSPARENT)
    }
}

pub const WHITE: Rgba = Rgba(1.0, 1.0, 1.0, 1.0);
pub const BLACK: Rgba = Rgba(0.0, 0.0, 0.0, 1.0);
pub const BRAND: Rgba = hex(0x2F4DF5);
pub const LIME: Rgba = hex(0xC8F03C);
pub const NIGHT: Rgba = hex(0x10142B);
pub const HOLD: Rgba = hex(0xE08A00);
pub const ALERT: Rgba = hex(0xE5404F);
pub const DONE: Rgba = hex(0x0E9F7E);

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub surface: Rgba,
    pub sunken: Rgba,
    pub ink: Rgba,
    pub ink2: Rgba,
    pub hairline: Rgba,
}

pub const LIGHT: Theme = Theme {
    surface: hex(0xFFFFFF),
    sunken: hex(0xF1F3FC),
    ink: hex(0x10142B),
    ink2: hex(0x565D7A),
    hairline: Rgba(0.0, 0.0, 0.0, 0.12),
};

pub const DARK: Theme = Theme {
    surface: hex(0x181C33),
    sunken: hex(0x10142B),
    ink: hex(0xF2F4FF),
    ink2: hex(0xA5ACCB),
    hairline: Rgba(1.0, 1.0, 1.0, 0.12),
};

/// The named and `#RRGGBB[AA]` colours of a drawing.
pub fn draw_color(s: Option<&str>) -> Rgba {
    let Some(s) = s else {
        return BRAND;
    };
    let named = match s {
        "red" => 0xFF3B30,
        "orange" => 0xFF9500,
        "yellow" => 0xFFCC00,
        "green" => 0x34C759,
        "mint" => 0x00C7BE,
        "teal" => 0x30B0C7,
        "cyan" => 0x32ADE6,
        "blue" => 0x007AFF,
        "indigo" => 0x5856D6,
        "purple" => 0xAF52DE,
        "pink" => 0xFF2D55,
        "brown" => 0xA2845E,
        "gray" => 0x8E8E93,
        "white" => 0xFFFFFF,
        "black" => 0x000000,
        _ => {
            let h = s.trim_start_matches('#');
            return match (u32::from_str_radix(h, 16), h.len()) {
                (Ok(v), 6) => hex(v),
                (Ok(v), 8) => hex(v >> 8).a(f64::from(v & 0xff) / 255.0),
                _ => BRAND,
            };
        }
    };
    hex(named)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Font {
    pub size: f64,
    pub weight: u16,
    pub mono: bool,
    pub italic: bool,
}

pub const fn font(size: f64, weight: u16) -> Font {
    Font {
        size,
        weight,
        mono: false,
        italic: false,
    }
}

/// The installed fonts and the glyphs drawn so far.
pub struct Fonts {
    system: FontSystem,
    cache: SwashCache,
}

impl Default for Fonts {
    fn default() -> Self {
        let mut system = FontSystem::new();
        // The first of these that is installed: every desktop has one.
        let db = system.db_mut();
        let has = |db: &cosmic_text::fontdb::Database, name: &&&str| {
            db.faces().any(|f| f.families.iter().any(|(n, _)| n == **name))
        };
        let sans = [
            "Ubuntu",
            "Ubuntu Sans",
            "Cantarell",
            "Inter",
            "Noto Sans",
            "DejaVu Sans",
            "Liberation Sans",
        ];
        let mono = [
            "Ubuntu Mono",
            "Ubuntu Sans Mono",
            "Noto Sans Mono",
            "DejaVu Sans Mono",
            "Liberation Mono",
        ];
        if let Some(n) = sans.iter().find(|n| has(db, n)) {
            db.set_sans_serif_family(*n);
        }
        if let Some(n) = mono.iter().find(|n| has(db, n)) {
            db.set_monospace_family(*n);
        }
        Fonts {
            system,
            cache: SwashCache::new(),
        }
    }
}

/// A run of text with one style.
pub type Span<'a> = (&'a str, Font);

impl Fonts {
    fn shape(&mut self, spans: &[Span], width: Option<f64>) -> Buffer {
        let size = spans.first().map_or(13.0, |s| s.1.size) as f32;
        let mut b = Buffer::new(&mut self.system, Metrics::new(size, (size * 1.36).round()));
        b.set_size(width.map(|w| w as f32), None);
        let attrs = |f: &Font| {
            Attrs::new()
                .family(if f.mono { Family::Monospace } else { Family::SansSerif })
                .weight(Weight(f.weight))
                .style(if f.italic { Style::Italic } else { Style::Normal })
        };
        b.set_rich_text(
            spans.iter().map(|(t, f)| (*t, attrs(f))),
            &attrs(&spans.first().map_or(font(13.0, 400), |s| s.1)),
            Shaping::Advanced,
            None,
        );
        b.shape_until_scroll(&mut self.system, false);
        b
    }

    pub fn measure(&mut self, spans: &[Span], width: Option<f64>) -> (f64, f64) {
        let b = self.shape(spans, width);
        let mut size = (0.0f32, 0.0f32);
        for r in b.layout_runs() {
            size = (size.0.max(r.line_w), size.1.max(r.line_top + r.line_height));
        }
        (f64::from(size.0).ceil(), f64::from(size.1).ceil())
    }
}

/// A pixel buffer placed at `origin` on the screen; every call takes screen pixels.
pub struct Canvas {
    pub map: Pixmap,
    origin: Pt,
}

fn ellipse(r: Rect) -> Option<Path> {
    PathBuilder::from_oval(sk(r)?)
}

fn sk(r: Rect) -> Option<SkRect> {
    SkRect::from_xywh(r.x as f32, r.y as f32, r.w as f32, r.h as f32)
}

fn rounded(r: Rect, radius: f64) -> Option<Path> {
    if r.w <= 0.0 || r.h <= 0.0 {
        return None;
    }
    let q = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    let k = q * 0.5523;
    let mut p = PathBuilder::new();
    let (l, t, e, b) = (r.x, r.y, r.right(), r.bottom());
    let m = |x: f64, y: f64| (x as f32, y as f32);
    let start = m(l + q, t);
    p.move_to(start.0, start.1);
    let mut side = |x: f64, y: f64, c1: (f64, f64), c2: (f64, f64), to: (f64, f64)| {
        p.line_to(x as f32, y as f32);
        p.cubic_to(
            c1.0 as f32,
            c1.1 as f32,
            c2.0 as f32,
            c2.1 as f32,
            to.0 as f32,
            to.1 as f32,
        );
    };
    side(e - q, t, (e - q + k, t), (e, t + q - k), (e, t + q));
    side(e, b - q, (e, b - q + k), (e - q + k, b), (e - q, b));
    side(l + q, b, (l + q - k, b), (l, b - q + k), (l, b - q));
    side(l, t + q, (l, t + q - k), (l + q - k, t), (l + q, t));
    p.close();
    p.finish()
}

fn open_path(pts: &[Pt], close: bool) -> Option<Path> {
    let (first, rest) = pts.split_first()?;
    let mut p = PathBuilder::new();
    p.move_to(first.x as f32, first.y as f32);
    for q in rest {
        p.line_to(q.x as f32, q.y as f32);
    }
    if close {
        p.close();
    }
    p.finish()
}

fn paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    p.set_color(c.sk());
    p
}

impl Canvas {
    /// A buffer that covers `r`, whole pixels.
    pub fn new(r: Rect) -> Option<Canvas> {
        let origin = pt(r.x.floor(), r.y.floor());
        let w = (r.right().ceil() - origin.x) as u32;
        let h = (r.bottom().ceil() - origin.y) as u32;
        Some(Canvas {
            map: Pixmap::new(w.clamp(1, 16_000), h.clamp(1, 16_000))?,
            origin,
        })
    }

    pub fn rect(&self) -> Rect {
        rect(
            self.origin.x,
            self.origin.y,
            f64::from(self.map.width()),
            f64::from(self.map.height()),
        )
    }

    fn at(&self) -> Transform {
        Transform::from_translate(-self.origin.x as f32, -self.origin.y as f32)
    }

    fn fill_path(&mut self, p: Option<Path>, c: Rgba) {
        if let Some(p) = p {
            let t = self.at();
            self.map.fill_path(&p, &paint(c), FillRule::Winding, t, None);
        }
    }

    fn stroke_path(&mut self, p: Option<Path>, c: Rgba, width: f64, dash: Option<f64>) {
        if let Some(p) = p {
            let s = Stroke {
                width: width as f32,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                dash: dash.and_then(|d| StrokeDash::new(vec![d as f32, d as f32], 0.0)),
                ..Stroke::default()
            };
            let t = self.at();
            self.map.stroke_path(&p, &paint(c), &s, t, None);
        }
    }

    pub fn fill_round(&mut self, r: Rect, radius: f64, c: Rgba) {
        self.fill_path(rounded(r, radius), c);
    }

    pub fn stroke_round(&mut self, r: Rect, radius: f64, c: Rgba, width: f64) {
        self.stroke_path(rounded(r, radius), c, width, None);
    }

    pub fn fill_oval(&mut self, r: Rect, c: Rgba) {
        self.fill_path(ellipse(r), c);
    }

    pub fn stroke_oval(&mut self, r: Rect, c: Rgba, width: f64) {
        self.stroke_path(ellipse(r), c, width, None);
    }

    pub fn line(&mut self, pts: &[Pt], c: Rgba, width: f64) {
        self.stroke_path(open_path(pts, false), c, width, None);
    }

    pub fn dashed(&mut self, pts: &[Pt], c: Rgba, width: f64, dash: f64) {
        self.stroke_path(open_path(pts, false), c, width, Some(dash));
    }

    pub fn fill_shape(&mut self, pts: &[Pt], c: Rgba) {
        self.fill_path(open_path(pts, true), c);
    }

    pub fn stroke_shape(&mut self, pts: &[Pt], c: Rgba, width: f64) {
        self.stroke_path(open_path(pts, true), c, width, None);
    }

    /// A soft shadow: a few widening strokes, which costs no blur pass.
    pub fn shadow(&mut self, r: Rect, radius: f64, spread: f64, strength: f64) {
        let steps = 10;
        for i in (0..steps).rev() {
            let k = (f64::from(i + 1) / f64::from(steps)).powf(1.4);
            let g = r.grow(spread * k, spread * k);
            self.fill_round(
                rect(g.x, g.y + spread * 0.35, g.w, g.h),
                radius + spread * k,
                BLACK.a(strength / f64::from(steps)),
            );
        }
    }

    /// Text with its top left corner at `p`; returns its size.
    pub fn text(&mut self, f: &mut Fonts, spans: &[Span], p: Pt, c: Rgba, width: Option<f64>) -> (f64, f64) {
        if spans.iter().all(|s| s.0.is_empty()) {
            return (0.0, 0.0);
        }
        let mut b = f.shape(spans, width);
        let (ox, oy) = (
            (p.x - self.origin.x).round() as i32,
            (p.y - self.origin.y).round() as i32,
        );
        let (w, h) = (self.map.width() as i32, self.map.height() as i32);
        let color = cosmic_text::Color::rgba(
            (c.0 * 255.0) as u8,
            (c.1 * 255.0) as u8,
            (c.2 * 255.0) as u8,
            (c.3 * 255.0) as u8,
        );
        let px = self.map.pixels_mut();
        b.draw(&mut f.system, &mut f.cache, color, |x, y, gw, gh, col| {
            for dy in 0..gh as i32 {
                for dx in 0..gw as i32 {
                    let (x, y) = (ox + x + dx, oy + y + dy);
                    if x < 0 || y < 0 || x >= w || y >= h {
                        continue;
                    }
                    let i = (y * w + x) as usize;
                    px[i] = over(px[i], col.r(), col.g(), col.b(), col.a());
                }
            }
        });
        let mut size = (0.0f32, 0.0f32);
        for r in b.layout_runs() {
            size = (size.0.max(r.line_w), size.1.max(r.line_top + r.line_height));
        }
        (f64::from(size.0), f64::from(size.1))
    }

    /// Text centred on `p`.
    pub fn text_center(&mut self, f: &mut Fonts, s: &str, font: Font, p: Pt, c: Rgba) {
        let (w, h) = f.measure(&[(s, font)], None);
        self.text(f, &[(s, font)], pt(p.x - w / 2.0, p.y - h / 2.0), c, None);
    }

    /// Fade everything painted so far.
    pub fn fade(&mut self, k: f64) {
        let k = (k.clamp(0.0, 1.0) * 256.0) as u16;
        if k >= 256 {
            return;
        }
        for b in self.map.data_mut() {
            *b = ((u16::from(*b) * k) >> 8) as u8;
        }
    }
}

fn over(d: PremultipliedColorU8, r: u8, g: u8, b: u8, a: u8) -> PremultipliedColorU8 {
    let a = u32::from(a);
    let inv = 255 - a;
    let mix = |s: u8, d: u8| ((u32::from(s) * a + u32::from(d) * inv + 127) / 255) as u8;
    let na = ((a * 255 + u32::from(d.alpha()) * inv + 127) / 255) as u8;
    PremultipliedColorU8::from_rgba(
        mix(r, d.red()).min(na),
        mix(g, d.green()).min(na),
        mix(b, d.blue()).min(na),
        na,
    )
    .unwrap_or(d)
}

/// The companion: an arrowhead with a notch, whose tip is at `tip`, turned by
/// `tilt` degrees; at scale 1 it is 24 wide and tall. The two halves meet in
/// the fold from the tip to the notch.
pub struct Arrow {
    pub outline: [Pt; 4],
    pub left: [Pt; 3],
    pub right: [Pt; 3],
    /// Where the badge sits, behind the notch.
    pub badge: Pt,
}

pub fn arrow(tip: Pt, scale: f64, tilt: f64) -> Arrow {
    let (s, c) = tilt.to_radians().sin_cos();
    let at = |x: f64, y: f64| pt(tip.x + (x * c - y * s) * scale, tip.y + (x * s + y * c) * scale);
    // It points up and left, as most pointers do.
    let (top, left, notch, right) = (at(1.5, 1.5), at(9.5, 23.0), at(12.5, 12.5), at(23.0, 9.5));
    Arrow {
        outline: [top, left, notch, right],
        left: [top, left, notch],
        right: [top, notch, right],
        badge: at(19.0, 19.0),
    }
}

/// The box around the arrow and its badge.
pub fn arrow_bounds(tip: Pt, scale: f64, tilt: f64) -> Rect {
    let a = arrow(tip, scale, tilt);
    let d = 7.0 * scale;
    bounding(&a.outline)
        .grow(2.0 * scale, 2.0 * scale)
        .union(&rect(a.badge.x - d, a.badge.y - d, 2.0 * d, 2.0 * d))
}
