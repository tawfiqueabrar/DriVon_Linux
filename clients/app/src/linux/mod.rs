//! The Linux side of the app. Everything here is thin: what to do is
//! decided in the modules above, which run in tests without a desktop.

pub mod app;
pub mod apps;
pub mod autostart;
pub mod desktop;
pub mod host;
pub mod http;
pub mod instance;
pub mod overlay;
pub mod passwords;
pub mod pc;
pub mod points;
pub mod shortcuts;
pub mod vault;
pub mod voice;
pub mod wake;
pub mod windows;
