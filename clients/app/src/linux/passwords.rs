//! Password fields are painted black in the pictures the model gets. This
//! finds those of the app in front.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use freefall_linux::a11y::Atspi;
use freefall_linux::capture::Covers;
use freefall_linux::display::{DisplayServer, server};

use super::pc;

const EVERY: Duration = Duration::from_millis(600);
/// Looking takes the app's time as well: at most a tenth of it.
const SHARE: u32 = 10;
const LONGEST: Duration = Duration::from_millis(2500);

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
                Err(e) => {
                    out.looked.store(u64::MAX, Ordering::SeqCst);
                    return eprintln!("password fields cannot be covered: {e}");
                }
            };
            let (mut looked, mut next) = (None, Instant::now());
            while Arc::strong_count(&out) > 1 {
                std::thread::sleep(Duration::from_millis(30));
                // No new picture, no new field to hide.
                let picture = out.changes.load(Ordering::SeqCst);
                if looked.is_some_and(|(p, _)| p == picture) {
                    continue;
                }
                let Some(w) = pc::front_window() else {
                    out.looked.store(picture, Ordering::SeqCst);
                    continue;
                };
                let same = looked.is_some_and(|(_, id)| id == w.id);
                if same && Instant::now() < next {
                    continue;
                }
                let start = Instant::now();
                looked = Some((picture, w.id));
                match ax.secrets(w.pid) {
                    Some(found) => *out.areas.lock().unwrap_or_else(|e| e.into_inner()) = found,
                    // Its fields are still where they were. Look again later.
                    None => looked = Some((u64::MAX, w.id)),
                }
                out.looked.store(picture, Ordering::SeqCst);
                next = Instant::now() + (start.elapsed() * SHARE).clamp(EVERY, LONGEST);
            }
        });
    if let Err(e) = looking {
        eprintln!("password fields cannot be covered: {e}");
    }
    covers
}
