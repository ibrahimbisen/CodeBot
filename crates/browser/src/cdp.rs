//! Own async CDP client with flattened sessions, over the browser's DevTools pipe (`over_pipe`, what the app uses: no
//! TCP port, see `pipe.rs`) or over a WebSocket (`connect`, for the developer tools that record goldens).
//!
//! Owned tasks: a writer and a reader, both stopped by one `CancellationToken` (cancelled when the
//! last `Cdp` clone drops, or by `close`). Pending calls fail at once when the connection closes.
use crate::{Res, err};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Event {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

struct Call {
    session: Option<String>,
    answer: oneshot::Sender<Result<Value, String>>,
}

type Pending = Arc<Mutex<HashMap<u64, Call>>>;

/// A call that waits for its answer; a caller that stops waiting leaves nothing behind.
struct Waiting {
    pending: Pending,
    id: u64,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.id);
    }
}

struct Inner {
    token: CancellationToken,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

/// One message of the browser: the reply to a call (by `id`) or an event.
fn dispatch(pending: &Pending, events: &broadcast::Sender<Event>, text: &str) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if let Some(id) = v.get("id").and_then(Value::as_u64) {
        let call = pending.lock().unwrap().remove(&id);
        if let Some(call) = call {
            let r = match v.get("error") {
                Some(e) => Err(e.get("message").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| e.to_string())),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = call.answer.send(r);
        }
    } else if let Some(m) = v.get("method").and_then(Value::as_str) {
        let _ = events.send(Event {
            method: m.into(),
            params: v.get("params").cloned().unwrap_or(Value::Null),
            session_id: v.get("sessionId").and_then(Value::as_str).map(Into::into),
        });
    }
}

/// The connection is gone: say so and fail every call still waiting.
fn closed_down(pending: &Pending, closed: &watch::Sender<bool>) {
    let _ = closed.send(true);
    let drained: Vec<_> = pending.lock().unwrap().drain().collect();
    for (_, call) in drained {
        let _ = call.answer.send(Err("connection closed".into()));
    }
}

#[derive(Clone)]
pub struct Cdp {
    out: mpsc::Sender<String>,
    pending: Pending,
    next: Arc<AtomicU64>,
    events: broadcast::Sender<Event>,
    closed: watch::Receiver<bool>,
    inner: Arc<Inner>,
    /// Commands sent so far (all clones): tests check that an idle browser costs no calls.
    calls: Arc<AtomicU64>,
}

impl Cdp {
    pub async fn connect(ws_url: &str) -> Res<Cdp> {
        let (ws, _) = tokio_tungstenite::connect_async(ws_url).await?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut rx) = mpsc::channel::<String>(1024);
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(4096);
        let (closed_tx, closed) = watch::channel(false);
        let token = CancellationToken::new();
        let t1 = token.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = t1.cancelled() => break,
                    m = rx.recv() => match m {
                        Some(text) => if sink.send(Message::text(text)).await.is_err() { break },
                        None => break,
                    },
                }
            }
            let _ = sink.close().await;
        });
        let (p2, ev2, t2) = (pending.clone(), events.clone(), token.clone());
        tokio::spawn(async move {
            loop {
                let msg = tokio::select! {
                    _ = t2.cancelled() => break,
                    m = stream.next() => match m { Some(Ok(m)) => m, _ => break },
                };
                let Message::Text(text) = msg else { continue };
                dispatch(&p2, &ev2, text.as_str());
            }
            closed_down(&p2, &closed_tx);
        });
        Ok(Cdp {
            out,
            pending,
            next: Arc::new(AtomicU64::new(1)),
            events,
            closed,
            inner: Arc::new(Inner { token }),
            calls: Arc::default(),
        })
    }

    /// CDP over the browser's DevTools pipe (`pipe::BrowserPipes`): `to_browser` gets the commands, `from_browser` gives
    /// the replies and events. Two threads do the blocking pipe reads and writes; closing (or dropping the last clone)
    /// ends the writer, which closes the browser's command pipe.
    pub fn over_pipe(to_browser: std::fs::File, from_browser: std::fs::File) -> Res<Cdp> {
        let (out, mut rx) = mpsc::channel::<String>(1024);
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(4096);
        let (closed_tx, closed) = watch::channel(false);
        let token = CancellationToken::new();
        let (to_thread, from_task) = std::sync::mpsc::channel::<String>();
        std::thread::Builder::new().name("cdp-pipe-write".into()).spawn(move || {
            use std::io::Write;
            let mut pipe = to_browser;
            while let Ok(text) = from_task.recv() {
                let mut bytes = text.into_bytes();
                bytes.push(0);
                if pipe.write_all(&bytes).is_err() {
                    break;
                }
            }
        })?;
        let (in_tx, mut in_rx) = mpsc::channel::<String>(1024);
        std::thread::Builder::new()
            .name("cdp-pipe-read".into())
            .spawn(move || crate::pipe::read_messages(from_browser, crate::pipe::MAX_MESSAGE, |m| in_tx.blocking_send(m).is_ok()))?;
        let t1 = token.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = t1.cancelled() => break,
                    m = rx.recv() => match m {
                        Some(text) => if to_thread.send(text).is_err() { break },
                        None => break,
                    },
                }
            }
            // `to_thread` dropped here: the writer thread ends and closes the pipe.
        });
        let (p2, ev2, t2) = (pending.clone(), events.clone(), token.clone());
        tokio::spawn(async move {
            loop {
                let text = tokio::select! {
                    _ = t2.cancelled() => break,
                    m = in_rx.recv() => match m { Some(m) => m, None => break },
                };
                dispatch(&p2, &ev2, &text);
            }
            closed_down(&p2, &closed_tx);
        });
        Ok(Cdp {
            out,
            pending,
            next: Arc::new(AtomicU64::new(1)),
            events,
            closed,
            inner: Arc::new(Inner { token }),
            calls: Arc::default(),
        })
    }

    /// How many commands this connection has sent (every clone counts).
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves when the socket is gone (browser exited or closed).
    pub async fn wait_closed(&self) {
        let mut c = self.closed.clone();
        while !*c.borrow() {
            if c.changed().await.is_err() {
                break;
            }
        }
    }

    pub fn close(&self) {
        self.inner.token.cancel();
    }

    /// Fails the open calls of one session: the process that would answer them ended.
    pub fn end_calls(&self, session: &str, reason: &str) {
        let ended: Vec<_> = self.pending.lock().unwrap().extract_if(|_, call| call.session.as_deref() == Some(session)).collect();
        for (_, call) in ended {
            let _ = call.answer.send(Err(reason.into()));
        }
    }

    pub async fn send(&self, method: &str, params: Value, session: Option<&str>) -> Res<Value> {
        self.send_timeout(method, params, session, DEFAULT_TIMEOUT)
            .await
    }

    pub async fn send_timeout(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        timeout: Duration,
    ) -> Res<Value> {
        if self.is_closed() {
            return err("connection closed");
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let (answer, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, Call { session: session.map(str::to_string), answer });
        let _waiting = Waiting { pending: self.pending.clone(), id };
        if self.out.send(msg.to_string()).await.is_err() {
            return err("connection closed");
        }
        let res = tokio::time::timeout(timeout, rx).await;
        match res {
            Ok(Ok(Ok(v))) => Ok(v),
            // The CDP message as it is (Electron's `debugger.sendCommand` rejects with the same text, which TS shows).
            Ok(Ok(Err(e))) => err(e),
            Ok(Err(_)) => err("connection dropped"),
            Err(_) => err(format!("{method}: timeout")),
        }
    }

    /// Wait for an event of this session (or any when None) matching `pred`. Subscribe BEFORE the
    /// action that causes the event, using `subscribe()`, and pass the receiver here.
    pub async fn wait_event(
        mut rx: broadcast::Receiver<Event>,
        session: Option<&str>,
        timeout: Duration,
        mut pred: impl FnMut(&Event) -> bool,
    ) -> Res<Event> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(e)) => {
                    if session.is_none_or(|s| e.session_id.as_deref() == Some(s)) && pred(&e) {
                        return Ok(e);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                Ok(Err(_)) => return err("connection closed"),
                Err(_) => return err("wait timeout"),
            }
        }
    }
}
