use std::sync::OnceLock;

use crate::pointer::Seen;

use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, GetCursorInfo, GetSystemMetrics, SM_MOUSEPRESENT, IDC_APPSTARTING, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE,
    IDC_SIZEWE, IDC_WAIT, LoadCursorW,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorNow {
    pub showing: bool,
    pub x: i32,
    pub y: i32,
    pub handle: isize,
    pub name: Option<&'static str>,
}

fn system_cursors() -> &'static [(isize, &'static str)] {
    static CURSORS: OnceLock<Vec<(isize, &'static str)>> = OnceLock::new();
    CURSORS.get_or_init(|| {
        let known = [
            (IDC_ARROW, "default"),
            (IDC_IBEAM, "text"),
            (IDC_HAND, "pointer"),
            (IDC_SIZEWE, "ew-resize"),
            (IDC_SIZENS, "ns-resize"),
            (IDC_SIZENWSE, "nwse-resize"),
            (IDC_SIZENESW, "nesw-resize"),
            (IDC_SIZEALL, "move"),
            (IDC_CROSS, "crosshair"),
            (IDC_NO, "not-allowed"),
            (IDC_WAIT, "wait"),
            (IDC_APPSTARTING, "progress"),
            (IDC_HELP, "help"),
        ];
        known.into_iter().filter_map(|(id, name)| unsafe { LoadCursorW(None, id) }.ok().map(|cursor| (cursor.0 as isize, name))).collect()
    })
}

pub fn cursor_now() -> Option<CursorNow> {
    let mut info = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut info) }.ok()?;
    let handle = info.hCursor.0 as isize;
    let mouse_present = unsafe { GetSystemMetrics(SM_MOUSEPRESENT) } != 0;
    let seen = crate::pointer::seen(info.flags.0, handle, mouse_present);
    let showing = seen != Seen::Hidden;
    let name = if seen == Seen::DefaultArrow { Some("default") } else { system_cursors().iter().find(|(known, _)| *known == handle).map(|(_, name)| *name) };
    Some(CursorNow { showing, x: info.ptScreenPos.x, y: info.ptScreenPos.y, handle, name })
}
