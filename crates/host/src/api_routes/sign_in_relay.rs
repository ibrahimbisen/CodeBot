//! The sign-in relay of the provider accounts: `SignInRelayHost` (`src/main/sign-in-relay-host.ts`, the
//! `startProviderAccount` flows) and the routes of `routeSignInRelay` (`route-sign-in-relay.ts`) that it needs:
//! the account start (`provider-account-relay-v2`, `provider-account-relay-v1`) and the flow routes of
//! `sign-in-relay-v1` (status, complete, cancel).
//!
//! The sign-in runs on the host (its own CLI home), but its page opens on the device of the member: the host keeps the
//! page ([`HostSignInPages::start_relay`]), the client opens it and catches the answer on its own loopback address,
//! then sends the query back here; the host gives it to its own loopback listener ([`RelayReplay`]). A flow belongs to
//! the member that started it and ends after 10 minutes. No page address, code or query is logged.
//!
//! The other starts of `routeSignInRelay` (MCP, provider, link) are not served by the Rust host, and
//! `sign-in-relay-v1` is not advertised: only the account relay capabilities are.
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::require_admin;
use super::browser::TeamBrowser;
use super::host_sign_in::HostSignInPages;
use super::provider_accounts::{MESSAGE_LIMIT, TeamProviderAccounts, limited, optional_account, require_room};
use super::{RouteAnswer, RouteRequest};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `SIGN_IN_RELAY_CAPABILITY`: the flow routes (a client sends it; the host does not advertise it).
pub const SIGN_IN_RELAY_CAPABILITY: &str = "sign-in-relay-v1";
pub const PROVIDER_ACCOUNT_RELAY_CAPABILITY: &str = "provider-account-relay-v1";
pub const PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY: &str = "provider-account-relay-v2";
/// `PROVIDER_ACCOUNT_RELAY_PROVIDERS`.
pub const PROVIDER_ACCOUNT_RELAY_PROVIDERS: [&str; 2] = ["codex", "claude"];
/// `PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS`.
pub const PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS: [&str; 3] = ["codex", "claude", "antigravity"];
const MCP_MEMBER_ACCESS_CAPABILITY: &str = "mcp-member-access-v1";

const ACCOUNT_START: &str = "/v1/admin/sign-in-relay/provider-account/start";
const ACCOUNT_START_V2: &str = "/v1/admin/sign-in-relay/provider-account/v2/start";
const STATUS: &str = "/v1/admin/sign-in-relay/status";
const COMPLETE: &str = "/v1/admin/sign-in-relay/complete";
const CANCEL: &str = "/v1/admin/sign-in-relay/cancel";

/// `SIGN_IN_RELAY_TTL_MS`.
const TTL_MS: i64 = 10 * 60_000;
/// `FLOW_LIMIT`.
const FLOW_LIMIT: usize = 16;
const QUERY_LIMIT: usize = 8_192;

/// What the relay needs from the app: the loopback address of a page and the replay of an answer.
pub trait RelayReplay: Send + Sync {
    /// `loopbackCallback(pageUrl)`: `(port, path, state)`.
    fn loopback_callback(&self, page_url: &str) -> Option<(u16, String, Option<String>)>;
    /// `replaySignInCallback(query, pageUrl)`.
    fn replay(&self, query: String, page_url: String) -> BoxFuture<'static, bool>;
}

struct Flow {
    id: String,
    member_id: String,
    expires_at: i64,
    /// `target.key` (`account\n<provider>`).
    key: String,
    completed: bool,
    provider: String,
    /// The key of the sign-in in the account pages (`provider-account:<provider>`).
    page_key: String,
    ended: String,
    accounts: Arc<dyn TeamProviderAccounts>,
}

/// `SignInRelayHost` for the provider accounts.
#[derive(Default)]
pub struct SignInRelayHost {
    flows: Mutex<Vec<Flow>>,
    pages: OnceLock<Arc<HostSignInPages>>,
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

fn page_state(page_url: &str) -> Option<String> {
    let page = url::Url::parse(page_url).ok()?;
    page.query_pairs().find(|(key, _)| key == "state").map(|(_, value)| value.into_owned())
}

impl SignInRelayHost {
    fn flows(&self) -> std::sync::MutexGuard<'_, Vec<Flow>> {
        self.flows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The pages of the account sign-ins (shared with `provider-accounts-v1`) and the host's browser.
    pub(crate) fn set_pages(&self, pages: Arc<HostSignInPages>) {
        let _ = self.pages.set(pages);
    }

    pub(crate) fn set_browser(&self, browser: Arc<dyn TeamBrowser>) {
        let _ = self.browser.set(browser);
    }

    /// The app's replay of the answers.
    pub fn set_replay(&self, replay: Arc<dyn RelayReplay>) {
        let _ = self.replay.set(replay);
    }

    /// True when the relay works here (the app gave the replay).
    pub fn served(&self) -> bool {
        self.replay.get().is_some() && self.pages.get().is_some()
    }

    fn result_of(&self, flow_page: &str, ended: &str) -> Option<Value> {
        let pages = self.pages.get()?;
        match pages.result_of(flow_page) {
            None => Some(json!({ "error": ended })),
            Some(result) => result,
        }
    }

    /// `view(flow)`: `{ authorizeUrl, callback, result }`.
    fn view(&self, page_key: &str, ended: &str) -> Value {
        let page = self.pages.get().and_then(|pages| pages.page_url(page_key));
        let callback = page
            .as_deref()
            .and_then(|page| self.replay.get()?.loopback_callback(page))
            .map_or(Value::Null, |(port, path, state)| json!({ "port": port, "path": path, "state": state }));
        let result = self.result_of(page_key, ended).map_or(Value::Null, |result| {
            json!({ "toolCount": 0, "error": result.get("error").cloned().unwrap_or(Value::Null) })
        });
        json!({ "authorizeUrl": page, "callback": callback, "result": result })
    }

    /// `target.cancel()`: the sign-in stops.
    fn cancel_target(&self, flow: &Flow) {
        if let Some(pages) = self.pages.get() {
            pages.interrupt(&flow.page_key, json!({ "error": flow.ended }), self.browser.get());
        }
        let (accounts, provider) = (Arc::clone(&flow.accounts), flow.provider.clone());
        tokio::spawn(async move {
            if accounts.cancel_sign_in(&provider).await.is_err() {
                tracing::warn!("A relayed sign-in did not stop.");
            }
        });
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
        for flow in ended {
            if self.result_of(&flow.page_key, &flow.ended).is_none() {
                self.cancel_target(&flow);
            }
        }
    }

    /// `startProviderAccount(memberId, provider, accountId)`: `{ flowId, expiresAt }`.
    pub fn start_account(
        &self,
        member_id: &str,
        provider: &str,
        account_id: Option<String>,
        accounts: &Arc<dyn TeamProviderAccounts>,
    ) -> Result<Value, HttpError> {
        let Some(pages) = self.pages.get().filter(|_| self.served()) else {
            return Err(HttpError::new(400, text("error.team.signInRelayUnsupported")));
        };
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
        self.expire();
        let key = format!("account\n{provider}");
        let id = flow_id();
        let expires_at = now_ms() + TTL_MS;
        let dropped: Vec<Flow> = {
            let mut flows = self.flows();
            flows.retain(|flow| flow.key != key);
            let mut dropped = Vec::new();
            while flows.len() >= FLOW_LIMIT {
                dropped.push(flows.remove(0));
            }
            flows.push(Flow {
                id: id.clone(),
                member_id: member_id.to_owned(),
                expires_at,
                key,
                completed: false,
                provider: provider.to_owned(),
                page_key,
                ended: accounts.ended_text(provider),
                accounts: Arc::clone(accounts),
            });
            dropped
        };
        for flow in dropped {
            self.cancel_target(&flow);
        }
        Ok(json!({ "flowId": id, "expiresAt": expires_at }))
    }

    /// `#flow(memberId, flowId)`: `(page key, ended text, completed)`.
    fn flow(&self, member_id: &str, flow_id: &str) -> Result<(String, String, bool), HttpError> {
        self.expire();
        let flows = self.flows();
        let flow = flows.iter().find(|flow| flow.id == flow_id && flow.member_id == member_id).ok_or_else(unknown)?;
        Ok((flow.page_key.clone(), flow.ended.clone(), flow.completed))
    }

    /// `status(memberId, flowId)`.
    pub fn status(&self, member_id: &str, flow_id: &str) -> Result<Value, HttpError> {
        let (page_key, ended, _) = self.flow(member_id, flow_id)?;
        Ok(self.view(&page_key, &ended))
    }

    /// `complete(memberId, flowId, query)`.
    pub async fn complete(&self, member_id: &str, flow_id: &str, query: &str) -> Result<Value, HttpError> {
        let (page_key, ended, completed) = self.flow(member_id, flow_id)?;
        if completed {
            return Err(HttpError::new(409, text("error.team.signInRelayUsed")));
        }
        let current = self.view(&page_key, &ended);
        if !current["result"].is_null() {
            return Ok(current);
        }
        let mismatch = || HttpError::new(400, text("error.team.signInRelayMismatch"));
        let params: Vec<(String, String)> =
            url::form_urlencoded::parse(query.trim_start_matches('?').as_bytes()).into_owned().collect();
        let page = current["authorizeUrl"].as_str().map(str::to_owned).ok_or_else(mismatch)?;
        let state = page_state(&page).ok_or_else(mismatch)?;
        if params.iter().find(|(key, _)| key == "state").map(|(_, value)| value) != Some(&state) {
            return Err(mismatch());
        }
        {
            let mut flows = self.flows();
            let flow = flows.iter_mut().find(|flow| flow.id == flow_id).ok_or_else(unknown)?;
            flow.completed = true;
        }
        let Some(replay) = self.replay.get() else { return Err(mismatch()) };
        if params.iter().any(|(key, _)| key == "error") {
            replay.replay(query.to_owned(), page).await;
            let flows = self.flows();
            if let Some(flow) = flows.iter().find(|flow| flow.id == flow_id) {
                self.cancel_target(flow);
            }
            drop(flows);
            return Ok(self.view(&page_key, &ended));
        }
        if !replay.replay(query.to_owned(), page).await {
            return Err(mismatch());
        }
        Ok(self.view(&page_key, &ended))
    }

    /// `cancel(memberId, flowId)`.
    pub fn cancel(&self, member_id: &str, flow_id: &str) -> Result<(), HttpError> {
        self.flow(member_id, flow_id)?;
        let flow = {
            let mut flows = self.flows();
            let Some(at) = flows.iter().position(|flow| flow.id == flow_id) else { return Ok(()) };
            flows.remove(at)
        };
        if self.result_of(&flow.page_key, &flow.ended).is_none() {
            self.cancel_target(&flow);
        }
        Ok(())
    }

    /// Ends every flow (the app stops).
    pub fn close(&self) {
        let flows = std::mem::take(&mut *self.flows());
        for flow in flows {
            if self.result_of(&flow.page_key, &flow.ended).is_none() {
                self.cancel_target(&flow);
            }
        }
    }
}

fn required_string(body: &Map<String, Value>, field: &str, limit: usize, empty: bool) -> Result<String, HttpError> {
    match body.get(field) {
        Some(Value::String(value)) if (empty || !value.is_empty()) && value.chars().count() <= limit => Ok(value.clone()),
        _ => Err(HttpError::new(400, format!("{field} is invalid."))),
    }
}

/// The routes of `routeSignInRelay` that the Rust host serves.
pub async fn route_sign_in_relay(
    request: &RouteRequest<'_>,
    relay: &Arc<SignInRelayHost>,
    accounts: Option<&Arc<dyn TeamProviderAccounts>>,
    member_mcp_access: bool,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" {
        return Ok(None);
    }
    let unsupported = || HttpError::new(400, text("error.team.signInRelayUnsupported"));
    let start = match path {
        ACCOUNT_START_V2 => Some((PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY, &PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS[..])),
        ACCOUNT_START => Some((PROVIDER_ACCOUNT_RELAY_CAPABILITY, &PROVIDER_ACCOUNT_RELAY_PROVIDERS[..])),
        _ => None,
    };
    if let Some((capability, providers)) = start {
        let Some(accounts) = accounts.filter(|_| relay.served() && request.has(capability)) else { return Err(unsupported()) };
        require_admin(request)?;
        let body = request.body()?;
        let provider = body.get("provider").and_then(Value::as_str);
        let Some(provider) = providers.iter().find(|id| Some(**id) == provider) else { return Err(unsupported()) };
        let account_id = optional_account(&body)?;
        require_room(request, accounts, provider, account_id.as_deref()).await?;
        let flow = relay.start_account(&request.member.id, provider, account_id, accounts)?;
        return Ok(Some(RouteAnswer::Json(200, flow)));
    }
    if !matches!(path, STATUS | COMPLETE | CANCEL) {
        return Ok(None);
    }
    if !relay.served() || !request.has(SIGN_IN_RELAY_CAPABILITY) {
        return Err(unsupported());
    }
    if !can_administer_server(Some(request.member.role)) && !(member_mcp_access && request.has(MCP_MEMBER_ACCESS_CAPABILITY)) {
        require_admin(request)?;
    }
    let body = request.body()?;
    let flow_id = required_string(&body, "flowId", 128, false)?;
    let member = &request.member.id;
    let answer = match path {
        STATUS => relay.status(member, &flow_id)?,
        COMPLETE => {
            let query = required_string(&body, "query", QUERY_LIMIT, true)?;
            relay.complete(member, &flow_id, &query).await?
        }
        _ => {
            relay.cancel(member, &flow_id)?;
            json!({})
        }
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}
