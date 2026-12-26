//! One X11 display for the remote screen: its picture, its mouse and keys (XTEST) and its clipboard, and the own
//! virtual desktop of a Linux computer (docs/codebot/linux-remote-desktop.md). The rules of the viewer's mouse and
//! keyboard are the ones of the Windows host (`codebot_screen_windows`).
#![cfg(target_os = "linux")]

mod clipboard;
mod keys;
mod screen;
pub mod service;
mod share;
pub mod virtual_desktop;

pub use clipboard::Clipboard;
pub use codebot_screen_windows::event::{Event, event_of};
pub use screen::{Frame, Screen, StreamHandle, start_stream};
pub use share::Share;
