use super::noise::{CLIENT_NOISE_BYTES, HOST_NOISE_BYTES, TAG_BYTES};
use super::{LinkError, VERSION};

pub const LINK_ID_BYTES: usize = 16;
pub const FRAGMENT_BYTES: usize = 16 * 1024;
pub const RECORD_HEADER_BYTES: usize = HEADER_BYTES + NUMBER_BYTES;

const LABEL: &str = "codebot-web-path-v1";
const HEADER_BYTES: usize = 2;
const NUMBER_BYTES: usize = 8;
const RECORD_FIELDS_BYTES: usize = NUMBER_BYTES + 2;
const LARGEST_NUMBER: u64 = (1 << 53) - 1;
const CLIENT_HELLO: u8 = 1;
const HOST_HELLO: u8 = 2;
const RESUME: u8 = 3;
const RECORD: u8 = 4;
const UNKNOWN_LINK: u8 = 5;
const LAST_FLAG: u8 = 1;
const TEXT_FLAG: u8 = 2;

pub type LinkId = [u8; LINK_ID_BYTES];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkChannel {
    Rpc,
    Events,
    Files,
}

impl LinkChannel {
    pub const ALL: [LinkChannel; 3] = [LinkChannel::Rpc, LinkChannel::Events, LinkChannel::Files];

    fn number(self) -> u8 {
        match self {
            LinkChannel::Rpc => 1,
            LinkChannel::Events => 2,
            LinkChannel::Files => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Greeting {
    ClientHello { link_id: LinkId, noise: [u8; CLIENT_NOISE_BYTES] },
    Resume { link_id: LinkId, received_through: u64 },
}

impl Greeting {
    pub fn read(message: &[u8]) -> Option<Self> {
        match Frame::decode(message) {
            Ok(Frame::ClientHello { link_id, noise }) => Some(Greeting::ClientHello { link_id, noise }),
            Ok(Frame::Resume { link_id, received_through }) => Some(Greeting::Resume { link_id, received_through }),
            _ => None,
        }
    }

    pub fn link_id(&self) -> &LinkId {
        match self {
            Greeting::ClientHello { link_id, .. } | Greeting::Resume { link_id, .. } => link_id,
        }
    }

    pub fn refusal(&self) -> Vec<u8> {
        Frame::UnknownLink { link_id: *self.link_id() }.encode()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame<'a> {
    ClientHello { link_id: LinkId, noise: [u8; CLIENT_NOISE_BYTES] },
    HostHello { link_id: LinkId, noise: [u8; HOST_NOISE_BYTES] },
    Resume { link_id: LinkId, received_through: u64 },
    UnknownLink { link_id: LinkId },
    Record { sequence: u64, sealed: &'a [u8] },
}

impl<'a> Frame<'a> {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Frame::ClientHello { link_id, noise } => greeting(CLIENT_HELLO, link_id, noise),
            Frame::HostHello { link_id, noise } => greeting(HOST_HELLO, link_id, noise),
            Frame::Resume { link_id, received_through } => greeting(RESUME, link_id, &received_through.to_be_bytes()),
            Frame::UnknownLink { link_id } => greeting(UNKNOWN_LINK, link_id, &[]),
            Frame::Record { sequence, sealed } => [&record_header(*sequence)[..], *sealed].concat(),
        }
    }

    pub fn decode(message: &'a [u8]) -> Result<Self, LinkError> {
        let (header, body) = message.split_first_chunk::<HEADER_BYTES>().ok_or(LinkError::InvalidFrame)?;
        let [version, kind] = *header;
        if version != VERSION {
            return Err(LinkError::InvalidFrame);
        }
        if kind == RECORD {
            let (sequence, sealed) = read_number(body)?;
            if sequence == 0 || sealed.len() < RECORD_FIELDS_BYTES + TAG_BYTES {
                return Err(LinkError::InvalidFrame);
            }
            return Ok(Frame::Record { sequence, sealed });
        }
        let (link_id, rest) = body.split_first_chunk::<LINK_ID_BYTES>().ok_or(LinkError::InvalidFrame)?;
        let link_id = *link_id;
        match kind {
            CLIENT_HELLO => Ok(Frame::ClientHello { link_id, noise: exact(rest)? }),
            HOST_HELLO => Ok(Frame::HostHello { link_id, noise: exact(rest)? }),
            RESUME => match read_number(rest)? {
                (received_through, []) => Ok(Frame::Resume { link_id, received_through }),
                _ => Err(LinkError::InvalidFrame),
            },
            UNKNOWN_LINK if rest.is_empty() => Ok(Frame::UnknownLink { link_id }),
            _ => Err(LinkError::InvalidFrame),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fragment<'a> {
    pub channel: LinkChannel,
    pub text: bool,
    pub last: bool,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content<'a> {
    Receipt,
    End,
    Fragment(Fragment<'a>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    pub received_through: u64,
    pub content: Content<'a>,
}

impl<'a> Record<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let (channel, flags, bytes) = match self.content {
            Content::Receipt => (0, 0, &[][..]),
            Content::End => (0, LAST_FLAG, &[][..]),
            Content::Fragment(Fragment { channel, text, last, bytes }) => {
                let flags = if last { LAST_FLAG } else { 0 } | if text { TEXT_FLAG } else { 0 };
                (channel.number(), flags, bytes)
            }
        };
        [&self.received_through.to_be_bytes()[..], &[channel, flags], bytes].concat()
    }

    pub fn decode(plain: &'a [u8]) -> Result<Self, LinkError> {
        let (received_through, rest) = read_number(plain)?;
        let (&[number, flags], bytes) = rest.split_first_chunk::<2>().ok_or(LinkError::InvalidFrame)?;
        let content = match number {
            0 if !bytes.is_empty() => return Err(LinkError::InvalidFrame),
            0 => match flags {
                0 => Content::Receipt,
                LAST_FLAG => Content::End,
                _ => return Err(LinkError::InvalidFrame),
            },
            _ => {
                let channel = LinkChannel::ALL.into_iter().find(|channel| channel.number() == number);
                let last = flags & LAST_FLAG != 0;
                let fits = if last { bytes.len() <= FRAGMENT_BYTES } else { bytes.len() == FRAGMENT_BYTES };
                match channel {
                    Some(channel) if flags <= LAST_FLAG | TEXT_FLAG && fits => {
                        Content::Fragment(Fragment { channel, text: flags & TEXT_FLAG != 0, last, bytes })
                    }
                    _ => return Err(LinkError::InvalidFrame),
                }
            }
        };
        Ok(Self { received_through, content })
    }
}

pub fn record_header(sequence: u64) -> [u8; RECORD_HEADER_BYTES] {
    let mut header = [0; RECORD_HEADER_BYTES];
    header[..HEADER_BYTES].copy_from_slice(&[VERSION, RECORD]);
    header[HEADER_BYTES..].copy_from_slice(&sequence.to_be_bytes());
    header
}

pub fn prologue(host_id: &str, session_id: &str, link_id: &LinkId) -> Vec<u8> {
    serde_json::json!([LABEL, host_id, session_id, hex(link_id)]).to_string().into_bytes()
}

pub fn binding(handshake_hash: &[u8]) -> String {
    format!("{LABEL} {}", hex(handshake_hash))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn greeting(kind: u8, link_id: &LinkId, rest: &[u8]) -> Vec<u8> {
    [&[VERSION, kind][..], link_id, rest].concat()
}

fn exact<const LENGTH: usize>(bytes: &[u8]) -> Result<[u8; LENGTH], LinkError> {
    bytes.try_into().map_err(|_| LinkError::InvalidFrame)
}

fn read_number(bytes: &[u8]) -> Result<(u64, &[u8]), LinkError> {
    let (number, rest) = bytes.split_first_chunk::<NUMBER_BYTES>().ok_or(LinkError::InvalidFrame)?;
    let number = u64::from_be_bytes(*number);
    if number > LARGEST_NUMBER { Err(LinkError::InvalidFrame) } else { Ok((number, rest)) }
}
