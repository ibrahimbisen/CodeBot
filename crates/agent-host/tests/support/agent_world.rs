use codebot_agent_host::error::AgentError;
use codebot_agent_host::mailbox::Io;
use codebot_agent_host::ports::SharedClient;
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::{AgentHost, AgentHostConfig, tools};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::{
    AgentClient, Capabilities, ClientError, ClientEvent, RequestId, RpcError, ServerRequest,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Replies = Arc<Mutex<Vec<(RequestId, Result<Value, String>)>>>;

struct Client {
    capabilities: Capabilities,
    replies: Replies,
}

impl AgentClient for Client {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }
    fn running(&self) -> bool {
        true
    }
    fn start(&mut self) {}
    fn stop(&mut self) -> Result<(), ClientError> {
        Ok(())
    }
    fn request(&mut self, _method: &str, _params: Value, _timeout_ms: Option<u64>) -> Result<Value, ClientError> {
        Ok(Value::Null)
    }
    fn notify(&mut self, _method: &str, _params: Option<Value>) {}
    fn respond(&mut self, id: &RequestId, result: Value) {
        self.replies.lock().unwrap().push((id.clone(), Ok(result)));
    }
    fn respond_error(&mut self, id: &RequestId, error: RpcError) {
        self.replies.lock().unwrap().push((id.clone(), Err(error.message)));
    }
    fn next_event(&mut self) -> Option<ClientEvent> {
        None
    }
}

/// A host with one saved agent.
pub struct World {
    pub host: Arc<AgentHost>,
    pub agent: String,
    client: SharedClient,
    replies: Replies,
    calls: AtomicI64,
    _folder: tempfile::TempDir,
}

pub async fn add_agent(host: &Arc<AgentHost>, name: &str) -> String {
    let name = name.to_string();
    host.run(|host| async move {
        let input = NewAgentInput {
            name,
            description: String::new(),
            avatar_seed: json!("seed-1"),
            avatar_hue: Some(Value::Null),
            avatar_color: None,
            project_id: None,
        };
        let agent = host.store()?.create_agent(&input, None).await?["id"].as_str().unwrap().to_string();
        host.store()?.ensure_thread_id(&agent)?;
        Ok::<_, AgentError>(agent)
    })
    .await
    .unwrap()
    .unwrap()
}

#[allow(dead_code)]
pub async fn world() -> World {
    world_in(tempfile::tempdir().unwrap()).await
}

/// The files of the host are in `folder`.
pub async fn world_in(folder: tempfile::TempDir) -> World {
    for name in ["userData", "home"] {
        std::fs::create_dir_all(folder.path().join(name)).unwrap();
    }
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    host.run(|host| async move {
        host.store()?;
        host.mailbox().initialize(Io::Spawn).await
    })
    .await
    .unwrap()
    .unwrap();
    let agent = add_agent(&host, "Ada").await;
    let replies = Replies::default();
    let capabilities = Capabilities { provider: "codex".into(), ..Capabilities::default() };
    let client: SharedClient = Arc::new(Mutex::new(Box::new(Client { capabilities, replies: Arc::clone(&replies) })));
    World { host, agent, client, replies, calls: AtomicI64::new(0), _folder: folder }
}

#[allow(dead_code)]
impl World {
    pub fn workspace(&self) -> PathBuf {
        let folder = self.host.store().unwrap().existing(&self.agent).unwrap()["workspacePath"].as_str().map(PathBuf::from).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// One `codebot` tool call in the chat of the agent: the text of the answer, or of the failure.
    pub async fn tool(&self, tool: &str, arguments: Value) -> String {
        self.tool_of("codebot", tool, arguments).await
    }

    pub async fn tool_of(&self, namespace: &str, tool: &str, arguments: Value) -> String {
        let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        let agent = self.agent.clone();
        self.host
            .conversation()
            .with(&self.host, |runtime| {
                let thread = runtime.ensure_snapshot(&agent, None).unwrap()["threadId"].as_str().unwrap().to_string();
                runtime.registry.bind_thread("provider-thread", &agent, Some(&thread));
            })
            .unwrap();
        let request = ServerRequest {
            method: "item/tool/call".into(),
            id: RequestId::Num(call),
            params: json!({
                "threadId": "provider-thread", "turnId": "turn-1", "callId": format!("call-{call}"),
                "namespace": namespace, "tool": tool, "arguments": arguments,
            }),
            detach_after_ms: None,
            subagent: false,
            answer_before_ms: None,
        };
        tools::on_request(&self.host, &self.client, request);
        for _ in 0..1_000 {
            let reply = {
                let mut replies = self.replies.lock().unwrap();
                let at = replies.iter().position(|(id, _)| *id == RequestId::Num(call));
                at.map(|at| replies.remove(at).1)
            };
            match reply {
                Some(Ok(answer)) => return answer["contentItems"][0]["text"].as_str().unwrap_or_default().to_string(),
                Some(Err(message)) => return message,
                None => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
        panic!("{tool} gave no answer");
    }

    pub async fn tool_json(&self, tool: &str, arguments: Value) -> Value {
        let answer = self.tool(tool, arguments).await;
        serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{tool}: {answer}"))
    }
}
