//! The `remote` branches of `agentMemories`, `channelMemories` and `sharedTables` (`memory-handlers.ts`,
//! `channel-memory-handlers.ts`, `shared-table-handlers.ts`): a call for another server goes to its team API through
//! `context.services.servers()`, with the routes, capability checks, answer checks and texts of the TypeScript
//! handlers and of `@codebot/team-client` (`readAgentMemories`, `readAgentMemorySelection`,
//! `setAgentMemoryInclusion`). The payload is checked first, as `scopedHandler` does for both branches.
//!
//! An answer that a check refuses fails as `RemoteServerClient` makes it fail (`error.remote.unsafeData`, reference
//! `code/protocol_error`).
use super::texts::source_text;
use super::{Failure, inputs};
use codebot_app_services::servers::{Decoder, RemoteRequestInit, TEXT_UNSAFE_DATA};
use codebot_app_services::{AppServices, ServiceError};
use codebot_runtime::js_text::utf16_len;
use codebot_servers::urls::encode_uri_component;
use serde_json::{Map, Value, json};
use std::cmp::Ordering;

/// `AGENT_MEMORIES_CAPABILITY`.
const AGENT_MEMORIES_CAPABILITY: &str = "agent-memories-v1";
const AGENT_MEMORIES_PAGE_ROUTE: &str = "/v1/agent-memories/page";
const AGENT_MEMORIES_PAGE_SIZE: usize = 256;
const AGENT_MEMORY_SELECTION_PAGE_ROUTE: &str = "/v1/agent-memories/selection";
const AGENT_MEMORY_INCLUSION_ROUTE: &str = "/v1/agent-memories/inclusion";
/// `CHANNEL_ROUTES` (`channels-v1`).
const CHANNEL_MEMORIES: &str = "/v1/channels/memories";
const CHANNEL_MEMORY_CREATE: &str = "/v1/channels/memories/create";
const CHANNEL_MEMORY_UPDATE: &str = "/v1/channels/memories/update";
const CHANNEL_MEMORY_DELETE: &str = "/v1/channels/memories/delete";
const CHANNEL_MEMORY_CLEAR: &str = "/v1/channels/memories/clear";
/// `SHARED_TABLES_CAPABILITY` and `SHARED_TABLES_ROUTES`.
const SHARED_TABLES_CAPABILITY: &str = "shared-tables-v1";
const SHARED_TABLES_LIST: &str = "/v1/admin/shared-tables/list";
const SHARED_TABLES_DELETE: &str = "/v1/admin/shared-tables/delete";
/// `MEMORY_SITE_MAX_LENGTH`.
const MEMORY_SITE: usize = 253;
/// `AgentMemorySelectionState.budgetBytes`.
const SELECTION_BUDGET: f64 = 8192.0;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// The channels of this module.
pub const METHODS: &[&str] = &[
    "agent:get-memory-selection",
    "agent:set-memory-inclusion",
    "agent:list-memories",
    "agent:create-memory",
    "agent:update-memory",
    "agent:delete-memory",
    "agent:clear-memories",
    "agent:channel-memories:list",
    "agent:channel-memories:create",
    "agent:channel-memories:update",
    "agent:channel-memories:delete",
    "agent:channel-memories:clear",
    "shared:list-tables",
    "shared:delete-table",
];

/// `TEAM_API_ROUTES.agent.memories(agentId)`.
fn memories_route(agent: &str) -> String {
    format!("/v1/agents/{}/memories", encode_uri_component(agent))
}

/// `TEAM_API_ROUTES.agent.memory(agentId, memoryId)`.
fn memory_route(agent: &str, memory: &str) -> String {
    format!("/v1/agents/{}/memories/{}", encode_uri_component(agent), encode_uri_component(memory))
}

/// The failure of a refused answer (`decodeOrProtocolError`).
fn unsafe_data() -> Failure {
    ServiceError::with_reference(TEXT_UNSAFE_DATA, "code/protocol_error").into()
}

fn text_within(value: Option<&Value>, maximum: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| !text.is_empty() && utf16_len(text) <= maximum)
}

/// `isMemoryEntry`.
fn is_memory_entry(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    text_within(record.get("id"), inputs::IDENTIFIER)
        && text_within(record.get("text"), inputs::MEMORY_TEXT)
        && matches!(record.get("origin").and_then(Value::as_str), Some("automatic" | "manual"))
        && record.get("sourceTurnId").is_some_and(|turn| turn.is_null() || text_within(Some(turn), inputs::IDENTIFIER))
        && record.get("createdAt").is_some_and(Value::is_string)
        && record.get("updatedAt").is_some_and(Value::is_string)
        && record.get("site").is_none_or(|site| text_within(Some(site), MEMORY_SITE))
}

/// `isAgentMemory`.
fn is_agent_memory(value: &Value) -> bool {
    is_memory_entry(value) && text_within(value.get("agentId"), inputs::IDENTIFIER)
}

/// `isChannelMemory`.
fn is_channel_memory(value: &Value) -> bool {
    is_memory_entry(value) && text_within(value.get("channelId"), inputs::IDENTIFIER)
}

/// `Number.isSafeInteger(value) && value >= 0`.
fn count(value: Option<&Value>) -> Option<f64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number)).then_some(number)
}

/// `isAgentMemorySelection`.
fn is_selection(value: &Value) -> bool {
    value.is_object()
        && text_within(value.get("memoryId"), inputs::IDENTIFIER)
        && matches!(value.get("inclusion").and_then(Value::as_str), Some("essential" | "searchable"))
        && value.get("userControlled").is_some_and(Value::is_boolean)
        && count(value.get("revision")).is_some()
}

/// `isAgentMemorySelectionState`.
fn is_selection_state(value: &Value) -> bool {
    let Some(selections) = value.get("selections").and_then(Value::as_array) else { return false };
    let mut ids = std::collections::HashSet::new();
    let used = count(value.get("usedBytes"));
    selections.iter().all(is_selection)
        && selections.iter().all(|entry| ids.insert(entry["memoryId"].as_str().unwrap_or_default()))
        && used.is_some()
        && value.get("budgetBytes").and_then(Value::as_f64) == Some(SELECTION_BUDGET)
        && used.is_some_and(|used| used <= SELECTION_BUDGET)
}

/// `isSharedTable`.
fn is_shared_table(value: &Value) -> bool {
    let Some(record) = value.as_object() else { return false };
    text_within(record.get("name"), inputs::SHARED_TABLE_NAME)
        && record.get("ownerAgentId").is_some_and(|owner| {
            owner.is_null() || owner.as_str().is_some_and(|owner| utf16_len(owner) <= inputs::IDENTIFIER)
        })
        && record.get("rowCount").is_some_and(|rows| rows.is_null() || rows.as_f64().is_some_and(f64::is_finite))
}

fn every(value: &Value, check: fn(&Value) -> bool) -> Result<Value, String> {
    match value.as_array() {
        Some(items) if items.iter().all(check) => Ok(value.clone()),
        _ => Err("Invalid list.".to_owned()),
    }
}

fn decode_agent_memory(value: &Value) -> Result<Value, String> {
    if is_agent_memory(value) { Ok(value.clone()) } else { Err("Invalid remote agent memory.".to_owned()) }
}

fn decode_agent_memories(value: &Value) -> Result<Value, String> {
    every(value, is_agent_memory)
}

fn decode_channel_memory(value: &Value) -> Result<Value, String> {
    if is_channel_memory(value) { Ok(value.clone()) } else { Err("Invalid channel memory response.".to_owned()) }
}

fn decode_channel_memories(value: &Value) -> Result<Value, String> {
    every(value, is_channel_memory)
}

fn decode_tables(value: &Value) -> Result<Value, String> {
    every(value, is_shared_table)
}

/// `decodeVoid`: no data.
fn decode_void(value: &Value) -> Result<Value, String> {
    if value.is_null() { Ok(Value::Null) } else { Err("The remote server returned data.".to_owned()) }
}

/// `acceptEmpty` / `ignoreResponse`: any answer, read as nothing.
fn accept_empty(_value: &Value) -> Result<Value, String> {
    Ok(Value::Null)
}

/// A memory page (`{ memories, nextCursor }`) without the checks that depend on the call (agent, cursor).
fn decode_memory_page(value: &Value) -> Result<Value, String> {
    let record = value.as_object().ok_or("Invalid memory page.")?;
    let cursor = record.get("nextCursor").ok_or("Invalid memory page.")?;
    if !(cursor.is_null() || cursor.is_string()) {
        return Err("Invalid memory page.".to_owned());
    }
    decode_agent_memories(record.get("memories").unwrap_or(&Value::Null))?;
    Ok(value.clone())
}

/// A selection page without the checks that depend on the call.
fn decode_selection_page(value: &Value) -> Result<Value, String> {
    let cursor = value.get("nextCursor").ok_or("Invalid selection page.")?;
    if !is_selection_state(value) || !(cursor.is_null() || cursor.is_string()) || !value["agentId"].is_string() {
        return Err("Invalid selection page.".to_owned());
    }
    Ok(value.clone())
}

/// JavaScript's `<` on strings: UTF-16 code units.
fn js_compare(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

/// The page cursor rules of `readAgentMemories` and `readAgentMemorySelection`: at most a page, ids ascending after
/// the cursor, and the next cursor is the last id.
fn page_in_order(ids: &[&str], after: Option<&str>, next: Option<&str>) -> bool {
    if ids.len() > AGENT_MEMORIES_PAGE_SIZE {
        return false;
    }
    let mut previous = after;
    for id in ids {
        if previous.is_some_and(|previous| js_compare(id, previous) != Ordering::Greater) {
            return false;
        }
        previous = Some(id);
    }
    next.is_none_or(|next| ids.last() == Some(&next))
}

/// The remote calls of the agent data channels of one app.
pub struct RemoteGroups {
    services: AppServices,
}

impl RemoteGroups {
    pub fn new(services: AppServices) -> Self {
        Self { services }
    }

    /// The server of a call of [`METHODS`] when it is another server, after the payload check of the channel (the same
    /// check and text as the local branch). `Ok(None)`: this computer.
    fn route<T>(params: &Value, parse: impl FnOnce(&Value) -> inputs::Checked<T>) -> Result<Option<(String, T)>, Failure> {
        let (server, payload) = inputs::agent_request(params, parse).map_err(Failure::plain)?;
        Ok((server != inputs::LOCAL_SERVER_ID).then_some((server, payload)))
    }

    /// Answers a call for another server; `None` for a call of this computer (or a name that is not one of
    /// [`METHODS`]), which the local branch answers.
    pub async fn call(&self, method: &str, params: &Value) -> Option<Result<Value, Failure>> {
        let routed = match self.routed(method, params) {
            Ok(Some(routed)) => routed,
            Ok(None) => return None,
            Err(failure) => return Some(Err(failure)),
        };
        Some(self.answer(method, routed).await)
    }

    /// The server and the checked payload (as JSON) of a call for another server.
    fn routed(&self, method: &str, params: &Value) -> Result<Option<(String, Value)>, Failure> {
        let text = |payload: inputs::MemoryText, owner: &str| {
            let mut body = Map::new();
            body.insert(owner.to_owned(), json!(payload.owner));
            if let Some(memory) = payload.memory_id {
                body.insert("memoryId".to_owned(), json!(memory));
            }
            body.insert("text".to_owned(), json!(payload.text));
            Value::Object(body)
        };
        let reference = |payload: inputs::MemoryRef, owner: &str| json!({ owner: payload.owner, "memoryId": payload.memory_id });
        Ok(match method {
            "agent:get-memory-selection" | "agent:list-memories" | "agent:clear-memories" => {
                Self::route(params, inputs::agent_id)?.map(|(server, agent)| (server, json!(agent)))
            }
            "agent:channel-memories:list" | "agent:channel-memories:clear" => {
                Self::route(params, inputs::channel_id)?.map(|(server, channel)| (server, json!(channel)))
            }
            "agent:set-memory-inclusion" => Self::route(params, inputs::set_memory_inclusion)?.map(|(server, (agent, changes))| {
                let changes: Vec<Value> = changes
                    .into_iter()
                    .map(|change| {
                        json!({ "memoryId": change.memory_id, "inclusion": change.inclusion, "expectedRevision": change.expected_revision })
                    })
                    .collect();
                (server, json!({ "agentId": agent, "changes": changes }))
            }),
            "agent:create-memory" => Self::route(params, |payload| inputs::create_memory(payload, "agentId"))?
                .map(|(server, payload)| (server, text(payload, "agentId"))),
            "agent:update-memory" => Self::route(params, |payload| inputs::update_memory(payload, "agentId"))?
                .map(|(server, payload)| (server, text(payload, "agentId"))),
            "agent:delete-memory" => Self::route(params, |payload| inputs::delete_memory(payload, "agentId"))?
                .map(|(server, payload)| (server, reference(payload, "agentId"))),
            "agent:channel-memories:create" => Self::route(params, |payload| inputs::create_memory(payload, "channelId"))?
                .map(|(server, payload)| (server, text(payload, "channelId"))),
            "agent:channel-memories:update" => Self::route(params, |payload| inputs::update_memory(payload, "channelId"))?
                .map(|(server, payload)| (server, text(payload, "channelId"))),
            "agent:channel-memories:delete" => Self::route(params, |payload| inputs::delete_memory(payload, "channelId"))?
                .map(|(server, payload)| (server, reference(payload, "channelId"))),
            "shared:list-tables" => {
                let server = inputs::agent_scope(params).map_err(Failure::plain)?;
                (server != inputs::LOCAL_SERVER_ID).then_some((server, Value::Null))
            }
            // `guardedDecoder` gives the payload itself, so the host gets it as the renderer sent it.
            "shared:delete-table" => Self::route(params, inputs::delete_shared_table)?
                .map(|(server, _)| (server, params.get("payload").cloned().unwrap_or(Value::Null))),
            _ => None,
        })
    }

    async fn supports(&self, server: &str, capability: &str) -> bool {
        self.services.servers().supports_capability(server, capability).await
    }

    async fn request(&self, server: &str, path: &str, init: RemoteRequestInit, decode: Decoder) -> Result<Value, Failure> {
        Ok(self.services.servers().request_decoded(server, path, init, decode).await?)
    }

    async fn post(&self, server: &str, path: &str, body: Value, decode: Decoder) -> Result<Value, Failure> {
        self.request(server, path, RemoteRequestInit::post(body), decode).await
    }

    fn with(method: &str, body: Option<Value>) -> RemoteRequestInit {
        RemoteRequestInit { method: Some(method.to_owned()), body, timeout_ms: None }
    }

    async fn answer(&self, method: &str, (server, input): (String, Value)) -> Result<Value, Failure> {
        let server = server.as_str();
        match method {
            "agent:get-memory-selection" => {
                let agent = input.as_str().unwrap_or_default();
                let supported = self.supports(server, AGENT_MEMORIES_CAPABILITY).await;
                if !supported {
                    return Ok(Value::Null);
                }
                self.selection(server, agent).await
            }
            "agent:set-memory-inclusion" => {
                self.post(server, AGENT_MEMORY_INCLUSION_ROUTE, input.clone(), accept_empty).await?;
                self.selection(server, input["agentId"].as_str().unwrap_or_default()).await
            }
            "agent:list-memories" => {
                let agent = input.as_str().unwrap_or_default();
                if self.supports(server, AGENT_MEMORIES_CAPABILITY).await {
                    self.memory_pages(server, agent).await
                } else {
                    let memories = self.request(server, &memories_route(agent), RemoteRequestInit::default(), decode_agent_memories).await?;
                    Self::owned_by(&memories, agent)?;
                    Ok(memories)
                }
            }
            "agent:create-memory" => {
                let route = memories_route(input["agentId"].as_str().unwrap_or_default());
                self.post(server, &route, json!({ "text": input["text"] }), decode_agent_memory).await
            }
            "agent:update-memory" => {
                let route = memory_route(input["agentId"].as_str().unwrap_or_default(), input["memoryId"].as_str().unwrap_or_default());
                self.request(server, &route, Self::with("PATCH", Some(json!({ "text": input["text"] }))), decode_agent_memory).await
            }
            "agent:delete-memory" => {
                let route = memory_route(input["agentId"].as_str().unwrap_or_default(), input["memoryId"].as_str().unwrap_or_default());
                self.request(server, &route, Self::with("DELETE", None), decode_void).await
            }
            "agent:clear-memories" => {
                let route = memories_route(input.as_str().unwrap_or_default());
                self.request(server, &route, Self::with("DELETE", None), decode_void).await
            }
            "agent:channel-memories:list" => {
                self.post(server, CHANNEL_MEMORIES, json!({ "channelId": input }), decode_channel_memories).await
            }
            "agent:channel-memories:create" => self.post(server, CHANNEL_MEMORY_CREATE, input, decode_channel_memory).await,
            "agent:channel-memories:update" => self.post(server, CHANNEL_MEMORY_UPDATE, input, decode_channel_memory).await,
            "agent:channel-memories:delete" => self.post(server, CHANNEL_MEMORY_DELETE, input, decode_void).await,
            "agent:channel-memories:clear" => {
                self.post(server, CHANNEL_MEMORY_CLEAR, json!({ "channelId": input }), decode_void).await
            }
            "shared:list-tables" => {
                if !self.supports(server, SHARED_TABLES_CAPABILITY).await {
                    return Ok(json!([]));
                }
                self.post(server, SHARED_TABLES_LIST, json!({}), decode_tables).await
            }
            "shared:delete-table" => {
                if !self.supports(server, SHARED_TABLES_CAPABILITY).await {
                    return Err(Failure::plain(source_text("error.backend.sharedDataLocalOnly", &[])));
                }
                self.post(server, SHARED_TABLES_DELETE, input, accept_empty).await
            }
            _ => Err(Failure::plain(format!("Unknown agent data channel {method}."))),
        }
    }

    /// `value.some((memory) => memory.agentId !== agentId)` refuses the list.
    fn owned_by(memories: &Value, agent: &str) -> Result<(), Failure> {
        let items = memories.as_array().map(Vec::as_slice).unwrap_or_default();
        if items.iter().all(|memory| memory["agentId"] == agent) { Ok(()) } else { Err(unsafe_data()) }
    }

    /// `readAgentMemories(request, agentId, true)`: every page, then newest first (`updatedAt`, then `id`).
    async fn memory_pages(&self, server: &str, agent: &str) -> Result<Value, Failure> {
        let mut memories: Vec<Value> = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let body = json!({ "agentId": agent, "after": after });
            let page = self.post(server, AGENT_MEMORIES_PAGE_ROUTE, body, decode_memory_page).await?;
            let entries = page["memories"].as_array().cloned().unwrap_or_default();
            Self::owned_by(&page["memories"], agent)?;
            let ids: Vec<&str> = entries.iter().map(|entry| entry["id"].as_str().unwrap_or_default()).collect();
            let next = page["nextCursor"].as_str().map(str::to_owned);
            if !page_in_order(&ids, after.as_deref(), next.as_deref()) {
                return Err(unsafe_data());
            }
            memories.extend(entries);
            after = next;
            if after.is_none() {
                break;
            }
        }
        memories.sort_by(|left, right| {
            let (left_at, right_at) = (left["updatedAt"].as_str().unwrap_or_default(), right["updatedAt"].as_str().unwrap_or_default());
            js_compare(right_at, left_at)
                .then_with(|| js_compare(left["id"].as_str().unwrap_or_default(), right["id"].as_str().unwrap_or_default()))
        });
        Ok(Value::Array(memories))
    }

    /// `readAgentMemorySelection(request, agentId, true)`: every page.
    async fn selection(&self, server: &str, agent: &str) -> Result<Value, Failure> {
        let mut selections: Vec<Value> = Vec::new();
        let (mut used, mut budget);
        let mut after: Option<String> = None;
        loop {
            let body = json!({ "agentId": agent, "after": after });
            let page = self.post(server, AGENT_MEMORY_SELECTION_PAGE_ROUTE, body, decode_selection_page).await?;
            if page["agentId"] != agent {
                return Err(unsafe_data());
            }
            let entries = page["selections"].as_array().cloned().unwrap_or_default();
            let ids: Vec<&str> = entries.iter().map(|entry| entry["memoryId"].as_str().unwrap_or_default()).collect();
            let next = page["nextCursor"].as_str().map(str::to_owned);
            if !page_in_order(&ids, after.as_deref(), next.as_deref()) {
                return Err(unsafe_data());
            }
            selections.extend(entries);
            used = page["usedBytes"].clone();
            budget = page["budgetBytes"].clone();
            after = next;
            if after.is_none() {
                break;
            }
        }
        Ok(json!({ "selections": selections, "usedBytes": used, "budgetBytes": budget }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::RemoteServers;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Remote {
        capabilities: Mutex<Vec<&'static str>>,
        answers: Mutex<HashMap<String, Vec<Value>>>,
        calls: Mutex<Vec<(String, Option<String>, Option<Value>)>>,
    }

    impl Remote {
        fn answer(&self, path: &str, value: Value) {
            self.answers.lock().unwrap().entry(path.to_owned()).or_default().push(value);
        }
    }

    #[async_trait]
    impl RemoteServers for Remote {
        async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
            server_id == "s1" && self.capabilities.lock().unwrap().contains(&capability)
        }
        async fn request(&self, _server: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
            self.calls.lock().unwrap().push((path.to_owned(), init.method, init.body));
            let mut answers = self.answers.lock().unwrap();
            match answers.get_mut(path) {
                Some(list) if !list.is_empty() => Ok(list.remove(0)),
                _ => Ok(Value::Null),
            }
        }
    }

    fn setup() -> (RemoteGroups, Arc<Remote>) {
        let services = AppServices::default();
        let remote = Arc::new(Remote::default());
        services.install_servers(remote.clone());
        (RemoteGroups::new(services), remote)
    }

    fn memory(id: &str, updated: &str) -> Value {
        json!({ "id": id, "agentId": "a1", "text": "t", "origin": "manual", "sourceTurnId": null, "createdAt": "c", "updatedAt": updated })
    }

    async fn call(groups: &RemoteGroups, method: &str, payload: Value) -> Option<Result<Value, Failure>> {
        groups.call(method, &json!({ "serverId": "s1", "payload": payload })).await
    }

    #[tokio::test]
    async fn this_computer_and_bad_payloads_stay_local_or_fail_first() {
        let (groups, remote) = setup();
        assert!(groups.call("agent:list-memories", &json!({ "serverId": "local", "payload": "a1" })).await.is_none());
        let bad = call(&groups, "agent:create-memory", json!({ "agentId": "a1" })).await.unwrap().unwrap_err();
        assert_eq!(bad.message, "text is required.");
        assert!(remote.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn memories_of_an_old_host_and_paged_memories_of_a_new_one() {
        let (groups, remote) = setup();
        remote.answer("/v1/agents/a1/memories", json!([memory("m1", "1")]));
        assert_eq!(call(&groups, "agent:list-memories", json!("a1")).await.unwrap().unwrap(), json!([memory("m1", "1")]));
        assert_eq!(remote.calls.lock().unwrap()[0], ("/v1/agents/a1/memories".to_owned(), None, None));
        remote.capabilities.lock().unwrap().push(AGENT_MEMORIES_CAPABILITY);
        remote.answer(AGENT_MEMORIES_PAGE_ROUTE, json!({ "memories": [memory("m1", "1"), memory("m2", "3")], "nextCursor": "m2" }));
        remote.answer(AGENT_MEMORIES_PAGE_ROUTE, json!({ "memories": [memory("m3", "2")], "nextCursor": null }));
        let listed = call(&groups, "agent:list-memories", json!("a1")).await.unwrap().unwrap();
        assert_eq!(listed, json!([memory("m2", "3"), memory("m3", "2"), memory("m1", "1")]));
        let bodies: Vec<Value> = remote.calls.lock().unwrap()[1..].iter().map(|call| call.2.clone().unwrap()).collect();
        assert_eq!(bodies, [json!({ "agentId": "a1", "after": null }), json!({ "agentId": "a1", "after": "m2" })]);
        remote.answer(AGENT_MEMORIES_PAGE_ROUTE, json!({ "memories": [memory("m2", "1"), memory("m1", "1")], "nextCursor": null }));
        let refused = call(&groups, "agent:list-memories", json!("a1")).await.unwrap().unwrap_err();
        assert_eq!((refused.message.as_str(), refused.reference.as_deref()), (TEXT_UNSAFE_DATA, Some("code/protocol_error")));
    }

    #[tokio::test]
    async fn the_selection_needs_the_capability_and_a_change_reads_it_again() {
        let (groups, remote) = setup();
        assert_eq!(call(&groups, "agent:get-memory-selection", json!("a1")).await.unwrap().unwrap(), Value::Null);
        remote.capabilities.lock().unwrap().push(AGENT_MEMORIES_CAPABILITY);
        let selection = json!({ "memoryId": "m1", "inclusion": "essential", "userControlled": true, "revision": 2 });
        remote.answer(
            AGENT_MEMORY_SELECTION_PAGE_ROUTE,
            json!({ "agentId": "a1", "selections": [selection], "usedBytes": 10, "budgetBytes": 8192, "nextCursor": null }),
        );
        let change = json!({ "agentId": "a1", "changes": [{ "memoryId": "m1", "inclusion": "essential", "expectedRevision": 1 }] });
        let state = call(&groups, "agent:set-memory-inclusion", change.clone()).await.unwrap().unwrap();
        assert_eq!(state, json!({ "selections": [selection], "usedBytes": 10, "budgetBytes": 8192 }));
        let calls = remote.calls.lock().unwrap().clone();
        assert_eq!(calls[0], (AGENT_MEMORY_INCLUSION_ROUTE.to_owned(), Some("POST".to_owned()), Some(change)));
    }

    #[tokio::test]
    async fn changes_use_the_agent_and_channel_routes() {
        let (groups, remote) = setup();
        remote.answer("/v1/agents/a%2F1/memories/m%201", memory("m1", "1"));
        call(&groups, "agent:update-memory", json!({ "agentId": "a/1", "memoryId": "m 1", "text": "x", "extra": 1 }))
            .await
            .unwrap()
            .unwrap();
        call(&groups, "agent:clear-memories", json!("a1")).await.unwrap().unwrap();
        call(&groups, "agent:channel-memories:delete", json!({ "channelId": "c1", "memoryId": "m1" })).await.unwrap().unwrap();
        let calls = remote.calls.lock().unwrap().clone();
        assert_eq!(calls[0], ("/v1/agents/a%2F1/memories/m%201".to_owned(), Some("PATCH".to_owned()), Some(json!({ "text": "x" }))));
        assert_eq!(calls[1], ("/v1/agents/a1/memories".to_owned(), Some("DELETE".to_owned()), None));
        assert_eq!(
            calls[2],
            (CHANNEL_MEMORY_DELETE.to_owned(), Some("POST".to_owned()), Some(json!({ "channelId": "c1", "memoryId": "m1" })))
        );
        remote.answer(CHANNEL_MEMORY_CREATE, json!({ "id": "m1" }));
        let refused = call(&groups, "agent:channel-memories:create", json!({ "channelId": "c1", "text": "x" })).await;
        assert_eq!(refused.unwrap().unwrap_err().message, TEXT_UNSAFE_DATA);
    }

    #[tokio::test]
    async fn shared_tables_of_a_host_without_them() {
        let (groups, remote) = setup();
        assert_eq!(call(&groups, "shared:list-tables", Value::Null).await.unwrap().unwrap(), json!([]));
        let refused = call(&groups, "shared:delete-table", json!({ "name": "t" })).await.unwrap().unwrap_err();
        assert_eq!(refused.message, "Shared data is managed on the computer that runs these agents.");
        remote.capabilities.lock().unwrap().push(SHARED_TABLES_CAPABILITY);
        let table = json!({ "name": "t".repeat(100), "ownerAgentId": null, "rowCount": 3 });
        remote.answer(SHARED_TABLES_LIST, json!([table]));
        assert_eq!(call(&groups, "shared:list-tables", Value::Null).await.unwrap().unwrap(), json!([table]));
        call(&groups, "shared:delete-table", json!({ "name": "t" })).await.unwrap().unwrap();
        assert_eq!(remote.calls.lock().unwrap()[1].2, Some(json!({ "name": "t" })));
    }
}
