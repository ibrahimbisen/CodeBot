use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::oneshot;

use super::frames::{
    Content, FRAGMENT_BYTES, Fragment, Frame, Greeting, LINK_ID_BYTES, LinkChannel, LinkId, Record, binding, prologue,
    record_header,
};
use super::noise::{self, Cipher, Initiator, Keys};
use super::{
    GREETING_LIMIT, KEEPALIVE, LinkError, MESSAGE_BYTES_LIMIT, MESSAGE_OVERHEAD_BYTES, PAYLOAD_BYTES_LIMIT,
    QUEUE_BYTES_LIMIT, SILENCE_LIMIT, WINDOW_BYTES,
};
use crate::page::Payload;

pub const RECEIPT_DELAY: Duration = Duration::from_millis(150);

const RECEIPT_BYTES: usize = WINDOW_BYTES / 4;
const FILES_TURN: u32 = 8;

pub type LineId = u64;
pub type Done = oneshot::Receiver<Result<(), LinkError>>;

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Send { line: LineId, message: Bytes },
    Close { line: LineId },
    Open { binding: String },
    Data { channel: LinkChannel, payload: Payload },
    LineChanged { connected: bool },
    AttachFailed,
    Ended,
    Failed(LinkError),
}

struct OpenKeys {
    send: Cipher,
    receive: Cipher,
}

struct SentRecord {
    sequence: u64,
    message: Bytes,
}

struct Queued {
    text: bool,
    bytes: Bytes,
    done: oneshot::Sender<Result<(), LinkError>>,
}

struct Partial {
    text: bool,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Finish {
    sequence: Option<u64>,
    confirmed: bool,
    waiting: Vec<oneshot::Sender<Result<(), LinkError>>>,
}

struct Pending {
    line: LineId,
    noise: Option<Initiator>,
    ends_at: Instant,
}

enum Side {
    Device { link_id: Option<LinkId>, pending: Option<Pending> },
    Host { link_id: LinkId },
}

pub struct Link {
    host_id: String,
    session_id: String,
    side: Side,
    keys: Option<OpenKeys>,
    line: Option<LineId>,
    failure: Option<LinkError>,
    outputs: VecDeque<Output>,
    sequence: u64,
    confirmed_through: u64,
    received_through: u64,
    sent: VecDeque<SentRecord>,
    sent_bytes: usize,
    queues: [VecDeque<Queued>; 3],
    queued_bytes: usize,
    since_files: u32,
    since_events: u32,
    partial: HashMap<LinkChannel, Partial>,
    unreported_bytes: usize,
    receipt_at: Option<Instant>,
    sent_at: Instant,
    heard_at: Instant,
    finish: Option<Finish>,
    other_ended: bool,
}

impl Link {
    pub fn device(host_id: &str, session_id: &str, now: Instant) -> Self {
        Self::new(host_id, session_id, Side::Device { link_id: None, pending: None }, now)
    }

    pub fn host(host_id: &str, session_id: &str, link_id: LinkId, now: Instant) -> Self {
        Self::new(host_id, session_id, Side::Host { link_id }, now)
    }

    fn new(host_id: &str, session_id: &str, side: Side, now: Instant) -> Self {
        Self {
            host_id: host_id.to_string(),
            session_id: session_id.to_string(),
            side,
            keys: None,
            line: None,
            failure: None,
            outputs: VecDeque::new(),
            sequence: 0,
            confirmed_through: 0,
            received_through: 0,
            sent: VecDeque::new(),
            sent_bytes: 0,
            queues: Default::default(),
            queued_bytes: 0,
            since_files: 0,
            since_events: 0,
            partial: HashMap::new(),
            unreported_bytes: 0,
            receipt_at: None,
            sent_at: now,
            heard_at: now,
            finish: None,
            other_ended: false,
        }
    }

    pub fn connected(&self) -> bool {
        self.line.is_some()
    }

    pub fn failure(&self) -> Option<LinkError> {
        self.failure
    }

    pub fn progress(&self) -> (u64, u64) {
        (self.confirmed_through, self.received_through)
    }

    pub fn partial_bytes(&self) -> usize {
        self.partial.values().map(|partial| partial.bytes.len()).sum()
    }

    pub fn next_output(&mut self) -> Option<Output> {
        self.outputs.pop_front()
    }

    pub fn send(&mut self, channel: LinkChannel, payload: Payload, now: Instant) -> Done {
        let (done, receiver) = oneshot::channel();
        let (text, bytes) = match payload {
            Payload::Text(text) => (true, Bytes::from(text)),
            Payload::Binary(bytes) => (false, Bytes::from(bytes)),
        };
        let refusal = if let Some(failure) = self.failure {
            Some(failure)
        } else if self.finish.is_some() {
            Some(LinkError::Ended)
        } else if bytes.len() > PAYLOAD_BYTES_LIMIT {
            Some(LinkError::PayloadTooLarge)
        } else if self.queued_bytes + bytes.len() > QUEUE_BYTES_LIMIT {
            Some(LinkError::QueueFull)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            let _ = done.send(Err(refusal));
            return receiver;
        }
        self.queued_bytes += bytes.len();
        self.queues[channel as usize].push_back(Queued { text, bytes, done });
        self.pump(now);
        receiver
    }

    pub fn finish(&mut self, now: Instant) -> Done {
        let (done, receiver) = oneshot::channel();
        if let Some(failure) = self.failure {
            let _ = done.send(Err(failure));
            return receiver;
        }
        let finish = self.finish.get_or_insert_default();
        if finish.confirmed {
            let _ = done.send(Ok(()));
            return receiver;
        }
        finish.waiting.push(done);
        self.pump(now);
        receiver
    }

    pub fn close(&mut self) {
        self.stop(LinkError::Closed);
    }

    pub fn attach_device(&mut self, line: LineId, now: Instant) {
        if self.failure.is_some() {
            self.close_line(line);
            return;
        }
        if let Some(previous) = self.take_pending()
            && previous.line != line
        {
            self.close_line(previous.line);
        }
        let known = match &self.side {
            Side::Device { link_id, .. } => link_id.filter(|_| self.keys.is_some()),
            Side::Host { .. } => {
                self.close_line(line);
                return;
            }
        };
        let (link_id, noise, message) = match known {
            Some(link_id) => (link_id, None, self.resume_frame(link_id)),
            None => match self.client_hello() {
                Ok((link_id, noise, message)) => (link_id, Some(noise), message),
                Err(reason) => {
                    self.close_line(line);
                    self.fail(reason);
                    return;
                }
            },
        };
        let pending = Pending { line, noise, ends_at: now + GREETING_LIMIT };
        self.side = Side::Device { link_id: Some(link_id), pending: Some(pending) };
        self.outputs.push_back(Output::Send { line, message: message.into() });
    }

    fn client_hello(&self) -> Result<(LinkId, Initiator, Vec<u8>), LinkError> {
        let mut link_id = [0; LINK_ID_BYTES];
        noise::random(&mut link_id)?;
        let prologue = prologue(&self.host_id, &self.session_id, &link_id);
        let (initiator, hello) = noise::start(&prologue, noise::new_secret()?, &[]);
        let noise = hello.try_into().map_err(|_| LinkError::InvalidFrame)?;
        Ok((link_id, initiator, Frame::ClientHello { link_id, noise }.encode()))
    }

    pub fn attach_host(&mut self, line: LineId, greeting: Greeting, now: Instant) {
        let link_id = match &self.side {
            Side::Host { link_id } if self.failure.is_none() && link_id == greeting.link_id() => *link_id,
            _ => return self.refuse(line, &greeting),
        };
        match greeting {
            Greeting::Resume { received_through, .. } if self.keys.is_some() => {
                let message = self.resume_frame(link_id).into();
                self.outputs.push_back(Output::Send { line, message });
                self.move_to(line, received_through, now);
            }
            Greeting::ClientHello { noise, .. } if self.keys.is_none() => match self.host_hello(link_id, &noise) {
                Ok((keys, message)) => {
                    self.outputs.push_back(Output::Send { line, message: message.into() });
                    self.opened(&keys, line, now);
                }
                Err(reason) => {
                    self.close_line(line);
                    self.fail(reason);
                }
            },
            _ => self.refuse(line, &greeting),
        }
    }

    fn host_hello(&self, link_id: LinkId, hello: &[u8]) -> Result<(Keys, Vec<u8>), LinkError> {
        let prologue = prologue(&self.host_id, &self.session_id, &link_id);
        let answer = noise::answer(&prologue, &noise::new_secret()?, &[], hello)?;
        let noise = answer.message.try_into().map_err(|_| LinkError::InvalidFrame)?;
        Ok((answer.keys, Frame::HostHello { link_id, noise }.encode()))
    }

    fn refuse(&mut self, line: LineId, greeting: &Greeting) {
        self.outputs.push_back(Output::Send { line, message: greeting.refusal().into() });
        self.close_line(line);
    }

    pub fn receive(&mut self, line: LineId, message: &[u8], now: Instant) {
        if self.failure.is_some() {
            return;
        }
        if self.line != Some(line) && self.pending_line() != Some(line) {
            self.close_line(line);
            return;
        }
        let frame =
            if message.len() > MESSAGE_BYTES_LIMIT { Err(LinkError::InvalidFrame) } else { Frame::decode(message) };
        match frame {
            Ok(Frame::Record { sequence, sealed }) => {
                if self.line == Some(line) {
                    self.receive_record(sequence, sealed, now);
                }
            }
            Ok(frame) => self.receive_greeting(line, frame, now),
            Err(_) if self.pending_line() == Some(line) => self.drop_pending(),
            Err(reason) => self.fail(reason),
        }
    }

    pub fn line_closed(&mut self, line: LineId) {
        if self.pending_line() == Some(line) {
            self.take_pending();
            self.outputs.push_back(Output::AttachFailed);
        }
        if self.line == Some(line) {
            self.line = None;
            self.receipt_at = None;
            self.outputs.push_back(Output::LineChanged { connected: false });
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let pending = match &self.side {
            Side::Device { pending: Some(pending), .. } => Some(pending.ends_at),
            _ => None,
        };
        let quiet = self.line.map(|_| (self.sent_at + KEEPALIVE).min(self.heard_at + SILENCE_LIMIT));
        [pending, quiet, self.receipt_at].into_iter().flatten().min()
    }

    pub fn tick(&mut self, now: Instant) {
        if let Side::Device { pending: Some(pending), .. } = &self.side
            && now >= pending.ends_at
        {
            self.drop_pending();
        }
        let Some(line) = self.line else { return };
        if now >= self.heard_at + SILENCE_LIMIT {
            self.line_closed(line);
            self.close_line(line);
            return;
        }
        if self.receipt_at.is_some_and(|at| now >= at) {
            self.receipt_at = None;
            if self.unreported_bytes > 0 {
                self.send_record(Content::Receipt, now);
            }
        }
        if now >= self.sent_at + KEEPALIVE {
            self.send_record(Content::Receipt, now);
        }
    }

    fn pending_line(&self) -> Option<LineId> {
        match &self.side {
            Side::Device { pending, .. } => pending.as_ref().map(|pending| pending.line),
            Side::Host { .. } => None,
        }
    }

    fn take_pending(&mut self) -> Option<Pending> {
        match &mut self.side {
            Side::Device { pending, .. } => pending.take(),
            Side::Host { .. } => None,
        }
    }

    fn drop_pending(&mut self) {
        if let Some(pending) = self.take_pending() {
            self.close_line(pending.line);
        }
        self.outputs.push_back(Output::AttachFailed);
    }

    fn close_line(&mut self, line: LineId) {
        self.outputs.push_back(Output::Close { line });
    }

    fn resume_frame(&self, link_id: LinkId) -> Vec<u8> {
        Frame::Resume { link_id, received_through: self.received_through }.encode()
    }

    fn receive_greeting(&mut self, line: LineId, frame: Frame<'_>, now: Instant) {
        let (known, waits_for_hello) = match &self.side {
            Side::Host { .. } => {
                self.fail(LinkError::InvalidFrame);
                return;
            }
            Side::Device { link_id, pending } => match pending {
                Some(pending) if pending.line == line => (*link_id, pending.noise.is_some()),
                _ => (None, false),
            },
        };
        let link_id = match &frame {
            Frame::ClientHello { link_id, .. }
            | Frame::HostHello { link_id, .. }
            | Frame::Resume { link_id, .. }
            | Frame::UnknownLink { link_id } => Some(*link_id),
            Frame::Record { .. } => None,
        };
        if known.is_none() || known != link_id {
            self.close_line(line);
            self.line_closed(line);
            return;
        }
        match frame {
            Frame::Resume { received_through, .. } if !waits_for_hello => {
                self.take_pending();
                self.move_to(line, received_through, now);
            }
            Frame::UnknownLink { .. } if !waits_for_hello => self.fail(LinkError::UnknownLink),
            Frame::HostHello { noise, .. } if waits_for_hello => {
                let initiator = self.take_pending().and_then(|pending| pending.noise);
                match initiator.map(|initiator| initiator.finish(&noise)) {
                    Some(Ok((keys, _))) => self.opened(&keys, line, now),
                    _ => {
                        self.close_line(line);
                        self.fail(LinkError::WrongKey);
                    }
                }
            }
            _ => self.fail(LinkError::InvalidFrame),
        }
    }

    fn opened(&mut self, keys: &Keys, line: LineId, now: Instant) {
        let (send, receive) = match self.side {
            Side::Device { .. } => (&keys.to_host, &keys.to_client),
            Side::Host { .. } => (&keys.to_client, &keys.to_host),
        };
        match (Cipher::new(send), Cipher::new(receive)) {
            (Ok(send), Ok(receive)) => self.keys = Some(OpenKeys { send, receive }),
            _ => {
                self.close_line(line);
                self.fail(LinkError::WrongKey);
                return;
            }
        }
        self.outputs.push_back(Output::Open { binding: binding(&keys.handshake_hash) });
        self.move_to(line, 0, now);
    }

    fn move_to(&mut self, line: LineId, other_received_through: u64, now: Instant) {
        if other_received_through > self.sequence {
            self.close_line(line);
            self.fail(LinkError::MissingRecord);
            return;
        }
        let previous = self.line.replace(line);
        self.heard_at = now;
        self.sent_at = now;
        if let Some(previous) = previous.filter(|previous| *previous != line) {
            self.close_line(previous);
        }
        for record in self.sent.iter().filter(|record| record.sequence > other_received_through) {
            self.outputs.push_back(Output::Send { line, message: record.message.clone() });
        }
        self.outputs.push_back(Output::LineChanged { connected: true });
        self.pump(now);
    }

    fn fail(&mut self, reason: LinkError) {
        if self.failure.is_none() {
            self.stop(reason);
            self.outputs.push_back(Output::Failed(reason));
        }
    }

    fn stop(&mut self, reason: LinkError) {
        if self.failure.is_some() {
            return;
        }
        self.failure = Some(reason);
        self.receipt_at = None;
        if let Some(line) = self.line.take() {
            self.close_line(line);
        }
        if let Some(pending) = self.take_pending() {
            self.close_line(pending.line);
        }
        for queued in self.queues.iter_mut().flat_map(|queue| queue.drain(..)) {
            let _ = queued.done.send(Err(reason));
        }
        for waiting in self.finish.iter_mut().flat_map(|finish| finish.waiting.drain(..)) {
            let _ = waiting.send(Err(reason));
        }
        self.queued_bytes = 0;
        self.sent.clear();
        self.sent_bytes = 0;
        self.partial.clear();
        self.keys = None;
    }

    fn receive_record(&mut self, sequence: u64, sealed: &[u8], now: Instant) {
        let Some(keys) = &self.keys else { return };
        if sequence <= self.received_through {
            return;
        }
        if sequence != self.received_through + 1 {
            self.fail(LinkError::MissingRecord);
            return;
        }
        let plain = match keys.receive.open(sequence, &record_header(sequence), sealed) {
            Ok(plain) => plain,
            Err(reason) => {
                self.fail(reason);
                return;
            }
        };
        self.received_through = sequence;
        self.heard_at = now;
        let content = match Record::decode(&plain) {
            Ok(record) if self.confirm(record.received_through) => record.content,
            _ => {
                self.fail(LinkError::InvalidFrame);
                return;
            }
        };
        if self.other_ended && content != Content::Receipt {
            self.fail(LinkError::InvalidFrame);
            return;
        }
        match content {
            Content::Receipt => {}
            Content::End => self.take_end(now),
            Content::Fragment(fragment) => {
                self.report_later(sealed.len() + MESSAGE_OVERHEAD_BYTES, now);
                self.take_fragment(fragment);
            }
        }
        self.pump(now);
    }

    fn take_fragment(&mut self, fragment: Fragment<'_>) {
        let Fragment { channel, text, last, bytes } = fragment;
        let partial = self.partial.entry(channel).or_insert_with(|| Partial { text, bytes: Vec::new() });
        if partial.text != text {
            self.fail(LinkError::InvalidFrame);
            return;
        }
        if partial.bytes.len() + bytes.len() > PAYLOAD_BYTES_LIMIT {
            self.fail(LinkError::PayloadTooLarge);
            return;
        }
        partial.bytes.extend_from_slice(bytes);
        if !last {
            return;
        }
        let bytes = self.partial.remove(&channel).map(|partial| partial.bytes).unwrap_or_default();
        let payload = if text {
            match String::from_utf8(bytes) {
                Ok(text) => Payload::Text(text),
                Err(_) => {
                    self.fail(LinkError::InvalidFrame);
                    return;
                }
            }
        } else {
            Payload::Binary(bytes)
        };
        self.outputs.push_back(Output::Data { channel, payload });
    }

    fn take_end(&mut self, now: Instant) {
        if !self.partial.is_empty() {
            self.fail(LinkError::InvalidFrame);
            return;
        }
        self.other_ended = true;
        self.send_record(Content::Receipt, now);
        self.outputs.push_back(Output::Ended);
    }

    fn confirm(&mut self, through: u64) -> bool {
        if through > self.sequence {
            return false;
        }
        if through <= self.confirmed_through {
            return true;
        }
        self.confirmed_through = through;
        while let Some(record) = self.sent.pop_front_if(|record| record.sequence <= through) {
            self.sent_bytes -= window_cost(&record.message);
        }
        if let Some(finish) = &mut self.finish
            && finish.sequence.is_some_and(|end| through >= end)
        {
            finish.confirmed = true;
            for waiting in finish.waiting.drain(..) {
                let _ = waiting.send(Ok(()));
            }
        }
        true
    }

    fn pump(&mut self, now: Instant) {
        while self.line.is_some() && self.keys.is_some() && self.sent_bytes < WINDOW_BYTES {
            let Some(channel) = self.next_channel() else {
                if self.finish.as_ref().is_some_and(|finish| finish.sequence.is_none()) {
                    let sequence = self.send_record(Content::End, now);
                    if let Some(finish) = &mut self.finish {
                        finish.sequence = sequence;
                    }
                }
                return;
            };
            let queue = &mut self.queues[channel as usize];
            let Some(queued) = queue.front_mut() else { return };
            let bytes = queued.bytes.split_to(queued.bytes.len().min(FRAGMENT_BYTES));
            let (text, last) = (queued.text, queued.bytes.is_empty());
            let done = if last { queue.pop_front().map(|queued| queued.done) } else { None };
            self.queued_bytes -= bytes.len();
            self.send_record(Content::Fragment(Fragment { channel, text, last, bytes: &bytes }), now);
            if let Some(done) = done {
                let _ = done.send(Ok(()));
            }
        }
    }

    fn next_channel(&mut self) -> Option<LinkChannel> {
        let [rpc, events, files] = LinkChannel::ALL.map(|channel| !self.queues[channel as usize].is_empty());
        if files && ((!rpc && !events) || self.since_files >= FILES_TURN) {
            self.since_files = 0;
            return Some(LinkChannel::Files);
        }
        self.since_files = self.since_files.saturating_add(1);
        if events && (!rpc || self.since_events > 0) {
            self.since_events = 0;
            return Some(LinkChannel::Events);
        }
        self.since_events = self.since_events.saturating_add(1);
        rpc.then_some(LinkChannel::Rpc)
    }

    fn send_record(&mut self, content: Content<'_>, now: Instant) -> Option<u64> {
        let (Some(keys), Some(line)) = (&self.keys, self.line) else { return None };
        let sequence = self.sequence + 1;
        let plain = Record { received_through: self.received_through, content }.encode();
        let sealed = match keys.send.seal(sequence, &record_header(sequence), &plain) {
            Ok(sealed) => sealed,
            Err(reason) => {
                self.fail(reason);
                return None;
            }
        };
        let message = Bytes::from(Frame::Record { sequence, sealed: &sealed }.encode());
        self.sequence = sequence;
        self.sent_bytes += window_cost(&message);
        self.sent.push_back(SentRecord { sequence, message: message.clone() });
        self.unreported_bytes = 0;
        self.receipt_at = None;
        self.sent_at = now;
        self.outputs.push_back(Output::Send { line, message });
        Some(sequence)
    }

    fn report_later(&mut self, bytes: usize, now: Instant) {
        self.unreported_bytes += bytes;
        if self.unreported_bytes >= RECEIPT_BYTES {
            self.send_record(Content::Receipt, now);
        } else {
            self.receipt_at.get_or_insert(now + RECEIPT_DELAY);
        }
    }
}

fn window_cost(message: &[u8]) -> usize {
    message.len() + MESSAGE_OVERHEAD_BYTES
}
