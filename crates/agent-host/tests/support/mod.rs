use async_trait::async_trait;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::CliLookup;
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub type Prompts = Arc<Mutex<Vec<String>>>;

pub fn host_with_fake_codex(folder: &Path) -> (Arc<AgentHost>, Prompts) {
    let config = AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    };
    let host = AgentHost::with_hooks(config, HostHooks { start_on_first_call: true, ..HostHooks::default() });
    let factory = Arc::new(FakeFactory::default());
    let prompts = Arc::clone(&factory.prompts);
    host.providers().set_cli_lookup(Arc::new(FakeLookup));
    host.providers().set_client_factory(factory);
    host.services().install_agents(host.clone());
    (host, prompts)
}

struct FakeLookup;

impl CliLookup for FakeLookup {
    fn choose(
        &self,
        cli_provider: &str,
        _bundled: Option<String>,
        _prefer_installed: bool,
        _installed_chosen: bool,
    ) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let cli = CliInfo {
            executable: format!("/fake/bin/{cli_provider}"),
            version: "9.9.9".into(),
            source: CliSource::System,
            launch_path: None,
            incomplete: false,
        };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// The ids of the provider stay unique over all hosts of a test, as those of a real provider.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct FakeCodex {
    provider: String,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
    prompts: Prompts,
    started: Arc<Mutex<Vec<String>>>,
}

impl FakeCodex {
    fn run_turn(&self, thread: Value, turn: String, hang: bool) {
        let (sender, started) = (self.sender.clone(), self.started.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let note = |method: &str, params: Value| {
                let _ = sender.send(RuntimeEvent::Notification { method: method.into(), params });
            };
            note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
            lock(&started).push(turn.clone());
            if hang {
                return;
            }
            let id = format!("msg_{turn}");
            let item = |text: &str| json!({ "threadId": thread, "turnId": turn, "item": { "type": "agentMessage", "id": id, "text": text } });
            note("item/started", item(""));
            note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": id, "delta": "hello" }));
            note("item/completed", item("hello"));
            note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
        });
    }
}

#[async_trait]
impl RuntimeClient for FakeCodex {
    fn provider(&self) -> &str {
        &self.provider
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities { provider: self.provider.clone(), ..Capabilities::default() }
    }
    fn running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
    fn start(&self) -> Result<(), String> {
        self.running.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn request(&self, method: &str, params: Value, _timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        let next = || NEXT_ID.fetch_add(1, Ordering::SeqCst);
        Ok(match method {
            "initialize" => json!({ "userAgent": "fake-codex/0" }),
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({ "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }], "nextCursor": null }),
            "thread/start" => json!({ "thread": { "id": format!("thr_{}", next()) } }),
            "thread/resume" => json!({ "thread": { "id": params["threadId"] } }),
            "turn/start" => {
                let turn = format!("turn_{}", next());
                let prompt = params["input"].to_string();
                let hang = prompt.contains("please hang");
                lock(&self.prompts).push(prompt);
                self.run_turn(params["threadId"].clone(), turn.clone(), hang);
                json!({ "turn": { "id": turn, "status": "inProgress" } })
            }
            "turn/interrupt" => {
                let note = json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } });
                let (sender, started) = (self.sender.clone(), self.started.clone());
                let turn = params["turnId"].as_str().unwrap_or_default().to_string();
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        if lock(&started).contains(&turn) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let _ = sender.send(RuntimeEvent::Notification { method: "turn/completed".into(), params: note });
                });
                json!({})
            }
            _ => json!({}),
        })
    }
    fn notify(&self, _method: &str, _params: Option<Value>) {}
    fn respond(&self, _id: &Value, _result: Value) {}
    fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
    async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

#[derive(Default)]
struct FakeFactory {
    prompts: Prompts,
}

impl ClientFactory for FakeFactory {
    fn create(
        &self,
        provider: &str,
        _cli: &CliInfo,
        _request_timeout: Duration,
        _context: &dyn ProviderContext,
    ) -> Result<Arc<dyn RuntimeClient>, String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        Ok(Arc::new(FakeCodex {
            provider: provider.to_string(),
            sender,
            receiver: Mutex::new(Some(receiver)),
            running: AtomicBool::new(false),
            prompts: Arc::clone(&self.prompts),
            started: Arc::default(),
        }))
    }
}
