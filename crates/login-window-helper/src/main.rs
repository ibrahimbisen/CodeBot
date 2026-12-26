//! `codebot-login-window`: the LaunchAgent that launchd starts, as root, when the login window of this Mac shows (after
//! a restart and after a sign-out) and ends at the sign-in. It connects as this computer, lets the owner see the login
//! window and type on it, and does nothing else (`codebot_preboot_host`). Nothing on this Mac talks to it.
//!
//! `serve` is what launchd runs. `permissions` prints what macOS allows this program; `ask-permissions` shows the
//! system questions for it. The app runs these two as the signed-in user.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
// The screen code of the app (included below) is calls of macOS.
#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/hands.rs"]
mod hands;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/input.rs"]
mod input;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/jpeg.rs"]
mod jpeg;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/keyboard.rs"]
mod keyboard;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../tauri-shell/src/remote_screen/lock.rs"]
mod lock;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/native_guard.rs"]
mod native_guard;
// Its test picture is for the app only.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../tauri-shell/src/remote_screen/stream.rs"]
mod stream;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/video.rs"]
mod video;

#[cfg(target_os = "macos")]
mod screen;
#[cfg(target_os = "macos")]
mod serve;

#[cfg(target_os = "macos")]
use jpeg::jpeg_size;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    serve::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {}
