use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTSDisconnected, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx};
use windows::Win32::System::StationsAndDesktops::{CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, HDESK, OpenInputDesktop, UOI_NAME};
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
use windows::core::PWSTR;

use super::text_of;

const SESSION_LOCKED: i32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Desktop {
    Normal,
    Locked,
    Secure,
    Disconnected,
}

pub fn input_desktop_name() -> Option<String> {
    let desktop: HDESK = unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) }.ok()?;
    let mut name = [0u16; 128];
    let mut needed = 0u32;
    let read = unsafe { GetUserObjectInformationW(windows::Win32::Foundation::HANDLE(desktop.0), UOI_NAME, Some(name.as_mut_ptr().cast()), (name.len() * 2) as u32, Some(&mut needed)) };
    let _ = unsafe { CloseDesktop(desktop) };
    read.ok().map(|()| text_of(&name))
}

fn session_state() -> Option<(bool, bool)> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0u32;
    unsafe { WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), WTS_CURRENT_SESSION, WTSSessionInfoEx, &mut buffer, &mut bytes) }.ok()?;
    if buffer.is_null() {
        return None;
    }
    let state = if bytes as usize >= size_of::<WTSINFOEXW>() {
        let info = unsafe { std::ptr::read_unaligned(buffer.0.cast::<WTSINFOEXW>()) };
        if info.Level == 1 {
            let level = unsafe { info.Data.WTSInfoExLevel1 };
            Some((level.SessionFlags == SESSION_LOCKED, level.SessionState == WTSDisconnected))
        } else {
            None
        }
    } else {
        None
    };
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    state
}

pub fn desktop_state() -> Desktop {
    let (locked, disconnected) = session_state().unwrap_or((false, false));
    if disconnected {
        return Desktop::Disconnected;
    }
    if locked {
        return Desktop::Locked;
    }
    match input_desktop_name() {
        Some(name) if name.eq_ignore_ascii_case("Default") => Desktop::Normal,
        Some(name) if name.eq_ignore_ascii_case("Screen-saver") => Desktop::Normal,
        _ => Desktop::Secure,
    }
}

pub fn remote_session() -> bool {
    unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

pub fn computer_name() -> String {
    let mut name = [0u16; 256];
    let mut length = name.len() as u32;
    if unsafe { GetComputerNameExW(ComputerNameDnsHostname, Some(PWSTR(name.as_mut_ptr())), &mut length) }.is_err() {
        return std::env::var("COMPUTERNAME").unwrap_or_default();
    }
    text_of(&name)
}

pub fn user_name() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}

pub fn make_dpi_aware() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}
