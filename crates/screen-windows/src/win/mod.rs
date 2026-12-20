#![allow(unsafe_code)]

mod clipboard;
mod cursor;
mod displays;
mod duplication;
mod encoder;
mod gpu;
mod input;
mod layout;
mod second;
mod session;
mod stream;

pub use clipboard::{clipboard_count, clipboard_text, set_clipboard_text};
pub use cursor::{CursorNow, cursor_now};
pub use displays::{Adapter, Monitor, adapters, desk, monitors};
pub use encoder::{EncoderKind, hardware_encoders, software_encoder_present};
pub use input::{Input, key_held, lift_held_keys};
pub use second::second_capture_used;
pub use session::{Desktop, computer_name, desktop_state, input_desktop_name, make_dpi_aware, remote_session, user_name};
pub use stream::{EncodedFrame, JpegFrame, StreamHandle, VideoOptions, capture_jpeg, pointer_shape, start_jpeg, start_video};

fn text_of(units: &[u16]) -> String {
    let end = units.iter().position(|unit| *unit == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

fn failure(what: &str, error: &windows::core::Error) -> String {
    format!("{what} failed ({:#010X}).", error.code().0 as u32)
}
