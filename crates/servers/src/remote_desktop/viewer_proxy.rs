use crate::error::{Failure, Outcome};
use crate::texts::text;
use crate::webrtc::{DesktopEvent, RequestOptions, Response, Transport};
use codebot_team::server::{
    EventSocket, Handler, HandlerFuture, HttpRequest, HttpResponse, LoopbackServer, SocketMessage, SocketSender,
    listen_loopback,
};
use codebot_team_webrtc::codec::{self, DesktopControl};
use codebot_team_webrtc::page::Payload;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::mpsc;

const NAMESPACE: &str = "/v1/remote-screen";
const MAX_PENDING_SIGNAL_BYTES: usize = 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) trait ViewerLink: Send + Sync {
    fn request(&self, server_id: &str, path: &str, options: RequestOptions) -> BoxFuture<'static, Outcome<Response>>;
    fn send(&self, server_id: &str, data: Payload) -> BoxFuture<'static, Outcome<()>>;
    fn post(&self, server_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        let _ = server_id;
        Err(data)
    }
    /// `post` on the input lane (mouse and keys), which video frames do not delay. Without a separate lane it is `post`.
    fn post_input(&self, server_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        self.post(server_id, data)
    }
    fn home_network(&self, server_id: &str) -> bool {
        let _ = server_id;
        false
    }
}

impl ViewerLink for Transport {
    fn request(&self, server_id: &str, path: &str, options: RequestOptions) -> BoxFuture<'static, Outcome<Response>> {
        let (transport, server_id, path) = (self.clone(), server_id.to_string(), path.to_string());
        async move { transport.request_response(&server_id, &path, options).await }.boxed()
    }

    fn send(&self, server_id: &str, data: Payload) -> BoxFuture<'static, Outcome<()>> {
        let (transport, server_id) = (self.clone(), server_id.to_string());
        async move { transport.send_desktop(&server_id, data).await }.boxed()
    }

    fn post(&self, server_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        self.post_desktop(server_id, data)
    }

    fn post_input(&self, server_id: &str, data: Payload) -> Result<BoxFuture<'static, Outcome<()>>, Payload> {
        Transport::post_input(self, server_id, data)
    }

    fn home_network(&self, server_id: &str) -> bool {
        Transport::home_network(self, server_id)
    }
}

/// A message to the host: the payload, its size in the queue and whether it goes on the input lane.
type Outgoing = (Payload, usize, bool);

struct Stream {
    server_id: String,
    sender: SocketSender,
    opened: bool,
    pending: Vec<String>,
    pending_bytes: usize,
    out: mpsc::UnboundedSender<Outgoing>,
    queued: Arc<AtomicUsize>,
}

#[derive(Default)]
struct State {
    server: Option<LoopbackServer>,
    port: Option<u16>,
    tokens: HashMap<String, String>,
    streams: HashMap<String, Stream>,
    stream_settings: HashMap<String, Value>,
    stopped: bool,
}

struct Inner {
    link: Arc<dyn ViewerLink>,
    state: Mutex<State>,
    starting: tokio::sync::Mutex<()>,
    this: Weak<Inner>,
}

#[derive(Clone)]
pub(crate) struct ViewerProxy(Arc<Inner>);

impl ViewerProxy {
    pub(crate) fn for_transport(transport: &Transport) -> Self {
        let proxy = Self::new(Arc::new(transport.clone()));
        let weak = Arc::downgrade(&proxy.0);
        transport.set_desktop_sink(Arc::new(move |event| {
            if let Some(inner) = weak.upgrade() {
                inner.on_desktop(event);
            }
        }));
        proxy
    }

    pub(crate) fn new(link: Arc<dyn ViewerLink>) -> Self {
        Self(Arc::new_cyclic(|this| Inner {
            link,
            state: Mutex::new(State::default()),
            starting: tokio::sync::Mutex::new(()),
            this: this.clone(),
        }))
    }

    #[cfg(test)]
    fn on_desktop(&self, event: DesktopEvent<'_>) {
        self.0.on_desktop(event);
    }

    pub(crate) async fn viewer_url(&self, server_id: &str, upstream_path: &str) -> Outcome<String> {
        let port = self.0.start().await?;
        Ok(format!("http://127.0.0.1:{port}{}{upstream_path}", self.0.base_path(server_id)))
    }

    pub(crate) fn stop(&self) {
        let (server, streams) = {
            let mut state = lock(&self.0.state);
            state.stopped = true;
            state.port = None;
            (state.server.take(), std::mem::take(&mut state.streams))
        };
        for stream in streams.into_values() {
            stream.sender.close(1001, "Remote viewer stopped");
        }
        drop(server);
    }
}

impl Inner {
    async fn start(&self) -> Outcome<u16> {
        let _starting = self.starting.lock().await;
        {
            let state = lock(&self.state);
            if state.stopped {
                return Err(Failure::text("error.remote.viewerProxyUnavailable"));
            }
            if let Some(port) = state.port {
                return Ok(port);
            }
        }
        let handler = Arc::new(ProxyHandler(self.this.clone()));
        let server =
            listen_loopback(handler, None).await.map_err(|_| Failure::text("error.remote.viewerProxyUnavailable"))?;
        let port = server.port();
        let mut state = lock(&self.state);
        if state.stopped {
            return Err(Failure::text("error.remote.viewerProxyUnavailable"));
        }
        state.server = Some(server);
        state.port = Some(port);
        Ok(port)
    }

    fn base_path(&self, server_id: &str) -> String {
        let mut state = lock(&self.state);
        let token = state.tokens.entry(server_id.to_string()).or_insert_with(random_token).clone();
        format!("/{token}/{}", crate::urls::encode_uri_component(server_id))
    }

    fn route(&self, target: &str) -> Option<(String, String, String)> {
        let (pathname, query) = match target.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (target, None),
        };
        let rest = pathname.strip_prefix('/')?;
        let (token, rest) = rest.split_once('/')?;
        let (server, upstream) = rest.split_once('/')?;
        if token.len() != 32 || !token.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return None;
        }
        let server_id = codec::decode_uri_component(server)?;
        if server_id.is_empty()
            || server_id.len() > 128
            || !server_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
        {
            return None;
        }
        let expected = lock(&self.state).tokens.get(&server_id).cloned()?;
        if !same_bytes(token.as_bytes(), expected.as_bytes()) {
            return None;
        }
        let upstream_pathname = format!("/{upstream}");
        let upstream_path = match query {
            Some(query) => format!("{upstream_pathname}?{query}"),
            None => upstream_pathname.clone(),
        };
        Some((server_id, upstream_pathname, upstream_path))
    }

    async fn handle(self: Arc<Self>, request: HttpRequest) -> HttpResponse {
        let Some((server_id, pathname, upstream_path)) = self.route(&request.target) else {
            return if request.upgrade { HttpResponse::refused_upgrade(404) } else { text_response(404, "Not found") };
        };
        if request.upgrade {
            if !codec::is_remote_screen_stream(&pathname) && codec::browser_view_stream_session_id(&pathname).is_none() {
                return HttpResponse::refused_upgrade(404);
            }
            let weak = self.this.clone();
            return HttpResponse::accept_socket_up_to(
                None,
                MAX_PENDING_SIGNAL_BYTES,
                Arc::new(move |socket: EventSocket| {
                    if let Some(inner) = weak.upgrade() {
                        inner.open_stream(server_id.clone(), upstream_path.clone(), socket);
                    }
                }),
            );
        }
        if !pathname.starts_with(&format!("{NAMESPACE}/")) {
            return text_response(404, "Not found");
        }
        let (upstream_path, stream_settings) = take_stream_settings(&upstream_path);
        if let Some(settings) = stream_settings {
            let mut state = lock(&self.state);
            match settings {
                Some(settings) => state.stream_settings.insert(server_id.clone(), settings),
                None => state.stream_settings.remove(&server_id),
            };
        }
        let port = lock(&self.state).port.unwrap_or_default();
        match self.fetch(&server_id, &upstream_path, &request).await {
            Ok((status, content_type, bytes)) => {
                if status == 204 {
                    return HttpResponse {
                        status: 204,
                        headers: vec![("cache-control".into(), "no-store".into())],
                        body: Vec::new(),
                        accept: None,
                    };
                }
                let bytes = if content_type.contains("text/html") || content_type.contains("javascript") {
                    self.rewrite(&server_id, bytes)
                } else {
                    bytes
                };
                let bytes = if content_type.contains("text/html") {
                    let settings = lock(&self.state).stream_settings.get(&server_id).cloned();
                    let bytes = settings.map_or(bytes.clone(), |settings| with_stream_settings(bytes, &settings));
                    if self.link.home_network(&server_id) { with_head_script(bytes, HOME_NETWORK_SCRIPT) } else { bytes }
                } else {
                    bytes
                };
                let mut headers = vec![
                    ("content-type".to_string(), content_type.clone()),
                    ("cache-control".to_string(), "no-store".to_string()),
                    ("x-content-type-options".to_string(), "nosniff".to_string()),
                ];
                if content_type.contains("text/html") {
                    headers.push(("content-security-policy".to_string(), page_policy(port)));
                }
                let body = if request.method == "HEAD" { Vec::new() } else { bytes };
                HttpResponse { status, headers, body, accept: None }
            }
            Err(_) => text_response(502, "Remote viewer resource unavailable"),
        }
    }

    async fn fetch(&self, server_id: &str, path: &str, request: &HttpRequest) -> Outcome<(u16, String, Vec<u8>)> {
        let method = if request.method == "HEAD" { "GET".to_string() } else { request.method.clone() };
        let content_type =
            request.header("content-type").map(str::to_string).unwrap_or_else(|| "application/octet-stream".into());
        let mut options = RequestOptions { method: Some(method.clone()), ..Default::default() };
        if method != "GET" {
            let body = request.body.clone().ok_or_else(|| Failure::plain("Remote viewer request is too large."))?;
            options.content_type = Some(content_type.clone());
            let json = crate::http::is_json_content_type(Some(&content_type))
                .then(|| serde_json::from_slice::<Value>(&body).ok())
                .flatten();
            match json {
                Some(value) => options.body = Some(value),
                None if body.is_empty() => {}
                None => options.binary = Some(body),
            }
        }
        let response = self.link.request(server_id, path, options).await?;
        Ok(match response.file {
            Some((bytes, _, mime_type)) => (response.status, mime_type, bytes),
            None if response.status == 204 => (204, String::new(), Vec::new()),
            None => (
                response.status,
                "application/json".to_string(),
                codebot_team::js::stringify(&response.body).into_bytes(),
            ),
        })
    }

    fn rewrite(&self, server_id: &str, bytes: Vec<u8>) -> Vec<u8> {
        let Ok(text) = String::from_utf8(bytes.clone()) else { return bytes };
        let prefix = self.base_path(server_id);
        let escaped_prefix = prefix.replace('/', "\\/");
        let escaped_namespace = NAMESPACE.replace('/', "\\/");
        text.replace(&escaped_namespace, &format!("{escaped_prefix}{escaped_namespace}"))
            .replace(NAMESPACE, &format!("{prefix}{NAMESPACE}"))
            .into_bytes()
    }

    fn open_stream(self: &Arc<Self>, server_id: String, upstream_path: String, socket: EventSocket) {
        let EventSocket { mut incoming, sender } = socket;
        let stream_id = uuid::Uuid::new_v4().to_string();
        let (out, mut outgoing) = mpsc::unbounded_channel::<Outgoing>();
        let queued = Arc::new(AtomicUsize::new(0));
        {
            let mut state = lock(&self.state);
            if state.stopped {
                sender.close(1001, "Remote viewer stopped");
                return;
            }
            state.streams.insert(
                stream_id.clone(),
                Stream {
                    server_id: server_id.clone(),
                    sender: sender.clone(),
                    opened: false,
                    pending: Vec::new(),
                    pending_bytes: 0,
                    out: out.clone(),
                    queued: Arc::clone(&queued),
                },
            );
        }
        let open = DesktopControl::Open { stream_id: stream_id.clone(), path: upstream_path };
        let _ = out.send((Payload::Text(codec::encode_desktop_control(&open)), 0, false));
        let link = Arc::clone(&self.link);
        let forward_server = server_id.clone();
        let forward_sender = sender.clone();
        let forward_queued = Arc::clone(&queued);
        let (posted, mut completions) = mpsc::unbounded_channel::<(BoxFuture<'static, Outcome<()>>, usize)>();
        let completion_sender = sender.clone();
        let completion_queued = Arc::clone(&queued);
        tokio::spawn(async move {
            while let Some((sent, size)) = completions.recv().await {
                let sent = sent.await;
                completion_queued.fetch_sub(size, Ordering::SeqCst);
                if sent.is_err() {
                    completion_sender.close(1011, "Remote desktop signal failed");
                    break;
                }
            }
        });
        tokio::spawn(async move {
            while let Some((payload, size, input)) = outgoing.recv().await {
                let posted_now =
                    if input { link.post_input(&forward_server, payload) } else { link.post(&forward_server, payload) };
                let sent = match posted_now {
                    Ok(sent) => {
                        if posted.send((sent, size)).is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(payload) => link.send(&forward_server, payload).await,
                };
                forward_queued.fetch_sub(size, Ordering::SeqCst);
                if sent.is_err() {
                    forward_sender.close(1011, "Remote desktop signal failed");
                    break;
                }
            }
        });
        let weak = self.this.clone();
        tokio::spawn(async move {
            while let Some(message) = incoming.recv().await {
                let SocketMessage::Text(text) = message else { continue };
                let Some(inner) = weak.upgrade() else { return };
                inner.viewer_text(&stream_id, text);
            }
            let Some(inner) = weak.upgrade() else { return };
            let removed = lock(&inner.state).streams.remove(&stream_id);
            if let Some(stream) = removed {
                let close = DesktopControl::Close { stream_id, code: Some(1000), reason: Some(String::new()) };
                let _ = stream.out.send((Payload::Text(codec::encode_desktop_control(&close)), 0, false));
            }
        });
    }

    fn viewer_text(&self, stream_id: &str, text: String) {
        let mut state = lock(&self.state);
        let Some(stream) = state.streams.get_mut(stream_id) else { return };
        let text = if self.link.home_network(&stream.server_id) { home_network_hello(text) } else { text };
        if !stream.opened {
            stream.pending_bytes += text.len();
            if stream.pending_bytes > MAX_PENDING_SIGNAL_BYTES {
                stream.sender.close(1009, "Remote desktop signal initialization is too large");
                return;
            }
            stream.pending.push(text);
            return;
        }
        queue_text(stream_id, stream, text);
    }

    fn on_desktop(&self, event: DesktopEvent<'_>) {
        match event {
            DesktopEvent::Data(server_id, Payload::Binary(bytes)) => {
                let Ok((stream_id, bytes)) = codec::decode_desktop_binary(bytes) else { return };
                let state = lock(&self.state);
                if let Some(stream) = state.streams.get(&stream_id)
                    && stream.server_id == server_id
                {
                    stream.sender.send_binary(bytes);
                }
            }
            DesktopEvent::Data(server_id, Payload::Text(text)) => {
                let Ok(control) = codec::decode_desktop_control(text) else { return };
                let mut state = lock(&self.state);
                match control {
                    DesktopControl::Opened { stream_id } => {
                        let Some(stream) = state.streams.get_mut(&stream_id) else { return };
                        if stream.server_id != server_id {
                            return;
                        }
                        stream.opened = true;
                        stream.pending_bytes = 0;
                        for text in std::mem::take(&mut stream.pending) {
                            queue_text(&stream_id, stream, text);
                        }
                    }
                    DesktopControl::Text { stream_id, data } => {
                        if let Some(stream) = state.streams.get(&stream_id)
                            && stream.server_id == server_id
                        {
                            stream.sender.send_text(data);
                        }
                    }
                    DesktopControl::Close { stream_id, code, reason } => {
                        if let Some(stream) = state.streams.get(&stream_id)
                            && stream.server_id == server_id
                        {
                            stream.sender.close(codec::sendable_close_code(code), reason.as_deref().unwrap_or_default());
                        }
                    }
                    DesktopControl::Error { stream_id, message } => {
                        if let Some(stream) = state.streams.get(&stream_id)
                            && stream.server_id == server_id
                        {
                            stream.sender.close(1011, &message);
                        }
                    }
                    DesktopControl::Open { .. } => {}
                }
            }
            DesktopEvent::Disconnected(server_id) => {
                let mut state = lock(&self.state);
                let ids: Vec<String> = state
                    .streams
                    .iter()
                    .filter(|(_, stream)| stream.server_id == server_id)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in ids {
                    if let Some(stream) = state.streams.remove(&id) {
                        stream.sender.close(1011, &text("error.remote.hostDisconnected"));
                    }
                }
            }
        }
    }
}

fn queue_text(stream_id: &str, stream: &Stream, data: String) {
    let size = data.len();
    if stream.queued.load(Ordering::SeqCst) + size > MAX_PENDING_SIGNAL_BYTES {
        stream.sender.close(1009, "Remote desktop signal queue is too large");
        return;
    }
    stream.queued.fetch_add(size, Ordering::SeqCst);
    let input = is_input_message(&data);
    let control = DesktopControl::Text { stream_id: stream_id.to_string(), data };
    if stream.out.send((Payload::Text(codec::encode_desktop_control(&control)), size, input)).is_err() {
        stream.queued.fetch_sub(size, Ordering::SeqCst);
    }
}

/// Mouse, key, text and paste messages of the viewer (and the clipboard and dialog inputs of a browser view): they use
/// one lane, so that they reach the host in the order that the user made them (a paste, then Enter), and video frames
/// do not delay them.
fn is_input_message(data: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(data) else { return false };
    match value.get("type").and_then(Value::as_str) {
        Some("pointer" | "key" | "text") => data.len() <= 4096,
        Some("clipboard" | "paste" | "copy" | "cut" | "dialog") => data.len() <= MAX_CLIPBOARD_MESSAGE_BYTES,
        _ => false,
    }
}

/// The most bytes of one paste message on the input lane (the host drops a message over 128 KiB).
const MAX_CLIPBOARD_MESSAGE_BYTES: usize = 128 * 1024;

struct ProxyHandler(Weak<Inner>);

impl Handler for ProxyHandler {
    fn handle(&self, request: HttpRequest) -> HandlerFuture {
        let inner = self.0.upgrade();
        Box::pin(async move {
            match inner {
                Some(inner) => inner.handle(request).await,
                None => text_response(503, "Remote viewer stopped"),
            }
        })
    }
}

fn random_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn same_bytes(given: &[u8], expected: &[u8]) -> bool {
    given.len() == expected.len() && given.iter().zip(expected).fold(0u8, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// The query parameter of the viewer URL that carries the stream settings that the user chose for this computer:
/// `auto`, or a JSON object of Moonlight settings (`bitrate` in kbit/s, `fps`, `videoSize` and `videoSizeCustom`).
pub(crate) const STREAM_SETTINGS_PARAMETER: &str = "codebotStream";

/// The path without [`STREAM_SETTINGS_PARAMETER`], and that parameter when the path had it: `Some(None)` for `auto`
/// or a value that is not valid (the stream then uses the host's settings again).
fn take_stream_settings(path: &str) -> (String, Option<Option<Value>>) {
    let Some((pathname, query)) = path.split_once('?') else { return (path.to_owned(), None) };
    let mut found = None;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if name != STREAM_SETTINGS_PARAMETER {
                return true;
            }
            found = Some(codec::decode_uri_component(value).and_then(|text| stream_settings(&text)));
            false
        })
        .collect();
    let path = if kept.is_empty() { pathname.to_owned() } else { format!("{pathname}?{}", kept.join("&")) };
    (path, found)
}

/// The Moonlight settings that a viewer may set, checked: other names and values out of range are dropped.
fn stream_settings(text: &str) -> Option<Value> {
    let given: Value = serde_json::from_str(text).ok()?;
    let given = given.as_object()?;
    let count = |name: &str, low: u64, high: u64| given.get(name).and_then(Value::as_u64).filter(|n| (low..=high).contains(n));
    let mut settings = serde_json::Map::new();
    if let Some(bitrate) = count("bitrate", 500, 150_000) {
        settings.insert("bitrate".into(), bitrate.into());
    }
    if let Some(fps) = count("fps", 15, 120) {
        settings.insert("fps".into(), fps.into());
    }
    let size = given.get("videoSizeCustom").and_then(Value::as_object);
    let side = |name: &str| size.and_then(|size| size.get(name)).and_then(Value::as_u64).filter(|n| (240..=7680).contains(n));
    if given.get("videoSize").and_then(Value::as_str) == Some("custom")
        && let (Some(width), Some(height)) = (side("width"), side("height"))
    {
        settings.insert("videoSize".into(), "custom".into());
        settings.insert("videoSizeCustom".into(), serde_json::json!({ "width": width, "height": height }));
    }
    (!settings.is_empty()).then_some(Value::Object(settings))
}

/// The page with a first script that gives Moonlight the chosen settings each time it reads `mlSettings`, also after
/// the stream watch of the host changed them.
fn with_stream_settings(bytes: Vec<u8>, settings: &Value) -> Vec<u8> {
    let script = format!(
        "<script>(()=>{{const overrides={settings};const read=Storage.prototype.getItem;Storage.prototype.getItem=function(key){{const value=read.call(this,key);if(key!==\"mlSettings\"||this!==window.localStorage)return value;try{{return JSON.stringify(Object.assign(JSON.parse(value||\"{{}}\"),overrides));}}catch{{return JSON.stringify(overrides);}}}};}})();</script>"
    );
    with_head_script(bytes, &script)
}

fn with_head_script(bytes: Vec<u8>, script: &str) -> Vec<u8> {
    let Ok(text) = String::from_utf8(bytes.clone()) else { return bytes };
    let at = text.to_ascii_lowercase().find("<head").and_then(|start| text[start..].find('>').map(|end| start + end + 1));
    let mut page = text;
    page.insert_str(at.unwrap_or(0), script);
    page.into_bytes()
}

const HOME_NETWORK_SCRIPT: &str = "<script>(()=>{const found=location.pathname.match(/\\/sessions\\/([A-Za-z0-9-]+)\\//);if(found)parent.postMessage({source:\"codebot-moonlight\",type:\"viewer-network\",sessionId:found[1],home:true},\"*\");})();</script>";
const HOME_AUTO_KBPS: u32 = 80_000;
const HOME_AUTO_WIDTH: u32 = 4_096;

fn home_network_hello(text: String) -> String {
    if !text.contains("\"hello\"") {
        return text;
    }
    let Ok(Value::Object(mut hello)) = serde_json::from_str::<Value>(&text) else { return text };
    if hello.get("type").and_then(Value::as_str) != Some("hello") || hello.contains_key("bitrate") {
        return text;
    }
    hello.insert("bitrate".into(), HOME_AUTO_KBPS.into());
    hello.entry("width").or_insert_with(|| HOME_AUTO_WIDTH.into());
    Value::Object(hello).to_string()
}

fn page_policy(port: u16) -> String {
    format!(
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self' ws://127.0.0.1:{port}; img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:"
    )
}

fn text_response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: vec![
            ("content-type".into(), "text/plain; charset=utf-8".into()),
            ("cache-control".into(), "no-store".into()),
        ],
        body: body.as_bytes().to_vec(),
        accept: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message;

    const SERVER: &str = "acct:host-1";
    const PAGE: &str = "<script>const SESSION = \"/v1/remote-screen/sessions/s1\"; const ESCAPED = \"\\/v1\\/remote-screen\";</script>";

    struct FakeHost {
        requests: Mutex<Vec<(String, RequestOptions)>>,
        sent: mpsc::UnboundedSender<Payload>,
    }

    impl ViewerLink for FakeHost {
        fn request(&self, server_id: &str, path: &str, options: RequestOptions) -> BoxFuture<'static, Outcome<Response>> {
            assert_eq!(server_id, SERVER);
            lock(&self.requests).push((path.to_string(), options.clone()));
            let response = match (options.method.as_deref(), path) {
                (Some("GET"), "/v1/remote-screen/sessions/s1/viewer") => Response {
                    status: 200,
                    body: Value::Null,
                    file: Some((PAGE.as_bytes().to_vec(), "viewer".into(), "text/html; charset=utf-8".into())),
                },
                (Some("POST"), "/v1/remote-screen/sessions/s1/authorize") => {
                    Response { status: 204, body: Value::Null, file: None }
                }
                (Some("POST"), "/v1/remote-screen/sessions/s1/viewer-state") => {
                    Response { status: 200, body: json!({ "ok": true }), file: None }
                }
                _ => Response {
                    status: 401,
                    body: Value::Null,
                    file: Some((b"Remote viewer is not authorized.".to_vec(), "error".into(), "text/plain".into())),
                },
            };
            async move { Ok(response) }.boxed()
        }

        fn send(&self, server_id: &str, data: Payload) -> BoxFuture<'static, Outcome<()>> {
            assert_eq!(server_id, SERVER);
            let _ = self.sent.send(data);
            async { Ok(()) }.boxed()
        }
    }

    fn proxy() -> (ViewerProxy, Arc<FakeHost>, mpsc::UnboundedReceiver<Payload>) {
        let (sent, received) = mpsc::unbounded_channel();
        let host = Arc::new(FakeHost { requests: Mutex::new(Vec::new()), sent });
        (ViewerProxy::new(host.clone()), host, received)
    }

    async fn http(method: &'static str, url: String, body: Option<&'static str>) -> (u16, Vec<(String, String)>, String) {
        tokio::task::spawn_blocking(move || {
            let agent: ureq::Agent =
                ureq::Agent::config_builder().http_status_as_error(false).build().into();
            let mut response = match body {
                Some(body) => agent.post(&url).header("Content-Type", "application/json").send(body),
                None if method == "GET" => agent.get(&url).call(),
                None => agent.post(&url).send_empty(),
            }
            .expect("the proxy answers");
            let headers = response
                .headers()
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or_default().to_string()))
                .collect();
            let status = response.status().as_u16();
            (status, headers, response.body_mut().read_to_string().unwrap_or_default())
        })
        .await
        .expect("the request task ends")
    }

    async fn next_control(received: &mut mpsc::UnboundedReceiver<Payload>) -> DesktopControl {
        let payload = tokio::time::timeout(std::time::Duration::from_secs(5), received.recv())
            .await
            .expect("the host gets a signal")
            .expect("the link is open");
        let Payload::Text(text) = payload else { panic!("a text signal") };
        codec::decode_desktop_control(&text).expect("a desktop control")
    }

    #[test]
    fn only_input_and_paste_go_on_the_input_lane() {
        for text in [
            r#"{"type":"pointer","action":"move","x":0.5,"y":0.5}"#,
            r#"{"type":"key","action":"down","key":"a"}"#,
            r#"{"type":"text","text":"x"}"#,
            r#"{"type":"clipboard","text":"x"}"#,
            r#"{"type":"paste","text":"x"}"#,
            r#"{"type":"copy"}"#,
            r#"{"type":"cut","text":"x"}"#,
            r#"{"type":"dialog","id":"d1","accept":true}"#,
        ] {
            assert!(is_input_message(text), "{text}");
        }
        for text in [r#"{"type":"ack","sequence":3}"#, r#"{"type":"hello"}"#, "nope"] {
            assert!(!is_input_message(text), "{text}");
        }
    }

    #[tokio::test]
    async fn the_viewer_page_and_its_requests_go_to_the_host_with_the_proxy_prefix() {
        let (proxy, host, _received) = proxy();
        let url = proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/viewer").await.expect("a viewer URL");
        let prefix = url.strip_suffix("/v1/remote-screen/sessions/s1/viewer").expect("the upstream path ends the URL");
        assert!(prefix.starts_with("http://127.0.0.1:"));
        assert!(prefix.ends_with("/acct%3Ahost-1"));
        let path_prefix = &prefix[prefix.find('/').map(|at| at + 2).unwrap()..];
        let path_prefix = &path_prefix[path_prefix.find('/').unwrap()..];

        let (status, headers, page) = http("GET", url.clone(), None).await;
        assert_eq!(status, 200);
        assert!(page.contains(&format!("\"{path_prefix}/v1/remote-screen/sessions/s1\"")));
        assert!(page.contains(&format!("\"{}\\/v1\\/remote-screen\"", path_prefix.replace('/', "\\/"))));
        let header = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
        assert_eq!(header("content-type").as_deref(), Some("text/html; charset=utf-8"));
        assert!(header("content-security-policy").is_some_and(|policy| policy.contains("ws://127.0.0.1:")));

        let authorize = format!("{prefix}/v1/remote-screen/sessions/s1/authorize");
        let (status, _, _) = http("POST", authorize, Some(r#"{"grant":"g-1"}"#)).await;
        assert_eq!(status, 204);
        let state = format!("{prefix}/v1/remote-screen/sessions/s1/viewer-state");
        let (status, _, body) = http("POST", state, Some(r#"{"state":"connected"}"#)).await;
        assert_eq!((status, body.as_str()), (200, r#"{"ok":true}"#));
        let (status, _, body) = http("GET", format!("{prefix}/v1/remote-screen/sessions/s2/viewer"), None).await;
        assert_eq!((status, body.as_str()), (401, "Remote viewer is not authorized."));

        let requests = lock(&host.requests).clone();
        let (path, options) = &requests[1];
        assert_eq!(path, "/v1/remote-screen/sessions/s1/authorize");
        assert_eq!(options.body, Some(json!({ "grant": "g-1" })));
        assert_eq!(options.content_type.as_deref(), Some("application/json"));
        proxy.stop();
    }

    #[tokio::test]
    async fn the_chosen_stream_settings_go_into_each_page_of_the_computer() {
        let (proxy, host, _received) = proxy();
        let url = proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/viewer").await.expect("a viewer URL");
        let chosen = r#"{"bitrate":10000,"fps":60,"videoSize":"custom","videoSizeCustom":{"width":1280,"height":720},"x":1}"#;
        let with = format!("{url}?{STREAM_SETTINGS_PARAMETER}={}", crate::urls::encode_uri_component(chosen));
        let (status, _, page) = http("GET", with, None).await;
        assert_eq!(status, 200);
        assert!(page.starts_with("<script>(()=>{const overrides={"));
        for piece in ["\"bitrate\":10000", "\"fps\":60", "\"videoSize\":\"custom\"", "\"width\":1280", "\"height\":720"] {
            assert!(page.contains(piece), "{piece}");
        }
        assert!(!page.contains("\"x\""));
        assert_eq!(lock(&host.requests)[0].0, "/v1/remote-screen/sessions/s1/viewer");
        let (_, _, again) = http("GET", url.clone(), None).await;
        assert!(again.contains("const overrides="), "a later page of the computer keeps the settings");
        let (_, _, auto) = http("GET", format!("{url}?{STREAM_SETTINGS_PARAMETER}=auto"), None).await;
        assert!(!auto.contains("const overrides="));
        assert_eq!(take_stream_settings("/a?x=1&codebotStream=auto&y=2"), ("/a?x=1&y=2".to_owned(), Some(None)));
        assert_eq!(stream_settings(r#"{"bitrate":1,"fps":500}"#), None);
        proxy.stop();
    }

    #[tokio::test]
    async fn a_wrong_token_or_a_path_outside_the_remote_screen_is_refused() {
        let (proxy, host, _received) = proxy();
        let url = proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/viewer").await.expect("a viewer URL");
        let port_end = url[7..].find('/').unwrap() + 7;
        let origin = &url[..port_end];
        let token = &url[port_end + 1..port_end + 33];
        let other = if token.starts_with('0') { "1" } else { "0" };
        let wrong = format!("{origin}/{other}{}/acct%3Ahost-1/v1/remote-screen/sessions/s1/viewer", &token[1..]);
        assert_eq!(http("GET", wrong, None).await.0, 404);
        let outside = format!("{origin}/{token}/acct%3Ahost-1/v1/agents");
        assert_eq!(http("GET", outside, None).await.0, 404);
        assert!(lock(&host.requests).is_empty());
        proxy.stop();
    }

    #[tokio::test]
    async fn the_stream_socket_goes_over_the_desktop_channel() {
        let (proxy, _host, mut received) = proxy();
        let url = proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/stream").await.expect("a viewer URL");
        let (mut socket, _) =
            tokio_tungstenite::connect_async(url.replacen("http://", "ws://", 1)).await.expect("the socket opens");
        let DesktopControl::Open { stream_id, path } = next_control(&mut received).await else { panic!("open first") };
        assert_eq!(path, "/v1/remote-screen/sessions/s1/stream");

        socket.send(Message::text("{\"type\":\"ack\",\"sequence\":1}")).await.expect("the viewer sends");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(received.try_recv().is_err(), "nothing goes before the host opened the stream");

        let opened = codec::encode_desktop_control(&DesktopControl::Opened { stream_id: stream_id.clone() });
        proxy.on_desktop(DesktopEvent::Data(SERVER, &Payload::Text(opened)));
        let DesktopControl::Text { data, .. } = next_control(&mut received).await else { panic!("the pending text") };
        assert_eq!(data, "{\"type\":\"ack\",\"sequence\":1}");

        let frame = codec::encode_desktop_binary(&stream_id, &[0x4f, 0x42, 0x56, 0x31, 9]).unwrap();
        proxy.on_desktop(DesktopEvent::Data("another-server", &Payload::Binary(frame.clone())));
        proxy.on_desktop(DesktopEvent::Data(SERVER, &Payload::Binary(frame)));
        let message = socket.next().await.expect("a frame").expect("a frame");
        assert_eq!(message, Message::binary(vec![0x4f, 0x42, 0x56, 0x31, 9]));

        let copy = DesktopControl::Text { stream_id: stream_id.clone(), data: "{\"type\":\"clipboard\"}".into() };
        proxy.on_desktop(DesktopEvent::Data(SERVER, &Payload::Text(codec::encode_desktop_control(&copy))));
        let message = socket.next().await.expect("a text").expect("a text");
        assert_eq!(message, Message::text("{\"type\":\"clipboard\"}"));

        socket.send(Message::text("{\"type\":\"key\"}")).await.expect("the viewer sends");
        let DesktopControl::Text { data, .. } = next_control(&mut received).await else { panic!("the key") };
        assert_eq!(data, "{\"type\":\"key\"}");

        socket.close(None).await.expect("the viewer closes");
        let DesktopControl::Close { stream_id: closed, .. } = next_control(&mut received).await else {
            panic!("the host hears the close")
        };
        assert_eq!(closed, stream_id);
        proxy.stop();
    }

    #[tokio::test]
    async fn a_lost_host_and_the_stop_close_the_viewer_socket() {
        let (proxy, _host, mut received) = proxy();
        let url = proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/stream").await.expect("a viewer URL");
        let ws = url.replacen("http://", "ws://", 1);
        let (mut socket, _) = tokio_tungstenite::connect_async(ws.clone()).await.expect("the socket opens");
        let _ = next_control(&mut received).await;
        proxy.on_desktop(DesktopEvent::Disconnected(SERVER));
        let Some(Ok(Message::Close(Some(frame)))) = socket.next().await else { panic!("a close frame") };
        assert_eq!(u16::from(frame.code), 1011);

        let (mut socket, _) = tokio_tungstenite::connect_async(ws).await.expect("the socket opens");
        let _ = next_control(&mut received).await;
        let started = std::time::Instant::now();
        proxy.stop();
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
        let Some(Ok(Message::Close(Some(frame)))) = socket.next().await else { panic!("a close frame") };
        assert_eq!(u16::from(frame.code), 1001);
        assert!(proxy.viewer_url(SERVER, "/v1/remote-screen/sessions/s1/viewer").await.is_err());
    }

    #[test]
    fn tokens_are_32_hex_characters() {
        let token = random_token();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
        assert_ne!(token, random_token());
    }

    #[test]
    fn same_bytes_compares_whole_values() {
        assert!(same_bytes(b"abc", b"abc"));
        assert!(!same_bytes(b"abc", b"abd"));
        assert!(!same_bytes(b"ab", b"abc"));
    }
}
