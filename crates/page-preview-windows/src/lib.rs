//! Draws one page to a PNG on Windows, for the agents' `html_preview` (the shell's `page_preview.rs` has the order and
//! the Mac side). Empty on other systems.
//!
//! The web view is a WebView2 of its own, in a message-only window (`HWND_MESSAGE`): Windows never shows such a window,
//! so there is no flash, no focus change and no taskbar entry, and no monitor or unlocked screen is needed. It has its
//! own user data folder and browser process, in private mode. It is not a Tauri web view: no script, no web messages
//! and no host objects of the app. New windows, downloads, permissions, sign-in prompts, client certificates, links to
//! other programs and a second navigation are refused. The page can load resources over the network, as on the Mac.
#![cfg(windows)]
#![allow(unsafe_code)]

mod draw;

pub use draw::{Drawing, Failure, Request, capture};
