//! The page that owns the peer connections, as the bridge sees it. Electron hands the hidden page a `MessagePort`
//! (IPC channel `codebot-team-webrtc-port`) and both sides post structured-clone messages on it. Here:
//!
//! - [`PageHost`] opens the page (the shell: a hidden web view; tests: a fake page; the headless server: the native
//!   peer) and gives a [`PagePort`] to post commands on. The page's messages and the loss of the page arrive in the
//!   [`PageInbox`] in page order.
//! - [`PageMessage`] is one message: its fields (the JSON object of the structured-clone value without `data` when
//!   `data` is an `ArrayBuffer`) and the binary `data`.
//! - On the wire between the shell and the web view a message is one frame ([`encode_frame`], [`decode_frame`]):
//!   `CBW1`, the header length (u32, little-endian), the header (JSON), then the binary `data` when the header has
//!   `"$binary": true`. A text `data` stays in the header. Frames from the page also carry `"$seq"` (0, 1, 2, ...):
//!   separate `invoke` calls can arrive out of order, a `MessagePort` cannot, so [`Reorder`] puts them back in order.
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value};
use tokio::sync::mpsc;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The 4 bytes at the start of a frame.
pub const MAGIC: [u8; 4] = *b"CBW1";
const HEADER_START: usize = 8;
/// The header key that says the frame's rest is the message's binary `data`.
pub const BINARY_KEY: &str = "$binary";
/// The header key of a page frame's sequence number.
pub const SEQUENCE_KEY: &str = "$seq";

/// The `data` of a message: a string or an `ArrayBuffer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Text(String),
    Binary(Vec<u8>),
}

impl Payload {
    /// `typeof data === "string"`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Payload::Text(text) => Some(text),
            Payload::Binary(_) => None,
        }
    }

    pub fn as_binary(&self) -> Option<&[u8]> {
        match self {
            Payload::Text(_) => None,
            Payload::Binary(bytes) => Some(bytes),
        }
    }

    /// The size the bridge's frames count: UTF-8 bytes of a text (`Buffer.byteLength`), bytes of a buffer.
    pub fn byte_len(&self) -> usize {
        match self {
            Payload::Text(text) => text.len(),
            Payload::Binary(bytes) => bytes.len(),
        }
    }
}

impl From<String> for Payload {
    fn from(text: String) -> Self {
        Payload::Text(text)
    }
}

impl From<&str> for Payload {
    fn from(text: &str) -> Self {
        Payload::Text(text.to_string())
    }
}

impl From<Vec<u8>> for Payload {
    fn from(bytes: Vec<u8>) -> Self {
        Payload::Binary(bytes)
    }
}

/// One message between the bridge and the page.
#[derive(Debug, Clone, PartialEq)]
pub struct PageMessage {
    /// The message's fields; `data` is here when it is a string.
    pub fields: Map<String, Value>,
    /// The message's `data` when it is an `ArrayBuffer`.
    pub binary: Option<Vec<u8>>,
}

impl PageMessage {
    pub fn new(fields: Map<String, Value>) -> Self {
        Self { fields, binary: None }
    }

    /// The message with `data` set (a text goes into the fields, bytes beside them).
    pub fn with_data(mut fields: Map<String, Value>, data: Payload) -> Self {
        match data {
            Payload::Text(text) => {
                fields.insert("data".into(), Value::String(text));
                Self { fields, binary: None }
            }
            Payload::Binary(bytes) => {
                fields.remove("data");
                Self { fields, binary: Some(bytes) }
            }
        }
    }

    /// The `type` field.
    pub fn kind(&self) -> Option<&str> {
        self.fields.get("type").and_then(Value::as_str)
    }
}

/// The frame of a message; `sequence` is set on frames from the page.
pub fn encode_frame(message: &PageMessage, sequence: Option<u64>) -> Vec<u8> {
    let mut header = message.fields.clone();
    if message.binary.is_some() {
        header.insert(BINARY_KEY.into(), Value::Bool(true));
    }
    if let Some(sequence) = sequence {
        header.insert(SEQUENCE_KEY.into(), Value::from(sequence));
    }
    let header = serde_json::to_vec(&Value::Object(header)).unwrap_or_else(|_| b"{}".to_vec());
    let binary = message.binary.as_deref().unwrap_or_default();
    let mut frame = Vec::with_capacity(HEADER_START + header.len() + binary.len());
    frame.extend_from_slice(&MAGIC);
    frame.extend_from_slice(&(header.len() as u32).to_le_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(binary);
    frame
}

/// A frame read back: the message and its sequence number (when it has one).
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedFrame {
    pub message: PageMessage,
    pub sequence: Option<u64>,
}

/// Reads a frame; `None` for bytes that are not a frame (wrong magic, a header that is not a JSON object, bytes after
/// the header without `"$binary"`).
pub fn decode_frame(frame: &[u8]) -> Option<DecodedFrame> {
    if frame.len() < HEADER_START || frame[..4] != MAGIC {
        return None;
    }
    let length = u32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]) as usize;
    let end = HEADER_START.checked_add(length)?;
    if end > frame.len() {
        return None;
    }
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(&frame[HEADER_START..end]) else {
        return None;
    };
    let binary = match fields.remove(BINARY_KEY) {
        Some(Value::Bool(true)) => {
            fields.remove("data");
            Some(frame[end..].to_vec())
        }
        Some(_) => return None,
        None if end != frame.len() => return None,
        None => None,
    };
    let sequence = match fields.remove(SEQUENCE_KEY) {
        Some(value) => Some(value.as_u64()?),
        None => None,
    };
    Some(DecodedFrame { message: PageMessage { fields, binary }, sequence })
}

/// What the page sends the bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum PageEvent {
    /// A message, in page order.
    Message(PageMessage),
    /// The page is gone (`port.on("close")`, `render-process-gone`); the reason is for the log.
    Lost(String),
}

/// Where a page puts its messages (the receiving side of `port1.on("message")`).
#[derive(Debug, Clone)]
pub struct PageInbox(mpsc::UnboundedSender<PageEvent>);

impl PageInbox {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<PageEvent>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (Self(sender), receiver)
    }

    /// Delivers a message; false when the bridge no longer listens.
    pub fn message(&self, message: PageMessage) -> bool {
        self.0.send(PageEvent::Message(message)).is_ok()
    }

    /// Reports the loss of the page.
    pub fn lost(&self, reason: impl Into<String>) -> bool {
        self.0.send(PageEvent::Lost(reason.into())).is_ok()
    }

    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

/// The bridge's side of an open page (`port1` and the window).
pub trait PagePort: Send + Sync {
    /// `port.postMessage(message)`; the error text when the page cannot take it.
    fn post(&self, message: PageMessage) -> Result<(), String>;
    /// `port.close()` and `window.destroy()`.
    fn close(&self);
    /// The liveness check's last step (`forcefullyCrashRenderer` unless the page shares its process with another
    /// window): true when the page was stopped (its loss then arrives in the inbox), false when it stays.
    fn force_stop(&self) -> bool;
}

/// Opens the hidden page.
pub trait PageHost: Send + Sync {
    /// Creates the page and resolves once it holds its end of the port (Electron: the window loaded and the port
    /// was posted). The page's messages go to `inbox`.
    fn open(&self, inbox: PageInbox) -> BoxFuture<'_, Result<Arc<dyn PagePort>, String>>;
}

/// Puts the frames of a page back in sequence order (frames before `next` are dropped as repeats).
#[derive(Debug, Default)]
pub struct Reorder {
    next: u64,
    waiting: BTreeMap<u64, PageMessage>,
}

/// More frames than this waiting for a gap: the page is broken (the shell then treats the page as lost).
pub const REORDER_LIMIT: usize = 4096;

impl Reorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a frame; returns the messages that are now in order. `Err` when too many frames wait for a gap.
    pub fn push(&mut self, sequence: u64, message: PageMessage) -> Result<Vec<PageMessage>, ()> {
        if sequence < self.next {
            return Ok(Vec::new());
        }
        self.waiting.insert(sequence, message);
        if self.waiting.len() > REORDER_LIMIT {
            return Err(());
        }
        let mut ready = Vec::new();
        while let Some(message) = self.waiting.remove(&self.next) {
            ready.push(message);
            self.next += 1;
        }
        Ok(ready)
    }
}

pub const DIRECT_FRAME_BYTES: usize = 1024;
pub const READ_BYTES: usize = 4 * 1024 * 1024;
pub const UNCONFIRMED_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default)]
pub struct Outbox {
    next: u64,
    unsent: u64,
    signalled: bool,
    waiting: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
}

impl Outbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, message: &PageMessage) -> Option<Vec<u8>> {
        let sequence = self.next;
        self.next += 1;
        let frame = encode_frame(message, Some(sequence));
        let direct = self.unsent == sequence && frame.len() < DIRECT_FRAME_BYTES && self.bytes < UNCONFIRMED_BYTES;
        self.bytes += frame.len();
        if direct {
            self.unsent = self.next;
            self.waiting.push_back((sequence, frame.clone()));
            return Some(frame);
        }
        self.waiting.push_back((sequence, frame));
        (!std::mem::replace(&mut self.signalled, true)).then(Vec::new)
    }

    pub fn read(&mut self, from: u64) -> Vec<u8> {
        while let Some((_, frame)) = self.waiting.pop_front_if(|(sequence, _)| *sequence < from) {
            self.bytes -= frame.len();
        }
        let mut count = 0;
        let mut size = 0;
        for (_, frame) in &self.waiting {
            if count > 0 && size + frame.len() > READ_BYTES {
                break;
            }
            count += 1;
            size += frame.len();
        }
        let more = count < self.waiting.len();
        let mut answer = Vec::with_capacity(1 + size + 4 * count);
        answer.push(u8::from(more));
        for (sequence, frame) in self.waiting.iter().take(count) {
            answer.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            answer.extend_from_slice(frame);
            self.unsent = self.unsent.max(sequence + 1);
        }
        self.signalled = more;
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    #[test]
    fn frames_round_trip() {
        let text = PageMessage::with_data(fields(json!({"type": "data", "peerId": "p"})), Payload::Text("x".into()));
        let frame = encode_frame(&text, Some(7));
        let decoded = decode_frame(&frame).unwrap();
        assert_eq!(decoded.sequence, Some(7));
        assert_eq!(decoded.message, text);

        let bytes = PageMessage::with_data(fields(json!({"type": "data"})), Payload::Binary(vec![0, 1, 2, 255]));
        let frame = encode_frame(&bytes, None);
        let decoded = decode_frame(&frame).unwrap();
        assert_eq!(decoded.sequence, None);
        assert_eq!(decoded.message.binary.as_deref(), Some(&[0u8, 1, 2, 255][..]));
        assert_eq!(decoded.message, bytes);

        let empty = PageMessage::with_data(fields(json!({"type": "data"})), Payload::Binary(Vec::new()));
        assert_eq!(decode_frame(&encode_frame(&empty, None)).unwrap().message.binary, Some(Vec::new()));
    }

    #[test]
    fn broken_frames_are_refused() {
        assert!(decode_frame(b"CBW").is_none());
        assert!(decode_frame(b"XXXX\0\0\0\0").is_none());
        let mut frame = encode_frame(&PageMessage::new(fields(json!({"type": "x"}))), None);
        frame.push(1);
        assert!(decode_frame(&frame).is_none(), "bytes after a header without $binary");
        let mut array = b"CBW1".to_vec();
        array.extend_from_slice(&2u32.to_le_bytes());
        array.extend_from_slice(b"[]");
        assert!(decode_frame(&array).is_none());
        let mut long = b"CBW1".to_vec();
        long.extend_from_slice(&100u32.to_le_bytes());
        long.extend_from_slice(b"{}");
        assert!(decode_frame(&long).is_none());
    }

    #[test]
    fn reorder_delivers_in_sequence() {
        let message = |n: u64| PageMessage::new(fields(json!({ "n": n })));
        let mut reorder = Reorder::new();
        assert!(reorder.push(1, message(1)).unwrap().is_empty());
        assert!(reorder.push(2, message(2)).unwrap().is_empty());
        let ready = reorder.push(0, message(0)).unwrap();
        assert_eq!(ready, vec![message(0), message(1), message(2)]);
        assert!(reorder.push(1, message(1)).unwrap().is_empty(), "a repeat is dropped");
        assert_eq!(reorder.push(3, message(3)).unwrap(), vec![message(3)]);
    }
    fn message(n: usize, size: usize) -> PageMessage {
        PageMessage::with_data(fields(json!({ "type": "send", "n": n })), Payload::Binary(vec![7; size]))
    }

    fn sequences(answer: &[u8]) -> (bool, Vec<u64>) {
        let mut rest = &answer[1..];
        let mut sequences = Vec::new();
        while !rest.is_empty() {
            let length = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize;
            sequences.push(decode_frame(&rest[4..4 + length]).unwrap().sequence.unwrap());
            rest = &rest[4 + length..];
        }
        (answer[0] == 1, sequences)
    }

    #[test]
    fn a_small_frame_goes_to_the_page_at_once_and_a_large_one_after_a_signal() {
        let mut outbox = Outbox::new();
        let direct = outbox.push(&message(0, 10)).unwrap();
        assert_eq!(decode_frame(&direct).unwrap().sequence, Some(0));
        assert_eq!(outbox.push(&message(1, 5000)), Some(Vec::new()), "a signal");
        assert_eq!(outbox.push(&message(2, 10)), None, "the small frame waits behind the large one, with one signal");
        assert_eq!(sequences(&outbox.read(1)), (false, vec![1, 2]));
        assert!(!outbox.push(&message(3, 10)).unwrap().is_empty(), "direct again");
    }

    #[test]
    fn a_frame_stays_until_the_page_confirms_it() {
        let mut outbox = Outbox::new();
        outbox.push(&message(0, 5000));
        assert_eq!(sequences(&outbox.read(0)), (false, vec![0]));
        assert_eq!(sequences(&outbox.read(0)), (false, vec![0]), "the first answer was lost");
        outbox.push(&message(1, 10));
        assert_eq!(sequences(&outbox.read(0)), (false, vec![0, 1]), "a lost direct frame comes again too");
        assert_eq!(sequences(&outbox.read(2)), (false, vec![]));
        assert_eq!((outbox.bytes, outbox.waiting.len()), (0, 0), "confirmed frames leave the memory");
    }

    #[test]
    fn a_read_is_limited_and_says_that_more_frames_wait() {
        let mut outbox = Outbox::new();
        let half = READ_BYTES / 2;
        assert_eq!(outbox.push(&message(0, READ_BYTES + 1)), Some(Vec::new()));
        for n in 1..4 {
            assert_eq!(outbox.push(&message(n, half)), None);
        }
        assert_eq!(sequences(&outbox.read(0)), (true, vec![0]), "a frame above the limit goes alone");
        assert_eq!(sequences(&outbox.read(1)), (true, vec![1]));
        assert_eq!(sequences(&outbox.read(2)), (true, vec![2]));
        assert_eq!(outbox.push(&message(4, 10)), None, "the page still reads");
        assert_eq!(sequences(&outbox.read(3)), (false, vec![3, 4]));
    }

    #[test]
    fn unconfirmed_small_frames_make_the_page_read() {
        let mut outbox = Outbox::new();
        let sent = (0..).take_while(|n| outbox.push(&message(*n, 900)).is_some_and(|frame| !frame.is_empty())).count();
        assert!(sent * 900 < UNCONFIRMED_BYTES + 1024, "{sent} small frames without a confirmation");
        assert_eq!(sequences(&outbox.read(sent as u64)), (false, vec![sent as u64]));
        assert!(!outbox.push(&message(0, 900)).unwrap().is_empty(), "direct again after the confirmation");
    }
}
