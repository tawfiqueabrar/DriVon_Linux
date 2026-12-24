//! Runs one command line on the computer, in the session's mode.
//!
//! Background: AT-SPI first, else messages posted to the app's window;
//! the pointer and the app in front stay the user's. Drive: real input.
//! Dry-run: everything is planned, nothing is posted.

use std::sync::Arc;

use freefall_client_core::backend::{Accessibility, AxAction, Input};
use freefall_client_core::lines::{Button, Line};
use freefall_client_core::plan::{Mapping, plan};
use freefall_client_core::privacy::{TargetBinding, element_table};
use freefall_client_core::protocol::{AxElement, Mode};
use serde_json::{Map, Value, json};

use crate::clock;
use crate::platform::{App, Platform, Points, Target};

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub error: Option<String>,
    pub observed: Map<String, Value>,
    pub at: f64,
    /// The app it went to, for the notes and `ax.query`.
    pub app: Option<App>,
}

impl Outcome {
    pub fn done(via: &str) -> Outcome {
        let mut observed = Map::new();
        observed.insert("via".into(), json!(via));
        Outcome {
            ok: true,
            error: None,
            observed,
            at: clock::now(),
            app: None,
        }
    }

    pub fn fail(why: impl Into<String>) -> Outcome {
        Outcome {
            ok: false,
            error: Some(why.into()),
            ..Outcome::done("none")
        }
    }

    fn with(mut self, k: &str, v: Value) -> Outcome {
        self.observed.insert(k.into(), v);
        self
    }
}

pub struct Actor {
    platform: Arc<dyn Platform>,
    mode: Mode,
    drive_consent: bool,
    /// Private mode: the only app anything may go to.
    bound: Option<App>,
    input: Box<dyn Input>,
    points: Box<dyn Points>,
    ax: Box<dyn Accessibility>,
    /// The app the last command went to: keys follow it.
    last: Option<App>,
    /// The last command typed: the next one may follow at once.
    typed: bool,
    me: u32,
}

/// An element line's element, as the brain saw it.
pub struct Chosen {
    pub element: AxElement,
    pub mapping: Mapping,
}

impl Actor {
    pub fn new(
        platform: Arc<dyn Platform>,
        mode: Mode,
        drive_consent: bool,
        bound: Option<App>,
    ) -> Result<Actor, String> {
        Ok(Actor {
            input: platform.input()?,
            points: platform.points()?,
            ax: platform.accessibility(mode == Mode::Background)?,
            platform,
            mode,
            drive_consent,
            bound,
            last: None,
            typed: false,
            me: std::process::id(),
        })
    }

    pub fn held(&self) -> Vec<String> {
        self.input.held()
    }

    pub fn release(&mut self) -> Vec<String> {
        self.input.let_go().unwrap_or_default()
    }

    fn alive(&self, app: &App) -> bool {
        self.platform.start_time(app.binding.pid) == Some(app.binding.start_time)
    }

    /// The app this command goes to: the bound one, the one under the point,
    /// else the last one used, else the one in front.
    fn target(&self, at: Option<(f64, f64)>) -> Result<Option<App>, String> {
        if let Some((x, y)) = at {
            let owner = self.platform.owner_at(x, y);
            if owner.as_ref().is_some_and(|o| o.binding.pid == self.me) {
                // Never its own windows: no approving itself, no changing its settings.
                return Err("off_target_app: that is DriVon's own window".into());
            }
            if let Some(b) = &self.bound {
                return match owner {
                    Some(o) if o.binding == b.binding => Ok(Some(o)),
                    _ => Err(format!("off_target_app: only {} may be used", b.name)),
                };
            }
            return Ok(owner);
        }
        if let Some(b) = &self.bound {
            return Ok(Some(b.clone()));
        }
        Ok(self
            .last
            .clone()
            .filter(|a| self.alive(a))
            .or_else(|| self.platform.frontmost()))
    }

    pub fn run(&mut self, line: &Line, map: Option<&Mapping>, mode: Option<Mode>) -> Outcome {
        let mode = match mode {
            // Any session may plan a line without running it.
            Some(Mode::DryRun) => Mode::DryRun,
            Some(m) if m != self.mode => return Outcome::fail("mode_unavailable"),
            _ => self.mode,
        };
        match self.checked(line, map, mode) {
            Ok(o) => o,
            Err(e) => Outcome::fail(e),
        }
    }

    /// Typing goes to the window in front, so what the line before it opened (a
    /// dialog, a menu) has to be there first.
    pub fn settle(&mut self, line: &Line) {
        let typed = matches!(line, Line::Type { .. });
        if self.mode == Mode::Drive && !self.typed && (typed || matches!(line, Line::Press { .. })) {
            self.platform.settle();
        }
        self.typed = typed;
    }

    fn checked(&mut self, line: &Line, map: Option<&Mapping>, mode: Mode) -> Result<Outcome, String> {
        if mode == Mode::Guide {
            return Err("bad_command: guide mode never acts".into());
        }
        if mode == Mode::Drive && !self.drive_consent {
            return Err("bad_command: drive needs consent".into());
        }
        if let Line::Open { target } = line {
            return self.open(target, mode);
        }
        let map = match map {
            Some(m) => *m,
            // Keys need no frame; a point does.
            None if line.point().is_none() => Mapping {
                region: [0.0, 0.0, 1.0, 1.0],
                frame: [1, 1],
            },
            None => return Err("no_frame_mapping".into()),
        };
        let events = plan(line, &map)?;
        if mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().take(12).map(ToString::to_string).collect();
            return Ok(Outcome::done("dry-run").with("planned", json!(planned)));
        }
        let at = match line.point() {
            Some((x, y)) => Some(map.to_global(x, y)?),
            None => None,
        };
        if let Line::Drag { x2, y2, .. } = line {
            let end = map.to_global(*x2, *y2)?;
            self.target(Some(end))?;
        }
        let app = self.target(at)?;
        let target = app.as_ref().map(|a| a.binding);
        if mode == Mode::Drive {
            if let Some(b) = &self.bound
                && self.platform.frontmost().is_none_or(|f| f.binding != b.binding)
            {
                self.platform.activate(b.binding);
            }
            if at.is_none() {
                self.platform.hand_over()?;
            }
            let via = self.input.post(&events, mode, self.bound.as_ref().map(|b| b.binding))?;
            let app = app.or_else(|| self.platform.frontmost());
            self.last.clone_from(&app);
            return Ok(Outcome {
                app,
                ..Outcome::done(via)
            });
        }
        let target = target.ok_or("no_target_app")?;
        let direct = match (line, at) {
            (
                Line::Click {
                    button: Button::Left,
                    count: 1,
                    ..
                },
                Some((x, y)),
            ) => self.points.click(x, y, target),
            // A new line or a tab is a key press, which a value cannot hold.
            (Line::Type { text }, None) if !text.contains(['\n', '\t']) => self.points.type_text(text, target),
            _ => None,
        };
        let via = match direct {
            Some(via) => via,
            None => self.input.post(&events, mode, Some(target))?,
        };
        self.last.clone_from(&app);
        Ok(Outcome {
            app,
            ..Outcome::done(via)
        })
    }

    fn open(&mut self, name: &str, mode: Mode) -> Result<Outcome, String> {
        let what = Target::parse(name)?;
        if let Some(b) = &self.bound {
            let same = matches!(&what, Target::App(n) if crate::platform::app_score(&b.name, n) > 0);
            if !same {
                return Err("off_target_app".into());
            }
        }
        if mode == Mode::DryRun {
            return Ok(Outcome::done("dry-run").with("open", json!(what.kind())));
        }
        let opened = self.platform.open(&what, mode == Mode::Drive)?;
        let mut out = Outcome::done("workspace").with("open", json!(opened.kind));
        if mode == Mode::Drive
            && let Some(a) = &opened.app
        {
            out = out.with("opened_app", json!(a.name));
        }
        // What is typed next goes to what was just opened.
        self.last.clone_from(&opened.app);
        out.app = opened.app;
        Ok(out)
    }

    /// `press #N`, `type #N "..."`, `focus #N`: the element is read again
    /// first, and must still be the one the brain saw.
    pub fn run_element(&mut self, action: &AxAction, c: &Chosen, mode: Option<Mode>) -> Outcome {
        match self.element(action, c, mode) {
            Ok(o) => o,
            Err(e) => Outcome::fail(e),
        }
    }

    fn element(&mut self, action: &AxAction, c: &Chosen, mode: Option<Mode>) -> Result<Outcome, String> {
        if mode.is_some_and(|m| m != self.mode && m != Mode::DryRun) {
            return Err("mode_unavailable".into());
        }
        let app = self.target(None)?.ok_or("no_target_app")?;
        let tree = self.ax.tree(app.binding, c.mapping.region, c.mapping.frame)?;
        let (now, _) = element_table(&tree, app.binding, c.mapping.frame);
        let el = &c.element;
        let current = now
            .into_iter()
            .find(|e| {
                (e.role.as_str(), &e.title, &e.label, &e.placeholder, &e.id)
                    == (el.role.as_str(), &el.title, &el.label, &el.placeholder, &el.id)
                    && [e.x - el.x, e.y - el.y, e.w - el.w, e.h - el.h]
                        .iter()
                        .all(|d| d.abs() <= 1)
            })
            .ok_or("stale_target")?;
        if current.enabled == Some(false) && *action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        let seen = json!({"role": current.role, "title": current.title, "label": current.label});
        if self.mode == Mode::DryRun || mode == Some(Mode::DryRun) {
            return Ok(Outcome::done("dry-run").with("element", seen));
        }
        let via = self.ax.act(app.binding, &current, action)?;
        self.last = Some(app.clone());
        Ok(Outcome {
            app: Some(app),
            ..Outcome::done(via).with("element", seen)
        })
    }

    pub fn last_binding(&self) -> Option<TargetBinding> {
        self.last.as_ref().map(|a| a.binding)
    }
}
