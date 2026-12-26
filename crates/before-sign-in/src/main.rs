//! `codebot-before-sign-in.exe service`: the Windows service that the lock screen service starts and stops.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
mod service;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    match words.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["service"] => service::run(),
        ["check"] => std::process::ExitCode::SUCCESS,
        _ => std::process::ExitCode::from(2),
    }
}

#[cfg(not(windows))]
fn main() {}
