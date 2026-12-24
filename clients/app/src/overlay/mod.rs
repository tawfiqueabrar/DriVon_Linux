//! The overlay: the companion that flies where the agent acts, its label and
//! bubble, the confirmation card, and the drawings. Everything here is
//! painted into plain pixel buffers, so it is tested on any OS;
//! `win::overlay` only puts the buffers on the screen.

pub mod board;
pub mod buddy;
pub mod geom;
pub mod paint;
pub mod scene;
