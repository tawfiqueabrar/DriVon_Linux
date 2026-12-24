//! The drawings on screen: what is there, how long it stays, what makes room.

use serde_json::{Map, Value};

use super::geom::{Placement, Pt, Rect, arrow_control, length, quad, smooth};

pub const MAX_ON_SCREEN: usize = 24;
pub const MAX_KEPT: usize = 8;
/// Seconds a drawing stays before it fades, unless kept.
pub const LIFE: f64 = 6.0;
const FADE_IN: f64 = 0.15;
pub const FADE_OUT: f64 = 0.8;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub serial: u64,
    /// The name the model gave it (`@id`).
    pub name: Option<String>,
    pub shape: String,
    pub text: Option<String>,
    pub color: Option<String>,
    pub width: Option<f64>,
    pub straight: bool,
    pub step: i64,
    pub place: Placement,
    /// It names an element or a point (a card then gets a connector).
    pub anchored: bool,
    pub start: f64,
    pub until: f64,
    pub draw_time: f64,
}

impl Item {
    pub fn new(shape: &str, a: &Map<String, Value>, place: Placement, anchored: bool, now: f64) -> Item {
        let s = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_string);
        let keep = a.get("keep").and_then(Value::as_bool).unwrap_or(false) || shape == "answer";
        let speed = a.get("speed").and_then(Value::as_f64).unwrap_or(match shape {
            "marker" => 900.0,
            "stroke" => 1400.0,
            _ => 700.0,
        });
        let draw_time = if is_ink(shape) {
            (length(&place.points) / speed.max(1.0)).clamp(0.2, 6.0)
        } else {
            0.45
        };
        Item {
            serial: 0,
            name: s("id"),
            shape: shape.into(),
            text: s("text").or_else(|| s("label")),
            color: s("color"),
            width: a.get("width").and_then(Value::as_f64),
            straight: a.get("straight").and_then(Value::as_bool).unwrap_or(false),
            step: a.get("n").and_then(Value::as_i64).unwrap_or(1),
            place,
            anchored,
            start: now,
            until: if keep { f64::INFINITY } else { now + draw_time + LIFE },
            draw_time,
        }
    }

    pub fn keep(&self) -> bool {
        self.until == f64::INFINITY
    }

    pub fn is_card(&self) -> bool {
        matches!(self.shape.as_str(), "card" | "answer")
    }

    pub fn opacity(&self, t: f64) -> f64 {
        let shown = ((t - self.start) / FADE_IN).clamp(0.0, 1.0);
        let left = if self.keep() {
            1.0
        } else {
            ((self.until + FADE_OUT - t) / FADE_OUT).clamp(0.0, 1.0)
        };
        shown * left
    }

    pub fn progress(&self, t: f64) -> f64 {
        let u = ((t - self.start) / self.draw_time.max(1e-6)).clamp(0.0, 1.0);
        if is_ink(&self.shape) {
            u
        } else {
            1.0 - (1.0 - u).powi(3)
        }
    }

    /// It changes between now and the next frame.
    pub fn moving(&self, t: f64) -> bool {
        t < self.start + self.draw_time.max(FADE_IN) + 0.05 || (!self.keep() && t > self.until)
    }

    pub fn gone(&self, t: f64) -> bool {
        t > self.until + FADE_OUT
    }

    pub fn line_width(&self) -> f64 {
        self.width.unwrap_or(match self.shape.as_str() {
            "marker" => 16.0,
            "arrow" | "stroke" | "pen" => 3.5,
            _ => 3.0,
        })
    }

    /// The outline as a polyline (closed shapes are painted from the rect).
    pub fn polyline(&self) -> Vec<Pt> {
        let p = &self.place.points;
        match self.shape.as_str() {
            "arrow" if p.len() == 2 => match arrow_control(p[0], p[1], self.straight) {
                Some(c) => quad(p[0], c, p[1]),
                None => p.clone(),
            },
            "stroke" | "pen" | "marker" => smooth(p),
            _ => p.clone(),
        }
    }
}

pub fn is_ink(shape: &str) -> bool {
    matches!(shape, "pen" | "marker" | "stroke")
}

#[derive(Debug, Default)]
pub struct Board {
    pub items: Vec<Item>,
    next: u64,
    /// The user turned drawing off for now.
    pub paused: bool,
}

impl Board {
    /// Add a drawing; one with the same name replaces it. The oldest drawing
    /// that is not kept makes room.
    pub fn add(&mut self, mut item: Item) -> Result<u64, String> {
        if self.paused {
            return Err("draw_paused: the user turned drawing off".into());
        }
        let same = item
            .name
            .as_ref()
            .and_then(|n| self.items.iter().position(|i| i.name.as_ref() == Some(n)));
        let kept = self.items.iter().filter(|i| i.keep()).count();
        if item.keep() && kept >= MAX_KEPT && !same.is_some_and(|i| self.items[i].keep()) {
            return Err(format!(
                "draw_limit: at most {MAX_KEPT} kept drawings; erase some first"
            ));
        }
        self.next += 1;
        item.serial = self.next;
        if let Some(i) = same {
            self.items[i] = item;
            return Ok(self.next);
        }
        while self.items.len() >= MAX_ON_SCREEN {
            match self.items.iter().position(|i| !i.keep()) {
                Some(i) => self.items.remove(i),
                None => return Err(format!("draw_limit: {MAX_ON_SCREEN} drawings on screen; clear first")),
            };
        }
        self.items.push(item);
        Ok(self.next)
    }

    pub fn erase_named(&mut self, name: &str) {
        self.items.retain(|i| i.name.as_deref() != Some(name));
    }

    pub fn erase_touching(&mut self, r: &Rect) {
        self.items
            .retain(|i| !(i.place.rect.grow(2.0, 2.0).intersects(r) || r.contains(i.place.anchor)));
    }

    pub fn dismiss(&mut self, serial: u64) -> Option<Item> {
        let i = self.items.iter().position(|i| i.serial == serial)?;
        Some(self.items.remove(i))
    }

    /// The names of what was cleared (unnamed drawings are only counted).
    pub fn clear(&mut self) -> Option<Vec<String>> {
        if self.items.is_empty() {
            return None;
        }
        Some(self.items.drain(..).filter_map(|i| i.name).collect())
    }

    pub fn expire(&mut self, t: f64) {
        self.items.retain(|i| !i.gone(t));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(name: Option<&str>, keep: bool) -> Item {
        let mut a = Map::new();
        if let Some(n) = name {
            a.insert("id".into(), json!(n));
        }
        a.insert("keep".into(), json!(keep));
        Item::new("box", &a, Placement::default(), false, 10.0)
    }

    #[test]
    fn fades_after_its_life_unless_kept() {
        let (short, kept) = (item(None, false), item(None, true));
        assert!(!short.gone(15.0) && short.gone(18.0) && !kept.gone(1e9));
        assert_eq!(kept.opacity(1e9), 1.0);
    }

    #[test]
    fn a_name_replaces_and_the_oldest_makes_room() {
        let mut b = Board::default();
        b.add(item(Some("a"), false)).unwrap();
        b.add(item(Some("a"), false)).unwrap();
        assert_eq!(b.items.len(), 1);
        for _ in 0..MAX_ON_SCREEN {
            b.add(item(None, false)).unwrap();
        }
        assert_eq!(b.items.len(), MAX_ON_SCREEN);
        assert!(b.items.iter().all(|i| i.name.is_none()), "the oldest went first");
        for _ in 0..MAX_KEPT {
            b.add(item(None, true)).unwrap();
        }
        assert!(b.add(item(None, true)).unwrap_err().starts_with("draw_limit"));
    }
}
