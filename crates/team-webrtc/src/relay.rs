//! The hidden page of the app for the servers on this computer. Such a server is a process without windows, so it
//! cannot open the page that owns its peer connections (Electron: each child process opened its own hidden window).
//! The app lends it one:
//!
//! - [`PageRelay`] (the app) listens on a loopback port. A connection that gives the secret gets a page of its own.
//! - [`RelayPageHost`] (the server process) is the [`PageHost`] of its bridge. The app gives it the port and the secret
//!   on the control input with `publish`: they are in no environment variable and in no file.
//!
//! On the connection: the secret, then messages in both directions, each one with its length (u32, little-endian)
//! before its frame ([`encode_frame`]). The first answer of the app is `$open` or `$failed`. The end of the connection
//! closes the page.
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::SecureRandom as _;
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::sync::{OnceCell, mpsc};
use tokio::task::AbortHandle;

use crate::Serving;
use crate::bridge::Bridge;
use crate::messages::{Command, IcePolicy};
use crate::page::{BoxFuture, PageEvent, PageHost, PageInbox, PageMessage, PagePort, decode_frame, encode_frame};

const SECRET_TIMEOUT: Duration = Duration::from_secs(5);
/// Longer than the app's own wait for a page.
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);
const FRAME_LIMIT: usize = 64 * 1024 * 1024;

const OPEN: &str = "$open";
const FAILED: &str = "$failed";
const LOST: &str = "$lost";
const SERVING: &str = "$serving";

const TEXT_NO_PAGE: &str = "The app gave this server no page for its connections.";
const TEXT_CLOSED: &str = "The app closed the page of this server.";
const TEXT_SILENT: &str = "The page of this server did not answer.";

/// Where a server on this computer reaches the app, and the secret that opens a page.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayAddress {
    pub port: u16,
    pub secret: String,
}

impl std::fmt::Debug for RelayAddress {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "RelayAddress({})", self.port)
    }
}

impl RelayAddress {
    /// The value in the `publish` line.
    pub fn to_value(&self) -> Value {
        json!({ "port": self.port, "secret": self.secret })
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let port = value.get("port")?.as_u64().and_then(|port| u16::try_from(port).ok())?;
        let secret = value.get("secret")?.as_str().filter(|secret| !secret.is_empty())?;
        Some(Self { port, secret: secret.to_string() })
    }
}

fn control(kind: &str, name: &str, value: Value) -> PageMessage {
    let mut fields = Map::new();
    fields.insert("type".into(), kind.into());
    fields.insert(name.into(), value);
    PageMessage::new(fields)
}

async fn write_message(write: &mut (impl AsyncWrite + Unpin), message: &PageMessage) -> io::Result<()> {
    let frame = encode_frame(message, None);
    let mut bytes = Vec::with_capacity(4 + frame.len());
    bytes.extend_from_slice(&(frame.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&frame);
    write.write_all(&bytes).await
}

/// The next message; `None` at the end of the connection and for bytes that are no message.
async fn read_message(read: &mut (impl AsyncRead + Unpin)) -> Option<PageMessage> {
    let length = read.read_u32_le().await.ok()? as usize;
    if length > FRAME_LIMIT {
        return None;
    }
    let mut frame = vec![0; length];
    read.read_exact(&mut frame).await.ok()?;
    decode_frame(&frame).map(|frame| frame.message)
}

/// Makes the host of one more page (each page has a window of its own).
pub type NewPage = Arc<dyn Fn() -> Arc<dyn PageHost> + Send + Sync>;

/// The app's side: gives each server process that knows the secret a page.
pub struct PageRelay {
    address: RelayAddress,
    accepting: AbortHandle,
}

impl PageRelay {
    /// Listens on a free loopback port.
    pub async fn listen(new_page: NewPage) -> io::Result<Self> {
        let mut secret = [0_u8; 32];
        ring::rand::SystemRandom::new().fill(&mut secret).map_err(|_| io::Error::other("no random bytes"))?;
        let secret = URL_SAFE_NO_PAD.encode(secret);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = RelayAddress { port: listener.local_addr()?.port(), secret: secret.clone() };
        let accepting = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let (secret, new_page) = (secret.clone(), Arc::clone(&new_page));
                        tokio::spawn(async move { lend_page(stream, &secret, &new_page).await });
                    }
                    Err(error) => {
                        tracing::warn!(%error, "The app cannot take a connection of a server on this computer.");
                        tokio::time::sleep(ACCEPT_PAUSE).await;
                    }
                }
            }
        });
        Ok(Self { address, accepting: accepting.abort_handle() })
    }

    pub fn address(&self) -> RelayAddress {
        self.address.clone()
    }
}

impl Drop for PageRelay {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn knows_secret(read: &mut (impl AsyncRead + Unpin), secret: &str) -> bool {
    let mut given = vec![0; secret.len()];
    let came = tokio::time::timeout(SECRET_TIMEOUT, read.read_exact(&mut given)).await;
    matches!(came, Ok(Ok(_))) && bool::from(given.ct_eq(secret.as_bytes()))
}

static LENT: Mutex<Vec<Weak<dyn PagePort>>> = Mutex::new(Vec::new());

/// After a wake: the Signal sockets of the lent pages open again, as those of the app's own page
/// ([`Bridge::renew_signals`]).
pub fn renew_lent_signals() {
    let ports: Vec<_> = LENT.lock().unwrap_or_else(PoisonError::into_inner).iter().filter_map(Weak::upgrade).collect();
    for port in ports {
        let _ = port.post(Command::RenewSignals.to_message(&uuid::Uuid::new_v4().to_string()));
    }
}

/// One connection of a server process: its page lives as long as the connection.
async fn lend_page(stream: TcpStream, secret: &str, new_page: &NewPage) {
    let _ = stream.set_nodelay(true);
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    if !knows_secret(&mut read, secret).await {
        tracing::warn!("A process without the secret asked for a page of the app.");
        return;
    }
    let (inbox, mut events) = PageInbox::channel();
    let port = match new_page().open(inbox).await {
        Ok(port) => port,
        Err(error) => {
            let _ = write_message(&mut write, &control(FAILED, "error", error.into())).await;
            return;
        }
    };
    {
        let mut lent = LENT.lock().unwrap_or_else(PoisonError::into_inner);
        lent.retain(|port| port.strong_count() > 0);
        lent.push(Arc::downgrade(&port));
    }
    let serving = Serving::default();
    let from_server = async {
        while let Some(message) = read_message(&mut read).await {
            if message.kind() == Some(SERVING) {
                serving.set(message.fields.get("on") == Some(&Value::Bool(true)));
            } else if let Err(error) = port.post(message) {
                tracing::warn!(%error, "The page of a server on this computer took no message.");
                return;
            }
        }
    };
    let to_server = async {
        if write_message(&mut write, &control(OPEN, "open", true.into())).await.is_err() {
            return;
        }
        loop {
            match events.recv().await {
                Some(PageEvent::Message(message)) => {
                    if write_message(&mut write, &message).await.is_err() {
                        return;
                    }
                }
                Some(PageEvent::Lost(reason)) => {
                    let _ = write_message(&mut write, &control(LOST, "reason", reason.into())).await;
                    return;
                }
                None => return,
            }
        }
    };
    tokio::select! {
        () = from_server => {}
        () = to_server => {}
    }
    port.close();
}

#[derive(Default)]
struct Lent {
    address: Option<RelayAddress>,
    serving: bool,
    open: Weak<RelayPort>,
}

/// The page host of a server process. No page opens before the app gave the address.
#[derive(Clone, Default)]
pub struct RelayPageHost(Arc<Mutex<Lent>>);

impl RelayPageHost {
    fn lent(&self) -> MutexGuard<'_, Lent> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_address(&self, address: Option<RelayAddress>) {
        self.lent().address = address;
    }

    /// The server starts or stops to serve on its Signal service: the app keeps the computer awake meanwhile.
    pub fn set_serving(&self, on: bool) {
        let mut lent = self.lent();
        lent.serving = on;
        if let Some(port) = lent.open.upgrade() {
            let _ = port.post(control(SERVING, "on", on.into()));
        }
    }

    /// Ends the open page with its connections; the next start of the bridge opens a new one.
    pub fn stop_page(&self) {
        let port = self.lent().open.upgrade();
        if let Some(port) = port {
            port.force_stop();
        }
    }

    fn opened(&self, port: &Arc<RelayPort>) {
        let mut lent = self.lent();
        if lent.serving {
            let _ = port.post(control(SERVING, "on", true.into()));
        }
        lent.open = Arc::downgrade(port);
    }
}

async fn connect(address: &RelayAddress) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf), String> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, address.port)).await.map_err(|error| error.to_string())?;
    let _ = stream.set_nodelay(true);
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    write.write_all(address.secret.as_bytes()).await.map_err(|error| error.to_string())?;
    let answer = read_message(&mut read).await.ok_or(TEXT_CLOSED)?;
    if answer.kind() == Some(OPEN) {
        return Ok((read, write));
    }
    Err(answer.fields.get("error").and_then(Value::as_str).unwrap_or(TEXT_CLOSED).to_string())
}

impl PageHost for RelayPageHost {
    fn open(&self, inbox: PageInbox) -> BoxFuture<'_, Result<Arc<dyn PagePort>, String>> {
        Box::pin(async move {
            let address = self.lent().address.clone().ok_or(TEXT_NO_PAGE)?;
            let (mut read, mut write) = tokio::time::timeout(OPEN_TIMEOUT, connect(&address))
                .await
                .map_err(|_| "The app did not open a page for this server.".to_string())??;
            let (sender, mut messages) = mpsc::unbounded_channel::<PageMessage>();
            let losses = inbox.clone();
            let writer = tokio::spawn(async move {
                while let Some(message) = messages.recv().await {
                    if write_message(&mut write, &message).await.is_err() {
                        return;
                    }
                }
            });
            let reader = tokio::spawn(async move {
                while let Some(message) = read_message(&mut read).await {
                    if message.kind() == Some(LOST) {
                        inbox.lost(message.fields.get("reason").and_then(Value::as_str).unwrap_or(TEXT_CLOSED));
                        return;
                    }
                    inbox.message(message);
                }
                inbox.lost(TEXT_CLOSED);
            });
            let port = RelayPort { inbox: losses, sender, tasks: [writer.abort_handle(), reader.abort_handle()] };
            let port = Arc::new(port);
            self.opened(&port);
            Ok(port as Arc<dyn PagePort>)
        })
    }
}

struct RelayPort {
    inbox: PageInbox,
    sender: mpsc::UnboundedSender<PageMessage>,
    tasks: [AbortHandle; 2],
}

impl PagePort for RelayPort {
    fn post(&self, message: PageMessage) -> Result<(), String> {
        self.sender.send(message).map_err(|_| TEXT_CLOSED.to_string())
    }

    /// Ends the connection: the app closes the page then.
    fn close(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }

    /// Ends the connection and tells the loss at once: an app that stands still would send nothing.
    fn force_stop(&self) -> bool {
        self.close();
        self.inbox.lost(TEXT_SILENT)
    }
}

impl Drop for RelayPort {
    fn drop(&mut self) {
        self.close();
    }
}

static APP_PAGES: OnceLock<(Handle, NewPage)> = OnceLock::new();
static APP_RELAY: OnceCell<PageRelay> = OnceCell::const_new();

/// The app lends pages from now on, on `runtime` (the shell, once at its start; a second call does nothing).
pub fn set_app_pages(runtime: Handle, new_page: NewPage) {
    let _ = APP_PAGES.set((runtime, new_page));
}

/// The address for a server on this computer; `None` in a process without pages. The first call starts to listen.
pub async fn app_address() -> Option<RelayAddress> {
    let (runtime, new_page) = APP_PAGES.get()?;
    let listen = || async { runtime.spawn(PageRelay::listen(Arc::clone(new_page))).await.map_err(io::Error::other)? };
    match APP_RELAY.get_or_try_init(listen).await {
        Ok(relay) => Some(relay.address()),
        Err(error) => {
            tracing::warn!(%error, "The app cannot lend pages to the servers on this computer.");
            None
        }
    }
}

static SERVER_PAGES: OnceLock<RelayPageHost> = OnceLock::new();

/// The page host of this process, when it is a server on this computer.
pub fn server_pages() -> &'static RelayPageHost {
    SERVER_PAGES.get_or_init(RelayPageHost::default)
}

/// Makes the bridge of a server process (before its core opens the host): its pages come from the app.
pub fn install_server_bridge() {
    let pages = server_pages();
    crate::set_app_bridge(Bridge::new(Arc::new(pages.clone()), IcePolicy::All));
    crate::set_serving_listener(|on| server_pages().set_serving(on));
}
