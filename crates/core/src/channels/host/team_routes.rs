//! The app's services behind the Team API route groups of SRV2 (a child module of `channels/host.rs`, kept in a
//! folder so the coverage tool does not read it as a channel group): the workflows (`options.workflows` of
//! `team-api-server.ts`, over `codebot_workflow_app::workflows`) and the agents with their access levels
//! (`options.agents.listAgents`, `options.agentAccess`, over the agent service and `codebot_host_admin::access`).
use std::sync::Arc;

use async_trait::async_trait;
use codebot_app_services::AppServices;
use codebot_host::api_routes::agent_view::TeamAgents;
use codebot_host::api_routes::workflows::{TeamWorkflows, WorkflowFailure};
use codebot_host_admin::HostAdmin;
use codebot_host_admin::access::{AgentAccessStore, Change, Levels, SetFailure, level};
use codebot_team::store::SharedTeamStore;
use codebot_workflow_app::workflows::{self, Parsed, Workflows};
use serde_json::{Value, json};

/// The renderer's request envelope of a local workflow channel (`{ serverId: "local", payload }`).
fn local(payload: &Value) -> Value {
    json!({ "serverId": "local", "payload": payload })
}

/// `options.workflows`: the app's workflows.
pub(super) struct AppWorkflows(pub(super) Arc<Workflows>);

fn failed(failure: codebot_workflow_app::fail::Failure) -> WorkflowFailure {
    WorkflowFailure::Failed { message: failure.message, reference: failure.reference }
}

#[async_trait]
impl TeamWorkflows for AppWorkflows {
    fn parse(&self, channel: &str, payload: &Value) -> Result<Value, WorkflowFailure> {
        match workflows::check(channel, &local(payload)) {
            Ok(Parsed::Input(input)) => Ok(input),
            Ok(Parsed::Id(id)) => Ok(Value::String(id)),
            Ok(_) => Ok(Value::Null),
            Err(failure) => Err(WorkflowFailure::Input(failure.message)),
        }
    }

    async fn call(&self, channel: &str, payload: Value) -> Result<Value, WorkflowFailure> {
        let parsed =
            workflows::check(channel, &local(&payload)).map_err(|failure| WorkflowFailure::Input(failure.message))?;
        workflows::answer(&self.0, channel, parsed).await.map_err(failed)
    }

    async fn list_with_graphs(&self) -> Result<Vec<Value>, WorkflowFailure> {
        self.0.list_with_graphs().await.map_err(failed)
    }

    async fn workflow_of(&self, run_id: Option<&str>, step_id: Option<&str>) -> Result<Option<Value>, WorkflowFailure> {
        self.0.workflow_of(run_id, step_id).await.map_err(failed)
    }

    /// The GitHub side is set with the workflow channels (`connect_github`).
    fn has_github(&self) -> bool {
        true
    }

    fn has_files(&self) -> bool {
        true
    }

    async fn export_source(&self, detail: &Value) -> Option<Result<Value, WorkflowFailure>> {
        Some(self.0.export_source(detail).await.map_err(failed))
    }
}

/// `options.agents` and `options.agentAccess`.
pub(super) struct AppAgents {
    pub(super) services: AppServices,
    pub(super) access: Arc<AgentAccessStore>,
    /// Changes the roles and writes the audit log; without it the roles are not served.
    pub(super) admin: Option<Arc<HostAdmin>>,
    pub(super) store: SharedTeamStore,
    pub(super) sharing: Option<Arc<codebot_host::api_routes::project_sharing::ProjectSharing>>,
    pub(super) host: Arc<codebot_agent_host::host::AgentHost>,
}

impl AppAgents {
    fn server_id(&self) -> Option<String> {
        self.store.lock().identity().map(|identity| identity.server_id)
    }
}

#[async_trait]
impl TeamAgents for AppAgents {
    async fn list_agents(&self) -> Vec<Value> {
        self.services.agents().list_agents().await.unwrap_or_default()
    }

    fn has_access(&self) -> bool {
        self.server_id().is_some()
    }

    fn level(&self, member_id: &str, role: &str, agent_id: &str) -> String {
        let Some(server_id) = self.server_id() else { return "manage".to_string() };
        let own = level(&self.access.levels(&server_id), member_id, role, agent_id).to_string();
        let Some(sharing) = &self.sharing else { return own };
        let actor = codebot_host::api_routes::project_sharing::Actor::plain(member_id, role == "owner" || role == "admin");
        let effective = sharing.effective(&actor, agent_id, true);
        effective.level.to_string()
    }

    fn scope(&self, member_id: &str, role: &str, agent_id: &str) -> codebot_host_admin::project_shares::Scope {
        let Some(sharing) = &self.sharing else { return codebot_host_admin::project_shares::Scope::Full };
        let actor = codebot_host::api_routes::project_sharing::Actor::plain(member_id, role == "owner" || role == "admin");
        sharing.effective(&actor, agent_id, true).scope
    }

    fn task_of_thread(&self, agent_id: &str, thread_id: &str) -> Option<String> {
        use codebot_agent_host::threads::tasks;
        let task_id = tasks::task_for_thread(&self.host, thread_id).ok().flatten()?;
        let record = tasks::task(&self.host, &task_id).ok().flatten()?;
        (record.agent_id == agent_id && record.thread_id == thread_id).then_some(task_id)
    }

    fn limited(&self, member_id: &str, role: &str) -> bool {
        use codebot_host_admin::project_shares::deciding_entry;
        let Some(sharing) = &self.sharing else { return false };
        if role == "owner" || role == "admin" {
            return false;
        }
        match sharing.state() {
            None => true,
            Some(state) => state.projects.iter().any(|(_, record)| deciding_entry(Some(record), member_id).is_some_and(|entry| !entry.chats.all)),
        }
    }

    fn keeps_roles(&self) -> bool {
        self.admin.is_some()
    }

    fn roles(&self) -> Option<Levels> {
        Some(self.access.levels(&self.server_id()?))
    }

    async fn set_roles(&self, change: Change, shown: Vec<String>, existing: Vec<String>, actor: Value) -> Result<(), SetFailure> {
        let (Some(admin), Some(server_id)) = (&self.admin, self.server_id()) else { return Err(SetFailure::Stale) };
        admin.set_agent_access(&server_id, change, shown, existing, actor).await.map(drop)
    }

    fn can_claim(&self) -> bool {
        self.server_id().is_none_or(|server_id| matches!(self.access.levels(&server_id), Levels::Open(_)))
    }

    fn claim(&self, member_id: &str, agent_ids: &[String]) {
        let Some(server_id) = self.server_id() else { return };
        if agent_ids.is_empty() {
            return;
        }
        if self.access.claim_agents(&server_id, agent_ids, member_id).is_err() {
            tracing::warn!("The owner of the new agent did not save.");
        }
    }

    fn made(&self, member_id: &str, agent_id: &str) -> bool {
        let Some(server_id) = self.server_id() else { return false };
        let Levels::Open(state) = self.access.levels(&server_id) else { return false };
        state.owners.as_ref().and_then(|owners| owners.get(agent_id)).and_then(Value::as_str) == Some(member_id)
    }
}

#[cfg(test)]
mod tests {
    //! The workflow routes of the Rust Team API (`codebot_host::api_routes::workflows`) answer as the TS
    //! `TeamApiServer`: the recording of `crates/host/tools/record-team-api-workflows.ts`
    //! (`crates/host/tests/fixtures/team-api-workflows.json`), replayed on a new team (the same owner and invitation)
    //! with the recorder's agents and access levels, over workflows that give the recorder's scripted answers (`world`)
    //! and decode their inputs with the Rust decoders.
    use super::*;
    use codebot_host::api_server::LoopbackTeamApi;
    use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
    use codebot_host_admin::access::AGENT_ACCESS_FILE;
    use codebot_team::auth::TeamRole;
    use codebot_team::store::TeamStore;
    use codebot_workflow_app::workflows::check;
    use regex::Regex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    /// The scripted workflows of the recorder (`workflows` and `workflowFolders` there).
    struct World(Value);

    fn store_missing(key: &str) -> WorkflowFailure {
        WorkflowFailure::Failed { message: codebot_host::texts::text(key), reference: Some("code/missing".into()) }
    }

    #[async_trait]
    impl TeamWorkflows for World {
        fn parse(&self, channel: &str, payload: &Value) -> Result<Value, WorkflowFailure> {
            match check(channel, &local(payload)) {
                Ok(Parsed::Input(input)) => Ok(input),
                Ok(_) => Ok(Value::Null),
                Err(failure) => Err(WorkflowFailure::Input(failure.message)),
            }
        }

        async fn call(&self, channel: &str, payload: Value) -> Result<Value, WorkflowFailure> {
            self.parse(channel, &payload)?;
            let world = &self.0;
            // An id channel's payload is the id itself, as the renderer sends it.
            let field = |name: &str| payload.as_str().or_else(|| payload[name].as_str()).unwrap_or_default().to_string();
            Ok(match channel {
                "workflows:get" => world["details"].get(field("workflowId")).cloned().ok_or_else(|| store_missing("error.workflow.missing"))?,
                "workflows:create" => world["created"].clone(),
                "workflows:rename" => world["renamed"].clone(),
                "workflows:setPaused" => world["paused"].clone(),
                "workflows:delete" if field("workflowId") == "wf-boom" => {
                    return Err(WorkflowFailure::Failed { message: "disk on fire".into(), reference: None });
                }
                "workflows:save-graph" => match payload["baseRevision"].as_i64().unwrap_or_default() {
                    7 => json!({ "ok": false, "conflict": world["details"]["wf-none"] }),
                    base => json!({ "ok": true, "revision": base + 1 }),
                },
                "workflows:versions" => world["versions"].clone(),
                "workflows:version-graph" => match field("versionId").as_str() {
                    "v-missing" => return Err(store_missing("error.workflow.versionMissing")),
                    "v-none" => world["details"]["wf-none"]["graph"].clone(),
                    _ => world["details"]["wf-plain"]["graph"].clone(),
                },
                "workflows:restore-version" => world["details"][field("workflowId")].clone(),
                "workflows:start-run" => world["started"].clone(),
                "workflows:run-step" | "workflows:retry-step" => world["step"].clone(),
                "workflows:runs" => world["page"].clone(),
                "workflows:run" => world["run"].clone(),
                "workflows:step-settings" => world["stepSettings"].clone(),
                "workflows:keep-picture" => Value::String(format!("file-{}", field("draftId"))),
                "workflows:media-providers" => world["providers"].clone(),
                "workflows:media-credits" => world["credits"].clone(),
                "workflows:media-catalog" => world["catalog"].clone(),
                "workflows:media-price" => world["price"].clone(),
                "workflows:rotate-webhook-secret" => world["secret"].clone(),
                "workflows:folders" => world["folders"].clone(),
                "workflows:folder-action" if payload["type"] == "delete" && payload["folderId"] == "gone" => {
                    return Err(WorkflowFailure::Failed {
                        message: codebot_host::texts::text("error.backend.libraryFolderGone"),
                        reference: Some("error/WorkflowFolderChangeRefused".into()),
                    });
                }
                "workflows:folder-action" => world["foldersAfter"].clone(),
                _ => Value::Null,
            })
        }

        async fn list_with_graphs(&self) -> Result<Vec<Value>, WorkflowFailure> {
            Ok(self.0["list"].as_array().cloned().unwrap_or_default())
        }

        async fn workflow_of(&self, run_id: Option<&str>, step_id: Option<&str>) -> Result<Option<Value>, WorkflowFailure> {
            let key = run_id.or(step_id).unwrap_or_default();
            Ok(self.0["scopes"].get(key).cloned())
        }

        fn has_github(&self) -> bool {
            false
        }

        async fn export_source(&self, _detail: &Value) -> Option<Result<Value, WorkflowFailure>> {
            None
        }
    }

    /// The recorder's agents (`listAgents`) with the real access store over its levels.
    struct Agents {
        agents: Vec<Value>,
        access: AgentAccessStore,
        store: SharedTeamStore,
    }

    #[async_trait]
    impl TeamAgents for Agents {
        async fn list_agents(&self) -> Vec<Value> {
            self.agents.clone()
        }
        fn has_access(&self) -> bool {
            true
        }
        fn level(&self, member_id: &str, role: &str, agent_id: &str) -> String {
            let server_id = self.store.lock().identity().map(|identity| identity.server_id).unwrap_or_default();
            level(&self.access.levels(&server_id), member_id, role, agent_id).to_string()
        }
    }

    struct Answer {
        status: u16,
        headers: Vec<(String, String)>,
        body: String,
    }

    async fn send(port: u16, method: &str, target: &str, headers: &[(String, String)], body: Option<&str>) -> Answer {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
        let mut head = format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if let Some(body) = body {
            head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await.expect("write head");
        if let Some(body) = body {
            stream.write_all(body.as_bytes()).await.expect("write body");
        }
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        let text = String::from_utf8_lossy(&raw).to_string();
        let (head, body) = text.split_once("\r\n\r\n").expect("a head");
        let mut lines = head.split("\r\n");
        let status = lines.next().and_then(|line| line.split(' ').nth(1)).and_then(|code| code.parse().ok()).expect("a status");
        let headers = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_ascii_lowercase(), value.to_string()))
            .collect();
        Answer { status, headers, body: body.to_string() }
    }

    fn normalize(values: &[(String, String)], text: &str) -> String {
        let mut out = text.to_string();
        for (name, value) in values {
            out = out.replace(value.as_str(), name);
        }
        let uuid = Regex::new(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").expect("a pattern");
        let session = Regex::new(r#""sessionToken":"[A-Za-z0-9_-]+""#).expect("a pattern");
        let out = uuid.replace_all(&out, "<uuid>").into_owned();
        session.replace_all(&out, r#""sessionToken":"<session>""#).into_owned()
    }

    fn fill(values: &[(String, String)], text: &str) -> String {
        values.iter().fold(text.to_string(), |out, (name, value)| out.replace(name.as_str(), value))
    }

    /// The times of the team (sign-in, join) differ from the recording's: compare the bodies without them.
    fn without_times(text: &str) -> String {
        Regex::new(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z").expect("a pattern").replace_all(text, "<time>").into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_workflow_routes_answer_as_the_typescript_recording() {
        let fixture: Value = serde_json::from_str(include_str!("../../../../host/tests/fixtures/team-api-workflows.json"))
            .expect("the recording of crates/host/tools/record-team-api-workflows.ts");
        let folder = tempfile::tempdir().expect("a folder");
        let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
        store.initialize().expect("initialize");
        let owner = &fixture["owner"];
        store
            .configure("Test Server", owner["username"].as_str().unwrap(), owner["password"].as_str().unwrap())
            .expect("configure");
        let invite = store.create_invite(TeamRole::Member, None, false).expect("an invitation");
        let server_id = store.identity().expect("an identity").server_id;
        let world = fixture["world"].clone();
        let access_file = json!({ "version": 1, "servers": { server_id: world["access"] } });
        std::fs::write(folder.path().join(AGENT_ACCESS_FILE), access_file.to_string()).expect("the access file");
        let store = SharedTeamStore::new(store);
        let api = LoopbackTeamApi::new(
            store.clone(),
            Arc::new(IdleRemoteScreen::new("darwin", false, false, None)),
            Arc::new(NoBrowser),
            fixture["appVersion"].as_str().map(str::to_string),
            None,
        );
        let agents = Agents {
            agents: world["agents"].as_array().cloned().unwrap_or_default(),
            access: AgentAccessStore::new(folder.path()),
            store,
        };
        api.install_routes(|routes| {
            routes.set_agents(Arc::new(agents));
            routes.set_workflows(Arc::new(World(world)));
        });
        for capability in ["workflows-v1", "workflow-folders-v1", "workflows-pause-v1", "workflows-step-settings-v1"] {
            assert!(api.served_capabilities().contains(capability), "advertises {capability}");
        }
        for capability in ["workflows-github-v1", "workflows-portable-v1", "workflows-chats-v1"] {
            assert!(!api.served_capabilities().contains(capability), "does not advertise {capability}");
        }
        let port = api.start().await.expect("start").expect("a port");
        let mut values = vec![("<invite>".to_string(), invite.token)];
        let mut differences = Vec::new();
        let entries = fixture["entries"].as_array().expect("entries");
        for entry in entries {
            let name = entry["name"].as_str().unwrap_or_default();
            let headers: Vec<(String, String)> = entry["headers"]
                .as_object()
                .expect("headers")
                .iter()
                .map(|(key, value)| (key.clone(), fill(&values, value.as_str().unwrap_or_default())))
                .collect();
            let body = entry.get("body").and_then(Value::as_str).map(|text| fill(&values, text));
            let target = fill(&values, entry["target"].as_str().unwrap_or("/"));
            let answer = send(port, entry["method"].as_str().unwrap_or("GET"), &target, &headers, body.as_deref()).await;
            let token = || {
                let parsed: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
                parsed["sessionToken"].as_str().expect("a token").to_string()
            };
            match name {
                "sign in" => values.push(("<token>".into(), token())),
                "join" => values.push(("<memberToken>".into(), token())),
                _ => {}
            }
            let expected_status = entry["status"].as_u64().unwrap_or_default();
            if u64::from(answer.status) != expected_status {
                differences.push(format!("{name}: status {} (TS {expected_status}): {}", answer.status, answer.body));
                continue;
            }
            for (header, value) in entry["responseHeaders"].as_object().expect("response headers") {
                let actual = answer.headers.iter().find(|(name, _)| name == header).map(|(_, value)| value.as_str());
                if actual != value.as_str() {
                    differences.push(format!("{name}: header {header} {actual:?} (TS {value})"));
                }
            }
            let expected = entry["responseBody"].as_str().unwrap_or_default();
            let actual = normalize(&values, &answer.body);
            let (actual, expected) = if matches!(name, "sign in" | "join") {
                (without_times(&actual), without_times(expected))
            } else {
                (actual, expected.to_string())
            };
            // The owner reads the reason, which the TypeScript host hides.
            let expected = if name == "delete a failing workflow" { expected.replace("Request failed.", "disk on fire") } else { expected };
            if actual != expected {
                differences.push(format!("{name}:\n  rust {}\n  ts   {}", js_head(&actual), js_head(&expected)));
            }
        }
        api.stop().await.expect("stop");
        assert!(differences.is_empty(), "{} of {} answers differ:\n{}", differences.len(), entries.len(), differences.join("\n"));
    }

    /// The first 600 characters of a long answer.
    fn js_head(text: &str) -> String {
        text.chars().take(600).collect()
    }
}
