use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, GetKeyboardLayout, HKL, MAPVK_VK_TO_VSC_EX, MapVirtualKeyExW, VK_CAPITAL, VkKeyScanExW};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::keyboard::{Layout, LayoutKey};
use crate::keys::Key;

pub(crate) struct HostLayout {
    layout: HKL,
}

impl HostLayout {
    pub fn current() -> Self {
        let thread = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), None) };
        Self { layout: unsafe { GetKeyboardLayout(thread) } }
    }
}

impl Layout for HostLayout {
    fn key_of(&self, character: char) -> Option<LayoutKey> {
        let mut units = [0u16; 2];
        if character.encode_utf16(&mut units).len() != 1 {
            return None;
        }
        let found = unsafe { VkKeyScanExW(units[0], self.layout) };
        if found == -1 {
            return None;
        }
        let state = (found >> 8) & 0xFF;
        if state & !7 != 0 {
            return None;
        }
        let scan = unsafe { MapVirtualKeyExW((found & 0xFF) as u32, MAPVK_VK_TO_VSC_EX, Some(self.layout)) };
        if scan & 0xFF == 0 {
            return None;
        }
        let key = Key { scan: (scan & 0xFF) as u16, extended: scan & 0xFF00 == 0xE000, virtual_key: 0 };
        Some(LayoutKey { key, shift: state & 1 != 0, control: state & 2 != 0, alt: state & 4 != 0 })
    }

    fn caps_lock(&self) -> bool {
        unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) & 1 != 0 }
    }
}
