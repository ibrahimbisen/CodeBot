pub mod frames;
pub mod noise;
pub mod session;
#[cfg(test)]
mod tests;

use std::time::Duration;

pub use frames::{Greeting, LINK_ID_BYTES, LinkChannel, LinkId};
pub use session::{LineId, Link, Output};

pub const VERSION: u8 = 1;
pub const CAPABILITY: &str = "web-path-v1";
pub const ROUTE: &str = "/v1/web-path";
pub const MESSAGE_BYTES_LIMIT: usize = 20 * 1024;
pub const MESSAGE_OVERHEAD_BYTES: usize = 128;
pub const WINDOW_BYTES: usize = 256 * 1024;
pub const PAYLOAD_BYTES_LIMIT: usize = 4 * 1024 * 1024;
pub const QUEUE_BYTES_LIMIT: usize = 8 * 1024 * 1024;
pub const FILE_BYTES_LIMIT: u64 = 25 * 1024 * 1024;
pub const KEEPALIVE: Duration = Duration::from_secs(25);
pub const SILENCE_LIMIT: Duration = Duration::from_secs(60);
pub const GREETING_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    InvalidFrame,
    WrongKey,
    MissingRecord,
    UnknownLink,
    PayloadTooLarge,
    QueueFull,
    Ended,
    Closed,
}

impl LinkError {
    pub fn as_str(self) -> &'static str {
        match self {
            LinkError::InvalidFrame => "invalid_frame",
            LinkError::WrongKey => "wrong_key",
            LinkError::MissingRecord => "missing_record",
            LinkError::UnknownLink => "unknown_link",
            LinkError::PayloadTooLarge => "payload_too_large",
            LinkError::QueueFull => "queue_full",
            LinkError::Ended => "ended",
            LinkError::Closed => "closed",
        }
    }
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "The web path stopped: {}.", self.as_str())
    }
}

impl std::error::Error for LinkError {}
