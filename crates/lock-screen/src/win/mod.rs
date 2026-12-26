#![allow(unsafe_code)]

mod before;
mod caller;
mod desktop;
#[cfg(feature = "host")]
pub mod host;
mod install;
mod link;
mod package;
mod people;
mod pipe;
mod service;
mod setup;
mod sign;
mod signature;
mod spawn;
mod update;

use std::path::PathBuf;
use std::process::ExitCode;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

use crate::release::{RELEASE_KEY, key_of};
use crate::rules::{ALLOWED_FILE, Allowed, FOLDER_NAME, SERVICE_PROGRAM};

pub use link::{Failure, Link};
pub use setup::{SetupError, State, before_sign_in_state, change, change_before_sign_in, state, wake};

pub(crate) struct Handle(pub HANDLE);

unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn text_of(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

pub(crate) fn code_of(error: &windows::core::Error) -> String {
    format!("{:#010X}", error.code().0 as u32)
}

pub(crate) fn installed_folder() -> Option<PathBuf> {
    let found = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) }.ok()?;
    let folder = unsafe { found.to_string() }.ok();
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(found.0.cast_const().cast())) };
    folder.map(|folder| PathBuf::from(folder).join(FOLDER_NAME))
}

pub(crate) fn installed_program() -> Option<PathBuf> {
    installed_folder().map(|folder| folder.join(SERVICE_PROGRAM))
}

pub(crate) fn allowed_now() -> Option<Allowed> {
    let bytes = std::fs::read(installed_folder()?.join(ALLOWED_FILE)).ok()?;
    Allowed::from_json(&serde_json::from_slice(&bytes).ok()?)
}

pub fn program() -> ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["service"] => service::run(),
        ["desktop"] => desktop::run(),
        ["install"] => install::run(install::install),
        ["remove"] => install::run(install::remove),
        ["before-sign-in-on", file, digest] => install::run(|| {
            let app = allowed_now().ok_or("turn on access while the computer is locked first")?.app;
            let folder = std::path::Path::new(&app).parent().ok_or("the folder of the app was not found")?;
            before::enroll(&before::record_of(std::path::Path::new(file), digest)?, folder)
        }),
        ["before-sign-in-off"] => install::run(before::withdraw),
        ["check"] if key_of(RELEASE_KEY).is_some() => ExitCode::SUCCESS,
        ["verify", folder] => setup::verify(std::path::Path::new(folder)),
        _ => ExitCode::from(2),
    }
}
