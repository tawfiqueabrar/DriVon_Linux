//! What is on the overlay now, as pixel buffers to put on the screen.

use super::board::{Board, Item};
use super::buddy::{APPROVE_SETTLE, Buddy, Confirm, State};
use super::geom::{Pt, Rect, arrow_control, edge_point, place_card, pt, rect, trim};
use super::paint::{
    ALERT, BLACK, BRAND, Canvas, DARK, DONE, Fonts, HOLD, LIGHT, LIME, NIGHT, Rgba, Span, Theme, WHITE, arrow,
    arrow_bounds, draw_color, font, hex,
};

/// Which window a buffer belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Ink,
    Card(u64),
    Confirm,
    Buddy,
}

/// What a click in the overlay means.
#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Approve,
    Deny,
    Stop,
    Copy(u64),
    Insert(u64),
    Close(u64),
}

pub struct Surface {
    pub key: Key,
    pub rect: Rect,
    /// None: the same picture as last time (it may still have moved).
    pub pixels: Option<tiny_skia::Pixmap>,
    /// It takes clicks (elsewhere they go through).
    pub interactive: bool,
    pub hits: Vec<(Rect, Hit)>,
}

/// Where a card was drawn, whether it takes clicks yet, and its buttons.
type SeenCard = (Rect, bool, Vec<(Rect, Hit)>);

pub struct Scene {
    pub buddy: Buddy,
    pub board: Board,
    pub dark: bool,
    /// The screens: their area and their scale.
    pub displays: Vec<(Rect, f64)>,
    pub pointer: Pt,
    pub fonts: Fonts,
    pub copied: Option<(u64, f64)>,
    /// The model sees the drawings in its screenshots.
    pub share_ink: bool,
    ink_seen: Option<(u64, usize)>,
    ink_rect: Rect,
    cards_seen: std::collections::HashMap<u64, SeenCard>,
    /// Set by a change that must repaint everything.
    pub dirty: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Scene {
            buddy: Buddy::default(),
            board: Board::default(),
            dark: false,
            displays: vec![(rect(0.0, 0.0, 1920.0, 1080.0), 1.0)],
            pointer: Pt::default(),
            fonts: Fonts::default(),
            copied: None,
            share_ink: true,
            ink_seen: None,
            ink_rect: Rect::default(),
            cards_seen: Default::default(),
            dirty: true,
        }
    }
}

const NAME: &str = "DriVon";

impl Scene {
    fn theme(&self) -> Theme {
        if self.dark { DARK } else { LIGHT }
    }

    /// The screen that shows `p` (the nearest one).
    pub fn display_at(&self, p: Pt) -> (Rect, f64) {
        let away = |r: &Rect| {
            let dx = (r.x - p.x).max(p.x - r.right()).max(0.0);
            let dy = (r.y - p.y).max(p.y - r.bottom()).max(0.0);
            dx.hypot(dy)
        };
        self.displays
            .iter()
            .min_by(|a, b| away(&a.0).total_cmp(&away(&b.0)))
            .copied()
            .unwrap_or((rect(0.0, 0.0, 1920.0, 1080.0), 1.0))
    }

    /// Paint what changed. The second value: something still moves, so call
    /// again for the next frame.
    pub fn frame(&mut self, now: f64) -> (Vec<Surface>, bool) {
        let mut out = Vec::new();
        let scale = self.display_at(self.buddy.tip).1;
        let mut moving =
            self.buddy.advance(self.pointer, scale, now) && (self.buddy.visible || self.buddy.confirm.is_some());
        self.board.expire(now);
        moving |= self.board.items.iter().any(|i| i.moving(now));
        if self.copied.is_some_and(|(_, t)| now - t > 1.5) {
            self.copied = None;
            self.dirty = true;
        }
        self.ink(now, &mut out);
        self.cards(now, &mut out);
        if let Some(c) = self.buddy.confirm.clone() {
            out.extend(self.confirm(&c, now));
        }
        if self.buddy.visible {
            out.extend(self.companion(now, scale));
        }
        // A drawing that will fade needs one frame when it starts to.
        self.dirty = false;
        (out, moving)
    }

    /// When the next change is due without any input, seconds from `now`.
    pub fn next_change(&self, now: f64) -> f64 {
        let mut t = 1.0_f64;
        for i in &self.board.items {
            if !i.keep() {
                t = t.min((i.until - now).max(0.0));
            }
        }
        t
    }

    fn ink(&mut self, now: f64, out: &mut Vec<Surface>) {
        let items: Vec<Item> = self.board.items.iter().filter(|i| !i.is_card()).cloned().collect();
        if items.is_empty() {
            self.ink_seen = None;
            return;
        }
        let stamp = (items.iter().map(|i| i.serial).max().unwrap_or(0), items.len());
        let moving = items.iter().any(|i| i.moving(now));
        if !self.dirty && self.ink_seen == Some(stamp) && !moving {
            out.push(Surface {
                key: Key::Ink,
                rect: self.ink_rect,
                pixels: None,
                interactive: false,
                hits: vec![],
            });
            return;
        }
        let mut area: Option<Rect> = None;
        for i in &items {
            let (bounds, s) = self.display_at(i.place.rect.center());
            let mut r = i.place.rect.grow(100.0 * s, 100.0 * s);
            if let Some(t) = &i.text {
                let w = self.fonts.measure(&[(t, font(15.0 * s, 600))], None).0 + 60.0 * s;
                r = r.union(&rect(
                    i.place.anchor.x - w,
                    i.place.anchor.y - 50.0 * s,
                    2.0 * w,
                    100.0 * s,
                ));
            }
            if let Some(r) = r.clip(&bounds) {
                area = Some(area.map_or(r, |a| a.union(&r)));
            }
        }
        let Some(mut canvas) = area.and_then(Canvas::new) else {
            return;
        };
        for i in &items {
            let (bounds, s) = self.display_at(i.place.rect.center());
            draw_item(&mut canvas, &mut self.fonts, i, now, bounds, s);
        }
        self.ink_seen = Some(stamp);
        self.ink_rect = canvas.rect();
        out.push(Surface {
            key: Key::Ink,
            rect: canvas.rect(),
            pixels: Some(canvas.map),
            interactive: false,
            hits: vec![],
        });
    }

    fn cards(&mut self, now: f64, out: &mut Vec<Surface>) {
        let items: Vec<Item> = self.board.items.iter().filter(|i| i.is_card()).cloned().collect();
        self.cards_seen.retain(|k, _| items.iter().any(|i| i.serial == *k));
        for i in items {
            let copied = self.copied.is_some_and(|(s, _)| s == i.serial);
            if !self.dirty
                && !i.moving(now)
                && let Some((r, c, hits)) = self.cards_seen.get(&i.serial)
                && *c == copied
            {
                out.push(Surface {
                    key: Key::Card(i.serial),
                    rect: *r,
                    pixels: None,
                    interactive: true,
                    hits: hits.clone(),
                });
                continue;
            }
            let home = if i.anchored {
                i.place.rect.center()
            } else {
                self.pointer
            };
            let (bounds, s) = self.display_at(home);
            if let Some((canvas, hits)) = self.card(&i, now, bounds, s, copied) {
                self.cards_seen.insert(i.serial, (canvas.rect(), copied, hits.clone()));
                out.push(Surface {
                    key: Key::Card(i.serial),
                    rect: canvas.rect(),
                    pixels: Some(canvas.map),
                    interactive: true,
                    hits,
                });
            }
        }
    }

    fn card(&mut self, i: &Item, now: f64, bounds: Rect, s: f64, copied: bool) -> Option<(Canvas, Vec<(Rect, Hit)>)> {
        let th = self.theme();
        let accent = draw_color(i.color.as_deref());
        let text = i.text.clone().unwrap_or_default();
        let answer = i.shape == "answer";
        let width = if answer { 380.0 } else { 280.0 } * s;
        let pad = 14.0 * s;
        let blocks = if answer {
            parse_blocks(&text)
        } else {
            vec![Block::Para(text.clone())]
        };
        let inner = width - 2.0 * pad;
        let head = 34.0 * s;
        let max = (bounds.h * 0.7).min(560.0 * s);
        let body: f64 = blocks
            .iter()
            .map(|b| block_height(&mut self.fonts, b, inner, s) + 8.0 * s)
            .sum();
        let height = (head + body + 6.0 * s).min(max);
        let area = bounds.grow(-12.0 * s, -36.0 * s);
        let near = i.anchored.then_some(if i.place.rect.w > 26.5 {
            i.place.rect
        } else {
            rect(i.place.anchor.x, i.place.anchor.y, 1.0, 1.0)
        });
        let r = place_card((width, height), near, area);
        let mut full = r.grow(14.0 * s, 14.0 * s);
        if let Some(n) = near {
            full = full.union(&n.grow(6.0 * s, 6.0 * s));
        }
        let mut c = Canvas::new(full)?;
        if let Some(n) = near {
            let from = edge_point(&r, n.center());
            let to = edge_point(&n.grow(4.0, 4.0), from);
            if (to.x - from.x).hypot(to.y - from.y) > 12.0 * s {
                c.dashed(&[from, to], accent.a(0.8), 1.5 * s, 4.0 * s);
                c.fill_oval(rect(to.x - 3.0 * s, to.y - 3.0 * s, 6.0 * s, 6.0 * s), accent);
            }
        }
        panel(&mut c, r, 14.0 * s, th, s);
        c.fill_round(
            rect(r.x + 5.0 * s, r.y + 10.0 * s, 3.0 * s, r.h - 20.0 * s),
            1.5 * s,
            accent,
        );
        logo(&mut c, pt(r.x + pad, r.y + 11.0 * s), 0.62 * s, accent);
        c.text(
            &mut self.fonts,
            &[(NAME, font(11.0 * s, 600))],
            pt(r.x + pad + 20.0 * s, r.y + 9.0 * s),
            th.ink2,
            None,
        );
        let mut hits = Vec::new();
        let close = rect(r.right() - 30.0 * s, r.y + 7.0 * s, 22.0 * s, 22.0 * s);
        button(&mut c, close, th, s);
        cross(&mut c, close.center(), 3.5 * s, th.ink2, 1.6 * s);
        hits.push((close, Hit::Close(i.serial)));
        if answer {
            let mut x = close.x - 6.0 * s;
            for (label, hit) in [
                (if copied { "Copied" } else { "Copy" }, Hit::Copy(i.serial)),
                ("Insert", Hit::Insert(i.serial)),
            ] {
                let f = font(11.0 * s, 600);
                let w = self.fonts.measure(&[(label, f)], None).0 + 16.0 * s;
                x -= w;
                let b = rect(x, close.y, w, close.h);
                button(&mut c, b, th, s);
                c.text_center(&mut self.fonts, label, f, b.center(), th.ink2);
                hits.push((b, hit));
                x -= 6.0 * s;
            }
        }
        let mut y = r.y + head;
        for b in &blocks {
            let h = block_height(&mut self.fonts, b, inner, s);
            if y + h > r.bottom() - 4.0 * s && y > r.y + head {
                c.text(
                    &mut self.fonts,
                    &[("… Copy to read the rest", font(12.0 * s, 400))],
                    pt(r.x + pad, r.bottom() - 20.0 * s),
                    th.ink2,
                    None,
                );
                break;
            }
            draw_block(&mut c, &mut self.fonts, b, pt(r.x + pad, y), inner, th, accent, s);
            y += h + 8.0 * s;
        }
        c.fade(i.opacity(now));
        Some((c, hits))
    }

    fn confirm(&mut self, q: &Confirm, now: f64) -> Option<Surface> {
        let th = self.theme();
        let (bounds, s) = self.display_at(self.buddy.tip);
        let (w, pad) = (320.0 * s, 14.0 * s);
        let f = font(13.0 * s, 600);
        let text = self
            .fonts
            .measure(&[(&q.summary, f)], Some(w - 2.0 * pad))
            .1
            .min(120.0 * s);
        let h = 34.0 * s + text + 14.0 * s + 32.0 * s + 14.0 * s;
        let tip = self.buddy.tip;
        let r = place_card(
            (w, h),
            Some(rect(tip.x, tip.y, 28.0 * s, 28.0 * s)),
            bounds.grow(-12.0 * s, -36.0 * s),
        );
        let mut c = Canvas::new(r.grow(14.0 * s, 14.0 * s))?;
        panel(&mut c, r, 14.0 * s, th, s);
        c.fill_oval(rect(r.x + pad, r.y + 14.0 * s, 9.0 * s, 9.0 * s), HOLD);
        c.text(
            &mut self.fonts,
            &[("Waiting for you", font(11.5 * s, 600))],
            pt(r.x + pad + 16.0 * s, r.y + 10.0 * s),
            th.ink2,
            None,
        );
        let left = q.remaining(now);
        let secs = format!("{}s", left.ceil() as i64);
        let sw = self.fonts.measure(&[(&secs, font(11.5 * s, 600))], None).0;
        c.text(
            &mut self.fonts,
            &[(&secs, font(11.5 * s, 600))],
            pt(r.right() - pad - sw, r.y + 10.0 * s),
            th.ink2,
            None,
        );
        c.text(
            &mut self.fonts,
            &[(&q.summary, f)],
            pt(r.x + pad, r.y + 34.0 * s),
            th.ink,
            Some(w - 2.0 * pad),
        );
        let bar = rect(r.x + pad, r.y + 34.0 * s + text + 6.0 * s, w - 2.0 * pad, 3.0 * s);
        c.fill_round(bar, 1.5 * s, th.hairline);
        c.fill_round(
            rect(bar.x, bar.y, bar.w * (left / q.total.max(0.1)), bar.h),
            1.5 * s,
            HOLD,
        );
        let y = r.bottom() - pad - 32.0 * s;
        let half = (w - 2.0 * pad - 8.0 * s) / 2.0;
        let (no, yes) = (
            rect(r.x + pad, y, half, 32.0 * s),
            rect(r.x + pad + half + 8.0 * s, y, half, 32.0 * s),
        );
        c.fill_round(no, 16.0 * s, th.ink.a(0.08));
        let bf = font(13.0 * s, 600);
        c.text_center(&mut self.fonts, "Don't", bf, no.center(), th.ink);
        // Approve is not live at once, and looks it.
        let ready = now - q.start >= APPROVE_SETTLE;
        c.fill_round(yes, 16.0 * s, BRAND.a(if ready { 1.0 } else { 0.45 }));
        c.text_center(&mut self.fonts, "Approve", bf, yes.center(), WHITE);
        let mut hits = vec![(no, Hit::Deny)];
        if ready {
            hits.push((yes, Hit::Approve));
        }
        Some(Surface {
            key: Key::Confirm,
            rect: c.rect(),
            pixels: Some(c.map),
            interactive: true,
            hits,
        })
    }

    fn companion(&mut self, now: f64, s: f64) -> Option<Surface> {
        let b = &self.buddy;
        let (bounds, _) = self.display_at(b.tip);
        let state = b.state;
        let body = arrow_bounds(b.tip, s, b.tilt);
        let mut area = body.grow(16.0 * s, 16.0 * s);
        for (p, _) in &b.trail {
            area = area.union(&rect(p.x, p.y, 24.0 * s, 24.0 * s));
        }
        if let Some((p, _)) = b.ripple {
            area = area.union(&rect(p.x - 30.0 * s, p.y - 30.0 * s, 60.0 * s, 60.0 * s));
        }
        // The label pill, right of the arrow (left of it at the screen's edge).
        let lf = font(12.0 * s, 600);
        let pill = (!b.label.is_empty() && state != State::Idle && b.confirm.is_none()).then(|| {
            let w = self.fonts.measure(&[(&b.label, lf)], None).0;
            let stop = matches!(state, State::Working | State::Thinking);
            let w = w + 30.0 * s + if stop { 20.0 * s } else { 0.0 };
            let mut r = rect(body.right() + 6.0 * s, body.center().y - 13.0 * s, w, 26.0 * s);
            if r.right() > bounds.right() - 6.0 * s {
                r.x = body.x - 6.0 * s - w;
            }
            (r, stop)
        });
        if let Some((r, _)) = &pill {
            area = area.union(&r.grow(8.0 * s, 8.0 * s));
        }
        let bf = font(13.0 * s, 500);
        let bubble = b.bubble.as_ref().filter(|_| b.confirm.is_none()).map(|q| {
            let max = 280.0 * s;
            let (w, h) = self.fonts.measure(&[(&q.text, bf)], Some(max));
            let mut r = rect(
                body.x + 6.0 * s,
                body.bottom() + 12.0 * s,
                w.min(max) + 24.0 * s,
                h + 16.0 * s,
            );
            if r.right() > bounds.right() - 8.0 * s {
                r.x = (bounds.right() - 8.0 * s - r.w).max(bounds.x);
            }
            if r.bottom() > bounds.bottom() - 8.0 * s {
                r.y = body.y - 12.0 * s - r.h;
            }
            (r, q.shown(now), q.opacity(now), q.says)
        });
        if let Some((r, ..)) = &bubble {
            area = area.union(&r.grow(10.0 * s, 10.0 * s));
        }
        let mut c = Canvas::new(area)?;
        let main = match state {
            State::Paused | State::Waiting => HOLD,
            State::Error => ALERT,
            State::Done => DONE,
            _ => BRAND,
        };
        // The way it came: a ribbon that thins out behind it.
        for (n, w) in b.trail.windows(2).enumerate() {
            let k = 1.0 - (now - w[1].1) / 0.26;
            let mid = |p: Pt| pt(p.x + 8.0 * s, p.y + 8.0 * s);
            let color = if n % 2 == 0 { main } else { LIME };
            c.line(&[mid(w[0].0), mid(w[1].0)], color.a(0.55 * k), 7.0 * k * s);
        }
        // Where it acted: four corners that open around the point.
        if let Some((p, t)) = b.ripple {
            let k = ((now - t) / 0.5).clamp(0.0, 1.0);
            let (d, arm) = ((5.0 + 15.0 * k) * s, 6.0 * s);
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
                let q = pt(p.x + x * d, p.y + y * d);
                let corner = [pt(q.x - x * arm, q.y), q, pt(q.x, q.y - y * arm)];
                c.line(&corner, WHITE.a(0.8 * (1.0 - k)), 4.0 * s);
                c.line(&corner, main.a(1.0 - k), 2.2 * s);
            }
        }
        let shake = if state == State::Error && b.since(now) < 0.4 {
            (now * 60.0).sin() * 2.5 * s
        } else {
            0.0
        };
        let a = arrow(pt(b.tip.x + shake, b.tip.y), s, b.tilt);
        let low = a.outline.map(|p| pt(p.x, p.y + 1.5 * s));
        c.stroke_shape(&low, BLACK.a(0.16), 7.0 * s);
        c.stroke_shape(&a.outline, WHITE, 5.6 * s);
        // One half lit, one in the brand's colour. The state recolours both.
        let lit = if main == BRAND { LIME } else { main };
        for (half, color) in [(&a.left, main), (&a.right, lit)] {
            c.stroke_shape(half, color, 2.0 * s);
            c.fill_shape(half, color);
        }
        if main != BRAND {
            c.fill_shape(&a.right, WHITE.a(0.35));
        }
        if state != State::Idle {
            self.badge(&mut c, a.badge, main, now, s);
        }
        let mut hits = Vec::new();
        if let Some((r, stop)) = pill {
            c.shadow(r, 8.0 * s, 5.0 * s, 0.22);
            c.fill_round(r, 8.0 * s, NIGHT.a(0.95));
            c.stroke_round(r.grow(-0.5, -0.5), 8.0 * s, WHITE.a(0.14), 1.0);
            let d = 7.0 * s;
            c.fill_oval(rect(r.x + 10.0 * s, r.center().y - d / 2.0, d, d), lit);
            let h = self.fonts.measure(&[(&self.buddy.label, lf)], None).1;
            c.text(
                &mut self.fonts,
                &[(&self.buddy.label, lf)],
                pt(r.x + 22.0 * s, r.center().y - h / 2.0),
                WHITE,
                None,
            );
            if stop {
                let q = rect(r.right() - 19.0 * s, r.center().y - 4.5 * s, 9.0 * s, 9.0 * s);
                c.fill_round(q, 2.0 * s, WHITE.a(0.85));
                hits.push((q.grow(6.0 * s, 8.0 * s), Hit::Stop));
            }
        }
        if let Some((r, text, k, says)) = bubble {
            let th = self.theme();
            c.shadow(r, 12.0 * s, 7.0 * s, 0.2 * k);
            c.fill_round(r, 12.0 * s, th.surface.a(0.97 * k));
            c.stroke_round(r.grow(-0.5, -0.5), 12.0 * s, th.hairline.a(k), 1.0);
            c.text(
                &mut self.fonts,
                &[(&text, bf)],
                pt(r.x + 12.0 * s, r.y + 8.0 * s),
                if says { th.ink } else { th.ink2 }.a(k),
                Some(280.0 * s),
            );
        }
        // It can only be clicked where it stands still.
        let interactive = !hits.is_empty() && self.buddy.parked(now);
        Some(Surface {
            key: Key::Buddy,
            rect: c.rect(),
            pixels: Some(c.map),
            interactive,
            hits,
        })
    }

    /// The small disc on the arrow that says what goes on.
    fn badge(&mut self, c: &mut Canvas, m: Pt, main: Rgba, now: f64, s: f64) {
        let disc = |c: &mut Canvas, r: f64, color: Rgba| {
            c.fill_oval(rect(m.x - r * s, m.y - r * s, 2.0 * r * s, 2.0 * r * s), color);
        };
        disc(c, 8.2, WHITE);
        disc(c, 6.8, if main == BRAND { NIGHT } else { main });
        match self.buddy.state {
            State::Listening => {
                // Bars that follow the voice.
                for (i, rest) in [2.6, 4.4, 2.6].into_iter().enumerate() {
                    let i = i as f64;
                    let wave = (now * 9.0 + i * 1.7).sin() * 0.5 + 0.5;
                    let h = (rest + (1.0 + 5.0 * self.buddy.level) * wave).min(9.0) * s;
                    let x = m.x + ((i - 1.0) * 3.0 - 0.9) * s;
                    c.fill_round(rect(x, m.y - h / 2.0, 1.8 * s, h), 0.9 * s, LIME);
                }
            }
            State::Thinking => {
                let turn = now * 6.0;
                let arc: Vec<Pt> = (0..=16)
                    .map(|i| {
                        let a = turn + f64::from(i) / 16.0 * 4.2;
                        pt(m.x + 3.6 * s * a.cos(), m.y + 3.6 * s * a.sin())
                    })
                    .collect();
                c.line(&arc, LIME, 1.9 * s);
            }
            State::Working => {
                // A chevron that drives forward.
                let k = (now * 1.8).fract();
                let x = m.x + (k - 0.5) * 3.0 * s;
                let glow = (k * std::f64::consts::PI).sin() * 0.5 + 0.5;
                c.line(
                    &[
                        pt(x - 1.6 * s, m.y - 3.0 * s),
                        pt(x + 1.6 * s, m.y),
                        pt(x - 1.6 * s, m.y + 3.0 * s),
                    ],
                    LIME.a(glow),
                    2.1 * s,
                );
            }
            State::Paused => {
                for dx in [-2.7, 0.8] {
                    c.fill_round(rect(m.x + dx * s, m.y - 3.0 * s, 1.9 * s, 6.0 * s), 0.8 * s, WHITE);
                }
            }
            State::Error => {
                c.fill_round(rect(m.x - 1.0 * s, m.y - 4.0 * s, 2.0 * s, 4.8 * s), 1.0 * s, WHITE);
                c.fill_oval(rect(m.x - 1.2 * s, m.y + 1.8 * s, 2.4 * s, 2.4 * s), WHITE);
            }
            State::Done => c.line(
                &[
                    pt(m.x - 3.1 * s, m.y + 0.2 * s),
                    pt(m.x - 0.8 * s, m.y + 2.5 * s),
                    pt(m.x + 3.3 * s, m.y - 2.4 * s),
                ],
                WHITE,
                2.0 * s,
            ),
            State::Waiting => c.text_center(&mut self.fonts, "?", font(10.0 * s, 800), m, WHITE),
            State::Idle => {}
        }
    }
}

fn panel(c: &mut Canvas, r: Rect, radius: f64, th: Theme, s: f64) {
    c.shadow(r, radius, 12.0 * s, 0.26);
    c.fill_round(r, radius, th.surface);
    c.stroke_round(r.grow(-0.5, -0.5), radius, th.hairline, 1.0);
}

fn button(c: &mut Canvas, r: Rect, th: Theme, _s: f64) {
    c.fill_round(r, r.h / 2.0, th.ink.a(0.07));
}

fn cross(c: &mut Canvas, p: Pt, d: f64, color: Rgba, w: f64) {
    c.line(&[pt(p.x - d, p.y - d), pt(p.x + d, p.y + d)], color, w);
    c.line(&[pt(p.x + d, p.y - d), pt(p.x - d, p.y + d)], color, w);
}

fn logo(c: &mut Canvas, p: Pt, s: f64, color: Rgba) {
    c.fill_shape(&arrow(p, s, 0.0).outline, color);
}

fn pill(c: &mut Canvas, f: &mut Fonts, text: &str, r: Rect, color: Rgba, s: f64) {
    c.shadow(r, 7.0 * s, 4.0 * s, 0.25);
    c.fill_round(r, 7.0 * s, color);
    c.stroke_round(r, 7.0 * s, WHITE.a(0.85), 1.0 * s);
    // Every label wears the app's mark, so a page cannot pass one off as its own.
    logo(c, pt(r.x + 8.0 * s, r.center().y - 6.5 * s), 0.6 * s, WHITE);
    let font = font(12.5 * s, 600);
    let h = f.measure(&[(text, font)], None).1;
    let ink = if color.0 * 0.3 + color.1 * 0.59 + color.2 * 0.11 > 0.82 {
        hex(0x15171C)
    } else {
        WHITE
    };
    c.text(
        f,
        &[(text, font)],
        pt(r.x + 26.0 * s, r.center().y - h / 2.0),
        ink,
        None,
    );
}

fn pill_size(f: &mut Fonts, text: &str, s: f64) -> (f64, f64) {
    let (w, h) = f.measure(&[(text, font(12.5 * s, 600))], None);
    (w + 38.0 * s, (h + 8.0 * s).max(22.0 * s))
}

/// Where the label of a drawing goes: beside it, below or above at the edges.
fn label_rect(i: &Item, size: (f64, f64), b: Rect, s: f64) -> Rect {
    let (w, h) = size;
    let p = &i.place;
    let mut r = match i.shape.as_str() {
        "arrow" | "line" => {
            let (a, z) = (
                p.points.first().copied().unwrap_or(p.anchor),
                p.points.last().copied().unwrap_or(p.anchor),
            );
            let y = if a.y <= z.y { a.y - h - 8.0 * s } else { a.y + 8.0 * s };
            rect(a.x - w / 2.0, y, w, h)
        }
        "step" => {
            let left = rect(p.anchor.x - 19.0 * s - w, p.anchor.y - h / 2.0, w, h);
            if left.x >= b.x + 8.0 * s {
                left
            } else {
                rect(p.anchor.x + 19.0 * s, p.anchor.y - h / 2.0, w, h)
            }
        }
        "label" => rect(p.anchor.x - w / 2.0, p.anchor.y, w, h),
        _ => {
            let side = rect(p.rect.right() + 10.0 * s, p.rect.center().y - h / 2.0, w, h);
            let below = rect(p.rect.center().x - w / 2.0, p.rect.bottom() + 8.0 * s, w, h);
            if side.right() <= b.right() - 8.0 * s {
                side
            } else if below.bottom() <= b.bottom() - 8.0 * s {
                below
            } else {
                rect(below.x, p.rect.y - h - 8.0 * s, w, h)
            }
        }
    };
    r.x = r.x.clamp(b.x + 4.0, (b.right() - w - 4.0).max(b.x + 4.0));
    r.y = r.y.clamp(b.y + 4.0, (b.bottom() - h - 4.0).max(b.y + 4.0));
    r
}

fn draw_item(c: &mut Canvas, f: &mut Fonts, i: &Item, now: f64, bounds: Rect, s: f64) {
    let alpha = i.opacity(now);
    if alpha < 0.004 {
        return;
    }
    let k = i.progress(now);
    let color = draw_color(i.color.as_deref()).a(alpha);
    let w = i.line_width() * s;
    let text = i.text.clone().unwrap_or_default();
    match i.shape.as_str() {
        "step" => {
            let grow = if k < 0.7 {
                0.6 + 0.48 * k / 0.7
            } else {
                1.08 - 0.08 * (k - 0.7) / 0.3
            };
            let d = 26.0 * s * grow;
            let r = rect(i.place.anchor.x - d / 2.0, i.place.anchor.y - d / 2.0, d, d);
            c.shadow(r, d / 2.0, 4.0 * s, 0.3 * alpha);
            c.fill_oval(r, color);
            c.stroke_oval(r, WHITE.a(alpha), 2.0 * s);
            c.text_center(
                f,
                &i.step.to_string(),
                font(13.0 * s * grow, 700),
                r.center(),
                WHITE.a(alpha),
            );
        }
        "label" => {}
        "text" => {
            let p = i.place.anchor;
            logo(c, pt(p.x, p.y - 7.0 * s), 0.6 * s, color);
            let tf = font(15.0 * s, 600);
            let h = f.measure(&[(&text, tf)], None).1;
            let at = pt(p.x + 20.0 * s, p.y - h / 2.0);
            for (dx, dy) in [(1.0, 1.0), (-1.0, 0.0), (0.0, -1.0), (1.0, 0.0)] {
                c.text(
                    f,
                    &[(&text, tf)],
                    pt(at.x + dx * s, at.y + dy * s),
                    BLACK.a(0.4 * alpha),
                    None,
                );
            }
            c.text(f, &[(&text, tf)], at, color, None);
            return;
        }
        "box" | "highlight" => {
            let r = i.place.rect;
            let q = (8.0 * s).min(r.w.min(r.h) / 3.0);
            c.fill_round(r, q, color.a(if i.shape == "highlight" { 0.2 } else { 0.08 } * k));
            c.stroke_round(r, q, color.a(0.28 * k), w + 6.0 * s);
            c.stroke_round(r, q, BLACK.a(0.28 * alpha * k), w + 2.5 * s);
            c.stroke_round(r, q, color.a(k), w);
        }
        "circle" | "ellipse" => {
            let n = i.place.rect;
            let m = n.center();
            let pts: Vec<Pt> = (0..=72)
                .map(|j| {
                    let a = -std::f64::consts::FRAC_PI_2 + std::f64::consts::TAU * f64::from(j) / 72.0;
                    pt(m.x + n.w / 2.0 * a.cos(), m.y + n.h / 2.0 * a.sin())
                })
                .collect();
            glow_line(c, &trim(&pts, k), color, alpha, w, s);
        }
        "marker" => c.line(&trim(&i.polyline(), k), color.a(0.38), w),
        _ => {
            let pts = i.polyline();
            glow_line(c, &trim(&pts, k), color, alpha, w, s);
            if i.shape == "arrow" && k > 0.8 && i.place.points.len() == 2 {
                let (a, b) = (i.place.points[0], i.place.points[1]);
                let from = arrow_control(a, b, i.straight).unwrap_or(a);
                let angle = (b.y - from.y).atan2(b.x - from.x);
                let size = (11.0 + i.line_width() * 1.6) * s;
                let corner = |d: f64| pt(b.x - (angle + d).cos() * size, b.y - (angle + d).sin() * size);
                let spread = std::f64::consts::PI / 7.0;
                let tip = [b, corner(spread), corner(-spread)];
                let g = ((k - 0.8) / 0.2).min(1.0);
                c.stroke_shape(&tip, BLACK.a(0.28 * alpha * g), 2.5 * s);
                c.fill_shape(&tip, color.a(g));
            }
        }
    }
    if !text.is_empty() && (k > 0.6 || i.shape == "label") {
        let size = pill_size(f, &text, s);
        let r = label_rect(i, size, bounds, s);
        pill(c, f, &text, r, color, s);
    }
}

fn glow_line(c: &mut Canvas, pts: &[Pt], color: Rgba, alpha: f64, w: f64, s: f64) {
    c.line(pts, color.a(0.14), w + 10.0 * s);
    c.line(pts, color.a(0.22), w + 6.0 * s);
    c.line(pts, BLACK.a(0.28 * alpha), w + 2.5 * s);
    c.line(pts, color, w);
}

/// The parts of an answer's Markdown the card shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Head(usize, String),
    Para(String),
    Bullet(String),
    Numbered(String, String),
    Code(String),
    Rule,
}

pub fn parse_blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut code: Option<Vec<&str>> = None;
    fn flush(para: &mut Vec<&str>, out: &mut Vec<Block>) {
        if !para.is_empty() {
            out.push(Block::Para(para.join(" ")));
            para.clear();
        }
    }
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") {
            match code.take() {
                Some(c) => out.push(Block::Code(c.join("\n"))),
                None => {
                    flush(&mut para, &mut out);
                    code = Some(vec![]);
                }
            }
            continue;
        }
        if let Some(c) = &mut code {
            c.push(raw);
            continue;
        }
        let digits = line.chars().take_while(char::is_ascii_digit).count();
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if line.is_empty() {
            flush(&mut para, &mut out);
        } else if (1..=3).contains(&hashes) && line[hashes..].starts_with(' ') {
            flush(&mut para, &mut out);
            out.push(Block::Head(hashes, line[hashes..].trim().into()));
        } else if line == "---" || line == "***" {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
        } else if let Some(t) = ["- ", "* ", "• "].iter().find_map(|p| line.strip_prefix(p)) {
            flush(&mut para, &mut out);
            out.push(Block::Bullet(t.trim().into()));
        } else if (1..=3).contains(&digits) && (line[digits..].starts_with(". ") || line[digits..].starts_with(") ")) {
            flush(&mut para, &mut out);
            out.push(Block::Numbered(line[..digits].into(), line[digits + 2..].trim().into()));
        } else {
            para.push(line);
        }
    }
    if let Some(c) = code {
        out.push(Block::Code(c.join("\n")));
    }
    flush(&mut para, &mut out);
    out
}

/// `**bold**`, `*italic*` and `` `code` `` as styled spans.
fn spans(text: &str, size: f64, weight: u16) -> Vec<(String, super::paint::Font)> {
    let base = font(size, weight);
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let Some(i) = rest.find(['*', '`']) else {
            out.push((rest.to_string(), base));
            break;
        };
        let mark = if rest[i..].starts_with("**") {
            "**"
        } else {
            &rest[i..i + 1]
        };
        let after = &rest[i + mark.len()..];
        match after.find(mark) {
            Some(j) if j > 0 && !after.starts_with(' ') => {
                if i > 0 {
                    out.push((rest[..i].to_string(), base));
                }
                let mut f = base;
                match mark {
                    "**" => f.weight = 700,
                    "*" => f.italic = true,
                    _ => f.mono = true,
                }
                out.push((after[..j].to_string(), f));
                rest = &after[j + mark.len()..];
            }
            _ => {
                out.push((rest[..i + mark.len()].to_string(), base));
                rest = after;
            }
        }
    }
    out
}

fn block_spans(b: &Block, s: f64) -> (Vec<(String, super::paint::Font)>, f64) {
    match b {
        Block::Head(l, t) => (spans(t, if *l == 1 { 15.5 } else { 14.0 } * s, 700), 0.0),
        Block::Para(t) => (spans(t, 13.0 * s, 400), 0.0),
        Block::Bullet(t) => (spans(t, 13.0 * s, 400), 14.0 * s),
        Block::Numbered(_, t) => (spans(t, 13.0 * s, 400), 26.0 * s),
        Block::Code(t) => {
            let mut f = font(12.0 * s, 400);
            f.mono = true;
            (vec![(t.clone(), f)], 8.0 * s)
        }
        Block::Rule => (vec![], 0.0),
    }
}

fn refs(v: &[(String, super::paint::Font)]) -> Vec<Span<'_>> {
    v.iter().map(|(t, f)| (t.as_str(), *f)).collect()
}

fn block_height(f: &mut Fonts, b: &Block, width: f64, s: f64) -> f64 {
    let (sp, indent) = block_spans(b, s);
    match b {
        Block::Rule => 1.0,
        Block::Code(_) => f.measure(&refs(&sp), Some(width - 2.0 * indent)).1 + 16.0 * s,
        _ => f.measure(&refs(&sp), Some(width - indent)).1,
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_block(c: &mut Canvas, f: &mut Fonts, b: &Block, p: Pt, width: f64, th: Theme, accent: Rgba, s: f64) {
    let (sp, indent) = block_spans(b, s);
    let line = 13.0 * s * 1.36;
    match b {
        Block::Rule => c.fill_round(rect(p.x, p.y, width, 1.0), 0.0, th.hairline),
        Block::Code(_) => {
            let h = block_height(f, b, width, s);
            c.fill_round(rect(p.x, p.y, width, h), 6.0 * s, th.sunken);
            c.text(
                f,
                &refs(&sp),
                pt(p.x + indent, p.y + 8.0 * s),
                th.ink,
                Some(width - 2.0 * indent),
            );
            return;
        }
        Block::Bullet(_) => c.fill_oval(
            rect(p.x + 2.0 * s, p.y + line / 2.0 - 2.0 * s, 5.0 * s, 5.0 * s),
            accent,
        ),
        Block::Numbered(n, _) => {
            let r = rect(p.x, p.y + line / 2.0 - 9.0 * s, 18.0 * s, 18.0 * s);
            c.fill_oval(r, accent);
            c.text_center(f, n, font(11.0 * s, 700), r.center(), WHITE);
        }
        _ => {}
    }
    c.text(f, &refs(&sp), pt(p.x + indent, p.y), th.ink, Some(width - indent));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::buddy::Bubble;
    use crate::overlay::geom::Placement;
    use serde_json::{Map, Value, json};

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn placed(r: Rect, pts: Vec<Pt>) -> Placement {
        Placement {
            rect: r,
            anchor: pts.first().copied().unwrap_or(pt(r.x, r.y)),
            points: pts,
        }
    }

    /// With DRIVON_SHOTS=<folder>, each scene is also written there as PNGs.
    fn shot(name: &str, s: &mut Scene, now: f64) -> Vec<Surface> {
        let (out, _) = s.frame(now);
        if let Ok(dir) = std::env::var("DRIVON_SHOTS") {
            let (screen, _) = s.displays[0];
            let mut all = tiny_skia::Pixmap::new(screen.w as u32, screen.h as u32).unwrap();
            all.fill(if s.dark {
                tiny_skia::Color::from_rgba8(40, 44, 54, 255)
            } else {
                tiny_skia::Color::from_rgba8(226, 230, 238, 255)
            });
            for x in &out {
                if let Some(p) = &x.pixels {
                    all.draw_pixmap(
                        x.rect.x as i32,
                        x.rect.y as i32,
                        p.as_ref(),
                        &tiny_skia::PixmapPaint::default(),
                        tiny_skia::Transform::identity(),
                        None,
                    );
                }
            }
            all.save_png(format!("{dir}/{name}.png")).unwrap();
        }
        out
    }

    fn scene(w: f64, h: f64, scale: f64) -> Scene {
        let mut s = Scene {
            displays: vec![(rect(0.0, 0.0, w, h), scale)],
            pointer: pt(60.0, 40.0),
            ..Scene::default()
        };
        s.buddy.tip = pt(90.0, 60.0);
        s
    }

    #[test]
    fn every_state_paints() {
        for (i, st) in [
            State::Idle,
            State::Listening,
            State::Thinking,
            State::Working,
            State::Waiting,
            State::Paused,
            State::Error,
            State::Done,
        ]
        .into_iter()
        .enumerate()
        {
            let mut s = scene(420.0, 170.0, 1.5);
            s.buddy.set(
                st,
                if st == State::Working {
                    Some("Clicking Save")
                } else {
                    None
                },
                1.0,
            );
            s.buddy.bubble = Some(Bubble {
                text: "Opening your calendar".into(),
                says: true,
                start: 0.2,
            });
            let out = shot(&format!("state{i}"), &mut s, 1.6);
            let b = out.iter().find(|x| x.key == Key::Buddy).unwrap();
            let p = b.pixels.as_ref().unwrap();
            assert!(p.data().iter().any(|v| *v != 0), "{st:?} is blank");
            assert_eq!(
                b.hits.iter().any(|h| h.1 == Hit::Stop),
                matches!(st, State::Working | State::Thinking)
            );
        }
    }

    #[test]
    fn drawings_paint_once_and_then_only_move() {
        let mut s = scene(900.0, 600.0, 1.0);
        s.buddy.visible = false;
        let add = |s: &mut Scene, shape: &str, a: Value, p: Placement| {
            s.board.add(Item::new(shape, &args(a), p, true, 0.0)).unwrap();
        };
        add(
            &mut s,
            "box",
            json!({"label": "Search here", "keep": true}),
            placed(rect(60.0, 80.0, 180.0, 40.0), vec![]),
        );
        add(
            &mut s,
            "arrow",
            json!({"label": "This one", "keep": true, "color": "blue"}),
            placed(
                rect(300.0, 200.0, 200.0, 100.0),
                vec![pt(300.0, 200.0), pt(500.0, 300.0)],
            ),
        );
        add(
            &mut s,
            "step",
            json!({"n": 2, "label": "Then save", "keep": true, "color": "purple"}),
            placed(rect(387.0, 387.0, 26.0, 26.0), vec![pt(400.0, 400.0)]),
        );
        add(
            &mut s,
            "circle",
            json!({"keep": true, "color": "green"}),
            placed(rect(600.0, 60.0, 120.0, 120.0), vec![]),
        );
        add(
            &mut s,
            "marker",
            json!({"keep": true, "color": "yellow"}),
            placed(
                rect(60.0, 300.0, 200.0, 20.0),
                vec![pt(60.0, 300.0), pt(160.0, 320.0), pt(260.0, 300.0)],
            ),
        );
        add(
            &mut s,
            "text",
            json!({"text": "Bonjour नमस्ते", "keep": true}),
            placed(rect(60.0, 450.0, 26.0, 26.0), vec![pt(60.0, 450.0)]),
        );
        let out = shot("drawings", &mut s, 3.0);
        assert!(out[0].key == Key::Ink && out[0].pixels.is_some() && !out[0].interactive);
        let (again, moving) = s.frame(3.1);
        assert!(again[0].pixels.is_none(), "a still drawing is not painted again");
        assert!(!moving);
        s.board.clear();
        assert!(s.frame(3.2).0.is_empty(), "nothing is left on screen");
    }

    #[test]
    fn an_answer_can_be_copied_inserted_and_closed() {
        let mut s = scene(900.0, 600.0, 1.0);
        s.buddy.visible = false;
        let text = "# Three ways\nUse **bold** or `code`.\n\n- First thing\n- Second thing\n\n1. Do this\n2. Then that\n\n```\ncargo test\n```";
        s.board
            .add(Item::new(
                "answer",
                &args(json!({"text": text})),
                Placement::default(),
                false,
                0.0,
            ))
            .unwrap();
        let out = shot("answer", &mut s, 2.0);
        assert!(out[0].interactive);
        for h in [Hit::Copy(1), Hit::Insert(1), Hit::Close(1)] {
            let r = out[0].hits.iter().find(|x| x.1 == h).expect("a button").0;
            assert!(out[0].rect.contains(r.center()));
        }
        s.dark = true;
        s.dirty = true;
        assert!(shot("answer-dark", &mut s, 2.1)[0].pixels.is_some());
    }

    #[test]
    fn approve_is_not_live_at_once() {
        let mut s = scene(700.0, 400.0, 1.0);
        s.buddy.set(State::Waiting, None, 1.0);
        s.buddy.confirm = Some(Confirm {
            id: "c1".into(),
            summary: "Send the email \"Friday lunch\" to 4 people?".into(),
            total: 10.0,
            start: 1.0,
        });
        let hits = |v: Vec<Surface>| v.into_iter().find(|x| x.key == Key::Confirm).unwrap().hits;
        assert!(!hits(s.frame(1.2).0).iter().any(|h| h.1 == Hit::Approve));
        assert!(hits(shot("confirm", &mut s, 4.0)).iter().any(|h| h.1 == Hit::Approve));
    }

    #[test]
    fn reads_markdown_blocks() {
        let b = parse_blocks("## Hi\none\ntwo\n\n* x\n3) y\n---\n```\na\n\nb\n```");
        assert_eq!(
            b,
            vec![
                Block::Head(2, "Hi".into()),
                Block::Para("one two".into()),
                Block::Bullet("x".into()),
                Block::Numbered("3".into(), "y".into()),
                Block::Rule,
                Block::Code("a\n\nb".into()),
            ]
        );
    }
}
