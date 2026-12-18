//! What messaging calls of the services of other owners: the agent service, the account, the host and the shell of
//! the shared registry (`codebot_app_services`), read at each call (their owners install them later than this
//! group registers).
//!
//! The registry has no method yet for some calls of the TypeScript service (asked in
//! `69bec9a41:docs/rust-migration/status/integration-health.md`, MSG3). Until the owner adds them, these calls answer what the
//! registry answers for a service that is not ready: the agent calls fail with `error.app.notReady`, and there is no
//! sidebar layout store (as a TypeScript service without one: an orchestrator is not placed in a section). Each such
//! call is marked "Not in the registry yet". The account's relay calls (routes, unlinks, the Telegram link) are
//! `CentralAuth` methods: signed out (`error.auth.hostCredentialUnavailable`) until AUTH implements them. Unit tests
//! set their answers with [`Bindings::test`].
use codebot_app_services::{AppServices, AuthRequest, ServiceError};
use codebot_messaging::service::ports::AgentInfo;
use serde_json::{Value, json};
use std::collections::HashSet;

use crate::error::{AppError, AppResult};

/// `error.auth.hostCredentialUnavailable`: the account's relay calls without the host's machine token.
pub const HOST_CREDENTIAL_UNAVAILABLE: &str = codebot_app_services::account::TEXT_HOST_CREDENTIAL_UNAVAILABLE;

/// A registry error as the error of a messaging flow (its text and reference, as `toMessagingOperationFailed` keeps
/// the cause).
pub(crate) fn service_error(error: ServiceError) -> AppError {
    AppError::with_reference(error.message, error.reference.as_deref())
}

/// The services of other owners, as messaging uses them.
pub struct Bindings {
    services: AppServices,
    #[cfg(test)]
    pub(crate) test: test::Doubles,
}

impl Bindings {
    pub fn new(services: AppServices) -> Self {
        Self {
            services,
            #[cfg(test)]
            test: test::Doubles::default(),
        }
    }

    /// The shared services (the remote servers of the `host-*` channels: `services().servers()`).
    pub fn services(&self) -> &AppServices {
        &self.services
    }

    // The agent service.

    /// `agents.listAgents()`: the ids and names.
    pub(crate) async fn agents(&self) -> AppResult<Vec<AgentInfo>> {
        let agents = self.services.agents().list_agents().await.map_err(service_error)?;
        Ok(agents
            .iter()
            .filter_map(|agent| {
                let id = agent.get("id")?.as_str()?.to_owned();
                let name = agent.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
                Some(AgentInfo { id, name })
            })
            .collect())
    }

    pub(crate) async fn agent_ids(&self) -> AppResult<HashSet<String>> {
        Ok(self.agents().await?.into_iter().map(|agent| agent.id).collect())
    }

    /// `agents.createAgentProfile(input)`: the new agent's id.
    pub(crate) async fn create_agent_profile(&self, input: Value) -> AppResult<String> {
        let agent = self.services.agents().create_agent_profile(input).await.map_err(service_error)?;
        agent
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| AppError::new("The agent service answered without an agent id."))
    }

    /// `agents.createMemory({ agentId, text })`.
    pub(crate) async fn create_memory(&self, agent_id: &str, text: &str) -> AppResult<()> {
        self.services
            .agents()
            .create_memory(json!({ "agentId": agent_id, "text": text }))
            .await
            .map(drop)
            .map_err(service_error)
    }

    /// `agents.deleteAgent(agentId)`.
    pub(crate) async fn delete_agent(&self, agent_id: &str) -> AppResult<()> {
        self.services.agents().delete_agent(agent_id).await.map_err(service_error)
    }

    /// `agents.ensureDeletable(agentId)`.
    pub(crate) async fn ensure_agent_deletable(&self, agent_id: &str) -> AppResult<()> {
        #[cfg(test)]
        if let Some(answer) = self.test.ensure_deletable(agent_id) {
            return answer;
        }
        self.services.agents().ensure_agent_deletable(agent_id).await.map_err(service_error)
    }

    /// `agents.sidebarChatIds()`.
    pub(crate) async fn sidebar_chat_ids(&self) -> AppResult<HashSet<String>> {
        #[cfg(test)]
        if let Some(ids) = self.test.sidebar_chat_ids() {
            return Ok(ids);
        }
        Ok(self.services.agents().sidebar_chat_ids().await.map_err(service_error)?.into_iter().collect())
    }

    /// The sidebar layout store (`getSnapshot`, `mutate`, `removeAgent` of `sidebar-layout-store.ts`). Not in the
    /// registry yet: none, as a TypeScript service without `sidebar`.
    pub(crate) fn sidebar(&self) -> Option<std::sync::Arc<SidebarStore>> {
        #[cfg(test)]
        if let Some(sidebar) = self.test.sidebar.lock().unwrap().clone() {
            return Some(sidebar);
        }
        None
    }

    /// `agents.respondToApproval(input, { owner: false })`.
    pub(crate) async fn respond_to_approval(&self, input: Value) -> AppResult<()> {
        #[cfg(test)]
        if let Some(answer) = self.test.threads("respondToApproval", &input) {
            return answer.map(drop);
        }
        self.services
            .agents()
            .respond_to_approval(input, Some(json!({ "owner": false })))
            .await
            .map_err(service_error)
    }

    /// `agents.approvalExecutionThreadId(requestId)`.
    pub(crate) async fn approval_execution_thread_id(&self, request_id: &Value) -> Option<String> {
        #[cfg(test)]
        if let Some(answer) = self.test.threads("approvalExecutionThreadId", request_id) {
            return answer.ok().and_then(|thread| thread.as_str().map(str::to_owned));
        }
        self.services.agents().approval_execution_thread_id(request_id.clone()).await
    }

    /// True when only the owner can answer the approval: a chat answer is refused, so the post has no buttons.
    pub(crate) async fn approval_owner_only(&self, request_id: &Value) -> bool {
        #[cfg(test)]
        if let Some(answer) = self.test.threads("approvalOwnerOnly", request_id) {
            return answer.ok().and_then(|owner| owner.as_bool()).unwrap_or(false);
        }
        self.services.agents().approval_owner_only(request_id.clone()).await
    }

    /// A call of the agent service's messaging threads (`service.messaging`): `receive`, `stop`, `mention`,
    /// `received`, `isPending`, `runningOrigin`, `teammateRequest`, `awaitsTeammate` or `noteUndelivered`, with the
    /// arguments as one JSON object (the names of `codebot_messaging::service::bridge`). Not in the registry yet: not
    /// ready.
    pub(crate) async fn threads(&self, call: &str, input: Value) -> AppResult<Value> {
        #[cfg(test)]
        if let Some(answer) = self.test.threads(call, &input) {
            return answer;
        }
        let _ = (call, input);
        Err(AppError::not_ready())
    }

    // The host and the account.

    /// `readHostId()`: `teamStore.getIdentity()?.serverId`.
    pub(crate) async fn host_id(&self) -> Option<String> {
        self.services.host().team_server_id().await
    }

    /// `signedIn()` of the relay ingress: the host has its site credential, or somebody is signed in.
    pub(crate) async fn signed_in(&self) -> bool {
        let account = self.services.account();
        if let Some(host_id) = self.host_id().await
            && account.host_site_credential(&host_id).await.is_some()
        {
            return true;
        }
        account.get_signed_in_user().await.is_ok()
    }

    /// `issueRemoteHostTicket(hostId)`: `{ ticket, signalUrl, expiresAt }`.
    pub(crate) async fn remote_host_ticket(&self, host_id: &str) -> AppResult<Value> {
        self.services.account().issue_remote_host_ticket(host_id, None).await.map_err(service_error)
    }

    /// `accountSession.requestAuthorized(path, POST json)`: the sign-in address of a Slack or Discord install
    /// (`authorizeUrl`). `what`: `Slack sign-in` or `Discord sign-in`.
    pub(crate) async fn authorize(&self, path: &str, body: &Value, what: &str) -> AppResult<String> {
        #[cfg(test)]
        if let Some(answer) = self.test.authorize(path, body) {
            return answer;
        }
        let answer = self
            .services
            .account()
            .request_authorized(path, AuthRequest::json("POST", body), None)
            .await
            .map_err(service_error)?;
        // `requiredString(decodeRecord(value, what), "authorizeUrl")`.
        let Some(record) = answer.as_object() else {
            return Err(AppError::new(format!("Invalid {what}.")));
        };
        match record.get("authorizeUrl") {
            Some(Value::String(url)) => Ok(url.clone()),
            _ => Err(AppError::new("Invalid authorizeUrl.")),
        }
    }

    /// `issueSlackRoute`, `issueDiscordRoute`, `issueWebhookRoute` and `issueTelegramRoute` of the relay socket
    /// (`route`: `slack`, `discord`, `webhook`, `telegram`): Slack and Telegram `{ ticket, ids }`, the others the
    /// ticket. The GitHub route is [`crate::github::GitHubRelay::issue_route`] (it needs the GitHub token).
    pub(crate) async fn route(&self, route: &str, host_id: &str) -> AppResult<Value> {
        #[cfg(test)]
        if let Some(answer) = self.test.route(route, host_id) {
            return answer;
        }
        let account = self.services.account();
        match route {
            "slack" => account.issue_slack_route(host_id).await,
            "telegram" => account.issue_telegram_route(host_id).await,
            "discord" => account.issue_discord_route(host_id).await.map(Value::String),
            "webhook" => account.issue_webhook_route(host_id).await.map(Value::String),
            _ => return Err(AppError::new(format!("Unknown relay route {route}."))),
        }
        .map_err(service_error)
    }

    /// `issueGitHubRoute(hostId, githubToken, repositories)`: `GitHubRouteTicket` (`{ ticket, repositories }`).
    pub(crate) async fn github_route(&self, host_id: &str, token: &str, repositories: &[String]) -> AppResult<Value> {
        #[cfg(test)]
        if let Some(answer) = self.test.route("github", host_id) {
            return answer;
        }
        self.services.account().issue_github_route(host_id, token, repositories).await.map_err(service_error)
    }

    /// `unlinkSlackWorkspace`, `unlinkDiscordGuild`, `unlinkTelegramChat` (`what`: `slack`, `discord`, `telegram`).
    pub(crate) async fn unlink(&self, what: &str, host_id: &str, id: &str) -> AppResult<()> {
        #[cfg(test)]
        if let Some(answer) = self.test.unlink(what, host_id, id) {
            return answer;
        }
        let account = self.services.account();
        match what {
            "slack" => account.unlink_slack_workspace(host_id, id).await,
            "discord" => account.unlink_discord_guild(host_id, id).await,
            "telegram" => account.unlink_telegram_chat(host_id, id).await,
            _ => return Err(AppError::new(format!("Unknown relay link {what}."))),
        }
        .map_err(service_error)
    }

    /// `createTelegramLink(hostId)`: `{ botUsername, code }`.
    pub(crate) async fn create_telegram_link(&self, host_id: &str) -> AppResult<Value> {
        #[cfg(test)]
        if let Some(answer) = self.test.telegram_link(host_id) {
            return answer;
        }
        self.services.account().create_telegram_link(host_id).await.map_err(service_error)
    }

    // The shell.

    /// `openLink(url)`: the page of an install or a link.
    pub(crate) async fn open_link(&self, url: &str) -> AppResult<()> {
        #[cfg(test)]
        if let Some(answer) = self.test.open(url) {
            return answer;
        }
        self.services.shell().open_link(url).await.map_err(service_error)
    }
}

/// The sidebar layout store as messaging uses it (`Pick<SidebarLayoutStore, "getSnapshot" | "mutate" |
/// "removeAgent">`; snapshots are `SidebarLayoutSnapshot` as JSON). The app has none in Rust yet, so there is no value
/// of this type outside the unit tests.
#[cfg(not(test))]
pub(crate) enum SidebarStore {}

#[cfg(not(test))]
impl SidebarStore {
    pub(crate) fn snapshot(&self) -> Value {
        match *self {}
    }
    pub(crate) fn mutate(&self, _action: Value, _agent_ids: &HashSet<String>) -> AppResult<Value> {
        match *self {}
    }
    pub(crate) fn remove_agent(&self, _agent_id: &str) -> AppResult<Value> {
        match *self {}
    }
}

#[cfg(test)]
pub(crate) use test::FakeSidebar as SidebarStore;

#[cfg(test)]
pub(crate) mod test {
    //! The answers of the calls that the registry has no method for yet, for unit tests.
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    type Answer<T> = Arc<dyn Fn(&str, &str) -> AppResult<T> + Send + Sync>;

    /// The answers of the test doubles, by call.
    #[derive(Default)]
    #[allow(clippy::type_complexity)]
    pub(crate) struct Doubles {
        pub deletable: Mutex<HashMap<String, AppResult<()>>>,
        /// The answer for an agent that `deletable` does not name.
        pub deletes: Mutex<Option<Arc<dyn Fn(&str) -> AppResult<()> + Send + Sync>>>,
        pub chat_ids: Mutex<Option<HashSet<String>>>,
        pub sidebar: Mutex<Option<Arc<FakeSidebar>>>,
        pub authorize: Mutex<Option<Arc<dyn Fn(&str, &Value) -> AppResult<String> + Send + Sync>>>,
        pub routes: Mutex<Option<Answer<Value>>>,
        pub unlinks: Mutex<Option<Arc<dyn Fn(&str, &str, &str) -> AppResult<()> + Send + Sync>>>,
        pub telegram_links: Mutex<Option<Arc<dyn Fn(&str) -> AppResult<Value> + Send + Sync>>>,
        pub opens: Mutex<Option<Arc<dyn Fn(&str) -> AppResult<()> + Send + Sync>>>,
        pub threads: Mutex<Option<Arc<dyn Fn(&str, &Value) -> AppResult<Value> + Send + Sync>>>,
        /// Notes of calls that have no double of their own (the relayed installs a page remembers).
        pub notes: Mutex<Option<Arc<dyn Fn(Value) + Send + Sync>>>,
    }

    /// A sidebar layout: `{ sections: [{ id, name }], agentAssignments: { agentId: sectionId } }`, and the actions it
    /// got.
    #[derive(Default)]
    pub(crate) struct FakeSidebar {
        pub layout: Mutex<Value>,
        pub actions: Mutex<Vec<Value>>,
        pub fails: Mutex<Option<AppError>>,
    }

    impl FakeSidebar {
        pub(crate) fn snapshot(&self) -> Value {
            self.layout.lock().unwrap().clone()
        }

        pub(crate) fn mutate(&self, action: Value, _agent_ids: &HashSet<String>) -> AppResult<Value> {
            self.actions.lock().unwrap().push(action.clone());
            if let Some(error) = self.fails.lock().unwrap().clone() {
                return Err(error);
            }
            let mut layout = self.layout.lock().unwrap();
            if layout.is_null() {
                *layout = json!({ "sections": [], "agentAssignments": {} });
            }
            match action["type"].as_str() {
                Some("create") => {
                    let id = format!("section-{}", layout["sections"].as_array().map_or(0, Vec::len) + 1);
                    layout["sections"].as_array_mut().unwrap().push(json!({ "id": id, "name": action["name"] }));
                    layout["agentAssignments"][action["agentId"].as_str().unwrap()] = json!(id);
                }
                Some("assign") => {
                    layout["agentAssignments"][action["agentId"].as_str().unwrap()] = action["sectionId"].clone();
                }
                Some("delete") => {
                    let section = action["sectionId"].clone();
                    layout["sections"].as_array_mut().unwrap().retain(|s| s["id"] != section);
                }
                _ => {}
            }
            Ok(layout.clone())
        }

        pub(crate) fn remove_agent(&self, agent_id: &str) -> AppResult<Value> {
            self.actions.lock().unwrap().push(json!({ "type": "removeAgent", "agentId": agent_id }));
            let mut layout = self.layout.lock().unwrap();
            if let Some(assignments) = layout["agentAssignments"].as_object_mut() {
                assignments.remove(agent_id);
            }
            Ok(layout.clone())
        }
    }

    impl Doubles {
        pub(crate) fn ensure_deletable(&self, agent_id: &str) -> Option<AppResult<()>> {
            if let Some(answer) = self.deletable.lock().unwrap().get(agent_id).cloned() {
                return Some(answer);
            }
            let answer = self.deletes.lock().unwrap().clone()?;
            Some(answer(agent_id))
        }
        pub(crate) fn sidebar_chat_ids(&self) -> Option<HashSet<String>> {
            self.chat_ids.lock().unwrap().clone()
        }
        pub(crate) fn authorize(&self, path: &str, body: &Value) -> Option<AppResult<String>> {
            let answer = self.authorize.lock().unwrap().clone()?;
            Some(answer(path, body))
        }
        pub(crate) fn route(&self, route: &str, host_id: &str) -> Option<AppResult<Value>> {
            let answer = self.routes.lock().unwrap().clone()?;
            Some(answer(route, host_id))
        }
        pub(crate) fn unlink(&self, what: &str, host_id: &str, id: &str) -> Option<AppResult<()>> {
            let answer = self.unlinks.lock().unwrap().clone()?;
            Some(answer(what, host_id, id))
        }
        pub(crate) fn telegram_link(&self, host_id: &str) -> Option<AppResult<Value>> {
            let answer = self.telegram_links.lock().unwrap().clone()?;
            Some(answer(host_id))
        }
        pub(crate) fn threads(&self, call: &str, input: &Value) -> Option<AppResult<Value>> {
            let answer = self.threads.lock().unwrap().clone()?;
            Some(answer(call, input))
        }
        pub(crate) fn open(&self, url: &str) -> Option<AppResult<()>> {
            let answer = self.opens.lock().unwrap().clone()?;
            Some(answer(url))
        }
        pub(crate) fn note(&self, note: Value) {
            let notes = self.notes.lock().unwrap().clone();
            if let Some(notes) = notes {
                notes(note);
            }
        }
    }
}
