pub mod event;
pub mod h264;
pub mod keyboard;
pub mod keys;
pub mod mouse;
pub mod picture;
pub mod pointer;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
