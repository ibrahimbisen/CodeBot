use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW};
use windows::core::PWSTR;

use super::people::{session_disconnected, session_of_process, token_of_process, user_of_token};
use super::signature::{hash_of, publisher_of};
use super::{Handle, text_of};
use crate::rules::{Caller, plain_path};

fn number(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

pub(crate) fn now() -> u64 {
    number(unsafe { GetSystemTimePreciseAsFileTime() })
}

fn started_at(process: HANDLE) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    unsafe { GetProcessTimes(process, created, exited, kernel, user) }.ok()?;
    Some(number(times[0]))
}

fn program_of(process: HANDLE) -> Option<PathBuf> {
    let mut name = vec![0u16; 32_768];
    let mut length = name.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut length) }.ok()?;
    Some(PathBuf::from(text_of(&name[..length as usize])))
}

pub(crate) fn full_path(path: &Path) -> Option<String> {
    std::fs::canonicalize(path).ok()?.to_str().map(plain_path)
}

pub(crate) fn caller_of(pipe: HANDLE, connected_at: u64) -> Option<(Caller, Handle)> {
    let mut id = 0u32;
    unsafe { GetNamedPipeClientProcessId(pipe, &mut id) }.ok()?;
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, id) }.ok()?);
    let program = program_of(process.0)?;
    let session = session_of_process(id)?;
    let caller = Caller {
        user: user_of_token(token_of_process(process.0)?.0)?,
        program: full_path(&program)?,
        hash: hash_of(&program)?,
        publisher: publisher_of(&program),
        session,
        session_disconnected: session_disconnected(session),
        older_than_connection: started_at(process.0)? <= connected_at,
    };
    Some((caller, process))
}
