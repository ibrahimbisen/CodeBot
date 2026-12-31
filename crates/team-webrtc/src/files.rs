//! `TeamWebRtcFileTransfer` (`src/main/team-webrtc-file-transfer.ts`): files over the `files` data channel.
//!
//! - Sending: `file-open`, then 60 KiB chunks from the last acknowledged byte, then `file-complete`; the receiver
//!   acknowledges every 1 MiB and at the end. A transfer resumes after a lost connection while it made progress in the
//!   last 10 minutes.
//! - Receiving: into `<directory>/<transferId>.part` (mode 0600, folder 0700), checked against the SHA-256 of
//!   `file-open`; a peer holds at most 250 MiB of open and finished files (more opens wait); a file that nobody takes
//!   in 10 minutes is deleted.
//! - Frames of all peers are handled one at a time, in arrival order.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use codebot_team::framing::{
    FileChunk, FileControlFrame, MAX_FILE_BYTES, MAX_FILE_SET_BYTES, decode_file_chunk, decode_file_control_frame,
    encode_file_chunk, encode_frame_value,
};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use indexmap::IndexMap;
use serde_json::{Value, json};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{Notify, OwnedSemaphorePermit, mpsc, oneshot};
use tokio::time::Instant;

use crate::bridge::{Bridge, ListenerId};
use crate::error::{ErrorKind, RtcError, RtcResult};
use crate::messages::{BridgeEvent, Channel};
use crate::page::Payload;
use crate::js;

pub const FILE_CHUNK_BYTES: u64 = 60 * 1024;
pub const ACK_INTERVAL_BYTES: u64 = 1024 * 1024;
pub const TRANSFER_RESUME: Duration = Duration::from_millis(10 * 60_000);
pub const STOPPED_WATCH: Duration = Duration::from_millis(60_000);
pub const RECEIVE_TIMEOUT: Duration = Duration::from_millis(60_000);

const MAX_FILE: u64 = MAX_FILE_BYTES as u64;

/// `ReceivedWebRtcFile`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivedFile {
    pub peer_id: String,
    pub transfer_id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub path: PathBuf,
}

/// The progress callback of a transfer (`(done, size)`).
pub type Progress = Arc<dyn Fn(u64, u64) + Send + Sync>;

pub trait FileLane: Send + Sync {
    fn send(&self, peer_id: &str, data: Payload) -> BoxFuture<'static, RtcResult<()>>;
    fn fail(&self, peer_id: &str) -> BoxFuture<'static, ()>;
    fn check(&self, size: u64) -> RtcResult<()>;
}

type QueuedFrame = (String, Payload, Option<OwnedSemaphorePermit>);

struct BridgeLane(Bridge);

impl FileLane for BridgeLane {
    fn send(&self, peer_id: &str, data: Payload) -> BoxFuture<'static, RtcResult<()>> {
        let (bridge, peer_id) = (self.0.clone(), peer_id.to_string());
        Box::pin(async move { bridge.send(&peer_id, Channel::Files, data).await })
    }

    fn fail(&self, peer_id: &str) -> BoxFuture<'static, ()> {
        let (bridge, peer_id) = (self.0.clone(), peer_id.to_string());
        Box::pin(async move {
            let _ = bridge.disconnect_peer(&peer_id).await;
        })
    }

    fn check(&self, _size: u64) -> RtcResult<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct FileOpen {
    transfer_id: String,
    name: String,
    size: u64,
    mime_type: String,
    sha256: String,
}

struct Incoming {
    peer_id: String,
    transfer_id: String,
    name: String,
    mime_type: String,
    size: u64,
    sha256: String,
    path: PathBuf,
    file: Option<tokio::fs::File>,
    received: u64,
    last_acknowledged: u64,
}

enum Source {
    Bytes(Arc<Vec<u8>>),
    File(PathBuf),
}

struct Outgoing {
    peer_id: String,
    size: u64,
    acknowledged: u64,
    acknowledgement_generation: u64,
    last_progress_at: Instant,
    cancelled: Option<String>,
    on_progress: Option<Progress>,
}

struct Watch {
    id: u64,
    peer_id: String,
    size: u64,
    on_progress: Progress,
    transfer_id: Option<String>,
    taken: Vec<String>,
    stopped: bool,
}

struct Waiter {
    sender: oneshot::Sender<RtcResult<ReceivedFile>>,
}

#[derive(Default)]
struct State {
    incoming: IndexMap<String, Incoming>,
    outgoing: IndexMap<String, Outgoing>,
    writing: Vec<(u64, String, u64)>,
    completed: IndexMap<String, ReceivedFile>,
    waiting_opens: IndexMap<String, (String, FileOpen)>,
    watches: Vec<Watch>,
    expirations: HashMap<String, tokio::task::AbortHandle>,
    waiters: HashMap<String, Waiter>,
    connected_peers: HashMap<String, u64>,
    next_id: u64,
}

struct Inner {
    bridge: Bridge,
    lane: Arc<dyn FileLane>,
    directory: PathBuf,
    resume: Duration,
    accept_peer: Box<dyn Fn(&str) -> bool + Send + Sync>,
    activity: Option<Arc<dyn Fn() + Send + Sync>>,
    state: Mutex<State>,
    /// `#frames`: one frame (or refusal, admission, expiry) at a time.
    frames: tokio::sync::Mutex<()>,
    /// `#notifyStateChange`.
    changed: Notify,
    stopped: AtomicBool,
    /// `#writingAbort`.
    writing_abort: Notify,
    operations: AtomicUsize,
    idle: Notify,
    listeners: Mutex<Vec<ListenerId>>,
    queue: mpsc::UnboundedSender<QueuedFrame>,
}

/// `TeamWebRtcFileTransfer`. Cheap to clone.
#[derive(Clone)]
pub struct FileTransfer(Arc<Inner>);

/// Counts an operation for `stop` (`#owned`).
struct Owned(Arc<Inner>);

impl Drop for Owned {
    fn drop(&mut self) {
        if self.0.operations.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

fn transfer_key(peer_id: &str, transfer_id: &str) -> String {
    format!("{peer_id}\0{transfer_id}")
}

fn stopped_error() -> RtcError {
    RtcError::text("error.remote.fileTransportStopped")
}

fn frame(value: Value) -> String {
    encode_frame_value(&value).unwrap_or_default()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The SHA-256 of a file, in hex (`sha256File`).
async fn sha256_file(path: &Path) -> RtcResult<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(&path).map_err(|error| RtcError::plain(error.to_string()))?;
        let mut context = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let read = file.read(&mut buffer).map_err(|error| RtcError::plain(error.to_string()))?;
            if read == 0 {
                break;
            }
            context.update(&buffer[..read]);
        }
        Ok(hex(context.finish().as_ref()))
    })
    .await
    .map_err(|error| RtcError::plain(error.to_string()))?
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

async fn make_directory(directory: &Path) -> RtcResult<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(directory).await.map_err(|error| RtcError::plain(error.to_string()))
}

/// Removes the files that a crash left in a transfer directory and in its folders of peers. For the start of the app only:
/// no transfer of an earlier run goes on.
pub fn remove_left_files(directory: &Path) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            remove_left_files(&path);
        } else if path.extension().is_some_and(|extension| extension == "part" || extension == "outgoing") {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn remove(path: &Path) -> RtcResult<()> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(RtcError::plain(error.to_string())),
    }
}

async fn create_file(path: &Path, exclusive: bool) -> RtcResult<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true);
    if exclusive {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).await.map_err(|error| RtcError::plain(error.to_string()))
}

/// `fileTransferId(data)`.
fn file_transfer_id(data: &Payload) -> Option<String> {
    match data {
        Payload::Text(text) => decode_file_control_frame(text.as_str()).ok().map(|frame| control_transfer_id(&frame)),
        Payload::Binary(bytes) => decode_file_chunk(bytes).ok().map(|chunk| chunk.transfer_id),
    }
}

fn control_transfer_id(frame: &FileControlFrame) -> String {
    frame.to_value().get("transferId").and_then(Value::as_str).unwrap_or_default().to_string()
}

/// `path.basename(name) || "file"`.
fn base_name(name: &str) -> String {
    let trimmed = name.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or_default();
    if base.is_empty() { "file".to_string() } else { base.to_string() }
}

impl FileTransfer {
    /// `new TeamWebRtcFileTransfer(bridge, directory, resumeMilliseconds, acceptPeer)`. `activity` is
    /// `recordRestartActivity` (a transfer starts).
    pub fn new(
        bridge: Bridge,
        directory: PathBuf,
        resume: Option<Duration>,
        accept_peer: Box<dyn Fn(&str) -> bool + Send + Sync>,
        activity: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let lane = Arc::new(BridgeLane(bridge.clone()));
        Self::with_lane(bridge, lane, directory, resume, accept_peer, activity)
    }

    pub fn with_lane(
        bridge: Bridge,
        lane: Arc<dyn FileLane>,
        directory: PathBuf,
        resume: Option<Duration>,
        accept_peer: Box<dyn Fn(&str) -> bool + Send + Sync>,
        activity: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let (queue, mut frames) = mpsc::unbounded_channel::<QueuedFrame>();
        let transfer = Self(Arc::new(Inner {
            bridge: bridge.clone(),
            lane,
            directory,
            resume: resume.unwrap_or(TRANSFER_RESUME),
            accept_peer,
            activity,
            state: Mutex::new(State::default()),
            frames: tokio::sync::Mutex::new(()),
            changed: Notify::new(),
            stopped: AtomicBool::new(false),
            writing_abort: Notify::new(),
            operations: AtomicUsize::new(0),
            idle: Notify::new(),
            listeners: Mutex::new(Vec::new()),
            queue,
        }));
        let weak = Arc::downgrade(&transfer.0);
        let listener = bridge.on(Arc::new(move |event: &BridgeEvent| {
            let Some(inner) = weak.upgrade() else { return };
            let transfer = FileTransfer(inner);
            match event {
                BridgeEvent::Disconnected { peer_id } => transfer.set_peer_authenticated(peer_id, false),
                BridgeEvent::Data { peer_id, channel: Channel::Files, data } => {
                    if (transfer.0.accept_peer)(peer_id) {
                        transfer.take(peer_id, data.clone(), None);
                    }
                }
                _ => {}
            }
        }));
        transfer.0.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(listener);
        let weak = Arc::downgrade(&transfer.0);
        tokio::spawn(async move {
            while let Some((peer_id, data, _room)) = frames.recv().await {
                let Some(inner) = weak.upgrade() else { return };
                let transfer = FileTransfer(inner);
                let _owned = transfer.own();
                let _permit = transfer.0.frames.lock().await;
                let transfer_id = file_transfer_id(&data);
                if let Err(error) = transfer.handle_data(&peer_id, data).await {
                    let _ = transfer.fail_frame(&peer_id, transfer_id.as_deref(), &error).await;
                }
            }
        });
        transfer
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn own(&self) -> Owned {
        self.0.operations.fetch_add(1, Ordering::SeqCst);
        Owned(self.0.clone())
    }

    fn is_stopped(&self) -> bool {
        self.0.stopped.load(Ordering::SeqCst)
    }

    fn notify_state_change(&self) {
        self.0.changed.notify_waiters();
    }

    fn record_activity(&self) {
        if let Some(activity) = &self.0.activity {
            activity();
        }
    }

    pub fn take(&self, peer_id: &str, data: Payload, room: Option<OwnedSemaphorePermit>) {
        if self.connection(peer_id).is_some() {
            let _ = self.0.queue.send((peer_id.to_string(), data, room));
        }
    }

    /// `setPeerAuthenticated(peerId, authenticated)`.
    pub fn set_peer_authenticated(&self, peer_id: &str, authenticated: bool) {
        {
            let mut state = self.state();
            if authenticated {
                state.next_id += 1;
                let connection = state.next_id;
                state.connected_peers.entry(peer_id.to_string()).or_insert(connection);
            } else {
                state.connected_peers.remove(peer_id);
            }
        }
        self.notify_state_change();
    }

    /// `hasActiveTransfers()`.
    pub fn has_active_transfers(&self) -> bool {
        let state = self.state();
        !state.incoming.is_empty()
            || !state.outgoing.is_empty()
            || !state.writing.is_empty()
            || !state.waiting_opens.is_empty()
    }

    async fn send_frame(&self, peer_id: &str, data: impl Into<Payload>) -> RtcResult<()> {
        self.0.lane.send(peer_id, data.into()).await
    }

    /// `send(peerId, { name, mimeType, bytes, onProgress })`: the transfer id.
    pub async fn send(
        &self,
        peer_id: &str,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        on_progress: Option<Progress>,
    ) -> RtcResult<String> {
        let _owned = self.own();
        let size = bytes.len() as u64;
        self.check_outgoing(size)?;
        let sha256 = sha256_bytes(&bytes);
        self.send_outgoing(peer_id, name, mime_type, size, sha256, Source::Bytes(Arc::new(bytes)), on_progress).await
    }

    /// `sendStream(peerId, { name, mimeType, body })`: spools the body to `<directory>/<uuid>.outgoing`, then sends
    /// it. The transfer id and size.
    pub async fn send_stream(
        &self,
        peer_id: &str,
        name: &str,
        mime_type: &str,
        mut body: BoxStream<'static, Result<Vec<u8>, String>>,
    ) -> RtcResult<(String, u64)> {
        let _owned = self.own();
        if self.is_stopped() {
            return Err(RtcError::text("error.remote.fileTransportIsStopped"));
        }
        make_directory(&self.0.directory).await?;
        let path = self.0.directory.join(format!("{}.outgoing", uuid::Uuid::new_v4()));
        let id = {
            let mut state = self.state();
            state.next_id += 1;
            let id = state.next_id;
            state.writing.push((id, peer_id.to_string(), 0));
            id
        };
        self.record_activity();
        let result = async {
            let mut file = create_file(&path, true).await?;
            let mut context = ring::digest::Context::new(&ring::digest::SHA256);
            let mut size = 0u64;
            let abort = self.0.writing_abort.notified();
            tokio::pin!(abort);
            abort.as_mut().enable();
            if self.is_stopped() {
                return Err(RtcError::plain("This operation was aborted"));
            }
            loop {
                let chunk = tokio::select! {
                    chunk = body.next() => chunk,
                    () = &mut abort => return Err(RtcError::plain("This operation was aborted")),
                };
                let Some(chunk) = chunk else { break };
                let chunk = chunk.map_err(RtcError::plain)?;
                size += chunk.len() as u64;
                self.state().writing.iter_mut().filter(|item| item.0 == id).for_each(|item| item.2 = size);
                self.check_spool(id, peer_id, size)?;
                context.update(&chunk);
                file.write_all(&chunk).await.map_err(|error| RtcError::plain(error.to_string()))?;
            }
            file.flush().await.map_err(|error| RtcError::plain(error.to_string()))?;
            drop(file);
            self.check_outgoing(size)?;
            let sha256 = hex(context.finish().as_ref());
            let transfer_id = self
                .send_outgoing(peer_id, name, mime_type, size, sha256, Source::File(path.clone()), None)
                .await?;
            Ok((transfer_id, size))
        }
        .await;
        self.state().writing.retain(|item| item.0 != id);
        remove(&path).await?;
        result
    }

    /// `#checkOutgoing(size)`.
    fn check_outgoing(&self, size: u64) -> RtcResult<()> {
        if self.is_stopped() {
            return Err(RtcError::text("error.remote.fileTransportIsStopped"));
        }
        if size > MAX_FILE {
            return Err(RtcError::file_too_large());
        }
        self.0.lane.check(size)
    }

    /// `#checkSpool(own, size)`.
    fn check_spool(&self, own: u64, peer_id: &str, size: u64) -> RtcResult<()> {
        self.check_outgoing(size)?;
        let held: u64 = self
            .state()
            .writing
            .iter()
            .filter(|item| item.0 != own && item.1 == peer_id)
            .map(|item| item.2)
            .sum::<u64>()
            + size;
        if held > MAX_FILE_SET_BYTES + MAX_FILE {
            return Err(RtcError::text("error.remote.fileSetTooLarge"));
        }
        Ok(())
    }

    /// `#reserveOutgoing(transfer)`.
    fn reserve_outgoing(&self, key: &str, peer_id: &str, size: u64, on_progress: &Option<Progress>) -> bool {
        let mut state = self.state();
        if state.outgoing.contains_key(key) {
            return true;
        }
        let active: u64 = state.outgoing.values().filter(|item| item.peer_id == peer_id).map(|item| item.size).sum();
        if active + size > MAX_FILE_SET_BYTES {
            return false;
        }
        state.outgoing.insert(
            key.to_string(),
            Outgoing {
                peer_id: peer_id.to_string(),
                size,
                acknowledged: 0,
                acknowledgement_generation: 0,
                last_progress_at: Instant::now(),
                cancelled: None,
                on_progress: on_progress.clone(),
            },
        );
        true
    }

    /// `#sendOutgoingEffect(peerId, input)`.
    #[allow(clippy::too_many_arguments)]
    async fn send_outgoing(
        &self,
        peer_id: &str,
        name: &str,
        mime_type: &str,
        size: u64,
        sha256: String,
        source: Source,
        on_progress: Option<Progress>,
    ) -> RtcResult<String> {
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let key = transfer_key(peer_id, &transfer_id);
        let open = FileOpen {
            transfer_id: transfer_id.clone(),
            name: base_name(name),
            size,
            mime_type: if mime_type.is_empty() { "application/octet-stream".into() } else { mime_type.into() },
            sha256,
        };
        let result = async {
            let deadline = Instant::now() + self.0.resume;
            self.wait_until(|transfer| transfer.reserve_outgoing(&key, peer_id, size, &on_progress), deadline)
                .await
                .map_err(|error| {
                    if self.is_stopped() { error } else { RtcError::text("error.remote.fileSetTooLarge") }
                })?;
            self.record_activity();
            self.send_with_resume(&key, peer_id, &open, &source).await
        }
        .await;
        self.state().outgoing.shift_remove(&key);
        self.notify_state_change();
        result.map(|()| transfer_id)
    }

    fn outgoing_field<T>(&self, key: &str, read: impl FnOnce(&Outgoing) -> T) -> Option<T> {
        self.state().outgoing.get(key).map(read)
    }

    fn connection(&self, peer_id: &str) -> Option<u64> {
        self.state().connected_peers.get(peer_id).copied()
    }

    fn carries(&self, peer_id: &str, size: u64) -> bool {
        self.connection(peer_id).is_some() && self.0.lane.check(size).is_ok()
    }

    /// `#sendWithResumeEffect(transfer)`.
    async fn send_with_resume(&self, key: &str, peer_id: &str, open: &FileOpen, source: &Source) -> RtcResult<()> {
        let resume = self.0.resume;
        let last_progress = |transfer: &FileTransfer| {
            transfer.outgoing_field(key, |outgoing| outgoing.last_progress_at).unwrap_or_else(Instant::now)
        };
        let cancelled = |transfer: &FileTransfer| transfer.outgoing_field(key, |outgoing| outgoing.cancelled.clone()).flatten();
        while Instant::now() < last_progress(self) + resume {
            if let Some(reason) = cancelled(self) {
                return Err(RtcError::plain(reason));
            }
            self.wait_until(|transfer| transfer.carries(peer_id, open.size), last_progress(self) + resume).await?;
            let connection = self.connection(peer_id);
            let kept = |transfer: &FileTransfer| {
                connection.is_some() && transfer.connection(peer_id) == connection && transfer.carries(peer_id, open.size)
            };
            let generation = self.outgoing_field(key, |outgoing| outgoing.acknowledgement_generation).unwrap_or(0);
            let attempt: RtcResult<bool> = async {
                self.send_frame(
                    peer_id,
                    frame(json!({
                        "version": 2,
                        "type": "file-open",
                        "transferId": open.transfer_id,
                        "name": open.name,
                        "size": open.size,
                        "mimeType": open.mime_type,
                        "sha256": open.sha256,
                    })),
                )
                .await?;
                self.wait_until(
                    |transfer| {
                        cancelled(transfer).is_some()
                            || transfer
                                .outgoing_field(key, |outgoing| outgoing.acknowledgement_generation)
                                .unwrap_or(0)
                                > generation
                            || !kept(transfer)
                    },
                    last_progress(self) + resume,
                )
                .await?;
                if let Some(reason) = cancelled(self) {
                    return Err(RtcError::plain(reason));
                }
                if !kept(self) {
                    return Ok(false);
                }
                let mut offset = self.outgoing_field(key, |outgoing| outgoing.acknowledged).unwrap_or(0);
                while offset < open.size {
                    if !kept(self) {
                        return Ok(false);
                    }
                    let length = (open.size.min(offset + FILE_CHUNK_BYTES)) - offset;
                    let bytes = read_source(source, offset, length).await?;
                    let chunk = encode_file_chunk(
                        &FileChunk { transfer_id: open.transfer_id.clone(), offset, bytes },
                        None,
                    )
                    .map_err(|error| RtcError::plain(error.to_string()))?;
                    self.send_frame(peer_id, chunk).await?;
                    offset += FILE_CHUNK_BYTES;
                }
                if !kept(self) {
                    return Ok(false);
                }
                self.send_frame(
                    peer_id,
                    frame(json!({ "version": 2, "type": "file-complete", "transferId": open.transfer_id })),
                )
                .await?;
                self.wait_until(
                    |transfer| {
                        cancelled(transfer).is_some()
                            || transfer.outgoing_field(key, |outgoing| outgoing.acknowledged) == Some(open.size)
                            || !kept(transfer)
                    },
                    last_progress(self) + resume,
                )
                .await?;
                if let Some(reason) = cancelled(self) {
                    return Err(RtcError::plain(reason));
                }
                Ok(kept(self))
            }
            .await;
            match attempt {
                Ok(true) => return Ok(()),
                Ok(false) => continue,
                Err(_) => {}
            }
            if Instant::now() >= last_progress(self) + resume {
                break;
            }
            let deadline = (last_progress(self) + resume).min(Instant::now() + Duration::from_millis(2_000));
            let _ = self.wait_until(|transfer| !kept(transfer), deadline).await;
        }
        Err(RtcError::text("error.remote.fileResumeFailed"))
    }

    /// `#waitUntilEffect(predicate, deadline)`.
    async fn wait_until(&self, predicate: impl Fn(&FileTransfer) -> bool, deadline: Instant) -> RtcResult<()> {
        let deadline = deadline.max(Instant::now() + Duration::from_millis(1));
        let first = true;
        let _ = first;
        loop {
            let notified = self.0.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_stopped() {
                return Err(stopped_error());
            }
            if predicate(self) {
                return Ok(());
            }
            tokio::select! {
                () = &mut notified => {}
                () = tokio::time::sleep_until(deadline) => {
                    return Err(RtcError::text("error.remote.fileTransferTimeout"));
                }
            }
        }
    }

    /// `watchIncoming(peerId, size, onProgress)`.
    pub fn watch_incoming(&self, peer_id: &str, size: u64, on_progress: Progress) -> IncomingWatch {
        let mut state = self.state();
        state.watches.retain(|item| !(item.stopped && item.peer_id == peer_id && item.size == size && item.transfer_id.is_none()));
        state.next_id += 1;
        let id = state.next_id;
        state.watches.push(Watch {
            id,
            peer_id: peer_id.to_string(),
            size,
            on_progress,
            transfer_id: None,
            taken: Vec::new(),
            stopped: false,
        });
        IncomingWatch { transfer: self.clone(), id, peer_id: peer_id.to_string(), size }
    }

    /// `receive(peerId, transferId, timeoutMs)`.
    pub async fn receive(&self, peer_id: &str, transfer_id: &str, timeout: Option<Duration>) -> RtcResult<ReceivedFile> {
        let _owned = self.own();
        let key = transfer_key(peer_id, transfer_id);
        let receiver = {
            let mut state = self.state();
            if let Some(completed) = state.completed.get(&key) {
                return Ok(completed.clone());
            }
            if self.is_stopped() {
                return Err(stopped_error());
            }
            if state.waiters.contains_key(&key) {
                return Err(RtcError::plain("The WebRTC file is already being received."));
            }
            let (sender, receiver) = oneshot::channel();
            state.waiters.insert(key.clone(), Waiter { sender });
            receiver
        };
        let guard = WaiterGuard { transfer: self, key: &key };
        let result = match tokio::time::timeout(timeout.unwrap_or(RECEIVE_TIMEOUT), receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(stopped_error()),
            Err(_) => Err(RtcError::text("error.remote.fileTransferTimeout")),
        };
        drop(guard);
        result
    }

    /// `consume(peerId, transferId)`: the bytes, name and type of a received file (the file is then deleted).
    pub async fn consume(&self, peer_id: &str, transfer_id: &str) -> RtcResult<(Vec<u8>, String, String)> {
        let _owned = self.own();
        self.use_received(peer_id, transfer_id, |file| async move {
            let bytes = tokio::fs::read(&file.path).await.map_err(|error| RtcError::plain(error.to_string()))?;
            Ok((bytes, file.name, file.mime_type))
        })
        .await
    }

    /// `useReceived(peerId, transferId, use)`: waits for the file, gives it to `use`, then deletes it.
    pub async fn use_received<T, F, Fut>(&self, peer_id: &str, transfer_id: &str, use_file: F) -> RtcResult<T>
    where
        F: FnOnce(ReceivedFile) -> Fut,
        Fut: std::future::Future<Output = RtcResult<T>>,
    {
        let _owned = self.own();
        let file = self.receive(peer_id, transfer_id, None).await?;
        let path = file.path.clone();
        let result = use_file(file).await;
        let key = transfer_key(peer_id, transfer_id);
        self.clear_expiration(&key);
        self.state().completed.shift_remove(&key);
        self.admit_waiting_opens_later();
        let removed = remove(&path).await;
        match (result, removed) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        }
    }

    /// `stop()`.
    pub async fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        self.0.writing_abort.notify_waiters();
        let (waiters, expirations) = {
            let mut state = self.state();
            state.waiting_opens.clear();
            (std::mem::take(&mut state.waiters), std::mem::take(&mut state.expirations))
        };
        for (_, waiter) in waiters {
            let _ = waiter.sender.send(Err(stopped_error()));
        }
        self.notify_state_change();
        for id in std::mem::take(&mut *self.0.listeners.lock().unwrap_or_else(|poisoned| poisoned.into_inner())) {
            self.0.bridge.off(id);
        }
        for (_, timer) in expirations {
            timer.abort();
        }
        loop {
            let idle = self.0.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.0.operations.load(Ordering::SeqCst) == 0 {
                break;
            }
            idle.await;
        }
        let (incoming, completed, expirations) = {
            let mut state = self.state();
            state.outgoing.clear();
            (
                std::mem::take(&mut state.incoming),
                std::mem::take(&mut state.completed),
                std::mem::take(&mut state.expirations),
            )
        };
        let mut paths = Vec::new();
        for (_, mut transfer) in incoming {
            if let Some(mut file) = transfer.file.take() {
                let _ = file.flush().await;
            }
            paths.push(transfer.path);
        }
        paths.extend(completed.into_values().map(|file| file.path));
        for path in paths {
            let _ = remove(&path).await;
        }
        for (_, timer) in expirations {
            timer.abort();
        }
    }

    /// `#handleData(peerId, data)`.
    async fn handle_data(&self, peer_id: &str, data: Payload) -> RtcResult<()> {
        let bytes = match data {
            Payload::Text(text) => return self.handle_control(peer_id, &text).await,
            Payload::Binary(bytes) => bytes,
        };
        let chunk = decode_file_chunk(&bytes).map_err(|error| RtcError::plain(error.to_string()))?;
        let key = transfer_key(peer_id, &chunk.transfer_id);
        let offset = chunk.offset as u64;
        let end = offset + chunk.bytes.len() as u64;
        let (mut file, received) = {
            let mut state = self.state();
            match state.incoming.get_mut(&key) {
                Some(transfer) if offset <= transfer.received && end <= transfer.size => {
                    if end <= transfer.received {
                        drop(state);
                        self.schedule_expiration(&key);
                        return Ok(());
                    }
                    (transfer.file.take(), transfer.received)
                }
                _ => return Err(RtcError::plain("The WebRTC file offset is invalid.")),
            }
        };
        let skipped = (received - offset) as usize;
        let written = async {
            let file = file.as_mut().ok_or_else(|| RtcError::plain("The WebRTC file is closed."))?;
            file.seek(std::io::SeekFrom::Start(received)).await.map_err(|error| RtcError::plain(error.to_string()))?;
            file.write_all(&chunk.bytes[skipped..]).await.map_err(|error| RtcError::plain(error.to_string()))
        }
        .await;
        let (acknowledge, watches) = {
            let mut state = self.state();
            let Some(transfer) = state.incoming.get_mut(&key) else {
                return written;
            };
            transfer.file = file;
            written?;
            transfer.received = end;
            let size = transfer.size;
            let acknowledge = (end == size || end - transfer.last_acknowledged >= ACK_INTERVAL_BYTES).then(|| {
                transfer.last_acknowledged = end;
                transfer.transfer_id.clone()
            });
            let watches: Vec<Progress> = state
                .watches
                .iter()
                .filter(|watch| watch.peer_id == peer_id && watch.transfer_id.as_deref() == Some(&chunk.transfer_id))
                .map(|watch| watch.on_progress.clone())
                .collect();
            (acknowledge.map(|id| (id, size)), (watches, end))
        };
        self.schedule_expiration(&key);
        let (watches, received) = watches;
        if let Some((transfer_id, size)) = &acknowledge {
            for progress in &watches {
                progress(received, *size);
            }
            self.send_frame(
                peer_id,
                frame(json!({ "version": 2, "type": "file-ack", "transferId": transfer_id, "receivedThrough": received })),
            )
            .await?;
        } else {
            let size = self.state().incoming.get(&key).map_or(0, |transfer| transfer.size);
            for progress in &watches {
                progress(received, size);
            }
        }
        Ok(())
    }

    async fn handle_control(&self, peer_id: &str, text: &str) -> RtcResult<()> {
        let control = decode_file_control_frame(text).map_err(|error| RtcError::plain(error.to_string()))?;
        let value = control.to_value();
        let transfer_id = value.get("transferId").and_then(Value::as_str).unwrap_or_default().to_string();
        let key = transfer_key(peer_id, &transfer_id);
        match value.get("type").and_then(Value::as_str) {
            Some("file-open") => {
                let open = FileOpen {
                    transfer_id: transfer_id.clone(),
                    name: value.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                    size: value.get("size").and_then(Value::as_f64).unwrap_or(0.0) as u64,
                    mime_type: value.get("mimeType").and_then(Value::as_str).unwrap_or_default().to_string(),
                    sha256: value.get("sha256").and_then(Value::as_str).unwrap_or_default().to_string(),
                };
                if let Err(error) = self.0.lane.check(open.size) {
                    return self.refuse(peer_id, &transfer_id, &error).await;
                }
                let existing = self.state().incoming.get(&key).map(|item| (item.size, item.sha256.clone(), item.received));
                if let Some((size, sha256, received)) = existing {
                    if size != open.size || sha256 != open.sha256 {
                        return Err(RtcError::plain("The resumed WebRTC file metadata changed."));
                    }
                    return self
                        .send_frame(
                            peer_id,
                            frame(json!({ "version": 2, "type": "file-ack", "transferId": transfer_id, "receivedThrough": received })),
                        )
                        .await;
                }
                if self.state().waiting_opens.contains_key(&key) {
                    self.state().waiting_opens.insert(key.clone(), (peer_id.to_string(), open));
                    self.schedule_expiration(&key);
                    return Ok(());
                }
                enum Found {
                    None,
                    Stopped,
                    Taken(Progress),
                }
                let found = {
                    let mut state = self.state();
                    let index = state
                        .watches
                        .iter()
                        .position(|item| item.peer_id == peer_id && item.transfer_id.is_none() && item.size == open.size);
                    match index {
                        None => Found::None,
                        Some(index) if state.watches[index].stopped => {
                            state.watches.remove(index);
                            Found::Stopped
                        }
                        Some(index) => {
                            let watch = &mut state.watches[index];
                            watch.transfer_id = Some(transfer_id.clone());
                            watch.taken.push(transfer_id.clone());
                            Found::Taken(watch.on_progress.clone())
                        }
                    }
                };
                match found {
                    Found::Stopped => {
                        return self
                            .refuse(peer_id, &transfer_id, &RtcError::text("error.remote.downloadStopped"))
                            .await;
                    }
                    Found::Taken(progress) => progress(0, open.size),
                    Found::None => {}
                }
                if !self.has_incoming_room(peer_id, open.size) {
                    self.state().waiting_opens.insert(key.clone(), (peer_id.to_string(), open));
                    self.schedule_expiration(&key);
                    return Ok(());
                }
                self.start_incoming(peer_id, open).await
            }
            Some("file-ack") => {
                let received_through = value.get("receivedThrough").and_then(Value::as_f64).unwrap_or(-1.0);
                let progress = {
                    let mut state = self.state();
                    let Some(outgoing) = state.outgoing.get_mut(&key) else { return Ok(()) };
                    if received_through < outgoing.acknowledged as f64 || received_through > outgoing.size as f64 {
                        return Ok(());
                    }
                    let received_through = received_through as u64;
                    if received_through > outgoing.acknowledged {
                        outgoing.last_progress_at = Instant::now();
                    }
                    outgoing.acknowledged = received_through;
                    outgoing.acknowledgement_generation += 1;
                    outgoing.on_progress.clone().map(|progress| (progress, outgoing.acknowledged, outgoing.size))
                };
                if let Some((progress, acknowledged, size)) = progress {
                    progress(acknowledged, size);
                }
                self.notify_state_change();
                Ok(())
            }
            Some("file-complete") => {
                let taken = {
                    let mut state = self.state();
                    match state.incoming.get_mut(&key) {
                        Some(transfer) if transfer.received == transfer.size => {
                            Some((transfer.file.take(), transfer.path.clone(), transfer.sha256.clone()))
                        }
                        _ => None,
                    }
                };
                let Some((file, path, sha256)) = taken else {
                    return Err(RtcError::plain("The WebRTC file is incomplete."));
                };
                if let Some(mut file) = file {
                    file.flush().await.map_err(|error| RtcError::plain(error.to_string()))?;
                    file.sync_all().await.map_err(|error| RtcError::plain(error.to_string()))?;
                }
                if sha256_file(&path).await? != sha256 {
                    let error = RtcError::plain("The WebRTC file hash is invalid.");
                    let _ = self
                        .send_frame(
                            peer_id,
                            frame(json!({ "version": 2, "type": "file-cancel", "transferId": transfer_id, "reason": error.message })),
                        )
                        .await;
                    self.cancel(&key, &error).await?;
                    return Err(error);
                }
                let (waiter, completed) = {
                    let mut state = self.state();
                    let Some(transfer) = state.incoming.shift_remove(&key) else { return Ok(()) };
                    let completed = ReceivedFile {
                        peer_id: peer_id.to_string(),
                        transfer_id: transfer.transfer_id.clone(),
                        name: transfer.name.clone(),
                        mime_type: transfer.mime_type.clone(),
                        size: transfer.size,
                        path: transfer.path.clone(),
                    };
                    state.completed.insert(key.clone(), completed.clone());
                    for watch in state.watches.iter_mut() {
                        if watch.peer_id == peer_id && watch.transfer_id.as_deref() == Some(&transfer_id) {
                            watch.transfer_id = None;
                        }
                    }
                    (state.waiters.remove(&key), completed)
                };
                self.schedule_expiration(&key);
                if let Some(waiter) = waiter {
                    let _ = waiter.sender.send(Ok(completed));
                }
                Ok(())
            }
            Some("file-cancel") => {
                let reason = value.get("reason").and_then(Value::as_str).unwrap_or_default().to_string();
                let cancelled = {
                    let mut state = self.state();
                    match state.outgoing.get_mut(&key) {
                        Some(outgoing) => {
                            outgoing.cancelled = Some(reason.clone());
                            true
                        }
                        None => false,
                    }
                };
                if cancelled {
                    self.notify_state_change();
                }
                self.cancel(&key, &RtcError::plain(reason)).await
            }
            _ => Ok(()),
        }
    }

    /// `#hasIncomingRoom(peerId, size)`.
    fn has_incoming_room(&self, peer_id: &str, size: u64) -> bool {
        let state = self.state();
        let active: u64 = state
            .incoming
            .values()
            .filter(|item| item.peer_id == peer_id)
            .map(|item| item.size)
            .chain(state.completed.values().filter(|item| item.peer_id == peer_id).map(|item| item.size))
            .sum();
        active + size <= MAX_FILE_SET_BYTES
    }

    /// `#startIncoming(peerId, frame)`.
    async fn start_incoming(&self, peer_id: &str, open: FileOpen) -> RtcResult<()> {
        let key = transfer_key(peer_id, &open.transfer_id);
        make_directory(&self.0.directory).await?;
        let path = self.0.directory.join(format!("{}.part", open.transfer_id));
        let file = create_file(&path, false).await?;
        self.record_activity();
        self.state().incoming.insert(
            key.clone(),
            Incoming {
                peer_id: peer_id.to_string(),
                transfer_id: open.transfer_id.clone(),
                name: open.name,
                mime_type: open.mime_type,
                size: open.size,
                sha256: open.sha256,
                path,
                file: Some(file),
                received: 0,
                last_acknowledged: 0,
            },
        );
        self.schedule_expiration(&key);
        self.send_frame(
            peer_id,
            frame(json!({ "version": 2, "type": "file-ack", "transferId": open.transfer_id, "receivedThrough": 0 })),
        )
        .await
    }

    /// `#admitWaitingOpensLater()`.
    fn admit_waiting_opens_later(&self) {
        if self.state().waiting_opens.is_empty() || self.is_stopped() {
            return;
        }
        let transfer = self.clone();
        let owned = self.own();
        tokio::spawn(async move {
            let _owned = owned;
            let _permit = transfer.0.frames.lock().await;
            transfer.admit_waiting_opens().await;
        });
    }

    /// `#admitWaitingOpens()`.
    async fn admit_waiting_opens(&self) {
        let keys: Vec<String> = self.state().waiting_opens.keys().cloned().collect();
        for key in keys {
            if self.is_stopped() {
                return;
            }
            let Some((peer_id, open)) = self.state().waiting_opens.get(&key).cloned() else { continue };
            if !self.has_incoming_room(&peer_id, open.size) {
                continue;
            }
            self.state().waiting_opens.shift_remove(&key);
            let transfer_id = open.transfer_id.clone();
            if let Err(error) = self.start_incoming(&peer_id, open).await {
                let _ = self.fail_frame(&peer_id, Some(&transfer_id), &error).await;
            }
        }
    }

    /// `#cancelEffect(key, error)` (and `#expire(key)`, which differs only in the error).
    async fn cancel(&self, key: &str, error: &RtcError) -> RtcResult<()> {
        self.clear_expiration(key);
        let (incoming, completed) = {
            let mut state = self.state();
            state.waiting_opens.shift_remove(key);
            (state.incoming.shift_remove(key), state.completed.shift_remove(key))
        };
        if let Some(mut transfer) = incoming {
            drop(transfer.file.take());
            remove(&transfer.path).await?;
        }
        if let Some(completed) = completed {
            remove(&completed.path).await?;
        }
        let waiter = self.state().waiters.remove(key);
        if let Some(waiter) = waiter {
            let _ = waiter.sender.send(Err(error.clone()));
        }
        self.admit_waiting_opens_later();
        Ok(())
    }

    /// `#refuse(peerId, transferId, error)`.
    async fn refuse(&self, peer_id: &str, transfer_id: &str, error: &RtcError) -> RtcResult<()> {
        let _ = self
            .send_frame(
                peer_id,
                frame(json!({ "version": 2, "type": "file-cancel", "transferId": transfer_id, "reason": error.message })),
            )
            .await;
        self.cancel(&transfer_key(peer_id, transfer_id), error).await
    }

    /// `#failFrame(peerId, transferId, error)`.
    async fn fail_frame(&self, peer_id: &str, transfer_id: Option<&str>, error: &RtcError) -> RtcResult<()> {
        let Some(transfer_id) = transfer_id else {
            self.set_peer_authenticated(peer_id, false);
            self.0.lane.fail(peer_id).await;
            return Ok(());
        };
        let reason = js::slice_utf16(&error.message, 0, 512);
        let _ = self
            .send_frame(
                peer_id,
                frame(json!({ "version": 2, "type": "file-cancel", "transferId": transfer_id, "reason": reason })),
            )
            .await;
        self.cancel(&transfer_key(peer_id, transfer_id), error).await
    }

    /// `#scheduleExpiration(key)`.
    fn schedule_expiration(&self, key: &str) {
        self.clear_expiration(key);
        let weak = Arc::downgrade(&self.0);
        let resume = self.0.resume;
        let owned_key = key.to_string();
        let task = tokio::spawn(async move {
            tokio::time::sleep(resume).await;
            let Some(inner) = weak.upgrade() else { return };
            let transfer = FileTransfer(inner);
            transfer.state().expirations.remove(&owned_key);
            let _owned = transfer.own();
            let _permit = transfer.0.frames.lock().await;
            let _ = transfer.cancel(&owned_key, &RtcError::text("error.remote.fileResumeExpired")).await;
        });
        self.state().expirations.insert(key.to_string(), task.abort_handle());
    }

    /// `#clearExpiration(key)`.
    fn clear_expiration(&self, key: &str) {
        if let Some(timer) = self.state().expirations.remove(key) {
            timer.abort();
        }
    }
}

async fn read_source(source: &Source, offset: u64, length: u64) -> RtcResult<Vec<u8>> {
    match source {
        Source::Bytes(bytes) => {
            let start = offset as usize;
            let end = (offset + length) as usize;
            Ok(bytes.get(start..end.min(bytes.len())).unwrap_or_default().to_vec())
        }
        Source::File(path) => {
            use tokio::io::AsyncReadExt;
            let mut file = tokio::fs::File::open(path).await.map_err(|error| RtcError::plain(error.to_string()))?;
            file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|error| RtcError::plain(error.to_string()))?;
            let mut bytes = vec![0u8; length as usize];
            let mut read = 0;
            while read < bytes.len() {
                let count = file.read(&mut bytes[read..]).await.map_err(|error| RtcError::plain(error.to_string()))?;
                if count == 0 {
                    break;
                }
                read += count;
            }
            if read as u64 != length {
                return Err(RtcError::plain("The outgoing WebRTC file is incomplete."));
            }
            Ok(bytes)
        }
    }
}

/// Removes a `receive` waiter when the receive ends or its caller goes away.
struct WaiterGuard<'a> {
    transfer: &'a FileTransfer,
    key: &'a str,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.transfer.state().waiters.remove(self.key);
    }
}

/// `IncomingFileWatch`.
pub struct IncomingWatch {
    transfer: FileTransfer,
    id: u64,
    peer_id: String,
    size: u64,
}

impl IncomingWatch {
    /// `end(answered)`: the download answered (with that transfer, or none). Transfers that this watch took and that
    /// no other watch of the same size waits for are refused.
    pub fn end(&self, answered: Option<&str>) {
        let others = {
            let mut state = self.transfer.state();
            let Some(index) = state.watches.iter().position(|watch| watch.id == self.id) else { return };
            if state.watches[index].stopped {
                return;
            }
            let watch = state.watches.remove(index);
            let shared =
                state.watches.iter().any(|item| !item.stopped && item.peer_id == self.peer_id && item.size == self.size);
            if shared {
                Vec::new()
            } else {
                watch.taken.into_iter().filter(|id| Some(id.as_str()) != answered).collect::<Vec<_>>()
            }
        };
        for transfer_id in others {
            let transfer = self.transfer.clone();
            let peer_id = self.peer_id.clone();
            let owned = transfer.own();
            tokio::spawn(async move {
                let _owned = owned;
                let _permit = transfer.0.frames.lock().await;
                let _ = transfer.refuse(&peer_id, &transfer_id, &RtcError::text("error.remote.downloadStopped")).await;
            });
        }
    }

    /// `stop`: the download was cancelled. A transfer this watch holds is refused; a watch without one stays for a
    /// minute to refuse the file that may still come.
    pub async fn stop(&self) {
        let transfer_id = {
            let mut state = self.transfer.state();
            let Some(index) = state.watches.iter().position(|watch| watch.id == self.id) else { return };
            if state.watches[index].stopped {
                return;
            }
            state.watches[index].stopped = true;
            match state.watches[index].transfer_id.clone() {
                None => {
                    let weak = Arc::downgrade(&self.transfer.0);
                    let id = self.id;
                    tokio::spawn(async move {
                        tokio::time::sleep(STOPPED_WATCH).await;
                        if let Some(inner) = weak.upgrade() {
                            FileTransfer(inner).state().watches.retain(|watch| watch.id != id);
                        }
                    });
                    return;
                }
                Some(transfer_id) => {
                    state.watches.remove(index);
                    transfer_id
                }
            }
        };
        let _owned = self.transfer.own();
        let _permit = self.transfer.0.frames.lock().await;
        let _ = self
            .transfer
            .refuse(&self.peer_id, &transfer_id, &RtcError::text("error.remote.downloadStopped"))
            .await;
    }
}

impl RtcError {
    /// Whether the error is `TeamFileTooLargeError`.
    pub fn is_file_too_large(&self) -> bool {
        matches!(self.kind, ErrorKind::FileTooLarge)
    }
}
