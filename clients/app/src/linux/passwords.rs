//! Password fields are painted black in the pictures the model gets. This
//! finds those of the app in front.

use std::sync::Arc;
use std::time::Duration;

use freefall_linux::a11y::Atspi;
use freefall_linux::capture::Covers;
use freefall_linux::display::{DisplayServer, server};

use super::pc;

const EVERY: Duration = Duration::from_millis(600);

/// Look for password fields for as long as someone else holds the result.
pub fn watch() -> Covers {
    let covers = Covers::default();
    if server() != DisplayServer::X11 {
        return covers; // places on the screen are not known there
    }
    let out = covers.clone();
    let looking = std::thread::Builder::new()
        .name("password-fields".into())
        .spawn(move || {
            let mut ax = match Atspi::new() {
                Ok(a) => a,
                Err(e) => return eprintln!("password fields cannot be covered: {e}"),
            };
            while Arc::strong_count(&out) > 1 {
                if let Some(w) = pc::front_window() {
                    let found = ax.secrets(w.pid);
                    *out.lock().unwrap_or_else(|e| e.into_inner()) = found;
                }
                std::thread::sleep(EVERY);
            }
        });
    if let Err(e) = looking {
        eprintln!("password fields cannot be covered: {e}");
    }
    covers
}
