use std::io::{Error, ErrorKind, Read, Write};

use codebot_screen_windows::event::{Event, event_of};
use serde_json::Value;

use crate::rules::Refusal;

pub const VERSION: u16 = 1;
pub const MAX_INPUT_BYTES: usize = 16 * 1024;
pub const MAX_PICTURE_BYTES: usize = 1024 * 1024;
pub const SMALLEST_WIDTH: u16 = 320;
pub const LARGEST_WIDTH: u16 = 2_560;
const LARGEST_DISPLAY: u16 = 64;
const HEADER_BYTES: usize = 5;
const PICTURE_HEADER_BYTES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Hello(u16),
    Watch { display: u16, max_width: u16 },
    Input(Vec<u8>),
    Release,
    SecureAttention,
    Seen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Ready(u16),
    Picture { width: u16, height: u16, jpeg: Vec<u8> },
    Gone,
    Refused(Refusal),
    Stop,
}

fn broken(what: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, what)
}

fn pack(kind: u8, content: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(HEADER_BYTES + content.len());
    bytes.push(kind);
    bytes.extend_from_slice(&(content.len() as u32).to_le_bytes());
    bytes.extend_from_slice(content);
    bytes
}

fn unpack(from: &mut impl Read, allowed: impl Fn(u8) -> Option<std::ops::RangeInclusive<usize>>) -> Result<(u8, Vec<u8>), Error> {
    let mut header = [0u8; HEADER_BYTES];
    from.read_exact(&mut header)?;
    let kind = header[0];
    let length = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    let range = allowed(kind).ok_or_else(|| broken("unknown message"))?;
    if !range.contains(&length) {
        return Err(broken("wrong length"));
    }
    let mut content = vec![0u8; length];
    from.read_exact(&mut content)?;
    Ok((kind, content))
}

fn pair(content: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([content[at], content[at + 1]])
}

pub fn event_of_input(content: &[u8]) -> Option<Event> {
    if content.len() > MAX_INPUT_BYTES {
        return None;
    }
    event_of(&serde_json::from_slice::<Value>(content).ok()?)
}

impl Command {
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Hello(version) => pack(1, &version.to_le_bytes()),
            Self::Watch { display, max_width } => {
                let mut content = display.to_le_bytes().to_vec();
                content.extend_from_slice(&max_width.to_le_bytes());
                pack(2, &content)
            }
            Self::Input(content) => pack(3, content),
            Self::Release => pack(4, &[]),
            Self::SecureAttention => pack(5, &[]),
            Self::Seen => pack(6, &[]),
        }
    }

    pub fn read(from: &mut impl Read) -> Result<Self, Error> {
        let (kind, content) = unpack(from, |kind| {
            Some(match kind {
                1 => 2..=2,
                2 => 4..=4,
                3 => 2..=MAX_INPUT_BYTES,
                4..=6 => 0..=0,
                _ => return None,
            })
        })?;
        Ok(match kind {
            1 => Self::Hello(pair(&content, 0)),
            2 => {
                let (display, max_width) = (pair(&content, 0), pair(&content, 2));
                if display > LARGEST_DISPLAY || !(SMALLEST_WIDTH..=LARGEST_WIDTH).contains(&max_width) {
                    return Err(broken("wrong display or width"));
                }
                Self::Watch { display, max_width }
            }
            3 => {
                if event_of_input(&content).is_none() {
                    return Err(broken("wrong input"));
                }
                Self::Input(content)
            }
            4 => Self::Release,
            5 => Self::SecureAttention,
            _ => Self::Seen,
        })
    }

    pub fn write(&self, to: &mut impl Write) -> Result<(), Error> {
        to.write_all(&self.bytes())?;
        to.flush()
    }
}

impl Answer {
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            Self::Ready(version) => pack(101, &version.to_le_bytes()),
            Self::Picture { width, height, jpeg } => {
                let mut content = Vec::with_capacity(PICTURE_HEADER_BYTES + jpeg.len());
                content.extend_from_slice(&width.to_le_bytes());
                content.extend_from_slice(&height.to_le_bytes());
                content.extend_from_slice(jpeg);
                pack(102, &content)
            }
            Self::Gone => pack(103, &[]),
            Self::Refused(reason) => pack(104, &[reason.number()]),
            Self::Stop => pack(105, &[]),
        }
    }

    pub fn read(from: &mut impl Read) -> Result<Self, Error> {
        let (kind, mut content) = unpack(from, |kind| {
            Some(match kind {
                101 => 2..=2,
                102 => PICTURE_HEADER_BYTES + 1..=MAX_PICTURE_BYTES,
                103 | 105 => 0..=0,
                104 => 1..=1,
                _ => return None,
            })
        })?;
        Ok(match kind {
            101 => Self::Ready(pair(&content, 0)),
            102 => {
                let (width, height) = (pair(&content, 0), pair(&content, 2));
                content.drain(..PICTURE_HEADER_BYTES);
                Self::Picture { width, height, jpeg: content }
            }
            103 => Self::Gone,
            104 => Self::Refused(Refusal::of(content[0])),
            _ => Self::Stop,
        })
    }

    pub fn write(&self, to: &mut impl Write) -> Result<(), Error> {
        to.write_all(&self.bytes())?;
        to.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(bytes: &[u8]) -> Result<Command, Error> {
        Command::read(&mut &bytes[..])
    }

    #[test]
    fn each_command_survives_the_pipe() {
        let key = br#"{"type":"key","action":"down","key":"a","code":"KeyA","modifiers":0}"#.to_vec();
        for sent in [Command::Hello(1), Command::Watch { display: 2, max_width: 1_600 }, Command::Input(key), Command::Release, Command::SecureAttention, Command::Seen] {
            assert_eq!(command(&sent.bytes()).unwrap(), sent);
        }
    }

    #[test]
    fn each_answer_survives_the_pipe() {
        for sent in [Answer::Ready(1), Answer::Picture { width: 1024, height: 768, jpeg: vec![0xFF, 0xD8, 1] }, Answer::Gone, Answer::Refused(Refusal::Changed), Answer::Stop] {
            assert_eq!(Answer::read(&mut &sent.bytes()[..]).unwrap(), sent);
        }
    }

    #[test]
    fn unknown_commands_are_refused() {
        for kind in (0..=255u8).filter(|kind| !(1..=6).contains(kind)) {
            assert!(command(&pack(kind, &[])).is_err(), "{kind}");
            assert!(command(&pack(kind, b"cmd.exe")).is_err(), "{kind}");
        }
    }

    #[test]
    fn commands_without_content_take_none() {
        for kind in 4..=6 {
            assert!(command(&pack(kind, b"C:\\Windows\\System32\\cmd.exe")).is_err());
        }
    }

    #[test]
    fn a_large_length_is_refused_before_the_content_is_read() {
        for kind in [1u8, 2, 3, 4, 5, 6] {
            let mut bytes = vec![kind];
            bytes.extend_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(command(&bytes).unwrap_err().kind(), ErrorKind::InvalidData);
        }
        assert!(command(&pack(3, &vec![b' '; MAX_INPUT_BYTES + 1])).is_err());
    }

    #[test]
    fn only_mouse_key_and_text_input_is_taken() {
        for wrong in [&br#"{"type":"run","path":"cmd.exe"}"#[..], b"{}", b"[]", b"not json", br#"{"type":"key","action":"secureAttention"}"#, b"\xFF\xFE"] {
            assert!(command(&pack(3, wrong)).is_err());
        }
        assert!(command(&pack(3, br#"{"type":"text","text":"abc"}"#)).is_ok());
    }

    #[test]
    fn a_watch_has_limits() {
        let watch = |display: u16, max_width: u16| command(&Command::Watch { display, max_width }.bytes());
        assert!(watch(0, 320).is_ok());
        assert!(watch(65, 1_600).is_err());
        assert!(watch(1, 319).is_err());
        assert!(watch(1, 2_561).is_err());
    }

    #[test]
    fn a_cut_message_is_an_error() {
        let whole = Command::Watch { display: 1, max_width: 1_600 }.bytes();
        for length in 0..whole.len() {
            assert!(command(&whole[..length]).is_err());
        }
    }
}
