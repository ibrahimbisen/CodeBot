//! The native host of the runtime engines' port calls: the port of `HostPortServer`
//! (`src/backend/agent/rust-host-ports.ts`) for an app with no TypeScript side.
//!
//! The engines of `codebot_runtime` (turn loop, drain scheduler, thread lifecycle, boot recovery, tool router) reach
//! the app through named port calls (`conversation.ensureSnapshot`, `mailbox.markTerminal`, ...; [`HostCall`]). In the
//! Electron app, `HostPortServer` answers them by a path into the dependency table of the TypeScript class (for the
//! `turns` scope, `TurnLifecycleOptions`). Here [`AgentPorts`] answers them in process ([`NativeHost`]), with the same
//! names, arguments, results and error texts, so the engines run unchanged.
//!
//! - Each part of the host registers its answers: [`AgentPorts::answer`] with the scope and the port name. A port that
//!   nobody answers fails with the TypeScript text "The app has no port <name>.". A port whose TypeScript answer waits
//!   (an Effect, a provider request, a file copy) uses [`AgentPorts::answer_async`]: its future runs on the agent thread
//!   ([`AgentPorts::handle_async`]), and other jobs run while it waits, as other handlers do while a TypeScript port
//!   awaits. The engine's thread waits for the answer.
//! - Request contexts: the caller of an engine request opens its context ([`AgentPorts::open`]) with the provider client
//!   that sent the event. `client.<method>` ports go to that client. A late call of an ended request is refused. With
//!   serial requests (the `turns` scope), a call of a request that nobody opened gets a context that lasts until a call
//!   of another request comes.
//! - Clients cross as `{ "$client": id, provider, readsHistory, turnContext?, methods? }` ([`AgentPorts::encode_client`],
//!   [`PortRequest::client_arg`]); errors as `{ "$error": text }`. A client in an answer becomes the client of the
//!   request (the last one, in the order of the answer), as `encode` does.
//! - Snapshots (the scopes with [`AgentPorts::set_live_snapshots`]: `turns`): an argument that is a conversation
//!   snapshot (`isSnapshotJson`, also in a list) is written into the live snapshot of the request ([`LiveSnapshots`]:
//!   the conversation runtime) before the port runs, as only the engine's changes against the copy it got
//!   ([`snapshots::merge_snapshot`]); each snapshot in an answer is kept as the base of the next merge of that engine
//!   request, until the request ends ([`AgentPorts::request_ended`]). The ports that take a copy
//!   ([`AgentPorts::take_copies`]) get the argument as sent.
//! - One difference from the TypeScript server: a live snapshot is a place in the runtime cache ([`Target`]), not an
//!   object. When the app replaces its cached snapshot during an engine request, TypeScript keeps writing into the old,
//!   detached object; here the writes go to the snapshot that the cache has now.
//!
//! Owner: RT-WIRE3. The `threads` scope is REV-THREADS's ([`threads`]).
pub mod database;
pub mod snapshots;
pub mod threads;

use codebot_runtime::agent_client::AgentClient;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::host_ports::{HostCall, NativeHost};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};

/// A provider client as the engines and the host share it (`AgentClient` of `src/backend/agent-client.ts`).
pub type SharedClient = Arc<Mutex<Box<dyn AgentClient + Send>>>;

/// The answer of one port: the result, or the text of the error (what the TypeScript port throws or fails with).
pub type PortResult = Result<Value, String>;

/// The answer of a port that waits. It runs on the agent thread (not `Send`).
pub type PortFuture = Pin<Box<dyn Future<Output = PortResult>>>;

/// What a port handler gives: the answer now, or a future of it.
pub enum Answer {
    Now(PortResult),
    Later(PortFuture),
}

impl From<PortResult> for Answer {
    fn from(result: PortResult) -> Self {
        Self::Now(result)
    }
}

/// One answer of a port.
pub type PortHandler = Arc<dyn Fn(&mut PortRequest<'_>) -> Answer + Send + Sync>;

/// One engine event that needs no answer.
pub type EventHandler = Arc<dyn Fn(&Value) + Send + Sync>;

/// The keys `turnContext` and `methods` of a client value ([`AgentPorts::set_client_describer`]): what the thread
/// lifecycle reads of a client (`Client::from_json` of the runtime). It must not lock the client: callers may hold it.
pub type ClientDescriber = Arc<dyn Fn(&SharedClient) -> Option<Value> + Send + Sync>;

/// `ENDED_CONTEXT_LIMIT`.
const ENDED_CONTEXT_LIMIT: usize = 4096;

/// The live conversation snapshots, as `HostPortServer` reaches them (`liveSnapshot` = `conversation.ensureSnapshot`).
/// The conversation part gives it ([`AgentPorts::set_live_snapshots`]).
pub trait LiveSnapshots: Send + Sync {
    /// `conversation.ensureSnapshot(agentId, threadId)`: where the live snapshot is, and its value (the error text of
    /// `ensureSnapshot` when it fails).
    fn resolve(&self, agent_id: &str, thread_id: Option<&str>) -> Result<(Target, Value), String>;
    /// The value of the live snapshot at `target` now (`None` when it is no longer kept).
    fn current(&self, target: &Target) -> Option<Value>;
    /// Changes the live snapshot at `target` and gives its new value.
    fn edit(&self, target: &Target, edit: &mut dyn FnMut(&mut Map<String, Value>)) -> Option<Value>;
    /// If the turn is over. An engine can learn it later than the host, so it cannot make such a turn the active one.
    fn is_over(&self, turn_id: &str) -> bool;
}

/// `isSnapshotJson`: an object with a `messages` list, an `agentId` text and a `revision` member.
pub fn is_snapshot_json(value: &Value) -> bool {
    value.as_object().is_some_and(|record| {
        record.get("messages").is_some_and(Value::is_array)
            && record.get("agentId").is_some_and(Value::is_string)
            && record.contains_key("revision")
    })
}

/// `snapshotKey`: the agent and the thread (`""` when it has none).
fn snapshot_key(agent_id: &str, thread_id: Option<&str>) -> String {
    format!("{agent_id}\u{0}{}", thread_id.unwrap_or(""))
}

fn snapshot_key_of(snapshot: &Value) -> String {
    snapshot_key(
        snapshot.get("agentId").and_then(Value::as_str).unwrap_or(""),
        snapshot.get("threadId").and_then(Value::as_str),
    )
}

/// The engine request of a port call: its scope and its id. The host itself reads with no id. Several requests run at
/// the same time (while one waits for an answer), so each has its own merge bases, and a read of the host has none.
type Request<'a> = (&'static str, Option<&'a str>);

/// The snapshots that an engine request got last, by `snapshotKey` (the bases of its next merges).
type Bases = HashMap<String, Value>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `ClientIds`: `c1`, `c2`, ... for each client, for as long as the client lives.
#[derive(Default)]
struct ClientIds {
    ids: HashMap<usize, String>,
    clients: HashMap<String, Weak<Mutex<Box<dyn AgentClient + Send>>>>,
    next: u64,
}

impl ClientIds {
    fn key(client: &SharedClient) -> usize {
        Arc::as_ptr(client).cast::<()>() as usize
    }

    fn id_of(&mut self, client: &SharedClient) -> String {
        let key = Self::key(client);
        if let Some(id) = self.ids.get(&key)
            && self.clients.get(id).and_then(Weak::upgrade).is_some_and(|known| Arc::ptr_eq(&known, client))
        {
            return id.clone();
        }
        self.next += 1;
        let id = format!("c{}", self.next);
        self.ids.insert(key, id.clone());
        self.clients.insert(id.clone(), Arc::downgrade(client));
        id
    }

    fn get(&mut self, id: &str) -> Option<SharedClient> {
        let client = self.clients.get(id).and_then(Weak::upgrade);
        if client.is_none() && self.clients.remove(id).is_some() {
            self.ids.retain(|_, known| known != id);
        }
        client
    }
}

/// `RequestContext`: the client of an engine request, and the live snapshots it already resolved (so the request keeps
/// writing into the same snapshot even when the app replaces its cached one meanwhile).
#[derive(Default, Clone)]
pub struct RequestContext {
    pub client: Option<SharedClient>,
    /// `snapshotKey` of a requested snapshot (and of the snapshot found for it) to where that live snapshot is.
    pub pinned: HashMap<String, Target>,
}

#[derive(Default)]
struct Contexts {
    open: HashMap<String, RequestContext>,
    ended: HashSet<String>,
    ended_order: VecDeque<String>,
    /// The context made for a call of a request that nobody opened (serial requests).
    implicit: Option<String>,
}

/// The port table of one scope (one `HostPortServer`).
#[derive(Default)]
struct Scope {
    handlers: HashMap<String, PortHandler>,
    serial: bool,
    /// `snapshotCopies`: the ports that get a snapshot argument as sent.
    copies: HashSet<String>,
    /// `liveSnapshot`: the live snapshots that this scope writes the engine's snapshots into.
    live: Option<Arc<dyn LiveSnapshots>>,
}

/// The native port host of the engines. One per [`crate::AgentHost`].
#[derive(Default)]
pub struct AgentPorts {
    scopes: RwLock<HashMap<&'static str, Scope>>,
    events: RwLock<HashMap<String, EventHandler>>,
    contexts: Mutex<HashMap<&'static str, Contexts>>,
    clients: Mutex<ClientIds>,
    bases: Mutex<HashMap<(&'static str, String), Bases>>,
    /// `servingHostCalls`: the port calls being answered now, by scope (an answer that waits counts until it ends).
    serving: Mutex<HashMap<&'static str, usize>>,
    /// The `turnContext` and `methods` of the clients ([`AgentPorts::set_client_describer`]).
    describer: std::sync::OnceLock<ClientDescriber>,
}

tokio::task_local! {
    /// The scope of the port answer that waits, while it runs (see [`answering`]).
    static ANSWERING: &'static str;
}

/// The scope of the engine request that this port answer belongs to, inside an answer that waits. Such an answer must
/// not wait for a request that needs the engine of its own request, when that request keeps the engine until it ends
/// (`turns`, `boot`; a `drain` or `threads` request gives its engine back while it waits).
pub fn answering() -> Option<&'static str> {
    ANSWERING.try_with(|scope| *scope).ok()
}

/// Runs `work` as a port answer of `scope` that waits.
#[cfg(test)]
pub(crate) async fn in_answer<T>(scope: &'static str, work: impl std::future::Future<Output = T>) -> T {
    ANSWERING.scope(scope, work).await
}

/// Counts one port call of a scope as served until it is dropped.
struct Serving<'a>(&'a Mutex<HashMap<&'static str, usize>>, &'static str);

impl<'a> Serving<'a> {
    fn start(counts: &'a Mutex<HashMap<&'static str, usize>>, scope: &'static str) -> Self {
        *lock(counts).entry(scope).or_default() += 1;
        Self(counts, scope)
    }
}

impl Drop for Serving<'_> {
    fn drop(&mut self) {
        if let Some(count) = lock(self.0).get_mut(self.1) {
            *count = count.saturating_sub(1);
        }
    }
}

/// One port call being answered.
pub struct PortRequest<'a> {
    pub scope: &'static str,
    pub ctx: Option<&'a str>,
    pub name: &'a str,
    pub args: &'a [Value],
    /// The context of the request. A handler that changes `client` changes it for the rest of the request.
    pub context: RequestContext,
    /// Where the live snapshot of each snapshot argument is (`None`: no snapshot, or a port that takes copies).
    pub live: Vec<Option<Target>>,
    snapshots: Option<Arc<dyn LiveSnapshots>>,
    ports: &'a AgentPorts,
}

impl PortRequest<'_> {
    /// Argument `index`, `null` when the engine sent fewer.
    pub fn arg(&self, index: usize) -> &Value {
        self.args.get(index).unwrap_or(&Value::Null)
    }

    /// A string argument.
    pub fn str_arg(&self, index: usize) -> Result<&str, String> {
        self.arg(index).as_str().ok_or_else(|| format!("The port {} needs a text argument {index}.", self.name))
    }

    /// A client argument (`{ "$client": id, ... }`): "The client <id> is gone." when it no longer lives.
    pub fn client_arg(&self, index: usize) -> Result<SharedClient, String> {
        self.ports
            .decode_client(self.arg(index))?
            .ok_or_else(|| format!("The port {} needs a client argument {index}.", self.name))
    }

    /// An error argument (`{ "$error": text }`): its text.
    pub fn error_arg(&self, index: usize) -> Option<&str> {
        error_text(self.arg(index))
    }

    /// A client as an answer ([`AgentPorts::encode_client`]). It becomes the client of the request.
    pub fn encode_client(&mut self, client: &SharedClient, provider: &str, reads_history: bool) -> Value {
        self.context.client = Some(Arc::clone(client));
        self.ports.encode_client(client, provider, reads_history)
    }

    /// The client of the request (`client.*` ports): "No client for <name>." when there is none.
    pub fn client(&self) -> Result<SharedClient, String> {
        self.context.client.clone().ok_or_else(|| format!("No client for {}.", self.name))
    }

    pub fn ports(&self) -> &AgentPorts {
        self.ports
    }

    /// Where the live snapshot of argument `index` is.
    pub fn live_target(&self, index: usize) -> Option<&Target> {
        self.live.get(index).and_then(Option::as_ref)
    }

    /// `context.live({agentId, threadId})`: the live snapshot of the request for that agent and thread (`None` in a
    /// scope with no live snapshots).
    pub fn live_snapshot(&mut self, agent_id: &str, thread_id: Option<&str>) -> Result<Option<(Target, Value)>, String> {
        let Some(snapshots) = self.snapshots.clone() else { return Ok(None) };
        live_for(snapshots.as_ref(), &mut self.context, agent_id, thread_id).map(Some)
    }
}

/// `{ "$error": text }` (and nothing else): the text.
pub fn error_text(value: &Value) -> Option<&str> {
    let record = value.as_object()?;
    if record.len() != 1 {
        return None;
    }
    record.get("$error")?.as_str()
}

/// `{ "$error": text }` of an error.
pub fn encode_error(text: &str) -> Value {
    json!({ "$error": text })
}

/// A client value: `$client`, with no other keys than `provider`, `readsHistory`, `turnContext` and `methods`.
fn client_id(value: &Value) -> Option<&str> {
    let record = value.as_object()?;
    let id = record.get("$client")?.as_str()?;
    record
        .keys()
        .all(|key| matches!(key.as_str(), "$client" | "provider" | "readsHistory" | "turnContext" | "methods"))
        .then_some(id)
}

impl AgentPorts {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Calls of `scope` keep one context per engine request that nobody opened, until a call of another request comes
    /// (`serialRequests` of `HostPortServer`: the `turns` scope).
    pub fn set_serial(&self, scope: &'static str) {
        self.scopes.write().unwrap_or_else(PoisonError::into_inner).entry(scope).or_default().serial = true;
    }

    /// Answer port `name` of `scope` with `handler`. A later answer for the same name replaces the earlier one.
    pub fn answer(
        &self,
        scope: &'static str,
        name: &str,
        handler: impl Fn(&mut PortRequest<'_>) -> PortResult + Send + Sync + 'static,
    ) {
        self.insert(scope, name, Arc::new(move |request: &mut PortRequest<'_>| Answer::Now(handler(request))));
    }

    /// Answer port `name` of `scope` with `handler`, whose answer may wait: it reads what it needs from the request
    /// and gives a future, which runs on the agent thread ([`AgentPorts::handle_async`]).
    pub fn answer_async(
        &self,
        scope: &'static str,
        name: &str,
        handler: impl Fn(&mut PortRequest<'_>) -> Answer + Send + Sync + 'static,
    ) {
        self.insert(scope, name, Arc::new(handler));
    }

    fn insert(&self, scope: &'static str, name: &str, handler: PortHandler) {
        self.scopes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(scope)
            .or_default()
            .handlers
            .insert(name.to_string(), handler);
    }

    /// `servingHostCalls`: how many port calls of `scope` are being answered now. A caller that would wait for an engine
    /// request of that scope must not wait while one is (the request may be the one whose port it answers).
    pub fn serving(&self, scope: &str) -> usize {
        lock(&self.serving).get(scope).copied().unwrap_or(0)
    }

    /// `snapshotCopies` of `scope`: these ports get a snapshot argument as the engine sent it.
    pub fn take_copies(&self, scope: &'static str, names: &[&str]) {
        let mut scopes = self.scopes.write().unwrap_or_else(PoisonError::into_inner);
        let known = scopes.entry(scope).or_default();
        known.copies.extend(names.iter().map(|name| (*name).to_string()));
    }

    /// `liveSnapshot` of `scope` (at the host setup): the engine's snapshots are written into these.
    pub fn set_live_snapshots(&self, scope: &'static str, live: Arc<dyn LiveSnapshots>) {
        self.scopes.write().unwrap_or_else(PoisonError::into_inner).entry(scope).or_default().live = Some(live);
    }

    /// `#writeSnapshot(live, copy)`: only the engine's changes against its base go into the live snapshot, and the copy
    /// becomes the base. A request that got no such snapshot removes nothing from the live one.
    fn write_snapshot(&self, from: Request<'_>, live: &dyn LiveSnapshots, target: &Target, copy: &Value) -> Option<Value> {
        let copy_fields = copy.as_object()?;
        let base = self.base_of(from, &snapshot_key_of(copy)).unwrap_or_else(|| json!({ "messages": [] }));
        let base = base.as_object()?;
        let over = copy_fields.get("activeTurnId").filter(|turn| turn.as_str().is_some_and(|turn| live.is_over(turn)));
        let written = live.edit(target, &mut |current| {
            snapshots::merge_snapshot(current, base, copy_fields);
            if over.is_some() && current.get("activeTurnId") == over {
                current.insert("activeTurnId".into(), Value::Null);
            }
        });
        self.keep_base(from, copy);
        written
    }

    fn base_of(&self, (scope, ctx): Request<'_>, key: &str) -> Option<Value> {
        lock(&self.bases).get(&(scope, ctx?.to_string()))?.get(key).cloned()
    }

    fn keep_base(&self, (scope, ctx): Request<'_>, snapshot: &Value) {
        let Some(ctx) = ctx else { return };
        lock(&self.bases).entry((scope, ctx.to_string())).or_default().insert(snapshot_key_of(snapshot), snapshot.clone());
    }

    /// The snapshots of an answer become the bases of the next merge (`encode`): inner ones first.
    fn keep_bases(&self, from: Request<'_>, value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| self.keep_bases(from, item)),
            Value::Object(record) => {
                record.values().for_each(|item| self.keep_bases(from, item));
                if is_snapshot_json(value) {
                    self.keep_base(from, value);
                }
            }
            _ => {}
        }
    }

    /// `#decode(arg)`: a client value must name a live client; a snapshot (not for a port that takes copies) becomes
    /// the live snapshot with the copy written in. Lists are decoded item by item. Gives where the live snapshot of a
    /// snapshot argument is.
    fn decode(
        &self,
        from: Request<'_>,
        live: Option<&dyn LiveSnapshots>,
        context: &mut RequestContext,
        copies: bool,
        arg: &mut Value,
    ) -> Result<Option<Target>, String> {
        if let Value::Array(items) = arg {
            for item in items {
                self.decode(from, live, context, copies, item)?;
            }
            return Ok(None);
        }
        if !arg.is_object() || error_text(arg).is_some() {
            return Ok(None);
        }
        if let Some(id) = client_id(arg) {
            return match lock(&self.clients).get(id) {
                Some(_) => Ok(None),
                None => Err(format!("The client {id} is gone.")),
            };
        }
        let Some(live) = live.filter(|_| !copies && is_snapshot_json(arg)) else { return Ok(None) };
        let agent_id = arg.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
        let thread_id = arg.get("threadId").and_then(Value::as_str).map(str::to_string);
        let (target, _) = live_for(live, context, &agent_id, thread_id.as_deref())?;
        Ok(self.write_snapshot(from, live, &target, arg).map(|written| {
            *arg = written;
            target
        }))
    }

    /// Run `handler` for engine event `event` (see [`NativeHost::notify`]).
    pub fn on_event(&self, event: &str, handler: impl Fn(&Value) + Send + Sync + 'static) {
        self.events.write().unwrap_or_else(PoisonError::into_inner).insert(event.to_string(), Arc::new(handler));
    }

    /// The ports that `scope` answers, sorted (for coverage checks).
    pub fn answered(&self, scope: &str) -> Vec<String> {
        let scopes = self.scopes.read().unwrap_or_else(PoisonError::into_inner);
        let mut names: Vec<String> =
            scopes.get(scope).map(|known| known.handlers.keys().cloned().collect()).unwrap_or_default();
        names.sort();
        names
    }

    /// `open(ctx, client)`: the context of an engine request, before the request is sent. Call [`AgentPorts::close`]
    /// when the request has ended.
    pub fn open(&self, scope: &'static str, ctx: &str, client: Option<SharedClient>) {
        let mut contexts = lock(&self.contexts);
        let scope_contexts = contexts.entry(scope).or_default();
        scope_contexts.open.insert(ctx.to_string(), RequestContext { client, pinned: HashMap::new() });
    }

    /// The engine request makes no more port calls: its merge bases go.
    pub fn request_ended(&self, scope: &'static str, ctx: &str) {
        lock(&self.bases).remove(&(scope, ctx.to_string()));
    }

    /// The end of an engine request: its later port calls are refused.
    pub fn close(&self, scope: &'static str, ctx: &str) {
        self.request_ended(scope, ctx);
        let mut contexts = lock(&self.contexts);
        let scope_contexts = contexts.entry(scope).or_default();
        scope_contexts.open.remove(ctx);
        if scope_contexts.ended.insert(ctx.to_string()) {
            scope_contexts.ended_order.push_back(ctx.to_string());
        }
        if scope_contexts.ended.len() > ENDED_CONTEXT_LIMIT
            && let Some(oldest) = scope_contexts.ended_order.pop_front()
        {
            scope_contexts.ended.remove(&oldest);
        }
    }

    /// A client as the engines know it: `{ "$client": id, provider, readsHistory }`, with the `turnContext` and
    /// `methods` of the describer when it knows the client (the thread lifecycle reads a client with `provider` as a
    /// full description).
    pub fn encode_client(&self, client: &SharedClient, provider: &str, reads_history: bool) -> Value {
        let id = lock(&self.clients).id_of(client);
        let mut value = json!({ "$client": id, "provider": provider, "readsHistory": reads_history });
        if let Some(describe) = self.describer.get()
            && let Some(Value::Object(extra)) = describe(client)
        {
            for key in ["turnContext", "methods"] {
                if let Some(member) = extra.get(key) {
                    value[key] = member.clone();
                }
            }
        }
        value
    }

    /// Sets the describer of [`AgentPorts::encode_client`] (once; the engine routes set it at the host setup).
    pub fn set_client_describer(&self, describer: ClientDescriber) {
        if self.describer.set(describer).is_err() {
            tracing::warn!("The client describer of the port host was already set.");
        }
    }

    /// The client of a `$client` value: `Ok(None)` when `value` is no client value.
    pub fn decode_client(&self, value: &Value) -> Result<Option<SharedClient>, String> {
        let Some(id) = client_id(value) else { return Ok(None) };
        lock(&self.clients).get(id).map(Some).ok_or_else(|| format!("The client {id} is gone."))
    }

    /// The id of a client (`#clients.idOf(client)`): the same id for the same client, a new one for a new client.
    pub fn client_id(&self, client: &SharedClient) -> String {
        lock(&self.clients).id_of(client)
    }

    /// The client of the id that an engine reply names.
    pub fn client_of_id(&self, id: &str) -> Option<SharedClient> {
        lock(&self.clients).get(id)
    }

    /// `#requestContext(ctx)`, after the ended-request check of `handle`.
    fn take_context(
        &self,
        scope: &'static str,
        ctx: Option<&str>,
        serial: bool,
        name: &str,
    ) -> Result<RequestContext, String> {
        let mut contexts = lock(&self.contexts);
        let scope_contexts = contexts.entry(scope).or_default();
        if let Some(ctx) = ctx
            && scope_contexts.ended.contains(ctx)
        {
            return Err(format!("The engine request {ctx} has ended, so the app refuses its late port call {name}."));
        }
        if serial
            && let Some(implicit) = scope_contexts.implicit.clone()
            && Some(implicit.as_str()) != ctx
        {
            scope_contexts.open.remove(&implicit);
            scope_contexts.implicit = None;
        }
        if let Some(ctx) = ctx
            && let Some(known) = scope_contexts.open.get(ctx)
        {
            return Ok(known.clone());
        }
        let context = RequestContext::default();
        if serial && let Some(ctx) = ctx {
            scope_contexts.open.insert(ctx.to_string(), context.clone());
            scope_contexts.implicit = Some(ctx.to_string());
        }
        Ok(context)
    }

    /// Keeps what a handler changed in the context (its client, its pinned snapshots) for the rest of the request.
    fn store_context(&self, scope: &'static str, ctx: Option<&str>, context: RequestContext) {
        let Some(ctx) = ctx else { return };
        let mut contexts = lock(&self.contexts);
        if let Some(known) = contexts.entry(scope).or_default().open.get_mut(ctx) {
            *known = context;
        }
    }

    /// `handle(call)` for an answer that does not wait: a port whose answer waits fails, because only
    /// [`AgentPorts::handle_async`] may wait for it.
    pub fn handle(&self, call: &HostCall) -> PortResult {
        let _serving = Serving::start(&self.serving, call.scope);
        match self.begin(call) {
            Begun::Done(result) => result,
            Begun::Waiting(_) => Err(format!("The port {} waits for its answer, so it cannot be answered at once.", call.name)),
        }
    }

    /// `handle(call)`: the answer, also of a port that waits (on the agent thread).
    pub async fn handle_async(&self, call: &HostCall) -> PortResult {
        let _serving = Serving::start(&self.serving, call.scope);
        match self.begin(call) {
            Begun::Done(result) => result,
            Begun::Waiting(waiting) => {
                let result = ANSWERING.scope(call.scope, waiting.future).await;
                self.finish((call.scope, call.ctx.as_deref()), waiting.snapshots, result)
            }
        }
    }

    /// The answer to a call that the engine does not wait for ([`NativeHost::call_forked`]): it does not count as served,
    /// and its request may have ended.
    pub async fn handle_forked(&self, call: &HostCall) -> PortResult {
        match self.begin(call) {
            Begun::Done(result) => result,
            Begun::Waiting(waiting) => waiting.future.await,
        }
    }

    /// The end of an answer: a client in it becomes the client of the request, and its snapshots the bases of the next
    /// merge (`encode`).
    fn finish(&self, from: Request<'_>, snapshots: bool, result: PortResult) -> PortResult {
        let Ok(value) = &result else { return result };
        if let Some(client) = self.last_client(value)
            && let Some(ctx) = from.1
            && let Some(known) = lock(&self.contexts).entry(from.0).or_default().open.get_mut(ctx)
        {
            known.client = Some(client);
        }
        if snapshots {
            self.keep_bases(from, value);
        }
        result
    }

    /// The last client of an answer, in the order `encode` meets them.
    fn last_client(&self, value: &Value) -> Option<SharedClient> {
        match value {
            Value::Array(items) => items.iter().filter_map(|item| self.last_client(item)).last(),
            Value::Object(record) => match client_id(value) {
                Some(id) => lock(&self.clients).get(id),
                None => record.values().filter_map(|item| self.last_client(item)).last(),
            },
            _ => None,
        }
    }

    /// The first part of `handle`: the checks, the decoded arguments, and the handler's answer or its future.
    fn begin(&self, call: &HostCall) -> Begun {
        let (handler, serial, copies, snapshots) = {
            let scopes = self.scopes.read().unwrap_or_else(PoisonError::into_inner);
            let scope = scopes.get(call.scope);
            (
                scope.and_then(|known| known.handlers.get(&call.name).cloned()),
                scope.is_some_and(|known| known.serial),
                scope.is_some_and(|known| known.copies.contains(&call.name)),
                scope.and_then(|known| known.live.clone()),
            )
        };
        let mut context = match self.take_context(call.scope, call.ctx.as_deref(), serial, &call.name) {
            Ok(context) => context,
            Err(message) => return Begun::Done(Err(message)),
        };
        let mut args = call.args.clone();
        let mut live = Vec::with_capacity(args.len());
        for arg in &mut args {
            match self.decode((call.scope, call.ctx.as_deref()), snapshots.as_deref(), &mut context, copies, arg) {
                Ok(target) => live.push(target),
                Err(message) => {
                    self.store_context(call.scope, call.ctx.as_deref(), context);
                    return Begun::Done(Err(message));
                }
            }
        }
        let Some(handler) = handler else {
            self.store_context(call.scope, call.ctx.as_deref(), context);
            return Begun::Done(Err(no_port(&call.name)));
        };
        let mut request = PortRequest {
            scope: call.scope,
            ctx: call.ctx.as_deref(),
            name: &call.name,
            args: &args,
            context,
            live,
            snapshots: snapshots.clone(),
            ports: self,
        };
        let answer = handler(&mut request);
        let context = request.context;
        self.store_context(call.scope, call.ctx.as_deref(), context);
        match answer {
            Answer::Now(result) => {
                Begun::Done(self.finish((call.scope, call.ctx.as_deref()), snapshots.is_some(), result))
            }
            Answer::Later(future) => Begun::Waiting(Waiting { future, snapshots: snapshots.is_some() }),
        }
    }
}

/// The first part of a port call.
enum Begun {
    Done(PortResult),
    Waiting(Waiting),
}

/// A handler's future, and whether its scope keeps snapshot bases.
struct Waiting {
    future: PortFuture,
    snapshots: bool,
}

/// `context.live(snapshot)`: the live snapshot that the request already resolved for that key (or for the key of the
/// snapshot found), else the one that `liveSnapshot` finds; both keys stay pinned for the rest of the request.
fn live_for(
    live: &dyn LiveSnapshots,
    context: &mut RequestContext,
    agent_id: &str,
    thread_id: Option<&str>,
) -> Result<(Target, Value), String> {
    let key = snapshot_key(agent_id, thread_id);
    if let Some(target) = context.pinned.get(&key).cloned()
        && let Some(value) = live.current(&target)
    {
        return Ok((target, value));
    }
    let (found_target, found) = live.resolve(agent_id, thread_id)?;
    let found_key = is_snapshot_json(&found).then(|| snapshot_key_of(&found));
    let pinned = found_key.as_ref().and_then(|found_key| context.pinned.get(found_key).cloned());
    let (target, value) = match pinned.and_then(|target| live.current(&target).map(|value| (target, value))) {
        Some(kept) => kept,
        None => (found_target, found),
    };
    context.pinned.insert(key, target.clone());
    if let Some(found_key) = found_key {
        context.pinned.insert(found_key, target.clone());
    }
    Ok((target, value))
}

/// The text of a port that the app does not have (`Bad port name` for a name with no path).
fn no_port(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((path, method)) if !path.is_empty() && !method.is_empty() => format!("The app has no port {name}."),
        _ => format!("Bad port name {name}."),
    }
}

/// Logs an engine port that the app does not answer (a gap of the port to Rust).
pub fn log_missing_port(call: &HostCall, answer: &PortResult) {
    // A trace of every engine port call for tests and QA runs (`CODEBOT_PORT_TRACE=1`).
    if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
        match answer {
            Ok(_) => eprintln!("port {} {}: ok", call.scope, call.name),
            Err(message) => eprintln!("port {} {}: error {message}", call.scope, call.name),
        }
    }
    if let Err(message) = answer
        && message.starts_with("The app has no port ")
    {
        tracing::error!(scope = call.scope, name = %call.name, "The Tauri app has no answer for an engine port.");
    }
}

impl NativeHost for AgentPorts {
    fn call(&self, call: &HostCall) -> Result<Value, String> {
        let answer = self.handle(call);
        log_missing_port(call, &answer);
        answer
    }

    fn request_ended(&self, scope: &'static str, ctx: &str) {
        AgentPorts::request_ended(self, scope, ctx);
    }

    fn notify(&self, event: &'static str, payload: &Value) -> bool {
        let handler = self.events.read().unwrap_or_else(PoisonError::into_inner).get(event).cloned();
        if std::env::var_os("CODEBOT_PORT_TRACE").is_some() {
            eprintln!("engine event {event}: {}", if handler.is_some() { "taken" } else { "not taken" });
        }
        match handler {
            Some(handler) => handler(payload),
            None => tracing::warn!(event, "No part of the agent host takes this engine event."),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_runtime::agent_client::{Capabilities, ClientError, ClientEvent, RequestId, RpcError};

    struct FakeClient(Capabilities);
    impl AgentClient for FakeClient {
        fn capabilities(&self) -> &Capabilities {
            &self.0
        }
        fn running(&self) -> bool {
            true
        }
        fn start(&mut self) {}
        fn stop(&mut self) -> Result<(), ClientError> {
            Ok(())
        }
        fn request(&mut self, method: &str, _params: Value, _timeout_ms: Option<u64>) -> Result<Value, ClientError> {
            Ok(json!({ "method": method }))
        }
        fn notify(&mut self, _method: &str, _params: Option<Value>) {}
        fn respond(&mut self, _id: &RequestId, _result: Value) {}
        fn respond_error(&mut self, _id: &RequestId, _error: RpcError) {}
        fn next_event(&mut self) -> Option<ClientEvent> {
            None
        }
    }

    fn client() -> SharedClient {
        Arc::new(Mutex::new(Box::new(FakeClient(Capabilities::default()))))
    }

    fn call(scope: &'static str, ctx: Option<&str>, name: &str, args: Vec<Value>) -> HostCall {
        HostCall::new(scope, ctx, name, args)
    }

    #[test]
    fn answers_registered_ports_and_refuses_unknown_ones_with_the_app_text() {
        let ports = AgentPorts::new();
        ports.answer("turns", "store.get", |request| Ok(json!({ "id": request.str_arg(0)? })));
        assert_eq!(ports.handle(&call("turns", None, "store.get", vec![json!("a1")])), Ok(json!({ "id": "a1" })));
        assert_eq!(ports.handle(&call("turns", None, "store.nope", vec![])), Err("The app has no port store.nope.".into()));
        assert_eq!(ports.handle(&call("turns", None, "nodot", vec![])), Err("Bad port name nodot.".into()));
        assert_eq!(
            ports.handle(&call("drain", None, "store.get", vec![json!("a1")])),
            Err("The app has no port store.get.".into()),
            "each scope has its own table"
        );
        assert_eq!(ports.answered("turns"), ["store.get"]);
    }

    #[test]
    fn passes_clients_by_id_both_ways_and_sends_client_ports_to_the_requests_client() {
        let ports = AgentPorts::new();
        let first = client();
        let second = client();
        assert_eq!(
            ports.encode_client(&first, "codex", true),
            json!({ "$client": "c1", "provider": "codex", "readsHistory": true })
        );
        assert_eq!(ports.encode_client(&first, "codex", true)["$client"], "c1");
        assert_eq!(ports.encode_client(&second, "claude", false)["$client"], "c2");
        let back = ports.decode_client(&json!({ "$client": "c1" })).unwrap().unwrap();
        assert!(Arc::ptr_eq(&back, &first));
        assert!(ports.decode_client(&json!({ "$client": "c1", "other": 1 })).unwrap().is_none());
        ports.answer("turns", "client.request", |request| {
            let client = request.client()?;
            let mut client = lock(&client);
            client.request(request.str_arg(0)?, Value::Null, None).map_err(|error| format!("{error:?}"))
        });
        ports.open("turns", "n1", Some(second.clone()));
        assert_eq!(
            ports.handle(&call("turns", Some("n1"), "client.request", vec![json!("turn/start")])),
            Ok(json!({ "method": "turn/start" }))
        );
        assert_eq!(
            ports.handle(&call("turns", Some("n2"), "client.request", vec![json!("x")])),
            Err("No client for client.request.".into())
        );
        drop(back);
        drop(first);
        assert_eq!(
            ports.decode_client(&json!({ "$client": "c1" })).map(|found| found.is_some()),
            Err("The client c1 is gone.".into())
        );
    }

    #[test]
    fn the_describer_adds_turn_context_and_methods_and_decoding_accepts_them() {
        let ports = AgentPorts::new();
        let described = client();
        let plain = client();
        let known = described.clone();
        ports.set_client_describer(Arc::new(move |client| {
            Arc::ptr_eq(client, &known).then(|| json!({ "turnContext": true, "methods": ["releaseThread"], "other": 1 }))
        }));
        let value = ports.encode_client(&described, "codex", true);
        assert_eq!(
            value,
            json!({ "$client": "c1", "provider": "codex", "readsHistory": true, "turnContext": true, "methods": ["releaseThread"] })
        );
        assert_eq!(ports.encode_client(&plain, "claude", false), json!({ "$client": "c2", "provider": "claude", "readsHistory": false }));
        let back = ports.decode_client(&value).unwrap().unwrap();
        assert!(Arc::ptr_eq(&back, &described));
    }

    #[test]
    fn a_handler_that_answers_a_client_makes_it_the_requests_client() {
        let ports = AgentPorts::new();
        let kept = client();
        let answer = kept.clone();
        ports.answer("turns", "providers.clientForAgent", move |request| Ok(request.encode_client(&answer, "codex", true)));
        ports.answer("turns", "client.running", |request| Ok(json!(lock(&*request.client()?).running())));
        ports.open("turns", "r1", None);
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "providers.clientForAgent", vec![json!({ "id": "a" })])),
            Ok(json!({ "$client": "c1", "provider": "codex", "readsHistory": true }))
        );
        assert_eq!(ports.handle(&call("turns", Some("r1"), "client.running", vec![])), Ok(json!(true)));
        drop(kept);
    }

    #[test]
    fn refuses_every_late_port_call_of_an_ended_engine_request_and_serves_others() {
        let ports = AgentPorts::new();
        ports.answer("turns", "x.y", |_| Ok(json!(1)));
        ports.open("turns", "r1", None);
        assert_eq!(ports.handle(&call("turns", Some("r1"), "x.y", vec![])), Ok(json!(1)));
        ports.close("turns", "r1");
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "x.y", vec![])),
            Err("The engine request r1 has ended, so the app refuses its late port call x.y.".into())
        );
        assert_eq!(ports.handle(&call("turns", Some("r2"), "x.y", vec![])), Ok(json!(1)));
        assert_eq!(ports.handle(&call("turns", None, "x.y", vec![])), Ok(json!(1)));
    }

    #[test]
    fn serial_requests_keep_one_context_until_a_call_of_another_request_comes() {
        let ports = AgentPorts::new();
        ports.set_serial("turns");
        let kept = client();
        let answer = kept.clone();
        ports.answer("turns", "providers.clientForAgent", move |request| Ok(request.encode_client(&answer, "codex", false)));
        ports.answer("turns", "client.running", |request| Ok(json!(lock(&*request.client()?).running())));
        ports.handle(&call("turns", Some("t1"), "providers.clientForAgent", vec![])).unwrap();
        assert_eq!(ports.handle(&call("turns", Some("t1"), "client.running", vec![])), Ok(json!(true)));
        assert_eq!(
            ports.handle(&call("turns", Some("t2"), "client.running", vec![])),
            Err("No client for client.running.".into())
        );
        assert_eq!(
            ports.handle(&call("turns", Some("t1"), "client.running", vec![])),
            Err("No client for client.running.".into()),
            "the context of t1 ended when t2 came"
        );
        drop(kept);
    }

    #[test]
    fn errors_cross_as_error_values() {
        assert_eq!(error_text(&encode_error("boom")), Some("boom"));
        assert_eq!(error_text(&json!({ "$error": "boom", "x": 1 })), None);
    }

    /// Live snapshots in a list: one per target.
    #[derive(Default)]
    struct FakeLive(Mutex<Vec<(Target, Value)>>);

    impl FakeLive {
        fn put(&self, target: Target, value: Value) {
            let mut known = lock(&self.0);
            known.retain(|(at, _)| at != &target);
            known.push((target, value));
        }
    }

    impl LiveSnapshots for FakeLive {
        fn resolve(&self, agent_id: &str, thread_id: Option<&str>) -> Result<(Target, Value), String> {
            if agent_id == "bad" {
                return Err("Execution thread belongs to another agent.".into());
            }
            let target = match thread_id {
                Some(thread) if thread.starts_with("x") => Target::Execution(thread.to_string()),
                _ => Target::Agent(agent_id.to_string()),
            };
            self.current(&target).map(|value| (target, value)).ok_or_else(|| "none".to_string())
        }
        fn current(&self, target: &Target) -> Option<Value> {
            lock(&self.0).iter().find(|(at, _)| at == target).map(|(_, value)| value.clone())
        }
        fn edit(&self, target: &Target, edit: &mut dyn FnMut(&mut Map<String, Value>)) -> Option<Value> {
            let mut known = lock(&self.0);
            let (_, value) = known.iter_mut().find(|(at, _)| at == target)?;
            edit(value.as_object_mut()?);
            Some(value.clone())
        }
        fn is_over(&self, turn_id: &str) -> bool {
            turn_id == "over"
        }
    }

    fn snapshot(messages: Value) -> Value {
        json!({ "agentId": "a", "threadId": "t", "activeTurnId": "u1", "revision": 1, "messages": messages })
    }

    #[test]
    fn snapshot_arguments_carry_only_the_engines_changes_into_the_live_snapshot() {
        let ports = AgentPorts::new();
        let live = Arc::new(FakeLive::default());
        live.put(Target::Agent("a".into()), snapshot(json!([{ "id": "m1", "text": "x" }])));
        ports.set_live_snapshots("turns", live.clone());
        ports.take_copies("turns", &["conversation.emitConversation"]);
        ports.answer("turns", "conversation.ensureSnapshot", |request| {
            let agent = request.str_arg(0)?.to_string();
            Ok(request.live_snapshot(&agent, Some("t"))?.map(|(_, value)| value).unwrap_or(Value::Null))
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        ports.answer("turns", "conversation.setSnapshot", move |request| {
            lock(&sink).push((request.arg(1).clone(), request.live_target(1).cloned()));
            Ok(Value::Null)
        });
        let sink = seen.clone();
        ports.answer("turns", "conversation.emitConversation", move |request| {
            lock(&sink).push((request.arg(0).clone(), request.live_target(0).cloned()));
            Ok(Value::Null)
        });
        ports.open("turns", "r1", None);
        let base = ports.handle(&call("turns", Some("r1"), "conversation.ensureSnapshot", vec![json!("a")])).unwrap();
        assert_eq!(base, snapshot(json!([{ "id": "m1", "text": "x" }])));
        live.put(Target::Agent("a".into()), snapshot(json!([{ "id": "m1", "text": "x" }, { "id": "m2", "text": "app" }])));
        let copy = snapshot(json!([{ "id": "m1", "text": "engine" }]));
        ports.handle(&call("turns", Some("r1"), "conversation.setSnapshot", vec![json!("a"), copy.clone()])).unwrap();
        let after = snapshot(json!([{ "id": "m1", "text": "engine" }, { "id": "m2", "text": "app" }]));
        assert_eq!(live.current(&Target::Agent("a".into())), Some(after.clone()), "the app's message stays");
        assert_eq!(lock(&seen)[0], (after.clone(), Some(Target::Agent("a".into()))), "the port gets the live snapshot");
        let sent = snapshot(json!([]));
        ports.handle(&call("turns", Some("r1"), "conversation.emitConversation", vec![sent.clone()])).unwrap();
        assert_eq!(lock(&seen)[1], (sent, None), "a port that takes copies gets the argument as sent");
        assert_eq!(live.current(&Target::Agent("a".into())), Some(after));
        let listed = json!([snapshot(json!([{ "id": "m1", "text": "list" }])), 1]);
        ports.answer("turns", "x.list", |request| Ok(request.arg(0).clone()));
        let answer = ports.handle(&call("turns", Some("r1"), "x.list", vec![listed])).unwrap();
        assert_eq!(answer[0]["messages"], json!([{ "id": "m1", "text": "list" }, { "id": "m2", "text": "app" }]));
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "x.list", vec![json!({ "agentId": "bad", "revision": 1, "messages": [] })])),
            Err("Execution thread belongs to another agent.".into())
        );
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "x.list", vec![json!([{ "$client": "c9" }])])),
            Err("The client c9 is gone.".into())
        );
        ports.answer("tools", "x.same", |request| Ok(request.arg(0).clone()));
        let other = snapshot(json!([]));
        assert_eq!(ports.handle(&call("tools", None, "x.same", vec![other.clone()])), Ok(other), "no live snapshots in tools");
    }

    #[tokio::test]
    async fn a_read_of_the_host_does_not_change_what_a_waiting_engine_writes() {
        let ports = AgentPorts::new();
        let live = Arc::new(FakeLive::default());
        let target = Target::Agent("a".into());
        let mut chat = snapshot(json!([{ "id": "m1" }]));
        live.put(target.clone(), chat.clone());
        ports.set_live_snapshots("drain", live.clone());
        ports.answer("drain", "conversation.ensureSnapshot", |request| {
            Ok(request.live_snapshot("a", Some("t"))?.map(|(_, value)| value).unwrap_or(Value::Null))
        });
        ports.answer("drain", "conversation.setSnapshot", |_| Ok(Value::Null));
        let read = |ctx| call("drain", ctx, "conversation.ensureSnapshot", vec![]);
        let write = |ctx, copy| call("drain", ctx, "conversation.setSnapshot", vec![copy]);
        let mut copy = ports.handle_async(&read(Some("lane-1"))).await.unwrap();
        chat["messages"] = json!([{ "id": "m1" }, { "id": "plan" }]);
        live.put(target.clone(), chat.clone());
        assert_eq!(ports.handle(&read(None)), Ok(chat.clone()), "the host sees the plan");
        copy["activeTurnId"] = json!("u2");
        ports.handle_async(&write(Some("lane-1"), copy)).await.unwrap();
        chat["activeTurnId"] = json!("u2");
        assert_eq!(live.current(&target), Some(chat), "the plan stays");
    }

    #[test]
    fn an_engine_does_not_make_a_turn_that_is_over_the_active_one() {
        let ports = AgentPorts::new();
        let live = Arc::new(FakeLive::default());
        let target = Target::Agent("a".into());
        let mut chat = snapshot(json!([{ "id": "m1" }]));
        chat["activeTurnId"] = Value::Null;
        live.put(target.clone(), chat.clone());
        ports.set_live_snapshots("drain", live.clone());
        ports.answer("drain", "x.put", |request| Ok(request.arg(0).clone()));
        for (turn, active) in [("over", Value::Null), ("u2", json!("u2")), ("over", Value::Null)] {
            let mut copy = chat.clone();
            copy["activeTurnId"] = json!(turn);
            copy["messages"] = json!([{ "id": "m1", "text": turn }]);
            chat["activeTurnId"] = active;
            chat["messages"] = copy["messages"].clone();
            assert_eq!(ports.handle(&call("drain", None, "x.put", vec![copy])), Ok(chat.clone()));
            assert_eq!(live.current(&target), Some(chat.clone()));
        }
    }

    #[test]
    fn each_engine_request_writes_only_its_own_changes_until_it_ends() {
        let ports = AgentPorts::new();
        let live = Arc::new(FakeLive::default());
        let target = Target::Agent("a".into());
        live.put(target.clone(), snapshot(json!([{ "id": "m1" }])));
        ports.set_live_snapshots("drain", live.clone());
        ports.answer("drain", "conversation.ensureSnapshot", |request| {
            Ok(request.live_snapshot("a", Some("t"))?.map(|(_, value)| value).unwrap_or(Value::Null))
        });
        ports.answer("drain", "conversation.setSnapshot", |_| Ok(Value::Null));
        let read = |ctx| ports.handle(&call("drain", Some(ctx), "conversation.ensureSnapshot", vec![])).unwrap();
        let write = |ctx, copy| ports.handle(&call("drain", Some(ctx), "conversation.setSnapshot", vec![copy])).unwrap();
        let (first, mut second) = (read("lane-1"), read("lane-2"));
        second["messages"] = json!([{ "id": "m1" }, { "id": "m2" }]);
        write("lane-2", second);
        let mut both = first.clone();
        both["messages"] = json!([{ "id": "m1" }, { "id": "m3" }]);
        write("lane-1", both);
        let ids = |live: &FakeLive| {
            let chat = live.current(&target).unwrap();
            chat["messages"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        let mut have = ids(&live);
        have.sort();
        assert_eq!(have, ["m1", "m2", "m3"]);
        ports.request_ended("drain", "lane-1");
        write("lane-1", first);
        assert_eq!(ids(&live).len(), 3, "a request that ended removes nothing any more");
        ports.request_ended("drain", "lane-2");
        ports.request_ended("drain", "lane-1");
        assert!(lock(&ports.bases).is_empty());
    }

    #[test]
    fn a_request_keeps_its_pinned_snapshot_and_a_copy_with_no_base_adds_to_the_live_one() {
        let ports = AgentPorts::new();
        let live = Arc::new(FakeLive::default());
        live.put(Target::Agent("a".into()), snapshot(json!([{ "id": "m1" }])));
        live.put(Target::Execution("x1".into()), json!({ "agentId": "a", "threadId": "x1", "revision": 1, "messages": [] }));
        ports.set_live_snapshots("turns", live.clone());
        ports.answer("turns", "conversation.$currentSnapshot", |request| {
            let agent = request.str_arg(0)?.to_string();
            let thread = request.arg(1).as_str().map(str::to_string);
            let found = request.live_snapshot(&agent, thread.as_deref())?;
            Ok(found.map(|(target, _)| json!(format!("{target:?}"))).unwrap_or(Value::Null))
        });
        ports.open("turns", "r1", None);
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "conversation.$currentSnapshot", vec![json!("a"), json!("t")])),
            Ok(json!("Agent(\"a\")"))
        );
        assert_eq!(
            ports.handle(&call("turns", Some("r1"), "conversation.$currentSnapshot", vec![json!("a"), json!("x1")])),
            Ok(json!("Execution(\"x1\")"))
        );
        ports.answer("turns", "x.put", |_| Ok(Value::Null));
        let copy = json!({ "agentId": "a", "threadId": "x1", "revision": 2, "messages": [{ "id": "n" }] });
        ports.handle(&call("turns", Some("r1"), "x.put", vec![copy.clone()])).unwrap();
        assert_eq!(live.current(&Target::Execution("x1".into())), Some(copy));
    }

    #[tokio::test]
    async fn an_answer_that_waits_runs_as_a_future_and_its_client_becomes_the_requests_client() {
        let ports = AgentPorts::new();
        let kept = client();
        let answer = kept.clone();
        let (open, gate) = tokio::sync::oneshot::channel::<()>();
        let gate = Mutex::new(Some(gate));
        ports.answer_async("turns", "providers.ensureProvider", move |request| {
            let encoded = request.ports().encode_client(&answer, "codex", true);
            let provider = request.str_arg(0).map(str::to_string);
            let gate = lock(&gate).take();
            Answer::Later(Box::pin(async move {
                if let Some(gate) = gate {
                    let _ = gate.await;
                }
                Ok(json!({ "provider": provider?, "client": [1, encoded] }))
            }))
        });
        ports.answer("turns", "client.running", |request| Ok(json!(lock(&*request.client()?).running())));
        ports.open("turns", "r1", None);
        let call = call("turns", Some("r1"), "providers.ensureProvider", vec![json!("codex")]);
        assert_eq!(
            ports.handle(&call),
            Err("The port providers.ensureProvider waits for its answer, so it cannot be answered at once.".into())
        );
        let _ = open.send(()); // the first, refused call already dropped the waiting side
        let ports_for_call = Arc::clone(&ports);
        let answer = ports_for_call.handle_async(&call).await.unwrap();
        assert_eq!(answer["provider"], "codex");
        assert_eq!(answer["client"][1]["$client"], "c1");
        assert_eq!(ports.handle(&HostCall::new("turns", Some("r1"), "client.running", vec![])), Ok(json!(true)));
        drop(kept);
    }

    #[test]
    fn engine_events_go_to_their_handler() {
        let ports = AgentPorts::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        ports.on_event("runtime:turns.changed", move |payload| lock(&sink).push(payload.clone()));
        assert!(ports.notify("runtime:turns.changed", &json!({ "cause": "timer" })));
        assert!(ports.notify("runtime:unknown", &json!(1)));
        assert_eq!(*lock(&seen), vec![json!({ "cause": "timer" })]);
    }
}
