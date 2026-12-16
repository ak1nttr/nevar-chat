//! Screen sharing: capture a screen or window, encode it on the graphics card, and send it
//! to the people watching. See `sharer` for the whole pipeline.

pub mod sources;
pub mod transport;
pub mod wire;
#[cfg(windows)]
pub mod gpu;
#[cfg(windows)]
pub mod capture;
#[cfg(windows)]
pub mod encoder;
#[cfg(windows)]
pub mod sharer;
