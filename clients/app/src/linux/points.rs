//! Clicks and types through AT-SPI at a point of the screen. The user's
//! pointer and the app in front stay as they are.

use freefall_client_core::privacy::TargetBinding;
use freefall_linux::a11y::{Atspi, Obj, Seen};
use freefall_linux::display::{DisplayServer, server};
use freefall_linux::proc;

use super::{desktop, pc};
use crate::platform::{Focus, Points};

pub struct LinuxPoints {
    ax: Atspi,
    /// The text field the last click was in.
    field: Option<(Obj, u32)>,
}

impl LinuxPoints {
    pub fn new() -> Result<LinuxPoints, String> {
        Ok(LinuxPoints {
            ax: Atspi::new()?,
            field: None,
        })
    }
}

fn focus(s: Seen, title: String) -> Focus {
    Focus {
        role: s.role.into(),
        title: s.title,
        context: (!title.is_empty()).then_some(title),
        program: proc::program(s.pid),
    }
}

impl Points for LinuxPoints {
    fn click(&mut self, x: f64, y: f64, target: TargetBinding) -> Option<&'static str> {
        self.field = None;
        let (via, field) = self.ax.press_at(target, x, y)?;
        self.field = field.map(|f| (f, target.pid));
        Some(via)
    }

    fn type_text(&mut self, text: &str, target: TargetBinding) -> Option<&'static str> {
        let (o, pid) = self.field.clone()?;
        (pid == target.pid && self.ax.type_into(&o, text)).then_some("ax-value")
    }

    fn focus(&mut self) -> Option<Focus> {
        if server() == DisplayServer::X11 {
            let w = pc::front_window()?;
            let title = desktop::x()?.title(w.id);
            return self.ax.focused(w.pid).map(|s| focus(s, title));
        }
        let (pid, _) = self.ax.active_pid()?;
        self.ax.focused(pid).map(|s| focus(s, String::new()))
    }

    fn at(&mut self, x: f64, y: f64) -> Option<Focus> {
        let w = pc::window_at(x, y).filter(|w| w.pid != std::process::id())?;
        let title = desktop::x()?.title(w.id);
        self.ax.at(w.pid, x, y).map(|s| focus(s, title))
    }
}
