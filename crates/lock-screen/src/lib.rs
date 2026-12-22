pub mod protocol;
pub mod rules;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::*;
