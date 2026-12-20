use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};

const UNICODE_TEXT: u32 = 13;
const LARGEST_TEXT_UNITS: usize = 2 * 1024 * 1024;

struct Open;

impl Open {
    fn new() -> Option<Self> {
        for _ in 0..8 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

pub fn clipboard_count() -> i64 {
    i64::from(unsafe { GetClipboardSequenceNumber() })
}

pub fn clipboard_text() -> Option<String> {
    let _open = Open::new()?;
    let handle = unsafe { GetClipboardData(UNICODE_TEXT) }.ok()?;
    let memory = HGLOBAL(handle.0);
    let units = (unsafe { GlobalSize(memory) } / 2).min(LARGEST_TEXT_UNITS);
    let locked = unsafe { GlobalLock(memory) };
    if locked.is_null() {
        return None;
    }
    let text = unsafe { std::slice::from_raw_parts(locked.cast::<u16>(), units) };
    let end = text.iter().position(|unit| *unit == 0).unwrap_or(units);
    let found = String::from_utf16_lossy(&text[..end]);
    let _ = unsafe { GlobalUnlock(memory) };
    Some(found)
}

pub fn set_clipboard_text(text: &str) -> Option<i64> {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    put(&units)?;
    Some(clipboard_count())
}

fn put(units: &[u16]) -> Option<()> {
    let _open = Open::new()?;
    unsafe { EmptyClipboard() }.ok()?;
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, units.len() * 2) }.ok()?;
    let locked = unsafe { GlobalLock(memory) };
    if locked.is_null() {
        let _ = unsafe { GlobalFree(Some(memory)) };
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), locked.cast::<u16>(), units.len()) };
    let _ = unsafe { GlobalUnlock(memory) };
    if unsafe { SetClipboardData(UNICODE_TEXT, Some(HANDLE(memory.0))) }.is_err() {
        let _ = unsafe { GlobalFree(Some(memory)) };
        return None;
    }
    Some(())
}
