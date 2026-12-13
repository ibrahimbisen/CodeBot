//! The browser sign-in (`company-sign-in-browser.ts`) and its page on this computer (`loopback-callback-server.ts`):
//! a listener on `127.0.0.1`, the service's sign-in page in the browser, and the redirect back with the result.
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::errors::AuthError;
use crate::js;
use crate::ports::SignInBrowser;
use crate::texts;

pub const COMPANY_SIGN_IN_PATH: &str = "/company-sign-in";
pub const COMPANY_SIGN_IN_WAIT: Duration = Duration::from_secs(10 * 60);
const FORM_BODY_LIMIT: usize = 16 * 1024;
const HEADER_LIMIT: usize = 16 * 1024;

/// `URLSearchParams` in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Params(pub Vec<(String, String)>);

impl Params {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.0.iter().any(|(key, _)| key == name)
    }

    /// `searchParams.set(name, value)`: the first entry takes the value, the others go.
    fn set(&mut self, name: &str, value: &str) {
        match self.0.iter().position(|(key, _)| key == name) {
            Some(index) => {
                self.0[index].1 = value.to_owned();
                let mut seen = 0;
                self.0.retain(|(key, _)| {
                    if key != name {
                        return true;
                    }
                    seen += 1;
                    seen == 1
                });
            }
            None => self.0.push((name.to_owned(), value.to_owned())),
        }
    }

    fn parse(query: &str) -> Self {
        Self(url::form_urlencoded::parse(query.as_bytes()).into_owned().collect())
    }
}

/// `CompanySignInBrowserError` or the failure of the start request.
#[derive(Debug, Clone, PartialEq)]
pub enum SignInFailure {
    Browser(String),
    Operation(AuthError),
}

/// `CallbackAnswer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub message: &'static str,
}

type Receive = Arc<dyn Fn(&Params) -> Answer + Send + Sync>;

/// `startLoopbackCallbackServer` with `port: {}` (a free port).
pub struct CallbackServer {
    pub port: u16,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl CallbackServer {
    pub async fn start(paths: Vec<String>, receive: Receive) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let stop = CancellationToken::new();
        let paths = Arc::new(paths);
        let token = stop.clone();
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = token.cancelled() => return,
                    accepted = listener.accept() => accepted,
                };
                let Ok((stream, _)) = accepted else { continue };
                let paths = Arc::clone(&paths);
                let receive = Arc::clone(&receive);
                let token = token.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = token.cancelled() => {}
                        _ = serve(stream, &paths, &receive) => {}
                    }
                });
            }
        });
        Ok(Self { port, stop, task })
    }

    pub async fn close(self) {
        self.stop.cancel();
        let _ = self.task.await;
    }
}

struct Head {
    method: String,
    target: String,
    host: Option<String>,
    content_type: Option<String>,
    content_length: Option<usize>,
    chunked: bool,
}

fn parse_head(text: &str) -> Option<Head> {
    let mut lines = text.split("\r\n");
    let mut request = lines.next()?.split(' ');
    let method = request.next()?.to_owned();
    let target = request.next()?.to_owned();
    let mut head = Head { method, target, host: None, content_type: None, content_length: None, chunked: false };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "host" => head.host = Some(value.to_owned()),
            "content-type" => head.content_type = Some(value.to_owned()),
            "content-length" => head.content_length = value.parse().ok(),
            "transfer-encoding" => head.chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }
    Some(head)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

/// `callbackPage(locale, message)`.
pub fn callback_page(message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>CodeBot</title></head><body style=\"font-family:system-ui;padding:2rem\"><p>{message}</p></body></html>"
    )
}

async fn send(stream: &mut TcpStream, answer: Answer, head_only: bool) {
    let page = callback_page(answer.message);
    let date = httpdate::fmt_http_date(std::time::SystemTime::now());
    let mut out = format!(
        "HTTP/1.1 {} {}\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\nDate: {date}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        answer.status,
        reason(answer.status),
        page.len()
    );
    if !head_only {
        out.push_str(&page);
    }
    let _ = stream.write_all(out.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// `isLoopbackHost(host)`: the `Host` header names this computer.
fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host.filter(|host| !host.is_empty()) else { return false };
    Url::parse(&format!("http://{host}")).is_ok_and(|url| matches!(url.host_str(), Some("127.0.0.1" | "localhost")))
}

/// `checkCallbackRequest`: the answer, or the address of a sign-in redirect.
fn check(head: &Head, paths: &[String]) -> Result<(String, Params), Answer> {
    if !is_loopback_host(head.host.as_deref()) {
        return Err(Answer { status: 403, message: texts::REDIRECT_BY_NAME });
    }
    if !matches!(head.method.as_str(), "GET" | "HEAD" | "POST") {
        return Err(Answer { status: 405, message: texts::REDIRECT_NOT_SIGN_IN });
    }
    let not_found = Answer { status: 404, message: texts::REDIRECT_NOT_SIGN_IN };
    let base = Url::parse("http://127.0.0.1").map_err(|_| not_found)?;
    let url = base.join(&head.target).map_err(|_| not_found)?;
    if !paths.iter().any(|path| path == url.path()) {
        return Err(not_found);
    }
    Ok((url.path().to_owned(), Params::parse(url.query().unwrap_or_default())))
}

async fn read_body(stream: &mut TcpStream, head: &Head, mut buffered: Vec<u8>) -> Option<Vec<u8>> {
    if head.chunked {
        let mut body = Vec::new();
        loop {
            let line_end = loop {
                if let Some(index) = buffered.windows(2).position(|pair| pair == b"\r\n") {
                    break index;
                }
                if !read_more(stream, &mut buffered).await {
                    return None;
                }
            };
            let size_text = String::from_utf8_lossy(&buffered[..line_end]).to_string();
            let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16).ok()?;
            buffered.drain(..line_end + 2);
            if size == 0 {
                return Some(body);
            }
            while buffered.len() < size + 2 {
                if !read_more(stream, &mut buffered).await {
                    return None;
                }
            }
            body.extend_from_slice(&buffered[..size]);
            if body.len() > FORM_BODY_LIMIT {
                return None;
            }
            buffered.drain(..size + 2);
        }
    }
    let length = head.content_length.unwrap_or(0);
    if length > FORM_BODY_LIMIT {
        return None;
    }
    while buffered.len() < length {
        if !read_more(stream, &mut buffered).await {
            return None;
        }
    }
    buffered.truncate(length);
    Some(buffered)
}

async fn read_more(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> bool {
    let mut chunk = [0u8; 4096];
    match stream.read(&mut chunk).await {
        Ok(0) | Err(_) => false,
        Ok(read) => {
            buffer.extend_from_slice(&chunk[..read]);
            true
        }
    }
}

async fn serve(mut stream: TcpStream, paths: &[String], receive: &Receive) {
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index;
        }
        if buffer.len() > HEADER_LIMIT || !read_more(&mut stream, &mut buffer).await {
            return;
        }
    };
    let Some(head) = parse_head(&String::from_utf8_lossy(&buffer[..head_end])) else { return };
    let rest = buffer[head_end + 4..].to_vec();
    let head_only = head.method == "HEAD";
    let (_, mut params) = match check(&head, paths) {
        Ok(checked) => checked,
        Err(answer) => return send(&mut stream, answer, head_only).await,
    };
    if head.method == "POST" {
        let form_type = head.content_type.as_deref().and_then(|value| value.split(';').next()).map(|value| value.trim().to_ascii_lowercase());
        let form = match form_type.as_deref() {
            Some("application/x-www-form-urlencoded") => read_body(&mut stream, &head, rest).await,
            _ => None,
        };
        let Some(form) = form else {
            tracing::warn!(
                target: "loopback-callback-server",
                content_type = head.content_type.as_deref(),
                "A sign-in callback was posted with a body that CodeBot cannot read."
            );
            return send(&mut stream, Answer { status: 400, message: texts::REDIRECT_NOT_SIGN_IN }, false).await;
        };
        for (name, value) in Params::parse(&String::from_utf8_lossy(&form)).0 {
            params.set(&name, &value);
        }
    }
    let answer = receive(&params);
    send(&mut stream, answer, head_only).await;
}

/// `awaitCompanySignIn(browser, cancel, start)`: the listener, the start request (`start(returnTo, clientState)` gives
/// the page), the page in the browser, then the redirect, the cancel or the 10 minute limit. The listener closes at
/// the end.
pub async fn await_company_sign_in<F, Fut>(
    browser: Option<Arc<dyn SignInBrowser>>,
    cancel: CancellationToken,
    wait: Duration,
    start: F,
) -> Result<Params, SignInFailure>
where
    F: FnOnce(String, String) -> Fut,
    Fut: Future<Output = Result<String, AuthError>>,
{
    let client_state = js::random_base64url(24);
    let (sender, mut received) = watch::channel::<Option<Params>>(None);
    let sender = Arc::new(std::sync::Mutex::new(Some(sender)));
    let expected = client_state.clone();
    let slot = Arc::clone(&sender);
    let receive: Receive = Arc::new(move |params: &Params| {
        if params.get("state") != Some(expected.as_str()) {
            return Answer { status: 400, message: texts::REDIRECT_NO_SIGN_IN };
        }
        if let Some(sender) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = sender.send(Some(params.clone()));
        }
        if params.has("error") {
            Answer { status: 400, message: texts::REDIRECT_REFUSED }
        } else {
            Answer { status: 200, message: texts::REDIRECT_SIGNED_IN }
        }
    });
    let server = CallbackServer::start(vec![COMPANY_SIGN_IN_PATH.to_owned()], receive)
        .await
        .map_err(|_| SignInFailure::Browser("listener_failed".to_owned()))?;
    let return_to = format!("http://127.0.0.1:{}{COMPANY_SIGN_IN_PATH}", server.port);
    let outcome = async {
        let page = start(return_to, client_state).await.map_err(SignInFailure::Operation)?;
        if cancel.is_cancelled() {
            return Err(SignInFailure::Browser("cancelled".to_owned()));
        }
        match browser {
            Some(browser) => browser.open(&page).await.map_err(|_| SignInFailure::Browser("browser_failed".to_owned()))?,
            None => return Err(SignInFailure::Browser("browser_failed".to_owned())),
        }
        let params = tokio::select! {
            got = received.wait_for(Option::is_some) => match got {
                Ok(params) => params.clone().unwrap_or_default(),
                Err(_) => return Err(SignInFailure::Browser("cancelled".to_owned())),
            },
            _ = cancel.cancelled() => return Err(SignInFailure::Browser("cancelled".to_owned())),
            _ = tokio::time::sleep(wait) => return Err(SignInFailure::Browser("timeout".to_owned())),
        };
        match params.get("error") {
            Some(error) if !error.is_empty() => Err(SignInFailure::Browser(error.to_owned())),
            _ => Ok(params),
        }
    }
    .await;
    server.close().await;
    drop(sender);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn raw(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn the_listener_answers_like_node() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let receive: Receive = Arc::new(move |params: &Params| {
            log.lock().unwrap().push(params.clone());
            Answer { status: 200, message: texts::REDIRECT_SIGNED_IN }
        });
        let server = CallbackServer::start(vec![COMPANY_SIGN_IN_PATH.to_owned()], receive).await.unwrap();
        let port = server.port;
        let ok = raw(port, &format!("GET /company-sign-in?code=1&state=s HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")).await;
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
        assert!(ok.contains("content-type: text/html; charset=utf-8\r\ncache-control: no-store\r\n"));
        assert!(ok.ends_with(&callback_page(texts::REDIRECT_SIGNED_IN)));
        let by_name = raw(port, "GET /company-sign-in HTTP/1.1\r\nHost: evil.example\r\n\r\n").await;
        assert!(by_name.starts_with("HTTP/1.1 403 ") && by_name.contains(texts::REDIRECT_BY_NAME));
        let other = raw(port, &format!("GET /other HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n")).await;
        assert!(other.starts_with("HTTP/1.1 404 ") && other.contains(texts::REDIRECT_NOT_SIGN_IN));
        let put = raw(port, &format!("PUT /company-sign-in HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n")).await;
        assert!(put.starts_with("HTTP/1.1 405 "));
        let body = "state=t&code=2";
        let posted = raw(
            port,
            &format!("POST /company-sign-in?state=s HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/x-www-form-urlencoded; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
        )
        .await;
        assert!(posted.starts_with("HTTP/1.1 200 "));
        let not_form = raw(port, "POST /company-sign-in HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain\r\nContent-Length: 1\r\n\r\nx").await;
        assert!(not_form.starts_with("HTTP/1.1 400 ") && not_form.contains(texts::REDIRECT_NOT_SIGN_IN));
        let head = raw(port, &format!("HEAD /company-sign-in?state=h HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")).await;
        assert!(head.starts_with("HTTP/1.1 200 ") && head.ends_with("\r\n\r\n"));
        server.close().await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], Params(vec![("code".into(), "1".into()), ("state".into(), "s".into())]));
        assert_eq!(seen[1], Params(vec![("state".into(), "t".into()), ("code".into(), "2".into())]));
        assert_eq!(seen[2].get("state"), Some("h"));
    }

    struct Follow;

    #[async_trait::async_trait]
    impl SignInBrowser for Follow {
        async fn open(&self, url: &str) -> Result<(), String> {
            let url = Url::parse(url).unwrap();
            let port = url.port().unwrap();
            let target = format!("{}?{}", url.path(), url.query().unwrap_or_default());
            tokio::spawn(async move { raw(port, &format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n")).await });
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_sign_in_returns_the_redirect() {
        let params = await_company_sign_in(Some(Arc::new(Follow)), CancellationToken::new(), COMPANY_SIGN_IN_WAIT, |return_to, state| async move {
            Ok(format!("{return_to}?state={state}&code=abc"))
        })
        .await
        .unwrap();
        assert_eq!(params.get("code"), Some("abc"));
        let refused = await_company_sign_in(Some(Arc::new(Follow)), CancellationToken::new(), COMPANY_SIGN_IN_WAIT, |return_to, state| async move {
            Ok(format!("{return_to}?state={state}&error=access_denied"))
        })
        .await;
        assert_eq!(refused, Err(SignInFailure::Browser("access_denied".into())));
        let cancel = CancellationToken::new();
        cancel.cancel();
        let cancelled = await_company_sign_in(Some(Arc::new(Follow)), cancel, COMPANY_SIGN_IN_WAIT, |_, _| async { Ok("https://x.example/".to_owned()) }).await;
        assert_eq!(cancelled, Err(SignInFailure::Browser("cancelled".into())));
        let timeout = await_company_sign_in(Some(Arc::new(Follow)), CancellationToken::new(), Duration::from_millis(50), |return_to, _| async move {
            Ok(format!("{return_to}?state=wrong"))
        })
        .await;
        assert_eq!(timeout, Err(SignInFailure::Browser("timeout".into())));
        let failed = await_company_sign_in(None, CancellationToken::new(), COMPANY_SIGN_IN_WAIT, |_, _| async { Ok("https://x.example/".to_owned()) }).await;
        assert_eq!(failed, Err(SignInFailure::Browser("browser_failed".into())));
    }
}
