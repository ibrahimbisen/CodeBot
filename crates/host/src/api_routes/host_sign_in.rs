//! The sign-ins that a peer starts on this host, with their page in a private tab of the host's browser:
//! `HostSignInPages` (`src/main/host-sign-in-pages.ts`), `ProviderHostSignIns` (`provider-host-sign-ins.ts`) and the
//! route `routeProviderHostSignIn` (`route-provider-host-sign-in.ts`, `provider-host-sign-in-v1`). The MCP sign-ins
//! (`mcp-sign-in-v1`, `admin_tools`) use the same pages.
//!
//! A sign-in runs in the background. When it opens its page, the page opens in a private tab (its own browser
//! context, not saved, seen only by owners and admins); the tab closes when the sign-in ends. The result is kept for
//! 60 seconds after the end. No sign-in address is logged.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::require_admin;
use super::browser::{TabAction, TeamBrowser};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `PROVIDER_HOST_SIGN_IN_CAPABILITY`.
pub const PROVIDER_HOST_SIGN_IN_CAPABILITY: &str = "provider-host-sign-in-v1";
/// `PROVIDER_HOST_SIGN_IN_ERROR_LIMIT`.
const PROVIDER_HOST_SIGN_IN_ERROR_LIMIT: usize = 2_000;
const RESULT_KEPT: Duration = Duration::from_secs(60);

/// `openPage(url)`: shows a sign-in page; the error is the text to show.
pub type OpenPage = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// The sign-ins of the app that a peer can start on the host (`service.signInProviderOnHost`,
/// `service.cancelProviderSignIn`, `service.signInMcpServer(input, openPage)`).
pub trait TeamHostSignIns: Send + Sync {
    /// `parseProviderId(provider)`.
    fn is_provider(&self, provider: &str) -> bool;
    /// `sourceText("error.provider.hostSignInEnded", { provider })`.
    fn ended_text(&self, provider: &str) -> String;
    /// `signInProviderOnHost(provider, openPage)`: ends when the sign-in ends; the error is the text to show.
    fn provider_sign_in(&self, provider: &str, open: OpenPage) -> BoxFuture<'static, Result<(), String>>;
    /// `cancelProviderSignIn(provider)`.
    fn cancel_provider_sign_in(&self, provider: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    /// `signInMcpServer(input, openPage, deepLinkRedirectUrl)`: the `McpTestResult` (`{ toolCount, error }`).
    /// `deep_link` is the `codebot://` retry that the device of the relayed page receives.
    fn mcp_sign_in(&self, input: Value, open: OpenPage, deep_link: Option<String>) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    /// `cancelMcpSignIn({ url })`.
    fn cancel_mcp_sign_in(&self, url: &str) -> BoxFuture<'static, ()>;
    /// `receiveMcpGrant(state, code)`: the code of a relayed MCP sign-in page; `code` is registered as a secret first.
    fn mcp_grant(&self, state: &str, code: &str) -> BoxFuture<'static, bool>;
    /// `receiveMcpRefusal(state)`.
    fn mcp_refusal(&self, state: &str) -> BoxFuture<'static, bool>;
}

struct Entry {
    run: u64,
    tab_id: Option<String>,
    /// The page of a relayed sign-in (mode `relay`): a member opens it on their own device.
    page_url: Option<String>,
    relay: bool,
    result: Option<Value>,
    task: Option<tokio::task::AbortHandle>,
}

/// `HostSignInPages<K, R>`: the sign-ins by key, their private tab and their result.
#[derive(Default)]
pub struct HostSignInPages {
    entries: Mutex<HashMap<String, Entry>>,
    next: AtomicU64,
}

fn close_tab(browser: &Arc<dyn TeamBrowser>, tab_id: String) {
    let browser = Arc::clone(browser);
    tokio::spawn(async move {
        if browser.tab_action(tab_id, TabAction::Close).await.is_err() {
            tracing::warn!("Unable to close a sign-in tab");
        }
    });
}

impl HostSignInPages {
    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// True while the sign-in of `key` runs.
    pub fn running(&self, key: &str) -> bool {
        self.entries().get(key).is_some_and(|entry| entry.result.is_none())
    }

    /// `start(key, run, resultOf)`: runs `run` with a page opener; its answer is the result. Without a browser, the
    /// page is not shown and `tabId` stays `null`.
    pub fn start(
        self: &Arc<Self>,
        key: String,
        browser: Option<Arc<dyn TeamBrowser>>,
        run: impl FnOnce(Option<OpenPage>) -> BoxFuture<'static, Value>,
    ) {
        self.start_mode(key, browser, false, run);
    }

    /// `start(key, run, resultOf, "relay")`: the page does not open on the host; it is kept for the relay
    /// ([`Self::page_url`]), and the member opens it on their own device.
    pub fn start_relay(
        self: &Arc<Self>,
        key: String,
        browser: Option<Arc<dyn TeamBrowser>>,
        run: impl FnOnce(OpenPage) -> BoxFuture<'static, Value>,
    ) {
        self.start_mode(key, browser, true, move |open| run(open.expect("a relay has a page opener")));
    }

    /// `pageUrl(key)`: the page of a relayed sign-in that still runs.
    pub fn page_url(&self, key: &str) -> Option<String> {
        self.entries().get(key).filter(|entry| entry.relay && entry.result.is_none()).and_then(|entry| entry.page_url.clone())
    }

    /// The result of the sign-in of `key`: `None` when no sign-in of `key` is known, `Some(None)` while it runs.
    pub fn result_of(&self, key: &str) -> Option<Option<Value>> {
        self.entries().get(key).map(|entry| entry.result.clone())
    }

    fn start_mode(
        self: &Arc<Self>,
        key: String,
        browser: Option<Arc<dyn TeamBrowser>>,
        relay: bool,
        run: impl FnOnce(Option<OpenPage>) -> BoxFuture<'static, Value>,
    ) {
        let run_id = self.next.fetch_add(1, Ordering::Relaxed);
        let entry = Entry { run: run_id, tab_id: None, page_url: None, relay, result: None, task: None };
        if let Some(old) = self.entries().insert(key.clone(), entry) {
            if let Some(task) = old.task {
                task.abort();
            }
            if let (Some(tab_id), Some(browser)) = (old.tab_id, &browser) {
                close_tab(browser, tab_id);
            }
        }
        let open = if relay {
            Some(self.relay_opener(key.clone(), run_id))
        } else {
            browser.as_ref().map(|browser| self.opener(key.clone(), run_id, Arc::clone(browser)))
        };
        let work = run(open);
        let pages = Arc::clone(self);
        let finish_key = key.clone();
        let finish_browser = browser.clone();
        let task = tokio::spawn(async move {
            let result = work.await;
            pages.finish(&finish_key, run_id, result, finish_browser.as_ref()).await;
        });
        if let Some(entry) = self.entries().get_mut(&key).filter(|entry| entry.run == run_id && entry.result.is_none()) {
            entry.task = Some(task.abort_handle());
        }
    }

    /// `#show(key, signIn, url)`: the page opens in a private tab; a tab of a sign-in that ended closes.
    fn opener(self: &Arc<Self>, key: String, run_id: u64, browser: Arc<dyn TeamBrowser>) -> OpenPage {
        let pages: Weak<Self> = Arc::downgrade(self);
        Arc::new(move |url: String| {
            let (pages, key, browser) = (pages.clone(), key.clone(), Arc::clone(&browser));
            Box::pin(async move {
                let tab_id = browser.open_private(url).await.map_err(|failure| match failure {
                    ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => message,
                })?;
                let kept = pages.upgrade().is_some_and(|pages| {
                    let mut entries = pages.entries();
                    match entries.get_mut(&key).filter(|entry| entry.run == run_id && entry.result.is_none()) {
                        Some(entry) => {
                            entry.tab_id = Some(tab_id.clone());
                            true
                        }
                        None => false,
                    }
                });
                if !kept {
                    close_tab(&browser, tab_id);
                }
                Ok(())
            })
        })
    }

    /// `#show(key, signIn, url)` of a relay: the page is kept, not opened.
    fn relay_opener(self: &Arc<Self>, key: String, run_id: u64) -> OpenPage {
        let pages: Weak<Self> = Arc::downgrade(self);
        Arc::new(move |url: String| {
            if let Some(pages) = pages.upgrade()
                && let Some(entry) = pages.entries().get_mut(&key).filter(|entry| entry.run == run_id && entry.result.is_none())
            {
                entry.page_url = Some(url);
            }
            Box::pin(async { Ok(()) })
        })
    }

    /// `#finish(key, signIn, result)`.
    async fn finish(self: &Arc<Self>, key: &str, run_id: u64, result: Value, browser: Option<&Arc<dyn TeamBrowser>>) {
        let tab_id = {
            let mut entries = self.entries();
            let Some(entry) = entries.get_mut(key).filter(|entry| entry.run == run_id) else { return };
            entry.result = Some(result);
            entry.task = None;
            entry.tab_id.take()
        };
        if let (Some(tab_id), Some(browser)) = (tab_id, browser) {
            close_tab(browser, tab_id);
        }
        tokio::time::sleep(RESULT_KEPT).await;
        let mut entries = self.entries();
        if entries.get(key).is_some_and(|entry| entry.run == run_id) {
            entries.remove(key);
        }
    }

    /// `interrupt(key)`: the sign-in stops; its result is `ended`.
    pub fn interrupt(self: &Arc<Self>, key: &str, ended: Value, browser: Option<&Arc<dyn TeamBrowser>>) {
        let (run_id, task) = {
            let mut entries = self.entries();
            let Some(entry) = entries.get_mut(key).filter(|entry| entry.result.is_none()) else { return };
            (entry.run, entry.task.take())
        };
        if let Some(task) = task {
            task.abort();
        }
        let pages = Arc::clone(self);
        let key = key.to_string();
        let browser = browser.cloned();
        tokio::spawn(async move { pages.finish(&key, run_id, ended, browser.as_ref()).await });
    }

    /// `status(key)`: `{ tabId, result }`, or `None` when no sign-in of `key` is known. The tab is the last open tab
    /// of the sign-in's private group (`privateTab`).
    pub async fn status(&self, key: &str, browser: Option<&Arc<dyn TeamBrowser>>) -> Option<Value> {
        let (tab_id, result) = {
            let entries = self.entries();
            let entry = entries.get(key)?;
            (entry.tab_id.clone(), entry.result.clone())
        };
        let tab_id = match (tab_id, browser) {
            (Some(tab_id), Some(browser)) => browser.private_tab(tab_id).await,
            _ => None,
        };
        Some(json!({ "tabId": tab_id, "result": result }))
    }
}

fn limited(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `routeProviderHostSignIn`: an owner or admin signs a provider in on the host (`provider-host-sign-in-v1`).
pub async fn route_provider_host_sign_in(
    request: &RouteRequest<'_>,
    sign_ins: Option<&Arc<dyn TeamHostSignIns>>,
    browser: Option<&Arc<dyn TeamBrowser>>,
    pages: &Arc<HostSignInPages>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    let known = matches!(
        path,
        "/v1/admin/providers/host-sign-in/start"
            | "/v1/admin/providers/host-sign-in/status"
            | "/v1/admin/providers/host-sign-in/cancel"
    );
    if request.method != "POST" || !known {
        return Ok(None);
    }
    let Some(sign_ins) = sign_ins.filter(|_| browser.is_some() && request.has(PROVIDER_HOST_SIGN_IN_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.providersUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let provider = match body.get("provider").and_then(Value::as_str) {
        Some(provider) if sign_ins.is_provider(provider) => provider.to_string(),
        _ => return Err(HttpError::new(400, "Invalid provider.".to_string())),
    };
    let key = format!("provider:{provider}");
    let ended = json!({ "error": limited(&sign_ins.ended_text(&provider), PROVIDER_HOST_SIGN_IN_ERROR_LIMIT) });
    match path {
        "/v1/admin/providers/host-sign-in/start" => {
            let port = Arc::clone(sign_ins);
            let target = provider.clone();
            pages.start(key, browser.cloned(), move |open| {
                Box::pin(async move {
                    let Some(open) = open else { return json!({ "error": port.ended_text(&target) }) };
                    match port.provider_sign_in(&target, open).await {
                        Ok(()) => json!({ "error": null }),
                        Err(error) => json!({ "error": limited(&error, PROVIDER_HOST_SIGN_IN_ERROR_LIMIT) }),
                    }
                })
            });
            Ok(Some(RouteAnswer::Json(200, json!({}))))
        }
        "/v1/admin/providers/host-sign-in/status" => {
            let status = pages.status(&key, browser).await.unwrap_or_else(|| json!({ "tabId": null, "result": ended }));
            Ok(Some(RouteAnswer::Json(200, status)))
        }
        _ => {
            pages.interrupt(&key, ended, browser);
            sign_ins.cancel_provider_sign_in(&provider).await.map_err(ServiceFailure::into_http)?;
            Ok(Some(RouteAnswer::Json(200, json!({}))))
        }
    }
}
