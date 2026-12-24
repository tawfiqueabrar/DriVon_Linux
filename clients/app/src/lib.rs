//! DriVon: an open source agent for Linux that sees the screen, listens
//! while you talk, and acts. It is built on Freefall (MIT).

pub mod act;
pub mod audio;
pub mod brainproc;
pub mod clock;
pub mod engine;
pub mod fake;
pub mod hotkey;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod overlay;
pub mod platform;
pub mod providers;
pub mod session;
pub mod store;
