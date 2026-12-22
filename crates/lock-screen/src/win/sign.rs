use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FW_SEMIBOLD, FillRect, HGDIOBJ,
    InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetSystemMetrics, HWND_TOPMOST, IDC_HAND, LoadCursorW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, TranslateMessage, WM_LBUTTONUP, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

const TEXT: &str = "CodeBot: remote control is on. Click here to stop.";
const WIDTH: i32 = 400;
const HEIGHT: i32 = 32;
const FONT_HEIGHT: i32 = 16;
const BACKGROUND: COLORREF = COLORREF(0x0022_2AB4);
const WHITE: COLORREF = COLORREF(0x00FF_FFFF);

static CLICKED: AtomicBool = AtomicBool::new(false);

fn scaled(length: i32) -> i32 {
    length * unsafe { GetDpiForSystem() }.max(96) as i32 / 96
}

unsafe extern "system" fn window(handle: HWND, message: u32, first: WPARAM, second: LPARAM) -> LRESULT {
    match message {
        WM_LBUTTONUP => {
            CLICKED.store(true, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let context = BeginPaint(handle, &mut paint);
                let mut area = RECT::default();
                let _ = GetClientRect(handle, &mut area);
                let brush = CreateSolidBrush(BACKGROUND);
                FillRect(context, &area, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let font = CreateFontW(
                    -scaled(FONT_HEIGHT),
                    0,
                    0,
                    0,
                    FW_SEMIBOLD.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    u32::from(DEFAULT_PITCH.0),
                    w!("Segoe UI"),
                );
                let before = SelectObject(context, HGDIOBJ(font.0));
                SetBkMode(context, TRANSPARENT);
                SetTextColor(context, WHITE);
                let mut text: Vec<u16> = TEXT.encode_utf16().collect();
                DrawTextW(context, &mut text, &mut area, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                SelectObject(context, before);
                let _ = DeleteObject(HGDIOBJ(font.0));
                let _ = EndPaint(handle, &paint);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(handle, message, first, second) },
    }
}

pub(crate) struct Sign(Option<HWND>);

impl Sign {
    pub fn show() -> Self {
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else { return Self(None) };
            let class = WNDCLASSW { lpfnWndProc: Some(window), hInstance: module.into(), lpszClassName: w!("CodeBotRemoteSign"), hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(), ..Default::default() };
            RegisterClassW(&class);
            let (width, height) = (scaled(WIDTH), scaled(HEIGHT));
            let left = (GetSystemMetrics(SM_CXSCREEN) - width) / 2;
            let made = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("CodeBotRemoteSign"),
                w!("CodeBot remote control"),
                WS_POPUP,
                left,
                0,
                width,
                height,
                None,
                None,
                Some(module.into()),
                None,
            );
            Self(made.ok())
        }
    }

    pub fn raise(&self) {
        if let Some(handle) = self.0 {
            unsafe {
                let _ = SetWindowPos(handle, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                let _ = InvalidateRect(Some(handle), None, false);
            }
        }
    }

    pub fn clicked(&self) -> bool {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        CLICKED.swap(false, Ordering::SeqCst)
    }
}
