//! The companion: a small arrow that rests by the pointer, flies to where the
//! agent acts, and says what it is doing.

use super::geom::{Pt, Rect, along, pt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Listening,
    Thinking,
    Working,
    Waiting,
    Paused,
    Error,
    Done,
}

impl State {
    /// The brain's label words.
    pub fn from_label(l: &str) -> State {
        match l {
            "Listening" => State::Listening,
            "Thinking" => State::Thinking,
            "Working" => State::Working,
            "Paused" => State::Paused,
            "Waiting for you" => State::Waiting,
            _ => State::Idle,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            State::Idle => "",
            State::Listening => "Listening",
            State::Thinking => "Thinking",
            State::Working => "Working",
            State::Waiting => "Waiting for you",
            State::Paused => "Paused",
            State::Error => "Error",
            State::Done => "Done",
        }
    }
}

/// A line the companion shows in a bubble: what it heard, or what it says.
#[derive(Debug, Clone, PartialEq)]
pub struct Bubble {
    pub text: String,
    pub says: bool,
    pub start: f64,
}

impl Bubble {
    fn per_char(&self) -> f64 {
        0.022_f64.min(0.9 / self.text.chars().count().max(1) as f64)
    }

    fn typed(&self) -> f64 {
        (0.022 * self.text.chars().count() as f64).min(0.9)
    }

    fn fade_start(&self) -> f64 {
        let words = self.text.split_whitespace().count() as f64;
        // What it heard goes away too, once nothing new is heard.
        self.start
            + if self.says {
                self.typed() + 3.0 + 0.04 * words
            } else {
                4.0
            }
    }

    /// The text shown so far: what it says is typed out.
    pub fn shown(&self, t: f64) -> String {
        if !self.says {
            return self.text.clone();
        }
        let per = self.per_char();
        self.text
            .chars()
            .take(((t - self.start) / per).max(0.0) as usize)
            .collect()
    }

    pub fn opacity(&self, t: f64) -> f64 {
        (1.0 - (t - self.fade_start()) / 0.35).clamp(0.0, 1.0)
    }

    pub fn moving(&self, t: f64) -> bool {
        (self.says && t < self.start + self.typed() + 0.05) || t > self.fade_start()
    }
}

/// A confirmation: nothing runs until Approve is pressed; the countdown ends in "no".
#[derive(Debug, Clone, PartialEq)]
pub struct Confirm {
    pub id: String,
    pub summary: String,
    pub total: f64,
    pub start: f64,
}

/// An approval sooner than this after the card appears is not one: the click
/// was meant for what was there before.
pub const APPROVE_SETTLE: f64 = 0.5;

impl Confirm {
    pub fn remaining(&self, t: f64) -> f64 {
        (self.total - (t - self.start)).max(0.0)
    }
}

#[derive(Debug, Clone)]
struct Flight {
    path: Vec<Pt>,
    start: f64,
    time: f64,
}

#[derive(Debug, Clone)]
pub struct Buddy {
    pub state: State,
    pub label: String,
    pub tip: Pt,
    /// Degrees, positive leans right.
    pub tilt: f64,
    pub trail: Vec<(Pt, f64)>,
    pub bubble: Option<Bubble>,
    pub confirm: Option<Confirm>,
    pub visible: bool,
    /// It rests next to the pointer; else it stays where it last was.
    pub follow: bool,
    /// 0 to 1, how loud the microphone is.
    pub level: f64,
    flight: Option<Flight>,
    velocity: Pt,
    last: f64,
    changed: f64,
    /// When a finished or failed state goes back to idle.
    reset: Option<f64>,
    /// It waits where it acted until then, before going back to the pointer.
    park: f64,
    pub ripple: Option<(Pt, f64)>,
}

/// Where it rests, right below the pointer (at scale 1).
pub const REST: (f64, f64) = (24.0, 20.0);

impl Default for Buddy {
    fn default() -> Self {
        Buddy {
            state: State::Idle,
            label: String::new(),
            tip: Pt::default(),
            tilt: 0.0,
            trail: vec![],
            bubble: None,
            confirm: None,
            visible: true,
            follow: true,
            level: 0.0,
            flight: None,
            velocity: Pt::default(),
            last: 0.0,
            changed: 0.0,
            reset: None,
            park: 0.0,
            ripple: None,
        }
    }
}

/// `text` in at most `n` characters, cut at a word.
pub fn fit(text: &str, n: usize) -> String {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        return t;
    }
    let cut: String = t.chars().take(n - 1).collect();
    let head = match cut.rfind(' ') {
        Some(i) if i > n / 2 => &cut[..i],
        _ => &cut,
    };
    format!("{}…", head.trim_end())
}

impl Buddy {
    pub fn set(&mut self, state: State, text: Option<&str>, now: f64) {
        if self.state != state {
            self.changed = now;
        }
        self.state = state;
        self.label = text.map_or(state.word().to_string(), str::to_string);
        self.reset = matches!(state, State::Error | State::Done).then_some(now + 4.0);
    }

    pub fn set_label(&mut self, label: &str, detail: Option<&str>, now: f64) {
        let s = State::from_label(label);
        let text = match s {
            State::Working => fit(detail.filter(|d| !d.trim().is_empty()).unwrap_or(label), 28),
            State::Idle => String::new(),
            _ => label.to_string(),
        };
        // A finished or failed state stays readable for its few seconds.
        if s == State::Idle && self.reset.is_some_and(|r| now < r) {
            return;
        }
        self.set(s, Some(&text), now);
    }

    pub fn error(&mut self, text: &str, now: f64) {
        self.set(State::Error, Some(&fit(text, 40)), now);
    }

    pub fn say(&mut self, text: &str, says: bool, now: f64) {
        let text = fit(text, 280);
        if text.is_empty() {
            return;
        }
        // A transcript that grows is typed on from where it was, not again.
        let shown = match &self.bubble {
            Some(b) if says && b.says && b.opacity(now) > 0.0 => {
                let same = b.text.chars().zip(text.chars()).take_while(|(a, b)| a == b).count();
                b.shown(now).chars().count().min(same)
            }
            _ => 0,
        };
        let mut b = Bubble { text, says, start: now };
        b.start -= shown as f64 * b.per_char();
        self.bubble = Some(b);
    }

    /// Fly to `to` along an arc; the time grows with the distance.
    pub fn fly(&mut self, to: Pt, scale: f64, now: f64) {
        let from = self.tip;
        let d = (to.x - from.x).hypot(to.y - from.y);
        if d < 2.0 {
            self.park = now + 1.2;
            return;
        }
        // The command runs at once: the flight only shows it, so it is quick.
        let time = (d / scale / 900.0).clamp(0.55, 1.2) / 2.4;
        let arc = (0.22 * d).min(110.0 * scale);
        let c = pt((from.x + to.x) / 2.0, (from.y + to.y) / 2.0 - arc);
        self.flight = Some(Flight {
            path: super::geom::quad(from, c, to),
            start: now,
            time,
        });
        self.park = now + time + 1.2;
    }

    pub fn trace(&mut self, path: &[Pt], time: f64, now: f64) {
        if path.len() > 1 {
            self.flight = Some(Flight {
                path: path.to_vec(),
                start: now,
                time,
            });
            self.park = now + time + 0.8;
        }
    }

    pub fn flying(&self) -> bool {
        self.flight.is_some()
    }

    /// It stays where it acted (its Stop button can be reached there).
    pub fn parked(&self, now: f64) -> bool {
        self.flight.is_none() && now < self.park
    }

    /// Move on to `now`; true while something on it still moves.
    pub fn advance(&mut self, pointer: Pt, scale: f64, now: f64) -> bool {
        let dt = (now - self.last).clamp(0.0, 0.05);
        self.last = now;
        if self.reset.is_some_and(|r| now >= r) {
            self.set(State::Idle, None, now);
        }
        if self.bubble.as_ref().is_some_and(|b| b.opacity(now) <= 0.0) {
            self.bubble = None;
        }
        self.trail.retain(|(_, t)| now - t < 0.26);
        if self.ripple.is_some_and(|(_, t)| now - t > 0.5) {
            self.ripple = None;
        }
        let before = self.tip;
        if let Some(f) = &self.flight {
            let u = ((now - f.start) / f.time.max(1e-6)).clamp(0.0, 1.0);
            let eased = if u < 0.5 {
                4.0 * u * u * u
            } else {
                1.0 - (-2.0 * u + 2.0).powi(3) / 2.0
            };
            if let Some(p) = along(&f.path, eased) {
                self.tip = p;
            }
            if self.trail.last().is_none_or(|(_, t)| now - t > 0.022) {
                self.trail.push((self.tip, now));
            }
            if u >= 1.0 {
                self.flight = None;
                self.velocity = Pt::default();
                self.ripple = Some((self.tip, now));
            }
        } else if self.follow && now >= self.park {
            // A damped spring towards the resting place.
            let goal = pt(pointer.x + REST.0 * scale, pointer.y + REST.1 * scale);
            let (k, zeta) = (120.0_f64, 0.72);
            let damping = 2.0 * zeta * k.sqrt();
            let steps = 4;
            for _ in 0..steps {
                let h = dt / f64::from(steps);
                self.velocity.x += (k * (goal.x - self.tip.x) - damping * self.velocity.x) * h;
                self.velocity.y += (k * (goal.y - self.tip.y) - damping * self.velocity.y) * h;
                self.tip.x += self.velocity.x * h;
                self.tip.y += self.velocity.y * h;
            }
            if (goal.x - self.tip.x).hypot(goal.y - self.tip.y) < 0.4 && self.velocity.x.hypot(self.velocity.y) < 4.0 {
                self.tip = goal;
                self.velocity = Pt::default();
            }
        }
        let vx = if dt > 0.0 {
            (self.tip.x - before.x) / dt / scale
        } else {
            0.0
        };
        let goal = (vx / 60.0).clamp(-40.0, 40.0);
        self.tilt += (goal - self.tilt) * (dt * 14.0).min(1.0);
        if self.tilt.abs() < 0.3 && goal == 0.0 {
            self.tilt = 0.0;
        }
        before != self.tip
            || self.tilt != 0.0
            || self.flight.is_some()
            || !self.trail.is_empty()
            || self.ripple.is_some()
            || self.confirm.is_some()
            || self.bubble.as_ref().is_some_and(|b| b.moving(now))
            || matches!(self.state, State::Listening | State::Thinking | State::Working)
            || now - self.changed < 0.5
    }

    /// Seconds since the state changed.
    pub fn since(&self, now: f64) -> f64 {
        now - self.changed
    }

    /// The area it may cover this frame, for a stop button hit test.
    pub fn body(&self, scale: f64) -> Rect {
        super::geom::rect(self.tip.x, self.tip.y, 28.0 * scale, 28.0 * scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(b: &mut Buddy, pointer: Pt, from: f64, to: f64) {
        let mut t = from;
        while t < to {
            b.advance(pointer, 1.0, t);
            t += 1.0 / 60.0;
        }
    }

    #[test]
    fn flies_waits_then_returns_to_the_pointer() {
        let mut b = Buddy::default();
        let home = pt(500.0, 500.0);
        run(&mut b, home, 0.0, 3.0);
        assert_eq!(b.tip, pt(524.0, 520.0));
        b.fly(pt(100.0, 100.0), 1.0, 3.0);
        run(&mut b, home, 3.0, 3.6);
        assert_eq!(b.tip, pt(100.0, 100.0), "lands within 0.6 s");
        assert!(b.parked(3.6));
        run(&mut b, home, 3.6, 8.0);
        assert_eq!(b.tip, pt(524.0, 520.0));
        assert!(!b.advance(home, 1.0, 8.02), "at rest nothing is painted again");
    }

    #[test]
    fn a_result_is_readable_before_idle() {
        let mut b = Buddy::default();
        b.set(State::Done, None, 1.0);
        b.set_label("Idle", None, 1.1);
        assert_eq!(b.state, State::Done);
        b.advance(Pt::default(), 1.0, 5.1);
        assert_eq!(b.state, State::Idle);
    }

    #[test]
    fn words_that_grow_are_typed_on_not_again() {
        let mut b = Buddy::default();
        b.say("It printed", true, 1.0);
        b.say("It printed hello world", true, 2.0);
        assert_eq!(b.bubble.as_ref().unwrap().shown(2.0), "It printed");
        b.say("It printed hello world", true, 4.0);
        assert_eq!(b.bubble.as_ref().unwrap().shown(4.0), "It printed hello world");
        b.say("Closing it", true, 5.0);
        assert_eq!(b.bubble.as_ref().unwrap().shown(5.0), "");
    }

    #[test]
    fn fits_at_a_word() {
        assert_eq!(fit("Opening the settings window now", 20), "Opening the…");
        assert_eq!(fit("short", 20), "short");
        assert_eq!(fit("абвгд абвгд абвгд", 8).chars().count(), 6);
    }
}
