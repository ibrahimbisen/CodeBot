#![allow(unsafe_code)]

use std::sync::OnceLock;

use ::windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use ::windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, EnableMenuItem, FindWindowExW, GWLP_HINSTANCE, GWLP_USERDATA, GetCursorPos,
    GetParent, GetSystemMenu, GetWindowLongPtrW, HTMAXBUTTON, HWND_TOP, IsZoomed, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED,
    PostMessageW, RegisterClassExW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE, SW_HIDE,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SetForegroundWindow, SetMenuDefaultItem, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
    WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_SYSCOMMAND,
    WNDCLASSEXW, WS_CHILD, WS_CLIPSIBLINGS, WS_VISIBLE,
};
use ::windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("CODEBOT_CAPTION_MAXIMIZE");
const WINDOW_NAME: PCWSTR = w!("CODEBOT_CAPTION_MAXIMIZE_WINDOW");
const HOVER: isize = 0b01;
const PRESSED: isize = 0b10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub hover: bool,
    pub pressed: bool,
}

type Listener = Box<dyn Fn(isize, Pointer) + Send + Sync>;

static LISTENER: OnceLock<Listener> = OnceLock::new();

pub fn listen(listener: impl Fn(isize, Pointer) + Send + Sync + 'static) {
    let _ = LISTENER.set(Box::new(listener));
}

pub fn place(parent: isize, place: Option<Place>) {
    let parent = HWND(parent as _);
    let existing = unsafe { FindWindowExW(Some(parent), None, CLASS_NAME, WINDOW_NAME) }.ok();
    let Some(place) = place.filter(|place| place.width > 0 && place.height > 0) else {
        if let Some(child) = existing {
            let _ = unsafe { ShowWindow(child, SW_HIDE) };
            set_state(child, 0);
        }
        return;
    };
    let Some(child) = existing.or_else(|| create(parent)) else { return };
    let _ = unsafe {
        SetWindowPos(child, Some(HWND_TOP), place.x, place.y, place.width, place.height, SWP_NOACTIVATE | SWP_SHOWWINDOW)
    };
}

fn create(parent: HWND) -> Option<HWND> {
    let instance = HINSTANCE(unsafe { GetWindowLongPtrW(parent, GWLP_HINSTANCE) } as _);
    let class = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(overlay_proc),
        hInstance: instance,
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&class) };
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            CLASS_NAME,
            WINDOW_NAME,
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            Some(instance),
            None,
        )
    }
    .ok()
}

fn state(child: HWND) -> isize {
    unsafe { GetWindowLongPtrW(child, GWLP_USERDATA) }
}

fn set_state(child: HWND, next: isize) {
    if state(child) == next {
        return;
    }
    unsafe { SetWindowLongPtrW(child, GWLP_USERDATA, next) };
    let Ok(parent) = (unsafe { GetParent(child) }) else { return };
    if let Some(listener) = LISTENER.get() {
        listener(parent.0 as isize, Pointer { hover: next & HOVER != 0, pressed: next & PRESSED != 0 });
    }
}

fn toggle_maximize(child: HWND) {
    let Ok(parent) = (unsafe { GetParent(child) }) else { return };
    let command = if unsafe { IsZoomed(parent) }.as_bool() { SC_RESTORE } else { SC_MAXIMIZE };
    let _ = unsafe { PostMessageW(Some(parent), WM_SYSCOMMAND, WPARAM(command as usize), LPARAM(0)) };
}

unsafe extern "system" fn overlay_proc(child: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_NCHITTEST => LRESULT(HTMAXBUTTON as isize),
        WM_NCMOUSEMOVE => {
            if state(child) & HOVER == 0 {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE | TME_NONCLIENT,
                    hwndTrack: child,
                    dwHoverTime: 0,
                };
                let _ = unsafe { TrackMouseEvent(&mut track) };
            }
            set_state(child, state(child) | HOVER);
            LRESULT(0)
        }
        WM_NCMOUSELEAVE => {
            set_state(child, 0);
            LRESULT(0)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
            set_state(child, HOVER | PRESSED);
            LRESULT(0)
        }
        WM_NCLBUTTONUP => {
            if state(child) & PRESSED != 0 {
                set_state(child, HOVER);
                toggle_maximize(child);
            }
            LRESULT(0)
        }
        WM_NCRBUTTONDOWN | WM_NCRBUTTONUP => LRESULT(0),
        _ => unsafe { DefWindowProcW(child, message, wparam, lparam) },
    }
}

pub fn system_menu(window: isize) {
    let window = HWND(window as _);
    let menu = unsafe { GetSystemMenu(window, false) };
    if menu.is_invalid() {
        return;
    }
    let zoomed = unsafe { IsZoomed(window) }.as_bool();
    let enabled = |on: bool| MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED };
    unsafe {
        let _ = EnableMenuItem(menu, SC_RESTORE, enabled(zoomed));
        let _ = EnableMenuItem(menu, SC_MOVE, enabled(!zoomed));
        let _ = EnableMenuItem(menu, SC_SIZE, enabled(!zoomed));
        let _ = EnableMenuItem(menu, SC_MINIMIZE, enabled(true));
        let _ = EnableMenuItem(menu, SC_MAXIMIZE, enabled(!zoomed));
        let _ = EnableMenuItem(menu, SC_CLOSE, enabled(true));
        let _ = SetMenuDefaultItem(menu, SC_CLOSE, 0);
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return;
    }
    let _ = unsafe { SetForegroundWindow(window) };
    let command = unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, Some(0), window, None) };
    if command.0 != 0 {
        let _ = unsafe { PostMessageW(Some(window), WM_SYSCOMMAND, WPARAM(command.0 as usize), LPARAM(0)) };
    }
}
