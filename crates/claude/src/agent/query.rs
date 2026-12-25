use crate::client::{self, ClaudeSession, ClientError, ControlCall, Event};
use crate::launch::Launch;
use crate::process::ProcessExit;
use crate::spawn_plan::SpawnPlan;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub enum QueryOutput {
    Message(Value),
    Control(ControlCall),
    ControlCancelled(String),
    Diagnostic(String),
    Failed(String),
    Done,
}

type Started = Option<Result<Arc<ClaudeSession>, String>>;

enum CloudStart {
    Check,
    Prepared { refuse_downloads: bool },
}

pub struct Query {
    started: watch::Receiver<Started>,
    input: mpsc::UnboundedSender<Value>,
    closed: AtomicBool,
    stderr: Mutex<String>,
}

pub fn process_exit_error(exit: &ProcessExit) -> Option<String> {
    if let Some(code) = exit.code.filter(|code| *code != 0) {
        return Some(format!("Claude Code process exited with code {code}"));
    }
    exit.signal.as_ref().map(|signal| format!("Claude Code process terminated by signal {signal}"))
}

impl Query {
    pub fn start(plan: SpawnPlan, launch: Launch) -> (Arc<Query>, mpsc::UnboundedReceiver<QueryOutput>) {
        Self::open(plan, launch, CloudStart::Check)
    }

    pub fn start_prepared(plan: SpawnPlan, launch: Launch, refuse_downloads: bool) -> (Arc<Query>, mpsc::UnboundedReceiver<QueryOutput>) {
        Self::open(plan, launch, CloudStart::Prepared { refuse_downloads })
    }

    fn open(plan: SpawnPlan, launch: Launch, cloud: CloudStart) -> (Arc<Query>, mpsc::UnboundedReceiver<QueryOutput>) {
        let (started_tx, started) = watch::channel::<Started>(None);
        let (input, mut input_rx) = mpsc::unbounded_channel::<Value>();
        let (out, out_rx) = mpsc::unbounded_channel::<QueryOutput>();
        let query = Arc::new(Query { started, input, closed: AtomicBool::new(false), stderr: Mutex::new(String::new()) });
        let owner = query.clone();
        tokio::spawn(async move {
            let refuse_downloads = match cloud {
                CloudStart::Prepared { refuse_downloads } => refuse_downloads,
                CloudStart::Check => match crate::cloud_config::prepare_plan(&plan, &launch).await {
                    Ok(skipped) => !skipped.is_empty(),
                    Err(text) => {
                        let _ = started_tx.send(Some(Err(text.clone())));
                        let _ = out.send(QueryOutput::Failed(text));
                        return;
                    }
                },
            };
            let mut process = client::plan_process(&plan, &launch);
            process.refuse_cloud_downloads = refuse_downloads;
            let mut session = match ClaudeSession::start_plan_ordered(&plan, process, None).await {
                Ok(session) => session,
                Err(error) => {
                    let text = match &error {
                        ClientError::Exited(exit, stderr) => {
                            owner.set_stderr(stderr);
                            process_exit_error(exit).unwrap_or_else(|| error.to_string())
                        }
                        ClientError::Spawn(spawn) => spawn.to_string(),
                        ClientError::Timeout => {
                            "Claude did not answer within 60 seconds while it started, so your message was not sent. Send it again. If this repeats, check that Claude's setup files (the .claude folders of the project and its parent folders) are downloaded and not only in the cloud.".to_string()
                        }
                        other => other.to_string(),
                    };
                    let _ = started_tx.send(Some(Err(text.clone())));
                    let _ = out.send(QueryOutput::Failed(text));
                    return;
                }
            };
            let mut events = session.take_events();
            let session = Arc::new(session);
            let _ = started_tx.send(Some(Ok(session.clone())));
            if owner.closed.load(Ordering::SeqCst) {
                session.close().await;
                return;
            }
            let writer = session.clone();
            tokio::spawn(async move {
                while let Some(message) = input_rx.recv().await {
                    if writer.send_raw(&message).is_err() {
                        break;
                    }
                }
            });
            while let Some(event) = events.recv().await {
                let output = match event {
                    Event::Message(message) => QueryOutput::Message(message),
                    Event::Control(call) => QueryOutput::Control(call),
                    Event::ControlCancelled(id) => QueryOutput::ControlCancelled(id),
                    Event::ProtocolError(text) => QueryOutput::Diagnostic(text),
                    Event::VersionUnverified(version) => QueryOutput::Diagnostic(format!("Claude CLI {version} is not verified")),
                    Event::Exited(exit) => {
                        owner.set_stderr(&session.stderr_text());
                        let end = match process_exit_error(&exit) {
                            Some(text) if !owner.closed.load(Ordering::SeqCst) => QueryOutput::Failed(text),
                            _ => QueryOutput::Done,
                        };
                        let _ = out.send(end);
                        return;
                    }
                };
                if out.send(output).is_err() {
                    break;
                }
            }
        });
        (query, out_rx)
    }

    fn set_stderr(&self, text: &str) {
        if let Ok(mut stderr) = self.stderr.lock() {
            *stderr = text.to_string();
        }
    }

    pub fn stderr(&self) -> String {
        self.stderr.lock().map(|text| text.clone()).unwrap_or_default()
    }

    pub fn process_id(&self) -> Option<u32> {
        self.started.borrow().as_ref()?.as_ref().ok()?.process().pid()
    }

    async fn session(&self) -> Result<Arc<ClaudeSession>, String> {
        let mut started = self.started.clone();
        let value = started.wait_for(Option::is_some).await.map_err(|_| "Claude query closed.".to_string())?;
        value.clone().unwrap_or_else(|| Err("Claude query closed.".to_string()))
    }

    pub fn push(&self, message: Value) -> Result<(), String> {
        if self.closed.load(Ordering::SeqCst) {
            return Err("Claude input queue is closed.".to_string());
        }
        self.input.send(message).map_err(|_| "Claude input queue is closed.".to_string())
    }

    pub async fn control(&self, body: Value, timeout: Duration) -> Result<Value, String> {
        let session = self.session().await?;
        session.request_value(body, timeout).await.map_err(|error| match error {
            ClientError::Control(text) => text,
            other => other.to_string(),
        })
    }

    pub async fn initialization(&self) -> Result<Value, String> {
        Ok(self.session().await?.init_response.clone())
    }

    pub fn respond(&self, request_id: &str, result: Result<Value, String>) {
        let session = self.started.borrow().as_ref().and_then(|started| started.as_ref().ok().cloned());
        if let Some(session) = session {
            session.respond_control(request_id, result);
        }
    }

    pub async fn interrupt(&self, spares_background_work: bool) -> Result<Value, String> {
        let mut request = json!({"subtype": "interrupt"});
        if spares_background_work {
            request["spare_background_tasks"] = json!(true);
        }
        self.control(request, Duration::from_secs(60)).await
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(Ok(session)) = self.started.borrow().clone() {
            tokio::spawn(async move { session.close().await });
        }
    }
}
