//! The `codebot_browser` branch of `CodeBotToolRouter.handle` (`item/tool/call`): the browser gate, the channel rule,
//! the argument repair, the person's own Chrome, the Vault reload, the takeovers and Vault cards of the attention
//! registry, the takeover block, user control, uploads, the browser host itself, `list_tabs` with the shared Chrome
//! tabs, the screenshot file and the browser tools primer.
//!
//! The browser host (`BrowserHost.handleDynamicTool`, user control, `endControl`) and `BrowserUploads` stay with the
//! browser (the TS host, which runs pages on the Rust browser host when `CODEBOT_RUST_BROWSER_PAGES` is on); they are
//! the [`BrowserHostPort`]. The takeovers and Vault flows are the attention registry's ([`BrowserAttention`]; the RT-A2
//! registry is one implementation, see [`super::attention`]). The person's Chrome is [`ClientBrowser`]. Everything else
//! that the TS reads from the router's dependencies (conversation, mailbox, channels, tasks, messaging, Vault) is a
//! plain read of [`BrowserToolsHost`].
//!
//! Cancellation: the TS races `requestAborted` around the person's Chrome and around the browser operation; when the
//! provider stops waiting there, nothing is answered, and an interrupted operation ends the browser control of the turn
//! (`browser.endControl(threadId, turnId)`). An operation whose card fill approval the abort itself ended is not
//! interrupted (see [`AbortCourse`]), and the interruption of one whose Vault write is in flight waits for that write
//! ([`CardVault::interrupt`]). The takeovers and the Vault card request are not raced: their answer is still
//! sent. Running `attention.cancelRequest` for an aborted request (with the RT-A2 registry:
//! [`super::attention::RegistryAttention::abort_request`], which also cancels `cancel`), and dropping an answer for a
//! client that stopped running, are the caller's, as for every request.
use super::client::{
    ClientAgent, ClientBrowser, append_item, is_client_browser_call, run_client_browser_tool,
    with_client_tabs,
};
use super::js::Js;
use super::repair::repair_browser_tool_input;
use super::schema::CODEBOT_BROWSER_NAMESPACE;
use super::screenshot::save_browser_screenshot;
use crate::attention_prompts::browser_user_control_result;
use crate::tool_catalog::browser_tools_primer;
use crate::tools::net::{BoxFuture, NetOutcome, source_text};
use crate::tools::{ToolError, tool_failure};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

pub const BROWSING_AGENT_UNKNOWN: &str = "The browsing CodeBot agent is unknown.";
pub const USER_TAKEOVER_BLOCKS: &str = "Browser tools are unavailable during user takeover.";
/// `SIGNED_OUT_CHANNEL_MEMBER_ID`: the member of a person who is not signed in.
pub const SIGNED_OUT_MEMBER_ID: &str = "local";
/// `VAULT_ITEM_TOOLS`: the tools that read the Vault items first (`vaultItems.reload()`).
pub const VAULT_ITEM_TOOLS: [&str; 7] = [
    "list_logins",
    "submit_secret",
    "request_takeover",
    "list_vault_items",
    "request_vault_item",
    "save_vault_item",
    "delete_vault_item",
];

/// An agent of `conversation.requireKnownAgent(agentId)`.
#[derive(Debug, Clone, PartialEq)]
pub struct KnownAgent {
    pub name: String,
    pub workspace_path: String,
}

/// One delivery of a turn (`mailbox.findDeliveriesByTurn(agentId, turnId)[n].delivery`).
#[derive(Debug, Clone, PartialEq)]
pub struct TurnDelivery {
    pub id: String,
    pub message_id: String,
    /// `delivery.sender.kind === "user"`.
    pub from_user: bool,
}

/// `channel.browser ?? CHANNEL_BROWSER_MEMBERS`.
#[derive(Debug, Clone, PartialEq)]
pub enum ChannelBrowser {
    /// Every member can browse (`{ kind: "members" }`, also when the channel has no setting).
    Members,
    /// Only this agent (`{ kind: "member", agentId }`).
    Member(String),
    /// Nobody (`{ kind: "none" }`, and any other kind).
    None,
}

/// The reads of the router's dependencies that the browser branch needs.
pub trait BrowserToolsHost: Send + Sync {
    /// `browserAllowed()`: the browser switch of the app.
    fn browser_allowed(&self) -> bool;
    /// `conversation.agentForThread(threadId)`.
    fn agent_for_thread(&self, thread_id: &str) -> Option<String>;
    /// `conversation.publicThreadId(agentId, threadId)`.
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String;
    /// `conversation.requireKnownAgent(agentId)`: `None` when the agent is not in the list.
    fn known_agent(&self, agent_id: &str) -> Option<KnownAgent>;
    /// `conversation.isExecutionThread(threadId)`.
    fn is_execution_thread(&self, thread_id: &str) -> bool;
    /// `tasks.isPersonThread(agentId, threadId)`.
    fn is_person_thread(&self, agent_id: &str, thread_id: &str) -> bool;
    /// `messaging.store.linkForThread(threadId)` is set.
    fn messaging_link_for_thread(&self, thread_id: &str) -> bool;
    /// `channels.store.channelForThread(threadId)`.
    fn channel_for_thread(&self, thread_id: &str) -> Option<String>;
    /// `channels.store.exists(channelId)` then `channels.store.get(channelId).browser`: `None` when it does not exist.
    fn channel_browser(&self, channel_id: &str) -> Option<ChannelBrowser>;
    /// The name of `channels.hooks.agents().find((agent) => agent.id === agentId)`.
    fn channel_agent_name(&self, agent_id: &str) -> Option<String>;
    /// `channels.hooks.remotePerson?.(memberId) ?? false`.
    fn remote_person(&self, member_id: &str) -> bool;
    /// `mailbox.findDeliveriesByTurn(agentId, turnId)`.
    fn deliveries_by_turn(&self, agent_id: &str, turn_id: &str) -> Vec<TurnDelivery>;
    /// The id of `mailbox.senderMember(messageId)`.
    fn sender_member(&self, message_id: &str) -> Option<String>;
    /// The `fromChrome(deliveryId)` option: the delivery came from the person's Chrome.
    fn delivery_from_chrome(&self, delivery_id: &str) -> bool;
    /// `vaultItems !== null`.
    fn has_vault_items(&self) -> bool;
    /// `vaultItems.reload()`.
    fn reload_vault<'a>(&'a self) -> BoxFuture<'a, Result<(), ToolError>>;
}

/// The answer of a card fill approval (see [`CardVault::approve_then`]).
pub type ApproveAnswer = Box<dyn FnOnce(Result<bool, ToolError>) + Send>;

/// What an abort of the request does to the running browser operation. The TS races the operation with the abort
/// (`requestAborted`), and the abort listener that `handle` registered first (`attention.cancelRequest`) runs before
/// the race sees the abort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortCourse {
    /// The operation is interrupted: it is dropped (its finalizers run), then `endControl` runs; nothing is answered.
    Interrupt,
    /// The operation runs to its end, without `endControl`: its card fill approval ended without a fill, inside the
    /// abort (`cancelRequest` resumed the fill, which failed before the race saw the abort; `reply` is `false`) or before
    /// it (the TS answered then; `reply` is `true`).
    Finish { reply: bool },
}

/// `BrowserCardVault`: the Vault cards that a fill may use (from [`BrowserAttention::card_vault`]).
pub trait CardVault: Send + Sync {
    /// `secret(cardId)`: the card number and code (`VaultCardSecret`), or `None`.
    fn secret(&self, card_id: &str) -> Option<Value>;
    /// `approved(cardId, page, frames)`.
    fn approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool;
    /// `approve(cardId, page, frames)`: asks the owner; `true` when the fill may go on. A future that never ends is an
    /// approval that is never decided (the TS fiber waits until it is interrupted).
    fn approve<'a>(
        &'a self,
        card_id: &'a str,
        page: &'a str,
        frames: &'a [String],
    ) -> BoxFuture<'a, Result<bool, ToolError>>;
    /// `approve`, with the answer given to `answer` where the TS fill goes on, inside a registry step (so `answer` must
    /// not use the registry):
    /// - A refused fill (declined, cancelled, or a failed Vault check) fails inside the decision in the TS, before the
    ///   registry ends that step (input resolved, snapshot): `answer` runs there.
    /// - An accepted fill goes on where the Vault write of the approval ends, after the Vault change events: `answer`
    ///   runs in the step of that end (a failed write answers its error there).
    ///
    /// The future ends once `answer` ran. To interrupt it before, await [`CardVault::interrupt`], then drop it: the
    /// approval is forgotten, and `answer` never runs. (Dropping it alone also forgets the approval, but does not wait
    /// for a Vault write in flight.)
    fn approve_then<'a>(
        &'a self,
        card_id: &'a str,
        page: &'a str,
        frames: &'a [String],
        answer: ApproveAnswer,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move { answer(self.approve(card_id, page, frames).await) })
    }
    /// What an abort of the request does to the operation that uses this vault, when it comes.
    fn on_abort(&self) -> AbortCourse {
        AbortCourse::Interrupt
    }
    /// Interrupts a running `approve_then`, as an Effect interruption of its TS fiber: a Vault write in flight still
    /// ends (it is uninterruptible), without the rest of the approval (the Vault change events and the answer). Ends
    /// once no write is in flight; then drop the `approve_then` future.
    fn interrupt<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// The `onUserControl` hook of `handleDynamicTool`: waits until the user gives the tab back, then answers with
/// `browserUserControlResult()`.
#[derive(Clone)]
pub struct UserControl {
    browser: Arc<dyn BrowserHostPort>,
}

impl UserControl {
    pub async fn run(&self, tab_id: &str) -> Result<Value, ToolError> {
        self.browser.await_user_control_release(tab_id).await?;
        Ok(browser_user_control_result())
    }
}

/// The options of `handleDynamicTool(params, { onUserControl, cardVault })`.
#[derive(Clone)]
pub struct DynamicToolHooks {
    pub on_user_control: UserControl,
    pub card_vault: Option<Arc<dyn CardVault>>,
}

/// The browser: `BrowserHost` and `BrowserUploads`.
pub trait BrowserHostPort: Send + Sync {
    /// `browser.userControlTabFor(params)`: the tab of this call that the user controls now.
    fn user_control_tab_for(&self, params: &Value) -> Option<String>;
    /// `browser.awaitUserControlRelease(tabId)`.
    fn await_user_control_release<'a>(
        &'a self,
        tab_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ToolError>>;
    /// `browser.handleDynamicTool(params, hooks)`.
    fn handle_dynamic_tool<'a>(
        &'a self,
        params: &'a Value,
        hooks: DynamicToolHooks,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// `browser.endControl(threadId, turnId)`.
    fn end_control(&self, thread_id: &str, turn_id: &str);
    /// `browserUploads.uploadFiles(agentId, params)`.
    fn upload_files<'a>(
        &'a self,
        agent_id: &'a str,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
}

/// `requestedByPerson` for `save_vault_item`.
pub type RequestedByPerson<'a> = &'a (dyn Fn() -> bool + Send + Sync);

/// The browser flows of the attention registry.
pub trait BrowserAttention: Send + Sync {
    /// `attention.browserTakeoverBlocks(agentId, threadId, tabId)`.
    fn browser_takeover_blocks(
        &self,
        agent_id: &str,
        thread_id: &str,
        tab_id: Option<&str>,
    ) -> bool;
    /// `attention.surfaceBrowserTakeover(client, request)`: the answer once the takeover ended.
    fn surface_browser_takeover<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Value>;
    /// `attention.requestVaultItem(client, request, params)`: `None` when a card asks the user (its answer goes to the
    /// request itself).
    fn request_vault_item<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ToolError>>;
    /// `attention.listVaultLogins(params)`.
    fn list_vault_logins<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// `attention.listVaultItems(params)`.
    fn list_vault_items<'a>(&'a self, params: &'a Value)
    -> BoxFuture<'a, Result<Value, ToolError>>;
    /// `attention.saveVaultItem(params, requestedByPerson)`.
    fn save_vault_item<'a>(
        &'a self,
        params: &'a Value,
        requested_by_person: RequestedByPerson<'a>,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// `attention.deleteVaultItem(params)`. An agent's delete needs the owner's approval each time: an implementation
    /// deletes only after an `accept` (`cancel` is the request's signal).
    fn delete_vault_item<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
        cancel: &'a CancellationToken,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>>;
    /// `attention.cardVault(client, request, params)`; `cancel` is the request's signal (an approval of a request that
    /// the provider stopped waiting for is not asked).
    fn card_vault(
        &self,
        client: &str,
        request: &Value,
        params: &Value,
        cancel: &CancellationToken,
    ) -> Option<Arc<dyn CardVault>>;
}

/// `#browserSchemasGiven`: the threads that have the browser tools primer. `tool_search` marks a thread when its
/// result carried browser schemas (`givesBrowserSchemas`); the first browser answer in any other thread carries it.
#[derive(Clone, Default)]
pub struct BrowserPrimer(Arc<Mutex<HashSet<String>>>);

impl BrowserPrimer {
    /// `#browserSchemasGiven.add(threadId)`.
    pub fn mark(&self, thread_id: &str) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(thread_id.to_string());
    }

    /// `#withBrowserPrimer(threadId, result)`.
    pub fn with_primer(&self, thread_id: &str, result: Value) -> Value {
        if !self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(thread_id.to_string())
        {
            return result;
        }
        let text = serde_json::to_string(&json!({ "browserTools": browser_tools_primer() }))
            .unwrap_or_default();
        append_item(result, json!({ "type": "inputText", "text": text }))
    }
}

/// `#turnRequesters(agentId, turnId)`: the members of the people who sent the turn (a signed-out person is `local`).
pub fn turn_requesters(host: &dyn BrowserToolsHost, agent_id: &str, turn_id: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for delivery in host.deliveries_by_turn(agent_id, turn_id) {
        if !delivery.from_user {
            continue;
        }
        let id = host
            .sender_member(&delivery.message_id)
            .unwrap_or_else(|| SIGNED_OUT_MEMBER_ID.to_string());
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// `#chromeRequesters(agentId, turnId)`: the requesters when a delivery of the turn came from the person's Chrome.
pub fn chrome_requesters(
    host: &dyn BrowserToolsHost,
    agent_id: &str,
    turn_id: &str,
) -> Vec<String> {
    let deliveries = host.deliveries_by_turn(agent_id, turn_id);
    if deliveries
        .iter()
        .any(|delivery| host.delivery_from_chrome(&delivery.id))
    {
        turn_requesters(host, agent_id, turn_id)
    } else {
        Vec::new()
    }
}

/// `#remoteMember(messageId)`.
fn remote_member(host: &dyn BrowserToolsHost, message_id: &str) -> bool {
    host.sender_member(message_id)
        .is_some_and(|member| host.remote_person(&member))
}

/// `#requestedByPerson(agentId, turnId, threadId)`: every delivery of the turn is from a local person, in the person's
/// own thread (not a messaging link or a channel).
pub fn requested_by_person(
    host: &dyn BrowserToolsHost,
    agent_id: &str,
    turn_id: &str,
    thread_id: &str,
) -> bool {
    let execution_thread = host.public_thread_id(agent_id, thread_id);
    let deliveries = host.deliveries_by_turn(agent_id, turn_id);
    !deliveries.is_empty()
        && deliveries
            .iter()
            .all(|d| d.from_user && !remote_member(host, &d.message_id))
        && (!host.is_execution_thread(&execution_thread)
            || (host.is_person_thread(agent_id, &execution_thread)
                && !host.messaging_link_for_thread(&execution_thread)
                && host.channel_for_thread(&execution_thread).is_none()))
}

/// `#channelBrowserRefusal(threadId, agentId)`.
pub fn channel_browser_refusal(
    host: &dyn BrowserToolsHost,
    thread_id: &str,
    agent_id: &str,
) -> Option<Value> {
    let channel_id = host
        .channel_for_thread(thread_id)
        .filter(|id| !id.is_empty())?;
    let text = match host.channel_browser(&channel_id)? {
        ChannelBrowser::Members => return None,
        ChannelBrowser::Member(member) if member == agent_id => return None,
        ChannelBrowser::Member(member) => format!(
            "In this channel, only {} (agentId {member}) can use the browser. Give the browser step to that member with channel_assign, and use its result.",
            host.channel_agent_name(&member).unwrap_or_else(|| member.clone())
        ),
        ChannelBrowser::None => "No member can use the browser in this channel. Do the work without it, or tell the person that the browser is off in this channel.".to_string(),
    };
    Some(json!({ "success": false, "contentItems": [{ "type": "inputText", "text": text }] }))
}

/// `{ ...params, threadId, ownerAgentId }`.
fn with_owner(params: &Value, thread_id: &str, agent_id: &str) -> Value {
    let mut params = params.as_object().cloned().unwrap_or_default();
    params.insert("threadId".into(), Value::String(thread_id.to_string()));
    params.insert("ownerAgentId".into(), Value::String(agent_id.to_string()));
    Value::Object(params)
}

fn error(error: ToolError) -> NetOutcome {
    NetOutcome::Error(error.display_text())
}

/// The router of the `codebot_browser` namespace.
pub struct BrowserRouter {
    host: Arc<dyn BrowserToolsHost>,
    browser: Arc<dyn BrowserHostPort>,
    attention: Arc<dyn BrowserAttention>,
    client_browser: Option<Arc<dyn ClientBrowser>>,
    primer: BrowserPrimer,
}

impl BrowserRouter {
    /// `primer` is the one the `tool_search` handler marks.
    pub fn new(
        host: Arc<dyn BrowserToolsHost>,
        browser: Arc<dyn BrowserHostPort>,
        attention: Arc<dyn BrowserAttention>,
        client_browser: Option<Arc<dyn ClientBrowser>>,
        primer: BrowserPrimer,
    ) -> Self {
        Self {
            host,
            browser,
            attention,
            client_browser,
            primer,
        }
    }

    pub fn primer(&self) -> &BrowserPrimer {
        &self.primer
    }

    /// Runs one `item/tool/call` of the `codebot_browser` namespace. `request` is the TS `toolRequest`: the provider
    /// request (`id`, `method`, ...) with `params` already moved to the parent turn of a subagent, and `subagent: true`
    /// then. `client` names the provider client for the attention registry.
    ///
    /// [`NetOutcome::Cancelled`] means "send nothing": the provider stopped waiting, or (for `request_vault_item`) a
    /// card asks the user and the attention registry answers the request later.
    pub async fn call(
        &self,
        client: &str,
        request: &Value,
        cancel: &CancellationToken,
    ) -> NetOutcome {
        let params = &request["params"];
        if params.get("namespace").and_then(Value::as_str) != Some(CODEBOT_BROWSER_NAMESPACE) {
            return NetOutcome::NotHandled;
        }
        if cancel.is_cancelled() {
            return NetOutcome::Cancelled;
        }
        if !self.host.browser_allowed() {
            return NetOutcome::Answer(tool_failure(&source_text(
                "error.advanced.browserOff",
                &[],
            )));
        }
        let text = |key: &str| {
            params
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let (thread_id, turn_id, tool) = (text("threadId"), text("turnId"), text("tool"));
        let Some(agent_id) = self.host.agent_for_thread(&thread_id) else {
            return error(ToolError::failed(BROWSING_AGENT_UNKNOWN));
        };
        let public_thread = self.host.public_thread_id(&agent_id, &thread_id);
        if let Some(refusal) =
            channel_browser_refusal(self.host.as_ref(), &public_thread, &agent_id)
        {
            return NetOutcome::Answer(refusal);
        }
        let call_args = repair_browser_tool_input(&tool, &Js::from_option(params.get("arguments")));

        if is_client_browser_call(&tool, &call_args) {
            if cancel.is_cancelled() {
                return NetOutcome::Cancelled;
            }
            let Some(agent) = self.host.known_agent(&agent_id) else {
                return error(ToolError::failed(source_text(
                    "error.agent.unknown",
                    &[("id", &agent_id)],
                )));
            };
            let requesters = chrome_requesters(self.host.as_ref(), &agent_id, &turn_id);
            let client_agent = ClientAgent {
                id: agent_id.clone(),
                name: agent.name.clone(),
            };
            let run = async {
                let result = run_client_browser_tool(
                    self.client_browser.as_deref(),
                    &requesters,
                    &client_agent,
                    &tool,
                    &call_args,
                )
                .await;
                if tool == "screenshot" {
                    let workspace = agent.workspace_path.clone();
                    save_browser_screenshot(&move || Some(workspace.clone()), &call_args, result)
                } else {
                    result
                }
            };
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => return NetOutcome::Cancelled,
                result = run => result,
            };
            if cancel.is_cancelled() {
                return NetOutcome::Cancelled;
            }
            return NetOutcome::Answer(self.primer.with_primer(&thread_id, result));
        }

        if self.host.has_vault_items()
            && VAULT_ITEM_TOOLS.contains(&tool.as_str())
            && let Err(failure) = self.host.reload_vault().await
        {
            return error(failure);
        }
        if tool == "request_takeover" || tool == "submit_secret" {
            return NetOutcome::Answer(
                self.attention
                    .surface_browser_takeover(client, request)
                    .await,
            );
        }
        if tool == "request_vault_item" {
            let params = with_owner(params, &public_thread, &agent_id);
            return match self
                .attention
                .request_vault_item(client, request, &params)
                .await
            {
                Ok(Some(result)) => NetOutcome::Answer(result),
                // A card asks the user, and the registry answers the request when the user did: nothing to send now.
                Ok(None) => NetOutcome::Cancelled,
                Err(failure) => error(failure),
            };
        }
        let params = with_owner(params, &public_thread, &agent_id);
        let call_tab = call_args
            .as_obj()
            .and_then(|a| a.at("tabId").as_str().map(str::to_string));
        if self
            .attention
            .browser_takeover_blocks(&agent_id, &public_thread, call_tab.as_deref())
        {
            return NetOutcome::Answer(
                json!({ "success": false, "contentItems": [{ "type": "inputText", "text": USER_TAKEOVER_BLOCKS }] }),
            );
        }
        if cancel.is_cancelled() {
            return NetOutcome::Cancelled;
        }
        // The card vault of the operation, once it made one: an abort asks it how the race ends.
        let vault: Mutex<Option<Arc<dyn CardVault>>> = Mutex::new(None);
        let card_vault = || vault.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let course = || card_vault().map_or(AbortCourse::Interrupt, |vault| vault.on_abort());
        let mut operation = Box::pin(self.operation(
            client, request, &agent_id, &tool, &params, cancel, &vault,
        ));
        let raced = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            result = &mut operation => Some(result),
        };
        let result = match raced {
            Some(result) => result,
            None => match course() {
                AbortCourse::Interrupt => {
                    // `Effect.onInterrupt`: the raced operation was interrupted, and its finalizers ran first. The
                    // interruption waits for a Vault write in flight (uninterruptible in the TS).
                    if let Some(vault) = card_vault() {
                        vault.interrupt().await;
                    }
                    drop(operation);
                    self.browser.end_control(&public_thread, &turn_id);
                    return NetOutcome::Cancelled;
                }
                AbortCourse::Finish { .. } => operation.await,
            },
        };
        // `if (signal?.aborted || ...) return`: an approval that ended before the abort was answered then.
        if cancel.is_cancelled() && course() != (AbortCourse::Finish { reply: true }) {
            return NetOutcome::Cancelled;
        }
        match result {
            Ok(result) => NetOutcome::Answer(self.primer.with_primer(&thread_id, result)),
            Err(failure) => error(failure),
        }
    }

    /// The raced `operation` of the TS branch; `vault` gets the card vault that it gives the browser host.
    #[allow(clippy::too_many_arguments)]
    async fn operation(
        &self,
        client: &str,
        request: &Value,
        agent_id: &str,
        tool: &str,
        params: &Value,
        cancel: &CancellationToken,
        vault: &Mutex<Option<Arc<dyn CardVault>>>,
    ) -> Result<Value, ToolError> {
        let user_control = UserControl {
            browser: self.browser.clone(),
        };
        if let Some(held) = self
            .browser
            .user_control_tab_for(params)
            .filter(|tab| !tab.is_empty())
        {
            return user_control.run(&held).await;
        }
        match tool {
            "upload_files" => self.browser.upload_files(agent_id, params).await,
            "list_logins" => self.attention.list_vault_logins(params).await,
            "list_vault_items" => self.attention.list_vault_items(params).await,
            "save_vault_item" => {
                let host = self.host.clone();
                let turn_id = params["turnId"].as_str().unwrap_or_default().to_string();
                let thread_id = params["threadId"].as_str().unwrap_or_default().to_string();
                let agent = agent_id.to_string();
                let requested =
                    move || requested_by_person(host.as_ref(), &agent, &turn_id, &thread_id);
                self.attention.save_vault_item(params, &requested).await
            }
            "delete_vault_item" => {
                self.attention
                    .delete_vault_item(client, request, cancel, params)
                    .await
            }
            _ => {
                let card_vault = self.attention.card_vault(client, request, params, cancel);
                *vault.lock().unwrap_or_else(|e| e.into_inner()) = card_vault.clone();
                let hooks = DynamicToolHooks {
                    on_user_control: user_control,
                    card_vault,
                };
                let result = self.browser.handle_dynamic_tool(params, hooks).await?;
                if tool == "list_tabs" {
                    let requesters = chrome_requesters(
                        self.host.as_ref(),
                        agent_id,
                        params["turnId"].as_str().unwrap_or_default(),
                    );
                    return Ok(with_client_tabs(
                        result,
                        self.client_browser.as_deref(),
                        &requesters,
                    ));
                }
                if tool != "screenshot" {
                    return Ok(result);
                }
                let host = self.host.clone();
                let agent = agent_id.to_string();
                let workspace = move || host.known_agent(&agent).map(|a| a.workspace_path);
                Ok(save_browser_screenshot(
                    &workspace,
                    &Js::from_option(params.get("arguments")),
                    result,
                ))
            }
        }
    }
}
