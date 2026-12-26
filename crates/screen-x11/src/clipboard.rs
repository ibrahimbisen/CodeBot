//! The text on the clipboard of the display of `DISPLAY`.
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_millis(500);

pub struct Clipboard {
    inner: x11_clipboard::Clipboard,
    /// The last text that was seen and the number of changes.
    seen: Mutex<(Option<String>, i64)>,
}

impl Clipboard {
    pub fn open() -> Result<Self, String> {
        let inner = x11_clipboard::Clipboard::new().map_err(|error| format!("The clipboard did not open: {error}"))?;
        Ok(Self { inner, seen: Mutex::new((None, 0)) })
    }

    /// `None`: no text on it.
    pub fn text(&self) -> Option<String> {
        let atoms = &self.inner.getter.atoms;
        let bytes = self.inner.load(atoms.clipboard, atoms.utf8_string, atoms.property, PATIENCE).ok()?;
        String::from_utf8(bytes).ok().filter(|text| !text.is_empty())
    }

    /// The count goes up each time the text is another one.
    pub fn count(&self) -> i64 {
        let now = self.text();
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.0 != now {
            *seen = (now, seen.1 + 1);
        }
        seen.1
    }

    /// The new count.
    pub fn set(&self, text: &str) -> Option<i64> {
        let atoms = &self.inner.setter.atoms;
        self.inner.store(atoms.clipboard, atoms.utf8_string, text.as_bytes().to_vec()).ok()?;
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        *seen = (Some(text.to_string()), seen.1 + 1);
        Some(seen.1)
    }
}
