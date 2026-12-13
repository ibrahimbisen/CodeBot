use super::client::{ClientFailure, RequestOptions, RuntimeClient, RuntimeEvent};
use super::mcp_bridge::{ActiveTurn, BridgeCall, BridgeSession, CallSignal, McpBridge, ToolCaller, ToolNamespace};
use super::{ProviderContext, cli, drivers};
use async_trait::async_trait;
use codebot_providers::pi::{
    PiActiveTurn, PiBridge, PiClient, PiEvent, PiFailure, PiKeyProvider, PiMcpSession, PiOptions, PiSignal, PiToolCaller,
};
use codebot_runtime::agent_client::{Capabilities, ClientMembers, ContextCompaction};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::mpsc;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct BridgeAdapter(Arc<McpBridge>);

struct SessionAdapter(BridgeSession);

impl PiMcpSession for SessionAdapter {
    fn servers(&self) -> Vec<Value> {
        self.0.servers()
    }

    fn set_thread_id(&self, thread_id: &str) {
        self.0.set_thread_id(thread_id);
    }

    fn close(&self) {
        self.0.close();
    }
}

fn pi_signal(signal: &CallSignal) -> PiSignal {
    let relayed = PiSignal::default();
    let watched = signal.clone();
    let target = relayed.clone();
    tokio::spawn(async move {
        watched.aborted().await;
        if watched.provider_stopped_waiting() { target.stop_waiting() } else { target.abandon() }
    });
    relayed
}

impl PiBridge for BridgeAdapter {
    fn create_session(
        &self,
        thread_id: String,
        namespaces: Vec<Value>,
        active_turn: PiActiveTurn,
        call: PiToolCaller,
    ) -> codebot_providers::pi::BoxFuture<'static, Result<Arc<dyn PiMcpSession>, String>> {
        let bridge = Arc::clone(&self.0);
        Box::pin(async move {
            let namespaces = namespaces.iter().filter_map(ToolNamespace::from_value).collect();
            let active: ActiveTurn = active_turn;
            let caller: ToolCaller = Arc::new(move |request: BridgeCall, signal: CallSignal, detach: Option<u64>, _subagent: bool| {
                call(request.to_value(), pi_signal(&signal), detach)
            });
            let session = bridge.create_session(&thread_id, namespaces, active, caller, None).await?;
            Ok(Arc::new(SessionAdapter(session)) as Arc<dyn PiMcpSession>)
        })
    }

    fn close(&self) -> codebot_providers::pi::BoxFuture<'static, ()> {
        let bridge = Arc::clone(&self.0);
        Box::pin(async move { bridge.close().await })
    }
}

const PI_CACHE_ENVIRONMENT: (&str, &str) = ("PI_CACHE_RETENTION", "long");

pub struct PiRuntimeClient {
    provider: String,
    client: PiClient,
    events: Mutex<Option<mpsc::UnboundedReceiver<PiEvent>>>,
    stopping: Arc<AtomicBool>,
    request_options: Arc<Mutex<HashMap<String, RequestOptions>>>,
}

impl PiRuntimeClient {
    pub fn create(provider: &str, cli: &cli::CliInfo, request_timeout: Duration, context: &dyn ProviderContext) -> Self {
        let agent_environment = context.agent_environment();
        let variables = context.provider_environment(provider);
        let extra: Vec<(String, String)> = std::iter::once((PI_CACHE_ENVIRONMENT.0.to_string(), PI_CACHE_ENVIRONMENT.1.to_string()))
            .chain(agent_environment)
            .chain(variables)
            .collect();
        let mut options = PiOptions {
            executable: cli.executable.clone(),
            launch_path: cli.launch_path.clone(),
            request_timeout: Some(request_timeout),
            extra_env: Some(Arc::new(move || extra.clone())),
            bridge: Some(Arc::new(BridgeAdapter(Arc::new(McpBridge::new())))),
            ..PiOptions::default()
        };
        if drivers::is_key_only_provider(provider) {
            let key = context.api_key(provider);
            options.key_provider = Some(PiKeyProvider { id: provider.to_string(), api_key: Arc::new(move || key.clone()) });
        } else {
            let endpoints = context.custom_providers("pi");
            options.custom_endpoints = Some(Arc::new(move || endpoints.clone()));
        }
        let (client, events) = PiClient::new(options);
        Self {
            provider: provider.to_string(),
            client,
            events: Mutex::new(Some(events)),
            stopping: Arc::default(),
            request_options: Arc::default(),
        }
    }
}

fn failure(error: PiFailure) -> ClientFailure {
    match error {
        PiFailure::Timeout { provider_name, method } => ClientFailure::Timeout { provider_name, method },
        PiFailure::TurnActive(text) => ClientFailure::TurnActive(text),
        PiFailure::MissingSession(text) => ClientFailure::MissingSession(text),
        PiFailure::Closed(text) => ClientFailure::ProcessExit { message: text, detail: None },
        PiFailure::Other(text) => ClientFailure::Other(text),
    }
}

fn id_text(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[async_trait]
impl RuntimeClient for PiRuntimeClient {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: self.provider.clone(),
            context_compaction: Some(ContextCompaction::Request),
            provisional_answers: true,
            turn_context: true,
            ..Capabilities::default()
        }
    }

    fn running(&self) -> bool {
        self.client.running()
    }

    fn start(&self) -> Result<(), String> {
        self.stopping.store(false, Ordering::SeqCst);
        self.client.start();
        Ok(())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        self.client.request(method, params, timeout).await.map_err(failure)
    }

    fn notify(&self, _method: &str, _params: Option<Value>) {
        self.client.notify();
    }

    fn respond(&self, id: &Value, result: Value) {
        self.client.respond(&id_text(id), result);
    }

    fn respond_error(&self, id: &Value, _code: i64, message: &str, _data: Option<Value>) {
        self.client.respond_error(&id_text(id), message);
    }

    async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.client.stop().await;
    }

    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        let mut source = lock(&self.events).take()?;
        let stopping = Arc::clone(&self.stopping);
        let options = Arc::clone(&self.request_options);
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(event) = source.recv().await {
                let mapped = match event {
                    PiEvent::Notification { method, params } => RuntimeEvent::Notification { method, params },
                    PiEvent::Request { id, method, params, detach_after_ms } => {
                        if detach_after_ms.is_some() {
                            lock(&options).insert(id.clone(), RequestOptions { detach_after_ms, ..RequestOptions::default() });
                        }
                        RuntimeEvent::Request { id: Value::from(id), method, params }
                    }
                    PiEvent::RequestCancelled { id, provider_stopped_waiting } => {
                        RuntimeEvent::RequestCancelled { id: Value::from(id), provider_stopped_waiting }
                    }
                    PiEvent::Diagnostic { message, during_stop } => RuntimeEvent::Diagnostic {
                        message,
                        during_stop: during_stop.unwrap_or_else(|| stopping.load(Ordering::SeqCst)),
                        stderr: true,
                    },
                    PiEvent::Exit { message } => RuntimeEvent::Exit { message, detail: None, process_exit: true },
                };
                if sender.send(mapped).is_err() {
                    break;
                }
            }
        });
        Some(receiver)
    }

    fn members(&self) -> ClientMembers {
        ClientMembers { read_history: true, release_thread: true, ..ClientMembers::default() }
    }

    fn take_request_options(&self, id: &Value) -> RequestOptions {
        lock(&self.request_options).remove(&id_text(id)).unwrap_or_default()
    }

    fn can_release_process(&self) -> Option<bool> {
        Some(self.client.can_release_process())
    }

    fn prompt_cache_ttl_ms(&self, external_thread_id: &str) -> Option<u64> {
        self.client.prompt_cache_ttl_ms(external_thread_id)
    }

    fn deferred_mcp_tools(&self, external_thread_id: &str) -> bool {
        self.client.deferred_mcp_tools(external_thread_id)
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        self.client.image_input()
    }

    async fn release_idle_threads(&self) -> Result<(), ClientFailure> {
        self.client.release_idle_threads().await.map_err(failure)
    }

    async fn release_thread(&self, thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        self.client.release_thread(thread_id).await.map_err(failure)
    }

    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        self.client.read_history(&request).await.map(Value::Array).map_err(failure)
    }
}

