use windows::Win32::Foundation::{ERROR_NO_TOKEN, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, LookupAccountNameW, PSID, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_CONNECTSTATE_CLASS, WTS_INFO_CLASS, WTSConnectState, WTSDisconnected, WTSDomainName, WTSFreeMemory, WTSGetActiveConsoleSessionId,
    WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

use super::{Handle, wide};
use crate::rules::{Console, ConsoleUser};

const NO_SESSION: u32 = u32::MAX;

pub(crate) fn sid_text(sid: PSID) -> Option<String> {
    let mut text = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut text) }.ok()?;
    let found = unsafe { text.to_string() }.ok();
    let _ = unsafe { LocalFree(Some(HLOCAL(text.0.cast()))) };
    found
}

pub(crate) fn user_of_token(token: HANDLE) -> Option<String> {
    let mut length = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut length) };
    if length == 0 {
        return None;
    }
    let mut bytes = vec![0u64; (length as usize).div_ceil(8)];
    unsafe { GetTokenInformation(token, TokenUser, Some(bytes.as_mut_ptr().cast()), length, &mut length) }.ok()?;
    let user = unsafe { std::ptr::read(bytes.as_ptr().cast::<TOKEN_USER>()) };
    sid_text(user.User.Sid)
}

pub(crate) fn token_of_process(process: HANDLE) -> Option<Handle> {
    let mut token = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    Some(Handle(token))
}

pub(crate) fn own_user() -> Option<String> {
    user_of_token(token_of_process(unsafe { GetCurrentProcess() })?.0)
}

pub(crate) fn elevated() -> bool {
    let Some(token) = token_of_process(unsafe { GetCurrentProcess() }) else { return false };
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0u32;
    let read = unsafe { GetTokenInformation(token.0, TokenElevation, Some((&raw mut elevation).cast()), size_of::<TOKEN_ELEVATION>() as u32, &mut length) };
    read.is_ok() && elevation.TokenIsElevated != 0
}

pub(crate) fn session_of_process(process: u32) -> Option<u32> {
    let mut session = 0u32;
    unsafe { ProcessIdToSessionId(process, &mut session) }.ok()?;
    Some(session)
}

pub(crate) fn session_disconnected(session: u32) -> bool {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    if unsafe { WTSQuerySessionInformationW(None, session, WTSConnectState, &mut buffer, &mut bytes) }.is_err() || buffer.is_null() {
        return false;
    }
    let state = (bytes as usize >= size_of::<WTS_CONNECTSTATE_CLASS>()).then(|| unsafe { std::ptr::read_unaligned(buffer.0.cast::<WTS_CONNECTSTATE_CLASS>()) });
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    state == Some(WTSDisconnected)
}

pub(crate) fn console() -> Console {
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == NO_SESSION {
        return Console { session: None, user: ConsoleUser::Unknown };
    }
    let mut token = HANDLE::default();
    let user = match unsafe { WTSQueryUserToken(session, &mut token) } {
        Ok(()) => user_of_token(Handle(token).0).map_or(ConsoleUser::Unknown, ConsoleUser::User),
        Err(error) if error.code() == ERROR_NO_TOKEN.to_hresult() => ConsoleUser::Nobody,
        Err(_) => ConsoleUser::Unknown,
    };
    Console { session: Some(session), user }
}

fn session_text(session: u32, what: WTS_INFO_CLASS) -> Option<String> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    unsafe { WTSQuerySessionInformationW(None, session, what, &mut buffer, &mut bytes) }.ok()?;
    let found = unsafe { buffer.to_string() }.ok();
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    found.filter(|text| !text.is_empty())
}

pub(crate) fn sid_of_name(name: &str) -> Option<String> {
    let name = wide(name);
    let (mut length, mut domain_length) = (0u32, 0u32);
    let mut kind = SID_NAME_USE::default();
    let _ = unsafe { LookupAccountNameW(PCWSTR::null(), PCWSTR(name.as_ptr()), None, &mut length, None, &mut domain_length, &mut kind) };
    if length == 0 {
        return None;
    }
    let mut bytes = vec![0u64; (length as usize).div_ceil(8)];
    let mut domain = vec![0u16; domain_length as usize + 1];
    let sid = PSID(bytes.as_mut_ptr().cast());
    unsafe { LookupAccountNameW(PCWSTR::null(), PCWSTR(name.as_ptr()), Some(sid), &mut length, Some(PWSTR(domain.as_mut_ptr())), &mut domain_length, &mut kind) }.ok()?;
    sid_text(sid)
}

pub(crate) fn user_of_this_session() -> Option<String> {
    let session = session_of_process(unsafe { GetCurrentProcessId() })?;
    let name = session_text(session, WTSUserName)?;
    let known = match session_text(session, WTSDomainName) {
        Some(domain) => sid_of_name(&format!(r"{domain}\{name}")),
        None => sid_of_name(&name),
    };
    known.or_else(|| std::env::var("USERNAME").is_ok_and(|own| own.eq_ignore_ascii_case(&name)).then(own_user).flatten())
}
