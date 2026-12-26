#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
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
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../tauri-shell/src/remote_screen/stream.rs"]
mod stream;
#[cfg(target_os = "macos")]
#[path = "../../tauri-shell/src/remote_screen/video.rs"]
mod video;

#[cfg(target_os = "macos")]
mod net;
#[cfg(target_os = "macos")]
mod screen;
#[cfg(target_os = "macos")]
mod serve;
#[cfg(target_os = "macos")]
mod split;

#[cfg(target_os = "macos")]
use jpeg::jpeg_size;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    serve::main()
}

#[cfg(not(target_os = "macos"))]
fn main() {}
