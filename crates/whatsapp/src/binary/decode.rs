//! `decodeBinaryNode` of Baileys.
use super::encode::{
    AD_JID, BINARY_8, BINARY_20, BINARY_32, DICTIONARY_0, FB_JID, HEX_8, INTEROP_JID, JID_PAIR,
    LIST_8, LIST_16, LIST_EMPTY, NIBBLE_8,
};
use super::jid::{DOMAIN_HOSTED, DOMAIN_HOSTED_LID, DOMAIN_LID, jid_encode};
use super::tokens::{DOUBLE_BYTE_TOKENS, SINGLE_BYTE_TOKENS};
use super::{BinaryError, Content, Node};
use indexmap::IndexMap;
use std::io::Read;

/// Nodes deeper than this are refused (the TypeScript recursion would overflow its stack much later;
/// WhatsApp nodes are a few levels deep).
const MAX_DEPTH: usize = 64;
const MAX_JID_DEPTH: usize = 8;
/// Inflated frames larger than this are refused.
const MAX_INFLATED: u64 = 64 * 1024 * 1024;

/// `decompressingIfRequired` and `decodeDecompressedBinaryNode`.
pub fn decode_node(frame: &[u8]) -> Result<Node, BinaryError> {
    let Some(first) = frame.first() else {
        return Err(BinaryError::EndOfStream);
    };
    if first & 2 != 0 {
        let mut inflated = Vec::new();
        flate2::read::ZlibDecoder::new(&frame[1..])
            .take(MAX_INFLATED)
            .read_to_end(&mut inflated)
            .map_err(|_| BinaryError::Inflate)?;
        decode_decompressed(&inflated)
    } else {
        decode_decompressed(&frame[1..])
    }
}

pub fn decode_decompressed(bytes: &[u8]) -> Result<Node, BinaryError> {
    let mut reader = Reader { bytes, index: 0, jid_depth: 0 };
    reader.node(0)
}

struct Reader<'a> {
    bytes: &'a [u8],
    index: usize,
    jid_depth: usize,
}

impl Reader<'_> {
    fn check(&self, length: usize) -> Result<(), BinaryError> {
        if self.index + length > self.bytes.len() {
            Err(BinaryError::EndOfStream)
        } else {
            Ok(())
        }
    }

    fn byte(&mut self) -> Result<u8, BinaryError> {
        self.check(1)?;
        let value = self.bytes[self.index];
        self.index += 1;
        Ok(value)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], BinaryError> {
        self.check(n)?;
        let value = &self.bytes[self.index..self.index + n];
        self.index += n;
        Ok(value)
    }

    fn int(&mut self, n: usize) -> Result<usize, BinaryError> {
        let bytes = self.take(n)?;
        let mut value = 0usize;
        for byte in bytes {
            value = (value << 8) | *byte as usize;
        }
        Ok(value)
    }

    fn int20(&mut self) -> Result<usize, BinaryError> {
        let bytes = self.take(3)?;
        Ok((((bytes[0] & 15) as usize) << 16) + ((bytes[1] as usize) << 8) + bytes[2] as usize)
    }

    fn chars(&mut self, n: usize) -> Result<String, BinaryError> {
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }

    fn packed8(&mut self, tag: u8) -> Result<String, BinaryError> {
        let start = self.byte()?;
        let mut value = String::new();
        for _ in 0..(start & 127) {
            let byte = self.byte()?;
            value.push(unpack(tag, (byte & 0xf0) >> 4)?);
            value.push(unpack(tag, byte & 0x0f)?);
        }
        if start >> 7 != 0 {
            value.pop();
        }
        Ok(value)
    }

    fn list_size(&mut self, tag: u8) -> Result<usize, BinaryError> {
        match tag {
            LIST_EMPTY => Ok(0),
            LIST_8 => Ok(self.byte()? as usize),
            LIST_16 => self.int(2),
            _ => Err(BinaryError::Invalid(format!(
                "invalid tag for list size: {tag}"
            ))),
        }
    }

    fn jid_pair(&mut self) -> Result<String, BinaryError> {
        let tag = self.byte()?;
        let user = self.string(tag)?;
        let tag = self.byte()?;
        let server = self.string(tag)?;
        if server.is_empty() {
            return Err(BinaryError::Invalid(format!(
                "invalid jid pair: {user}, {server}"
            )));
        }
        Ok(format!("{user}@{server}"))
    }

    fn jid(&mut self, tag: u8) -> Result<String, BinaryError> {
        if self.jid_depth >= MAX_JID_DEPTH {
            return Err(BinaryError::Invalid("jid nesting too deep".into()));
        }
        self.jid_depth += 1;
        let jid = match tag {
            JID_PAIR => self.jid_pair(),
            FB_JID => self.fb_jid(),
            INTEROP_JID => self.interop_jid(),
            _ => self.ad_jid(),
        };
        self.jid_depth -= 1;
        jid
    }

    fn ad_jid(&mut self) -> Result<String, BinaryError> {
        let domain_type = self.byte()? as u32;
        let device = self.byte()? as u32;
        let tag = self.byte()?;
        let user = self.string(tag)?;
        let server = match domain_type {
            DOMAIN_LID => "lid",
            DOMAIN_HOSTED => "hosted",
            DOMAIN_HOSTED_LID => "hosted.lid",
            _ => "s.whatsapp.net",
        };
        Ok(jid_encode(&user, server, Some(device), None))
    }

    fn fb_jid(&mut self) -> Result<String, BinaryError> {
        let tag = self.byte()?;
        let user = self.string(tag)?;
        let device = self.int(2)?;
        let tag = self.byte()?;
        let server = self.string(tag)?;
        Ok(format!("{user}:{device}@{server}"))
    }

    fn interop_jid(&mut self) -> Result<String, BinaryError> {
        let tag = self.byte()?;
        let user = self.string(tag)?;
        let device = self.int(2)?;
        let integrator = self.int(2)?;
        let before = self.index;
        let server = match self.byte().and_then(|tag| self.string(tag)) {
            Ok(server) => server,
            Err(_) => {
                self.index = before;
                "interop".to_string()
            }
        };
        Ok(format!("{integrator}-{user}:{device}@{server}"))
    }

    fn string(&mut self, tag: u8) -> Result<String, BinaryError> {
        if tag >= 1 && (tag as usize) < SINGLE_BYTE_TOKENS.len() {
            return Ok(SINGLE_BYTE_TOKENS[tag as usize].to_string());
        }
        match tag {
            236..=239 => {
                let dict = DOUBLE_BYTE_TOKENS
                    .get((tag - DICTIONARY_0) as usize)
                    .ok_or_else(|| {
                        BinaryError::Invalid(format!("Invalid double token dict ({})", tag - DICTIONARY_0))
                    })?;
                let index = self.byte()?;
                dict.get(index as usize)
                    .map(|s| s.to_string())
                    .ok_or_else(|| BinaryError::Invalid(format!("Invalid double token ({index})")))
            }
            LIST_EMPTY => Ok(String::new()),
            BINARY_8 => {
                let n = self.byte()? as usize;
                self.chars(n)
            }
            BINARY_20 => {
                let n = self.int20()?;
                self.chars(n)
            }
            BINARY_32 => {
                let n = self.int(4)?;
                self.chars(n)
            }
            JID_PAIR | FB_JID | INTEROP_JID | AD_JID => self.jid(tag),
            HEX_8 | NIBBLE_8 => self.packed8(tag),
            _ => Err(BinaryError::Invalid(format!(
                "invalid string with tag: {tag}"
            ))),
        }
    }

    fn node(&mut self, depth: usize) -> Result<Node, BinaryError> {
        if depth > MAX_DEPTH {
            return Err(BinaryError::Invalid("node nesting too deep".into()));
        }
        let tag = self.byte()?;
        let list_size = self.list_size(tag)?;
        let tag = self.byte()?;
        let header = self.string(tag)?;
        if list_size == 0 || header.is_empty() {
            return Err(BinaryError::InvalidNode);
        }
        let mut attrs = IndexMap::new();
        for _ in 0..((list_size - 1) >> 1) {
            let tag = self.byte()?;
            let key = self.string(tag)?;
            let tag = self.byte()?;
            let value = self.string(tag)?;
            attrs.insert(key, value);
        }
        let mut content = Content::None;
        if list_size % 2 == 0 {
            let tag = self.byte()?;
            if matches!(tag, LIST_EMPTY | LIST_8 | LIST_16) {
                let size = self.list_size(tag)?;
                let mut nodes = Vec::with_capacity(size.min(1024));
                for _ in 0..size {
                    nodes.push(self.node(depth + 1)?);
                }
                content = Content::Nodes(nodes);
            } else {
                content = match tag {
                    BINARY_8 => {
                        let n = self.byte()? as usize;
                        Content::Bytes(self.take(n)?.to_vec())
                    }
                    BINARY_20 => {
                        let n = self.int20()?;
                        Content::Bytes(self.take(n)?.to_vec())
                    }
                    BINARY_32 => {
                        let n = self.int(4)?;
                        Content::Bytes(self.take(n)?.to_vec())
                    }
                    _ => Content::Text(self.string(tag)?),
                };
            }
        }
        Ok(Node {
            tag: header,
            attrs,
            content,
        })
    }
}

fn unpack(tag: u8, value: u8) -> Result<char, BinaryError> {
    if tag == NIBBLE_8 {
        match value {
            0..=9 => Ok((b'0' + value) as char),
            10 => Ok('-'),
            11 => Ok('.'),
            15 => Ok('\0'),
            _ => Err(BinaryError::Invalid(format!("invalid nibble: {value}"))),
        }
    } else {
        match value {
            0..=9 => Ok((b'0' + value) as char),
            10..=15 => Ok((b'A' + value - 10) as char),
            _ => Err(BinaryError::Invalid(format!("invalid hex: {value}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_nested_without_end_is_refused() {
        let mut bytes = vec![LIST_8, 1];
        bytes.extend(std::iter::repeat_n(JID_PAIR, 1_000_000));
        assert!(matches!(decode_decompressed(&bytes), Err(BinaryError::Invalid(_))));
    }
}
