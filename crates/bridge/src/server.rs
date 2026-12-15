//! The request loop.
//!
//! Reading: one frame at a time, size limited. Requests run as tasks in a `JoinSet`.
//! Backpressure: at most `max_inflight` requests run; more get a BUSY error at once
//! (so `$/cancel` can always be read). The outbound queue is bounded: when the client
//! reads slowly, tasks wait on it and finish later.
//! Shutdown order: stop reading, cancel running requests, wait (with a time limit),
//! close the queue, write what is in it and flush (with a time limit), return.
//! A service can keep the `EventSink` of a call after its reply, so the writer does not wait
//! for every sender to go: once the queue is closed, `EventSink::emit` returns false.
use crate::framing::{Frame, read_frame};
use crate::protocol::{BadFrame, Id, Incoming, Outgoing, PROTOCOL_VERSION, RpcError, code, encode, leading_id, parse_incoming};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

/// Sends events to the client. Cheap to clone.
#[derive(Clone)]
pub struct EventSink(mpsc::Sender<Outgoing>);

impl EventSink {
    /// Returns false when the connection is closed or the server is shutting down.
    pub async fn emit(&self, event: impl Into<String>, payload: Value) -> bool {
        self.0.send(Outgoing::event(event, payload)).await.is_ok()
    }

    /// A sink whose events stay in this process: the receiver gets each emitted event as `Outgoing::Event`. For a
    /// consumer inside the app (the routine scheduler's enqueue events, `crate::routine_consumer` of the core) in
    /// place of a bridge client. A capacity of 0 counts as 1.
    pub fn channel(capacity: usize) -> (EventSink, mpsc::Receiver<Outgoing>) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        (EventSink(sender), receiver)
    }
}

#[cfg(test)]
mod event_sink_tests {
    use super::*;

    #[tokio::test]
    async fn a_channel_sink_hands_its_events_to_the_receiver() {
        let (sink, mut receiver) = EventSink::channel(0);
        assert!(sink.emit("workflows:scheduler.enqueue", json!({ "run": { "id": "r1" } })).await);
        match receiver.recv().await {
            Some(Outgoing::Event { event, payload }) => {
                assert_eq!(event, "workflows:scheduler.enqueue");
                assert_eq!(payload, json!({ "run": { "id": "r1" } }));
            }
            _ => panic!("an event"),
        }
        drop(receiver);
        assert!(!sink.emit("late", Value::Null).await, "a closed receiver refuses the event");
    }
}

pub struct Call {
    pub method: String,
    pub params: Value,
    /// Cancelled when the client sends `$/cancel` or the server shuts down.
    /// The server also drops the handler future then, so handlers need not poll it.
    pub cancel: CancellationToken,
    pub events: EventSink,
}

pub type CallResult = Result<Value, RpcError>;
pub type Handler = Arc<dyn Fn(Call) -> Pin<Box<dyn Future<Output = CallResult> + Send>> + Send + Sync>;

#[derive(Default, Clone)]
pub struct Registry {
    handlers: HashMap<String, Handler>,
    fallback: Option<Handler>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_builtin() -> Self {
        let mut registry = Self::new();
        crate::handlers::register_builtin(&mut registry);
        registry
    }

    pub fn register<F, Fut>(&mut self, method: &str, handler: F)
    where
        F: Fn(Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = CallResult> + Send + 'static,
    {
        self.handlers.insert(method.to_owned(), Arc::new(move |call| Box::pin(handler(call))));
    }

    /// Handles methods with no registered handler. Without it they get METHOD_NOT_FOUND.
    pub fn set_fallback<F, Fut>(&mut self, handler: F)
    where
        F: Fn(Call) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = CallResult> + Send + 'static,
    {
        self.fallback = Some(Arc::new(move |call| Box::pin(handler(call))));
    }

    /// Names of all registered methods, sorted. A host can use this as its allow-list.
    pub fn methods(&self) -> Vec<String> {
        let mut names: Vec<String> = self.handlers.keys().cloned().collect();
        names.sort();
        names
    }

    /// Whether `method` has its own handler (the fallback does not count).
    pub fn has(&self, method: &str) -> bool {
        self.handlers.contains_key(method)
    }

    pub fn handler(&self, method: &str) -> Option<Handler> {
        self.handlers.get(method).cloned()
    }

    /// Runs the handler of `method` inside this process: its events go to `events`.
    pub async fn call_in_process(&self, method: &str, params: Value, events: EventSink) -> CallResult {
        let Some(handler) = self.handlers.get(method).cloned() else {
            return Err(RpcError::new(code::METHOD_NOT_FOUND, format!("Unknown method: {method}")));
        };
        handler(Call { method: method.to_owned(), params, cancel: CancellationToken::new(), events }).await
    }

    fn find(&self, method: &str) -> Option<Handler> {
        self.handlers.get(method).or(self.fallback.as_ref()).cloned()
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub max_inflight: usize,
    pub max_frame_bytes: usize,
    pub outbound_capacity: usize,
    pub shutdown_grace: Duration,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            max_inflight: 1024,
            max_frame_bytes: crate::protocol::MAX_FRAME_BYTES,
            outbound_capacity: 256,
            shutdown_grace: Duration::from_secs(3),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// The client sent `shutdown`.
    Requested,
    /// The input closed (the parent ended).
    InputClosed,
    /// The external token was cancelled (signal).
    Cancelled,
    /// The input could not be read.
    ReadError,
}

struct AbortOnDrop<T>(JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type Inflight = Arc<Mutex<HashMap<Id, CancellationToken>>>;

pub async fn serve<R, W>(mut reader: R, writer: W, registry: Registry, config: ServerConfig, external: CancellationToken) -> ExitReason
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, out_rx) = mpsc::channel::<Outgoing>(config.outbound_capacity.max(1));
    let close_output = CancellationToken::new();
    let writer_task = tokio::spawn(write_loop(writer, out_rx, close_output.clone()));
    let stop_requests = CancellationToken::new();
    let inflight: Inflight = Arc::default();
    let permits = Arc::new(Semaphore::new(config.max_inflight.max(1)));
    let mut tasks: JoinSet<()> = JoinSet::new();

    let _ = out_tx
        .send(Outgoing::event("$/ready", json!({ "protocol": PROTOCOL_VERSION, "version": env!("CARGO_PKG_VERSION"), "pid": std::process::id() })))
        .await;

    let reason = loop {
        while tasks.try_join_next().is_some() {}
        let frame = tokio::select! {
            biased;
            _ = external.cancelled() => break ExitReason::Cancelled,
            frame = read_frame(&mut reader, config.max_frame_bytes) => frame,
        };
        let line = match frame {
            Err(error) => {
                tracing::error!(%error, "cannot read input");
                break ExitReason::ReadError;
            }
            Ok(Frame::Eof) => break ExitReason::InputClosed,
            Ok(Frame::TooLong { skipped, head }) => {
                // The id comes first in a request from `JSON.stringify`, so the caller learns which request failed.
                let error = RpcError::new(code::FRAME_TOO_LARGE, format!("The frame is {skipped} bytes, over the {} byte limit.", config.max_frame_bytes));
                let _ = out_tx.send(Outgoing::Error { id: leading_id(&head), error }).await;
                continue;
            }
            Ok(Frame::Line(line)) => line,
        };
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let incoming = match parse_incoming(&line) {
            Ok(incoming) => incoming,
            Err(bad) => {
                let BadFrame { id, error } = *bad;
                let _ = out_tx.send(Outgoing::Error { id, error }).await;
                continue;
            }
        };
        let Incoming { id, method, params } = incoming;
        let Some(id) = id else {
            if method == "$/cancel" {
                cancel_request(&inflight, &params);
            } else {
                tracing::debug!(%method, "ignoring unknown notification");
            }
            continue;
        };
        if method == "shutdown" {
            let _ = out_tx.send(Outgoing::Result { id, result: json!({ "ok": true }) }).await;
            break ExitReason::Requested;
        }
        let Some(handler) = registry.find(&method) else {
            let error = RpcError::new(code::METHOD_NOT_FOUND, format!("No endpoint named {method}."));
            let _ = out_tx.send(Outgoing::Error { id: Some(id), error }).await;
            continue;
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            let error = RpcError::new(code::BUSY, "Too many requests are running.");
            let _ = out_tx.send(Outgoing::Error { id: Some(id), error }).await;
            continue;
        };
        let cancel = stop_requests.child_token();
        inflight.lock().expect("inflight lock").insert(id.clone(), cancel.clone());
        let out = out_tx.clone();
        let inflight_for_task = inflight.clone();
        tasks.spawn(async move {
            let call = Call { method, params, cancel: cancel.clone(), events: EventSink(out.clone()) };
            // The handler runs in its own task so a panic becomes an error reply.
            let mut run = AbortOnDrop(tokio::spawn(handler(call)));
            let outcome = tokio::select! {
                _ = cancel.cancelled() => Err(RpcError::new(code::CANCELLED, "The request was cancelled.")),
                joined = &mut run.0 => match joined {
                    Ok(result) => result,
                    Err(error) if error.is_panic() => Err(RpcError::internal("The endpoint panicked.")),
                    Err(_) => Err(RpcError::new(code::CANCELLED, "The request was cancelled.")),
                },
            };
            inflight_for_task.lock().expect("inflight lock").remove(&id);
            let message = match outcome {
                Ok(result) => Outgoing::Result { id, result },
                Err(error) => Outgoing::Error { id: Some(id), error },
            };
            let _ = out.send(message).await;
            drop(permit);
        });
    };

    // Shutdown. 1: stop reading (done). 2: cancel running requests.
    stop_requests.cancel();
    // 3: wait for tasks to send their replies, with a time limit.
    let drain = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(config.shutdown_grace, drain).await.is_err() {
        tracing::warn!("requests did not end in time, aborting them");
        tasks.abort_all();
    }
    // 4: close the queue, write what is in it and flush. Services can still hold senders (a kept `EventSink`), so
    // the writer is told to close; dropping our sender alone would not end it.
    drop(out_tx);
    close_output.cancel();
    if tokio::time::timeout(config.shutdown_grace, writer_task).await.is_err() {
        tracing::warn!("the output did not flush in time");
    }
    reason
}

fn cancel_request(inflight: &Inflight, params: &Value) {
    let id = match params.get("id") {
        Some(Value::Number(n)) => n.as_u64().map(Id::Num),
        Some(Value::String(s)) => Some(Id::Str(s.clone())),
        _ => None,
    };
    if let Some(id) = id
        && let Some(token) = inflight.lock().expect("inflight lock").get(&id)
    {
        token.cancel();
    }
}

/// Writes until every sender is gone or `close` is cancelled. On `close` the queue refuses new messages (a waiting
/// or later `send` fails) and the loop ends when the messages already in it are written.
async fn write_loop<W: AsyncWrite + Unpin>(mut writer: W, mut rx: mpsc::Receiver<Outgoing>, close: CancellationToken) {
    let mut closed = false;
    loop {
        let message = tokio::select! {
            message = rx.recv() => message,
            () = close.cancelled(), if !closed => {
                rx.close();
                closed = true;
                continue;
            }
        };
        let Some(message) = message else { break };
        if writer.write_all(&encode(&message)).await.is_err() {
            return;
        }
        // Flush when the queue is empty, to batch bursts into fewer syscalls.
        if rx.is_empty() && writer.flush().await.is_err() {
            return;
        }
    }
    let _ = writer.flush().await;
}
