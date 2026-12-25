//! A computer made of data, for tests: one screen, a few apps, and a list of
//! everything that was done to them.

use std::sync::{Arc, Mutex, MutexGuard};

use freefall_client_core::backend::{Accessibility, AxAction, Capture, Frame, Input};
use freefall_client_core::fakes::{FIXTURE_JPEG, FIXTURE_SIZE};
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{AxElement, DisplayInfo, Mode};

use crate::platform::{App, Focus, Opened, Platform, Points, Target};

#[derive(Debug, Default)]
pub struct World {
    /// What was done, in order: `background click 10,20`, `open app notepad`.
    pub done: Vec<String>,
    pub nodes: Vec<AxNode>,
    pub front: Option<App>,
    pub apps: Vec<App>,
    pub pointer: (f64, f64),
    /// Answers the next posts with these errors, first to last.
    pub errors: Vec<String>,
    /// AT-SPI takes clicks at these points.
    pub pressable: Vec<[f64; 4]>,
    /// What has the keyboard, as AT-SPI says.
    pub focus: Option<Focus>,
    /// How many pictures were taken.
    pub pictures: usize,
    /// The size of the screen that the frame shows.
    pub screen: [f64; 4],
}

#[derive(Clone)]
pub struct Fake(pub Arc<Mutex<World>>);

pub fn app(pid: u32, name: &str) -> App {
    App {
        binding: TargetBinding {
            pid,
            start_time: u64::from(pid) * 10,
        },
        name: name.into(),
    }
}

pub fn node(role: &str, title: &str, owner: &App, rect: [i64; 4]) -> AxNode {
    AxNode {
        role: role.into(),
        title: Some(title.into()),
        label: None,
        placeholder: None,
        id: None,
        value: None,
        enabled: true,
        secure: false,
        owner: Some(owner.binding),
        rect,
        dialog: false,
        children: vec![],
    }
}

impl Default for Fake {
    fn default() -> Self {
        let (notes, browser) = (app(7001, "Notepad"), app(7002, "Browser"));
        Fake(Arc::new(Mutex::new(World {
            front: Some(notes.clone()),
            apps: vec![notes, browser],
            pointer: (100.0, 100.0),
            screen: [0.0, 0.0, f64::from(FIXTURE_SIZE[0]), f64::from(FIXTURE_SIZE[1])],
            ..World::default()
        })))
    }
}

impl Fake {
    pub fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn note(&self, s: String) {
        self.world().done.push(s);
    }
}

struct Hands(Fake, Vec<String>);

impl Capture for Hands {
    fn displays(&self) -> Vec<DisplayInfo> {
        let s = self.0.world().screen;
        vec![DisplayInfo {
            id: 1,
            width_pt: s[2],
            height_pt: s[3],
            scale: 1.0,
            origin: [s[0], s[1]],
        }]
    }
    fn display_bounds(&self, _: u32) -> Option<[f64; 4]> {
        Some(self.0.world().screen)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        let w = self.0.world();
        w.apps
            .iter()
            .map(|a| WindowInfo {
                owner: a.binding,
                rect: w.screen,
                on_screen: true,
            })
            .collect()
    }
    fn grab(&mut self, _: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.0.world().pictures += 1;
        let owner = plan.keep.as_ref().and(self.0.world().apps.first().map(|a| a.binding));
        Ok(Frame {
            jpeg: FIXTURE_JPEG.to_vec(),
            width: FIXTURE_SIZE[0],
            height: FIXTURE_SIZE[1],
            owner,
            changed: Some(vec![]),
            spots: vec![],
        })
    }
}

impl Accessibility for Hands {
    fn tree(&mut self, target: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
        let nodes = self.0.world().nodes.clone();
        Ok(nodes.into_iter().filter(|n| n.owner == Some(target)).collect())
    }
    fn act(&mut self, _: TargetBinding, e: &AxElement, a: &AxAction) -> Result<&'static str, String> {
        self.0
            .note(format!("ax {a:?} {}", e.title.as_deref().unwrap_or_default()));
        Ok("ax-press")
    }
}

impl Input for Hands {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn post(&mut self, ev: &[PlannedEvent], mode: Mode, target: Option<TargetBinding>) -> Result<&'static str, String> {
        let mut w = self.0.world();
        if !w.errors.is_empty() {
            return Err(w.errors.remove(0));
        }
        let name = w
            .apps
            .iter()
            .find(|a| Some(a.binding) == target)
            .map_or("front".to_string(), |a| a.name.clone());
        let what: Vec<String> = ev.iter().map(ToString::to_string).collect();
        w.done.push(format!("{} {name}: {}", mode.as_str(), what.join(", ")));
        Ok("pid-events")
    }
    fn held(&self) -> Vec<String> {
        self.1.clone()
    }
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.0.note("release".into());
        Ok(vec![])
    }
}

impl Points for Hands {
    fn click(&mut self, x: f64, y: f64, _: TargetBinding) -> Option<&'static str> {
        let hit = self
            .0
            .world()
            .pressable
            .iter()
            .any(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3]);
        hit.then(|| {
            self.0.note(format!("press at {x:.0},{y:.0}"));
            "ax-press"
        })
    }
    fn type_text(&mut self, _: &str, _: TargetBinding) -> Option<&'static str> {
        None
    }
    fn focus(&mut self) -> Option<Focus> {
        self.0.world().focus.clone()
    }
    fn at(&mut self, x: f64, y: f64) -> Option<Focus> {
        let world = self.0.world();
        let hit = world.nodes.iter().find(|n| {
            let [l, t, w, h] = n.rect.map(|v| v as f64);
            x >= l && x < l + w && y >= t && y < t + h
        })?;
        Some(Focus {
            role: hit.role.clone(),
            title: hit.title.clone().unwrap_or_default(),
            ..Focus::default()
        })
    }
}

impl Platform for Fake {
    fn capture(&self, _: Option<TargetBinding>) -> Result<Box<dyn Capture>, String> {
        Ok(Box::new(Hands(self.clone(), vec![])))
    }
    fn accessibility(&self, _: bool) -> Result<Box<dyn Accessibility>, String> {
        Ok(Box::new(Hands(self.clone(), vec![])))
    }
    fn input(&self) -> Result<Box<dyn Input>, String> {
        Ok(Box::new(Hands(self.clone(), vec![])))
    }
    fn points(&self) -> Result<Box<dyn Points>, String> {
        Ok(Box::new(Hands(self.clone(), vec![])))
    }
    fn start_time(&self, pid: u32) -> Option<u64> {
        let w = self.world();
        w.apps
            .iter()
            .find(|a| a.binding.pid == pid)
            .map(|a| a.binding.start_time)
    }
    fn frontmost(&self) -> Option<App> {
        self.world().front.clone()
    }
    fn owner_at(&self, _: f64, _: f64) -> Option<App> {
        self.world().front.clone()
    }
    fn find_app(&self, name: &str) -> Option<App> {
        self.world()
            .apps
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .cloned()
    }
    fn activate(&self, a: TargetBinding) -> bool {
        let mut w = self.world();
        w.front = w.apps.iter().find(|x| x.binding == a).cloned();
        w.front.is_some()
    }
    fn pointer(&self) -> (f64, f64) {
        self.world().pointer
    }
    fn open(&self, what: &Target, front: bool) -> Result<Opened, String> {
        let app = match what {
            Target::App(n) => Some(self.find_app(n).ok_or("open_not_found")?),
            _ => None,
        };
        self.note(format!("open {what:?}"));
        if let (Some(a), true) = (&app, front) {
            self.activate(a.binding);
        }
        Ok(Opened { kind: what.kind(), app })
    }
    fn copy_png(&self, png: &[u8]) -> Result<(), String> {
        self.note(format!("copy {} bytes", png.len()));
        Ok(())
    }
    fn windows_of(&self, _: TargetBinding) -> Vec<[f64; 4]> {
        vec![self.world().screen]
    }
}
