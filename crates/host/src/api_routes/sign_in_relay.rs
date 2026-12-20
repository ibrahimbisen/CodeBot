//! The sign-in relay: `SignInRelayHost` (`src/main/sign-in-relay-host.ts`) and the routes of `routeSignInRelay`
//! (`route-sign-in-relay.ts`): the account starts (`provider-account-relay-v2`, `provider-account-relay-v1`) and the
//! routes of `sign-in-relay-v1` (the MCP, provider and link starts, status, complete, cancel) and the MCP start of
//! `sign-in-relay-deep-link-v1`, whose sign-in may retry with the `codebot://mcp-auth` link of the member's device.
//!
//! The sign-in runs on the host, but its page opens on the device of the member: the host keeps the page
//! ([`HostSignInPages::start_relay`]), the client opens it and catches the answer on its own loopback address, then
//! sends the query back here. The host gives it to its own loopback listener ([`RelayReplay`]), or, for an MCP sign-in,
//! to the MCP gateway (`receiveMcpGrant`). A link start relays a sign-in page that an agent printed in its chat in the
//! last hour. A flow belongs to the member that started it and ends after 10 minutes. No page address, code or query
//! is logged.
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::admin_tools::{TeamMcpOwners, require_mcp_access, require_remote_mcp};
use super::agent_view::require_admin;
use super::app_calls::TeamAppCalls;
use super::browser::TeamBrowser;
use super::host_sign_in::{HostSignInPages, TeamHostSignIns};
use super::provider_accounts::{MESSAGE_LIMIT, TeamProviderAccounts, limited, optional_account, require_room};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `SIGN_IN_RELAY_CAPABILITY`.
pub const SIGN_IN_RELAY_CAPABILITY: &str = "sign-in-relay-v1";
/// `SIGN_IN_RELAY_DEEP_LINK_CAPABILITY`.
pub const SIGN_IN_RELAY_DEEP_LINK_CAPABILITY: &str = "sign-in-relay-deep-link-v1";
pub const PROVIDER_ACCOUNT_RELAY_CAPABILITY: &str = "provider-account-relay-v1";
pub const PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY: &str = "provider-account-relay-v2";
/// `PROVIDER_ACCOUNT_RELAY_PROVIDERS`.
pub const PROVIDER_ACCOUNT_RELAY_PROVIDERS: [&str; 2] = ["codex", "claude"];
/// `PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS`.
pub const PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS: [&str; 3] = ["codex", "claude", "antigravity"];
/// `SIGN_IN_RELAY_PROVIDERS`.
pub const SIGN_IN_RELAY_PROVIDERS: [&str; 4] = ["codex", "claude", "antigravity", "muse"];
/// The app channel of `searchConversationMessages` (`printedLink`).
const SEARCH_CHANNEL: &str = "agent:search-conversation-messages";
const MCP_LIST_CHANNEL: &str = "servers:mcp:list";

const ACCOUNT_START: &str = "/v1/admin/sign-in-relay/provider-account/start";
const ACCOUNT_START_V2: &str = "/v1/admin/sign-in-relay/provider-account/v2/start";
const MCP_START: &str = "/v1/admin/sign-in-relay/mcp/start";
/// `SIGN_IN_RELAY_DEEP_LINK_ROUTES.mcpStart`.
const MCP_DEEP_LINK_START: &str = "/v1/admin/sign-in-relay/mcp/start-deep-link";
/// `MCP_OAUTH_REDIRECT_URL` (`deep-link-router.ts`): the link that the member's device receives.
const MCP_OAUTH_REDIRECT_URL: &str = "codebot://mcp-auth";
const PROVIDER_START: &str = "/v1/admin/sign-in-relay/provider/start";
const LINK_START: &str = "/v1/admin/sign-in-relay/link/start";
const STATUS: &str = "/v1/admin/sign-in-relay/status";
const COMPLETE: &str = "/v1/admin/sign-in-relay/complete";
const CANCEL: &str = "/v1/admin/sign-in-relay/cancel";

/// `SIGN_IN_RELAY_TTL_MS`.
const TTL_MS: i64 = 10 * 60_000;
/// `FLOW_LIMIT`.
const FLOW_LIMIT: usize = 16;
const QUERY_LIMIT: usize = 8_192;
/// `PRINTED_LINK_AGE_MS`.
const PRINTED_LINK_AGE_MS: i64 = 60 * 60_000;
const PRINTED_LINK_SEARCH_LIMIT: u32 = 20;

/// What the relay needs from the app: the loopback address of a page and the replay of an answer.
pub trait RelayReplay: Send + Sync {
    /// `loopbackCallback(pageUrl)`: `(port, path, state)`.
    fn loopback_callback(&self, page_url: &str) -> Option<(u16, String, Option<String>)>;
    /// `replaySignInCallback(query, pageUrl)`.
    fn replay(&self, query: String, page_url: String) -> BoxFuture<'static, bool>;
}

/// `RelayTarget`: what a flow signs in.
enum Target {
    /// `startProviderAccount`.
    Account { provider: String, accounts: Arc<dyn TeamProviderAccounts> },
    /// `startProvider`.
    Provider { provider: String, sign_ins: Arc<dyn TeamHostSignIns> },
    /// `startMcp`: the answer goes to the MCP gateway, not to a loopback listener.
    Mcp { url: String, sign_ins: Arc<dyn TeamHostSignIns> },
    /// `startLink`: a page that an agent printed; its result is kept here.
    Link { url: String, result: Option<Value> },
}

struct Flow {
    id: String,
    member_id: String,
    expires_at: i64,
    /// `target.key`.
    key: String,
    completed: bool,
    /// The pages and the key of the sign-in (`None` for a link).
    pages: Option<(Arc<HostSignInPages>, String)>,
    /// The result when the sign-in is no longer known.
    ended: Value,
    target: Target,
}

/// `SignInRelayHost`.
#[derive(Default)]
pub struct SignInRelayHost {
    flows: Mutex<Vec<Flow>>,
    account_pages: OnceLock<Arc<HostSignInPages>>,
    provider_pages: OnceLock<Arc<HostSignInPages>>,
    mcp_pages: OnceLock<Arc<HostSignInPages>>,
    sign_ins: OnceLock<Arc<dyn TeamHostSignIns>>,
    browser: OnceLock<Arc<dyn TeamBrowser>>,
    replay: OnceLock<Arc<dyn RelayReplay>>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as i64)
}

fn flow_id() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 16];
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        return uuid::Uuid::new_v4().simple().to_string();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unknown() -> HttpError {
    HttpError::new(404, text("error.team.signInRelayUnknown"))
}

fn unsupported() -> HttpError {
    HttpError::new(400, text("error.team.signInRelayUnsupported"))
}

fn query_value(query: &[(String, String)], name: &str) -> Option<String> {
    query.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()).filter(|value| !value.is_empty())
}

fn page_state(page_url: &str) -> Option<String> {
    let page = url::Url::parse(page_url).ok()?;
    page.query_pairs().find(|(key, _)| key == "state").map(|(_, value)| value.into_owned())
}

/// The `McpTestResult` of a finished MCP sign-in run (`resultOf(exit)`).
fn mcp_result(result: Result<Value, ServiceFailure>) -> Value {
    match result {
        Ok(result) => json!({
            "toolCount": result.get("toolCount").and_then(Value::as_u64).unwrap_or(0),
            "error": result.get("error").and_then(Value::as_str).map(|error| limited(error, MESSAGE_LIMIT)),
        }),
        Err(failure) => json!({ "toolCount": 0, "error": limited(&failure.into_http().message, MESSAGE_LIMIT) }),
    }
}

fn error_result(error: &str) -> Value {
    json!({ "toolCount": 0, "error": error })
}

impl SignInRelayHost {
    fn flows(&self) -> std::sync::MutexGuard<'_, Vec<Flow>> {
        self.flows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pages of the account sign-ins (shared with `provider-accounts-v1`).
    pub(crate) fn set_pages(&self, pages: Arc<HostSignInPages>) {
        let _ = self.account_pages.set(pages);
    }

    /// The provider and MCP sign-ins of the host and their pages (shared with `provider-host-sign-in-v1` and
    /// `mcp-sign-in-v1`).
    pub(crate) fn set_host_sign_ins(
        &self,
        sign_ins: Arc<dyn TeamHostSignIns>,
        provider_pages: Arc<HostSignInPages>,
        mcp_pages: Arc<HostSignInPages>,
    ) {
        let _ = self.sign_ins.set(sign_ins);
        let _ = self.provider_pages.set(provider_pages);
        let _ = self.mcp_pages.set(mcp_pages);
    }

    pub(crate) fn set_browser(&self, browser: Arc<dyn TeamBrowser>) {
        let _ = self.browser.set(browser);
    }

    /// The app's replay of the answers.
    pub fn set_replay(&self, replay: Arc<dyn RelayReplay>) {
        let _ = self.replay.set(replay);
    }

    /// True when the account relay works here (the app gave the replay and the account pages).
    pub fn served(&self) -> bool {
        self.replay.get().is_some() && self.account_pages.get().is_some()
    }

    /// True when the MCP, provider and link starts of `sign-in-relay-v1` work here too.
    pub fn serves_all(&self) -> bool {
        self.served() && self.sign_ins.get().is_some() && self.provider_pages.get().is_some() && self.mcp_pages.get().is_some()
    }

    /// The `{ pageUrl, result }` of a flow; `result` is an `McpTestResult` or `None` while the sign-in runs.
    fn target_status(flow: &Flow) -> (Option<String>, Option<Value>) {
        if let Target::Link { url, result } = &flow.target {
            return (Some(url.clone()), result.clone());
        }
        let Some((pages, key)) = &flow.pages else { return (None, Some(flow.ended.clone())) };
        let result = match pages.result_of(key) {
            None => Some(flow.ended.clone()),
            Some(result) => result.map(|result| {
                json!({
                    "toolCount": result.get("toolCount").and_then(Value::as_u64).unwrap_or(0),
                    "error": result.get("error").cloned().unwrap_or(Value::Null),
                })
            }),
        };
        (pages.page_url(key), result)
    }

    /// `view(flow)`: `{ authorizeUrl, callback, result }`.
    fn view(&self, flow: &Flow) -> Value {
        let (page, result) = Self::target_status(flow);
        let callback = page
            .as_deref()
            .and_then(|page| self.replay.get()?.loopback_callback(page))
            .map_or(Value::Null, |(port, path, state)| json!({ "port": port, "path": path, "state": state }));
        json!({ "authorizeUrl": page, "callback": callback, "result": result.unwrap_or(Value::Null) })
    }

    /// `target.cancel()`: the sign-in stops.
    fn cancel_target(&self, flow: &mut Flow) {
        if let Some((pages, key)) = &flow.pages {
            pages.interrupt(key, flow.ended.clone(), self.browser.get());
        }
        match &mut flow.target {
            Target::Account { provider, accounts } => {
                let (accounts, provider) = (Arc::clone(accounts), provider.clone());
                tokio::spawn(async move {
                    if accounts.cancel_sign_in(&provider).await.is_err() {
                        tracing::warn!("A relayed sign-in did not stop.");
                    }
                });
            }
            Target::Provider { provider, sign_ins } => {
                let (sign_ins, provider) = (Arc::clone(sign_ins), provider.clone());
                tokio::spawn(async move {
                    if sign_ins.cancel_provider_sign_in(&provider).await.is_err() {
                        tracing::warn!("A relayed sign-in did not stop.");
                    }
                });
            }
            Target::Mcp { url, sign_ins } => {
                tokio::spawn(sign_ins.cancel_mcp_sign_in(url));
            }
            Target::Link { result, .. } => {
                result.get_or_insert_with(|| error_result(&text("error.mcp.relayEnded")));
            }
        }
    }

    fn running(flow: &Flow) -> bool {
        Self::target_status(flow).1.is_none()
    }

    /// `#expire()`.
    fn expire(&self) {
        let now = now_ms();
        let ended: Vec<Flow> = {
            let mut flows = self.flows();
            let (ended, kept) = std::mem::take(&mut *flows).into_iter().partition(|flow| flow.expires_at <= now);
            *flows = kept;
            ended
        };
        for mut flow in ended {
            if Self::running(&flow) {
                self.cancel_target(&mut flow);
            }
        }
    }

    /// `#open(memberId, target)`: `{ flowId, expiresAt }`.
    fn open(&self, member_id: &str, key: String, keeps_earlier: bool, pages: Option<(Arc<HostSignInPages>, String)>, ended: Value, target: Target) -> Value {
        self.expire();
        let id = flow_id();
        let expires_at = now_ms() + TTL_MS;
        let dropped: Vec<Flow> = {
            let mut flows = self.flows();
            if !keeps_earlier {
                flows.retain(|flow| flow.key != key);
            }
            let mut dropped = Vec::new();
            while flows.len() >= FLOW_LIMIT {
                dropped.push(flows.remove(0));
            }
            flows.push(Flow { id: id.clone(), member_id: member_id.to_owned(), expires_at, key, completed: false, pages, ended, target });
            dropped
        };
        for mut flow in dropped {
            self.cancel_target(&mut flow);
        }
        json!({ "flowId": id, "expiresAt": expires_at })
    }

    /// `startProviderAccount(memberId, provider, accountId)`: `{ flowId, expiresAt }`.
    pub fn start_account(
        &self,
        member_id: &str,
        provider: &str,
        account_id: Option<String>,
        accounts: &Arc<dyn TeamProviderAccounts>,
    ) -> Result<Value, HttpError> {
        let Some(pages) = self.account_pages.get().filter(|_| self.served()) else { return Err(unsupported()) };
        let page_key = format!("provider-account:{provider}");
        let port = Arc::clone(accounts);
        let target = provider.to_owned();
        pages.start_relay(page_key.clone(), self.browser.get().cloned(), move |open| {
            Box::pin(async move {
                match port.sign_in(&target, account_id.as_deref(), open).await {
                    Ok(()) => json!({ "error": null }),
                    Err(error) => json!({ "error": limited(&error, MESSAGE_LIMIT) }),
                }
            })
        });
        let ended = error_result(&accounts.ended_text(provider));
        let target = Target::Account { provider: provider.to_owned(), accounts: Arc::clone(accounts) };
        Ok(self.open(member_id, format!("account\n{provider}"), false, Some((Arc::clone(pages), page_key)), ended, target))
    }

    /// `startProvider(memberId, provider)`: the provider's own sign-in on the host, with its page on the member's
    /// device.
    pub fn start_provider(&self, member_id: &str, provider: &str) -> Result<Value, HttpError> {
        let (Some(sign_ins), Some(pages)) = (self.sign_ins.get().filter(|_| self.serves_all()), self.provider_pages.get()) else {
            return Err(unsupported());
        };
        if !sign_ins.is_provider(provider) {
            return Err(unsupported());
        }
        let page_key = format!("provider:{provider}");
        let port = Arc::clone(sign_ins);
        let target = provider.to_owned();
        pages.start_relay(page_key.clone(), self.browser.get().cloned(), move |open| {
            Box::pin(async move {
                match port.provider_sign_in(&target, open).await {
                    Ok(()) => json!({ "error": null }),
                    Err(error) => json!({ "error": limited(&error, MESSAGE_LIMIT) }),
                }
            })
        });
        let ended = error_result(&limited(&sign_ins.ended_text(provider), MESSAGE_LIMIT));
        let target = Target::Provider { provider: provider.to_owned(), sign_ins: Arc::clone(sign_ins) };
        Ok(self.open(member_id, format!("provider\n{provider}"), false, Some((Arc::clone(pages), page_key)), ended, target))
    }

    /// `startMcp(memberId, input, deepLinkRedirectUrl)`: the MCP sign-in of `url` on the host; `page_key` is its
    /// sign-in key.
    pub async fn start_mcp(
        &self,
        member_id: &str,
        input: Value,
        url: String,
        page_key: String,
        deep_link: Option<String>,
    ) -> Result<Value, HttpError> {
        let (Some(sign_ins), Some(pages)) = (self.sign_ins.get().filter(|_| self.serves_all()), self.mcp_pages.get()) else {
            return Err(unsupported());
        };
        if pages.running(&page_key) {
            sign_ins.cancel_mcp_sign_in(&url).await;
        }
        let port = Arc::clone(sign_ins);
        pages.start_relay(page_key.clone(), self.browser.get().cloned(), move |open| {
            Box::pin(async move { mcp_result(port.mcp_sign_in(input, open, deep_link).await) })
        });
        let ended = error_result(&text("error.backend.mcpSignInAbandonedGeneric"));
        let target = Target::Mcp { url: url.clone(), sign_ins: Arc::clone(sign_ins) };
        Ok(self.open(member_id, format!("mcp\n{url}"), true, Some((Arc::clone(pages), page_key)), ended, target))
    }

    /// `relayableSignInLink(address)`: an `https` page with a `state` whose `redirect_uri` is a loopback address.
    fn relayable_link(&self, address: &str) -> bool {
        let Ok(page) = url::Url::parse(address) else { return false };
        page.scheme() == "https"
            && page.query_pairs().any(|(key, value)| key == "state" && !value.is_empty())
            && self.replay.get().is_some_and(|replay| replay.loopback_callback(page.as_str()).is_some())
    }

    /// `startLink(memberId, agentId, url)`: `printed` is `printedLink(agentId, url)`.
    pub fn start_link(&self, member_id: &str, url: &str, printed: bool) -> Result<Value, HttpError> {
        if !self.serves_all() {
            return Err(unsupported());
        }
        if !printed || !self.relayable_link(url) {
            return Err(HttpError::new(404, text("error.team.signInRelayLinkUnknown")));
        }
        let ended = error_result(&text("error.mcp.relayEnded"));
        let target = Target::Link { url: url.to_owned(), result: None };
        Ok(self.open(member_id, format!("link\n{url}"), false, None, ended, target))
    }

    /// `#flow(memberId, flowId)`: runs `read` on the flow.
    fn with_flow<T>(&self, member_id: &str, flow_id: &str, read: impl FnOnce(&mut Flow) -> T) -> Result<T, HttpError> {
        self.expire();
        let mut flows = self.flows();
        let flow = flows.iter_mut().find(|flow| flow.id == flow_id && flow.member_id == member_id).ok_or_else(unknown)?;
        Ok(read(flow))
    }

    /// `status(memberId, flowId)`.
    pub fn status(&self, member_id: &str, flow_id: &str) -> Result<Value, HttpError> {
        self.with_flow(member_id, flow_id, |flow| self.view(flow))
    }

    /// `complete(memberId, flowId, query)`.
    pub async fn complete(&self, member_id: &str, flow_id: &str, query: &str) -> Result<Value, HttpError> {
        let mismatch = || HttpError::new(400, text("error.team.signInRelayMismatch"));
        let params: Vec<(String, String)> =
            url::form_urlencoded::parse(query.trim_start_matches('?').as_bytes()).into_owned().collect();
        enum Next {
            Answer(Value),
            Replay { page: String, refused: bool, mcp: Option<Arc<dyn TeamHostSignIns>>, link: bool },
        }
        let next = self.with_flow(member_id, flow_id, |flow| {
            if flow.completed {
                return Err(HttpError::new(409, text("error.team.signInRelayUsed")));
            }
            let current = self.view(flow);
            if !current["result"].is_null() {
                return Ok(Next::Answer(current));
            }
            let page = current["authorizeUrl"].as_str().map(str::to_owned).ok_or_else(mismatch)?;
            let state = page_state(&page).ok_or_else(mismatch)?;
            if query_value(&params, "state").as_ref() != Some(&state) {
                return Err(mismatch());
            }
            flow.completed = true;
            let mcp = match &flow.target {
                Target::Mcp { sign_ins, .. } => Some(Arc::clone(sign_ins)),
                _ => None,
            };
            let link = matches!(flow.target, Target::Link { .. });
            Ok(Next::Replay { page, refused: params.iter().any(|(key, _)| key == "error"), mcp, link })
        })??;
        let (page, refused, mcp, link) = match next {
            Next::Answer(answer) => return Ok(answer),
            Next::Replay { page, refused, mcp, link } => (page, refused, mcp, link),
        };
        let state = query_value(&params, "state").unwrap_or_default();
        if refused {
            match &mcp {
                Some(sign_ins) => {
                    sign_ins.mcp_refusal(&state).await;
                }
                None => {
                    if let Some(replay) = self.replay.get() {
                        replay.replay(query.to_owned(), page).await;
                    }
                }
            }
            return self.with_flow(member_id, flow_id, |flow| {
                if Self::running(flow) {
                    self.cancel_target(flow);
                }
                self.view(flow)
            });
        }
        let delivered = match &mcp {
            Some(sign_ins) => match query_value(&params, "code") {
                Some(code) => sign_ins.mcp_grant(&state, &code).await,
                None => false,
            },
            None => match self.replay.get() {
                Some(replay) => replay.replay(query.to_owned(), page).await,
                None => false,
            },
        };
        if !delivered {
            return Err(mismatch());
        }
        self.with_flow(member_id, flow_id, |flow| {
            if link
                && let Target::Link { result, .. } = &mut flow.target
            {
                *result = Some(error_result_null());
            }
            self.view(flow)
        })
    }

    /// `cancel(memberId, flowId)`.
    pub fn cancel(&self, member_id: &str, flow_id: &str) -> Result<(), HttpError> {
        self.with_flow(member_id, flow_id, |_| ())?;
        let flow = {
            let mut flows = self.flows();
            let Some(at) = flows.iter().position(|flow| flow.id == flow_id) else { return Ok(()) };
            flows.remove(at)
        };
        let mut flow = flow;
        if Self::running(&flow) {
            self.cancel_target(&mut flow);
        }
        Ok(())
    }

    /// Ends every flow (the app stops).
    pub fn close(&self) {
        let flows = std::mem::take(&mut *self.flows());
        for mut flow in flows {
            if Self::running(&flow) {
                self.cancel_target(&mut flow);
            }
        }
    }
}

fn error_result_null() -> Value {
    json!({ "toolCount": 0, "error": null })
}

fn required_string(body: &Map<String, Value>, field: &str, limit: usize, empty: bool) -> Result<String, HttpError> {
    match body.get(field) {
        Some(Value::String(value)) if (empty || !value.is_empty()) && value.chars().count() <= limit => Ok(value.clone()),
        _ => Err(HttpError::new(400, format!("{field} is invalid."))),
    }
}

/// `agentPrintedLink(messages, url, now)`: an agent message of the last hour has `url` as a whole link.
fn agent_printed_link(results: &Value, url: &str, now: i64) -> bool {
    let rows = results.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
    rows.iter().filter_map(|row| row.get("message")).any(|message| {
        let author = message.get("author").and_then(Value::as_str);
        if !matches!(author, Some("agent" | "assistant")) {
            return false;
        }
        let created = message
            .get("createdAt")
            .and_then(Value::as_str)
            .and_then(codebot_team::jsdate::parse)
            .map(|at| at as i64);
        if !created.is_some_and(|created| now - created <= PRINTED_LINK_AGE_MS) {
            return false;
        }
        let text = message.get("text").and_then(Value::as_str).unwrap_or_default();
        text.match_indices(url).any(|(at, _)| link_ends_at(text, at + url.len()))
    })
}

fn link_end(next: char) -> bool {
    next.is_whitespace() || matches!(next, '<' | '>' | '"' | '\'' | '`' | ')' | ']')
}

/// `linkEndsAt(text, end)`.
fn link_ends_at(text: &str, end: usize) -> bool {
    let mut rest = text[end..].chars();
    let Some(next) = rest.next() else { return true };
    if link_end(next) {
        return true;
    }
    matches!(next, '.' | ',' | ';' | ':' | '!' | '?') && rest.next().is_none_or(link_end)
}

/// `printedLink(agentId, url)`: the agent's recent messages that have `url`.
async fn printed_link(app: &Arc<dyn TeamAppCalls>, agent_id: &str, url: &str) -> bool {
    let search = json!({ "query": url, "agentId": agent_id, "limit": PRINTED_LINK_SEARCH_LIMIT });
    match app.call(SEARCH_CHANNEL, search).await {
        Ok(results) => agent_printed_link(&results, url, now_ms()),
        Err(_) => false,
    }
}

/// The ports of `routeSignInRelay`.
pub struct RelayRoutePorts<'a> {
    pub accounts: Option<&'a Arc<dyn TeamProviderAccounts>>,
    pub app: Option<&'a Arc<dyn TeamAppCalls>>,
    pub owners: Option<&'a Arc<dyn TeamMcpOwners>>,
}

impl RelayRoutePorts<'_> {
    /// True when the app has what the starts of `sign-in-relay-v1` need.
    pub fn serves_all(&self, relay: &SignInRelayHost) -> bool {
        relay.serves_all() && self.app.is_some_and(|app| app.has(SEARCH_CHANNEL) && app.has(MCP_LIST_CHANNEL))
    }
}

/// `routeSignInRelay`.
pub async fn route_sign_in_relay(
    request: &RouteRequest<'_>,
    relay: &Arc<SignInRelayHost>,
    ports: RelayRoutePorts<'_>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" {
        return Ok(None);
    }
    let start = match path {
        ACCOUNT_START_V2 => Some((PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY, &PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS[..])),
        ACCOUNT_START => Some((PROVIDER_ACCOUNT_RELAY_CAPABILITY, &PROVIDER_ACCOUNT_RELAY_PROVIDERS[..])),
        _ => None,
    };
    if let Some((capability, providers)) = start {
        let Some(accounts) = ports.accounts.filter(|_| relay.served() && request.has(capability)) else { return Err(unsupported()) };
        require_admin(request)?;
        let body = request.body()?;
        let provider = body.get("provider").and_then(Value::as_str);
        let Some(provider) = providers.iter().find(|id| Some(**id) == provider) else { return Err(unsupported()) };
        let account_id = optional_account(&body)?;
        require_room(request, accounts, provider, account_id.as_deref()).await?;
        let flow = relay.start_account(&request.member.id, provider, account_id, accounts)?;
        return Ok(Some(RouteAnswer::Json(200, flow)));
    }
    if !matches!(path, MCP_START | MCP_DEEP_LINK_START | PROVIDER_START | LINK_START | STATUS | COMPLETE | CANCEL) {
        return Ok(None);
    }
    let deep_link = path == MCP_DEEP_LINK_START;
    if !relay.served() || !request.has(SIGN_IN_RELAY_CAPABILITY) || (deep_link && !request.has(SIGN_IN_RELAY_DEEP_LINK_CAPABILITY)) {
        return Err(unsupported());
    }
    let starts = matches!(path, MCP_START | MCP_DEEP_LINK_START | PROVIDER_START | LINK_START);
    if starts && !ports.serves_all(relay) {
        return Err(unsupported());
    }
    let member_route = matches!(path, MCP_START | MCP_DEEP_LINK_START | STATUS | COMPLETE | CANCEL);
    let access = if member_route {
        require_mcp_access(request, ports.owners)?
    } else {
        require_admin(request)?;
        None
    };
    let body = request.body()?;
    let member = &request.member.id;
    let answer = match path {
        MCP_START | MCP_DEEP_LINK_START => {
            let Some(app) = ports.app else { return Err(unsupported()) };
            let config = body.get("config").and_then(Value::as_object).filter(|_| body.len() == 1);
            let config = config.ok_or_else(|| HttpError::new(400, "Invalid MCP server.".to_owned()))?;
            let url = match config.get("url") {
                Some(Value::String(url)) if url.chars().count() <= 2_048 => url.clone(),
                _ => return Err(HttpError::new(400, "Invalid MCP server.".to_owned())),
            };
            if let Some(access) = &access {
                require_remote_mcp(body.get("config").unwrap_or(&Value::Null))?;
                access.require_public(body.get("config").unwrap_or(&Value::Null)).await?;
                let servers = app.call(MCP_LIST_CHANNEL, Value::Null).await.map_err(ServiceFailure::into_http)?;
                access.require_own_address(servers.as_array().map_or(&[][..], Vec::as_slice), &url)?;
            }
            let page_key = ports.owners.map_or_else(|| url.clone(), |owners| owners.sign_in_key(&url));
            let redirect = deep_link.then(|| MCP_OAUTH_REDIRECT_URL.to_owned());
            relay.start_mcp(member, Value::Object(body.clone()), url, page_key, redirect).await?
        }
        PROVIDER_START => {
            let provider = body.get("provider").and_then(Value::as_str);
            let Some(provider) = SIGN_IN_RELAY_PROVIDERS.iter().find(|id| Some(**id) == provider) else { return Err(unsupported()) };
            relay.start_provider(member, provider)?
        }
        LINK_START => {
            let Some(app) = ports.app else { return Err(unsupported()) };
            let agent_id = required_string(&body, "agentId", 128, false)?;
            let url = required_string(&body, "url", QUERY_LIMIT, false)?;
            let printed = printed_link(app, &agent_id, &url).await;
            relay.start_link(member, &url, printed)?
        }
        _ => {
            let flow_id = required_string(&body, "flowId", 128, false)?;
            match path {
                STATUS => relay.status(member, &flow_id)?,
                COMPLETE => {
                    let query = required_string(&body, "query", QUERY_LIMIT, true)?;
                    relay.complete(member, &flow_id, &query).await?
                }
                _ => {
                    relay.cancel(member, &flow_id)?;
                    json!({})
                }
            }
        }
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_printed_link_only_as_a_whole_link() {
        let url = "https://auth.example/authorize?state=abc";
        let now = 1_800_000_000_000;
        let at = "2027-01-15T08:00:00.000Z";
        let found = |author: &str, text: &str| {
            agent_printed_link(&json!({ "results": [{ "message": { "author": author, "createdAt": at, "text": text } }] }), url, now)
        };
        assert!(found("agent", &format!("Open {url}.")));
        assert!(found("assistant", &format!("({url})")));
        assert!(!found("agent", &format!("{url}x")));
        assert!(!found("user", &format!("Open {url}")));
    }
}
