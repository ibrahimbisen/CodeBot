use std::collections::HashMap;
use std::time::{Duration, Instant};

use codebot_team::framing::{MAX_BINARY_FRAME_BYTES, MAX_JSON_FRAME_BYTES};
use codebot_team_webrtc::page::Payload;

const FRAME_MAGIC: u32 = 0x4f42_5732;
const FRAME_HEADER_BYTES: usize = 17;
const FRAME_TYPE_TEXT: u8 = 1;
const FRAME_TYPE_BINARY: u8 = 2;
const MAXIMUM_ASSEMBLIES: usize = 16;
const MAXIMUM_BUFFERED_BYTES: usize = 8 * 1024 * 1024;
const ASSEMBLY_EXPIRY: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Text(String),
    Binary(Vec<u8>),
}

fn random_message_id() -> u32 {
    let id = uuid::Uuid::new_v4();
    let bytes = id.as_bytes();
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

pub fn encode(data: Payload, maximum_message_size: usize) -> Result<Vec<Frame>, &'static str> {
    let maximum = if maximum_message_size == 0 {
        MAX_BINARY_FRAME_BYTES
    } else {
        maximum_message_size.min(MAX_BINARY_FRAME_BYTES)
    };
    let (bytes, kind) = match data {
        Payload::Text(text) if text.len() <= maximum => return Ok(vec![Frame::Text(text)]),
        Payload::Text(text) => (text.into_bytes(), FRAME_TYPE_TEXT),
        Payload::Binary(bytes) => (bytes, FRAME_TYPE_BINARY),
    };
    if bytes.len() > MAX_JSON_FRAME_BYTES {
        return Err("The WebRTC payload is larger than the protocol limit.");
    }
    let chunk_bytes = maximum
        .checked_sub(FRAME_HEADER_BYTES)
        .filter(|size| *size > 0)
        .ok_or("The negotiated WebRTC message size is too small.")?;
    let message_id = random_message_id();
    let total = bytes.len() as u32;
    let mut frames = Vec::new();
    let mut offset = 0;
    loop {
        let chunk = &bytes[offset..bytes.len().min(offset + chunk_bytes)];
        let mut frame = Vec::with_capacity(FRAME_HEADER_BYTES + chunk.len());
        frame.extend_from_slice(&FRAME_MAGIC.to_be_bytes());
        frame.extend_from_slice(&message_id.to_be_bytes());
        frame.extend_from_slice(&total.to_be_bytes());
        frame.extend_from_slice(&(offset as u32).to_be_bytes());
        frame.push(kind);
        frame.extend_from_slice(chunk);
        frames.push(Frame::Binary(frame));
        offset += chunk_bytes;
        if offset >= bytes.len() {
            return Ok(frames);
        }
    }
}

struct Assembly {
    kind: u8,
    bytes: Vec<u8>,
    total: usize,
    updated: Instant,
}

#[derive(Default)]
pub struct Decoder {
    assemblies: HashMap<u32, Assembly>,
    buffered: usize,
}

const INVALID: &str = "The WebRTC payload frame is invalid.";

impl Decoder {
    pub fn push(&mut self, frame: &[u8]) -> Result<Option<Payload>, &'static str> {
        self.prune();
        if frame.len() < FRAME_HEADER_BYTES {
            return Err(INVALID);
        }
        let word = |at: usize| u32::from_be_bytes([frame[at], frame[at + 1], frame[at + 2], frame[at + 3]]);
        if word(0) != FRAME_MAGIC {
            return Err(INVALID);
        }
        let message_id = word(4);
        let total = word(8) as usize;
        let offset = word(12) as usize;
        let kind = frame[16];
        let chunk = &frame[FRAME_HEADER_BYTES..];
        if (kind != FRAME_TYPE_TEXT && kind != FRAME_TYPE_BINARY)
            || total > MAX_JSON_FRAME_BYTES
            || offset > total
            || offset + chunk.len() > total
            || (total > 0 && chunk.is_empty())
        {
            self.delete(message_id);
            return Err(INVALID);
        }
        if offset == 0 {
            self.delete(message_id);
            if self.assemblies.len() >= MAXIMUM_ASSEMBLIES || self.buffered + total > MAXIMUM_BUFFERED_BYTES {
                return Err("Too many WebRTC payloads are being assembled.");
            }
            self.assemblies
                .insert(message_id, Assembly { kind, bytes: Vec::new(), total, updated: Instant::now() });
            self.buffered += total;
        }
        let contiguous = self.assemblies.get(&message_id).is_some_and(|assembly| {
            assembly.kind == kind && assembly.total == total && assembly.bytes.len() == offset
        });
        if !contiguous {
            self.delete(message_id);
            return Err("The WebRTC payload fragments are not contiguous.");
        }
        let Some(assembly) = self.assemblies.get_mut(&message_id) else { return Err(INVALID) };
        assembly.bytes.extend_from_slice(chunk);
        assembly.updated = Instant::now();
        if assembly.bytes.len() != total {
            return Ok(None);
        }
        let bytes = std::mem::take(&mut assembly.bytes);
        self.delete(message_id);
        if kind == FRAME_TYPE_TEXT {
            return String::from_utf8(bytes).map(|text| Some(Payload::Text(text))).map_err(|_| INVALID);
        }
        Ok(Some(Payload::Binary(bytes)))
    }

    fn prune(&mut self) {
        let expired: Vec<u32> = self
            .assemblies
            .iter()
            .filter(|(_, assembly)| assembly.updated.elapsed() >= ASSEMBLY_EXPIRY)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            self.delete(id);
        }
    }

    fn delete(&mut self, message_id: u32) {
        if let Some(assembly) = self.assemblies.remove(&message_id) {
            self.buffered -= assembly.total;
        }
    }
}
