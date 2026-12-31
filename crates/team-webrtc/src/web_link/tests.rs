use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde_json::Value;
use x25519_dalek::StaticSecret;

use super::frames::{
    Content, FRAGMENT_BYTES, Fragment, Frame, Greeting, LinkChannel, LinkId, Record, binding, hex, prologue,
    record_header,
};
use super::noise::{Cipher, Keys, answer, start};
use super::session::Done;
use super::*;
use crate::page::Payload;

const HOST_ID: &str = "host-web-path";
const SESSION_ID: &str = "session-web-path";
const CLIENT_SECRET: &str = "893e28b9dc6ca8d611ab664754b8ceb7bac5117349a4439a6b0569da977c464a";
const HOST_SECRET: &str = "bbdb4cdbd309f1a1f2e1456967fe288cadd6f712d65dc7b7793d5e63da6b375b";

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../../packages/contracts/test-vectors/web-path-v1.json")).unwrap()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

fn bytes_of<const LENGTH: usize>(text: &str) -> [u8; LENGTH] {
    unhex(text).try_into().unwrap()
}

fn secret(text: &str) -> StaticSecret {
    StaticSecret::from(bytes_of::<32>(text))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn sha256(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

struct Handshake {
    client_hello: Vec<u8>,
    host_hello: Vec<u8>,
    client_keys: Keys,
    host_keys: Keys,
}

fn vector_handshake(vectors: &Value) -> Handshake {
    let link_id: LinkId = bytes_of(text(&vectors["linkId"]));
    let prologue = prologue(text(&vectors["hostId"]), text(&vectors["sessionId"]), &link_id);
    assert_eq!(hex(&prologue), text(&vectors["prologue"]));
    assert_eq!(prologue, text(&vectors["prologueText"]).as_bytes());
    let (initiator, hello) = start(&prologue, secret(text(&vectors["clientEphemeralSecretKey"])), &[]);
    let answered = answer(&prologue, &secret(text(&vectors["hostEphemeralSecretKey"])), &[], &hello).unwrap();
    let (client_keys, payload) = initiator.finish(&answered.message).unwrap();
    assert!(payload.is_empty() && answered.payload.is_empty());
    Handshake {
        client_hello: Frame::ClientHello { link_id, noise: hello.try_into().unwrap() }.encode(),
        host_hello: Frame::HostHello { link_id, noise: answered.message.try_into().unwrap() }.encode(),
        client_keys,
        host_keys: answered.keys,
    }
}

fn record_key<'a>(handshake: &'a Handshake, from: &Value) -> &'a [u8; 32] {
    if from == "client" { &handshake.client_keys.to_host } else { &handshake.host_keys.to_client }
}

#[test]
fn the_handshake_gives_the_bytes_of_the_public_noise_test_vector() {
    let messages = [
        (
            "4c756477696720766f6e204d69736573",
            "ca35def5ae56cec33dc2036731ab14896bc4c75dbb07a61f879f8e3afa4c79444c756477696720766f6e204d69736573",
        ),
        (
            "4d757272617920526f746862617264",
            "95ebc60d2b1fa672c1f46a8aa265ef51bfe38e7ccb39ec5be34069f144808843a0ff96bdf86b579ef7dbf94e812a7470b903c20a85a87e3a1fe863264ae547",
        ),
        ("462e20412e20486179656b", "eb1a3e3d80c1792b1bb9cb0e1382f8d8322bfb1ca7c4c8517bb686"),
        ("4361726c204d656e676572", "c781b198d2a974eb1da2c7d518c000cf6396de87ca540963c03713"),
        ("4a65616e2d426170746973746520536179", "c77048eb6919fdfe8fe45842bfc5b8d1ff50d1e20c717453ccdfe6176d805b996d"),
        (
            "457567656e2042f6686d20766f6e2042617765726b",
            "61834d7069dcfb7a1adf8d5ac910f83fa04c73a67789895c6f5f995c5db2ce88e49b124178",
        ),
    ];
    let prologue = unhex("4a6f686e2047616c74");
    let (initiator, hello) = start(&prologue, secret(CLIENT_SECRET), &unhex(messages[0].0));
    assert_eq!(hex(&hello), messages[0].1);
    let answered = answer(&prologue, &secret(HOST_SECRET), &unhex(messages[1].0), &hello).unwrap();
    assert_eq!(hex(&answered.payload), messages[0].0);
    assert_eq!(hex(&answered.message), messages[1].1);
    let (keys, payload) = initiator.finish(&answered.message).unwrap();
    assert_eq!(hex(&payload), messages[1].0);
    let hash = "9223fec1b892ec9d0dc2fb3bbeb261f170d1ea679f9c44ccf34aa131b4f5d97e";
    assert_eq!((hex(&keys.handshake_hash).as_str(), hex(&answered.keys.handshake_hash).as_str()), (hash, hash));
    for (index, (plain, sealed)) in messages[2..].iter().enumerate() {
        let (send, receive) = if index % 2 == 0 {
            (&keys.to_host, &answered.keys.to_host)
        } else {
            (&answered.keys.to_client, &keys.to_client)
        };
        let counter = (index / 2) as u64;
        assert_eq!(hex(&Cipher::new(send).unwrap().seal(counter, &[], &unhex(plain)).unwrap()), *sealed);
        assert_eq!(hex(&Cipher::new(receive).unwrap().open(counter, &[], &unhex(sealed)).unwrap()), *plain);
    }
}

#[test]
fn the_shared_test_vectors_match_on_both_sides() {
    let vectors = vectors();
    let handshake = vector_handshake(&vectors);
    let link_id: LinkId = bytes_of(text(&vectors["linkId"]));
    assert_eq!(hex(&handshake.client_hello), text(&vectors["clientHello"]));
    assert_eq!(hex(&handshake.host_hello), text(&vectors["hostHello"]));
    for keys in [&handshake.client_keys, &handshake.host_keys] {
        assert_eq!(hex(&keys.to_host), text(&vectors["clientToHostKey"]));
        assert_eq!(hex(&keys.to_client), text(&vectors["hostToClientKey"]));
        assert_eq!(binding(&keys.handshake_hash), text(&vectors["binding"]));
    }
    let received_through = vectors["resume"]["receivedThrough"].as_u64().unwrap();
    for (frame, expected) in [
        (Frame::Resume { link_id, received_through }, &vectors["resume"]["message"]),
        (Frame::UnknownLink { link_id }, &vectors["unknownLink"]),
    ] {
        assert_eq!(hex(&frame.encode()), text(expected));
        assert_eq!(Frame::decode(&unhex(text(expected))), Ok(frame));
    }
    assert_eq!(Frame::UnknownLink { link_id }.encode().len(), 18);

    for entry in vectors["records"].as_array().unwrap() {
        let bytes = unhex(text(&entry["bytes"]));
        let channel = match entry["channel"].as_str() {
            Some("rpc") => Some(LinkChannel::Rpc),
            Some("events") => Some(LinkChannel::Events),
            Some("files") => Some(LinkChannel::Files),
            _ => None,
        };
        let content = match channel {
            Some(channel) => Content::Fragment(Fragment {
                channel,
                text: entry["text"] == true,
                last: entry["last"] == true,
                bytes: &bytes,
            }),
            None if entry["end"] == true => Content::End,
            None => Content::Receipt,
        };
        let record = Record { received_through: entry["receivedThrough"].as_u64().unwrap(), content };
        let sequence = entry["sequence"].as_u64().unwrap();
        let cipher = Cipher::new(record_key(&handshake, &entry["from"])).unwrap();
        let plain = record.encode();
        assert_eq!(hex(&plain), text(&entry["plain"]));
        let sealed = cipher.seal(sequence, &record_header(sequence), &plain).unwrap();
        assert_eq!(hex(&Frame::Record { sequence, sealed: &sealed }.encode()), text(&entry["message"]));
        let message = unhex(text(&entry["message"]));
        let Ok(Frame::Record { sequence: read, sealed }) = Frame::decode(&message) else { panic!("no record") };
        assert_eq!(read, sequence);
        let opened = cipher.open(sequence, &record_header(sequence), sealed).unwrap();
        assert_eq!(Record::decode(&opened), Ok(record));
    }

    let split = &vectors["splitMessage"];
    let content = format!("{}é", "a".repeat(FRAGMENT_BYTES - 1));
    let cipher = Cipher::new(record_key(&handshake, &split["from"])).unwrap();
    let parts: Vec<&[u8]> = content.as_bytes().chunks(FRAGMENT_BYTES).collect();
    let expected = split["parts"].as_array().unwrap();
    assert_eq!(parts.len(), expected.len());
    for (bytes, part) in parts.into_iter().zip(expected) {
        assert_eq!(bytes.len() as u64, part["byteLength"].as_u64().unwrap());
        let sequence = part["sequence"].as_u64().unwrap();
        let fragment = Fragment { channel: LinkChannel::Events, text: true, last: part["last"] == true, bytes };
        let record = Record {
            received_through: part["receivedThrough"].as_u64().unwrap(),
            content: Content::Fragment(fragment),
        };
        let plain = record.encode();
        let sealed = cipher.seal(sequence, &record_header(sequence), &plain).unwrap();
        assert_eq!(sha256(&plain), text(&part["plainSha256"]));
        assert_eq!(sha256(&Frame::Record { sequence, sealed: &sealed }.encode()), text(&part["messageSha256"]));
    }
}

fn accepts(vectors: &Value, kind: &str, input: &[u8]) -> bool {
    let handshake = vector_handshake(vectors);
    let link_id: LinkId = bytes_of(text(&vectors["linkId"]));
    let prologue = prologue(text(&vectors["hostId"]), text(&vectors["sessionId"]), &link_id);
    match (kind, Frame::decode(input)) {
        ("record-content", _) => Record::decode(input).is_ok(),
        ("frame", frame) => frame.is_ok(),
        ("client-to-host-record", Ok(Frame::Record { sequence, sealed })) => {
            Cipher::new(&handshake.host_keys.to_host).unwrap().open(sequence, &record_header(sequence), sealed).is_ok()
        }
        ("client-hello", Ok(Frame::ClientHello { noise, .. })) => {
            answer(&prologue, &secret(HOST_SECRET), &[], &noise).is_ok()
        }
        ("host-hello", Ok(Frame::HostHello { noise, .. })) => {
            start(&prologue, secret(CLIENT_SECRET), &[]).0.finish(&noise).is_ok()
        }
        (kind, frame) => panic!("{kind} is no {frame:?}"),
    }
}

#[test]
fn all_inputs_that_must_be_refused_are_refused() {
    let vectors = vectors();
    let refused = vectors["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 30);
    for entry in refused {
        let (kind, name) = (text(&entry["kind"]), text(&entry["name"]));
        assert!(!accepts(&vectors, kind, &unhex(text(&entry["bytes"]))), "{kind}: {name}");
    }
    let good = unhex(text(&vectors["records"][0]["message"]));
    assert!(accepts(&vectors, "client-to-host-record", &good));
    assert!(accepts(&vectors, "client-hello", &unhex(text(&vectors["clientHello"]))));
    assert!(accepts(&vectors, "host-hello", &unhex(text(&vectors["hostHello"]))));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    Host,
    Device,
}

type Change = Box<dyn Fn(To, &[u8], usize) -> Vec<Vec<u8>>>;

struct Wire {
    change: Change,
    delays: [Duration; 2],
    counts: [usize; 2],
    open: bool,
    cut: bool,
    host: Option<LinkId>,
    seen: Vec<(To, Bytes)>,
}

impl Wire {
    fn cost(&self, to: To) -> usize {
        self.seen.iter().filter(|(at, _)| *at == to).map(|(_, message)| message.len() + MESSAGE_OVERHEAD_BYTES).sum()
    }
}

enum Event {
    Message { line: LineId, to: To, message: Vec<u8> },
    Closed { line: LineId, to: To },
}

#[derive(Default)]
struct Log {
    received: Vec<(LinkChannel, Payload)>,
    bindings: Vec<String>,
    failures: Vec<LinkError>,
    attach_failures: usize,
    ended: usize,
    line_changes: Vec<bool>,
}

impl Log {
    fn on(&self, channel: LinkChannel) -> Vec<Payload> {
        self.received.iter().filter(|(on, _)| *on == channel).map(|(_, payload)| payload.clone()).collect()
    }
}

struct World {
    now: Instant,
    device: Link,
    hosts: Vec<(LinkId, Link)>,
    host_id: &'static str,
    session_id: &'static str,
    wires: Vec<Wire>,
    events: BTreeMap<(Instant, u64), Event>,
    order: u64,
    device_log: Log,
    host_log: Log,
}

fn ms(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn as_sent() -> Change {
    Box::new(|_, message, _| vec![message.to_vec()])
}

fn changed(message: &[u8], at: usize) -> Vec<u8> {
    let mut message = message.to_vec();
    message[at] ^= 1;
    message
}

fn is_record(message: &[u8]) -> bool {
    matches!(Frame::decode(message), Ok(Frame::Record { .. }))
}

fn drop_records_to_the_device() -> Change {
    Box::new(|to, message, _| if to == To::Device && is_record(message) { vec![] } else { vec![message.to_vec()] })
}

impl World {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            now,
            device: Link::device(HOST_ID, SESSION_ID, now),
            hosts: Vec::new(),
            host_id: HOST_ID,
            session_id: SESSION_ID,
            wires: Vec::new(),
            events: BTreeMap::new(),
            order: 0,
            device_log: Log::default(),
            host_log: Log::default(),
        }
    }

    fn opened() -> Self {
        let mut world = Self::new();
        world.connect(as_sent(), [0, 0]);
        world.run(1);
        assert_eq!(world.device_log.bindings.len(), 1);
        assert_eq!(world.device_log.bindings, world.host_log.bindings);
        world
    }

    fn opened_on(change: Change) -> Self {
        let mut world = Self::new();
        world.connect(change, [0, 0]);
        world.run(1);
        assert_eq!(world.device_log.bindings.len(), 1);
        world
    }

    fn connect(&mut self, change: Change, delays: [u64; 2]) -> usize {
        let line = self.wires.len();
        self.wires.push(Wire {
            change,
            delays: delays.map(ms),
            counts: [0; 2],
            open: true,
            cut: false,
            host: None,
            seen: Vec::new(),
        });
        self.device.attach_device(line as LineId, self.now);
        self.flush();
        line
    }

    fn host(&mut self) -> &mut Link {
        &mut self.hosts.last_mut().unwrap().1
    }

    fn device_sends(&mut self, channel: LinkChannel, payload: impl Into<Payload>) -> Done {
        let done = self.device.send(channel, payload.into(), self.now);
        self.flush();
        done
    }

    fn host_sends(&mut self, channel: LinkChannel, payload: impl Into<Payload>) -> Done {
        let now = self.now;
        let done = self.host().send(channel, payload.into(), now);
        self.flush();
        done
    }

    fn later(&mut self, wait: Duration, event: Event) {
        self.order += 1;
        self.events.insert((self.now + wait, self.order), event);
    }

    fn write(&mut self, line: LineId, to: To, message: Bytes) {
        let wire = &mut self.wires[line as usize];
        if !wire.open {
            return;
        }
        wire.counts[to as usize] += 1;
        let parts = (wire.change)(to, &message, wire.counts[to as usize]);
        wire.seen.push((to, message));
        let wait = wire.delays[to as usize];
        for message in parts {
            self.later(wait, Event::Message { line, to, message });
        }
    }

    fn close_wire(&mut self, line: LineId, cut: bool) {
        let wire = &mut self.wires[line as usize];
        wire.cut |= cut;
        if !std::mem::replace(&mut wire.open, false) {
            return;
        }
        let delays = if cut { [Duration::ZERO; 2] } else { wire.delays };
        self.later(delays[To::Host as usize], Event::Closed { line, to: To::Host });
        self.later(delays[To::Device as usize], Event::Closed { line, to: To::Device });
    }

    fn cut(&mut self, line: usize) {
        self.close_wire(line as LineId, true);
        self.run(1);
    }

    fn flush(&mut self) {
        while let Some(output) = self.device.next_output() {
            self.take(To::Host, output);
        }
        for index in 0..self.hosts.len() {
            while let Some(output) = self.hosts[index].1.next_output() {
                self.take(To::Device, output);
            }
        }
    }

    fn take(&mut self, to: To, output: Output) {
        let log = if to == To::Host { &mut self.device_log } else { &mut self.host_log };
        match output {
            Output::Send { line, message } => self.write(line, to, message),
            Output::Close { line } => self.close_wire(line, false),
            Output::Open { binding } => log.bindings.push(binding),
            Output::Data { channel, payload } => log.received.push((channel, payload)),
            Output::LineChanged { connected } => log.line_changes.push(connected),
            Output::AttachFailed => log.attach_failures += 1,
            Output::Ended => log.ended += 1,
            Output::Failed(reason) => log.failures.push(reason),
        }
    }

    fn host_link(&mut self, link_id: LinkId) -> Option<&mut Link> {
        self.hosts.iter_mut().find(|(id, _)| *id == link_id).map(|(_, link)| link)
    }

    fn handle(&mut self, event: Event) {
        let now = self.now;
        match event {
            Event::Message { line, .. } if self.wires[line as usize].cut => {}
            Event::Message { line, to: To::Device, message } => self.device.receive(line, &message, now),
            Event::Message { line, to: To::Host, message } => match self.wires[line as usize].host {
                Some(link_id) => {
                    if let Some(link) = self.host_link(link_id) {
                        link.receive(line, &message, now);
                    }
                }
                None => self.greet(line, &message),
            },
            Event::Closed { line, to: To::Device } => self.device.line_closed(line),
            Event::Closed { line, to: To::Host } => {
                if let Some(link_id) = self.wires[line as usize].host
                    && let Some(link) = self.host_link(link_id)
                {
                    link.line_closed(line);
                }
            }
        }
        self.flush();
    }

    fn greet(&mut self, line: LineId, message: &[u8]) {
        let now = self.now;
        let Some(greeting) = Greeting::read(message) else {
            self.close_wire(line, true);
            return;
        };
        let link_id = *greeting.link_id();
        if self.host_link(link_id).is_none() {
            if matches!(greeting, Greeting::Resume { .. }) {
                self.write(line, To::Device, greeting.refusal().into());
                self.close_wire(line, false);
                return;
            }
            self.hosts.push((link_id, Link::host(self.host_id, self.session_id, link_id, now)));
        }
        self.wires[line as usize].host = Some(link_id);
        if let Some(link) = self.host_link(link_id) {
            link.attach_host(line, greeting, now);
        }
    }

    fn run(&mut self, milliseconds: u64) {
        let end = self.now + ms(milliseconds);
        loop {
            let event_at = self.events.keys().next().map(|(at, _)| *at);
            let deadlines =
                self.hosts.iter().map(|(_, link)| link).chain([&self.device]).filter_map(Link::next_deadline);
            let Some(next) = deadlines.chain(event_at).min().filter(|next| *next <= end) else { break };
            self.now = self.now.max(next);
            if event_at.is_some_and(|at| at <= self.now) {
                if let Some((_, event)) = self.events.pop_first() {
                    self.handle(event);
                }
                continue;
            }
            let now = self.now;
            self.device.tick(now);
            for (_, link) in &mut self.hosts {
                link.tick(now);
            }
            self.flush();
        }
        self.now = end;
    }

    fn assert_no_failure(&self) {
        assert_eq!((&self.device_log.failures[..], &self.host_log.failures[..]), (&[][..], &[][..]));
    }
}

fn payloads(texts: impl IntoIterator<Item = String>) -> Vec<Payload> {
    texts.into_iter().map(Payload::Text).collect()
}

fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|index| (index * 31 % 251) as u8).collect()
}

#[test]
fn text_and_bytes_arrive_in_order_and_chat_passes_a_file() {
    let mut world = World::opened();
    let large = pattern(1_500_000);
    let mut file = world.device_sends(LinkChannel::Files, Payload::Binary(large.clone()));
    assert!(file.try_recv().is_err(), "the file does not fit into the window");
    for text in ["first", "", "last"] {
        world.device_sends(LinkChannel::Rpc, text);
    }
    world.device_sends(LinkChannel::Events, "é ✓");
    world.host_sends(LinkChannel::Events, "from the host");
    world.run(1_000);
    let received = &world.host_log.received;
    assert_eq!(received.len(), 5);
    assert_eq!(received[4], (LinkChannel::Files, Payload::Binary(large)));
    assert_eq!(world.host_log.on(LinkChannel::Rpc), ["first", "", "last"].map(Payload::from));
    assert_eq!(world.host_log.on(LinkChannel::Events), [Payload::from("é ✓")]);
    assert_eq!(world.device_log.received, [(LinkChannel::Events, Payload::from("from the host"))]);
    assert_eq!(file.try_recv(), Ok(Ok(())));
    assert!(world.wires[0].seen.iter().all(|(_, message)| message.len() <= MESSAGE_BYTES_LIMIT));
    world.assert_no_failure();
}

#[test]
fn a_cut_line_continues_on_a_new_line_without_loss_or_repeats() {
    let mut world = World::new();
    let mut line = world.connect(as_sent(), [1, 1]);
    world.run(5);
    let (mut requests, mut events, mut answers) = (Vec::new(), Vec::new(), Vec::new());
    for index in 0..300 {
        let message = format!("message {index} {}", "x".repeat(index * 20));
        let (channel, sent) =
            if index % 3 == 0 { (LinkChannel::Rpc, &mut requests) } else { (LinkChannel::Events, &mut events) };
        sent.push(message.clone());
        world.device_sends(channel, message);
        answers.push(format!("answer {index}"));
        world.host_sends(LinkChannel::Events, format!("answer {index}"));
        if index % 40 == 39 {
            world.run(4);
            world.cut(line);
            line = world.connect(as_sent(), [1, 1]);
        }
    }
    world.run(2_000);
    assert_eq!(world.host_log.on(LinkChannel::Rpc), payloads(requests));
    assert_eq!(world.host_log.on(LinkChannel::Events), payloads(events));
    assert_eq!(world.device_log.on(LinkChannel::Events), payloads(answers));
    assert_eq!((world.device_log.bindings.len(), world.hosts.len()), (1, 1));
    world.assert_no_failure();
}

#[test]
fn a_move_between_lines_of_different_speed_loses_doubles_and_reorders_nothing() {
    let moves = [
        ([1, 1], [0, 0]),
        ([1, 1], [20, 20]),
        ([1, 1], [80, 80]),
        ([1, 1], [200, 200]),
        ([1, 1], [250, 250]),
        ([100, 100], [1, 1]),
        ([1, 1], [200, 5]),
        ([1, 1], [5, 200]),
        ([150, 1], [10, 10]),
    ];
    for (first, second) in moves {
        let mut world = World::new();
        world.connect(as_sent(), first);
        world.run(400);
        let file = pattern(400_000);
        let mut sent: [Vec<(LinkChannel, Payload)>; 2] = Default::default();
        let mut line = 0;
        for index in 0..400 {
            if index == 60 {
                line = world.connect(as_sent(), second);
            }
            let channel = if index % 3 == 0 { LinkChannel::Rpc } else { LinkChannel::Events };
            let mut batch = vec![
                (To::Host, channel, Payload::Text(format!("request {index} {}", "x".repeat(index % 50 * 100)))),
                (To::Device, channel, Payload::Text(format!("event {index} {}", "y".repeat(index % 50 * 400)))),
            ];
            if index % 200 == 50 {
                batch.extend([To::Host, To::Device].map(|to| (to, LinkChannel::Files, Payload::Binary(file.clone()))));
            }
            for (to, channel, payload) in batch {
                let mut done = if to == To::Host {
                    world.device_sends(channel, payload.clone())
                } else {
                    world.host_sends(channel, payload.clone())
                };
                assert!(!matches!(done.try_recv(), Ok(Err(_))), "{first:?} to {second:?}: refused");
                sent[to as usize].push((channel, payload));
            }
            world.run(2);
        }
        world.run(60_000);
        world.assert_no_failure();
        for (log, sent) in
            [(&world.host_log, &sent[To::Host as usize]), (&world.device_log, &sent[To::Device as usize])]
        {
            for channel in LinkChannel::ALL {
                let expected: Vec<Payload> =
                    sent.iter().filter(|(on, _)| *on == channel).map(|(_, payload)| payload.clone()).collect();
                assert!(log.on(channel) == expected, "{first:?} to {second:?}: {channel:?} changed");
            }
        }
        assert!(!world.wires[0].open && world.wires[line].open);
        assert_eq!(world.device_log.bindings.len(), 1);
    }
}

#[test]
fn a_lost_answer_ends_the_waiting_line_and_the_next_line_works() {
    for resumes in [true, false] {
        let mut world = if resumes { World::opened() } else { World::new() };
        if resumes {
            world.cut(0);
        }
        let line = world.connect(
            Box::new(|to, message, _| match Frame::decode(message) {
                Ok(Frame::Resume { .. }) if to == To::Device => vec![],
                Ok(Frame::HostHello { .. }) => vec![],
                _ => vec![message.to_vec()],
            }),
            [0, 0],
        );
        world.device_sends(LinkChannel::Rpc, "waits");
        world.run(9_999);
        assert!(world.wires[line].open && world.device_log.attach_failures == 0);
        world.run(1);
        assert!(!world.wires[line].open && world.device_log.attach_failures == 1);
        world.connect(as_sent(), [0, 0]);
        world.run(11_000);
        assert_eq!(world.host_log.received, [(LinkChannel::Rpc, Payload::from("waits"))]);
        assert!(world.device.connected() && world.device_log.attach_failures == 1);
        world.assert_no_failure();
    }
}

#[test]
fn bytes_from_an_old_line_do_not_end_the_link() {
    let mut world = World::opened();
    world.device_sends(LinkChannel::Rpc, "one");
    let old = world.wires[0].seen.iter().find(|(_, message)| is_record(message)).unwrap().1.to_vec();
    let second = world.connect(as_sent(), [0, 0]);
    world.run(200);
    assert!(!world.wires[0].open && world.wires[second].open);
    let resume = Frame::Resume { link_id: [7; LINK_ID_BYTES], received_through: 0 }.encode();
    for bytes in [vec![9], vec![], vec![0; 30_000], changed(&old, old.len() - 1), old, resume] {
        let now = world.now;
        world.device.receive(0, &bytes, now);
        world.host().receive(0, &bytes, now);
        world.flush();
    }
    world.device_sends(LinkChannel::Rpc, "two");
    world.host_sends(LinkChannel::Events, "three");
    world.run(10);
    assert_eq!(world.host_log.on(LinkChannel::Rpc), ["one", "two"].map(Payload::from));
    assert_eq!(world.device_log.received.len(), 1);
    world.assert_no_failure();
}

fn with_resume_number(direction: To, received_through: u64) -> Change {
    Box::new(move |to, message, _| match Frame::decode(message) {
        Ok(Frame::Resume { link_id, .. }) if to == direction => {
            vec![Frame::Resume { link_id, received_through }.encode()]
        }
        _ => vec![message.to_vec()],
    })
}

#[test]
fn a_false_resume_number_ends_the_link_and_hides_no_loss() {
    let mut world = World::opened_on(drop_records_to_the_device());
    for index in 0..5 {
        world.host_sends(LinkChannel::Events, format!("lost {index}"));
    }
    world.cut(0);
    world.connect(with_resume_number(To::Host, 5), [0, 0]);
    world.run(5);
    world.host_sends(LinkChannel::Events, "after");
    world.run(5);
    assert_eq!(world.device_log.failures, [LinkError::MissingRecord]);
    assert!(world.device_log.received.is_empty());

    let mut world = World::opened();
    world.device_sends(LinkChannel::Rpc, "one");
    world.run(5);
    world.cut(0);
    world.connect(with_resume_number(To::Device, 1_000), [0, 0]);
    world.run(5);
    assert_eq!(world.device_log.failures, [LinkError::MissingRecord]);
}

#[test]
fn a_resume_from_somebody_without_the_keys_gives_no_access() {
    let mut world = World::opened();
    world.device_sends(LinkChannel::Rpc, "one");
    world.run(5);
    let link_id = world.hosts[0].0;
    let now = world.now;
    world.host().attach_host(9, Greeting::Resume { link_id, received_through: 0 }, now);
    world.host().send(LinkChannel::Events, "a secret".into(), now);
    let fragment = Fragment { channel: LinkChannel::Rpc, text: true, last: true, bytes: b"attack" };
    let mut sealed = Record { received_through: 0, content: Content::Fragment(fragment) }.encode();
    sealed.extend([0; 16]);
    world.host().receive(9, &Frame::Record { sequence: 2, sealed: &sealed }.encode(), now);
    let mut answers = Vec::new();
    while let Some(output) = world.host().next_output() {
        match output {
            Output::Send { line: 9, message } => answers.extend_from_slice(&message),
            Output::Data { .. } | Output::Open { .. } => panic!("the host used the line of the attacker"),
            _ => {}
        }
    }
    assert!(!answers.is_empty() && !answers.windows(8).any(|part| part == b"a secret"));
    assert_eq!(world.host().failure(), Some(LinkError::WrongKey));
}

#[test]
fn both_sides_finish_with_nothing_lost_over_a_cut_line() {
    let mut world = World::new();
    world.connect(as_sent(), [5, 5]);
    world.run(20);
    for index in 0..200 {
        world.device_sends(LinkChannel::Rpc, format!("request {index}"));
        world.host_sends(LinkChannel::Events, format!("event {index}"));
    }
    world.host_sends(LinkChannel::Files, Payload::Binary(pattern(500_000)));
    let now = world.now;
    let mut device_done = world.device.finish(now);
    let mut host_done = world.host().finish(now);
    world.flush();
    assert_eq!(world.device_sends(LinkChannel::Rpc, "late").try_recv(), Ok(Err(LinkError::Ended)));
    world.run(8);
    world.cut(0);
    assert!(device_done.try_recv().is_err() && host_done.try_recv().is_err());
    world.connect(as_sent(), [5, 5]);
    let mut counts = [None, None];
    for _ in 0..2_000 {
        world.run(1);
        if counts[0].is_none() && device_done.try_recv() == Ok(Ok(())) {
            counts[0] = Some(world.host_log.received.len());
        }
        if counts[1].is_none() && host_done.try_recv() == Ok(Ok(())) {
            counts[1] = Some(world.device_log.received.len());
        }
    }
    assert_eq!(counts, [Some(200), Some(201)]);
    assert_eq!((world.device_log.ended, world.host_log.ended), (1, 1));
    assert_eq!(world.device.finish(world.now).try_recv(), Ok(Ok(())));
    world.assert_no_failure();
}

#[test]
fn a_bad_first_frame_or_other_names_give_no_link_and_leave_no_open_line() {
    let zero_key: [Change; 2] = [
        Box::new(|_, message, _| match Frame::decode(message) {
            Ok(Frame::ClientHello { link_id, .. }) => vec![Frame::ClientHello { link_id, noise: [0; 32] }.encode()],
            _ => vec![message.to_vec()],
        }),
        Box::new(|_, message, _| match Frame::decode(message) {
            Ok(Frame::HostHello { link_id, .. }) => vec![Frame::HostHello { link_id, noise: [0; 48] }.encode()],
            _ => vec![message.to_vec()],
        }),
    ];
    for change in zero_key {
        let mut world = World::new();
        let line = world.connect(change, [0, 0]);
        world.run(5);
        assert!(!world.wires[line].open);
        assert!(world.device_log.bindings.is_empty());
    }
    for (host_id, session_id) in [("host-other", SESSION_ID), (HOST_ID, "session-other")] {
        let mut world = World::new();
        (world.host_id, world.session_id) = (host_id, session_id);
        let line = world.connect(as_sent(), [0, 0]);
        world.run(5);
        assert_eq!(world.device_log.failures, [LinkError::WrongKey]);
        assert!(world.device_log.bindings.is_empty() && !world.wires[line].open);
    }
}

#[test]
fn a_sender_without_confirmations_stops_at_the_window() {
    let mut world = World::opened_on(drop_records_to_the_device());
    for _ in 0..5_000 {
        world.device_sends(LinkChannel::Rpc, "");
    }
    world.run(100);
    assert!(world.wires[0].cost(To::Host) <= WINDOW_BYTES + 2 * MESSAGE_BYTES_LIMIT);

    let mut world = World::opened_on(drop_records_to_the_device());
    world.device_sends(LinkChannel::Files, Payload::Binary(vec![0; 3_000_000]));
    world.run(300);
    let cost = world.wires[0].cost(To::Host);
    assert!((WINDOW_BYTES..=WINDOW_BYTES + 2 * MESSAGE_BYTES_LIMIT).contains(&cost), "{cost}");
}

#[test]
fn a_host_that_lost_the_link_tells_the_device() {
    let mut world = World::opened();
    world.cut(0);
    world.hosts.clear();
    world.connect(as_sent(), [0, 0]);
    world.run(5);
    assert_eq!(world.device_log.failures, [LinkError::UnknownLink]);
}

#[test]
fn a_known_link_refuses_a_second_hello() {
    let mut world = World::opened();
    let (link_id, now) = (world.hosts[0].0, world.now);
    world.host().attach_host(9, Greeting::ClientHello { link_id, noise: [9; 32] }, now);
    let refusal = Frame::UnknownLink { link_id }.encode();
    assert_eq!(world.host().next_output(), Some(Output::Send { line: 9, message: refusal.into() }));
    assert_eq!(world.host().next_output(), Some(Output::Close { line: 9 }));
    world.device_sends(LinkChannel::Rpc, "one");
    world.run(5);
    assert_eq!(world.host_log.received.len(), 1);
}

#[test]
fn too_much_waiting_data_and_a_too_large_message_are_refused() {
    let mut world = World::new();
    let mut too_large = world.device_sends(LinkChannel::Rpc, Payload::Binary(vec![0; PAYLOAD_BYTES_LIMIT + 1]));
    assert_eq!(too_large.try_recv(), Ok(Err(LinkError::PayloadTooLarge)));
    for _ in 0..2 {
        world.device_sends(LinkChannel::Files, Payload::Binary(vec![0; PAYLOAD_BYTES_LIMIT]));
    }
    assert_eq!(world.device_sends(LinkChannel::Rpc, "x").try_recv(), Ok(Err(LinkError::QueueFull)));
}

#[test]
fn the_host_stops_on_changed_removed_and_foreign_records() {
    let attacks: [(Change, LinkError); 3] = [
        (
            Box::new(|to, message, count| {
                vec![if to == To::Host && count == 3 { changed(message, message.len() - 1) } else { message.to_vec() }]
            }),
            LinkError::WrongKey,
        ),
        (
            Box::new(|to, message, count| {
                vec![if to == To::Host && count == 3 { changed(message, 9) } else { message.to_vec() }]
            }),
            LinkError::MissingRecord,
        ),
        (
            Box::new(|to, message, count| if to == To::Host && count == 3 { vec![] } else { vec![message.to_vec()] }),
            LinkError::MissingRecord,
        ),
    ];
    for (change, reason) in attacks {
        let mut world = World::opened_on(change);
        for index in 0..5 {
            world.device_sends(LinkChannel::Rpc, format!("m{index}"));
        }
        world.run(5);
        assert_eq!(world.host_log.failures, [reason]);
        assert_eq!(world.host_log.received.len(), 1);
    }

    let mut first = World::opened();
    first.device_sends(LinkChannel::Rpc, "secret");
    let foreign = first.wires[0].seen.iter().find(|(_, message)| is_record(message)).unwrap().1.to_vec();
    let mut second = World::opened_on(Box::new(move |to, message, _| {
        vec![if to == To::Host && is_record(message) { foreign.clone() } else { message.to_vec() }]
    }));
    second.device_sends(LinkChannel::Rpc, "other");
    second.run(5);
    assert_eq!(second.host_log.failures, [LinkError::WrongKey]);
    assert!(second.host_log.received.is_empty());
}

#[test]
fn a_repeated_record_is_used_one_time() {
    let mut world = World::opened_on(Box::new(|to, message, _| {
        vec![message.to_vec(); if to == To::Host && is_record(message) { 3 } else { 1 }]
    }));
    for index in 0..20 {
        world.device_sends(LinkChannel::Rpc, format!("m{index}"));
    }
    world.run(500);
    assert_eq!(world.host_log.received.len(), 20);
    world.assert_no_failure();
}

#[test]
fn a_quiet_line_stays_open_and_a_silent_line_closes_after_60_seconds() {
    let mut world = World::opened();
    let before = world.wires[0].seen.len();
    world.run(24_000);
    assert_eq!(world.wires[0].seen.len(), before);
    world.run(5 * 60_000);
    assert!(world.wires[0].open && world.device.connected() && world.wires[0].seen.len() > before + 20);

    let mut world = World::opened_on(drop_records_to_the_device());
    world.run(59_000);
    assert!(world.device.connected());
    world.run(2_000);
    assert!(!world.device.connected() && !world.wires[0].open);
    assert_eq!(world.device_log.line_changes, [true, false]);
    world.connect(as_sent(), [0, 0]);
    world.host_sends(LinkChannel::Events, "still here");
    world.run(5);
    assert_eq!(world.device_log.received, [(LinkChannel::Events, Payload::from("still here"))]);
    world.assert_no_failure();
}

#[test]
fn a_received_message_is_confirmed_after_150_milliseconds() {
    let mut world = World::opened();
    world.device_sends(LinkChannel::Rpc, "one");
    world.run(149);
    let to_device = |world: &World| world.wires[0].seen.iter().filter(|(to, _)| *to == To::Device).count();
    assert_eq!(to_device(&world), 1);
    world.run(2);
    assert_eq!(to_device(&world), 2);
}
