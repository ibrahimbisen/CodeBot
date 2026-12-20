#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    codebot_lock_screen::program()
}

#[cfg(not(windows))]
fn main() {}
