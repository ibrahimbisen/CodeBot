//! The scope gate of project sharing: how a member who reads only some chats of an agent reaches exactly those chats.
//!
//! The rule is "closed unless a row opens it". An agent of which a member reads only some chats is in the hidden set
//! of that member, as an agent of level `none` is, on every route and every event. The file
//! `project-sharing-scope.json` (the same bytes as the TypeScript host reads) has the rows that open one agent again,
//! each with a chat rule. A route or an event that no row names stays closed. Nothing here runs for an owner or an admin,
//! or for a member who has no scoped agent.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use codebot_host_admin::project_shares::{Chat, Scope};
use codebot_team::error::HttpError;
use codebot_team::host::path_identifier;
use serde_json::{Map, Value};

use super::agent_view::{AgentView, TeamAgents};
use super::{RouteRequest, RouteServices};
use crate::texts::text;

const RULES: &str = include_str!("../../../team/data/project-sharing-scope.json");
/// The text that replaces the result of a thread that the reader of a chat cannot read.
pub const THREAD_RESULT_HIDDEN: &str = "A thread finished. Its result is not shared in this chat.";
/// More strings than this in one request body: the scan refuses the request.
const SCAN_LIMIT: usize = 50_000;
/// The requests that the host remembers (`requestId -> agent, thread`).
const REQUESTS_LIMIT: usize = 4_096;

// ------------------------------------------------------------------------------------------------------ the rules

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Agent,
    List,
    Main,
    Task,
    Create,
    Project,
    ById,
    Resolve,
}

#[derive(Debug)]
pub struct RouteRow {
    pub method: String,
    segments: Vec<String>,
    pub kind: RowKind,
    pub filter: Option<String>,
    pub field: Option<String>,
    pub null_is_main: bool,
    pub queue_ids: bool,
    pub all: bool,
    pub what: Option<String>,
    pub place: Option<Place>,
}

/// Where the handler of a row reads its field: at the top of the body, or in `input`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Top,
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Thread,
    Task,
    MainOnly,
    Snapshot,
    Ids,
    Request,
    Prefs,
}

#[derive(Debug)]
pub struct EventRow {
    pub kind: EventKind,
    pub agent: Option<String>,
    pub thread: Option<String>,
    pub task: Option<String>,
    pub request: Option<String>,
    pub filter: Option<String>,
}

#[derive(Debug)]
pub struct Rules {
    pub routes: Vec<RouteRow>,
    pub events: HashMap<String, EventRow>,
    pub no_agent: HashSet<String>,
    pub dropped: HashSet<String>,
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn names(value: &Value, key: &str) -> HashSet<String> {
    value.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn parse(rules: &str) -> Rules {
    let file: Value = serde_json::from_str(rules).expect("the scope rules are JSON");
    let routes = file["routes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let kind = match row["rule"].as_str() {
                Some("agent") => RowKind::Agent,
                Some("list") => RowKind::List,
                Some("main") => RowKind::Main,
                Some("task") => RowKind::Task,
                Some("create") => RowKind::Create,
                Some("project") => RowKind::Project,
                Some("byId") => RowKind::ById,
                Some("resolve") => RowKind::Resolve,
                other => panic!("unknown route rule {other:?}"),
            };
            RouteRow {
                method: string(row, "method").unwrap_or_default(),
                segments: string(row, "path").unwrap_or_default().split('/').map(str::to_string).collect(),
                kind,
                filter: string(row, "filter"),
                field: string(row, "field"),
                null_is_main: flag(row, "nullIsMain"),
                queue_ids: flag(row, "queueIds"),
                all: flag(row, "all"),
                what: string(row, "kind"),
                place: match row["in"].as_str() {
                    Some("top") => Some(Place::Top),
                    Some("input") => Some(Place::Input),
                    None => None,
                    other => panic!("unknown place {other:?}"),
                },
            }
        })
        .collect();
    let mut by_type = HashMap::new();
    for row in file["events"].as_array().into_iter().flatten() {
        let kind = match row["rule"].as_str() {
            Some("thread") => EventKind::Thread,
            Some("task") => EventKind::Task,
            Some("mainOnly") => EventKind::MainOnly,
            Some("snapshot") => EventKind::Snapshot,
            Some("ids") => EventKind::Ids,
            Some("request") => EventKind::Request,
            Some("prefs") => EventKind::Prefs,
            other => panic!("unknown event rule {other:?}"),
        };
        by_type.insert(
            string(row, "type").unwrap_or_default(),
            EventRow {
                kind,
                agent: string(row, "agent"),
                thread: string(row, "thread"),
                task: string(row, "task"),
                request: string(row, "request"),
                filter: string(row, "filter"),
            },
        );
    }
    Rules { routes, events: by_type, no_agent: names(&file, "noAgentEvents"), dropped: names(&file, "droppedEvents") }
}

/// The rule file, read once.
pub fn rules() -> &'static Rules {
    static PARSED: OnceLock<Rules> = OnceLock::new();
    PARSED.get_or_init(|| parse(RULES))
}

impl Rules {
    /// The row of a request and the agent of its path (`:agent`). A row with more fixed parts wins over one with
    /// fewer, so `/v1/agents/turn-step-details` is not read as an agent called `turn-step-details`.
    pub fn route(&self, method: &str, path: &str) -> Option<(&RouteRow, Option<String>)> {
        let parts: Vec<&str> = path.split('/').collect();
        let mut best: Option<(&RouteRow, usize)> = None;
        for row in self.routes.iter().filter(|row| row.method.eq_ignore_ascii_case(method)) {
            if row.segments.len() != parts.len() {
                continue;
            }
            let mut fixed = 0;
            let fits = row.segments.iter().zip(&parts).all(|(pattern, part)| {
                if pattern.starts_with(':') {
                    !part.is_empty()
                } else {
                    fixed += 1;
                    pattern == part
                }
            });
            if fits && best.is_none_or(|(_, most)| fixed > most) {
                best = Some((row, fixed));
            }
        }
        let (row, _) = best?;
        let agent = row
            .segments
            .iter()
            .position(|pattern| pattern == ":agent")
            .and_then(|index| path_identifier(parts[index], "agentId").ok());
        Some((row, agent))
    }

    pub fn event(&self, kind: &str) -> Option<&EventRow> {
        self.events.get(kind)
    }
}

// ----------------------------------------------------------------------------------------------- the chat of a thread

/// One chat of one agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatKey {
    Main,
    Task(String),
}

fn can_read(scope: &Scope, chat: &ChatKey) -> bool {
    match chat {
        ChatKey::Main => scope.can_read(&Chat::Main),
        ChatKey::Task(id) => scope.can_read(&Chat::Task(id)),
    }
}

#[derive(Default)]
struct Known {
    mains: HashMap<String, String>,
    tasks: HashMap<String, (String, String)>,
    requests: HashMap<String, (String, String)>,
}

/// What the host learned of the chats of its agents from the answers and events that went by: the main thread of each
/// agent, the task of each thread, and the chat of each open request. The gate never guesses a chat from it: a thread
/// that is not here and that the app cannot name is closed.
#[derive(Default)]
pub struct ScopeState {
    known: Mutex<Known>,
}

fn request_key(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The value at a dotted path.
fn at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |value, key| value.get(key))
}

fn text_at<'a>(value: &'a Value, path: &str) -> Option<&'a str> {
    at(value, path).and_then(Value::as_str)
}

impl ScopeState {
    fn lock(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The main thread of each agent of a list (`AgentSummary.threadId`).
    pub fn observe_agents(&self, agents: &[Value]) {
        let mut known = self.lock();
        for agent in agents {
            if let (Some(id), Some(thread)) = (agent["id"].as_str(), agent["threadId"].as_str()) {
                known.mains.insert(id.to_string(), thread.to_string());
            }
        }
    }

    /// A task list: the thread of each task.
    pub fn observe_tasks(&self, snapshot: &Value) {
        let mut known = self.lock();
        for task in snapshot["tasks"].as_array().into_iter().flatten() {
            if let (Some(id), Some(agent), Some(thread)) = (task["id"].as_str(), task["agentId"].as_str(), task["threadId"].as_str()) {
                known.tasks.insert(thread.to_string(), (agent.to_string(), id.to_string()));
            }
        }
    }

    /// Every event of the agent service, before any member's filter.
    pub fn observe_event(&self, event: &Value) {
        match event["type"].as_str() {
            Some("agents-changed") => {
                if let Some(agents) = event["agents"].as_array() {
                    self.observe_agents(agents);
                }
            }
            Some("agent-tasks-changed") => self.observe_tasks(&event["snapshot"]),
            Some("agent-task-conversation") => {
                if let (Some(task), Some(agent), Some(thread)) =
                    (event["taskId"].as_str(), text_at(event, "snapshot.agentId"), text_at(event, "snapshot.threadId"))
                {
                    self.lock().tasks.insert(thread.to_string(), (agent.to_string(), task.to_string()));
                }
            }
            Some(kind @ ("prompt" | "approval" | "browser-takeover-requested")) => {
                let holder = match kind {
                    "prompt" => event,
                    "approval" => &event["approval"],
                    _ => &event["request"],
                };
                if let (Some(id), Some(agent), Some(thread)) =
                    (holder.get("requestId").and_then(request_key), holder["agentId"].as_str(), holder["threadId"].as_str())
                {
                    let mut known = self.lock();
                    if known.requests.len() >= REQUESTS_LIMIT {
                        known.requests.clear();
                    }
                    known.requests.insert(id, (agent.to_string(), thread.to_string()));
                }
            }
            _ => {}
        }
    }

    /// After the broadcast of a resolve event, the request is no longer open.
    pub fn forget_request(&self, event: &Value) {
        if matches!(event["type"].as_str(), Some("agent-input-resolved" | "browser-takeover-resolved"))
            && let Some(id) = event.get("requestId").and_then(request_key)
        {
            self.lock().requests.remove(&id);
        }
    }

    fn request(&self, id: &Value) -> Option<(String, String)> {
        self.lock().requests.get(&request_key(id)?).cloned()
    }

    /// The chat of a thread of an agent. `main` is the main thread that the caller knows (an agent list of its own).
    pub fn chat_of(&self, port: Option<&Arc<dyn TeamAgents>>, agent: &str, thread: &str, main: Option<&str>) -> Option<ChatKey> {
        {
            let known = self.lock();
            let main = main.or_else(|| known.mains.get(agent).map(String::as_str));
            if main == Some(thread) {
                return Some(ChatKey::Main);
            }
            if let Some((owner, task)) = known.tasks.get(thread)
                && owner == agent
            {
                return Some(ChatKey::Task(task.clone()));
            }
        }
        let task = port?.task_of_thread(agent, thread)?;
        self.lock().tasks.insert(thread.to_string(), (agent.to_string(), task.clone()));
        Some(ChatKey::Task(task))
    }
}

/// The chat of a thread for a reader of a list of agents (push, and the app): `None` when it cannot be told.
pub fn chat_in_agents(
    state: Option<&ScopeState>,
    port: Option<&Arc<dyn TeamAgents>>,
    agents: &[Value],
    agent: &str,
    thread: &str,
) -> Option<ChatKey> {
    let main = agents.iter().find(|candidate| candidate["id"].as_str() == Some(agent)).and_then(|candidate| candidate["threadId"].as_str());
    match state {
        Some(state) => state.chat_of(port, agent, thread, main),
        None if main == Some(thread) => Some(ChatKey::Main),
        None => port?.task_of_thread(agent, thread).map(ChatKey::Task),
    }
}

// ---------------------------------------------------------------------------------------------------- the routes

/// The field of the body that the handler of the row reads. A row that names a field says where it is.
fn field<'a>(body: &'a Value, row: &RouteRow, name: &str) -> Option<&'a Value> {
    match row.place {
        Some(Place::Top) => body.get(name),
        Some(Place::Input) => body.get("input").and_then(|input| input.get(name)),
        None => None,
    }
}

/// The body that the handler reads: the same parser and the same codec (`RouteRequest::body`). No body is `Null`. A body
/// that does not parse is an error, as it is for the handler.
fn body_of(request: &RouteRequest<'_>) -> Result<Value, HttpError> {
    match request.raw_body() {
        None if is_json(request) => request.body().map(Value::Object),
        None => Ok(Value::Null),
        Some(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(Value::Null),
        Some(_) if !is_json(request) => Ok(Value::Null),
        Some(_) => request.body().map(Value::Object),
    }
}

/// A body that the routes read as JSON: a route of the rule file, or a body that says so. Other bodies are uploads.
fn is_json(request: &RouteRequest<'_>) -> bool {
    rules().route(request.method, request.path).is_some_and(|(row, _)| !(row.kind == RowKind::Resolve && row.what.as_deref() == Some("attachment")))
        || request.header("content-type").is_some_and(|kind| kind.to_ascii_lowercase().starts_with("application/json"))
}

/// Every agent that the request names, at every place that a handler may read it: the path, the query, the top of the
/// body and `input`. `bad` is set when a name is not a string. A request that names two different agents is refused.
#[derive(Default)]
struct Named {
    ids: Vec<String>,
    bad: bool,
}

impl Named {
    fn add(&mut self, id: &str) {
        if !self.ids.iter().any(|known| known == id) {
            self.ids.push(id.to_string());
        }
    }

    fn one(&self) -> Result<Option<String>, HttpError> {
        if self.bad || self.ids.len() > 1 {
            return Err(agent_closed());
        }
        Ok(self.ids.first().cloned())
    }
}

fn named_agents(request: &RouteRequest<'_>, path_agent: Option<String>, body: &Value) -> Named {
    let mut named = Named::default();
    if let Some(id) = path_agent {
        named.add(&id);
    }
    for name in ["agentId", "botId"] {
        for (key, value) in request.query {
            if key == name {
                named.add(value);
            }
        }
    }
    for holder in [Some(body), body.get("input")].into_iter().flatten() {
        for name in ["agentId", "botId"] {
            match holder.get(name) {
                None | Some(Value::Null) => {}
                Some(Value::String(id)) => named.add(id),
                Some(_) => named.bad = true,
            }
        }
    }
    named
}

/// The scoped agents that the rule row of the request opens. A client without `project-sharing-v1` opens nothing.
pub fn opened(request: &RouteRequest<'_>, scoped: &HashMap<String, Scope>) -> HashSet<String> {
    if scoped.is_empty() || !request.has(super::projects::SHARING_CAPABILITY) {
        return HashSet::new();
    }
    let Some((row, path_agent)) = rules().route(request.method, request.path) else { return HashSet::new() };
    let every = || scoped.keys().cloned().collect();
    let body = body_of(request).unwrap_or(Value::Null);
    let named = named_agents(request, path_agent, &body);
    let some: HashSet<String> = named.ids.iter().filter(|id| scoped.contains_key(*id)).cloned().collect();
    match row.kind {
        RowKind::Agent if row.all => every(),
        RowKind::Project => every(),
        RowKind::List if named.ids.is_empty() => every(),
        RowKind::Resolve if row.what.as_deref() == Some("attachment") => HashSet::new(),
        _ => some,
    }
}

/// What the gate leaves for the answer: the filter of a `list` row, and the agent of a `create` row.
#[derive(Default)]
pub struct Gated {
    filter: Option<String>,
    agent: Option<String>,
    started: bool,
    /// The answer shows chats of this limited agent: it may name threads that the member cannot read.
    refs: Option<String>,
}

/// Routes with no row that a limited member never uses: the owner's browser, the totals of the host, the wallets and
/// the workflows. They name no chat, so the gate closes them by path.
const CLOSED_FOR_LIMITED: [&str; 4] = ["/v1/browser/", "/v1/workflow", "/v1/analytics", "/v1/usage-credits/"];

fn closed_for_limited(path: &str) -> bool {
    CLOSED_FOR_LIMITED.iter().any(|prefix| path.starts_with(prefix))
}

fn writes_channel_routine(path: &str, body: &Value) -> bool {
    match path {
        "/v1/channels/routines/create" | "/v1/channels/routines/update" | "/v1/channels/routines/delete" | "/v1/channels/routines/test" => true,
        "/v1/routines-once/create" | "/v1/routines-once/update" => body.get("channelId").is_some_and(|id| !id.is_null()),
        _ => false,
    }
}

fn closed() -> HttpError {
    HttpError::new(404, text("error.project.chatNotShared"))
}

fn agent_closed() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

/// A JSON string anywhere in the value that is the id of a scoped agent. The scan stops at [`SCAN_LIMIT`] strings.
fn names_scoped_agent(value: &Value, scoped: &HashMap<String, Scope>, seen: &mut usize) -> Result<bool, HttpError> {
    *seen += 1;
    if *seen > SCAN_LIMIT {
        return Err(HttpError::new(413, text("error.team.requestFailed")));
    }
    match value {
        Value::String(text) => Ok(scoped.contains_key(text)),
        Value::Array(items) => {
            for item in items {
                if names_scoped_agent(item, scoped, seen)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                if scoped.contains_key(key) || names_scoped_agent(item, scoped, seen)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Ok(false),
    }
}

/// The ids of the deliveries of the main queue of an agent.
fn queue_ids(snapshot: &Value) -> HashSet<String> {
    snapshot["deliveries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|delivery| delivery["id"].as_str().or_else(|| delivery["deliveryId"].as_str()))
        .map(str::to_string)
        .collect()
}

impl RouteServices {
    pub fn scope_state(&self) -> &ScopeState {
        &self.scope
    }

    async fn runtime_entry(&self, list: &str, key: &str, id: &Value) -> Option<(String, String)> {
        let snapshot = self.runtime_snapshot().await?;
        let wanted = request_key(id)?;
        snapshot[list]
            .as_array()?
            .iter()
            .find(|entry| entry.get(key).and_then(request_key).as_deref() == Some(wanted.as_str()))
            .and_then(|entry| Some((entry["agentId"].as_str()?.to_string(), entry["threadId"].as_str()?.to_string())))
    }

    async fn thread_of_turn(&self, turn: &Value) -> Option<(String, String)> {
        self.runtime_entry("activeTurns", "turnId", turn).await
    }

    async fn thread_of_request(&self, request_id: &Value) -> Option<(String, String)> {
        if let Some(found) = self.scope.request(request_id) {
            return Some(found);
        }
        for list in ["pendingPrompts", "pendingApprovals", "pendingBrowserTakeovers"] {
            if let Some(found) = self.runtime_entry(list, "requestId", request_id).await {
                return Some(found);
            }
        }
        None
    }

    fn chat_of_thread(&self, view: &AgentView, agent: &str, thread: &str) -> Option<ChatKey> {
        let main = view.agents.iter().find(|candidate| candidate["id"].as_str() == Some(agent)).and_then(|candidate| candidate["threadId"].as_str());
        self.scope.chat_of(self.agents.get(), agent, thread, main)
    }
}

/// The gate of one request. It runs after `require_visible_target`; an error here answers the request.
pub async fn check(request: &RouteRequest<'_>, view: &AgentView, routes: &RouteServices) -> Result<Gated, HttpError> {
    if view.admin || view.scoped.is_empty() {
        return Ok(Gated::default());
    }
    let row = rules().route(request.method, request.path).filter(|_| view.sharing_capability);
    let body = body_of(request).map_err(|_| closed())?;
    if writes_channel_routine(request.path, &body) {
        return Err(closed());
    }
    if closed_for_limited(request.path) && rules().route(request.method, request.path).is_none() {
        // Judged by the agent that the route names. A route that names none, or a scoped one, is closed; an agent that the
        // member has in full is not touched by the picks on another agent.
        let path_agent = request.path.strip_prefix("/v1/agents/").and_then(|rest| rest.split('/').next()).map(str::to_string);
        return match named_agents(request, path_agent, &body).one() {
            Ok(Some(agent)) if !view.scoped.contains_key(&agent) => Ok(Gated::default()),
            _ => Err(closed()),
        };
    }
    let Some((row, path_agent)) = row else {
        if names_scoped_agent(&body, &view.scoped, &mut 0)? {
            return Err(agent_closed());
        }
        return Ok(Gated::default());
    };
    let agent = named_agents(request, path_agent, &body).one()?;
    let scope_of = |id: &str| view.scoped.get(id);
    match row.kind {
        RowKind::Agent => Ok(Gated::default()),
        RowKind::List => Ok(Gated { filter: row.filter.clone(), agent, started: false, refs: None }),
        RowKind::Main => {
            let Some(agent) = agent else { return Ok(Gated::default()) };
            let Some(scope) = scope_of(&agent) else { return Ok(Gated::default()) };
            if !scope.can_read(&Chat::Main) {
                return Err(closed());
            }
            if row.queue_ids {
                let mut wanted: Vec<String> = Vec::new();
                for name in ["deliveryId", "expectedDeliveryId"] {
                    wanted.extend(field(&body, row, name).and_then(Value::as_str).map(str::to_string));
                }
                wanted.extend(
                    field(&body, row, "deliveryIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string),
                );
                if !wanted.is_empty() {
                    let chat = routes.chat_agents.get().ok_or_else(closed)?;
                    let queue = chat.call("agent:list-queue", Value::String(agent.clone())).await.map_err(|_| closed())?;
                    let ids = queue_ids(&queue);
                    if wanted.iter().any(|id| !ids.contains(id)) {
                        return Err(closed());
                    }
                }
            }
            Ok(Gated { refs: Some(agent), ..Gated::default() })
        }
        RowKind::Task => {
            let Some(agent) = agent else { return Ok(Gated::default()) };
            let Some(scope) = scope_of(&agent) else { return Ok(Gated::default()) };
            let name = row.field.as_deref().unwrap_or("taskId");
            let chat = match field(&body, row, name) {
                Some(Value::String(id)) if !id.is_empty() => ChatKey::Task(id.clone()),
                Some(Value::Null) | None if row.null_is_main => ChatKey::Main,
                _ => return Err(closed()),
            };
            if can_read(scope, &chat) { Ok(Gated { refs: Some(agent), ..Gated::default() }) } else { Err(closed()) }
        }
        RowKind::Project => Ok(Gated::default()),
        RowKind::Create => {
            let Some(agent) = agent else { return Ok(Gated::default()) };
            if !view.scoped.contains_key(&agent) {
                return Ok(Gated::default());
            }
            view.require_level(&agent, "chat")?;
            Ok(Gated { filter: None, agent: Some(agent), started: true, refs: None })
        }
        RowKind::ById => {
            let Some(agent) = agent else { return Ok(Gated::default()) };
            let Some(scope) = scope_of(&agent) else { return Ok(Gated::default()) };
            let name = row.field.as_deref().unwrap_or("turnId");
            let turn = field(&body, row, name).cloned().unwrap_or(Value::Null);
            let (owner, thread) = routes.thread_of_turn(&turn).await.ok_or_else(closed)?;
            let chat = if owner == agent { routes.chat_of_thread(view, &agent, &thread) } else { None };
            match chat {
                Some(chat) if can_read(scope, &chat) => Ok(Gated { refs: Some(agent), ..Gated::default() }),
                _ => Err(closed()),
            }
        }
        RowKind::Resolve => {
            if row.what.as_deref() == Some("attachment") {
                return Ok(Gated::default());
            }
            let id = field(&body, row, "requestId").cloned().unwrap_or(Value::Null);
            if request_key(&id).is_none() {
                return Err(closed());
            }
            let owner = match routes.chat_agents.get() {
                Some(chat) => chat.agent_for_request(id.clone()).await,
                None => None,
            };
            let Some(owner) = owner.or(agent) else { return Ok(Gated::default()) };
            let Some(scope) = scope_of(&owner) else { return Ok(Gated::default()) };
            let (agent, thread) = routes.thread_of_request(&id).await.ok_or_else(closed)?;
            let chat = if agent == owner { routes.chat_of_thread(view, &owner, &thread) } else { None };
            match chat {
                Some(chat) if can_read(scope, &chat) => Ok(Gated::default()),
                _ => Err(closed()),
            }
        }
    }
}

impl Gated {
    /// The answer of a request that passed the gate: the filter of a `list` row, and the record of a chat that the
    /// member started.
    pub fn answer(&self, value: Value, request: &RouteRequest<'_>, view: &AgentView, routes: &RouteServices) -> Value {
        if self.started
            && let (Some(agent), Some(task)) = (&self.agent, value.get("id").and_then(Value::as_str))
            && let Some(sharing) = routes.project_sharing()
            && let Some(project) = sharing.project_of_agent(agent)
        {
            let actor = super::project_sharing::Actor::of(request.member);
            sharing.record_started(&actor, &project, task);
            routes.scope.observe_tasks(&serde_json::json!({ "tasks": [value.clone()] }));
        }
        let mut value = value;
        if let Some(scope) = self.refs.as_ref().and_then(|agent| view.scoped.get(agent)) {
            thread_refs(&mut value, scope);
        }
        let Some(filter) = &self.filter else { return value };
        let ctx = Ctx {
            scope_of: &|id| view.scoped.get(id).cloned().unwrap_or(Scope::Full),
            chat_of: &|agent, thread| routes.chat_of_thread(view, agent, thread),
            named: self.agent.as_deref(),
        };
        apply_filter(filter, value, &ctx)
    }
}

// ------------------------------------------------------------------------------------------------------- filters

/// What a filter needs: the scope of an agent, the chat of a thread, and the agent that the request names.
pub struct Ctx<'a> {
    pub scope_of: &'a dyn Fn(&str) -> Scope,
    pub chat_of: &'a dyn Fn(&str, &str) -> Option<ChatKey>,
    pub named: Option<&'a str>,
}

impl Ctx<'_> {
    fn scoped(&self, agent: &str) -> bool {
        (self.scope_of)(agent).is_scoped()
    }

    /// Whether the member reads the chat: an agent that is not scoped is judged by the hidden set, not here.
    fn reads(&self, agent: &str, chat: &ChatKey) -> bool {
        let scope = (self.scope_of)(agent);
        !scope.is_scoped() || can_read(&scope, chat)
    }

    fn reads_task(&self, agent: &str, task: Option<&str>) -> bool {
        self.reads(agent, &task.map_or(ChatKey::Main, |id| ChatKey::Task(id.to_string())))
    }

    fn reads_thread(&self, agent: &str, thread: Option<&str>) -> bool {
        if !self.scoped(agent) {
            return true;
        }
        match thread.and_then(|thread| (self.chat_of)(agent, thread)) {
            Some(chat) => self.reads(agent, &chat),
            None => false,
        }
    }
}

fn retain(value: &mut Value, key: &str, keep: impl Fn(&Value) -> bool) {
    if let Some(list) = value.get_mut(key).and_then(Value::as_array_mut) {
        list.retain(|entry| keep(entry));
    }
}

fn summaries(value: &mut Value, ctx: &Ctx<'_>) {
    let cut = |agent: &mut Value| {
        let Some(id) = agent["id"].as_str().map(str::to_string) else { return };
        if ctx.scoped(&id) && !ctx.reads(&id, &ChatKey::Main) {
            agent["preview"] = Value::String(String::new());
            agent["updatedAt"] = Value::Null;
        }
    };
    match value {
        Value::Array(agents) => agents.iter_mut().for_each(cut),
        Value::Object(_) => {
            if let Some(agents) = value.get_mut("agents").and_then(Value::as_array_mut) {
                agents.iter_mut().for_each(cut);
            }
        }
        _ => {}
    }
}

fn tasks_snapshot(snapshot: &mut Value, ctx: &Ctx<'_>) {
    let Some(agent) = snapshot["agentId"].as_str().map(str::to_string).or_else(|| ctx.named.map(str::to_string)) else { return };
    retain(snapshot, "tasks", |task| task["id"].as_str().is_some_and(|id| ctx.reads_task(&agent, Some(id))));
    cut_branches(snapshot, &agent, ctx);
}

fn cut_branches(value: &mut Value, agent: &str, ctx: &Ctx<'_>) {
    for task in value.get_mut("tasks").and_then(Value::as_array_mut).into_iter().flatten() {
        if task["branch"].is_object() && !ctx.reads_task(agent, task["branch"]["sourceTaskId"].as_str()) {
            task["branch"] = Value::Null;
        }
    }
}

fn runtime_snapshot(snapshot: &mut Value, ctx: &Ctx<'_>) {
    let own = |entry: &Value| entry["agentId"].as_str().is_some_and(|agent| ctx.scoped(agent));
    let thread_of = |entry: &Value| {
        let agent = entry["agentId"].as_str().unwrap_or_default();
        ctx.reads_thread(agent, entry["threadId"].as_str())
    };
    let turns: HashSet<String> = snapshot["activeTurns"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|turn| thread_of(turn))
        .filter_map(|turn| turn["turnId"].as_str().map(str::to_string))
        .collect();
    for list in ["activeTurns", "pendingPrompts", "pendingApprovals", "pendingBrowserTakeovers"] {
        retain(snapshot, list, thread_of);
    }
    retain(snapshot, "backgroundWork", |entry| {
        let agent = entry["agentId"].as_str().unwrap_or_default();
        ctx.reads_task(agent, entry["taskId"].as_str())
    });
    for list in ["backgroundProcesses", "work", "latestMessages", "failedTurns", "contextStates", "threadContextStates", "usageLimits"] {
        retain(snapshot, list, |entry| !own(entry));
    }
    if let Some(roster) = snapshot.get_mut("agents").and_then(Value::as_array_mut) {
        for entry in roster.iter_mut() {
            let agent = entry["id"].as_str().unwrap_or_default().to_string();
            if ctx.scoped(&agent) && !ctx.reads(&agent, &ChatKey::Main) {
                entry["preview"] = Value::String(String::new());
                entry["updatedAt"] = Value::Null;
            }
        }
    }
    if let Some(entries) = snapshot.get_mut("subagentTurns").and_then(Value::as_array_mut) {
        entries.retain_mut(|entry| {
            if !own(entry) {
                return true;
            }
            let Some(object) = entry.as_object_mut() else { return false };
            if !object.get("turnId").and_then(Value::as_str).is_some_and(|turn| turns.contains(turn)) {
                return false;
            }
            let agent = object.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
            let threads: Vec<Value> = object
                .get("threads")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|thread| ctx.reads_thread(&agent, thread["threadId"].as_str()))
                .cloned()
                .collect();
            let running: i64 = threads.iter().filter_map(|thread| thread["running"].as_i64()).sum();
            object.remove("since");
            if threads.is_empty() {
                return false;
            }
            object.insert("running".into(), running.into());
            object.insert("threads".into(), Value::Array(threads));
            true
        });
    }
}

fn threads_of(value: &mut Value, ctx: &Ctx<'_>) {
    let agent = value["agentId"].as_str().map(str::to_string).or_else(|| ctx.named.map(str::to_string)).unwrap_or_default();
    retain(value, "threads", |thread| ctx.reads_task(&agent, thread["taskId"].as_str()) && thread["taskId"].is_string());
}

/// The task ids that a text names with a `taskId` key (also inside a JSON text that sits in a string).
fn named_tasks(text: &str) -> Vec<String> {
    let plain = text.replace("\\\"", "\"");
    let mut found = Vec::new();
    let mut rest = plain.as_str();
    while let Some(at) = rest.find("\"taskId\"") {
        rest = &rest[at + 8..];
        let Some(value) = rest.trim_start().strip_prefix(':').map(str::trim_start).and_then(|value| value.strip_prefix('"')) else { continue };
        if let Some(end) = value.find('"') {
            found.push(value[..end].to_string());
        }
    }
    found
}

/// The text that replaces the input and the output of a thread card that the reader cannot read.
pub const CARD_HIDDEN: &str = "A thread of this chat. It is not shared with you.";

/// A message that reports a thread that the member cannot read gets the fixed text in place of its text, and the card of
/// a tool call that names such a thread (`start_task`, `message_task`, `close_task`) loses its input and output. The
/// walk looks at every part of the answer, so a conversation, a page, an event and the step details are all covered.
pub fn thread_refs(value: &mut Value, scope: &Scope) {
    let reads = |task: &str| scope.can_read(&Chat::Task(task));
    match value {
        Value::Array(items) => items.iter_mut().for_each(|item| thread_refs(item, scope)),
        Value::Object(object) => {
            if let Some(task) = object.get("exchange").and_then(|exchange| exchange.get("senderTaskId")).and_then(Value::as_str)
                && !reads(task)
                && object.contains_key("text")
            {
                object.insert("text".into(), Value::String(THREAD_RESULT_HIDDEN.to_string()));
            }
            if object.contains_key("stepId") {
                let names: Vec<String> = ["input", "output"]
                    .iter()
                    .filter_map(|key| object.get(*key).and_then(Value::as_str))
                    .flat_map(named_tasks)
                    .collect();
                if names.iter().any(|task| !reads(task)) {
                    for key in ["input", "output"] {
                        if object.contains_key(key) {
                            object.insert(key.into(), Value::String(CARD_HIDDEN.to_string()));
                        }
                    }
                    object.remove("diffs");
                }
            }
            object.values_mut().for_each(|item| thread_refs(item, scope));
        }
        _ => {}
    }
}

/// The filter that a `list` row names, applied to the answer.
pub fn apply_filter(name: &str, mut value: Value, ctx: &Ctx<'_>) -> Value {
    match name {
        "agentSummaries" => summaries(&mut value, ctx),
        "tasksSnapshot" => tasks_snapshot(&mut value, ctx),
        "conversationReads" => {
            if let Some(reads) = value.as_object_mut() {
                reads.retain(|agent, _| !ctx.scoped(agent) || ctx.reads(agent, &ChatKey::Main));
            }
        }
        "threadReads" => {
            let agent = ctx.named.unwrap_or_default().to_string();
            retain(&mut value, "reads", |read| read["taskId"].as_str().is_some_and(|task| ctx.reads_task(&agent, Some(task))));
        }
        "archivedThreads" => {
            let agent = ctx.named.unwrap_or_default().to_string();
            retain(&mut value, "tasks", |task| task["id"].as_str().is_some_and(|task| ctx.reads_task(&agent, Some(task))));
            cut_branches(&mut value, &agent, ctx);
        }
        "threadBranches" => {
            let agent = ctx.named.unwrap_or_default().to_string();
            retain(&mut value, "branches", |branch| {
                branch["taskId"].as_str().is_some_and(|task| ctx.reads_task(&agent, Some(task)))
                    && ctx.reads_task(&agent, branch["sourceTaskId"].as_str())
            });
        }
        "threadQueue" | "threadRequests" => threads_of(&mut value, ctx),
        "prompts" => retain(&mut value, "prompts", |prompt| {
            ctx.reads_thread(prompt["agentId"].as_str().unwrap_or_default(), prompt["threadId"].as_str())
        }),
        "messagePins" => {
            let agent = value["agentId"].as_str().map(str::to_string).or_else(|| ctx.named.map(str::to_string)).unwrap_or_default();
            retain(&mut value, "pins", |pin| ctx.reads_task(&agent, pin["taskId"].as_str()));
        }
        "messageSearch" => {
            retain(&mut value, "results", |hit| ctx.reads_task(hit["agentId"].as_str().unwrap_or_default(), hit["taskId"].as_str()));
        }
        "runtimeSnapshot" => runtime_snapshot(&mut value, ctx),
        _ => {}
    }
    value
}

// ------------------------------------------------------------------------------------------------------- events

/// What the gate needs to judge an event for one member: the level and the scope of an agent, whether the client can
/// handle a closed chat, and whether the member is limited at all.
pub struct EventAccess<'a> {
    pub level_none: &'a dyn Fn(&str) -> bool,
    pub scope_of: &'a dyn Fn(&str) -> Scope,
    pub capability: bool,
    pub limited: bool,
    pub state: &'a ScopeState,
    pub port: Option<&'a Arc<dyn TeamAgents>>,
}

fn walk(event: &Value, hidden: &dyn Fn(&str) -> bool) -> Option<Value> {
    let visible = super::hidden_view::hidden_agent_event(event, hidden);
    (!visible.is_null()).then_some(visible)
}

/// An event as a member who is not an admin may see it. `None`: the member gets nothing.
pub fn member_event(event: &Value, access: &EventAccess<'_>) -> Option<Value> {
    let kind = event["type"].as_str().unwrap_or_default();
    let scoped = |id: &str| (access.scope_of)(id).is_scoped();
    let hidden_all = |id: &str| (access.level_none)(id) || scoped(id);
    if kind == "error" && access.limited && event.get("agentId").is_none_or(Value::is_null) {
        return None;
    }
    let Some(row) = rules().event(kind).filter(|_| access.capability) else {
        return walk(event, &hidden_all);
    };
    match row.kind {
        EventKind::Prefs => walk(event, access.level_none),
        EventKind::Snapshot => {
            let mut event = event.clone();
            let ctx = Ctx { scope_of: access.scope_of, chat_of: &|agent, thread| access.state.chat_of(access.port, agent, thread, None), named: None };
            match row.filter.as_deref() {
                Some("agentSummaries") => summaries(&mut event, &ctx),
                Some("tasksSnapshot") => {
                    if let Some(snapshot) = event.get_mut("snapshot") {
                        tasks_snapshot(snapshot, &ctx);
                    }
                }
                Some("runtimeSnapshot") => {
                    if let Some(snapshot) = event.get_mut("snapshot") {
                        runtime_snapshot(snapshot, &ctx);
                    }
                }
                _ => return walk(&event, &hidden_all),
            }
            walk(&event, access.level_none)
        }
        EventKind::Thread | EventKind::Task | EventKind::MainOnly | EventKind::Ids | EventKind::Request => {
            let agent = row.agent.as_deref().and_then(|path| text_at(event, path));
            let Some(agent) = agent.filter(|agent| scoped(agent)) else { return walk(event, &hidden_all) };
            let scope = (access.scope_of)(agent);
            let readable = match row.kind {
                EventKind::Thread => {
                    let thread = row.thread.as_deref().and_then(|path| text_at(event, path));
                    thread.and_then(|thread| access.state.chat_of(access.port, agent, thread, None)).is_some_and(|chat| can_read(&scope, &chat))
                }
                EventKind::Task => {
                    row.task.as_deref().and_then(|path| text_at(event, path)).is_some_and(|task| scope.can_read(&Chat::Task(task)))
                }
                EventKind::MainOnly => scope.can_read(&Chat::Main),
                EventKind::Ids => true,
                _ => row
                    .request
                    .as_deref()
                    .and_then(|path| at(event, path))
                    .and_then(|id| access.state.request(id))
                    .is_some_and(|(owner, thread)| {
                        owner == agent
                            && access.state.chat_of(access.port, agent, &thread, None).is_some_and(|chat| can_read(&scope, &chat))
                    }),
            };
            if !readable {
                return None;
            }
            let mut shown = walk(event, &|id: &str| (access.level_none)(id) || (id != agent && scoped(id)))?;
            thread_refs(&mut shown, &scope);
            Some(shown)
        }
    }
}

/// A push or a Live Activity about a chat: the member is told only when the host knows the chat and reads it.
pub fn chat_open(scope: &Scope, chat: Option<&ChatKey>) -> bool {
    match scope {
        Scope::Scoped { .. } => chat.is_some_and(|chat| can_read(scope, chat)),
        _ => true,
    }
}

/// The body fields that hold a scoped agent: the names of the keys that the second net looks at are all of them, so
/// this is only a helper for tests that need the same walk.
pub fn body_names_agent(body: &Map<String, Value>, scoped: &HashMap<String, Scope>) -> bool {
    names_scoped_agent(&Value::Object(body.clone()), scoped, &mut 0).unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_file_parses() {
        let rules = rules();
        assert!(rules.routes.len() > 60, "{}", rules.routes.len());
        assert!(rules.events.len() > 25);
        assert!(rules.dropped.contains("message-pins-changed"));
        assert!(rules.no_agent.contains("channels-changed"));
    }

    #[test]
    fn a_fixed_route_wins_over_an_agent_in_the_path() {
        let rules = rules();
        let (row, agent) = rules.route("POST", "/v1/agents/turn-step-details").expect("a row");
        assert_eq!(row.kind, RowKind::ById);
        assert_eq!(agent, None);
        let (row, agent) = rules.route("GET", "/v1/agents/a1/conversation").expect("a row");
        assert_eq!((row.kind, agent.as_deref()), (RowKind::Main, Some("a1")));
        assert!(rules.route("GET", "/v1/agents/a1/memories").is_none());
        assert!(rules.route("POST", "/v1/agents/a1/conversation").is_none());
    }

    #[test]
    fn a_pick_opens_only_its_chat() {
        let scope = Scope::Scoped { main: false, tasks: ["t1".to_string()].into() };
        assert!(can_read(&scope, &ChatKey::Task("t1".into())));
        assert!(!can_read(&scope, &ChatKey::Task("t2".into())));
        assert!(!can_read(&scope, &ChatKey::Main));
        assert!(chat_open(&scope, Some(&ChatKey::Task("t1".into()))));
        assert!(!chat_open(&scope, None));
        assert!(chat_open(&Scope::Full, None));
    }
    #[test]
    fn a_card_and_a_report_of_a_thread_that_the_member_cannot_read_lose_their_text() {
        let scope = Scope::Scoped { main: true, tasks: ["t1".to_string()].into() };
        let mut value = serde_json::json!({
            "messages": [
                { "id": "m1", "text": "MANGO answer", "exchange": { "senderTaskId": "t2" } },
                { "id": "m2", "text": "open answer", "exchange": { "senderTaskId": "t1" } }
            ],
            "steps": [
                { "stepId": "s1", "input": "{\"prompt\":\"MANGO brief\"}", "output": "{\"taskId\":\"t2\",\"title\":\"MANGO title\"}" },
                { "stepId": "s2", "input": "{\"taskId\":\"t1\",\"text\":\"fine\"}", "output": "{\"taskId\":\"t1\"}" },
                { "stepId": "s3", "input": "{\"taskId\":\"t2\"}" },
                { "stepId": "s4", "input": "\"{\\\"taskId\\\":\\\"t2\\\"}\"", "output": "x", "diffs": [{ "path": "p" }] }
            ]
        });
        thread_refs(&mut value, &scope);
        assert_eq!(value["messages"][0]["text"], THREAD_RESULT_HIDDEN);
        assert_eq!(value["messages"][1]["text"], "open answer");
        assert_eq!(value["steps"][0]["input"], CARD_HIDDEN);
        assert_eq!(value["steps"][0]["output"], CARD_HIDDEN);
        assert!(value["steps"][1]["input"].as_str().is_some_and(|input| input.contains("fine")));
        assert_eq!(value["steps"][2]["input"], CARD_HIDDEN);
        assert_eq!(value["steps"][3]["output"], CARD_HIDDEN);
        assert!(value["steps"][3].get("diffs").is_none());
        assert!(!value.to_string().contains("MANGO"));
    }
}
