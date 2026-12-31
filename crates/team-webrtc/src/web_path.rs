use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::messages::{Binding, Channel};
use crate::page::Payload;
use crate::signal_socket::{self, SignalSocket};
use crate::web_link::{
    GREETING_LIMIT, Greeting, LineId, Link, LinkChannel, LinkError, MESSAGE_BYTES_LIMIT, Output, PAYLOAD_BYTES_LIMIT,
    QUEUE_BYTES_LIMIT, ROUTE, SILENCE_LIMIT, VERSION,
};

const FINISH_LIMIT: Duration = Duration::from_secs(10);

const LOG: &str = "team-web-path";
const JOIN_LIMIT: Duration = Duration::from_secs(30);
const CLOSE_LIMIT: Duration = Duration::from_secs(5);
const SIGN_IN_LIMIT: Duration = Duration::from_secs(30);
const LOST_LINK_LIMIT: Duration = Duration::from_secs(60);
const HELD_LINK_LIMIT: Duration = Duration::from_secs(10 * 60);
const MAXIMUM_HELD_LINKS: usize = 8;

static NEXT_LINK: AtomicU64 = AtomicU64::new(1);
static HELD_LINKS: Mutex<Vec<HeldLink>> = Mutex::new(Vec::new());

#[derive(Clone, PartialEq, Eq)]
pub struct WebPathOffer {
    pub connection_id: String,
    pub path_id: String,
    pub token: String,
    pub expires_in: Duration,
}

impl std::fmt::Debug for WebPathOffer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("WebPathOffer").field("connection_id", &self.connection_id).finish_non_exhaustive()
    }
}

pub fn address(signal_url: &str) -> Option<String> {
    let mut address = url::Url::parse(signal_url).ok()?;
    address.set_path(ROUTE);
    address.set_query(None);
    address.set_fragment(None);
    Some(address.into())
}

pub enum LinkEvent {
    Open(Binding),
    Data(Channel, Payload),
    Line(bool),
    Ended,
}

enum Command {
    Attach { line: LineId, greeting: Greeting, out: mpsc::UnboundedSender<LineCommand> },
    Received { line: LineId, message: Bytes },
    LineClosed { line: LineId },
    Send { channel: LinkChannel, data: Payload, reply: oneshot::Sender<oneshot::Receiver<Result<(), LinkError>>> },
    SignedIn,
    Finish { reply: oneshot::Sender<Result<(), LinkError>> },
    End,
}

pub enum LineCommand {
    Send(Bytes),
    Close,
}

#[derive(Clone)]
pub struct LinkHandle {
    commands: mpsc::UnboundedSender<Command>,
    room: Arc<Semaphore>,
}

impl LinkHandle {
    pub fn start(link: Link, notify: impl Fn(LinkEvent) + Send + 'static) -> Self {
        let (commands, receiver) = mpsc::unbounded_channel();
        let handle = Self { commands, room: Arc::new(Semaphore::new(QUEUE_BYTES_LIMIT)) };
        let runner = Runner {
            link,
            id: NEXT_LINK.fetch_add(1, Ordering::Relaxed),
            commands: handle.commands.downgrade(),
            lines: HashMap::new(),
            finishing: None,
            finished: false,
            other_ended: false,
            sign_in_until: Some(now() + SIGN_IN_LIMIT),
            closes_at: None,
            lost_at: None,
            held: false,
        };
        tokio::spawn(runner.run(receiver, notify));
        handle
    }

    pub fn attach(&self, line: LineId, greeting: Greeting) -> mpsc::UnboundedReceiver<LineCommand> {
        let (out, receiver) = mpsc::unbounded_channel();
        let _ = self.commands.send(Command::Attach { line, greeting, out });
        receiver
    }

    pub async fn send(&self, channel: LinkChannel, data: Payload) -> Result<(), LinkError> {
        let bytes = match &data {
            Payload::Text(text) => text.len(),
            Payload::Binary(bytes) => bytes.len(),
        };
        if bytes > PAYLOAD_BYTES_LIMIT {
            return Err(LinkError::PayloadTooLarge);
        }
        let _room = self.room.acquire_many(bytes as u32).await.map_err(|_| LinkError::Closed)?;
        let (reply, queued) = oneshot::channel();
        self.commands.send(Command::Send { channel, data, reply }).map_err(|_| LinkError::Closed)?;
        let sent = queued.await.map_err(|_| LinkError::Closed)?;
        sent.await.unwrap_or(Err(LinkError::Closed))
    }

    pub fn signed_in(&self) {
        let _ = self.commands.send(Command::SignedIn);
    }

    pub async fn finish(&self) -> Result<(), LinkError> {
        let (reply, confirmed) = oneshot::channel();
        self.commands.send(Command::Finish { reply }).map_err(|_| LinkError::Closed)?;
        match tokio::time::timeout(FINISH_LIMIT, confirmed).await {
            Ok(confirmed) => confirmed.unwrap_or(Err(LinkError::Closed)),
            Err(_) => Err(LinkError::Closed),
        }
    }

    pub fn end(&self) {
        let _ = self.commands.send(Command::End);
    }
}

struct HeldLink {
    id: u64,
    lost_at: Instant,
    commands: mpsc::WeakUnboundedSender<Command>,
}

fn held_links() -> MutexGuard<'static, Vec<HeldLink>> {
    HELD_LINKS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

type Confirmation = (oneshot::Receiver<Result<(), LinkError>>, oneshot::Sender<Result<(), LinkError>>);

struct Runner {
    link: Link,
    id: u64,
    commands: mpsc::WeakUnboundedSender<Command>,
    lines: HashMap<LineId, mpsc::UnboundedSender<LineCommand>>,
    finishing: Option<Confirmation>,
    finished: bool,
    other_ended: bool,
    sign_in_until: Option<Instant>,
    closes_at: Option<Instant>,
    lost_at: Option<Instant>,
    held: bool,
}

impl Runner {
    async fn run(mut self, mut receiver: mpsc::UnboundedReceiver<Command>, notify: impl Fn(LinkEvent)) {
        loop {
            let ended = self.deliver(&notify);
            if ended || self.is_over(now()) {
                break;
            }
            let deadline = self.deadline();
            tokio::select! {
                command = receiver.recv() => match command {
                    Some(command) => self.take(command),
                    None => break,
                },
                () = tokio::time::sleep_until(deadline.into()) => {
                    self.link.tick(now());
                    self.hold(now());
                }
            }
        }
        self.link.close();
        self.deliver(&notify);
        self.release();
        notify(LinkEvent::Ended);
    }

    fn take(&mut self, command: Command) {
        let now = now();
        match command {
            Command::Attach { line, greeting, out } => {
                self.lines.insert(line, out);
                self.link.attach_host(line, greeting, now);
            }
            Command::Received { line, message } => self.link.receive(line, &message, now),
            Command::LineClosed { line } => {
                self.lines.remove(&line);
                self.link.line_closed(line);
            }
            Command::Send { channel, data, reply } => {
                let _ = reply.send(self.link.send(channel, data, now));
            }
            Command::SignedIn => self.sign_in_until = None,
            Command::Finish { reply } => {
                self.finishing = Some((self.link.finish(now), reply));
                self.closes_at = Some(now + FINISH_LIMIT);
            }
            Command::End => self.link.close(),
        }
    }

    fn deliver(&mut self, notify: &impl Fn(LinkEvent)) -> bool {
        while let Some(output) = self.link.next_output() {
            match output {
                Output::Send { line, message } => {
                    if let Some(out) = self.lines.get(&line) {
                        let _ = out.send(LineCommand::Send(message));
                    }
                }
                Output::Close { line } => {
                    if let Some(out) = self.lines.remove(&line) {
                        let _ = out.send(LineCommand::Close);
                    }
                }
                Output::Open { binding } => {
                    notify(LinkEvent::Open(Binding { local_fingerprint: binding.clone(), remote_fingerprint: binding }))
                }
                Output::Data { channel, payload } => notify(LinkEvent::Data(
                    match channel {
                        LinkChannel::Rpc => Channel::Rpc,
                        LinkChannel::Events => Channel::Events,
                        LinkChannel::Files => Channel::Files,
                    },
                    payload,
                )),
                Output::LineChanged { connected } => {
                    self.lost_at = if connected { None } else { Some(now()) };
                    self.release();
                    notify(LinkEvent::Line(connected));
                }
                Output::Ended => {
                    self.other_ended = true;
                    self.closes_at.get_or_insert(now() + FINISH_LIMIT);
                }
                Output::Failed(reason) => tracing::warn!(target: LOG, "{reason}"),
                Output::AttachFailed => {}
            }
        }
        if let Some((confirmed, _)) = &mut self.finishing
            && let Ok(result) = confirmed.try_recv()
            && let Some((_, reply)) = self.finishing.take()
        {
            self.finished = result.is_ok();
            let _ = reply.send(result);
        }
        self.link.failure().is_some()
    }

    fn is_over(&self, now: Instant) -> bool {
        let limits = [self.sign_in_until, self.closes_at, self.lost_at.map(|at| at + HELD_LINK_LIMIT)];
        (self.finished && self.other_ended && !self.link.connected())
            || limits.into_iter().flatten().any(|limit| now >= limit)
    }

    fn deadline(&self) -> Instant {
        let lost = self.lost_at.map(|at| if self.held { at + HELD_LINK_LIMIT } else { at + LOST_LINK_LIMIT });
        [self.link.next_deadline(), self.sign_in_until, self.closes_at, lost]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or_else(|| now() + HELD_LINK_LIMIT)
    }

    fn hold(&mut self, now: Instant) {
        let Some(lost_at) = self.lost_at.filter(|at| !self.held && now >= *at + LOST_LINK_LIMIT) else { return };
        self.held = true;
        let mut held = held_links();
        held.push(HeldLink { id: self.id, lost_at, commands: self.commands.clone() });
        if held.len() > MAXIMUM_HELD_LINKS {
            let oldest = held.iter().enumerate().min_by_key(|(_, link)| link.lost_at).map(|(index, _)| index);
            if let Some(commands) = oldest.and_then(|oldest| held.swap_remove(oldest).commands.upgrade()) {
                let _ = commands.send(Command::End);
            }
        }
    }

    fn release(&mut self) {
        if std::mem::take(&mut self.held) {
            held_links().retain(|link| link.id != self.id);
        }
    }
}

pub async fn join(url: &str, offer: &WebPathOffer) -> Result<(SignalSocket, Greeting), String> {
    let joined = tokio::time::timeout(offer.expires_in.min(JOIN_LIMIT), async {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MESSAGE_BYTES_LIMIT))
            .max_frame_size(Some(MESSAGE_BYTES_LIMIT));
        let mut socket = signal_socket::open(url, Some(config)).await?;
        let join = json!({
            "type": "web-path-join",
            "version": VERSION,
            "pathId": offer.path_id,
            "token": offer.token,
        });
        socket.send(Message::text(join.to_string())).await.map_err(|error| error.to_string())?;
        loop {
            match next(&mut socket).await? {
                Message::Text(text) => {
                    let message: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
                    if message["type"] == "web-path-joined" && message["version"] == VERSION {
                        return Ok(socket);
                    }
                }
                Message::Binary(_) => return Err("The server sent data before the join.".to_string()),
                _ => {}
            }
        }
    });
    let mut socket = joined.await.map_err(|_| "The web path did not open in time.".to_string())??;
    let greeting = tokio::time::timeout(GREETING_LIMIT, async {
        loop {
            if let Message::Binary(message) = next(&mut socket).await? {
                return Greeting::read(&message).ok_or_else(|| "The first message is not valid.".to_string());
            }
        }
    });
    let greeting = greeting.await.map_err(|_| "The other device did not start in time.".to_string())??;
    Ok((socket, greeting))
}

async fn next(socket: &mut SignalSocket) -> Result<Message, String> {
    match socket.next().await {
        Some(Ok(Message::Close(frame))) => {
            Err(format!("The server closed the web path ({}).", frame.map_or(1005, |frame| u16::from(frame.code))))
        }
        Some(message) => message.map_err(|error| error.to_string()),
        None => Err("The web path closed.".to_string()),
    }
}

pub async fn refuse(mut socket: SignalSocket, greeting: &Greeting) {
    let _ = tokio::time::timeout(CLOSE_LIMIT, async {
        socket.send(Message::binary(greeting.refusal())).await?;
        socket.close(None).await
    })
    .await;
}

pub async fn carry(
    socket: SignalSocket,
    line: LineId,
    link: LinkHandle,
    mut out: mpsc::UnboundedReceiver<LineCommand>,
) {
    let (mut write, mut read) = socket.split();
    let reads = async {
        while let Some(Ok(message)) = read.next().await {
            match message {
                Message::Binary(message) => {
                    let _ = link.commands.send(Command::Received { line, message });
                }
                Message::Text(_) | Message::Close(_) => return,
                _ => {}
            }
        }
    };
    let writes = async {
        while let Some(LineCommand::Send(message)) = out.recv().await {
            let sent = tokio::time::timeout(SILENCE_LIMIT, write.send(Message::Binary(message))).await;
            if !matches!(sent, Ok(Ok(()))) {
                return;
            }
        }
        let _ = tokio::time::timeout(CLOSE_LIMIT, write.close()).await;
    };
    tokio::select! {
        () = reads => {}
        () = writes => {}
    }
    let _ = link.commands.send(Command::LineClosed { line });
}
