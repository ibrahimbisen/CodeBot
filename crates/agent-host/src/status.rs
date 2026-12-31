//! The provider status and runtime snapshot channels: `agent:get-status`, `agent:get-runtime-snapshot` and
//! `agent:list-models` (`src/main/ipc/agent-handlers.ts`, local branch), with `AgentService.getStatus`,
//! `getRuntimeSnapshot` (`src/backend/agent/runtime-snapshot.ts`) and `listModels`.
//!
//! Owner: AGENT-PROV. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core). `agent:list` and `agent:list-installed-skills` are AGENT-STORE's (`lifecycle.rs`).
//!
//! Sources of the snapshot that other owners keep: the agents (`listAgents`, AGENT-STORE), the conversations
//! (`host.conversation()`), the mailbox work (AGENT-MAILBOX), the turns (`host.turns()`), the attention (AGENT-ATTN).
//! The usage limits come from `host.usage_limits()` (RT-WIRE3). The context displays come from `host.compaction()`
//! (RT-WIRE3). The mailbox work comes from `host.mailbox()` (AGENT-MAILBOX).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use codebot_runtime::js_text::utf16_head;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

pub const GET_STATUS: &str = "agent:get-status";
pub const GET_RUNTIME_SNAPSHOT: &str = "agent:get-runtime-snapshot";
pub const LIST_MODELS: &str = "agent:list-models";

pub const METHODS: &[&str] = &[GET_STATUS, GET_RUNTIME_SNAPSHOT, LIST_MODELS];

/// `AGENT_RUNTIME_TEXT_LIMIT`.
pub const RUNTIME_TEXT_LIMIT: usize = 240;
/// `AGENT_RUNTIME_SNAPSHOT_BYTES_LIMIT`.
pub const RUNTIME_SNAPSHOT_BYTES_LIMIT: usize = 256 * 1024;
/// `CHAT_VISUAL_ITEM_TYPE_PREFIX`.
const CHAT_VISUAL_ITEM_TYPE_PREFIX: &str = "visual-reply:";
/// The item types that are not the latest answer of an agent (`buildRuntimeSnapshotNow`).
const NOT_ANSWER_ITEM_TYPES: [&str; 6] =
    ["commentary", "question_prompt", "agent_attachment", "plan", "subagents", "routine_quiet_answer"];

/// The providers whose workspace rule needs a confined process (`workspaceEnforcement: "confined-process"` in
/// `packages/contracts/src/agent-providers.ts`).
const CONFINED_PROCESS_PROVIDERS: [&str; 16] = [
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "kimi",
    "devin",
    "copilot",
    "mistral",
    "pi",
    "muse",
    "inception",
    "deepseek",
    "openrouter",
    "hermes",
    "acp",
];

/// `agentProviderDescriptor(provider).workspaceEnforcement === "confined-process"`.
pub fn needs_confined_process(provider: &str) -> bool {
    CONFINED_PROCESS_PROVIDERS.contains(&provider)
}

/// `getStatus()`: the provider status.
pub fn get_status(host: &AgentHost) -> Value {
    host.providers().status()
}

/// `listModels()`: `endpoints.available()`.
pub fn list_models(host: &AgentHost) -> Vec<Value> {
    crate::custom_endpoints::available(host)
}

/// JavaScript truthiness of a JSON value (`undefined` is `None`).
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

fn text_of<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

/// The answer that the runtime snapshot shows for an agent (`liveLatest` of `buildRuntimeSnapshotNow`).
fn is_latest_answer(message: &Value) -> bool {
    let author = text_of(message, "author");
    if author != Some("assistant") && author != Some("agent") {
        return false;
    }
    if truthy(message.get("senderAgentId")) {
        return false;
    }
    if let Some(Value::String(item_type)) = message.get("itemType")
        && (NOT_ANSWER_ITEM_TYPES.contains(&item_type.as_str()) || item_type.starts_with(CHAT_VISUAL_ITEM_TYPE_PREFIX))
    {
        return false;
    }
    true
}

struct LiveChat {
    active_turn_id: Option<Value>,
    latest_answer: Option<Value>,
}

impl LiveChat {
    fn of(snapshot: &Value) -> Self {
        let messages = snapshot.get("messages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        Self {
            active_turn_id: snapshot.get("activeTurnId").cloned(),
            latest_answer: messages.iter().rev().find(|message| is_latest_answer(message)).cloned(),
        }
    }
}

/// `getRuntimeSnapshot()` (`buildRuntimeSnapshot`). Runs on the agent thread.
pub fn runtime_snapshot(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let agents = crate::lifecycle::list_agents(host)?;
    let ids: Vec<String> =
        agents.iter().filter_map(|agent| agent.get("id").and_then(Value::as_str)).map(str::to_string).collect();
    let id_set: HashSet<String> = ids.iter().cloned().collect();
    let runtime_agents: Vec<Value> = agents
        .iter()
        .map(|agent| {
            let mut out = Map::new();
            for key in ["id", "name", "notifications", "preview", "updatedAt", "avatarSeed", "avatarHue", "avatarUrl"] {
                let Some(value) = agent.get(key) else { continue };
                let value = match (key, value) {
                    ("preview", Value::String(text)) => Value::String(utf16_head(text, RUNTIME_TEXT_LIMIT)),
                    _ => value.clone(),
                };
                out.insert(key.to_string(), value);
            }
            Value::Object(out)
        })
        .collect();
    let live: Vec<Option<LiveChat>> = host
        .conversation()
        .with(host, |runtime| ids.iter().map(|id| runtime.loaded_snapshot(id).map(LiveChat::of)).collect())
        .map_err(AgentError::new)?;
    let store = host.store()?;
    let mut active_turns = Vec::new();
    let mut latest_messages = Vec::new();
    for (agent, live) in agents.iter().zip(live) {
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
        let thread_id = agent.get("threadId").and_then(Value::as_str);
        let (live_turn, live_latest) = live.map(|chat| (chat.active_turn_id, chat.latest_answer)).unzip();
        let live_latest = live_latest.flatten();
        let persisted = if live_latest.is_none() {
            store.database().with(|db| {
                codebot_db::conversation_queries::read_conversation_runtime(db.connection(), agent_id, thread_id)
            })?
        } else {
            json!({ "activeTurnId": null, "latestMessage": null })
        };
        let active_turn_id = match live_turn {
            Some(turn) => turn,
            None => persisted.get("activeTurnId").cloned(),
        };
        if truthy(active_turn_id.as_ref())
            && let Some(thread_id) = agent.get("threadId").filter(|thread| truthy(Some(thread)))
        {
            active_turns.push(json!({ "agentId": agent_id, "threadId": thread_id, "turnId": active_turn_id }));
        }
        let latest =
            live_latest.or_else(|| persisted.get("latestMessage").filter(|message| !message.is_null()).cloned());
        if let Some(latest) = latest {
            let mut entry = Map::new();
            entry.insert("agentId".into(), Value::String(agent_id.to_string()));
            if let Some(id) = latest.get("id") {
                entry.insert("id".into(), id.clone());
            }
            entry.insert("text".into(), Value::String(utf16_head(text_of(&latest, "text").unwrap_or_default(), RUNTIME_TEXT_LIMIT)));
            if let Some(created_at) = latest.get("createdAt") {
                entry.insert("createdAt".into(), created_at.clone());
            }
            latest_messages.push(Value::Object(entry));
        }
    }
    let failed_turns = host.turns().failed_turns();
    let failed_map: HashMap<String, String> = failed_turns.iter().cloned().collect();
    let work = host.mailbox().with(|mailbox| mailbox.list_runtime_work(&ids, &failed_map))?;
    let attention = crate::attention::step(host, |registry, _| registry.runtime_attention())?;
    let mut snapshot = Map::new();
    snapshot.insert("agents".into(), Value::Array(runtime_agents));
    snapshot.insert("activeTurns".into(), Value::Array(active_turns));
    snapshot.insert("work".into(), Value::Array(work));
    snapshot.insert("latestMessages".into(), Value::Array(latest_messages));
    if let Value::Object(attention) = attention {
        for (key, value) in attention {
            snapshot.insert(key, value);
        }
    }
    let failed: Vec<Value> =
        failed_turns.iter().map(|(agent_id, turn_id)| json!({ "agentId": agent_id, "turnId": turn_id })).collect();
    snapshot.insert("failedTurns".into(), Value::Array(failed));
    let limits = host.usage_limits();
    let waiting: Vec<Value> = limits
        .limited_agents_json()
        .into_iter()
        .filter(|limit| {
            let agent_id = limit.get("agentId").and_then(Value::as_str).unwrap_or_default();
            crate::providers::failover::waits_for_limit(host, agent_id)
        })
        .map(|mut limit| {
            // With a pool in a set order, work goes on when the first of its accounts is free again.
            let agent_id = limit.get("agentId").and_then(Value::as_str).unwrap_or_default();
            if let Some(first) = crate::providers::failover::first_pool_reset(host, agent_id)
                && limit.get("resetsAt").and_then(Value::as_f64).is_none_or(|own| first < own)
            {
                limit["resetsAt"] = codebot_runtime::usage_limit_gate::num(first);
            }
            limit
        })
        .collect();
    snapshot.insert("usageLimits".into(), Value::Array(waiting));
    snapshot.insert("usageLimitedModels".into(), Value::Array(limits.limited_models_json()));
    snapshot.insert("failedModels".into(), Value::Array(limits.failed_models_json()));
    snapshot.insert("subagentTurns".into(), Value::Array(host.turns().subagent_turns(&id_set)));
    snapshot.insert("backgroundWork".into(), Value::Array(host.turns().background_work(host, &id_set)));
    snapshot.insert("backgroundProcesses".into(), Value::Array(host.turns().background_processes(&id_set)));
    // `compaction.snapshot()` and `compaction.threadSnapshot(tasks.openExecutionThreads())`.
    snapshot.insert("contextStates".into(), Value::Array(host.compaction().snapshot(host)));
    let open_threads: Vec<(String, String)> = crate::threads::tasks::open_execution_threads(host)
        .unwrap_or_default()
        .iter()
        .filter_map(|row| {
            let text = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
            Some((text("id")?, text("threadId")?))
        })
        .collect();
    snapshot.insert("threadContextStates".into(), Value::Array(host.compaction().thread_snapshot(host, &open_threads)));
    hide_people_chats(host, &mut snapshot);
    Ok(fit_runtime_snapshot(Value::Object(snapshot)))
}

/// The snapshot goes to every member who sees the agent (the phone, the Live Activity). An entry of a thread of a chat
/// of people (a question, an approval, a background job) would show the chat to somebody who is not in it, so the
/// snapshot leaves it out. The people of the chat see it in the chat.
pub fn hide_people_chats(host: &Arc<AgentHost>, snapshot: &mut Map<String, Value>) {
    let channels = crate::channels::store::store(host);
    let mut cache: HashMap<String, bool> = HashMap::new();
    for list in snapshot.values_mut().filter_map(Value::as_array_mut) {
        list.retain(|item| {
            let Some(thread) = item.get("threadId").and_then(Value::as_str) else { return true };
            let private = *cache.entry(thread.to_string()).or_insert_with(|| {
                channels
                    .channel_for_thread(thread)
                    .ok()
                    .flatten()
                    .and_then(|id| channels.channel(&id).ok())
                    .is_some_and(|channel| !crate::channels::people::people(&channel).is_empty())
            });
            !private
        });
    }
}

/// `#emitRuntimeSnapshot()`: `{ type: "runtime-snapshot", snapshot }`. A failed read is logged (TS throws from the
/// emitting call; the callers are listeners that log it).
pub fn emit_runtime_snapshot(host: &Arc<AgentHost>) {
    match runtime_snapshot(host) {
        Ok(snapshot) => {
            host.emit(json!({ "type": "runtime-snapshot", "snapshot": snapshot }));
        }
        Err(error) => tracing::warn!(error = %error.message, "The runtime snapshot could not be read."),
    }
}

/// `runtimeSnapshotBytes(snapshot)`: the UTF-8 length of the event's JSON text.
fn snapshot_bytes(snapshot: &Value) -> usize {
    serde_json::to_string(&json!({ "type": "runtime-snapshot", "snapshot": snapshot })).map_or(0, |text| text.len())
}

fn fits(snapshot: &Value) -> bool {
    snapshot_bytes(snapshot) <= RUNTIME_SNAPSHOT_BYTES_LIMIT
}

fn non_empty(snapshot: &Value, key: &str) -> bool {
    snapshot.get(key).and_then(Value::as_array).is_some_and(|list| !list.is_empty())
}

fn list_len(snapshot: &Value, key: &str) -> usize {
    snapshot.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

fn map_list(snapshot: &mut Value, key: &str, change: impl Fn(&mut Map<String, Value>)) {
    if let Some(Value::Array(list)) = snapshot.get_mut(key) {
        for item in list.iter_mut() {
            if let Value::Object(record) = item {
                change(record);
            }
        }
    }
}

/// `value?.slice(0, limit) ?? null`.
fn head_or_null(record: &Map<String, Value>, key: &str, limit: usize) -> Value {
    match record.get(key) {
        Some(Value::String(text)) => Value::String(utf16_head(text, limit)),
        _ => Value::Null,
    }
}

/// `value.slice(0, limit)` of a string field that is always there.
fn head_or_empty(record: &Map<String, Value>, key: &str, limit: usize) -> Value {
    Value::String(utf16_head(record.get(key).and_then(Value::as_str).unwrap_or_default(), limit))
}

/// `fitRuntimeSnapshot(snapshot)`: drops detail, step by step, until the event fits the byte limit.
pub fn fit_runtime_snapshot(mut snapshot: Value) -> Value {
    if fits(&snapshot) {
        return snapshot;
    }
    if non_empty(&snapshot, "threadContextStates") {
        snapshot["threadContextStates"] = json!([]);
        if fits(&snapshot) {
            return snapshot;
        }
    }
    if non_empty(&snapshot, "contextStates") {
        snapshot["contextStates"] = json!([]);
        if fits(&snapshot) {
            return snapshot;
        }
    }
    if non_empty(&snapshot, "backgroundProcesses") {
        if let Some(Value::Array(processes)) = snapshot.get_mut("backgroundProcesses") {
            processes.retain(|process| process.get("status").and_then(Value::as_str) == Some("running"));
        }
        map_list(&mut snapshot, "backgroundProcesses", |process| {
            process.insert("summary".into(), Value::Null);
            process.insert("output".into(), Value::Null);
        });
        if fits(&snapshot) {
            return snapshot;
        }
    }
    map_list(&mut snapshot, "agents", |agent| {
        agent.insert("preview".into(), Value::String(String::new()));
        agent.insert("avatarUrl".into(), Value::Null);
    });
    if fits(&snapshot) {
        return snapshot;
    }
    snapshot["work"] = json!([]);
    if fits(&snapshot) {
        return snapshot;
    }
    map_list(&mut snapshot, "latestMessages", |message| {
        message.insert("text".into(), Value::String(String::new()));
    });
    if fits(&snapshot) {
        return snapshot;
    }
    map_list(&mut snapshot, "pendingPrompts", |prompt| {
        let Some(Value::Array(questions)) = prompt.get_mut("questions") else { return };
        for question in questions.iter_mut() {
            let Value::Object(question) = question else { continue };
            let header = head_or_empty(question, "header", 40);
            let text = head_or_empty(question, "question", 80);
            question.insert("header".into(), header);
            question.insert("question".into(), text);
            let options = match question.get("options") {
                Some(Value::Array(options)) => Value::Array(
                    options.iter().map(|option| json!({ "label": option.get("label"), "description": "" })).collect(),
                ),
                _ => Value::Null,
            };
            question.insert("options".into(), options);
        }
    });
    map_list(&mut snapshot, "pendingApprovals", |approval| {
        approval.insert("truncated".into(), Value::Bool(true));
        for key in ["command", "cwd", "reason", "grantRoot"] {
            let value = head_or_null(approval, key, 80);
            approval.insert(key.into(), value);
        }
        let permissions = match approval.get("permissions") {
            Some(permissions) if truthy(Some(permissions)) => json!({
                "fileSystem": { "read": [], "write": [] },
                "network": permissions.get("network"),
            }),
            _ => Value::Null,
        };
        approval.insert("permissions".into(), permissions);
    });
    if fits(&snapshot) {
        return snapshot;
    }
    while !fits(&snapshot)
        && list_len(&snapshot, "pendingPrompts")
            + list_len(&snapshot, "pendingApprovals")
            + list_len(&snapshot, "pendingBrowserTakeovers")
            > 0
    {
        snapshot["attentionComplete"] = Value::Bool(false);
        let key = if list_len(&snapshot, "pendingBrowserTakeovers") > 0 {
            "pendingBrowserTakeovers"
        } else if list_len(&snapshot, "pendingApprovals") > 0 {
            "pendingApprovals"
        } else {
            "pendingPrompts"
        };
        if let Some(Value::Array(list)) = snapshot.get_mut(key) {
            list.pop();
        }
    }
    if fits(&snapshot) {
        return snapshot;
    }
    map_list(&mut snapshot, "agents", |agent| {
        let name = head_or_empty(agent, "name", 40);
        agent.insert("name".into(), name);
        agent.insert("preview".into(), Value::String(String::new()));
        let id = agent.get("id").cloned().unwrap_or(Value::Null);
        agent.insert("avatarSeed".into(), id);
        agent.insert("avatarUrl".into(), Value::Null);
    });
    snapshot
}

/// The confined-process providers whose Rust clients start a confined process ([`crate::providers::confinement`]).
const CONFINEMENT_PORTED: [&str; 16] = [
    "pi", "inception", "deepseek", "openrouter", "muse", "kimi", "grok", "cursor", "antigravity", "acp", "opencode", "cline",
    "hermes", "devin", "copilot", "mistral",
];

/// `canConfineProcesses()`: macOS with `sandbox-exec`, or Linux with a working bubblewrap.
pub fn can_confine_processes() -> bool {
    crate::providers::confinement::can_confine()
}

/// Rust only: this computer can confine a process of `provider`, and the provider's Rust client starts one. A
/// Workspace only agent of another confined-process provider does not start (fail closed).
pub fn can_confine_provider(provider: &str) -> bool {
    CONFINEMENT_PORTED.contains(&provider) && can_confine_processes()
}

/// `workspaceOnlyUnavailable(provider)`.
pub fn workspace_only_unavailable(provider: &str) -> bool {
    needs_confined_process(provider) && !can_confine_provider(provider)
}

/// The old `canConfineProcesses()`: macOS, or Linux with a working bubblewrap (`findBubblewrap`).
pub fn platform_can_confine_processes() -> bool {
    if cfg!(target_os = "macos") {
        return true;
    }
    if !cfg!(target_os = "linux") {
        return false;
    }
    static BUBBLEWRAP: OnceLock<bool> = OnceLock::new();
    *BUBBLEWRAP.get_or_init(|| {
        ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"].iter().any(|candidate| {
            std::path::Path::new(candidate).exists()
                // No console flag: Linux only.
                && std::process::Command::new(candidate)
                    .args(["--ro-bind", "/", "/", "--", "true"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        })
    })
}

/// `withWorkspaceOnlyLimit(models, limited)`, with the limit of each provider.
pub fn with_workspace_only_limit(models: Vec<Value>, unavailable: &dyn Fn(&str) -> bool) -> Vec<Value> {
    models
        .into_iter()
        .map(|mut model| {
            let provider = model.get("provider").and_then(Value::as_str).unwrap_or_default();
            let unavailable = unavailable(provider);
            if let Value::Object(record) = &mut model {
                if unavailable {
                    record.insert("workspaceOnlyUnavailable".into(), Value::Bool(true));
                } else if record.contains_key("workspaceOnlyUnavailable") {
                    record.insert("workspaceOnlyUnavailable".into(), Value::Bool(false));
                }
            }
            model
        })
        .collect()
}

/// `logRejectedModels(models, "local")`: a model that is no model option is logged (the window refuses the list).
fn log_rejected_models(models: &[Value]) {
    for model in models {
        let provider = model.get("provider").and_then(Value::as_str);
        let id = model.get("id").and_then(Value::as_str);
        let option = provider.is_some_and(|text| !text.is_empty())
            && id.is_some_and(|text| !text.is_empty())
            && model.get("name").is_some_and(Value::is_string);
        if !option {
            tracing::warn!(
                source = "local",
                provider,
                id,
                "A model list member fails the contract, so the window refuses the list."
            );
        }
    }
}

/// The local branch of `agent:list-models`: the picker's models, named, with the workspace-only limit.
pub async fn list_models_for_window(host: &Arc<AgentHost>) -> Vec<Value> {
    let models = list_models(host);
    log_rejected_models(&models);
    let visibility = host.providers().model_visibility();
    let picked = visibility.picker(models).await;
    with_workspace_only_limit(visibility.named(picked), &workspace_only_unavailable)
}

type ChannelWork = fn(Arc<AgentHost>) -> Pin<Box<dyn Future<Output = AgentResult<Value>>>>;

/// One query channel (`scopedQueryHandler`): the renderer connection is kept, the envelope decoded (`agentScope`), and
/// the work runs on the agent thread.
fn query(registry: &mut Registry, host: &Arc<AgentHost>, method: &'static str, work: ChannelWork) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            scoped_payload(&call.params)?;
            let value = host.run(work).await??;
            Ok(value)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    query(registry, host, GET_STATUS, |host| Box::pin(async move { Ok(get_status(&host)) }));
    query(registry, host, GET_RUNTIME_SNAPSHOT, |host| Box::pin(async move { runtime_snapshot(&host) }));
    query(registry, host, LIST_MODELS, |host| {
        Box::pin(async move { Ok(Value::Array(list_models_for_window(&host).await)) })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_answer_skips_the_items_that_are_no_answer() {
        assert!(is_latest_answer(&json!({ "author": "assistant", "text": "a" })));
        assert!(is_latest_answer(&json!({ "author": "agent", "senderAgentId": "" })));
        assert!(!is_latest_answer(&json!({ "author": "user" })));
        assert!(!is_latest_answer(&json!({ "author": "agent", "senderAgentId": "a2" })));
        assert!(!is_latest_answer(&json!({ "author": "assistant", "itemType": "commentary" })));
        assert!(!is_latest_answer(&json!({ "author": "assistant", "itemType": "visual-reply:chart" })));
        assert!(is_latest_answer(&json!({ "author": "assistant", "itemType": "reasoning" })));
    }

    #[test]
    fn the_workspace_only_limit_marks_confined_providers() {
        let models = vec![
            json!({ "provider": "opencode", "id": "m" }),
            json!({ "provider": "codex", "id": "c", "workspaceOnlyUnavailable": true }),
            json!({ "provider": "codex", "id": "d" }),
        ];
        assert_eq!(
            with_workspace_only_limit(models.clone(), &needs_confined_process),
            vec![
                json!({ "provider": "opencode", "id": "m", "workspaceOnlyUnavailable": true }),
                json!({ "provider": "codex", "id": "c", "workspaceOnlyUnavailable": false }),
                json!({ "provider": "codex", "id": "d" }),
            ]
        );
        assert_eq!(with_workspace_only_limit(models, &|_| false)[0], json!({ "provider": "opencode", "id": "m" }));
    }

    #[test]
    fn a_large_snapshot_loses_detail_in_the_typescript_order() {
        let big = "x".repeat(300 * 1024);
        let snapshot = json!({
            "agents": [{ "id": "a1", "name": "N", "preview": "p", "avatarUrl": "u" }],
            "work": [{ "agentId": "a1", "text": big }],
            "latestMessages": [],
            "pendingPrompts": [],
            "pendingApprovals": [],
            "pendingBrowserTakeovers": [],
            "attentionComplete": true,
            "backgroundProcesses": [{ "status": "ended" }, { "status": "running", "summary": "s", "output": "o" }],
            "contextStates": [{ "agentId": "a1" }],
            "threadContextStates": [{ "agentId": "a1" }],
        });
        let fitted = fit_runtime_snapshot(snapshot);
        assert_eq!(fitted["threadContextStates"], json!([]));
        assert_eq!(fitted["contextStates"], json!([]));
        assert_eq!(fitted["backgroundProcesses"], json!([{ "status": "running", "summary": null, "output": null }]));
        assert_eq!(fitted["agents"], json!([{ "id": "a1", "name": "N", "preview": "", "avatarUrl": null }]));
        assert_eq!(fitted["work"], json!([]));
        assert_eq!(fitted["attentionComplete"], json!(true));
    }
}
