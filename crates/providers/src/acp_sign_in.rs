//! The ACP sign-in and sign-out dialogue, ported from `src/backend/acp-sign-in.ts`
//! (`startAcpAuthentication`) as a state machine without I/O: the caller spawns the agent through the
//! process supervisor, writes the [`Action::Send`] lines to its stdin, feeds each stdout line to
//! [`SignInFlow::on_line`], and reports exit, timeout and the opener page text.
//! Conformance: `tests/acp_sign_in.rs` against `tests/fixtures/acp-sign-in.cases.json`
//! (recorded from the TS code with a scripted agent, `tests/ts/record-acp-sign-in.ts`).
//!
//! Not here: spawning, the private temp folder, the `open`/`xdg-open` shim folder that catches the
//! sign-in page, secret registration for the log redactor, and the Windows remote Google refusal
//! (`error.provider.antigravityRemoteWindowsSignIn`) which the caller decides before it starts.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::acp_config::{is_js_space, js_trim};

/// Sign-in pages the agent may ask the user's browser to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInPageSite {
    Google,
    Devin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
    Mac,
}

/// What the caller asked for.
#[derive(Debug, Clone)]
pub struct SignInOptions {
    pub method_id: String,
    /// Sign out first, then sign in.
    pub logout: bool,
    pub logout_only: bool,
    /// Vendor sign-out method (`_vendor/signOut`) used instead of `logout`.
    pub sign_out_method: Option<String>,
    /// The agent signs in through a link the app shows (`_meta.action` start/complete).
    pub delegated: bool,
    pub open_sign_in_page: Option<SignInPageSite>,
    pub platform: Platform,
}

/// Something the caller must do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Write this JSON-RPC message (with `"jsonrpc":"2.0"`) to the agent.
    Send(Value),
    /// The dialogue ended: `Ok` signed in or out, `Err` the message to show.
    Settle(Result<(), String>),
    /// The agent signed out (`onLoggedOut`).
    LoggedOut,
    /// A delegated sign-in link for the user (`onSignInUrl`).
    SignInUrl(String),
    /// Open this page in the user's browser.
    OpenPage(String),
}

/// English texts of the TS `sourceText` keys used here.
pub mod text {
    pub const NO_START: &str = "The provider did not start, so the sign-in could not begin. Try again, or restart CodeBot.";
    pub const TIMED_OUT: &str = "The sign-in timed out.";
    pub const STOPPED: &str = "The sign-in stopped before it was complete.";
    pub const NO_BROWSER_USE_CODE: &str = "This computer has no browser for the Google sign-in. Choose Log in with code, open the link on any device, then paste the code.";
    pub const BROWSER_UNAVAILABLE: &str = "Gemini could not open the sign-in page. Install a browser and xdg-utils, then connect from a desktop session on this host. A server with no desktop cannot complete this sign-in.";
    pub const BROWSER_OPEN_FAILED: &str = "Gemini could not open the sign-in page in your browser. Check your default browser, then connect again.";
    pub const FAILED: &str = "The sign-in did not complete.";
    pub const FAILED_REASON: &str = "The sign-in did not complete: {reason}";
    pub const NETWORK: &str = "The sign-in could not reach the provider's server. Check the network connection and the DNS settings of the computer that runs CodeBot, then try again.";
    pub const SIGN_OUT_FAILED: &str = "The sign-out did not complete.";
    pub const SIGN_OUT_FAILED_REASON: &str = "The sign-out did not complete: {reason}";
    pub const METHOD_MISSING: &str = "This provider does not offer this sign-in on this computer. Update the provider, then try again.";
    pub const CODE_LOGIN_NO_LINK: &str = "The provider did not show a sign-in link. Try again.";
}

const NO_BROWSER_MARKER: &str = "No browser is available here";
const REASON_LIMIT: usize = 200;

fn network_failure() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| {
        Regex::new(r"(?i)\blookup [\w-]+(?:\.[\w-]+)+\.? on \S+: |\bdial (?:tcp|udp)[46]?\b|\bconnect: (?:connection refused|connection timed out|network is unreachable|no route to host)\b|\bi/o timeout\b|\bno such host\b|\bserver misbehaving\b|\berror sending request for url\b|\bdns error\b|\btcp connect error\b|\bgetaddrinfo\b|\bfetch failed\b|\b(?:ENOTFOUND|EAI_AGAIN|ECONNREFUSED|ECONNRESET|ETIMEDOUT|ENETUNREACH|EHOSTUNREACH)\b")
            .expect("regex")
    })
}

/// `signInReason`: the server's words, whitespace collapsed, redacted, at most 200 characters.
pub fn sign_in_reason(text: Option<&str>, redact: &dyn Fn(&str) -> String) -> Option<String> {
    let collapsed = js_trim(text.unwrap_or("")).split(is_js_space).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    let reason = redact(&collapsed);
    if reason.is_empty() {
        return None;
    }
    let chars: Vec<char> = reason.chars().collect();
    Some(if chars.len() > REASON_LIMIT {
        let mut cut: String = chars[..REASON_LIMIT - 1].iter().collect();
        cut.push('…');
        cut
    } else {
        reason
    })
}

fn server_text(error: &Value) -> Option<String> {
    if !error.is_object() {
        return None;
    }
    let details = error.get("data").filter(|d| d.is_object()).and_then(|d| d.get("details"));
    let text = match details.and_then(Value::as_str) {
        Some(d) => Some(d),
        None => error.get("message").and_then(Value::as_str),
    };
    text.map(str::to_string)
}

fn page_allowed(site: SignInPageSite, url: &Url) -> bool {
    match site {
        SignInPageSite::Google => {
            url.origin().ascii_serialization() == "https://accounts.google.com"
                && matches!(url.path(), "/o/oauth2/auth" | "/o/oauth2/v2/auth")
        }
        SignInPageSite::Devin => url.origin().ascii_serialization() == "https://app.devin.ai",
    }
}

fn page_link(site: SignInPageSite, url: &Url) -> String {
    match site {
        SignInPageSite::Devin => url.to_string(),
        SignInPageSite::Google => {
            let prompt = url.query_pairs().find(|(k, _)| k == "prompt").map(|(_, v)| v.into_owned()).unwrap_or_default();
            let prompts: Vec<&str> = prompt.split(' ').filter(|p| !p.is_empty()).collect();
            if prompts.contains(&"select_account") || prompts.contains(&"none") {
                return url.to_string();
            }
            let mut joined = prompts.join(" ");
            if !joined.is_empty() {
                joined.push(' ');
            }
            joined.push_str("select_account");
            // searchParams.set: replace the first `prompt`, drop later ones, keep the order.
            let mut pairs: Vec<(String, String)> = Vec::new();
            let mut set = false;
            for (k, v) in url.query_pairs() {
                if k == "prompt" {
                    if !set {
                        pairs.push((k.into_owned(), joined.clone()));
                        set = true;
                    }
                } else {
                    pairs.push((k.into_owned(), v.into_owned()));
                }
            }
            if !set {
                pairs.push(("prompt".into(), joined));
            }
            let mut page = url.clone();
            page.query_pairs_mut().clear().extend_pairs(pairs);
            page.to_string()
        }
    }
}

/// The state of one sign-in dialogue.
pub struct SignInFlow {
    options: SignInOptions,
    redact: Box<dyn Fn(&str) -> String + Send>,
    settled: bool,
    started: bool,
    opened: bool,
}

impl SignInFlow {
    /// Start the dialogue: the first action is the `initialize` request.
    pub fn new(options: SignInOptions, redact: Box<dyn Fn(&str) -> String + Send>) -> (Self, Vec<Action>) {
        let mut capabilities = json!({"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false});
        if options.delegated {
            capabilities["_meta"] = json!({ options.method_id.clone(): true });
        }
        let first = json!({
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": capabilities,
                "clientInfo": {"name": "codebot", "title": "CodeBot", "version": "0.1.0"},
            },
        });
        (Self { options, redact, settled: false, started: false, opened: false }, vec![Action::Send(first)])
    }

    pub fn is_settled(&self) -> bool {
        self.settled
    }

    fn settle(&mut self, result: Result<(), String>) -> Vec<Action> {
        if self.settled {
            return Vec::new();
        }
        self.settled = true;
        vec![Action::Settle(result)]
    }

    fn sign_in_failed(&mut self, message: &str) -> Vec<Action> {
        let shown = if self.options.logout_only { text::SIGN_OUT_FAILED } else { message };
        self.settle(Err(shown.to_string()))
    }

    fn authenticate(&self) -> Action {
        let mut params = json!({"methodId": self.options.method_id});
        if self.options.delegated {
            params["_meta"] = json!({"action": "start"});
        }
        Action::Send(json!({"id": 2, "method": "authenticate", "params": params}))
    }

    /// The agent did not answer `initialize` in time (`started` false) or later.
    pub fn on_timeout(&mut self) -> Vec<Action> {
        let message = if self.started { text::TIMED_OUT } else { text::NO_START };
        self.sign_in_failed(message)
    }

    /// The agent process ended.
    pub fn on_exit(&mut self) -> Vec<Action> {
        self.sign_in_failed(text::STOPPED)
    }

    fn browser_failed(&mut self) -> Vec<Action> {
        let message = match (self.options.open_sign_in_page, self.options.platform) {
            (Some(SignInPageSite::Devin), _) => text::FAILED,
            (_, Platform::Linux) => text::BROWSER_UNAVAILABLE,
            _ => text::BROWSER_OPEN_FAILED,
        };
        self.sign_in_failed(message)
    }

    /// The text of the file the `open` shim wrote (the sign-in page). Waits for a full line.
    pub fn on_page_text(&mut self, page_text: &str) -> Vec<Action> {
        let Some(site) = self.options.open_sign_in_page else { return Vec::new() };
        if self.settled || self.opened {
            return Vec::new();
        }
        let Some(end) = page_text.find('\n') else { return Vec::new() };
        let url = Url::parse(js_trim(&page_text[..end])).ok();
        let Some(url) = url.filter(|u| page_allowed(site, u) && u.username().is_empty() && u.password().is_none()) else {
            return self.browser_failed();
        };
        self.opened = true;
        let page = page_link(site, &url);
        // `registerSecretValue(url.toString())`, `registerSecretValue(page)`: the sign-in links carry one-time codes.
        codebot_runtime::redaction::register_secret_value(url.as_str(), false);
        codebot_runtime::redaction::register_secret_value(&page, false);
        vec![Action::OpenPage(page)]
    }

    /// One line the agent wrote to stdout.
    pub fn on_line(&mut self, line: &str) -> Vec<Action> {
        if self.settled {
            return Vec::new();
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else { return Vec::new() };
        if !message.is_object() {
            return Vec::new();
        }
        let id = message.get("id");
        if message.get("method").is_some_and(Value::is_string) && id.is_some() {
            return vec![Action::Send(json!({"id": id, "error": {"code": -32601, "message": "Method not found"}}))];
        }
        let numeric_id = id.and_then(Value::as_i64);
        if let (Some(error), Some(n)) = (message.get("error"), numeric_id)
            && (1..=4).contains(&n)
        {
            return self.on_error(error);
        }
        match numeric_id {
            Some(1) => self.on_initialized(&message),
            Some(3) => {
                let mut actions = vec![Action::LoggedOut];
                if self.options.logout_only {
                    actions.extend(self.settle(Ok(())));
                } else {
                    actions.push(self.authenticate());
                }
                actions
            }
            Some(2) if self.options.delegated => self.on_delegated_link(&message),
            Some(4) if self.options.delegated => {
                if self.delegated_result(&message).and_then(|m| m.get("status")).and_then(Value::as_str) == Some("completed") {
                    self.settle(Ok(()))
                } else {
                    self.sign_in_failed(text::FAILED)
                }
            }
            Some(2) => self.settle(Ok(())),
            _ => Vec::new(),
        }
    }

    fn on_error(&mut self, error: &Value) -> Vec<Action> {
        let server = server_text(error);
        let reason = sign_in_reason(server.as_deref(), &*self.redact);
        if self.options.logout_only
            && let Some(reason) = &reason
        {
            return self.settle(Err(text::SIGN_OUT_FAILED_REASON.replace("{reason}", reason)));
        }
        if !self.options.logout_only && server.as_deref().is_some_and(|t| t.contains(NO_BROWSER_MARKER)) {
            return self.sign_in_failed(text::NO_BROWSER_USE_CODE);
        }
        if !self.options.logout_only && server.as_deref().is_some_and(|t| !t.is_empty() && network_failure().is_match(t)) {
            return self.sign_in_failed(text::NETWORK);
        }
        match reason {
            Some(reason) => self.sign_in_failed(&text::FAILED_REASON.replace("{reason}", &reason)),
            None => self.sign_in_failed(text::FAILED),
        }
    }

    fn on_initialized(&mut self, message: &Value) -> Vec<Action> {
        self.started = true;
        let result = message.get("result").filter(|r| r.is_object());
        if !self.options.logout_only
            && let Some(methods) = result.and_then(|r| r.get("authMethods")).and_then(Value::as_array)
            && !methods.iter().any(|m| m.get("id").and_then(Value::as_str) == Some(self.options.method_id.as_str()))
        {
            return self.sign_in_failed(text::METHOD_MISSING);
        }
        let can_log_out = result
            .and_then(|r| r.get("agentCapabilities"))
            .and_then(|c| c.get("auth"))
            .and_then(|a| a.get("logout"))
            .is_some_and(Value::is_object);
        if self.options.logout_only && let Some(method) = &self.options.sign_out_method {
            vec![Action::Send(json!({"id": 3, "method": method, "params": {}}))]
        } else if self.options.logout_only && !can_log_out {
            self.sign_in_failed(text::SIGN_OUT_FAILED)
        } else if (self.options.logout || self.options.logout_only) && can_log_out {
            vec![Action::Send(json!({"id": 3, "method": "logout", "params": {}}))]
        } else {
            vec![self.authenticate()]
        }
    }

    fn delegated_result<'a>(&self, message: &'a Value) -> Option<&'a Value> {
        message
            .get("result")
            .and_then(|r| r.get("_meta"))
            .and_then(|m| m.get(&self.options.method_id))
            .filter(|m| m.is_object())
    }

    fn on_delegated_link(&mut self, message: &Value) -> Vec<Action> {
        let attempt = self.delegated_result(message);
        let page = attempt.and_then(|a| a.get("signInUrl")).and_then(Value::as_str).and_then(|u| Url::parse(u).ok());
        let attempt_id = attempt.and_then(|a| a.get("attemptId")).and_then(Value::as_str);
        match (page, attempt_id) {
            (Some(page), Some(attempt_id)) if page.scheme() == "https" && page.username().is_empty() && page.password().is_none() => {
                codebot_runtime::redaction::register_secret_value(page.as_str(), false);
                codebot_runtime::redaction::register_secret_value(attempt_id, false);
                vec![
                    Action::SignInUrl(page.to_string()),
                    Action::Send(json!({
                        "id": 4,
                        "method": "authenticate",
                        "params": {"methodId": self.options.method_id, "_meta": {"action": "complete", "attemptId": attempt_id}},
                    })),
                ]
            }
            _ => self.sign_in_failed(text::CODE_LOGIN_NO_LINK),
        }
    }
}
