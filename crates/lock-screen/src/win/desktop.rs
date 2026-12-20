use std::fs::File;
use std::mem::ManuallyDrop;
use std::os::windows::io::FromRawHandle;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_screen_windows::mouse::Rect;
use codebot_screen_windows::picture::{jpeg, scaled_bgra, scaled_size};
use codebot_screen_windows::{Input, capture_jpeg, input_desktop_name, lift_held_keys, make_dpi_aware};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC,
    GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Console::{GetStdHandle, STD_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo, GetSystemMetrics, HICON, ICONINFO, MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::BOOL;

use super::sign::Sign;
use super::text_of;
use crate::protocol::{Answer, Command, event_of_input};
use crate::rules::SECURE_DESKTOP;

const PAUSE: Duration = Duration::from_millis(80);
const ARRIVAL_PATIENCE: Duration = Duration::from_millis(1_500);
const RAISE_PAUSE: Duration = Duration::from_secs(1);
const SEEN_PATIENCE: Duration = Duration::from_secs(5);
const JPEG_QUALITY: u8 = 72;
const DARK: u8 = 8;
const PROBE_STEP: usize = 97;

struct Watched {
    display: u16,
    max_width: u16,
    area: Rect,
}

struct Shared {
    watched: Mutex<Option<Watched>>,
    seen: AtomicBool,
    again: AtomicBool,
    closed: AtomicBool,
}

fn standard(which: STD_HANDLE) -> Option<ManuallyDrop<File>> {
    let handle = unsafe { GetStdHandle(which) }.ok().filter(|handle| !handle.is_invalid() && !handle.0.is_null())?;
    Some(ManuallyDrop::new(unsafe { File::from_raw_handle(handle.0.cast()) }))
}

fn secure_desktop_shown() -> bool {
    input_desktop_name().is_some_and(|name| name.eq_ignore_ascii_case(SECURE_DESKTOP))
}

fn wake_display() {
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
    let pointer = Input::new();
    pointer.pointer_move_by(1, 0, 0);
    pointer.pointer_move_by(-1, 0, 0);
}

struct Display {
    number: u16,
    primary: bool,
    area: Rect,
}

unsafe extern "system" fn each_display(monitor: HMONITOR, _context: HDC, _area: *mut RECT, found: LPARAM) -> BOOL {
    let found = unsafe { &mut *(found.0 as *mut Vec<Display>) };
    let mut information = MONITORINFOEXW { monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() }, ..Default::default() };
    if unsafe { GetMonitorInfoW(monitor, (&raw mut information).cast()) }.as_bool() {
        let area = information.monitorInfo.rcMonitor;
        let name = text_of(&information.szDevice);
        found.push(Display {
            number: crate::rules::display_number(name.trim_start_matches(['\\', '.'])),
            primary: information.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            area: Rect { x: area.left, y: area.top, width: area.right - area.left, height: area.bottom - area.top },
        });
    }
    true.into()
}

fn area_of(wanted: u16) -> (u16, Rect) {
    let mut found: Vec<Display> = Vec::new();
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each_display), LPARAM((&raw mut found) as isize)) };
    let shown = found.iter().find(|display| display.number == wanted && wanted != 0).or_else(|| found.iter().find(|display| display.primary)).or(found.first());
    match shown {
        Some(display) if display.area.width > 0 && display.area.height > 0 => (display.number, display.area),
        _ => unsafe {
            (0, Rect { x: GetSystemMetrics(SM_XVIRTUALSCREEN), y: GetSystemMetrics(SM_YVIRTUALSCREEN), width: GetSystemMetrics(SM_CXVIRTUALSCREEN), height: GetSystemMetrics(SM_CYVIRTUALSCREEN) })
        },
    }
}

struct Canvas {
    context: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    bits: *mut u8,
    size: (u32, u32),
}

impl Canvas {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 || width > 16_384 || height > 16_384 {
            return None;
        }
        let description = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        unsafe {
            let context = CreateCompatibleDC(None);
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(Some(context), &description, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => {
                    let before = SelectObject(context, HGDIOBJ(bitmap.0));
                    Some(Self { context, bitmap, before, bits: bits.cast(), size: (width as u32, height as u32) })
                }
                _ => {
                    let _ = DeleteDC(context);
                    None
                }
            }
        }
    }

    fn take(&self, area: Rect) -> bool {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return false;
            }
            let copied = BitBlt(self.context, 0, 0, area.width, area.height, Some(screen), area.x, area.y, SRCCOPY | CAPTUREBLT).is_ok();
            ReleaseDC(None, screen);
            if copied {
                self.draw_pointer(area);
            }
            let _ = GdiFlush();
            copied
        }
    }

    fn draw_pointer(&self, area: Rect) {
        let mut pointer = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe {
            if GetCursorInfo(&mut pointer).is_err() || pointer.flags != CURSOR_SHOWING {
                return;
            }
            let icon = HICON(pointer.hCursor.0);
            let mut shape = ICONINFO::default();
            let (mut hot_x, mut hot_y) = (0, 0);
            if GetIconInfo(icon, &mut shape).is_ok() {
                (hot_x, hot_y) = (shape.xHotspot as i32, shape.yHotspot as i32);
                let _ = DeleteObject(HGDIOBJ(shape.hbmMask.0));
                let _ = DeleteObject(HGDIOBJ(shape.hbmColor.0));
            }
            let _ = DrawIconEx(self.context, pointer.ptScreenPos.x - area.x - hot_x, pointer.ptScreenPos.y - area.y - hot_y, icon, 0, 0, 0, None, DI_NORMAL);
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.size.0 as usize * self.size.1 as usize * 4) }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.context, self.before);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.context);
        }
    }
}

fn dark(bytes: &[u8]) -> bool {
    bytes.chunks_exact(4).step_by(PROBE_STEP).all(|pixel| pixel[..3].iter().all(|part| *part <= DARK))
}

#[derive(Default)]
struct Painter {
    canvas: Option<Canvas>,
    last: Vec<u8>,
}

impl Painter {
    fn picture(&mut self, display: u16, area: Rect, max_width: u32, again: bool) -> Option<Answer> {
        let size = (area.width as u32, area.height as u32);
        if self.canvas.as_ref().is_none_or(|canvas| canvas.size != size) {
            self.canvas = Canvas::new(area.width, area.height);
            self.last.clear();
        }
        let canvas = self.canvas.as_ref()?;
        if canvas.take(area) && !dark(canvas.bytes()) {
            if !again && self.last == canvas.bytes() {
                return None;
            }
            self.last.clear();
            self.last.extend_from_slice(canvas.bytes());
            let target = scaled_size(size.0, size.1, max_width);
            let scaled = scaled_bgra(&self.last, size.0 as usize * 4, size, target)?;
            return answer(target.0, target.1, jpeg(&scaled, target.0, target.1, JPEG_QUALITY)?);
        }
        let frame = capture_jpeg(&format!("DISPLAY{display}"), max_width).ok()?;
        answer(frame.width, frame.height, frame.jpeg)
    }
}

fn answer(width: u32, height: u32, jpeg: Vec<u8>) -> Option<Answer> {
    Some(Answer::Picture { width: u16::try_from(width).ok()?, height: u16::try_from(height).ok()?, jpeg })
}

fn read_commands(mut from: ManuallyDrop<File>, shared: &Shared) {
    let input = Input::new();
    while let Ok(command) = Command::read(&mut *from) {
        match command {
            Command::Watch { display, max_width } => {
                let (number, area) = area_of(display);
                *shared.watched.lock().unwrap_or_else(PoisonError::into_inner) = Some(Watched { display: number, max_width, area });
                shared.again.store(true, Ordering::SeqCst);
                shared.seen.store(true, Ordering::SeqCst);
            }
            Command::Input(content) => {
                let area = shared.watched.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|watched| watched.area);
                if let (Some(area), Some(event)) = (area, event_of_input(&content))
                    && secure_desktop_shown()
                {
                    input.play(area, &event);
                }
            }
            Command::Release => input.release_all(),
            Command::Seen => shared.seen.store(true, Ordering::SeqCst),
            Command::Hello(_) | Command::SecureAttention => {}
        }
    }
    input.release_all();
    shared.closed.store(true, Ordering::SeqCst);
}

pub(crate) fn run() -> ExitCode {
    let (Some(from), Some(mut to)) = (standard(STD_INPUT_HANDLE), standard(STD_OUTPUT_HANDLE)) else { return ExitCode::from(2) };
    make_dpi_aware();
    let arrived = Instant::now();
    while !secure_desktop_shown() {
        if arrived.elapsed() > ARRIVAL_PATIENCE {
            let _ = Answer::Gone.write(&mut *to);
            return ExitCode::SUCCESS;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    lift_held_keys();
    wake_display();
    let shared = Arc::new(Shared { watched: Mutex::default(), seen: AtomicBool::new(true), again: AtomicBool::new(true), closed: AtomicBool::new(false) });
    let reading = Arc::clone(&shared);
    std::thread::spawn(move || read_commands(from, &reading));
    let sign = Sign::show();
    let mut raised: Option<Instant> = None;
    let mut sent_at = Instant::now();
    let mut painter = Painter::default();
    while !shared.closed.load(Ordering::SeqCst) {
        if !secure_desktop_shown() {
            let _ = Answer::Gone.write(&mut *to);
            return ExitCode::SUCCESS;
        }
        if raised.is_none_or(|at| at.elapsed() >= RAISE_PAUSE) {
            sign.raise();
            raised = Some(Instant::now());
        }
        if sign.clicked() && Answer::Stop.write(&mut *to).is_err() {
            break;
        }
        let watched = {
            let mut watched = shared.watched.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(watched) = watched.as_mut() {
                (watched.display, watched.area) = area_of(watched.display);
            }
            watched.as_ref().map(|watched| (watched.display, watched.area, u32::from(watched.max_width)))
        };
        if let Some((display, area, max_width)) = watched
            && (shared.seen.load(Ordering::SeqCst) || sent_at.elapsed() > SEEN_PATIENCE)
        {
            let again = shared.again.swap(false, Ordering::SeqCst);
            if let Some(picture) = painter.picture(display, area, max_width, again) {
                shared.seen.store(false, Ordering::SeqCst);
                sent_at = Instant::now();
                if picture.write(&mut *to).is_err() {
                    break;
                }
            }
        }
        std::thread::sleep(PAUSE);
    }
    ExitCode::SUCCESS
}
