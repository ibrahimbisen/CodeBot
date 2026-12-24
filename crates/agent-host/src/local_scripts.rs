use crate::attention::parse_prompt_response;
use crate::contracts::{IDENTIFIER_LIMIT, MESSAGE_TEXT_LIMIT, is_agent_model, is_agent_provider, is_provider_account_id, is_reasoning_effort};
use crate::delivery::{SendMessageInput, send_message};
use crate::error::AgentError;
use crate::files::{make_private_folder, write_file_atomically};
use crate::host::AgentHost;
use crate::providers::mcp_bridge::new_token;
use crate::routine_crud::{self, now_ms};
use crate::store::agent::{Agent, id as id_of};
use crate::texts::{Param, text, text_with};
use crate::tools::profile::runnable_change;
use bytes::Bytes;
use codebot_runtime::attention_approvals::ApprovalFailure;
use codebot_runtime::js_text::utf16_len;
use codebot_runtime::redaction::redact_value;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue, ORIGIN};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

const HOUR_MS: i64 = 60 * 60 * 1_000;
const DEFAULT_RUNS_PER_HOUR: u64 = 30;
const BODY_LIMIT: usize = 32 * 1_024;
const PAYLOAD_LIMIT: usize = 4_000;
const HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
const URL_FILE: &str = "url";
const TOKEN_FILE: &str = "token";
const HEADERS_FILE: &str = "headers";
const ENDED: [&str; 4] = ["completed", "failed", "interrupted", "cancelled"];
const SETTINGS: [&str; 4] = ["provider", "model", "reasoningEffort", "providerAccountId"];
const ROUTING_IDS: [&str; 10] = [
    "id",
    "agentId",
    "recipientAgentId",
    "threadId",
    "turnId",
    "requestId",
    "messageId",
    "deliveryId",
    "runId",
    "providerAccountId",
];
const SCRIPTS_OFF: &str = "error.agent.localScriptsOff";
const ROUTINES_OFF: &str = "error.agent.automationOff";

#[derive(Default)]
pub struct LocalScripts {
    server: tokio::sync::Mutex<Server>,
    runs: Mutex<HashMap<String, Vec<i64>>>,
}

#[derive(Default)]
struct Server {
    stop: Option<CancellationToken>,
    files_clean: bool,
}

struct Access {
    host: Weak<AgentHost>,
    port: u16,
    token: String,
}

type Answer = (StatusCode, Value);

struct Refusal(StatusCode, String);

impl From<AgentError> for Refusal {
    fn from(error: AgentError) -> Self {
        tracing::warn!(error = %error.message, "A request of a local script failed.");
        Refusal(StatusCode::INTERNAL_SERVER_ERROR, "internal error".into())
    }
}

fn refused(status: StatusCode, message: impl Into<String>) -> Refusal {
    Refusal(status, message.into())
}

fn invalid(message: impl Into<String>) -> Refusal {
    refused(StatusCode::BAD_REQUEST, message)
}

fn not_found() -> Refusal {
    refused(StatusCode::NOT_FOUND, "not found")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn request_sync(host: &Arc<AgentHost>) {
    host.spawn(|host| async move { sync(&host).await });
}

pub async fn sync(host: &Arc<AgentHost>) {
    let Ok(store) = host.store() else { return };
    let root = store.automation_root();
    let mut server = host.local_scripts().server.lock().await;
    let defaults = store.agent_defaults();
    let wanted = !host.is_stopping() && store.list().iter().any(|agent| allowed(agent, &defaults));
    let changed = match (wanted, server.stop.is_some()) {
        (true, false) => start(host, root, &mut server).await,
        (true, true) => Ok(()),
        (false, _) => close(host, root, &mut server),
    };
    if let Err(error) = changed {
        tracing::warn!(%error, "The server for local scripts could not change its state.");
    }
}

async fn start(host: &Arc<AgentHost>, root: &Path, server: &mut Server) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let token = new_token();
    host.parts().register_secret_value(&token);
    let stop = CancellationToken::new();
    let access = Arc::new(Access { host: Arc::downgrade(host), port, token: token.clone() });
    tokio::spawn(accept(listener, access, stop.clone()));
    *server = Server { stop: Some(stop), files_clean: false };
    if let Err(error) = write_files(root, port, &token) {
        close(host, root, server)?;
        return Err(error);
    }
    tracing::info!(port, "The server for local scripts started.");
    Ok(())
}

fn write_files(root: &Path, port: u16, token: &str) -> std::io::Result<()> {
    make_private_folder(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    write_file_atomically(&root.join(TOKEN_FILE), token.as_bytes(), false)?;
    write_file_atomically(&root.join(HEADERS_FILE), format!("Authorization: Bearer {token}\n").as_bytes(), false)?;
    write_file_atomically(&root.join(URL_FILE), format!("http://127.0.0.1:{port}").as_bytes(), false)
}

fn close(host: &Arc<AgentHost>, root: &Path, server: &mut Server) -> std::io::Result<()> {
    if server.stop.is_none() && server.files_clean {
        return Ok(());
    }
    if let Some(stop) = server.stop.take() {
        stop.cancel();
        tracing::info!("The server for local scripts stopped.");
    }
    lock(&host.local_scripts().runs).clear();
    for name in [URL_FILE, TOKEN_FILE, HEADERS_FILE] {
        match std::fs::remove_file(root.join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    server.files_clean = true;
    Ok(())
}

async fn accept(listener: TcpListener, access: Arc<Access>, stop: CancellationToken) {
    let mut connections = JoinSet::new();
    loop {
        let stream = tokio::select! {
            () = stop.cancelled() => return,
            Some(_) = connections.join_next() => continue,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    tracing::debug!(%error, "The server for local scripts could not accept a connection.");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
        };
        let access = Arc::clone(&access);
        connections.spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                let access = Arc::clone(&access);
                async move { Ok::<_, Infallible>(respond(&access, request).await) }
            });
            let served = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(HEADERS_TIMEOUT)
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
                .await;
            if let Err(error) = served {
                tracing::debug!(%error, "A connection of a local script ended.");
            }
        });
    }
}

async fn respond(access: &Access, request: Request<Incoming>) -> Response<Full<Bytes>> {
    let (status, body) = answer(access, request).await.unwrap_or_else(|Refusal(status, message)| (status, json!({ "error": message })));
    let mut response = Response::new(Full::new(Bytes::from(shown(&body, None).to_string())));
    *response.status_mut() = status;
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn shown(value: &Value, key: Option<&str>) -> Value {
    match value {
        Value::String(_) if key.is_some_and(|key| ROUTING_IDS.contains(&key)) => value.clone(),
        Value::Array(items) => items.iter().map(|item| shown(item, None)).collect(),
        Value::Object(fields) => fields.iter().map(|(name, field)| (name.clone(), shown(field, Some(name)))).collect(),
        other => redact_value(other),
    }
}

#[derive(Debug, PartialEq)]
enum Route {
    Agents,
    Delivery { agent: String, delivery: String },
    Pending { agent: String },
    ClearContext { agent: String },
    Settings { agent: String },
    Message { agent: String },
    Prompt { agent: String, request: String },
    Approval { agent: String, request: String },
    Run { agent: String, routine: String },
}

impl Route {
    fn of(path: &str) -> Option<Self> {
        let part = |text: &str| {
            let decoded = percent_encoding::percent_decode_str(text).decode_utf8().ok()?.into_owned();
            (!decoded.is_empty()).then_some(decoded)
        };
        let segments: Vec<&str> = path.strip_prefix("/v1/agents")?.split('/').skip(1).collect();
        Some(match segments.as_slice() {
            [] if path == "/v1/agents" => Route::Agents,
            [agent, "pending"] => Route::Pending { agent: part(agent)? },
            [agent, "settings"] => Route::Settings { agent: part(agent)? },
            [agent, "messages"] => Route::Message { agent: part(agent)? },
            [agent, "context", "clear"] => Route::ClearContext { agent: part(agent)? },
            [agent, "deliveries", delivery] => Route::Delivery { agent: part(agent)?, delivery: part(delivery)? },
            [agent, "prompts", request, "answer"] => Route::Prompt { agent: part(agent)?, request: part(request)? },
            [agent, "approvals", request, "respond"] => Route::Approval { agent: part(agent)?, request: part(request)? },
            [agent, "routines", routine, "run"] => Route::Run { agent: part(agent)?, routine: part(routine)? },
            _ => return None,
        })
    }

    fn method(&self) -> Method {
        match self {
            Route::Agents | Route::Delivery { .. } | Route::Pending { .. } => Method::GET,
            _ => Method::POST,
        }
    }

    fn has_body(&self) -> bool {
        self.method() == Method::POST && !matches!(self, Route::ClearContext { .. })
    }
}

fn header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

impl Access {
    fn authorized(&self, header: Option<&str>) -> bool {
        let (token, candidate) = (self.token.as_bytes(), header.and_then(|header| header.strip_prefix("Bearer ")).unwrap_or_default().as_bytes());
        token.len() == candidate.len() && token.iter().zip(candidate).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
    }
}

async fn answer(access: &Access, request: Request<Incoming>) -> Result<Answer, Refusal> {
    let headers = request.headers();
    if header(headers, HOST) != Some(format!("127.0.0.1:{}", access.port).as_str()) || headers.contains_key(ORIGIN) {
        return Err(refused(StatusCode::FORBIDDEN, "forbidden"));
    }
    if !access.authorized(header(headers, AUTHORIZATION)) {
        return Err(refused(StatusCode::UNAUTHORIZED, "unauthorized"));
    }
    let route = Route::of(request.uri().path()).ok_or_else(not_found)?;
    if request.method() != route.method() {
        return Err(refused(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"));
    }
    let body = if route.has_body() { read_json(request).await? } else { Map::new() };
    let host = access.host.upgrade().ok_or_else(|| AgentError::text("error.app.notReady"))?;
    host.run(move |host| async move { serve(&host, route, body).await }).await?
}

async fn read_json(request: Request<Incoming>) -> Result<Map<String, Value>, Refusal> {
    let kind = header(request.headers(), CONTENT_TYPE).and_then(|kind| kind.split(';').next()).map(str::trim);
    if kind != Some("application/json") {
        return Err(refused(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Content-Type must be application/json."));
    }
    let body = match Limited::new(request.into_body(), BODY_LIMIT).collect().await {
        Ok(body) => body.to_bytes(),
        Err(error) if error.is::<LengthLimitError>() => return Err(refused(StatusCode::PAYLOAD_TOO_LARGE, "The request body is too large.")),
        Err(error) => return Err(AgentError::new(error.to_string()).into()),
    };
    if body.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice(&body) {
        Ok(Value::Object(fields)) => Ok(fields),
        Ok(_) => Err(invalid("The request body must be an object.")),
        Err(_) => Err(invalid("The request body is not JSON.")),
    }
}

async fn serve(host: &Arc<AgentHost>, route: Route, body: Map<String, Value>) -> Result<Answer, Refusal> {
    match route {
        Route::Agents => agents(host),
        Route::Delivery { agent, delivery } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            delivery_result(host, &agent, &delivery)
        }
        Route::Pending { agent } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            pending(host, &agent)
        }
        Route::ClearContext { agent } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            crate::lifecycle::context::clear_agent_context(host, &agent, &[]).await.map_err(|error| {
                if crate::lifecycle::context::is_context_reset_busy(&error) { refused(StatusCode::CONFLICT, error.message) } else { error.into() }
            })?;
            tracing::info!(agent_id = agent, "A local script started a new chat with an agent.");
            Ok((StatusCode::OK, json!({ "ok": true })))
        }
        Route::Settings { agent } => change_settings(host, &agent, body).await,
        Route::Message { agent } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            message(host, &agent, &body).await
        }
        Route::Prompt { agent, request } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            let request = request_handle(request)?;
            let answers = body.get("answers").cloned().unwrap_or(Value::Null);
            let answers = parse_prompt_response(&json!({ "requestId": request, "answers": answers })).map_err(|error| invalid(error.message))?.answers;
            attend(host, &agent, json!({ "kind": "prompt", "requestId": request, "answers": answers }))
        }
        Route::Approval { agent, request } => {
            require_agent(host, &agent, SCRIPTS_OFF)?;
            let request = request_handle(request)?;
            let Some(decision @ ("accept" | "decline")) = body.get("decision").and_then(Value::as_str) else {
                return Err(invalid("approval decision is invalid."));
            };
            attend(host, &agent, json!({ "kind": "approval", "requestId": request, "decision": decision }))
        }
        Route::Run { agent, routine } => run(host, &agent, &routine, &body).await,
    }
}

fn allowed(agent: &Agent, defaults: &Value) -> bool {
    let flag = |value: Option<&Value>| value.and_then(Value::as_bool);
    flag(agent.get("allowAutomation")).or_else(|| flag(defaults.get("allowAutomation"))).unwrap_or(false)
}

fn require_agent(host: &AgentHost, agent_id: &str, off: &str) -> Result<Agent, Refusal> {
    let agent = crate::lifecycle::list_agents(host)?.into_iter().find(|agent| id_of(agent) == agent_id).ok_or_else(not_found)?;
    if !allowed(&agent, &host.store()?.agent_defaults()) {
        return Err(refused(StatusCode::FORBIDDEN, text(off)));
    }
    Ok(agent)
}

fn agents(host: &Arc<AgentHost>) -> Result<Answer, Refusal> {
    let defaults = host.store()?.agent_defaults();
    let mut rows = Vec::new();
    for agent in crate::lifecycle::list_agents(host)?.iter().filter(|agent| allowed(agent, &defaults)) {
        let routines = routine_crud::list(host, id_of(agent))?;
        let routines: Vec<Value> =
            routines.iter().map(|routine| json!({ "id": routine["id"], "name": routine["name"], "active": routine["active"] })).collect();
        rows.push(json!({ "id": id_of(agent), "name": agent.get("name"), "routines": routines }));
    }
    Ok((StatusCode::OK, Value::Array(rows)))
}

fn delivery_result(host: &AgentHost, agent_id: &str, delivery_id: &str) -> Result<Answer, Refusal> {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id))?.unwrap_or_default();
    let delivery = &context["delivery"];
    if delivery["recipientAgentId"] != agent_id {
        return Err(not_found());
    }
    let ended = delivery["status"].as_str().is_some_and(|status| ENDED.contains(&status));
    let answer = match delivery["turnId"].as_str().filter(|_| ended) {
        Some(turn_id) => crate::service::stored_turn_answer(host, agent_id, turn_id)?,
        None => None,
    };
    let result = json!({ "id": delivery_id, "status": delivery["status"], "turnId": delivery["turnId"], "error": delivery["error"], "answer": answer });
    Ok((StatusCode::OK, result))
}

fn pending(host: &Arc<AgentHost>, agent_id: &str) -> Result<Answer, Refusal> {
    let mut attention = crate::attention::step(host, |registry, ports| registry.local_attention(ports, agent_id))?;
    for prompt in attention["prompts"].as_array_mut().into_iter().flatten() {
        let shown = prompt["requiresCodeBot"] != true;
        let questions = prompt["questions"].take();
        let questions = questions.as_array().into_iter().flatten().filter_map(Value::as_object).filter(|_| shown);
        prompt["questions"] = questions
            .map(|question| {
                let fields = ["id", "header", "question", "options"].into_iter();
                fields.filter_map(|key| Some((key, question.get(key)?.clone()))).collect::<Value>()
            })
            .collect();
    }
    Ok((StatusCode::OK, attention))
}

fn request_handle(request: String) -> Result<String, Refusal> {
    if utf16_len(&request) > IDENTIFIER_LIMIT { Err(invalid("requestId is invalid.")) } else { Ok(request) }
}

fn attend(host: &Arc<AgentHost>, agent_id: &str, input: Value) -> Result<Answer, Refusal> {
    match crate::attention::step(host, |registry, ports| registry.respond_to_local_attention(ports, agent_id, &input))? {
        Ok(()) => Ok((StatusCode::OK, json!({ "ok": true }))),
        Err(ApprovalFailure::Inactive(message)) => Err(refused(StatusCode::CONFLICT, message)),
        Err(ApprovalFailure::Forbidden(message)) => Err(refused(StatusCode::FORBIDDEN, message)),
        Err(failure) => Err(crate::attention::failure_error(&failure).into()),
    }
}

async fn change_settings(host: &Arc<AgentHost>, agent_id: &str, body: Map<String, Value>) -> Result<Answer, Refusal> {
    if let Some(key) = body.keys().find(|key| !SETTINGS.contains(&key.as_str())) {
        return Err(invalid(format!("{key} cannot be changed here.")));
    }
    let checks: [(&str, fn(Option<&Value>) -> bool); 3] =
        [("provider", is_agent_provider), ("model", is_agent_model), ("reasoningEffort", is_reasoning_effort)];
    for (key, valid) in checks {
        if body.contains_key(key) && !valid(body.get(key)) {
            return Err(invalid(format!("{key} is invalid.")));
        }
    }
    let account = body.get("providerAccountId").cloned();
    if account.as_ref().is_some_and(|account| !account.is_null() && !is_provider_account_id(Some(account))) {
        return Err(invalid("providerAccountId is invalid."));
    }
    if body.is_empty() {
        return Err(invalid("Send provider, model, reasoningEffort or providerAccountId."));
    }
    let conflict = |message: String| refused(StatusCode::CONFLICT, message);
    let agent = require_agent(host, agent_id, SCRIPTS_OFF)?;
    let mut input = runnable_change(host, &Value::Object(agent), &Value::Object(body)).map_err(conflict)?;
    input.insert("agentId".into(), json!(agent_id));
    if let Some(account) = account {
        input.insert("providerAccountId".into(), account);
    }
    let updated = crate::lifecycle::service::update(host, input, None, false).await.map_err(|error| conflict(error.message))?;
    tracing::info!(agent_id, "A local script changed the settings of an agent.");
    let fields = ["id", "name", "provider", "model", "reasoningEffort", "providerAccountId"].into_iter();
    Ok((StatusCode::OK, fields.map(|key| (key, updated.get(key).cloned().unwrap_or(Value::Null))).collect()))
}

fn required<'a>(body: &'a Map<String, Value>, key: &str, limit: usize) -> Result<&'a str, Refusal> {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty() && utf16_len(text) <= limit)
        .ok_or_else(|| invalid(format!("{key} is invalid.")))
}

async fn message(host: &Arc<AgentHost>, agent_id: &str, body: &Map<String, Value>) -> Result<Answer, Refusal> {
    let sent = required(body, "text", MESSAGE_TEXT_LIMIT)?;
    let client_message_id = required(body, "clientMessageId", IDENTIFIER_LIMIT)?;
    let slot = take_slot(host, agent_id, "error.agent.localScriptsRateLimited")?;
    let input = SendMessageInput {
        agent_id: agent_id.to_owned(),
        text: sent.to_owned(),
        client_message_id: Some(format!("automation:{client_message_id}")),
        ..SendMessageInput::default()
    };
    match send_message(host, input, None, None, false).await {
        Ok(receipt) => Ok((StatusCode::ACCEPTED, receipt)),
        Err(error) => {
            release_slot(host, agent_id, slot);
            Err(error.into())
        }
    }
}

async fn run(host: &Arc<AgentHost>, agent_id: &str, routine_id: &str, body: &Map<String, Value>) -> Result<Answer, Refusal> {
    let Some(payload) = body.get("payload").map_or(Some(""), Value::as_str) else {
        return Err(invalid("payload must be a string."));
    };
    let wait_id = match body.get("waitId") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() && utf16_len(id) <= IDENTIFIER_LIMIT => Some(id.as_str()),
        Some(_) => return Err(invalid("waitId must be a wait id.")),
    };
    if utf16_len(payload) > PAYLOAD_LIMIT {
        let message = text_with("error.agent.automationPayloadTooLong", &[("limit", Param::from(PAYLOAD_LIMIT))]);
        return Err(refused(StatusCode::PAYLOAD_TOO_LARGE, message));
    }
    require_agent(host, agent_id, ROUTINES_OFF)?;
    let gone = text("error.backend.routineGone");
    if !routine_crud::list(host, agent_id)?.iter().any(|routine| routine["id"] == routine_id) {
        return Err(refused(StatusCode::NOT_FOUND, gone));
    }
    let slot = take_slot(host, agent_id, "error.agent.automationRateLimited")?;
    let input = json!({ "agentId": agent_id, "routineId": routine_id });
    match routine_crud::run_now(host, &input, payload, "script", wait_id, false).await {
        Ok(run) => {
            tracing::info!(agent_id, routine_id, "A local script ran a routine of an agent.");
            Ok((StatusCode::ACCEPTED, json!({ "runId": run["id"], "deliveryId": run["deliveryId"] })))
        }
        Err(error) => {
            release_slot(host, agent_id, slot);
            let waits = [gone, text("error.backend.routineWaitForAgent")].contains(&error.message);
            Err(if waits { refused(StatusCode::CONFLICT, error.message) } else { error.into() })
        }
    }
}

fn take_slot(host: &AgentHost, agent_id: &str, limited: &str) -> Result<i64, Refusal> {
    let limit = host.store()?.agent_defaults()["automationRunsPerHour"].as_u64().unwrap_or(DEFAULT_RUNS_PER_HOUR);
    let now = now_ms();
    let mut runs = lock(&host.local_scripts().runs);
    let recent = runs.entry(agent_id.to_owned()).or_default();
    recent.retain(|time| now - time < HOUR_MS);
    if recent.len() as u64 >= limit {
        return Err(refused(StatusCode::TOO_MANY_REQUESTS, text_with(limited, &[("limit", Param::Number(limit as f64))])));
    }
    recent.push(now);
    Ok(now)
}

fn release_slot(host: &AgentHost, agent_id: &str, slot: i64) {
    let mut runs = lock(&host.local_scripts().runs);
    if let Some(recent) = runs.get_mut(agent_id)
        && let Some(at) = recent.iter().position(|time| *time == slot)
    {
        recent.remove(at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_routes_are_those_of_the_old_app() {
        let (agent, request) = (|| "a 1".to_owned(), || "r".to_owned());
        assert_eq!(Route::of("/v1/agents"), Some(Route::Agents));
        assert_eq!(Route::of("/v1/agents/a%201/pending"), Some(Route::Pending { agent: agent() }));
        assert_eq!(Route::of("/v1/agents/a%201/context/clear"), Some(Route::ClearContext { agent: agent() }));
        assert_eq!(Route::of("/v1/agents/a%201/deliveries/r"), Some(Route::Delivery { agent: agent(), delivery: request() }));
        assert_eq!(Route::of("/v1/agents/a%201/prompts/r/answer"), Some(Route::Prompt { agent: agent(), request: request() }));
        assert_eq!(Route::of("/v1/agents/a%201/approvals/r/respond"), Some(Route::Approval { agent: agent(), request: request() }));
        assert_eq!(Route::of("/v1/agents/a%201/routines/r/run"), Some(Route::Run { agent: agent(), routine: request() }));
        for path in ["/", "/v1/agents/", "/v1/agentsx", "/v1/agents//pending", "/v1/agents/%ff/pending", "/v1/agents/a/routines/r", "/v2/agents"] {
            assert_eq!(Route::of(path), None, "{path}");
        }
    }

    #[test]
    fn an_answer_hides_secrets_but_keeps_the_routing_ids() {
        let token = "sk-ant-REDACTED";
        let answer = shown(&json!({ "turnId": token, "answer": token, "rows": [{ "id": token, "name": token }], "count": 3 }), None);
        assert_eq!((answer["turnId"].as_str(), answer["rows"][0]["id"].as_str(), answer["count"].as_i64()), (Some(token), Some(token), Some(3)));
        assert!(!answer["answer"].as_str().unwrap().contains(token) && !answer["rows"][0]["name"].as_str().unwrap().contains(token));
    }
}
