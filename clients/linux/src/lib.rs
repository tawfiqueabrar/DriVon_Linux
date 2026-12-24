//! What DriVon needs from a Linux desktop: pictures of the screen, mouse and
//! keyboard input, the user's own input, and what apps say about their
//! buttons and fields. X11 directly, Wayland through its portals. Grown out
//! of Freefall's Linux client (MIT).

pub mod a11y;
pub mod capture;
pub mod display;
pub mod frame;
pub mod input;
pub mod keysyms;
pub mod monitor;
pub mod portal;
pub mod proc;
pub mod pw;
pub mod wayland;
pub mod x11;
pub mod xtest;
