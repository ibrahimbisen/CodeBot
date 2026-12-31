//! The features that a joined server opens with the capability names the Rust host did not send before: each name is
//! advertised, its route does the work through a real loopback socket, and a member without the role is refused.
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_host::api_routes::agent_import::TeamAgentImport;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::agents::{Caller, TeamAgentApi};
use codebot_host::api_routes::app_calls::{TeamAppCalls, TeamMemberPrefs};
use codebot_host::api_routes::folders::{FolderOp, TeamFolders};
use codebot_host::api_routes::instance_transfer::{TeamInstanceTransfer, TransferAnswer, TransferCall};
use codebot_host::api_routes::providers::{ProviderLists, RuntimeAction, TeamProviders};
use codebot_host::api_routes::vault::TeamApiVault;
use codebot_host::api_routes::{ServiceFailure, agents, chat_extras};
use codebot_host::app::{HostApp, open_team_store};
use codebot_host::ports::BoxFuture;
use codebot_host::texts::{text, text_with};
use codebot_team::store::MemberSummary;
use codebot_team::auth::TeamRole;
use codebot_team::support::{CapabilityLists, expand_capabilities_v10};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "correct horse battery";
const PROVIDERS: &[&str] = &["codex", "claude", "mistral", "antigravity"];

type Calls = Arc<Mutex<Vec<(String, Value)>>>;
type Answer<'a, T> = BoxFuture<'a, Result<T, ServiceFailure>>;

fn agent(id: &str) -> Value {
    json!({
        "id": id, "provider": "codex", "name": id, "title": "Helper", "description": "d", "notifications": true,
        "model": "gpt-5.1", "reasoningEffort": "high", "threadId": format!("thread-{id}"), "workspacePath": "/w",
        "preview": "hi", "updatedAt": "2026-11-01T10:00:00.000Z", "avatarSeed": "seed:1", "avatarHue": 30,
        "avatarUrl": null, "avatarColor": "#0000ff"
    })
}

/// A member has `chat` on `open` and on the archived `quiet`, `view` on `seen`, `manage` on `own`, and nothing on
/// `secret`.
struct Levels(Calls);

#[async_trait]
impl TeamAgents for Levels {
    fn claim(&self, member_id: &str, agent_ids: &[String]) {
        self.0.lock().unwrap().push(("claim".into(), json!([member_id, agent_ids])));
    }
    async fn list_agents(&self) -> Vec<Value> {
        let mut quiet = agent("quiet");
        quiet["hiddenAt"] = json!("2026-11-02T10:00:00.000Z");
        vec![agent("open"), quiet, agent("seen"), agent("secret"), agent("own")]
    }
    fn has_access(&self) -> bool {
        true
    }
    fn level(&self, _: &str, role: &str, agent_id: &str) -> String {
        match agent_id {
            _ if role == "owner" => "manage",
            "secret" => "none",
            "seen" => "view",
            "own" => "manage",
            _ => "chat",
        }
        .into()
    }
}

struct Chat(Calls);

impl TeamAgentApi for Chat {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.0.lock().unwrap().push((channel.into(), payload));
        let answer = match channel {
            "agent:create" => agent("made"),
            "agent:read-conversation-page" => json!({
                "agentId": "open", "threadId": null, "activeTurnId": null, "revision": 0, "messages": [], "references": {},
                "pageInfo": { "hasOlder": false, "olderCursor": null }
            }),
            "agent:list-installed-skills" => {
                let skill = |id: &str| json!({ "id": id, "slug": id, "name": id, "description": "d", "source": "folder" });
                let mut broken = skill("broken");
                broken["problem"] = json!("SKILL.md could not be read.");
                json!([skill("works"), broken])
            }
            "agent:send-message" => json!({ "messageId": "m-1", "deliveries": [] }),
            "agent:create-routine" | "agent:update-routine" | "agent:channel-routines:create" | "agent:channel-routines:update" => routine("later", once()),
            _ => Value::Null,
        };
        Box::pin(async move { Ok(answer) })
    }
    fn call_as<'a>(&'a self, channel: &'a str, payload: Value, _: &'a Caller) -> Answer<'a, Value> {
        self.call(channel, payload)
    }
    /// The channel `c-1` has only the agent `secret`, `c-3` only `own`; every other one has `open`.
    fn channels<'a>(&'a self, op: &'a str, id: Value, _: &'a Caller) -> Answer<'a, Value> {
        let agent = match id.as_str() {
            Some("c-1") => "secret",
            Some("c-3") => "own",
            _ => "open",
        };
        let channel = if op == "get" { json!({ "id": id, "members": [{ "agentId": agent }] }) } else { Value::Null };
        Box::pin(async move { Ok(channel) })
    }
    fn agent_for_request(&self, id: Value) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move { id.as_str().map(str::to_owned) })
    }
    fn prepare_attachment(&self, name: String, mime: String, bytes: Vec<u8>) -> Answer<'_, Value> {
        let draft = json!({
            "id": "d-1", "name": name, "size": bytes.len(), "kind": "file", "mimeType": mime, "previewKind": "none", "previewUrl": null
        });
        Box::pin(async move { Ok(draft) })
    }
    fn discard_attachment(&self, _: String) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
    fn resolve_avatar(&self, _: String) -> BoxFuture<'_, Option<Value>> {
        Box::pin(async { None })
    }
    fn resolve_attachment(&self, id: String) -> Answer<'_, Option<Value>> {
        let file = |mime: &str| Some(json!({ "path": "/w/file", "mimeType": mime, "name": "file" }));
        let found = match id.as_str() {
            "photo" => file("image/png"),
            "notes" => file("text/plain"),
            _ => None,
        };
        Box::pin(async move { Ok(found) })
    }
    fn preview_image(&self, path: String, _: String) -> BoxFuture<'_, Option<(Vec<u8>, String)>> {
        self.0.lock().unwrap().push(("preview".into(), json!(path)));
        Box::pin(async { Some((b"\"small\"".to_vec(), "image/jpeg".to_owned())) })
    }
    fn accept_with_phone(&self, _: Value, _: bool, _: Value) -> Answer<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// The app channels of this computer that the routes of these tests need, besides the MCP servers.
const APP_CHANNELS: &[&str] = &[
    "agent:admin:list-skills",
    "agent:admin:install-skill",
    "agent:admin:read-github-skills",
    "agent:automation-run-command",
    "agent:list-workspace-directory",
    "agent:list-routines",
    "agent:create-routine",
    "agent:update-routine",
    "agent:channel-routines:list",
    "agent:channel-routines:create",
    "agent:channel-routines:update",
    "events:get-status",
    "events:list-routines",
    "events:save-routine",
    "events:delete-routine",
    "events:test-routine",
    "events:rotate-secret",
    "events:set-secret",
    "events:give-secret-to-agent",
    "events:send-test-event",
    "events:list-activity",
    "events:list-routine-runs",
    "acp-registry:search",
    "acp-registry:installed",
    "acp-registry:status",
    "acp-registry:install",
    "acp-registry:cancel",
    "acp-registry:remove",
    "custom-agents:list",
    "custom-agents:save",
    "custom-agents:delete",
    "routine-results:options",
    "routine-results:destination",
    "routine-results:set-destination",
    "agent-import:read-hermes",
    "agent-import:apply-hermes",
    "agent-import:discard-hermes",
];

/// The channels that the app runs for a member.
const MEMBER_CHANNELS: &[&str] = &["leftover:", "crm:"];

/// The connections of the computer.
const CONNECTION_CHANNELS: &[&str] =
    &["messaging:", "github-connector:", "onepassword-connector:", "bitwarden-connector:", "password-managers:"];

/// The result of an import in this app.
fn imported() -> Value {
    json!({ "agents": [agent("new")], "skipped": [], "channels": [], "skippedChannels": [], "warnings": ["Look at it."] })
}

/// The import of the app: each call with the id of the member.
struct Import(Calls);

impl Import {
    fn told<T: Send + 'static>(&self, name: &str, call: Value, answer: T) -> Answer<'static, T> {
        self.0.lock().unwrap().push((format!("import:{name}"), call));
        Box::pin(async move { Ok(answer) })
    }
}

impl TeamAgentImport for Import {
    fn stage<'a>(&'a self, zip: &'a [u8], owner: &'a str) -> Answer<'a, Value> {
        let format: Value = serde_json::from_str(include_str!("../../team/data/wire-schemas.json")).expect("the wire formats");
        self.told("stage", json!([zip.len(), owner]), sample(&format["/v1/agent-import/stage"]["response"]))
    }
    fn open<'a>(&'a self, size: u64, owner: &'a str) -> Answer<'a, String> {
        self.told("open", json!([size, owner]), "u-1".into())
    }
    fn write<'a>(&'a self, upload: &'a str, offset: u64, part: &'a [u8], owner: &'a str) -> Answer<'a, u64> {
        if offset > 0 {
            return Box::pin(async { Err(ServiceFailure::Failed(text("error.import.exportClosed"))) });
        }
        self.told("write", json!([upload, offset, part.len(), owner]), part.len() as u64)
    }
    fn stage_parts<'a>(&'a self, upload: &'a str, owner: &'a str) -> Answer<'a, Value> {
        self.0.lock().unwrap().push(("import:stage-parts".into(), json!(upload)));
        self.stage(&[], owner)
    }
    fn apply<'a>(&'a self, input: Value, member: &'a MemberSummary) -> Answer<'a, Value> {
        self.told("apply", json!([input, member.username]), imported())
    }
    fn discard(&self, token: &str, owner: &str) {
        self.0.lock().unwrap().push(("import:discard".into(), json!([token, owner])));
    }
}

/// The transfer of the app: each call with the id of the admin.
struct Transfer(Calls);

impl TeamInstanceTransfer for Transfer {
    fn call<'a>(&'a self, call: TransferCall, member: &'a MemberSummary) -> Answer<'a, TransferAnswer> {
        let format: Value = serde_json::from_str(include_str!("../../team/data/wire-schemas.json")).expect("the wire formats");
        let preview = || sample(&format["/v1/instance-transfer/stage"]["response"]);
        let value = TransferAnswer::Value;
        let (told, answer) = match call {
            TransferCall::Summary => {
                let mut one = agent("open");
                for count in ["skillCount", "routineCount", "memoryCount", "fileCount", "fileBytes"] {
                    one[count] = json!(3);
                }
                (json!("summary"), value(json!({ "agents": [one] })))
            }
            TransferCall::Export(input) => (json!(["export", input]), TransferAnswer::File(b"whole".to_vec())),
            TransferCall::Stage(zip) => (json!(["stage", zip.len()]), value(preview())),
            TransferCall::Apply { input, timezone } => {
                let result = json!({ "agents": [agent("new")], "skipped": [], "signIn": ["codex"], "warnings": [] });
                (json!(["apply", input, timezone]), value(result))
            }
            TransferCall::Discard(token) => (json!(["discard", token]), value(Value::Null)),
            TransferCall::BeginUpload { size, sha256 } => {
                let state = json!({ "uploadId": "u-1", "chunkBytes": 8_388_608, "received": [0] });
                (json!(["begin upload", size, sha256]), value(state))
            }
            TransferCall::WritePart { index: 7, .. } => {
                return Box::pin(async { Err(ServiceFailure::Failed(text("error.import.transferPartsClosed"))) });
            }
            TransferCall::WritePart { upload_id, index, sha256, part } => {
                (json!(["write", upload_id, index, sha256, part.len()]), value(json!({ "receivedBytes": part.len() })))
            }
            TransferCall::FinishUpload(id) => (json!(["finish upload", id]), value(preview())),
            TransferCall::AbortUpload(id) => (json!(["abort upload", id]), value(Value::Null)),
            TransferCall::BeginExport(input) => {
                let digest = "a".repeat(64);
                let state = json!({
                    "exportId": "e-1", "size": 4, "sha256": digest, "chunkBytes": 8_388_608, "chunks": [digest], "warnings": []
                });
                (json!(["begin export", input]), value(state))
            }
            TransferCall::ReadPart { export_id, index } => {
                (json!(["read", export_id, index]), TransferAnswer::File(b"part".to_vec()))
            }
            TransferCall::FinishExport(id) => (json!(["finish export", id]), value(Value::Null)),
        };
        self.0.lock().unwrap().push(("transfer".into(), json!([told, member.role == TeamRole::Owner])));
        Box::pin(async move { Ok(answer) })
    }
}

/// The answers of the connections, with the fields that only this computer may see.
fn connection_answer(channel: &str) -> Value {
    let roles = json!([{ "id": "1", "name": "Team" }]);
    let manager = json!({
        "manager": "protonpass", "state": "connecting", "step": null, "methods": ["browser"],
        "signInUrl": "https://example.test/sign-in", "vaultNames": [], "loginCount": null, "expiresAt": null,
        "error": null, "errorCode": null
    });
    match channel {
        "github-connector:host-repositories" => json!({ "repositories": [], "total": 0 }),
        "messaging:host-overview" => json!({ "connections": [] }),
        "messaging:app.connectPage" | "messaging:app.reconnectPage" => {
            json!({ "url": "https://example.test/install", "nonce": "n-1" })
        }
        "messaging:app.completePage" => json!({ "accepted": true }),
        "messaging:host-add-orchestrator" | "messaging:host-add-whatsapp-orchestrator" => {
            json!({ "agentId": "open", "sectionId": null })
        }
        "messaging:host-get-discord-access" | "messaging:host-set-discord-access" => json!({ "allowedRoles": roles }),
        "messaging:host-list-discord-roles" => json!({ "roles": roles }),
        "messaging:host-get-whatsapp-overview" => json!({ "connections": [], "accounts": [{
            "workspaceId": "w-1", "ownNumber": false, "pendingRequests": [], "statusReactions": false,
            "allowedSenders": [{ "id": "s-1", "kind": "contact", "name": "Ann", "readOnly": true }]
        }] }),
        "messaging:host-start-whatsapp-link" | "messaging:host-get-whatsapp-link-state" => {
            json!({ "status": "waiting", "qr": null, "code": null, "workspaceId": null, "error": null })
        }
        "messaging:host-list-whatsapp-groups" => json!({ "groups": [] }),
        "password-managers:host-list" => json!([manager]),
        _ if channel.starts_with("messaging:") => Value::Null,
        _ if channel.starts_with("password-managers:") => manager,
        _ if channel.starts_with("bitwarden-connector:") => json!({
            "connected": true, "connecting": false, "email": "ann@example.test", "serverUrl": "https://vault.example.test",
            "error": null
        }),
        _ if channel.starts_with("onepassword-connector:") => json!({
            "state": "connected", "vaultNames": ["Team"], "loginCount": 2, "accounts": [{ "email": "ann@example.test" }],
            "error": null
        }),
        _ => json!({
            "available": true, "state": "pending", "login": null, "avatarUrl": null, "userCode": "AB-12",
            "verificationUri": "https://example.test/device", "error": null, "installUrl": null, "revokeUrl": null
        }),
    }
}

/// The smallest value that a wire format takes.
fn sample(format: &Value) -> Value {
    match format["op"].as_str().expect("a kind") {
        "fields" => {
            let fields = format["required"].as_object().expect("fields").iter();
            fields.map(|(name, field)| (name.clone(), sample(field))).collect()
        }
        "variant" => sample(format["cases"].as_object().and_then(|cases| cases.values().next()).expect("a case")),
        "oneOf" => format["choices"][0].clone(),
        "boolean" => json!(true),
        "nullable" => Value::Null,
        "list" => json!([]),
        "identifier" | "string" => json!("w-1"),
        other => panic!("no sample of {other}"),
    }
}

const AT: &str = "2026-12-01T10:00:00.000Z";

/// A routine as the routine channels give it.
fn routine(id: &str, schedule: Value) -> Value {
    json!({
        "id": id, "agentId": "open", "name": id, "instruction": "Do it.", "active": true, "timezone": "UTC",
        "trigger": { "id": "t", "routineId": id, "schedule": schedule, "nextRunAt": AT, "createdAt": AT, "updatedAt": AT },
        "limitPolicy": "wait", "missedPolicy": "skip", "runIn": "chat", "createdAt": AT, "updatedAt": AT
    })
}

/// The same routine as the event channels give it.
fn event_routine(id: &str, trigger: Value) -> Value {
    json!({
        "id": id, "owner": { "kind": "agent", "id": "open" }, "name": id, "instruction": "Do it.", "active": true,
        "timezone": "UTC", "trigger": trigger, "limitPolicy": "wait", "missedPolicy": "skip", "createdAt": AT, "updatedAt": AT
    })
}

fn hook(id: &str) -> Value {
    event_routine(id, json!({ "kind": "webhook", "url": "https://hooks.example.test/1", "eventType": "order", "filters": [] }))
}

fn hourly() -> Value {
    json!({ "kind": "hourly", "minute": 5 })
}

fn once() -> Value {
    json!({ "kind": "once", "date": "2030-01-02", "time": "09:00" })
}

/// A paused hourly routine, a webhook routine and a routine that runs once.
fn event_routines() -> Value {
    let mut paused = event_routine("daily", json!({ "kind": "schedule", "schedule": hourly() }));
    paused["active"] = json!(false);
    paused["pausedByRun"] = json!({ "scheduledFor": AT });
    json!([paused, hook("hook"), event_routine("later", json!({ "kind": "schedule", "schedule": once() }))])
}

fn custom_agent() -> Value {
    json!({ "id": "agent-one", "name": "One", "command": "one", "args": [], "envNames": ["KEY"], "resolvedCommand": "/w/one" })
}

fn place(platform: &str) -> Value {
    json!({
        "connectionId": platform, "platform": platform, "connectionName": "Studio", "placesFailed": false,
        "places": [{ "id": "c-1", "name": "general" }]
    })
}

fn leftover_settings() -> Value {
    json!({ "hidden": false, "minLeftPercent": 20, "resetWithinHours": 5, "jobMode": "ask", "floorPercent": 20 })
}

/// `page.html` of each agent is the file of the second field; every other path is refused.
struct App(Calls, std::path::PathBuf);

impl TeamAppCalls for App {
    fn call<'a>(&'a self, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.0.lock().unwrap().push((channel.into(), payload));
        let answer = match channel {
            "servers:mcp:list" => json!([]),
            "agent:admin:read-github-skills" => json!({
                "owner": "studio", "repo": "skills", "commit": "a".repeat(40), "committedAt": "2026-12-01T10:00:00Z", "path": "",
                "skills": [{
                    "id": "github:studio/skills@1:one", "path": "one", "slug": "one", "name": "One", "description": "d",
                    "instructions": "Do it.", "files": ["SKILL.md"]
                }]
            }),
            "agent:automation-run-command" => json!("codebot run daily"),
            "agent:list-workspace-directory" => json!({
                "name": "w", "path": ".", "root": "/w", "parentPath": null, "truncated": false,
                "entries": [{ "name": "plan.md", "path": "./plan.md", "kind": "file", "size": 4, "modifiedAt": 1 }]
            }),
            "agent:list-routines" | "agent:channel-routines:list" => json!([routine("daily", hourly()), routine("later", once())]),
            "agent:create-routine" | "agent:update-routine" | "agent:channel-routines:create" | "agent:channel-routines:update" => routine("later", once()),
            "events:get-status" => json!({ "supported": true, "connected": true }),
            "events:list-routines" => event_routines(),
            "events:save-routine" => json!({ "routine": hook("hook"), "secret": "whsec_new" }),
            "events:rotate-secret" => json!({ "secret": "whsec_new" }),
            "events:give-secret-to-agent" => json!({ "name": "WEBHOOK_SECRET_1" }),
            "events:send-test-event" => json!({ "eventType": "order", "status": "started", "reason": null, "runId": "run-1" }),
            "events:list-activity" | "events:list-routine-runs" => json!([]),
            "acp-registry:search" | "acp-registry:installed" => json!([]),
            "acp-registry:status" => json!([{ "registryId": "one", "state": "installing", "message": null }]),
            "acp-registry:remove" => {
                let reason = "spawn /w/one: API_KEY=\"0123456789abcdef\"".to_owned();
                return Box::pin(async { Err(ServiceFailure::Failed(reason)) });
            }
            "custom-agents:list" => json!([custom_agent()]),
            "acp-registry:install" | "custom-agents:save" | "custom-agents:delete" => {
                json!({ "agents": [custom_agent()], "restart": "restarted" })
            }
            "routine-results:options" => json!([place("slack"), place("whatsapp")]),
            "routine-results:destination" => {
                let place = place("slack");
                json!({
                    "connectionId": place["connectionId"], "platform": "slack", "connectionName": "Studio",
                    "placeId": "c-1", "placeName": "general"
                })
            }
            "events:delete-routine" | "events:test-routine" | "events:set-secret" | "agent-import:read-hermes" => Value::Null,
            "agent-import:apply-hermes" => imported(),
            _ if CONNECTION_CHANNELS.iter().any(|group| channel.starts_with(group)) => connection_answer(channel),
            _ => json!({}),
        };
        Box::pin(async move { Ok(answer) })
    }
    fn has(&self, channel: &str) -> bool {
        channel.starts_with("servers:mcp:")
            || APP_CHANNELS.contains(&channel)
            || CONNECTION_CHANNELS.iter().any(|group| channel.starts_with(group))
    }
    fn call_for<'a>(&'a self, member: &'a MemberSummary, channel: &'a str, payload: Value) -> Answer<'a, Value> {
        self.0.lock().unwrap().push((channel.into(), json!([member.username, payload])));
        let answer = match channel {
            "leftover:start-job" => Err(ServiceFailure::Failed(text_with("error.team.leftoverBelowFloor", &[("floor", "20".into())]))),
            "leftover:remove-job" => Err(ServiceFailure::Failed("EACCES: permission denied, open '/w/file'".into())),
            "leftover:add-job" => Err(ServiceFailure::Input("Invalid leftover job.".into())),
            "crm:apply" => Ok(json!({ "ok": true, "id": null })),
            "crm:settings" => Ok(json!({ "enabled": true })),
            _ => Ok(json!({ "people": [], "settings": leftover_settings(), "jobs": [], "started": [] })),
        };
        Box::pin(async move { answer })
    }
    fn has_for_member(&self, channel: &str) -> bool {
        MEMBER_CHANNELS.iter().any(|group| channel.starts_with(group))
    }
    fn workspace_file<'a>(&'a self, agent: &'a str, path: &'a str, exact: bool) -> Answer<'a, std::path::PathBuf> {
        self.0.lock().unwrap().push(("file".into(), json!([agent, path, exact])));
        let found = if path == "page.html" { Ok(self.1.clone()) } else { Err(ServiceFailure::Failed("Outside.".into())) };
        Box::pin(async move { found })
    }
    fn shared_file<'a>(&'a self, path: &'a str) -> Answer<'a, std::path::PathBuf> {
        self.0.lock().unwrap().push(("shared".into(), json!(path)));
        let found = match path {
            "Shared/page.html" => Ok(self.1.clone()),
            "Shared/folder" => Err(ServiceFailure::Conflict("Shared path is a folder, not a file.".into())),
            _ => Err(ServiceFailure::Failed("Outside.".into())),
        };
        Box::pin(async move { found })
    }
    fn member_projects_root(&self) -> BoxFuture<'_, Option<std::path::PathBuf>> {
        Box::pin(async { None })
    }
    fn project_call<'a>(&'a self, _: &'a str, _: Value, _: Option<String>, _: Option<Value>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// Notes the key of each member's own places and archive.
struct Prefs(Calls);

impl Prefs {
    fn note(&self, call: &str, member_id: &str, answer: Value) -> Answer<'_, Value> {
        self.0.lock().unwrap().push((call.into(), json!(member_id)));
        Box::pin(async move { Ok(answer) })
    }
}

impl TeamMemberPrefs for Prefs {
    fn levels(&self, _: &str, _: &HashSet<String>) -> Value {
        Value::Null
    }
    fn set_level<'a>(&'a self, _: &'a str, _: &'a str, _: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn set_server_level<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn pins<'a>(&'a self, _: &'a str, _: &'a HashSet<String>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn set_pins<'a>(&'a self, _: &'a str, _: Value, _: &'a HashSet<String>, _: bool) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn placements<'a>(&'a self, member_id: &'a str) -> Answer<'a, Value> {
        self.note("placements", member_id, json!({ "placements": {}, "updatedAt": "2026-12-01T10:00:00.000Z" }))
    }
    fn set_placements<'a>(&'a self, member_id: &'a str, _: Value) -> Answer<'a, Value> {
        self.note("set-placements", member_id, json!({ "placements": {}, "updatedAt": "2026-12-01T10:00:00.000Z" }))
    }
    fn archive<'a>(&'a self, member_id: &'a str) -> Answer<'a, Value> {
        self.note("archive", member_id, json!({ "agents": [], "channels": [], "updatedAt": null }))
    }
    fn set_archive<'a>(&'a self, member_id: &'a str, _: Value) -> Answer<'a, Value> {
        self.note("set-archive", member_id, json!({ "agents": ["open"], "channels": [], "updatedAt": null }))
    }
}

struct Vault;

impl TeamApiVault for Vault {
    fn state(&self) -> Value {
        Value::Null
    }
    fn reload(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn save(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn delete(&self, _: String) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn reveal(&self, _: Value) -> Result<String, ServiceFailure> {
        Ok(String::new())
    }
    fn reset(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn codes(&self) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn import_csv(&self, _: String) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

struct Providers {
    lists: ProviderLists,
    calls: Calls,
}

impl Providers {
    fn note(&self, call: &str, provider: &str) {
        self.calls.lock().unwrap().push((call.into(), json!(provider)));
    }
}

impl TeamProviders for Providers {
    fn lists(&self) -> &ProviderLists {
        &self.lists
    }
    fn no_code_sign_in(&self, _: &str) -> String {
        String::new()
    }
    fn pasted_code(&self, code: &str) -> Result<String, String> {
        Ok(code.into())
    }
    fn parse_api_key(&self, body: &Map<String, Value>) -> Result<(String, String), String> {
        let field = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned).ok_or("Invalid key.");
        Ok((field("provider")?, field("key")?))
    }
    fn start_code_login<'a>(&'a self, provider: &'a str) -> Answer<'a, Value> {
        self.note("code", provider);
        Box::pin(async { Ok(json!({
                "kind": "link", "verificationUrl": "https://example.test/sign-in", "expiresAt": 1_900_000_000_000_i64
            })) })
    }
    fn submit_code_login<'a>(&'a self, _: &'a str, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn cancel_code_login<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn api_key_status<'a>(&'a self, _: &'a str) -> Answer<'a, String> {
        Box::pin(async { Ok("saved".into()) })
    }
    fn set_api_key<'a>(&'a self, provider: &'a str, _: &'a str) -> Answer<'a, ()> {
        self.note("key", provider);
        Box::pin(async { Ok(()) })
    }
    fn clear_api_key<'a>(&'a self, _: &'a str) -> Answer<'a, ()> {
        Box::pin(async { Ok(()) })
    }
    fn runtimes<'a>(&'a self, _: RuntimeAction, _: Option<&'a str>) -> Answer<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_list(&self) -> Value {
        Value::Null
    }
    fn custom_save(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_update(&self, _: Value, _: bool) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
    fn custom_remove(&self, _: Value) -> Answer<'_, Value> {
        Box::pin(async { Ok(Value::Null) })
    }
}

/// Makes `Plans`; `Taken` exists; every other name is refused.
struct Folders(Calls);

impl TeamFolders for Folders {
    fn agent_folders<'a>(&'a self, op: FolderOp, body: Value) -> Answer<'a, Option<Value>> {
        assert_eq!(op, FolderOp::Create);
        let name = body["name"].as_str().unwrap_or_default().to_owned();
        self.0.lock().unwrap().push(("create".into(), body));
        Box::pin(async move {
            match name.as_str() {
                "Plans" => Ok(Some(json!({
                    "path": "/home/Plans", "parentPath": "/home", "entries": [], "truncated": false, "home": "/home", "volumes": []
                }))),
                "Taken" => Err(ServiceFailure::Conflict("Exists.".into())),
                _ => Err(ServiceFailure::Input("Refused.".into())),
            }
        })
    }
    fn channel_folders<'a>(&'a self, _: FolderOp, _: Value) -> Answer<'a, Option<Value>> {
        Box::pin(async { Ok(None) })
    }
    fn has_channel<'a>(&'a self, _: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
}

/// The account of the host: it knows the owner, and notes each member that the host removes.
struct Account {
    owner: String,
    calls: Calls,
}

#[async_trait]
impl CentralAuth for Account {
    async fn list_remote_members(&self, _: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(vec![json!({
            "membershipId": self.owner, "email": "owner@example.test", "name": "Owner", "avatarUrl": null,
            "role": "owner", "status": "active", "createdAt": 1_700_000_000_000_i64
        })])
    }
    async fn remove_remote_member(&self, _: &str, id: &str) -> Result<(), ServiceError> {
        self.calls.lock().unwrap().push(("remove".into(), json!(id)));
        Ok(())
    }
}

struct Peer {
    port: u16,
    token: String,
    capabilities: String,
}

impl Peer {
    async fn send(&self, method: &str, target: &str, body: &[u8]) -> (u16, Value) {
        let (status, _, body) = self.exchange(method, target, body).await;
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }
    /// The status, the head in small letters and the body.
    async fn exchange(&self, method: &str, target: &str, body: &[u8]) -> (u16, String, String) {
        let mut request = format!(
            "{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
             CodeBot-App-Version: 1.2.3\r\nCodeBot-Capabilities: {}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n",
            self.capabilities,
            body.len()
        );
        if !self.token.is_empty() {
            request.push_str(&format!("Authorization: Bearer {}\r\n", self.token));
        }
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.expect("connect");
        stream.write_all(format!("{request}\r\n").as_bytes()).await.expect("write");
        stream.write_all(body).await.expect("write the body");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await.expect("read");
        let (head, body) = raw.split_once("\r\n\r\n").expect("a head");
        let status = head.split(' ').nth(1).and_then(|code| code.parse().ok()).expect("a status");
        (status, head.to_ascii_lowercase(), body.to_owned())
    }
    async fn get(&self, target: &str) -> (u16, Value) {
        self.send("GET", target, b"").await
    }
    async fn post(&self, target: &str, body: Value) -> (u16, Value) {
        self.send("POST", target, body.to_string().as_bytes()).await
    }
    fn with(&self, token: &Value) -> Self {
        Self { port: self.port, token: token.as_str().expect("a session").into(), capabilities: self.capabilities.clone() }
    }
}

struct World {
    app: Arc<HostApp>,
    calls: Calls,
    owner: Peer,
    member: Peer,
}

async fn world(folder: &Path) -> World {
    let (owner_id, invite) = {
        let store = open_team_store(folder);
        let mut store = store.lock();
        store.configure("Studio", "owner", PASSWORD).expect("configure");
        let invite = store.create_invite(TeamRole::Member, None, false).expect("an invitation").token;
        (store.owner_member_id().expect("an owner"), invite)
    };
    let (services, calls) = (AppServices::not_ready(), Calls::default());
    services.install_account(Arc::new(Account { owner: owner_id, calls: Arc::clone(&calls) }));
    let app = HostApp::new(folder, services, None);
    app.team_api().install_routes(|routes| {
        routes.set_agents(Arc::new(Levels(Arc::clone(&calls))));
        routes.set_agent_import(Arc::new(Import(Arc::clone(&calls))));
        routes.set_instance_transfer(Arc::new(Transfer(Arc::clone(&calls))));
        routes.set_chat_agents(Arc::new(Chat(Arc::clone(&calls))));
        routes.set_app(Arc::new(App(Arc::clone(&calls), folder.join("page.html"))));
        routes.set_vault(Arc::new(Vault));
        routes.set_member_prefs(Arc::new(Prefs(Arc::clone(&calls))));
        routes.set_folders(Arc::new(Folders(Arc::clone(&calls))));
        let lists = ProviderLists { agent: PROVIDERS, managed: PROVIDERS, tool_runtimes: &[], key_only: &[], installers: &[] };
        routes.set_providers(Arc::new(Providers { lists, calls: Arc::clone(&calls) }));
    });
    let status = app.service.start_loopback_only().await.expect("the loopback host starts");
    let url = status["apiUrl"].as_str().expect("an API address");
    let port = url.rsplit(':').next().and_then(|port| port.parse().ok()).expect("a port");
    let guest = Peer { port, token: String::new(), capabilities: String::new() };
    let (code, support) = guest.get("/v1/compatibility").await;
    assert_eq!(code, 200, "{support}");
    let names = |field: &str| -> Vec<String> { serde_json::from_value(support[field].clone()).expect("a list") };
    let lists = CapabilityLists { capabilities: names("capabilities"), absent: names("absent") };
    let guest = Peer { capabilities: expand_capabilities_v10(&lists).join(","), ..guest };
    let (_, owner) = guest.post("/v1/auth/login", json!({ "username": "owner", "password": PASSWORD })).await;
    let join = json!({ "username": "member.one", "password": "member password 1", "inviteToken": invite });
    let (_, member) = guest.post("/v1/join", join).await;
    let (owner, member) = (guest.with(&owner["sessionToken"]), guest.with(&member["sessionToken"]));
    calls.lock().unwrap().clear();
    World { app, calls, owner, member }
}

impl World {
    /// The payload of the last call of `channel`.
    fn last(&self, channel: &str) -> Value {
        let calls = self.calls.lock().unwrap();
        calls.iter().rev().find(|(name, _)| name == channel).map(|(_, payload)| payload.clone()).expect("a call")
    }
    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_joined_server_advertises_the_names_that_its_routes_serve() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let names: Vec<&str> = world.owner.capabilities.split(',').collect();
    for name in agents::CAPABILITIES.iter().chain(chat_extras::AGENT_CAPABILITIES).chain(&[
        "agent-create-model",
        "any-file-attachments",
        "conversation-pagination",
        "eml-attachments",
        "media-attachments",
        "message-client-id-v1",
        "mp4-attachments",
        "svg-attachments",
        "ui-block-preview-edit-v1",
        "zip-attachments",
        "agent-hidden-work",
        "vault-member-save-v1",
        "claude-api-key-v1",
        "codex-api-key-v1",
        "mistral-code-sign-in-v1",
        "antigravity-code-sign-in-v1",
        "mcp-accounts-v1",
        "member-leave-v1",
        "agent-folder-create-v1",
        "agent-welcome-v1",
        "sidebar-placements-v1",
        "sidebar-archive-v1",
        "installed-skills",
        "github-skills-v1",
        "events-v1",
        "webhook-tests-v1",
        "webhook-sender-secret-v1",
        "webhook-agent-secret-v1",
        "routine-run-command-v1",
        "routine-pause-reasons-v1",
        "routine-run-place-v1",
        "routines-once-v1",
        "attachment-preview-v1",
        "workspace-directory-v1",
        "routine-recovery-v1",
        "acp-registry-v1",
        "custom-agents-v1",
        "routine-results-v1",
        "routine-results-whatsapp-v1",
        "leftover-limits-v1",
        "crm-v1",
        "connectors-v1",
        "discord-access-v1",
        "whatsapp-connector-v1",
        "whatsapp-read-only-v1",
        "whatsapp-status-reactions-v1",
        "whatsapp-working-message-v1",
        "bitwarden-connector-v1",
        "onepassword-connector-v1",
        "password-managers-v1",
        "agent-import-v1",
        "agent-import-v2",
        "hermes-import-v1",
        "instance-transfer-v1",
        "instance-transfer-chunks-v1",
        "instance-transfer-full-copy-v1",
    ]) {
        assert!(names.contains(name), "advertises {name}");
    }
    for name in ["agent-access-v1", "agent-profile-generation", "agent-activity"] {
        assert!(!names.contains(&name), "does not advertise {name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_chat_of_a_joined_server_takes_pages_files_message_ids_and_previews() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let member = &world.member;

    assert_eq!(member.get("/v1/agents/open/conversation-page?around=m-7&limit=20").await.0, 200);
    assert_eq!(world.last("agent:read-conversation-page")["anchor"], json!({ "type": "around", "messageId": "m-7" }));
    assert_eq!(member.get("/v1/agents/open/conversation-page?before=c-1").await.0, 200);
    assert_eq!(world.last("agent:read-conversation-page")["anchor"], json!({ "type": "before", "cursor": "c-1" }));
    assert_eq!(member.get("/v1/agents/secret/conversation-page?around=m-7").await.0, 404);

    for (name, mime) in [
        ("logo.svg", "image/svg+xml"),
        ("mail.eml", "message/rfc822"),
        ("files.zip", "application/zip"),
        ("clip.mp4", "video/mp4"),
        ("sound.mp3", "audio/mpeg"),
        ("model.blend", "application/x-unknown"),
    ] {
        let target = format!("/v1/attachments?name={name}&mime={}", mime.replace('+', "%2B"));
        let (status, draft) = member.send("POST", &target, &[0, 159, 146, 150]).await;
        assert_eq!((status, &draft["name"], &draft["mimeType"], &draft["size"]), (201, &json!(name), &json!(mime), &json!(4)));
    }

    let too_large = vec![0_u8; 100 * 1024 * 1024 + 1];
    let refused = json!({ "error": text("error.remote.fileTooLarge") });
    assert_eq!(member.send("POST", "/v1/attachments?name=film.mp4", &too_large).await, (413, refused), "no other file in its place");
    drop(too_large);

    let message = json!({ "text": "Hi", "clientMessageId": "client-1" });
    assert_eq!(member.post("/v1/agents/quiet/messages", message.clone()).await.0, 202, "a hidden agent still works");
    assert_eq!(world.last("agent:send-message")["clientMessageId"], "client-1");
    let queued = json!({ "text": "Later", "busyMessageMode": "queue" });
    assert_eq!(member.post("/v1/agents/open/messages", queued).await.0, 202);
    assert_eq!(world.last("agent:send-message")["busyMessageMode"], "queue", "a member's busy message choice reaches the host");
    let before = world.count();
    assert_eq!(member.post("/v1/agents/seen/messages", message).await.0, 403);

    let answers = json!({ "_preview": ["{\"subject\":\"New\"}"] });
    assert_eq!(member.post("/v1/prompts/respond", json!({ "requestId": "seen", "answers": answers })).await.0, 403);
    assert_eq!(world.count(), before, "a refused request reaches no service");
    assert_eq!(member.post("/v1/prompts/respond", json!({ "requestId": "open", "answers": answers })).await.0, 204);
    assert_eq!(world.last("agent:respond-to-prompt"), json!({ "requestId": "open", "answers": answers }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_saves_a_secret_only_for_an_agent_they_can_write_to() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = "/v1/browser-secrets/respond-and-save";
    let body = |agent: &str| json!({ "agentId": agent, "requestId": "r-1", "secret": "typed" });
    assert_eq!(world.member.post(route, body("seen")).await.0, 403);
    assert_eq!(world.member.post(route, body("secret")).await.0, 404);
    assert_eq!(world.count(), 0);
    assert_eq!(world.member.post(route, body("open")).await.0, 200);
    assert_eq!(world.last("agent:respond-to-browser-secret")["saveToVault"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_makes_an_agent_with_a_model_or_changes_a_provider() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let create = json!({
        "name": "Bob", "description": "d", "avatarSeed": "seed:2", "avatarHue": 30, "initialMessage": "Hello",
        "provider": "claude", "model": "sonnet", "reasoningEffort": "low" });
    let (status, made) = world.owner.post("/v1/agents", create).await;
    assert_eq!((status, &made["id"]), (201, &json!("made")));
    assert_eq!(world.last("agent:create")["welcome"], true);
    let input = &world.last("agent:create")["input"];
    assert_eq!((&input["provider"], &input["model"], &input["reasoningEffort"]), (&json!("claude"), &json!("sonnet"), &json!("low")));

    let before = world.count();
    let key = |provider: &str| json!({ "provider": provider, "key": "not-a-real-key" });
    for provider in ["claude", "codex"] {
        assert_eq!(world.member.post("/v1/admin/providers/v8/api-key/set", key(provider)).await.0, 403);
    }
    for provider in ["mistral", "antigravity"] {
        let start = json!({ "provider": provider });
        assert_eq!(world.member.post("/v1/admin/providers/v8/code-login/start", start).await.0, 403);
    }
    assert_eq!(world.count(), before);
    for provider in ["claude", "codex"] {
        assert_eq!(world.owner.post("/v1/admin/providers/v8/api-key/set", key(provider)).await.0, 200);
        assert_eq!(world.last("key"), provider);
    }
    for provider in ["mistral", "antigravity"] {
        let start = json!({ "provider": provider });
        assert_eq!(world.owner.post("/v1/admin/providers/v8/code-login/start", start).await.0, 200);
        assert_eq!(world.last("code"), provider);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_mcp_sign_in_keeps_the_account_of_the_address() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let url = "https://mcp.example.test/mcp#account-2";
    let config = json!({ "config": {
        "id": "m1", "name": "Mail", "transport": "http", "url": url, "enabled": true,
        "command": "", "args": [], "env": [], "envPassthrough": [], "workingDirectory": "", "headers": []
    } });
    assert_eq!(world.owner.post("/v1/admin/mcp-servers/sign-in/start", config).await.0, 200);
    for _ in 0..100 {
        if world.calls.lock().unwrap().iter().any(|(channel, _)| channel == "servers:mcp:sign-in") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(world.last("servers:mcp:sign-in").to_string().contains(url));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_who_leaves_is_removed_from_the_server() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let active = || world.app.team_api().store().lock().list_stored_members().iter().filter(|member| !member.disabled).count();
    assert_eq!(active(), 2);
    assert_eq!(world.member.post("/v1/team/leave", json!({})).await.0, 204);
    assert!(world.last("remove").as_str().is_some_and(|id| !id.is_empty()), "the account removes the member");
    assert_eq!(active(), 1);
    assert_eq!(world.member.get("/v1/agents").await.0, 401, "the session ends");
    assert_ne!(world.owner.post("/v1/team/leave", json!({})).await.0, 204, "the owner stays");
    assert_eq!(active(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_makes_a_folder_on_the_server() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = world(folder.path()).await;
    let route = "/v1/admin/agents/folders/create";
    let body = |agent: &str, name: &str| json!({ "agentId": agent, "path": "/home", "name": name });
    assert_eq!(world.member.post(route, body("open", "Plans")).await.0, 403);
    assert_eq!(world.owner.post(route, body("nobody", "Plans")).await.0, 404);
    assert_eq!(Peer { token: String::new(), ..world.owner.with(&json!("x")) }.post(route, body("open", "Plans")).await.0, 401);
    assert_eq!(world.count(), 0);
    let (status, listing) = world.owner.post(route, body("open", "Plans")).await;
    assert_eq!((status, &listing["path"]), (200, &json!("/home/Plans")));
    assert_eq!(world.last("create"), body("open", "Plans"));
    assert_eq!(world.owner.post(route, body("open", "Taken")).await.0, 409);
    assert_eq!(world.owner.post(route, body("open", "..")).await.0, 400);
    let before = world.count();
    world.owner.capabilities = "agent-folders-v1".into();
    assert_eq!(world.owner.post(route, body("open", "Plans")).await.0, 400, "an app without the name");
    assert_eq!(world.count(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_member_keeps_their_own_places_and_archive() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let change = json!({ "changes": [{ "kind": "agent", "id": "open", "archived": true }] });
    for (route, body, call) in [
        ("/v1/sidebar-placements", json!({}), "placements"),
        ("/v1/sidebar-placements/set", json!({ "placements": {} }), "set-placements"),
        ("/v1/sidebar-archive", json!({}), "archive"),
        ("/v1/sidebar-archive/set", change, "set-archive"),
    ] {
        assert_eq!(world.member.post(route, body.clone()).await.0, 200, "{route}");
        let member = world.last(call);
        assert!(member != "owner" && member.as_str().is_some_and(|id| !id.is_empty()), "{route}: {member}");
        assert_eq!(world.owner.post(route, body.clone()).await.0, 200, "{route}");
        assert_eq!(world.last(call), "owner", "{route}");
        let guest = Peer { token: String::new(), ..world.member.with(&json!("x")) };
        assert_eq!(guest.post(route, body).await.0, 401, "{route}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_sees_the_skills_of_the_agents_they_see() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = world(folder.path()).await;
    let ids = |skills: &Value| -> Vec<String> {
        skills.as_array().into_iter().flatten().filter_map(|skill| skill["id"].as_str().map(str::to_owned)).collect()
    };
    world.member.capabilities.push_str(",skill-problems-v1");
    let (status, skills) = world.member.get("/v1/agents/seen/skills").await;
    assert_eq!((status, ids(&skills)), (200, vec!["works".to_owned(), "broken".to_owned()]));
    assert_eq!(world.last("agent:list-installed-skills"), "seen");
    let before = world.count();
    assert_eq!(world.member.get("/v1/agents/secret/skills").await.0, 404);
    assert_eq!(world.owner.get("/v1/agents/nobody/skills").await.0, 404);
    assert_eq!(world.count(), before);
    world.member.capabilities = "installed-skills".into();
    assert_eq!(ids(&world.member.get("/v1/agents/open/skills").await.1), ["works"], "an app that does not know the problems");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_reads_and_adds_skills_of_github() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let link = json!({ "link": "https://github.com/studio/skills" });
    let install = json!({ "agentId": "open", "skillId": format!("github:studio/skills@{}:one", "a".repeat(40)) });
    assert_eq!(world.member.post("/v1/admin/skills/github/read", link.clone()).await.0, 403);
    assert_eq!(world.member.post("/v1/admin/skills/install", install).await.0, 403);
    assert_eq!(world.count(), 0);
    let (status, source) = world.owner.post("/v1/admin/skills/github/read", link).await;
    assert_eq!((status, &source["skills"][0]["slug"]), (200, &json!("one")));
    assert_eq!(world.last("agent:admin:read-github-skills"), "https://github.com/studio/skills");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_uses_the_webhooks_and_their_secrets() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let owner = json!({ "kind": "agent", "id": "open" });
    let hook = json!({ "owner": owner, "id": "hook" });
    let save = json!({
        "owner": owner, "id": "hook", "name": "hook", "instruction": "Do it.", "active": true, "timezone": "UTC",
        "trigger": { "kind": "webhook", "eventType": "order", "filters": [] }
    });
    let mut secret = hook.clone();
    secret["secret"] = json!("whsec_from_the_sender");
    let routes = [
        ("/v1/admin/events/status", json!({}), "events:get-status", "connected"),
        ("/v1/admin/events/routines/save", save.clone(), "events:save-routine", "secret"),
        ("/v1/admin/events/routines/delete", hook.clone(), "events:delete-routine", ""),
        ("/v1/admin/events/routines/test", hook.clone(), "events:test-routine", ""),
        ("/v1/admin/events/routines/rotate-secret", hook.clone(), "events:rotate-secret", "secret"),
        ("/v1/admin/events/activity", json!({ "owner": owner, "routineId": "hook" }), "events:list-activity", ""),
        ("/v1/admin/events/routines/set-secret", secret, "events:set-secret", ""),
        ("/v1/admin/events/routines/give-secret-to-agent", hook.clone(), "events:give-secret-to-agent", "name"),
        ("/v1/admin/webhook-tests/send", hook.clone(), "events:send-test-event", "status"),
        ("/v1/admin/routine-recovery/routines/save", save.clone(), "events:save-routine", "secret"),
        ("/v1/admin/routine-recovery/runs", json!({ "owner": owner, "routineId": "hook" }), "events:list-routine-runs", ""),
    ];
    for (route, body, _, _) in &routes {
        assert_eq!(world.member.post(route, body.clone()).await.0, 403, "{route}");
    }
    let list = json!({ "owner": owner });
    assert_eq!(world.member.post("/v1/admin/events/routines/list", list.clone()).await.0, 403);
    assert_eq!(world.count(), 0, "a refused request reaches no service");
    for (route, body, channel, field) in routes {
        let (status, answer) = world.owner.post(route, body.clone()).await;
        assert_eq!(status, 200, "{route}: {answer}");
        assert!(field.is_empty() || !answer[field].is_null(), "{route}: {answer}");
        let payload = world.last(channel);
        assert!(payload == body || payload.is_null(), "{route}: {payload}");
    }
    let (_, routines) = world.owner.post("/v1/admin/events/routines/list", list).await;
    let ids: Vec<&Value> = routines.as_array().expect("a list").iter().map(|routine| &routine["id"]).collect();
    assert_eq!(ids, ["daily", "hook"], "a routine that runs once has its own routes");
    let mut later = save;
    later["id"] = json!("later");
    assert_eq!(world.owner.post("/v1/admin/events/routines/save", later).await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_gets_the_shell_command_of_a_routine() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = "/v1/admin/routines/run-command";
    let body = |agent: &str| json!({ "agentId": agent, "routineId": "daily" });
    for agent in ["open", "own"] {
        assert_eq!(world.member.post(route, body(agent)).await.0, 403);
    }
    assert_eq!(world.owner.post(route, body("nobody")).await.0, 404);
    assert_eq!(world.count(), 0);
    assert_eq!(world.owner.post(route, body("open")).await, (200, json!({ "command": "codebot run daily" })));
    assert_eq!(world.last("agent:automation-run-command"), body("open"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_sees_why_a_routine_is_paused_without_the_webhooks() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = "/v1/routine-pause-reasons";
    assert_eq!(world.member.post(route, json!({ "agentId": "secret" })).await.0, 404);
    assert_eq!(world.count(), 0);
    let reasons = json!({ "routines": [{ "routineId": "daily", "scheduledFor": AT }] });
    assert_eq!(world.member.post(route, json!({ "agentId": "seen" })).await, (200, reasons));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_the_run_place_needs_manage() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let (list, set) = ("/v1/routine-run-places", "/v1/routine-run-places/set");
    let place = |agent: &str, routine: &str| json!({ "agentId": agent, "routineId": routine, "runIn": "thread" });
    assert_eq!(world.member.post(list, json!({ "agentId": "secret" })).await.0, 404);
    assert_eq!(world.member.post(set, place("secret", "daily")).await.0, 404);
    assert_eq!(world.member.post(set, place("open", "daily")).await.0, 403);
    assert_eq!(world.count(), 0);
    let daily = json!({ "routines": [{ "routineId": "daily", "runIn": "chat" }] });
    assert_eq!(world.member.post(list, json!({ "agentId": "seen" })).await, (200, daily), "no webhook for a member");
    assert_eq!(world.owner.post(list, json!({ "agentId": "open" })).await.1["routines"][1]["routineId"], "hook");
    assert_eq!(world.member.post(set, place("own", "hook")).await.0, 404, "no webhook for a member");
    let set_place = json!({ "routineId": "daily", "runIn": "thread" });
    assert_eq!(world.member.post(set, place("own", "daily")).await, (200, set_place));
    assert_eq!(world.last("agent:update-routine"), place("own", "daily"));
    assert_eq!(world.owner.post(set, place("open", "hook")).await.0, 200);
    let saved = world.last("events:save-routine");
    assert_eq!((&saved["runIn"], &saved["trigger"]["eventType"]), (&json!("thread"), &json!("order")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_routine_that_runs_once_needs_manage_on_the_agents_that_run_it() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let [list, create, update] = ["list", "create", "update"].map(|action| format!("/v1/routines-once/{action}"));
    let owner = |kind: &str, id: &str| json!({ "kind": kind, "id": id });
    let new = |kind: &str, id: &str| {
        json!({
            "owner": owner(kind, id), "name": "later", "instruction": "Do it.", "active": true, "timezone": "UTC", "schedule": once()
        })
    };
    let change = |kind: &str, id: &str| json!({ "owner": owner(kind, id), "id": "later", "active": false });
    assert_eq!(world.member.post(&list, json!({ "owner": owner("agent", "secret") })).await.0, 404);
    assert_eq!(world.member.post(&create, new("agent", "secret")).await.0, 404);
    assert_eq!(world.member.post(&create, new("agent", "open")).await.0, 403);
    assert_eq!(world.member.post(&update, change("agent", "seen")).await.0, 403);
    assert_eq!(world.member.post(&create, new("channel", "c-1")).await.0, 404, "not a channel they see");
    assert_eq!(world.member.post(&update, change("channel", "c-1")).await.0, 404);
    assert_eq!(world.member.post(&list, json!({ "owner": owner("channel", "c-1") })).await.0, 404);
    assert_eq!(world.member.post(&create, new("channel", "c-2")).await.0, 403);
    assert_eq!(world.member.post(&update, change("channel", "c-2")).await.0, 403);
    assert_eq!(world.count(), 0);
    assert_eq!(world.member.post(&list, json!({ "owner": owner("channel", "c-2") })).await.0, 200);

    let (status, seen) = world.member.post(&list, json!({ "owner": owner("agent", "seen") })).await;
    assert_eq!((status, seen["routines"].as_array().map(Vec::len), &seen["routines"][0]["id"]), (200, Some(1), &json!("later")));
    assert_eq!(world.member.post(&create, new("agent", "own")).await.0, 201);
    let made = world.last("agent:create-routine");
    assert_eq!((&made["agentId"], &made["schedule"]["kind"]), (&json!("own"), &json!("once")));
    assert_eq!(world.member.post(&update, change("agent", "own")).await.0, 200);
    assert_eq!(world.last("agent:update-routine"), json!({ "agentId": "own", "routineId": "later", "active": false }));
    for (peer, channel) in [(&world.member, "c-3"), (&world.owner, "c-1"), (&world.owner, "c-2")] {
        assert_eq!(peer.post(&create, new("channel", channel)).await.0, 201);
        assert_eq!(world.last("agent:channel-routines:create")["channelId"], channel);
        assert_eq!(peer.post(&update, change("channel", channel)).await.0, 200);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_gets_the_small_copy_of_a_picture() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = |id: &str| format!("/v1/attachments/{id}/preview");
    assert_eq!(world.member.get(&route("photo")).await.0, 403);
    assert_eq!(world.owner.get(&route("gone")).await.0, 404);
    assert_eq!(world.owner.get(&route("notes")).await.0, 415);
    assert_eq!(world.count(), 0);
    assert_eq!(world.owner.get(&route("photo")).await, (200, json!("small")));
    assert_eq!(world.last("preview"), "/w/file");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_lists_the_folder_of_an_agent() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let route = "/v1/workspace-directory";
    let body = |agent: &str| json!({ "agentId": agent, "path": "." });
    for agent in ["open", "own", "secret"] {
        assert_eq!(world.member.post(route, body(agent)).await.0, 403);
    }
    assert_eq!(world.owner.post(route, body("nobody")).await.0, 404);
    assert_eq!(world.count(), 0);
    let (status, listing) = world.owner.post(route, body("open")).await;
    assert_eq!((status, &listing["entries"][0]["name"]), (200, &json!("plan.md")));
    assert_eq!(world.last("agent:list-workspace-directory"), body("open"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_opens_a_file_of_an_agent_and_no_browser_runs_it() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let page = "<script>alert(1)</script>";
    std::fs::write(folder.path().join("page.html"), page).expect("a file");
    let route = |agent: &str, path: &str| format!("/v1/workspace-files?botId={agent}&path={path}");
    for (agent, status) in [("open", 403), ("own", 403), ("secret", 404)] {
        assert_eq!(world.member.get(&route(agent, "page.html")).await.0, status, "{agent}");
    }
    assert_eq!(world.owner.get(&route("nobody", "page.html")).await.0, 404);
    assert_eq!(world.owner.get("/v1/workspace-files?botId=open").await.0, 400);
    assert_eq!(world.count(), 0);
    let (status, head, body) = world.owner.exchange("GET", &format!("{}&exact=1", route("open", "page.html")), b"").await;
    assert_eq!((status, body.as_str()), (200, page));
    for header in [
        "content-type: application/octet-stream",
        "x-content-type-options: nosniff",
        "content-disposition: attachment; filename*=utf-8''page.html",
    ] {
        assert!(head.contains(header), "{header}: {head}");
    }
    assert_eq!(world.last("file"), json!(["open", "page.html", true]));
    assert_eq!(world.owner.get(&route("open", "../other/note.txt")).await.0, 404, "a path that the app refuses");
    let large = std::fs::File::create(folder.path().join("page.html")).expect("a file");
    large.set_len(100 * 1024 * 1024 + 1).expect("a large file");
    assert_eq!(world.owner.get(&route("open", "page.html")).await.0, 413);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_opens_a_file_of_the_shared_folder() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    std::fs::write(folder.path().join("page.html"), "plan").expect("a file");
    let route = |path: &str| format!("/v1/shared-files?path={path}");
    assert_eq!(world.member.get(&route("Shared/page.html")).await.0, 403);
    assert_eq!(world.owner.get("/v1/shared-files").await.0, 400);
    assert_eq!(world.count(), 0);
    let (status, head, body) = world.owner.exchange("GET", &route("Shared/page.html"), b"").await;
    assert_eq!((status, body.as_str()), (200, "plan"));
    assert!(head.contains("content-disposition: attachment; filename*=utf-8''page.html"), "{head}");
    assert!(head.contains("x-content-type-options: nosniff"), "{head}");
    assert_eq!(world.owner.get(&route("Shared/folder")).await.0, 400);
    assert_eq!(world.owner.get(&route("../codebot.db")).await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_has_their_own_leftover_limits_and_only_an_admin_the_customers() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let (status, overview) = world.member.post("/v1/leftover-limits", json!({})).await;
    assert_eq!((status, &overview["settings"]), (200, &leftover_settings()));
    assert_eq!(world.last("leftover:overview"), json!(["member.one", null]));
    let settings = leftover_settings();
    assert_eq!(world.member.post("/v1/leftover-limits/settings", settings.clone()).await.0, 200);
    assert_eq!(world.last("leftover:save-settings"), json!(["member.one", settings]));
    let job = json!({ "jobId": "job-1" });
    let refused = text_with("error.team.leftoverBelowFloor", &[("floor", "20".into())]);
    assert_eq!(world.member.post("/v1/leftover-limits/jobs/start", job.clone()).await, (409, json!({ "error": refused })));
    let hidden = json!({ "error": text("error.team.requestFailed") });
    let refused = world.member.post("/v1/leftover-limits/jobs/remove", job.clone()).await;
    assert_eq!(refused, (500, hidden), "a path stays in the log");
    let reason = json!({ "error": "EACCES: permission denied, open '/w/file'" });
    let refused = world.owner.post("/v1/leftover-limits/jobs/remove", job).await;
    assert_eq!(refused, (500, reason), "the owner of the host reads the reason");
    let empty = json!({ "prompt": " ", "agentId": "open" });
    let invalid = json!({ "error": "Invalid leftover job." });
    assert_eq!(world.member.post("/v1/leftover-limits/jobs/add", empty).await, (400, invalid));

    let before = world.count();
    let change = json!({ "kind": "customer-delete", "customerId": "c-1" });
    for (route, body) in [("/v1/crm/settings", json!({})), ("/v1/crm/apply", change.clone())] {
        assert_eq!(world.member.post(route, body).await.0, 403, "{route}");
    }
    assert_eq!(world.count(), before, "a refused request reaches no service");
    assert_eq!(world.owner.post("/v1/crm/settings", json!({})).await, (200, json!({ "enabled": true })));
    assert_eq!(world.owner.post("/v1/crm/apply", change.clone()).await, (200, json!({ "ok": true, "id": null })));
    assert_eq!(world.last("crm:apply"), json!(["owner", change]), "the change has the name of the person");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_uses_the_agent_programs_and_the_places_for_results() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut world = world(folder.path()).await;
    let routine = json!({ "agentId": "open", "routineId": "daily" });
    let save = json!({ "id": "agent-one", "name": "One", "command": "one", "args": [], "env": [], "usagePrompt": null });
    let registry = json!({ "registryId": "one" });
    let routes = [
        ("/v1/admin/custom-agents/list", json!({}), "custom-agents:list", Value::Null),
        ("/v1/admin/custom-agents/save", save.clone(), "custom-agents:save", save),
        ("/v1/admin/custom-agents/delete", json!({ "id": "agent-one" }), "custom-agents:delete", json!({ "id": "agent-one" })),
        ("/v1/admin/acp-registry/search", json!({ "query": "co" }), "acp-registry:search", json!("co")),
        ("/v1/admin/acp-registry/installed", json!({}), "acp-registry:installed", Value::Null),
        ("/v1/admin/acp-registry/status", json!({}), "acp-registry:status", Value::Null),
        (
            "/v1/admin/acp-registry/install",
            json!({ "registryId": "one", "customAgentId": "agent-one" }),
            "acp-registry:install",
            json!({ "registryId": "one", "customAgentId": "agent-one" }),
        ),
        ("/v1/admin/acp-registry/cancel", registry.clone(), "acp-registry:cancel", json!("one")),
        ("/v1/admin/routine-results/options", json!({}), "routine-results:options", Value::Null),
        ("/v1/admin/routine-results/destination", routine.clone(), "routine-results:destination", routine),
    ];
    for (route, body, _, _) in &routes {
        assert_eq!(world.member.post(route, body.clone()).await.0, 403, "{route}");
    }
    assert_eq!(world.count(), 0, "a refused request reaches no service");
    for (route, body, channel, payload) in routes {
        let (status, answer) = world.owner.post(route, body).await;
        assert_eq!(status, 200, "{route}: {answer}");
        assert_eq!(world.last(channel), payload, "{route}");
    }
    let (_, agents) = world.owner.post("/v1/admin/custom-agents/list", json!({})).await;
    assert_eq!((&agents[0]["resolvedCommand"], &agents[0]["usagePrompt"]), (&json!("/w/one"), &Value::Null));
    let (_, places) = world.owner.post("/v1/admin/routine-results/options", json!({})).await;
    assert_eq!(places["connections"].as_array().map(Vec::len), Some(2));
    let without_whatsapp = world.owner.capabilities.split(',').filter(|name| *name != "routine-results-whatsapp-v1");
    world.owner.capabilities = without_whatsapp.collect::<Vec<_>>().join(",");
    let (_, places) = world.owner.post("/v1/admin/routine-results/options", json!({})).await;
    assert_eq!(places["connections"].as_array().map(Vec::len), Some(1), "an older app does not know WhatsApp here");
    let (status, refused) = world.owner.post("/v1/admin/acp-registry/remove", registry).await;
    let reason = refused["error"].as_str().unwrap_or_default();
    assert!(status == 409 && reason.starts_with("spawn /w/one") && !reason.contains("0123456789abcdef"), "{status} {refused}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_uses_the_connections_of_the_computer() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let formats: Value = serde_json::from_str(include_str!("../../team/data/wire-schemas.json")).expect("the wire formats");
    let connection = |path: &String| path.starts_with("/v1/admin/connectors/") || path.starts_with("/v1/admin/password-managers/");
    let formats: Vec<_> = formats.as_object().expect("a map").iter().filter(|(path, _)| connection(path)).collect();
    assert!(formats.len() > 40, "{}", formats.len());
    for (path, format) in &formats {
        assert_eq!(world.member.post(path, sample(&format["request"])).await.0, 403, "{path}");
    }
    assert_eq!(world.count(), 0, "a refused request reaches no service");
    let mut answers = std::collections::HashMap::new();
    for (path, format) in &formats {
        let (status, answer) = world.owner.post(path, sample(&format["request"])).await;
        assert_eq!(status, 200, "{path}: {answer}");
        answers.insert(path.trim_start_matches("/v1/admin/"), answer);
    }
    assert_eq!(world.count(), formats.len());

    let opened = |channel: &str| world.calls.lock().unwrap().iter().any(|(name, _)| name == channel);
    for channel in ["messaging:host-connect", "messaging:host-reconnect", "github-connector:host-connect"] {
        assert!(!opened(channel), "{channel} opens a page on this computer");
    }
    assert_eq!(answers["connectors/messaging/connect"], json!({ "url": "https://example.test/install", "nonce": "n-1" }));
    assert_eq!(world.last("password-managers:host-cancel"), "w-1");
    assert_eq!(answers["password-managers/list"]["managers"][0]["signInUrl"], "https://example.test/sign-in");
    assert_eq!(answers["connectors/whatsapp/read-only"], json!({ "numbers": [{ "workspaceId": "w-1", "readOnly": ["s-1"] }] }));
    let bitwarden = json!({ "state": "connected", "serverUrl": "https://vault.example.test", "error": null });
    assert_eq!(answers["connectors/bitwarden/status"], bitwarden);
    let onepassword = json!({ "state": "connected", "vaultNames": ["Team"], "loginCount": 2, "error": null });
    assert_eq!(answers["connectors/onepassword/status"], onepassword, "the accounts stay on this computer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_member_brings_agents_from_another_app_and_only_an_admin_those_of_hermes() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let member = &world.member;
    let zip = vec![0_u8; 8 * 1024 * 1024];
    let (status, preview) = member.send("POST", "/v1/agent-import/stage", &zip).await;
    assert_eq!((status, &preview["token"]), (200, &json!("w-1")), "{preview}");
    let staged = world.last("import:stage");
    assert_eq!(staged[0], json!(zip.len()));
    let owner = staged[1].as_str().expect("the id of the member").to_owned();

    assert_eq!(member.post("/v1/agent-import/v2/open", json!({ "size": 9_000_000_000_u64 })).await, (200, json!({ "uploadId": "u-1" })));
    assert_eq!(world.last("import:open"), json!([9_000_000_000_u64, owner]));
    let chunk = "/v1/agent-import/v2/chunk?upload=u-1&offset=";
    assert_eq!(member.send("POST", &format!("{chunk}0"), &zip).await, (200, json!({ "received": zip.len() })));
    assert_eq!(world.last("import:write"), json!(["u-1", 0, zip.len(), owner]));
    let larger = [zip.clone(), vec![0]].concat();
    assert_eq!(member.send("POST", &format!("{chunk}0"), &larger).await.0, 413, "one part has a limit");
    let closed = json!({ "error": text("error.import.exportClosed") });
    assert_eq!(member.send("POST", &format!("{chunk}5"), &[1]).await, (409, closed));
    for offset in ["", "-1", "1.5", "x"] {
        assert_eq!(member.send("POST", &format!("{chunk}{offset}"), &[1]).await.0, 400, "{offset}");
    }
    assert_eq!(member.post("/v1/agent-import/v2/stage", json!({ "uploadId": "u-1" })).await.0, 200);
    assert_eq!(world.last("import:stage-parts"), json!("u-1"));

    let input = json!({ "token": "t-1", "keys": ["a"], "channelKeys": [], "timezone": "Europe/Berlin" });
    let mut made = imported();
    made["agents"] = json!([{ "agentId": "new", "name": "new" }]);
    assert_eq!(member.post("/v1/agent-import/apply", input.clone()).await, (200, made.clone()));
    assert_eq!(world.last("import:apply"), json!([input, "member.one"]));
    assert_eq!(world.last("claim"), json!([owner, ["new"]]), "the new agent belongs to the member");
    assert_eq!(member.post("/v1/agent-import/discard", json!({ "token": "t-1" })).await, (200, json!({})));
    assert_eq!(world.last("import:discard"), json!(["t-1", owner]));

    let choice = json!({ "token": "t-2", "profiles": [{ "key": "default", "allow": [] }] });
    let routes = [("read", json!({})), ("apply", choice.clone()), ("discard", json!({ "token": "t-2" }))];
    let before = world.count();
    for (route, body) in &routes {
        assert_eq!(member.post(&format!("/v1/hermes-import/{route}"), body.clone()).await.0, 403, "{route}");
    }
    assert_eq!(world.count(), before, "a refused request reaches no service");
    let [read, apply, discard] = routes.map(|(route, body)| (format!("/v1/hermes-import/{route}"), body));
    assert_eq!(world.owner.post(&read.0, read.1).await, (200, Value::Null), "a computer without Hermes");
    assert_eq!(world.owner.post(&apply.0, apply.1).await, (200, made));
    assert_eq!(world.last("agent-import:apply-hermes"), choice);
    assert_eq!(world.owner.post(&discard.0, discard.1).await, (200, json!({})));
    assert_eq!(world.last("agent-import:discard-hermes"), "t-2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_owner_or_admin_takes_agents_to_another_computer_or_brings_them() {
    let folder = tempfile::tempdir().expect("a folder");
    let world = world(folder.path()).await;
    let choice = json!({ "agentIds": ["open"], "includeFiles": true, "includeSettings": false });
    let mut all = choice.clone();
    for part in ["includeHistory", "includeChannelMessages", "includeServerPreferences"] {
        all[part] = json!(true);
    }
    let chosen = json!({ "token": "t-1", "keys": ["a"], "includeSettings": true });
    let (mut import, mut import_all) = (chosen.clone(), chosen.clone());
    import["timezone"] = json!("Europe/Berlin");
    import_all["includeServerPreferences"] = json!(true);
    let (told_all, zone) = (import_all.clone(), import["timezone"].clone());
    import_all["timezone"] = zone.clone();
    let digest = "a".repeat(64);
    let chunk = |id: &str, index: &str, digest: &str| {
        format!("instance-transfer-chunks/upload/chunk?uploadId={id}&index={index}&sha256={digest}")
    };
    let requests = [
        ("instance-transfer/summary".to_owned(), json!({}), json!("summary")),
        ("instance-transfer/export".into(), choice.clone(), json!(["export", choice])),
        ("instance-transfer/stage".into(), json!({}), json!(["stage", 2])),
        ("instance-transfer/apply".into(), import.clone(), json!(["apply", chosen, zone])),
        ("instance-transfer/discard".into(), json!({ "token": "t-1" }), json!(["discard", "t-1"])),
        (
            "instance-transfer-chunks/upload/begin".into(),
            json!({ "size": 2_000_000_000, "sha256": digest }),
            json!(["begin upload", 2_000_000_000, digest]),
        ),
        (chunk("u-1", "255", &digest), json!({}), json!(["write", "u-1", 255, digest, 2])),
        ("instance-transfer-chunks/upload/finish".into(), json!({ "uploadId": "u-1" }), json!(["finish upload", "u-1"])),
        ("instance-transfer-chunks/upload/abort".into(), json!({ "uploadId": "u-1" }), json!(["abort upload", "u-1"])),
        ("instance-transfer-chunks/export/begin".into(), choice.clone(), json!(["begin export", choice])),
        ("instance-transfer-full-copy/export/begin".into(), all.clone(), json!(["begin export", all])),
        (
            "instance-transfer-chunks/export/chunk".into(),
            json!({ "exportId": "e-1", "index": 3 }),
            json!(["read", "e-1", 3]),
        ),
        ("instance-transfer-chunks/export/done".into(), json!({ "exportId": "e-1" }), json!(["finish export", "e-1"])),
        ("instance-transfer-full-copy/apply".into(), import_all, json!(["apply", told_all, zone])),
    ];
    for (route, body, _) in &requests {
        assert_eq!(world.member.post(&format!("/v1/{route}"), body.clone()).await.0, 403, "{route}");
    }
    assert_eq!(world.count(), 0, "a refused request reaches no service");
    let mut answers = std::collections::HashMap::new();
    for (route, body, told) in requests {
        let answer = world.owner.exchange("POST", &format!("/v1/{route}"), body.to_string().as_bytes()).await;
        assert_eq!(answer.0, 200, "{route}: {answer:?}");
        assert_eq!(world.last("transfer"), json!([told, true]), "{route}");
        answers.insert(route, answer);
    }
    let of = |route: &str| serde_json::from_str::<Value>(&answers[route].2).expect("an answer");
    let summary = of("instance-transfer/summary");
    assert_eq!((&summary["agents"][0]["id"], &summary["agents"][0]["fileBytes"]), (&json!("open"), &json!(3)));
    for route in ["instance-transfer/apply", "instance-transfer-full-copy/apply"] {
        assert_eq!(of(route)["agents"], json!([{ "agentId": "new", "name": "new" }]), "{route}");
    }
    assert_eq!(of("instance-transfer-chunks/upload/begin")["received"], json!([0]));
    assert_eq!(of("instance-transfer-chunks/upload/finish")["token"], "w-1");
    for (route, body, mime_type, name) in [
        ("instance-transfer/export", "whole", "application/zip", "codebot-transfer.zip"),
        ("instance-transfer-chunks/export/chunk", "part", "application/octet-stream", "codebot-transfer-3.part"),
    ] {
        let (_, head, sent) = &answers[route];
        assert_eq!(sent, body);
        assert!(head.contains(&format!("content-type: {mime_type}")) && head.contains(name), "{head}");
    }

    let part = vec![0_u8; 8 * 1024 * 1024 + 1];
    let send = async |target: String, body: &[u8]| world.owner.send("POST", &format!("/v1/{target}"), body).await;
    assert_eq!(send(chunk("u-1", "0", &digest), &part[1..]).await, (200, json!({ "receivedBytes": 8 * 1024 * 1024 })));
    let refused = (413, json!({ "error": text("error.import.transferPartInvalid") }));
    assert_eq!(send(chunk("u-1", "0", &digest), &part).await, refused, "one part has a limit");
    let closed = (400, json!({ "error": text("error.import.transferPartsClosed") }));
    assert_eq!(send(chunk("u-1", "7", &digest), b"{}").await, closed);
    let digest = digest.as_str();
    for (id, index, digest) in [("", "0", digest), ("u-1", "-1", digest), ("u-1", "", digest), ("u-1", "0", "a")] {
        assert_eq!(send(chunk(id, index, digest), b"{}").await.0, 400, "{id} {index} {digest}");
    }
}
