//! Newline-delimited JSON-RPC peer. Mirrors `JsonLineDecoder` and the pending-request table of
//! `src/backend/app-server-client.ts`. The wire format is the Codex one: messages carry no
//! `"jsonrpc"` field when we send them, and we accept it when present.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

/// Same limit as `PROVIDER_LINE_LIMIT_BYTES` in the TS client (256 MiB).
pub const LINE_LIMIT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, thiserror::Error)]
pub enum RpcError {
    #[error("{message}")]
    Remote { code: i64, message: String, data: Option<Value> },
    #[error("{provider} request {method} timed out")]
    Timeout { provider: String, method: String },
    /// A timeout with a text of its own for the user.
    #[error("{0}")]
    TimedOut(String),
    #[error("{0}")]
    Closed(String),
    /// The CLI ended. `detail` is the crash record or last stderr line.
    #[error("{message}")]
    ProcessExit { message: String, detail: Option<String> },
    #[error("{0}")]
    Protocol(String),
}

impl RpcError {
    pub fn remote_code(&self) -> Option<i64> {
        match self {
            RpcError::Remote { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// A message coming from the other side.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Notification { method: String, params: Value },
    /// A request that needs an answer through [`RpcPeer::respond`] or [`RpcPeer::respond_error`].
    Request { id: Value, method: String, params: Value },
    /// The read side ended. The reason is the protocol error, or "closed" on a clean end of stream.
    Closed(String),
}

type Pending = oneshot::Sender<Result<Value, RpcError>>;

struct Shared {
    pending: Mutex<HashMap<i64, Pending>>,
    next_id: AtomicI64,
    closed: Mutex<Option<RpcError>>,
}

#[derive(Clone)]
pub struct RpcPeer {
    shared: Arc<Shared>,
    out: mpsc::UnboundedSender<String>,
    provider: Arc<str>,
    /// ACP requires `"jsonrpc": "2.0"` on every message. Codex does not send it.
    tag: bool,
}

impl RpcPeer {
    /// Starts the reader and writer tasks. Must run inside a tokio runtime.
    pub fn new<R, W>(provider: &str, reader: R, writer: W) -> (RpcPeer, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::with_limit(provider, reader, writer, LINE_LIMIT_BYTES)
    }

    /// Same peer, but every outgoing message carries `"jsonrpc": "2.0"` (ACP).
    pub fn jsonrpc2<R, W>(provider: &str, reader: R, writer: W) -> (RpcPeer, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (mut peer, rx) = Self::with_limit(provider, reader, writer, LINE_LIMIT_BYTES);
        peer.tag = true;
        (peer, rx)
    }

    pub fn with_limit<R, W>(
        provider: &str,
        reader: R,
        mut writer: W,
        limit: usize,
    ) -> (RpcPeer, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let shared = Arc::new(Shared {
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            closed: Mutex::new(None),
        });
        let (out, mut out_rx) = mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(line) = out_rx.recv().await {
                if writer.write_all(line.as_bytes()).await.is_err() || writer.write_all(b"\n").await.is_err() {
                    break;
                }
                if writer.flush().await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });
        let reader_shared = shared.clone();
        let provider_name = provider.to_string();
        tokio::spawn(async move {
            let mut reader = BufReader::new(reader);
            let reason = loop {
                match read_line(&mut reader, limit).await {
                    Ok(Some(line)) => {
                        if line.iter().all(u8::is_ascii_whitespace) {
                            continue;
                        }
                        // Read like `JSON.parse`: a Node or Python ACP agent can write a lone surrogate escape.
                        match codebot_line_json::parse_value(&line) {
                            Ok(message) => dispatch(&reader_shared, &in_tx, message),
                            Err(error) => break format!("{provider_name} protocol error: {error}"),
                        }
                    }
                    Ok(None) => break "closed".to_string(),
                    Err(error) => break error,
                }
            };
            // A clean end of stream is left open: the owner knows why the process ended
            // (exit code, crash record) and closes the peer with that explanation.
            if reason != "closed" {
                close(&reader_shared, RpcError::Closed(reason.clone()));
            }
            let _ = in_tx.send(Incoming::Closed(reason));
        });
        (RpcPeer { shared, out, provider: provider.into(), tag: false }, in_rx)
    }

    pub fn is_closed(&self) -> bool {
        self.shared.closed.lock().unwrap().is_some()
    }

    pub fn closed_reason(&self) -> Option<RpcError> {
        self.shared.closed.lock().unwrap().clone()
    }

    /// Fails every pending request with `reason` and refuses new ones.
    pub fn abort(&self, reason: RpcError) {
        close(&self.shared, reason);
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        self.write(json!({ "method": method, "params": params }))
    }

    pub fn respond(&self, id: Value, result: Value) -> Result<(), RpcError> {
        self.write(json!({ "id": id, "result": result }))
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), RpcError> {
        self.write(json!({ "id": id, "error": { "code": code, "message": message } }))
    }

    /// [`Self::respond_error`] with the error's `data`.
    pub fn respond_error_data(&self, id: Value, code: i64, message: &str, data: Option<Value>) -> Result<(), RpcError> {
        match data {
            Some(data) => self.write(json!({ "id": id, "error": { "code": code, "message": message, "data": data } })),
            None => self.respond_error(id, code, message),
        }
    }

    /// Sends a request. The request id is returned first so a caller can resolve it early
    /// (see the abandoned-turn path in the Codex client).
    pub fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(i64, oneshot::Receiver<Result<Value, RpcError>>), RpcError> {
        if let Some(reason) = self.shared.closed.lock().unwrap().clone() {
            return Err(reason);
        }
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.shared.pending.lock().unwrap().insert(id, tx);
        if let Err(error) = self.write(json!({ "method": method, "id": id, "params": params })) {
            self.shared.pending.lock().unwrap().remove(&id);
            return Err(error);
        }
        Ok((id, rx))
    }

    /// Resolves a pending request locally with `result`.
    pub fn resolve_pending(&self, id: i64, result: Value) {
        if let Some(tx) = self.shared.pending.lock().unwrap().remove(&id) {
            let _ = tx.send(Ok(result));
        }
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        let (id, rx) = self.send_request(method, params)?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(RpcError::Closed("closed".into())),
            Err(_) => {
                self.shared.pending.lock().unwrap().remove(&id);
                Err(RpcError::Timeout { provider: self.provider.to_string(), method: method.into() })
            }
        }
    }

    fn write(&self, mut message: Value) -> Result<(), RpcError> {
        if self.tag
            && let Some(map) = message.as_object_mut()
        {
            map.insert("jsonrpc".into(), json!("2.0"));
        }
        if let Some(reason) = self.shared.closed.lock().unwrap().clone() {
            return Err(reason);
        }
        self.out.send(message.to_string()).map_err(|_| RpcError::Closed("writer closed".into()))
    }
}

fn close(shared: &Shared, reason: RpcError) {
    let reason = {
        let mut closed = shared.closed.lock().unwrap();
        closed.get_or_insert(reason).clone()
    };
    let drained: Vec<Pending> = shared.pending.lock().unwrap().drain().map(|(_, tx)| tx).collect();
    for tx in drained {
        let _ = tx.send(Err(reason.clone()));
    }
}

fn dispatch(shared: &Shared, tx: &mpsc::UnboundedSender<Incoming>, message: Value) {
    let method = message.get("method").and_then(Value::as_str).map(str::to_owned);
    if let Some(method) = method {
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let incoming = match message.get("id") {
            Some(id) => Incoming::Request { id: id.clone(), method, params },
            None => Incoming::Notification { method, params },
        };
        let _ = tx.send(incoming);
        return;
    }
    let Some(id) = message.get("id").and_then(Value::as_i64) else { return };
    let Some(pending) = shared.pending.lock().unwrap().remove(&id) else { return };
    let result = match message.get("error") {
        Some(error) if error.is_object() => Err(RpcError::Remote {
            code: error.get("code").and_then(Value::as_i64).unwrap_or(-1),
            message: error.get("message").and_then(Value::as_str).unwrap_or("Unknown error").to_string(),
            data: error.get("data").cloned(),
        }),
        _ => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
    };
    let _ = pending.send(result);
}

/// Reads one line without ever holding more than `limit` bytes. `Ok(None)` is end of stream.
async fn read_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>, limit: usize) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    loop {
        let buffer = reader.fill_buf().await.map_err(|error| error.to_string())?;
        if buffer.is_empty() {
            return Ok(if line.is_empty() { None } else { Some(line) });
        }
        match buffer.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                if line.len() + index > limit {
                    return Err(too_large(limit));
                }
                line.extend_from_slice(&buffer[..index]);
                reader.consume(index + 1);
                return Ok(Some(line));
            }
            None => {
                if line.len() + buffer.len() > limit {
                    return Err(too_large(limit));
                }
                line.extend_from_slice(buffer);
                let consumed = buffer.len();
                reader.consume(consumed);
            }
        }
    }
}

fn too_large(limit: usize) -> String {
    format!("A provider message was larger than {} MiB.", limit / (1024 * 1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Node or Python agent writes text cut inside an emoji as a lone surrogate escape (`JSON.stringify`,
    /// `json.dumps`). `JSON.parse` reads it; serde_json alone refused the line and closed the whole session.
    #[tokio::test]
    async fn a_line_with_a_lone_surrogate_keeps_the_session() {
        let (agent, ours) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(ours);
        let (peer, mut incoming) = RpcPeer::new("acp", read, write);
        let (_, mut agent_write) = tokio::io::split(agent);
        agent_write.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"text\":\"Plan \\ud83c\"}}\n").await.unwrap();
        agent_write.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"next\",\"params\":{}}\n").await.unwrap();
        let first = incoming.recv().await.unwrap();
        assert_eq!(first, Incoming::Notification { method: "session/update".into(), params: json!({"text": "Plan \u{FFFD}"}) });
        let second = incoming.recv().await.unwrap();
        assert_eq!(second, Incoming::Notification { method: "next".into(), params: json!({}) });
        assert!(!peer.is_closed());
    }
}
