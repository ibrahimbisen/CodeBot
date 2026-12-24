use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use codebot_db::messaging_memory::MessagingMemoryStore;
use codebot_runtime::js_text::{js_trim, utf16_head};
use codebot_runtime::quiet_runs::{is_narration_item_id, shows_narration};
use codebot_runtime::thread_lifecycle::provider::descriptor;
use serde_json::{Value, json};

use crate::contracts::AGENT_PROVIDERS;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::store::{MESSAGING_LANE, MailboxStore};
use crate::ports::{Answer, PortRequest};
use crate::threads::deps;

mod prompt;

const ACTIVITY_EVENT: &str = "messaging-activity";
const AGENT_QUEUE_LIMIT: usize = 20;
const AUTHOR_QUEUE_LIMIT: usize = 2;
const CONTEXT_TIME_LIMIT: Duration = Duration::from_secs(5);
const FINISHED_TURNS: usize = 256;
const LINK_LIST_LIMIT: u32 = 200;
const NO_ANSWER_NOTICE_ITEM_TYPE: &str = "no-answer-notice";
const STOPPED: &str = "The agent service has stopped.";
const TITLE_CHARACTERS: usize = 256;

#[derive(Clone, Default)]
struct Turn {
    delivery_ids: Vec<String>,
    origin: Option<Value>,
    follow_up: bool,
    teammate_request: bool,
}

#[derive(Default)]
struct Progress {
    id: String,
    texts: HashSet<String>,
}

struct Guided {
    session_id: String,
    facts: String,
}

struct Prepared {
    link_id: String,
    facts: String,
    delta: Option<(String, String)>,
}

#[derive(Default)]
struct State {
    linked: Option<HashSet<String>>,
    turns: HashMap<String, Turn>,
    last_origins: HashMap<String, Value>,
    stops_before_start: HashSet<String>,
    finished: VecDeque<String>,
    progress: HashMap<String, Progress>,
    guided: HashMap<String, Guided>,
    prepared: HashMap<String, Prepared>,
}

#[derive(Default)]
pub struct MessagingThreads {
    state: Mutex<State>,
    admissions: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl MessagingThreads {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn admission(&self, agent_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut admissions = self.admissions.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(admissions.entry(agent_id.to_owned()).or_default())
    }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn call(host: &AgentHost, op: &str, input: &Value) -> AgentResult<Value> {
    host.with_db(|db| codebot_db::messaging::call(db, op, input))?.map_err(|error| AgentError::new(error.to_string()))
}

fn query(host: &AgentHost, statement: &str, args: Value) -> AgentResult<Value> {
    call(host, "q", &json!({ "op": statement, "args": args }))
}

fn decoded(row: &Value) -> AgentResult<Option<Value>> {
    crate::tools::host_env::decode_link(row).map_err(AgentError::new)
}

fn link(host: &AgentHost, link_id: &str) -> AgentResult<Option<Value>> {
    decoded(&query(host, "link", json!([link_id]))?)
}

fn link_for_thread(host: &AgentHost, thread_id: &str) -> AgentResult<Option<Value>> {
    decoded(&query(host, "linkForThread", json!([thread_id]))?)
}

fn touch(host: &AgentHost, link_id: &str, cursor: Option<&str>) -> AgentResult<()> {
    let now = codebot_db::schema::now_iso();
    match cursor {
        Some(cursor) => query(host, "touchCursor", json!([now, cursor, link_id])),
        None => query(host, "touch", json!([now, link_id])),
    }
    .map(drop)
}

fn own_chat(host: &AgentHost, thread_id: &str) -> bool {
    host.store().is_ok_and(|store| store.owns_thread(thread_id))
}

fn linked(host: &AgentHost, thread_id: &str) -> bool {
    if let Some(linked) = &host.messaging_threads().lock().linked {
        return linked.contains(thread_id);
    }
    let rows = match query(host, "executionThreads", json!([])) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(error = %error.message, "The chat app conversations could not be read.");
            return false;
        }
    };
    let threads: HashSet<String> =
        rows.as_array().into_iter().flatten().map(|row| field(row, "thread_id").to_owned()).collect();
    let found = threads.contains(thread_id);
    host.messaging_threads().lock().linked.get_or_insert_with(HashSet::new).extend(threads);
    found
}

fn takes(host: &AgentHost, thread_id: &str) -> bool {
    linked(host, thread_id) && !own_chat(host, thread_id)
}

fn ensure_link(host: &AgentHost, input: &Value) -> AgentResult<Value> {
    let place = json!([input["connectionId"], input["platformChannelId"], input["threadKey"]]);
    if let Some(link) = decoded(&query(host, "linkByKey", place)?)? {
        return Ok(link);
    }
    let link_id = format!("messaging-link-{}", crate::files::random_uuid());
    let thread_id = format!("codebot-thread-{}", crate::files::random_uuid());
    let created = json!({
        "commandId": format!("messaging-thread:{link_id}"),
        "linkId": link_id,
        "threadId": thread_id,
        "connectionId": input["connectionId"],
        "agentId": input["agentId"],
        "platformChannelId": input["platformChannelId"],
        "threadKey": input["threadKey"],
        "isDirect": input["isDirect"],
        "title": utf16_head(field(input, "title"), TITLE_CHARACTERS),
    });
    call(host, "ensureLink", &created)?;
    if let Some(linked) = &mut host.messaging_threads().lock().linked {
        linked.insert(thread_id);
    }
    link(host, &link_id)?.ok_or_else(|| AgentError::new("The messaging thread was not stored."))
}

pub(crate) fn in_lane(host: &AgentHost, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    if !takes(host, thread_id) {
        return Ok(false);
    }
    let Some(link) = link_for_thread(host, thread_id)? else { return Ok(false) };
    Ok(host.mailbox().with(|mailbox| mailbox.in_messaging_lane(agent_id, field(&link, "linkId"))))
}

pub(crate) fn use_lane(host: &Arc<AgentHost>) -> AgentResult<()> {
    let store = host.store()?;
    let mut own_chats = HashSet::new();
    for agent in store.list() {
        if let Some(thread) = agent.get("threadId").and_then(Value::as_str)
            && let Some(link) = link_for_thread(host, thread)?
        {
            own_chats.insert(field(&link, "linkId").to_owned());
        }
    }
    host.mailbox().with(|mailbox| {
        mailbox.use_messaging_lane(Arc::new(move |agent_id, link_id| {
            !own_chats.contains(link_id) && store.provider_of(agent_id).is_some_and(|provider| descriptor(&provider).concurrent_turns)
        }));
    });
    Ok(())
}

pub(crate) fn install(host: &Arc<AgentHost>) {
    host.intercept_events(event);
    host.compaction().on_compacted(Arc::new(|host, session_id| {
        host.messaging_threads().lock().guided.retain(|_, guided| guided.session_id != session_id);
    }));
}

pub(crate) fn register_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    let preparing = weak.clone();
    ports.answer_async("drain", "messaging.prepare", move |request| {
        let Some(host) = preparing.upgrade() else { return Answer::Now(Err(STOPPED.into())) };
        let delivery = request.arg(0)["delivery"].clone();
        Answer::Later(Box::pin(async move { prepare(&host, &delivery).await.map_err(|error| error.message) }))
    });
    let answer = |name: &str, work: fn(&Arc<AgentHost>, &PortRequest<'_>) -> Value| {
        let weak = weak.clone();
        ports.answer("drain", name, move |request| Ok(work(&weak.upgrade().ok_or(STOPPED)?, request)));
    };
    answer("messaging.delta", |host, request| {
        let state = host.messaging_threads().lock();
        let delta = state.prepared.get(id_of(request, 0)).and_then(|prepared| prepared.delta.as_ref());
        delta.map_or(Value::Null, |(session_id, text)| json!({ "sessionId": session_id, "text": text }))
    });
    answer("messaging.sendsDelta", |host, request| {
        let state = host.messaging_threads().lock();
        let delta = state.prepared.get(id_of(request, 0)).and_then(|prepared| prepared.delta.as_ref());
        json!(delta.is_some_and(|(session_id, _)| session_id == id_of(request, 1)))
    });
    answer("messaging.accepted", |host, request| {
        let mut state = host.messaging_threads().lock();
        if let Some(Prepared { link_id, facts, .. }) = state.prepared.remove(id_of(request, 0)) {
            state.guided.insert(link_id, Guided { session_id: id_of(request, 1).to_owned(), facts });
        }
        Value::Null
    });
    answer("messaging.deliveryFailed", |host, request| {
        settled(host, id_of(request, 0), "failed", request.arg(1).as_str());
        Value::Null
    });
    answer("messaging.deliverySettled", |host, request| {
        settled(host, id_of(request, 0), id_of(request, 1), None);
        Value::Null
    });
}

fn id_of<'a>(request: &'a PortRequest<'_>, index: usize) -> &'a str {
    request.arg(index).as_str().unwrap_or_default()
}

pub(crate) async fn answer(host: &Arc<AgentHost>, name: &str, input: &Value) -> AgentResult<Value> {
    crate::startup::start(host).await?;
    match name {
        "receive" => receive(host, &input["input"]).await,
        "stop" => stop(host, field(input, "linkId"), field(input, "authorId")).await.map(Value::Bool),
        "mention" => match crate::tools::messaging::app_messaging(host) {
            Some(app) => Ok(json!(app.mention(input["mention"].clone()).await)),
            None => Ok(json!("none")),
        },
        "received" => Ok(json!(deps::delivery_for_key(host, field(input, "key"))?.is_some())),
        "isPending" => is_pending(host, field(input, "linkId"), field(input, "platformMessageId")).map(Value::Bool),
        "runningOrigin" => running_origin(host, field(input, "linkId")),
        "teammateRequest" => teammate_request(host, field(input, "agentId"), field(input, "turnId")),
        "awaitsTeammate" => {
            let waits = host.mailbox().with(|mailbox| mailbox.pending_messaging_returns(field(input, "linkId")));
            Ok(json!(waits > 0))
        }
        "noteUndelivered" => note_undelivered(host, field(input, "linkId"), field(input, "text")).map(|()| Value::Null),
        _ => Err(AgentError::new(format!("Unknown messaging call {name}."))),
    }
}

async fn receive(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    if deps::delivery_for_key(host, field(input, "idempotencyKey"))?.is_some() {
        return Ok(json!({ "status": "duplicate" }));
    }
    let link = ensure_link(host, input)?;
    let admission = host.messaging_threads().admission(field(&link, "agentId"));
    let _admitted = admission.lock().await;
    admit(host, link, input).await
}

async fn admit(host: &Arc<AgentHost>, link: Value, input: &Value) -> AgentResult<Value> {
    let (agent_id, link_id) = (field(&link, "agentId"), field(&link, "linkId"));
    let links = query(host, "links", json!([agent_id, LINK_LIST_LIMIT]))?;
    let (pending, of_author) = host.mailbox().with(|mailbox| -> AgentResult<(usize, usize)> {
        let (mut pending, mut of_author) = (0, 0);
        for row in links.as_array().into_iter().flatten() {
            for context in mailbox.unresolved_messaging_deliveries(field(row, "link_id"))? {
                if context["delivery"]["sender"]["kind"] != "user" {
                    continue;
                }
                pending += 1;
                let origin = mailbox.messaging_origin(field(&context["delivery"], "id"));
                of_author += usize::from(origin.is_some_and(|origin| origin["authorId"] == input["origin"]["authorId"]));
            }
        }
        Ok((pending, of_author))
    })?;
    if pending >= AGENT_QUEUE_LIMIT || of_author >= AUTHOR_QUEUE_LIMIT {
        return Ok(json!({ "status": "busy", "link": link }));
    }
    let waiting = busy(host, agent_id, link_id)?;
    let mut origin = input["origin"].clone();
    origin["linkId"] = json!(link_id);
    let text = field(input, "text");
    let receipt = deps::enqueue(
        host,
        json!({
            "sender": { "kind": "user" },
            "messaging": origin,
            "recipientAgentIds": [agent_id],
            "text": if text.is_empty() { "(The message has no text.)" } else { text },
            "sourcePaths": input["sourcePaths"],
            "idempotencyKey": input["idempotencyKey"],
        }),
    )
    .await?;
    let Some(delivery_id) = receipt["deliveries"][0]["id"].as_str() else {
        return Err(AgentError::text("error.agent.queuedMessageCreateFailed"));
    };
    touch(host, link_id, None)?;
    host.schedule_drain(agent_id);
    Ok(json!({ "status": "queued", "link": link, "deliveryId": delivery_id, "waiting": waiting }))
}

fn busy(host: &Arc<AgentHost>, agent_id: &str, link_id: &str) -> AgentResult<bool> {
    let lane = host.mailbox().with(|mailbox| {
        mailbox.in_messaging_lane(agent_id, link_id).then(|| {
            mailbox.lane_active(agent_id, Some(MESSAGING_LANE)) || !mailbox.lane_queued_ids(agent_id, Some(MESSAGING_LANE)).is_empty()
        })
    });
    match lane {
        Some(true) => Ok(true),
        Some(false) => crate::engine_routes::drain::messaging_turn_active(host, agent_id),
        None => {
            let working = host
                .conversation()
                .with(host, |runtime| runtime.working_snapshot(agent_id).is_some())
                .map_err(AgentError::new)?;
            Ok(working || host.mailbox().with(|mailbox| mailbox.next_queued(agent_id, None))?.is_some())
        }
    }
}

async fn prepare(host: &Arc<AgentHost>, delivery: &Value) -> AgentResult<Value> {
    let delivery_id = field(delivery, "id");
    let Some(origin) = host.mailbox().with(|mailbox| mailbox.messaging_origin(delivery_id)) else { return Ok(Value::Null) };
    let Some(link) = link(host, field(&origin, "linkId"))? else { return Ok(Value::Null) };
    let (link_id, thread_id) = (field(&link, "linkId"), field(&link, "threadId"));
    if delivery["sender"]["kind"] == "agent" {
        return Ok(json!({ "threadId": thread_id, "text": delivery["text"] }));
    }
    let connection_id = field(&link, "connectionId");
    let connection = query(host, "connection", json!([connection_id]))?;
    let app = crate::tools::messaging::app_messaging(host);
    let context = match &app {
        Some(app) => match tokio::time::timeout(CONTEXT_TIME_LIMIT, app.prompt_context(link.clone(), origin.clone())).await {
            Ok(Ok(context)) => context,
            _ => Value::Null,
        },
        None => Value::Null,
    };
    if let Some(cursor) = context["cursor"].as_str().filter(|cursor| !cursor.is_empty()) {
        touch(host, link_id, Some(cursor))?;
    }
    let memories: Vec<(String, String)> = host
        .with_db(|db| MessagingMemoryStore::new(db).list(connection_id))?
        .map_err(|error| AgentError::new(error.to_string()))?
        .into_iter()
        .map(|memory| (memory.id, memory.text))
        .collect();
    let is_direct = link["isDirect"] == true;
    let platform = connection["platform"].as_str().unwrap_or("slack");
    let messages = context["messages"].as_array().map(Vec::as_slice).unwrap_or_default();
    let skipped: Vec<String> =
        context["skippedFiles"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    let input = prompt::Prompt {
        platform,
        workspace_name: context["workspaceName"].as_str().or_else(|| connection["workspace_name"].as_str()),
        is_direct,
        from_owner: platform == "whatsapp" && is_direct && origin["authorId"] == connection["workspace_id"],
        posts_as_owner: app.is_some_and(|app| app.posts_as_owner(connection_id, field(&link, "platformChannelId"))),
        place: context["place"].as_str().unwrap_or_else(|| field(&link, "title")),
        author_name: field(&origin, "authorName"),
        author_id: field(&origin, "authorId"),
        text: field(delivery, "text"),
        context: messages,
        reply_to: origin.get("replyTo").filter(|reply| !reply.is_null()),
        skipped_files: &skipped,
        memories: &memories,
    };
    let facts = json!(memories).to_string();
    let session = context_session(host, field(&link, "agentId"), thread_id);
    let mut state = host.messaging_threads().lock();
    let known = state.guided.get(link_id).filter(|guided| guided.facts == facts).map(|guided| guided.session_id.clone());
    let delta = known.filter(|known| session.as_ref() == Some(known)).map(|session| (session, prompt::text(&input, true)));
    state.prepared.retain(|_, prepared| prepared.link_id != link_id);
    state.prepared.insert(delivery_id.to_owned(), Prepared { link_id: link_id.to_owned(), facts, delta });
    Ok(json!({ "threadId": thread_id, "text": prompt::text(&input, false) }))
}

fn context_session(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> Option<String> {
    let agent = host.store().ok()?.get(agent_id)?;
    if !crate::delivery::reports_compactions(host, agent_id) {
        return None;
    }
    crate::compaction::active_session(host, thread_id, agent.get("provider")?.as_str()?)
}

fn publish(host: &AgentHost, activity: Value) {
    host.services().agent_events().publish(ACTIVITY_EVENT, &json!([activity]));
}

fn event(host: &Arc<AgentHost>, event: &Value) -> bool {
    let handled = match event["type"].as_str() {
        Some("conversation") => {
            let Some(thread_id) = event["snapshot"]["threadId"].as_str() else { return false };
            if !linked(host, thread_id) {
                return false;
            }
            report_progress(host, thread_id, &event["snapshot"]).map(|()| !own_chat(host, thread_id))
        }
        Some("conversation-delta" | "turn-progress") => Ok(takes(host, field(event, "threadId"))),
        Some("turn-started") => turn_started(host, event),
        Some("turn-completed") => turn_completed(host, event),
        _ => Ok(false),
    };
    handled.unwrap_or_else(|error| {
        tracing::warn!(error = %error.message, "An event of a chat app conversation could not be handled.");
        false
    })
}

fn turn_started(host: &Arc<AgentHost>, event: &Value) -> AgentResult<bool> {
    let thread_id = field(event, "threadId");
    if !linked(host, thread_id) {
        return Ok(false);
    }
    let Some(link) = link_for_thread(host, thread_id)? else { return Ok(false) };
    let own_chat = own_chat(host, thread_id);
    let (link_id, turn_id) = (field(&link, "linkId"), field(event, "turnId"));
    let mut turn = host.mailbox().with(|mailbox| -> AgentResult<Turn> {
        let active: Vec<Value> = mailbox
            .unresolved_messaging_deliveries(link_id)?
            .into_iter()
            .map(|mut context| context["delivery"].take())
            .filter(|delivery| delivery["status"] != "queued")
            .collect();
        Ok(Turn {
            origin: active.first().and_then(|delivery| mailbox.messaging_origin(field(delivery, "id"))),
            follow_up: active.first().is_some_and(|delivery| delivery["sender"]["kind"] == "agent"),
            teammate_request: !active.is_empty() && active.iter().all(|delivery| from_teammate(mailbox, delivery)),
            delivery_ids: active.iter().map(|delivery| field(delivery, "id").to_owned()).collect(),
        })
    })?;
    let stopped = {
        let mut state = host.messaging_threads().lock();
        if let Some(origin) = &turn.origin {
            state.last_origins.insert(link_id.to_owned(), origin.clone());
        } else if turn.delivery_ids.is_empty() && event["origin"] == "unknown" && !own_chat {
            turn.origin = state.last_origins.get(link_id).cloned();
            turn.follow_up = turn.origin.is_some();
        }
        state.turns.insert(turn_id.to_owned(), turn.clone());
        turn.delivery_ids.iter().filter(|id| state.stops_before_start.remove(*id)).count() > 0
    };
    publish(
        host,
        json!({
            "type": "started",
            "link": link,
            "turnId": turn_id,
            "origin": turn.origin,
            "followUp": turn.follow_up,
            "teammateRequest": turn.teammate_request,
        }),
    );
    if stopped {
        let (agent_id, turn_id, thread_id) = (field(&link, "agentId").to_owned(), turn_id.to_owned(), thread_id.to_owned());
        host.spawn(move |host| async move {
            if let Err(error) = crate::delivery::interrupt_execution(&host, &agent_id, &turn_id, Some(&thread_id)).await {
                tracing::warn!(error = %error.message, "A stopped chat app turn could not be ended.");
            }
        });
    }
    Ok(!own_chat)
}

fn turn_completed(host: &Arc<AgentHost>, event: &Value) -> AgentResult<bool> {
    let thread_id = field(event, "threadId");
    if !linked(host, thread_id) {
        return Ok(false);
    }
    let Some(link) = link_for_thread(host, thread_id)? else { return Ok(false) };
    let taken = !own_chat(host, thread_id);
    let (link_id, turn_id) = (field(&link, "linkId"), field(event, "turnId"));
    let turn = {
        let mut state = host.messaging_threads().lock();
        state.progress.remove(turn_id);
        state.turns.remove(turn_id).unwrap_or_default()
    };
    let deliveries: Vec<Value> = host.mailbox().with(|mailbox| {
        let contexts = turn.delivery_ids.iter().map(|id| mailbox.get_delivery(id));
        contexts.filter_map(Result::transpose).map(|context| context.map(|mut context| context["delivery"].take())).collect::<AgentResult<_>>()
    })?;
    touch(host, link_id, None)?;
    let waits_again = deliveries.len() == turn.delivery_ids.len() && deliveries.iter().all(|delivery| delivery["status"] == "queued");
    if event["status"] == "interrupted" && !deliveries.is_empty() && waits_again {
        return Ok(taken);
    }
    if turn.origin.is_some() {
        let finished = &mut host.messaging_threads().lock().finished;
        finished.push_back(turn_id.to_owned());
        if finished.len() > FINISHED_TURNS {
            finished.pop_front();
        }
    }
    let status = match event["status"].as_str() {
        Some(status @ ("completed" | "interrupted")) => status,
        _ => "failed",
    };
    let error = deliveries.iter().filter_map(|delivery| delivery["error"].as_str()).find(|error| !error.is_empty());
    let reason = error.filter(|_| status == "failed").and_then(chat_failure_reason);
    let (status, turn_id) = (status.to_owned(), turn_id.to_owned());
    host.spawn(move |host| async move {
        if let Err(error) = finish(&host, link, &turn_id, &status, turn, reason).await {
            tracing::warn!(error = %error.message, "The answer of a chat app turn could not be read.");
        }
    });
    Ok(taken)
}

async fn finish(
    host: &Arc<AgentHost>,
    link: Value,
    turn_id: &str,
    status: &str,
    turn: Turn,
    reason: Option<String>,
) -> AgentResult<()> {
    let messages = answers(host, field(&link, "agentId"), turn_id)?;
    let answer = messages.iter().rev().find(|message| crate::conversation::is_answer(message)).map(|message| message["text"].clone());
    let mut files = Vec::new();
    for attachment in messages.iter().filter_map(|message| message["attachments"].as_array()).flatten() {
        files.extend(deps::resolve_attachment(host, field(attachment, "id")).await?);
    }
    publish(
        host,
        json!({
            "type": "finished",
            "link": link,
            "turnId": turn_id,
            "status": status,
            "origin": turn.origin,
            "followUp": turn.follow_up,
            "teammateRequest": turn.teammate_request,
            "answer": answer,
            "files": files,
            "reason": reason,
        }),
    );
    Ok(())
}

fn answers(host: &AgentHost, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
    host.with_db(|db| codebot_db::conversation_queries::read_turn_assistant_messages(db.connection(), agent_id, turn_id))?
        .map_err(|error| AgentError::new(error.to_string()))
}

fn chat_failure_reason(error: &str) -> Option<String> {
    let known = if crate::engine_routes::user_errors::is_fixed_source_text(error) {
        crate::providers::source_match::matching_source_keys(error).iter().any(|key| key.starts_with("error."))
    } else {
        AGENT_PROVIDERS.iter().any(|provider| {
            let name = crate::texts::Param::Text(crate::providers::drivers::provider_name(provider));
            error == crate::texts::text_with("error.provider.signInExpired", &[("provider", name)])
        })
    };
    known.then(|| error.to_owned())
}

fn report_progress(host: &Arc<AgentHost>, thread_id: &str, snapshot: &Value) -> AgentResult<()> {
    let Some(turn_id) = snapshot["activeTurnId"].as_str() else { return Ok(()) };
    let origin = host.messaging_threads().lock().turns.get(turn_id).and_then(|turn| turn.origin.clone());
    let Some(origin) = origin else { return Ok(()) };
    let style = crate::engine_routes::thread_ports::option(host, "responseStyle", &[]);
    if style.as_ref().and_then(Value::as_str) != Some("natural") {
        return Ok(());
    }
    let Some(link) = link_for_thread(host, thread_id)? else { return Ok(()) };
    let provider = host.store()?.provider_of(field(&link, "agentId"));
    let update = snapshot["messages"].as_array().into_iter().flatten().rev().find(|message| {
        message["turnId"] == turn_id
            && message["itemType"] == "commentary"
            && message["status"] == "completed"
            && !js_trim(field(message, "text")).is_empty()
            && is_narration_item_id(message["id"].as_str(), provider.as_deref())
    });
    let Some(update) = update else { return Ok(()) };
    let text = field(update, "text");
    {
        let mut state = host.messaging_threads().lock();
        let progress = state.progress.entry(turn_id.to_owned()).or_default();
        if progress.id == field(update, "id") {
            return Ok(());
        }
        progress.id = field(update, "id").to_owned();
        if !shows_narration(text, &mut progress.texts) {
            return Ok(());
        }
    }
    publish(host, json!({ "type": "progress", "link": link, "turnId": turn_id, "origin": origin, "text": js_trim(text) }));
    Ok(())
}

pub(crate) fn settled(host: &Arc<AgentHost>, delivery_id: &str, status: &str, reason: Option<&str>) {
    if let Err(error) = settle(host, delivery_id, status, reason) {
        tracing::warn!(error = %error.message, "The end of a chat app message could not be reported.");
    }
}

fn settle(host: &Arc<AgentHost>, delivery_id: &str, status: &str, reason: Option<&str>) -> AgentResult<()> {
    {
        let mut state = host.messaging_threads().lock();
        state.prepared.remove(delivery_id);
        state.stops_before_start.remove(delivery_id);
    }
    let Some(origin) = host.mailbox().with(|mailbox| mailbox.messaging_origin(delivery_id)) else { return Ok(()) };
    let Some(link) = link(host, field(&origin, "linkId"))? else { return Ok(()) };
    let delivery = deps::get_delivery(host, delivery_id)?.map(|mut context| context["delivery"].take()).unwrap_or_default();
    let turn_id = delivery["turnId"].as_str();
    if let Some(turn_id) = turn_id {
        let mut state = host.messaging_threads().lock();
        if state.finished.iter().any(|finished| finished == turn_id) {
            return Ok(());
        }
        state.turns.remove(turn_id);
        state.progress.remove(turn_id);
    }
    let answer = match turn_id.filter(|_| status == "completed") {
        Some(turn_id) => {
            let messages = answers(host, field(&link, "agentId"), turn_id)?;
            messages.iter().rev().find(|message| crate::conversation::is_answer(message)).map(|message| message["text"].clone())
        }
        None => None,
    };
    let teammate_request = host.mailbox().with(|mailbox| from_teammate(mailbox, &delivery));
    publish(
        host,
        json!({
            "type": "finished",
            "link": link,
            "turnId": turn_id,
            "status": status,
            "origin": origin,
            "followUp": delivery["sender"]["kind"] == "agent",
            "teammateRequest": teammate_request,
            "answer": answer,
            "files": [],
            "reason": reason,
        }),
    );
    Ok(())
}

fn from_teammate(mailbox: &MailboxStore, delivery: &Value) -> bool {
    delivery["sender"]["kind"] == "agent"
        && delivery["sender"]["agentId"] != delivery["recipientAgentId"]
        && (field(delivery, "replyToMessageId").is_empty() || mailbox.follows_up_own_answer(delivery))
}

fn unresolved(host: &Arc<AgentHost>, link_id: &str) -> AgentResult<Vec<(Value, Option<Value>)>> {
    host.mailbox().with(|mailbox| {
        let contexts = mailbox.unresolved_messaging_deliveries(link_id)?;
        Ok(contexts
            .into_iter()
            .map(|mut context| {
                let delivery = context["delivery"].take();
                let origin = mailbox.messaging_origin(field(&delivery, "id"));
                (delivery, origin)
            })
            .collect())
    })
}

fn is_pending(host: &Arc<AgentHost>, link_id: &str, platform_message_id: &str) -> AgentResult<bool> {
    let deliveries = unresolved(host, link_id)?;
    Ok(deliveries.iter().filter_map(|(_, origin)| origin.as_ref()).any(|origin| origin["platformMessageId"] == platform_message_id))
}

fn running_origin(host: &Arc<AgentHost>, link_id: &str) -> AgentResult<Value> {
    let running = unresolved(host, link_id)?
        .into_iter()
        .find(|(delivery, _)| delivery["status"] == "running" && !field(delivery, "turnId").is_empty());
    Ok(running.and_then(|(_, origin)| origin).unwrap_or_default())
}

fn teammate_request(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Value> {
    let Some(origin) = host.mailbox().with(|mailbox| mailbox.messaging_request_origin(agent_id, turn_id)) else {
        return Ok(Value::Null);
    };
    let link = link(host, field(&origin, "linkId"))?;
    Ok(link.map_or(Value::Null, |link| json!({ "link": link, "origin": origin })))
}

async fn stop(host: &Arc<AgentHost>, link_id: &str, author_id: &str) -> AgentResult<bool> {
    let Some(link) = link(host, link_id)? else { return Ok(false) };
    let (agent_id, thread_id) = (field(&link, "agentId"), field(&link, "threadId"));
    let interrupt = |turn_id: String| async move {
        crate::delivery::interrupt_execution(host, agent_id, &turn_id, Some(thread_id)).await
    };
    let mut stopped = false;
    for (delivery, origin) in unresolved(host, link_id)? {
        let Some(origin) = origin.filter(|origin| origin["authorId"] == author_id) else { continue };
        let delivery_id = field(&delivery, "id");
        match (delivery["status"].as_str(), delivery["turnId"].as_str()) {
            (Some("queued"), _) => {
                deps::cancel_now(host, agent_id, delivery_id)?;
                deps::emit_queue(host, agent_id);
                publish(host, json!({ "type": "cancelled", "link": link, "origin": origin }));
            }
            (Some("running"), Some(turn_id)) => interrupt(turn_id.to_owned()).await?,
            (Some("starting"), _) => {
                let started = {
                    let mut state = host.messaging_threads().lock();
                    let started = state.turns.iter().find(|(_, turn)| turn.delivery_ids.iter().any(|id| id == delivery_id));
                    let started = started.map(|(turn_id, _)| turn_id.clone());
                    if started.is_none() {
                        state.stops_before_start.insert(delivery_id.to_owned());
                    }
                    started
                };
                if let Some(turn_id) = started {
                    interrupt(turn_id).await?;
                }
            }
            _ => continue,
        }
        stopped = true;
    }
    let follow_ups: Vec<String> = {
        let state = host.messaging_threads().lock();
        let of_author = |origin: &Value| origin["linkId"] == link_id && origin["authorId"] == author_id;
        let turns = state.turns.iter().filter(|(_, turn)| turn.delivery_ids.is_empty() && turn.origin.as_ref().is_some_and(of_author));
        turns.map(|(turn_id, _)| turn_id.clone()).collect()
    };
    for turn_id in follow_ups {
        interrupt(turn_id).await?;
        stopped = true;
    }
    if stopped {
        host.schedule_drain(agent_id);
    }
    Ok(stopped)
}

fn note_undelivered(host: &Arc<AgentHost>, link_id: &str, text: &str) -> AgentResult<()> {
    let Some(link) = link(host, link_id)? else { return Ok(()) };
    let (agent_id, thread_id) = (field(&link, "agentId"), field(&link, "threadId"));
    let message = json!({
        "id": crate::files::random_uuid(),
        "author": "system",
        "source": "system",
        "status": "completed",
        "createdAt": codebot_db::schema::now_iso(),
        "itemType": NO_ANSWER_NOTICE_ITEM_TYPE,
        "text": text,
    });
    let event_type = "messaging.undelivered";
    if own_chat(host, thread_id) {
        crate::conversation::append_system_message(host, agent_id, message, event_type)
    } else {
        crate::conversation::append_side_thread_system_message(host, agent_id, thread_id, message, event_type)
    }
}
