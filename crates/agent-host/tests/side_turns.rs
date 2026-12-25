//! The one-shot turns that CodeBot runs next to the chats: the steps of a workflow and the routing turn of the lead of a
//! group chat. A scripted provider answers or fails as the test says; no process, no network.
use async_trait::async_trait;
use codebot_agent_host::channels::dispatch_hooks::{DispatchHooks, ServiceDispatchHooks};
use codebot_agent_host::mailbox::Io;
use codebot_agent_host::providers::cli::{CliError, CliInfo, CliSource, InstalledFirstChoice};
use codebot_agent_host::providers::client::{ClientFailure, RuntimeClient, RuntimeEvent};
use codebot_agent_host::providers::runtime::CliLookup;
use codebot_agent_host::providers::{BoxFuture, ClientFactory, ProviderContext};
use codebot_agent_host::store::NewAgentInput;
use codebot_agent_host::texts::{Param, text, text_with};
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_runtime::agent_client::Capabilities;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

/// A reset time far in the future (2100-01-01).
const FAR_RESET: f64 = 4_102_444_800.0;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Lookup;

impl CliLookup for Lookup {
    fn choose(&self, provider: &str, _: Option<String>, _: bool, _: bool) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let executable = format!("/fake/bin/{provider}");
        let cli = CliInfo { executable, version: "9.9.9".into(), source: CliSource::System, launch_path: None, incomplete: false };
        Box::pin(async move { Ok(InstalledFirstChoice { cli, passed_over: None }) })
    }
}

/// What the scripted provider does: the notifications of the next turn, what each thread asked, and the clients that were
/// made for pictures and videos.
#[derive(Default)]
struct Script {
    turn: Mutex<Vec<(&'static str, Value)>>,
    threads: Mutex<Vec<Value>>,
    structured: AtomicBool,
    media_clients: Mutex<Vec<String>>,
}

struct Scripted {
    provider: String,
    script: Arc<Script>,
    sender: mpsc::UnboundedSender<RuntimeEvent>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    running: AtomicBool,
}

#[async_trait]
impl RuntimeClient for Scripted {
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
        Ok(match method {
            "account/read" => json!({ "account": { "type": "chatgpt", "email": "tester@example.test" } }),
            "model/list" => json!({ "data": [{
                "model": "gpt-test", "displayName": "Test", "defaultReasoningEffort": "low",
                "supportedReasoningEfforts": [{ "reasoningEffort": "low" }],
            }] }),
            "config/read" => json!({ "config": {} }),
            "thread/start" => {
                lock(&self.script.threads).push(params);
                json!({ "thread": { "id": "T1" } })
            }
            "turn/start" => {
                for (method, params) in lock(&self.script.turn).iter() {
                    let _ = self.sender.send(RuntimeEvent::Notification { method: (*method).into(), params: params.clone() });
                }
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
    fn structured_output(&self) -> bool {
        self.script.structured.load(Ordering::SeqCst)
    }
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        lock(&self.receiver).take()
    }
}

struct Factory(Arc<Script>);

impl ClientFactory for Factory {
    fn create(&self, provider: &str, _: &CliInfo, _: Duration, _: &dyn ProviderContext) -> Result<Arc<dyn RuntimeClient>, String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let running = AtomicBool::new(false);
        let (provider, script) = (provider.to_string(), Arc::clone(&self.0));
        Ok(Arc::new(Scripted { provider, script, sender, receiver: Mutex::new(Some(receiver)), running }))
    }
    fn create_media(&self, provider: &str, cli: &CliInfo, limit: Duration, context: &dyn ProviderContext) -> Result<Arc<dyn RuntimeClient>, String> {
        lock(&self.0.media_clients).push(provider.to_string());
        self.create(provider, cli, limit, context)
    }
}

struct World {
    host: Arc<AgentHost>,
    services: AppServices,
    script: Arc<Script>,
}

async fn open(folder: &Path) -> World {
    let services = AppServices::not_ready();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.join("userData"),
        home: folder.join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    let script = Arc::new(Script::default());
    host.providers().set_cli_lookup(Arc::new(Lookup));
    host.providers().set_client_factory(Arc::new(Factory(Arc::clone(&script))));
    services.install_agents(host.clone());
    host.run(|host| async move {
        for provider in ["codex", "grok"] {
            host.providers().ensure_provider(provider).await.map_err(|error| error.message())?;
        }
        host.providers().refresh_models().await;
        Ok::<(), String>(())
    })
    .await
    .expect("the agent thread runs")
    .expect("the provider starts");
    World { host, services, script }
}

/// A turn that ends with this error text of the provider.
fn failed_turn(said: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("error", json!({ "threadId": "T1", "error": { "message": said } })),
        ("turn/completed", json!({ "threadId": "T1", "turn": { "id": "t1", "status": "failed", "error": { "message": said } } })),
    ]
}

fn answered_turn(answer: &str) -> Vec<(&'static str, Value)> {
    let tokens = json!({ "inputTokens": 100, "cachedInputTokens": 0, "outputTokens": 7 });
    vec![
        ("item/completed", json!({ "threadId": "T1", "item": { "id": "i1", "type": "agentMessage", "text": answer } })),
        ("thread/tokenUsage/updated", json!({ "threadId": "T1", "turnId": "t1", "tokenUsage": { "total": tokens, "last": tokens } })),
        ("turn/completed", json!({ "threadId": "T1", "turn": { "id": "t1", "status": "completed" } })),
    ]
}

/// Before, each failed model step said "The provider could not generate a profile.", and its tokens were not counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_step_says_why_it_failed_and_its_tokens_count_as_the_workflows() {
    let folder = tempfile::tempdir().unwrap();
    let World { host, services, script } = open(folder.path()).await;
    let step = async |schema: Value| {
        let request = json!({ "provider": null, "model": null, "effort": null, "prompt": "Name a color.", "images": [], "outputSchema": schema });
        services.agents().generate_workflow_text(request).await.map_err(|error| error.message)
    };

    *lock(&script.turn) = failed_turn("The fake model failed.");
    let refused = text_with("error.workflow.providerRefused", &[("reason", Param::Text("The fake model failed."))]);
    assert_eq!(step(Value::Null).await, Err(refused));
    *lock(&script.turn) = failed_turn("Payment required: your credits balance is too low.");
    assert_eq!(step(Value::Null).await, Err(text("error.workflow.providerBilling")));

    *lock(&script.turn) = answered_turn("Blue");
    assert_eq!(step(Value::Null).await, Ok("Blue".into()));
    let rows = host
        .store()
        .unwrap()
        .database()
        .with(|db| {
            let sql = "SELECT COUNT(*) FROM agent_usage_records WHERE agent_id = 'codebot:workflows' AND model = 'gpt-test'";
            Ok(db.connection().query_row(sql, [], |row| row.get::<_, i64>(0))?)
        })
        .unwrap();
    assert_eq!(rows, 1);

    let schema = json!({ "type": "object", "properties": { "color": { "type": "string" } } });
    step(schema.clone()).await.unwrap();
    script.structured.store(true, Ordering::SeqCst);
    step(schema.clone()).await.unwrap();
    let threads = lock(&script.threads);
    let [.., plain, structured] = threads.as_slice() else { panic!("two threads") };
    assert_eq!(plain.get("outputSchema"), None);
    assert_eq!(structured["outputSchema"], schema);
    assert!(structured["baseInstructions"].as_str().unwrap().contains("StructuredOutput"), "{structured}");
}

fn green_square_with_red_middle() -> Vec<u8> {
    let picture = image::RgbImage::from_fn(30, 30, |x, y| {
        image::Rgb(if (10..20).contains(&x) && (10..20).contains(&y) { [200, 30, 30] } else { [0, 255, 0] })
    });
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

/// Before, a "Grok Imagine" step always failed: its model was not available.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_workflow_makes_pictures_and_videos_with_grok() {
    let folder = tempfile::tempdir().unwrap();
    let World { host, services, script } = open(folder.path()).await;
    let made = |item: Value| {
        vec![
            ("item/completed", json!({ "threadId": "T1", "item": item })),
            ("turn/completed", json!({ "threadId": "T1", "turn": { "id": "t1", "status": "completed" } })),
        ]
    };
    let step = async |kind: &str, transparent: bool| {
        let request = json!({
            "kind": kind, "provider": "grok", "model": "grok-imagine", "catalogId": "grok-imagine", "account": null, "images": [],
            "specs": { "aspect": "1:1", "duration": 6, "resolution": "720p", "transparent": transparent },
            "prompt": "A red apple rolls", "voice": null,
        });
        let id = services.agents().generate_workflow_media(request).await.map_err(|error| error.message)?;
        let file = host.run(move |host| async move { host.mailbox().resolve_attachment(&id, Io::Spawn).await }).await.unwrap().unwrap().unwrap();
        Ok::<Value, String>(file.to_value())
    };
    let (video, picture) = (folder.path().join("1.mp4"), folder.path().join("1.png"));
    std::fs::write(&video, b"\0\0\0\x18ftypmp42\0\0\0\0mp42isom").unwrap();
    std::fs::write(&picture, green_square_with_red_middle()).unwrap();

    *lock(&script.turn) = made(json!({ "id": "v1", "type": "videoGeneration", "status": "completed", "saved_path": video }));
    let file = step("video", false).await.unwrap();
    assert_eq!((&file["name"], &file["mimeType"]), (&json!("a-red-apple-rolls.mp4"), &json!("video/mp4")));

    *lock(&script.turn) = made(json!({ "id": "p1", "type": "imageGeneration", "status": "completed", "saved_path": picture }));
    let alpha = |file: &Value| {
        let shown = image::open(file["path"].as_str().unwrap()).unwrap().into_rgba8();
        (shown.get_pixel(0, 0).0[3], shown.get_pixel(15, 15).0[3])
    };
    assert_eq!(alpha(&step("image", false).await.unwrap()), (255, 255));
    assert_eq!(alpha(&step("image", true).await.unwrap()), (0, 255));
    assert_eq!(*lock(&script.media_clients), ["grok", "grok", "grok"]);

    *lock(&script.turn) = made(json!({ "id": "p2", "type": "imageGeneration", "status": "failed", "error": "The request was refused." }));
    assert_eq!(step("image", false).await, Err("The request was refused.".into()));
}

/// Before, a lead at its usage limit failed the request of the group chat, and no error told why.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_turn_of_the_lead_reaches_the_usage_limits_and_names_the_reason() {
    let folder = tempfile::tempdir().unwrap();
    let World { host, script, .. } = open(folder.path()).await;
    let input = NewAgentInput {
        name: "Lead".into(),
        description: String::new(),
        avatar_seed: json!("seed-1"),
        avatar_hue: Some(Value::Null),
        avatar_color: None,
        project_id: None,
    };
    let lead = host
        .run(move |host| async move {
            let id = host.store()?.create_agent(&input, None).await?["id"].as_str().unwrap_or_default().to_string();
            let fields = json!({ "agentId": id, "provider": "codex", "model": "gpt-test" });
            let fields = fields.as_object().cloned().unwrap_or_default();
            codebot_agent_host::lifecycle::service::update(&host, fields, None, true).await.map(Value::Object)
        })
        .await
        .expect("the agent thread runs")
        .expect("the lead is made");
    let route = async || {
        let lead = lead.clone();
        host.run(move |host| async move { ServiceDispatchHooks::of(&host).generate(&lead, "Who answers?", &[]).await })
            .await
            .expect("the agent thread runs")
            .map_err(|error| error.message)
    };

    *lock(&script.turn) = failed_turn("503 Service Unavailable");
    assert_eq!(route().await, Err(text("error.backend.channelLeadBusy")));
    *lock(&script.turn) = failed_turn("401 Unauthorized");
    assert_eq!(route().await, Err(text("error.backend.channelLeadSignIn")));
    assert!(host.usage_limits().limited_agents().is_empty());

    let mut limited = vec![("codebot/usageLimit", json!({ "threadId": "T1", "resetsAt": FAR_RESET }))];
    limited.extend(failed_turn("You've hit your usage limit."));
    *lock(&script.turn) = limited;
    assert!(route().await.is_err());
    let id = lead["id"].as_str().unwrap().to_string();
    assert_eq!(host.usage_limits().limited_agents(), [(id.clone(), Some(FAR_RESET))]);
    assert!(ServiceDispatchHooks::of(&host).usage_limited(&id));
}
