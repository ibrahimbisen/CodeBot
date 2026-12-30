//! Owner: VOICE-B. The live voice engine of the agent service: `LiveVoice` of `src/backend/agent/live-voice.ts`.
//!
//! A live voice session is a tool-less Codex thread (a profile client of its own) whose realtime voice (WebRTC, the
//! renderer's offer and Codex's answer) relays every spoken request to the agent through one dynamic tool,
//! `codebot.ask_agent`. The engine answers that tool with the agent's reply when the delivery settles, says the answers
//! of the agent's other turns aloud (`thread/realtime/appendSpeech`), and sends the transcripts and the end of a
//! session as live events. The agent service side is [`LiveVoiceHooks`], as `LiveVoiceHooks` of TypeScript.
//!
//! TypeScript runs the engine on one event loop. Here the state is behind short locks (never held across an await),
//! the client's events are read by one task per session in their order, the asks of a session run one at a time
//! (`asking`), and the answers that it says run one at a time (`speech`), as the two semaphores of TypeScript.
use super::js_text::{JS_SPACE, code_point_prefix, js_trim, one_line, speech_text_from_markdown, utf16_prefix};
use super::toolless::{
    discard_toolless_directory, make_toolless_directory, request_record, start_toolless, stop_toolless, toolless_config,
};
use crate::engine_routes::user_errors::is_fixed_source_text;
use crate::providers::client::{RuntimeClient, RuntimeEvent};
use crate::providers::source_match::matching_source_keys;
use crate::texts::{Param, text, text_with};
use async_trait::async_trait;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{Semaphore, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;

/// `ANSWER_TIMEOUT_MS`.
pub const ANSWER_TIMEOUT: Duration = Duration::from_millis(20_000);
/// `USER_LINE_WAIT_MS`.
pub const USER_LINE_WAIT: Duration = Duration::from_millis(2_000);
const REASON_LIMIT: usize = 1_000;
const START_REASON_LIMIT: usize = 160;
const ASK_TOOL: &str = "ask_agent";
const ASK_NAMESPACE: &str = "codebot";
const RELAY_VERBATIM_BYTES: usize = 600;
const RELAY_SUMMARY_WORDS: usize = 150;
const LONG_ANSWER_MARK: &str = "[long answer]";
const VOICE_NAME_LIMIT: usize = 80;
const HEARD_LINE_LIMIT: usize = 20;
const QUEUED_NOTICE: &str = "Your request is in the queue. The agent is still working on an earlier request. \
                             You hear the answer when the agent finishes.";
const LONG_ANSWER_FALLBACK: &str = "The agent gave a long answer. It is in the chat.";
const SAME_TURN_REPLY: &str = "The agent answered this request together with the previous one.";

fn summary_rules() -> String {
    format!(
        "its most important facts in {RELAY_SUMMARY_WORDS} words or fewer, in the language of the answer. \
         Use only facts from the answer, and never add or change one. \
         Write plain sentences without links, lists, formatting or code. \
         End with one sentence that says that the full answer is in the chat. "
    )
}

/// `RELAY_INSTRUCTIONS`.
fn relay_instructions() -> String {
    format!(
        "You relay requests. For every user request, call ask_agent exactly once with the user's complete request \
         in the user's own words, as the transcript gives them. Do not shorten or summarize it, and add no question of \
         your own. Never answer on your own. The tool result is the agent's answer, and a voice says your reply aloud. \
         If the first line of the result is {LONG_ANSWER_MARK}, the answer is too long for the voice: reply with {}\
         If the result has no such first line, your reply is the complete result, word for word and nothing else: \
         do not shorten it, and do not change its form.",
        summary_rules()
    )
}

/// `relayVoiceRule(name)`.
fn relay_voice_rule(name: &str) -> String {
    let named = if name.is_empty() {
        String::new()
    } else {
        format!(
            "You are the voice of my agent \"{name}\". When I ask who you are, you are {name}. \
             Never say that you are ChatGPT, Codex or another OpenAI assistant. "
        )
    };
    format!(
        "{named}From now on, give every request of mine to the agent, even simple questions and small talk. \
         You and the agent are one: speak as the agent. Never say that you pass, forward or hand over a request, \
         or that someone else answers it. \
         When I stop in the middle of a sentence to think, wait silently for the rest, \
         and then give the complete request to the agent in one piece. \
         Never answer from your own knowledge. Wait for the agent's result before you give an answer. \
         Say only what the result says, and add no facts of your own. \
         Always speak the language that I speak, also for your own short words such as greetings. \
         Keep that language when a short or unclear phrase sounds like a different one. \
         Also use the same regional variety of the language as I do, for example European or Brazilian Portuguese. \
         If I ask you to speak a different language or variety, use it. \
         Do not reply to this message."
    )
}

/// `summaryPrompt(answer)`.
fn summary_prompt(answer: &str) -> String {
    format!(
        "A voice says your reply aloud. The answer below is too long for the voice: reply with {}\
         Reply with the summary only.\n\nAnswer:\n{answer}",
        summary_rules()
    )
}

/// `relayRequest(text)`: the last `<input>` of the delegation markup of the realtime model, else the text.
fn relay_request(text: &str) -> String {
    static DELEGATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"<realtime_delegation>{s}*(?:<source>[^<]*</source>{s}*)?<input>([^<]*)</input>",
            s = JS_SPACE
        ))
        .expect("valid")
    });
    let inputs: Vec<String> = DELEGATION
        .captures_iter(text)
        .map(|found| {
            let input = found.get(1).map_or("", |input| input.as_str());
            js_trim(&input.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")).to_owned()
        })
        .filter(|input| !input.is_empty())
        .collect();
    inputs.last().cloned().unwrap_or_else(|| text.to_owned())
}

/// `requestWords(text)`.
fn request_words(text: &str) -> String {
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").expect("valid"));
    js_trim(&OTHER.replace_all(&text.to_lowercase(), " ")).to_owned()
}

/// An ASCII word character (`\w` of a JavaScript expression without the `u` flag).
fn word_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The byte offsets where `phrase` (starting and ending with word characters) stands between ASCII word
/// boundaries (`\bphrase\b`).
fn bounded(text: &str, phrase: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    text.match_indices(phrase)
        .map(|(at, _)| at)
        .filter(|&at| {
            let before = at == 0 || !word_char(bytes[at - 1]);
            let end = at + phrase.len();
            let after = end >= bytes.len() || !word_char(bytes[end]);
            before && after
        })
        .collect()
}

/// `UNAUTHORIZED`: `/\bstatus 401\b|\b401 Unauthorized\b/`.
fn unauthorized(message: &str) -> bool {
    !bounded(message, "status 401").is_empty() || !bounded(message, "401 Unauthorized").is_empty()
}

/// `CALL_NOT_FOUND`: `/\bstatus 404\b[\s\S]*\/realtime\/calls\b/`.
fn call_not_found(message: &str) -> bool {
    let Some(&first) = bounded(message, "status 404").first() else {
        return false;
    };
    let rest = &message[first + "status 404".len()..];
    let bytes = rest.as_bytes();
    rest.match_indices("/realtime/calls").any(|(at, found)| {
        let end = at + found.len();
        end >= bytes.len() || !word_char(bytes[end])
    })
}

/// `FORBIDDEN`: `/^(?=[\s\S]*\brealtime\b)[\s\S]*(?:\bstatus 403\b|\b403 Forbidden\b)/`.
fn forbidden(message: &str) -> bool {
    !bounded(message, "realtime").is_empty()
        && (!bounded(message, "status 403").is_empty() || !bounded(message, "403 Forbidden").is_empty())
}

/// `sourceTextValues(message, "error.voice.live.failed")?.reason`.
fn failed_reason(message: &str) -> Option<&str> {
    let template = text("error.voice.live.failed");
    let prefix = template.strip_suffix("{reason}")?;
    message.strip_prefix(prefix).filter(|reason| !reason.is_empty())
}

/// The relay of a session: its own Codex client and the model of its thread (`LiveVoiceRelay`).
pub struct LiveVoiceRelay {
    pub client: Arc<dyn RuntimeClient>,
    pub model: String,
    /// `AgentReasoningEffort`.
    pub effort: Value,
}

/// `LiveVoiceReply`.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveVoiceReply {
    pub success: bool,
    pub text: String,
    pub turn_id: Option<String>,
}

impl LiveVoiceReply {
    /// The TypeScript object (`{ success, text, turnId? }`).
    pub fn from_value(value: &Value) -> Option<Self> {
        let record = value.as_object()?;
        Some(Self {
            success: record.get("success").and_then(Value::as_bool).unwrap_or(false),
            text: record.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
            turn_id: record.get("turnId").and_then(Value::as_str).map(str::to_owned),
        })
    }
}

/// `LiveVoiceOwner`: the member that started a session and the sender of its messages.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveVoiceOwner {
    pub member_id: String,
    pub sender: Option<Value>,
}

impl LiveVoiceOwner {
    /// The TypeScript object (`{ memberId, sender? }`), `None` for `null`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let member_id = value.get("memberId").and_then(Value::as_str)?.to_owned();
        let sender = value.get("sender").filter(|sender| !sender.is_null()).cloned();
        Some(Self { member_id, sender })
    }
}

/// `LiveVoiceHooks`: the agent service side. A failure is the message of its cause.
#[async_trait]
pub trait LiveVoiceHooks: Send + Sync + 'static {
    /// The agent (`AgentSummary`), or the message of the thrown error.
    fn agent(&self, agent_id: &str) -> Result<Value, String>;
    async fn relay(&self, agent: &Value) -> Result<LiveVoiceRelay, String>;
    /// Sends the relayed request (`LiveVoiceRelayed`: `{ shown, request, heard }`) as a user message: the delivery id.
    async fn send(&self, agent_id: &str, relayed: Value, sender: Option<Value>) -> Result<String, String>;
    fn reply(&self, agent_id: &str, delivery_id: &str) -> Option<LiveVoiceReply>;
    fn busy(&self, agent_id: &str) -> bool;
    fn answer(&self, agent_id: &str, thread_id: &str, turn_id: &str) -> Option<String>;
    async fn summarize(&self, agent_id: &str, prompt: &str) -> Result<String, String>;
    /// `emit(event: VoiceLiveEvent, memberId)`.
    fn emit(&self, event: Value, member_id: Option<&str>);
    fn redact(&self, text: &str) -> String;
    fn other_accounts(&self, agent_id: &str) -> bool;
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// The clock of the engine's two timers (20 s for Codex's answer and a stop, 2 s for an open user line).
pub trait Timers: Send + Sync + 'static {
    fn sleep(&self, duration: Duration) -> BoxFuture<()>;
}

/// The real clock.
pub struct TokioTimers;

impl Timers for TokioTimers {
    fn sleep(&self, duration: Duration) -> BoxFuture<()> {
        Box::pin(tokio::time::sleep(duration))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, PartialEq)]
struct Line {
    user: bool,
    text: String,
}

impl Line {
    fn to_value(&self) -> Value {
        json!({ "role": if self.user { "user" } else { "assistant" }, "text": self.text })
    }
}

/// `OpenUserLine`: the user's line that the transcript is still giving.
struct UserLine {
    text: Mutex<String>,
    done: watch::Sender<bool>,
}

impl UserLine {
    fn new() -> Arc<Self> {
        Arc::new(Self { text: Mutex::default(), done: watch::Sender::new(false) })
    }

    fn finish(&self) {
        self.done.send_replace(true);
    }

    fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    async fn wait(&self) {
        let mut done = self.done.subscribe();
        let _ = done.wait_for(|done| *done).await;
    }
}

struct SentAsk {
    words: String,
    user_lines: u64,
    delivery_id: String,
}

#[derive(Default)]
struct SessionState {
    thread_id: Option<String>,
    heard: VecDeque<Line>,
    user_line: Option<Arc<UserLine>>,
    user_line_given: bool,
    user_lines: u64,
    last_ask: Option<SentAsk>,
    answered_turns: HashSet<String>,
}

struct Session {
    id: String,
    agent_id: String,
    owner: Option<LiveVoiceOwner>,
    client: Arc<dyn RuntimeClient>,
    cwd: PathBuf,
    rule: String,
    state: Mutex<SessionState>,
    /// The SDP answer of Codex (`answer` deferred): set once.
    answer: watch::Sender<Option<Result<String, String>>>,
    asking: Arc<Semaphore>,
    speech: Arc<Semaphore>,
    speaking: Mutex<HashMap<u64, AbortHandle>>,
    /// The server requests whose `signal` aborted (by their JSON id).
    aborted: Mutex<HashSet<String>>,
    /// Stops the reader of the client's events (`client.off(...)`).
    ended: CancellationToken,
}

impl Session {
    fn member(&self) -> Option<&str> {
        self.owner.as_ref().map(|owner| owner.member_id.as_str())
    }

    fn thread_id(&self) -> Option<String> {
        lock(&self.state).thread_id.clone()
    }

    fn is_aborted(&self, id: &Value) -> bool {
        lock(&self.aborted).contains(&id.to_string())
    }

    /// `Deferred.doneUnsafe(session.answer, ...)`: the first value stays.
    fn settle_answer(&self, value: Result<String, String>) {
        self.answer.send_if_modified(|answer| {
            if answer.is_some() {
                return false;
            }
            *answer = Some(value);
            true
        });
    }
}

struct PendingAsk {
    serial: u64,
    session: Arc<Session>,
    request_id: Option<Value>,
    delivery_id: String,
}

#[derive(Default)]
struct EngineState {
    sessions: Vec<Arc<Session>>,
    asks: Vec<PendingAsk>,
    closing: HashMap<u64, JoinHandle<()>>,
    starts: HashMap<Option<String>, u64>,
}

/// `LiveVoice`.
pub struct LiveVoice {
    hooks: Arc<dyn LiveVoiceHooks>,
    timers: Arc<dyn Timers>,
    state: Mutex<EngineState>,
    serial: AtomicU64,
}

impl LiveVoice {
    pub fn new(hooks: Arc<dyn LiveVoiceHooks>, timers: Arc<dyn Timers>) -> Arc<Self> {
        Arc::new(Self { hooks, timers, state: Mutex::default(), serial: AtomicU64::new(1) })
    }

    fn next_serial(&self) -> u64 {
        self.serial.fetch_add(1, Ordering::Relaxed)
    }

    fn has(&self, session: &Arc<Session>) -> bool {
        lock(&self.state).sessions.iter().any(|known| Arc::ptr_eq(known, session))
    }

    /// The sessions now (for a loop that may end some).
    fn sessions(&self) -> Vec<Arc<Session>> {
        lock(&self.state).sessions.clone()
    }

    /// `start(input: VoiceLiveStart, voice, owner)`: `{ sessionId, sdp }` (`VoiceLiveSession`), or the error text.
    pub async fn start(
        self: &Arc<Self>,
        input: &Value,
        voice: Option<&str>,
        owner: Option<LiveVoiceOwner>,
    ) -> Result<Value, String> {
        static QUOTES_AND_SPACES: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!("(?:\"|{JS_SPACE})+")).expect("valid"));
        let agent_id = input.get("agentId").and_then(Value::as_str).unwrap_or_default();
        let offer = input.get("sdp").cloned().unwrap_or(Value::Null);
        let agent = self.hooks.agent(agent_id)?;
        let agent_name = agent.get("name").and_then(Value::as_str).unwrap_or_default();
        let redacted = self.hooks.redact(js_trim(&QUOTES_AND_SPACES.replace_all(agent_name, " ")));
        let name = js_trim(utf16_prefix(&redacted, VOICE_NAME_LIMIT)).to_owned();
        let key = owner.as_ref().map(|owner| owner.member_id.clone());
        for session in self.sessions() {
            if session.member() == key.as_deref() {
                self.stop_session(&session).await;
            }
        }
        let start = {
            let mut state = lock(&self.state);
            let start = state.starts.get(&key).copied().unwrap_or(0) + 1;
            state.starts.insert(key.clone(), start);
            start
        };
        let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or(agent_id).to_owned();
        let relay = self.hooks.relay(&agent).await.map_err(|message| self.relay_failure(message, &agent_id))?;
        let cwd = make_toolless_directory()?;
        let session = Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            agent_id,
            owner,
            client: Arc::clone(&relay.client),
            cwd,
            rule: one_line(&relay_voice_rule(&name)),
            state: Mutex::default(),
            answer: watch::Sender::new(None),
            asking: Arc::new(Semaphore::new(1)),
            speech: Arc::new(Semaphore::new(1)),
            speaking: Mutex::default(),
            aborted: Mutex::default(),
            ended: CancellationToken::new(),
        });
        lock(&self.state).sessions.push(Arc::clone(&session));
        self.listen(&session);
        let started = self.run_start(&session, &relay, offer, voice, &name, key, start).await;
        match started {
            Ok(sdp) => Ok(json!({ "sessionId": session.id, "sdp": sdp })),
            Err(message) => {
                let failure = self.start_failure(&message, &session.agent_id);
                self.end(&session, None, false);
                Err(failure)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_start(
        &self,
        session: &Arc<Session>,
        relay: &LiveVoiceRelay,
        offer: Value,
        voice: Option<&str>,
        name: &str,
        key: Option<String>,
        start: u64,
    ) -> Result<String, String> {
        let client = relay.client.as_ref();
        start_toolless(client).await?;
        let mut config = toolless_config(client).await?;
        let mut features = config.get("features").and_then(Value::as_object).cloned().unwrap_or_default();
        features.insert(
            "code_mode".into(),
            json!({ "enabled": false, "direct_only_tool_namespaces": [ASK_NAMESPACE] }),
        );
        config["features"] = Value::Object(features);
        let thread = request_record(
            client,
            "thread/start",
            json!({
                "cwd": session.cwd.to_string_lossy(),
                "model": relay.model,
                "effort": relay.effort,
                "ephemeral": true,
                "persistSession": false,
                "sandbox": "read-only",
                "approvalPolicy": "never",
                "dynamicTools": [{
                    "type": "namespace",
                    "name": ASK_NAMESPACE,
                    "description": "CodeBot, which runs the agent.",
                    "tools": [{
                        "type": "function",
                        "name": ASK_TOOL,
                        "description": "Pass the user's spoken request to the agent and return its answer.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "request": { "type": "string", "description": "The user's request, verbatim." },
                            },
                            "required": ["request"],
                            "additionalProperties": false,
                        },
                    }],
                }],
                "baseInstructions": relay_instructions(),
                "config": config,
            }),
        )
        .await?;
        let thread_id = thread
            .get("thread")
            .filter(|thread| thread.is_object())
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let current = lock(&self.state).starts.get(&key).copied();
        let Some(thread_id) = thread_id.filter(|_| current == Some(start)) else {
            return Err(text("error.voice.live.disconnected"));
        };
        lock(&session.state).thread_id = Some(thread_id.clone());
        let mut params = json!({
            "threadId": thread_id,
            "outputModality": "audio",
            "transport": { "type": "webrtc", "sdp": offer },
            "version": "v3",
            "includeStartupContext": false,
            "delegationAckFiller": false,
        });
        if let Some(voice) = voice {
            params["voice"] = json!(voice);
        }
        request_record(client, "thread/realtime/start", params).await?;
        let mut answer = session.answer.subscribe();
        let answered = async {
            match answer.wait_for(Option::is_some).await {
                Ok(value) => value.clone().unwrap_or_else(|| Err(text("error.voice.live.disconnected"))),
                Err(_) => Err(text("error.voice.live.disconnected")),
            }
        };
        let sdp = tokio::select! {
            biased;
            answer = answered => answer?,
            () = self.timers.sleep(ANSWER_TIMEOUT) => return Err(text("error.voice.live.timedOut")),
        };
        request_record(client, "thread/realtime/appendText", json!({ "threadId": thread_id, "text": relay_voice_rule(name) }))
            .await?;
        Ok(sdp)
    }

    /// `stop(sessionId, memberId)`: only the member that started a session stops it.
    pub async fn stop(self: &Arc<Self>, session_id: &str, member_id: Option<&str>) {
        let session = self.sessions().into_iter().find(|session| session.id == session_id);
        if let Some(session) = session.filter(|session| session.member() == member_id) {
            self.stop_session(&session).await;
        }
    }

    /// `observe(event)`: every agent event, before it is sent.
    pub fn observe(self: &Arc<Self>, event: &Value) {
        if lock(&self.state).sessions.is_empty() {
            return;
        }
        let kind = event.get("type").and_then(Value::as_str);
        if matches!(kind, Some("queue-changed" | "turn-completed")) {
            self.answer_settled();
        }
        let truthy = |name: &str| event.get(name).is_some_and(js_truthy);
        if kind != Some("turn-completed")
            || event.get("status").and_then(Value::as_str) != Some("completed")
            || truthy("quiet")
            || truthy("continues")
        {
            return;
        }
        let agent_id = event.get("agentId").and_then(Value::as_str).unwrap_or_default();
        let thread_id = event.get("threadId").and_then(Value::as_str).unwrap_or_default();
        let turn_id = event.get("turnId").and_then(Value::as_str).unwrap_or_default();
        for session in self.sessions() {
            if session.agent_id != agent_id || session.thread_id().is_none() {
                continue;
            }
            if lock(&session.state).answered_turns.remove(turn_id) {
                continue;
            }
            if let Some(answer) = self.hooks.answer(agent_id, thread_id, turn_id).filter(|answer| !answer.is_empty()) {
                let speech = self.speech(&session.agent_id, &answer);
                self.say(&session, speech, true);
            }
        }
    }

    /// `dispose()`: ends every session and waits for their clients to stop.
    pub async fn dispose(self: &Arc<Self>) {
        for session in self.sessions() {
            self.end(&session, None, true);
        }
        let closing: Vec<JoinHandle<()>> = lock(&self.state).closing.drain().map(|(_, handle)| handle).collect();
        for handle in closing {
            let _ = handle.await;
        }
    }

    /// Reads the session's client events in order (`client.on("notification" | "request")`, `once("exit")`).
    fn listen(self: &Arc<Self>, session: &Arc<Session>) {
        let Some(mut events) = session.client.take_events() else {
            // Another reader has the client's events: Codex's answer never comes and the start times out.
            tracing::warn!("The live voice client gives no events: another reader took them.");
            return;
        };
        let engine = Arc::clone(self);
        let session = Arc::clone(session);
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    biased;
                    () = session.ended.cancelled() => break,
                    event = events.recv() => event,
                };
                let Some(event) = event else { break };
                if !engine.has(&session) {
                    break;
                }
                match event {
                    RuntimeEvent::Notification { method, params } => engine.notification(&session, &method, &params),
                    RuntimeEvent::Request { id, method, params } => engine.request(&session, id, &method, &params),
                    RuntimeEvent::RequestCancelled { id, .. } => engine.abort(&session, &id),
                    RuntimeEvent::Exit { .. } => engine.end(&session, Some(text("error.voice.live.disconnected")), true),
                    RuntimeEvent::Diagnostic { .. } => {}
                }
            }
        });
    }

    fn notification(self: &Arc<Self>, session: &Arc<Session>, method: &str, params: &Value) {
        if !self.has(session) || !method.starts_with("thread/realtime/") {
            return;
        }
        let string = |name: &str| params.get(name).and_then(Value::as_str);
        if string("threadId").map(str::to_owned) != session.thread_id() {
            return;
        }
        match method {
            "thread/realtime/sdp" => {
                if let Some(sdp) = string("sdp").filter(|sdp| !sdp.is_empty()) {
                    session.settle_answer(Ok(sdp.to_owned()));
                }
            }
            "thread/realtime/error" => {
                let reason = self.reason(string("message"), &session.agent_id);
                self.end(session, Some(reason), true);
            }
            "thread/realtime/closed" => {
                let reason = string("reason").filter(|reason| !reason.is_empty());
                let error = reason.map(|reason| self.reason(Some(reason), &session.agent_id));
                self.end(session, error, true);
            }
            "thread/realtime/transcript/delta" | "thread/realtime/transcript/done" => {
                let role = string("role");
                let user = match role {
                    Some("user") => true,
                    Some("assistant") => false,
                    _ => return,
                };
                let is_final = method == "thread/realtime/transcript/done";
                let said = string(if is_final { "text" } else { "delta" });
                if let Some(said) = said.filter(|said| !said.is_empty()) {
                    self.hooks.emit(
                        json!({
                            "type": "transcript",
                            "sessionId": session.id,
                            "role": role,
                            "text": said,
                            "final": is_final,
                        }),
                        session.member(),
                    );
                }
                let mut state = lock(&session.state);
                let line = if is_final { said.map(js_trim) } else { None };
                let given = user && is_final && state.user_line_given;
                if let Some(line) = line.filter(|line| !line.is_empty())
                    && !given
                    && !(user && one_line(line) == session.rule)
                {
                    state.heard.push_back(Line { user, text: line.to_owned() });
                    if state.heard.len() > HEARD_LINE_LIMIT {
                        state.heard.pop_front();
                    }
                }
                if user && (is_final || said.is_some_and(|said| !said.is_empty())) {
                    track_user_line(&mut state, is_final, said.unwrap_or_default());
                }
            }
            _ => {}
        }
    }

    fn request(self: &Arc<Self>, session: &Arc<Session>, id: Value, method: &str, params: &Value) {
        let string = |name: &str| params.get(name).and_then(Value::as_str);
        if method != "item/tool/call"
            || string("threadId").map(str::to_owned) != session.thread_id()
            || string("namespace") != Some(ASK_NAMESPACE)
            || string("tool") != Some(ASK_TOOL)
        {
            session.client.respond_error(&id, -32601, "Live voice answers only ask_agent.", None);
            return;
        }
        let asked = params
            .get("arguments")
            .filter(|arguments| arguments.is_object())
            .and_then(|arguments| arguments.get("request"))
            .and_then(Value::as_str)
            .map(js_trim)
            .filter(|asked| !asked.is_empty());
        let Some(text) = asked.map(relay_request).filter(|text| !text.is_empty()) else {
            session.client.respond(&id, tool_result(false, "The request is empty."));
            return;
        };
        let engine = Arc::clone(self);
        let session = Arc::clone(session);
        tokio::spawn(async move {
            let Ok(_permit) = Arc::clone(&session.asking).acquire_owned().await else {
                return;
            };
            let pending = lock(&session.state).user_line.clone();
            if let Some(line) = &pending {
                tokio::select! {
                    biased;
                    () = line.wait() => {}
                    () = engine.timers.sleep(USER_LINE_WAIT) => {}
                }
            }
            match engine.repeated_ask(&session, &text) {
                None => engine.send(&session, &id, &text, pending).await,
                Some((delivery_id, None)) => {
                    engine.wait(&session, &id, &delivery_id);
                }
                Some((_, Some(reply))) => {
                    if !session.is_aborted(&id) {
                        engine.respond(&session, &id, reply);
                    }
                }
            }
        });
    }

    /// The `abort` of a server request's signal.
    fn abort(&self, session: &Arc<Session>, id: &Value) {
        lock(&session.aborted).insert(id.to_string());
        let mut state = lock(&self.state);
        let mut moved = Vec::new();
        state.asks.retain(|ask| {
            let watched = Arc::ptr_eq(&ask.session, session) && ask.request_id.as_ref() == Some(id);
            if watched {
                moved.push(ask.delivery_id.clone());
            }
            !watched
        });
        for delivery_id in moved {
            let serial = self.next_serial();
            state.asks.push(PendingAsk { serial, session: Arc::clone(session), request_id: None, delivery_id });
        }
    }

    async fn send(self: &Arc<Self>, session: &Arc<Session>, id: &Value, text: &str, pending: Option<Arc<UserLine>>) {
        let waits = self.hooks.busy(&session.agent_id);
        let (heard, partial) = {
            let mut state = lock(&session.state);
            let mut heard: Vec<Line> = state.heard.drain(..).collect();
            let partial = take_partial(&mut state, pending.as_ref(), &session.rule);
            if let Some(partial) = &partial {
                heard.push(partial.clone());
            }
            (heard, partial)
        };
        let said: Vec<&str> = heard.iter().filter(|line| line.user).map(|line| line.text.as_str()).collect();
        let said = said.join("\n");
        let relayed = json!({
            "shown": if said.is_empty() { text } else { said.as_str() },
            "request": text,
            "heard": heard.iter().map(Line::to_value).collect::<Vec<_>>(),
        });
        let sender = session.owner.as_ref().and_then(|owner| owner.sender.clone());
        match self.hooks.send(&session.agent_id, relayed, sender).await {
            Err(message) => {
                {
                    let mut state = lock(&session.state);
                    let replaced = partial.is_some() && state.user_line_given;
                    if replaced {
                        state.user_line_given = false;
                    }
                    let mut restore = heard;
                    if replaced {
                        restore.pop();
                    }
                    for line in restore.into_iter().rev() {
                        state.heard.push_front(line);
                    }
                    let excess = state.heard.len().saturating_sub(HEARD_LINE_LIMIT);
                    state.heard.drain(..excess);
                }
                self.respond(session, id, LiveVoiceReply { success: false, text: message, turn_id: None });
            }
            Ok(delivery_id) => {
                if !self.has(session) {
                    return;
                }
                {
                    let mut state = lock(&session.state);
                    let user_lines = state.user_lines;
                    state.last_ask = Some(SentAsk { words: request_words(text), user_lines, delivery_id: delivery_id.clone() });
                }
                let ask = self.wait(session, id, &delivery_id);
                let waiting = ask.is_some_and(|serial| lock(&self.state).asks.iter().any(|ask| ask.serial == serial));
                if waits && waiting {
                    self.say(session, Box::pin(std::future::ready(QUEUED_NOTICE.to_owned())), false);
                }
            }
        }
    }

    /// `#repeatedAsk`: the same request again with no new user line (the realtime model asks twice).
    fn repeated_ask(&self, session: &Arc<Session>, text: &str) -> Option<(String, Option<LiveVoiceReply>)> {
        let delivery_id = {
            let state = lock(&session.state);
            let last = state.last_ask.as_ref()?;
            if last.user_lines != state.user_lines || last.words != request_words(text) {
                return None;
            }
            last.delivery_id.clone()
        };
        let reply = self.hooks.reply(&session.agent_id, &delivery_id);
        if reply.as_ref().is_some_and(|reply| !reply.success) {
            return None;
        }
        tracing::info!("Live voice gave the same request again without new speech. It is not sent again.");
        Some((delivery_id, reply))
    }

    /// `#wait`: keeps the ask until its delivery settles. Returns the ask's serial.
    fn wait(self: &Arc<Self>, session: &Arc<Session>, id: &Value, delivery_id: &str) -> Option<u64> {
        if !self.has(session) {
            return None;
        }
        let serial = self.next_serial();
        let request_id = (!session.is_aborted(id)).then(|| id.clone());
        lock(&self.state).asks.push(PendingAsk {
            serial,
            session: Arc::clone(session),
            request_id,
            delivery_id: delivery_id.to_owned(),
        });
        self.answer_settled();
        Some(serial)
    }

    /// `#answerSettled`: answers (or says) each ask whose delivery has a reply.
    fn answer_settled(self: &Arc<Self>) {
        let asks: Vec<(u64, Arc<Session>, Option<Value>, String)> = lock(&self.state)
            .asks
            .iter()
            .map(|ask| (ask.serial, Arc::clone(&ask.session), ask.request_id.clone(), ask.delivery_id.clone()))
            .collect();
        for (serial, session, request_id, delivery_id) in asks {
            let Some(reply) = self.hooks.reply(&session.agent_id, &delivery_id) else {
                continue;
            };
            lock(&self.state).asks.retain(|ask| ask.serial != serial);
            let repeat = {
                let mut state = lock(&session.state);
                let repeat = reply.turn_id.as_ref().is_some_and(|turn| state.answered_turns.contains(turn));
                if let Some(turn) = reply.turn_id.as_ref().filter(|turn| !turn.is_empty()) {
                    state.answered_turns.insert(turn.clone());
                }
                repeat
            };
            match request_id {
                Some(request_id) => {
                    let reply = if repeat {
                        LiveVoiceReply { success: true, text: SAME_TURN_REPLY.into(), turn_id: None }
                    } else {
                        reply
                    };
                    self.respond(&session, &request_id, reply);
                }
                None if !repeat => {
                    let speech = self.speech(&session.agent_id, &reply.text);
                    self.say(&session, speech, true);
                }
                None => {}
            }
        }
    }

    fn respond(&self, session: &Arc<Session>, id: &Value, reply: LiveVoiceReply) {
        if !self.has(session) {
            return;
        }
        session.client.respond(id, tool_result(reply.success, &self.hooks.redact(&reply.text)));
    }

    /// `#speech`: a short answer as speech text; a long one as a summary (made when it is said).
    fn speech(&self, agent_id: &str, answer: &str) -> BoxFuture<String> {
        let redacted = self.hooks.redact(answer);
        if redacted.len() <= RELAY_VERBATIM_BYTES {
            return Box::pin(std::future::ready(speech_text_from_markdown(&redacted)));
        }
        let hooks = Arc::clone(&self.hooks);
        let agent_id = agent_id.to_owned();
        Box::pin(async move {
            match hooks.summarize(&agent_id, &summary_prompt(&redacted)).await {
                Ok(summary) => {
                    let summary = hooks.redact(js_trim(&summary));
                    if summary.is_empty() { LONG_ANSWER_FALLBACK.to_owned() } else { summary }
                }
                Err(error) => {
                    tracing::warn!(error = %error, "Could not make a summary of an answer for live voice.");
                    LONG_ANSWER_FALLBACK.to_owned()
                }
            }
        })
    }

    /// `#say`: Codex says `text` in the session (in order with the other answers when `ordered`).
    fn say(self: &Arc<Self>, session: &Arc<Session>, text: BoxFuture<String>, ordered: bool) {
        let engine = Arc::clone(self);
        let task_session = Arc::clone(session);
        let serial = self.next_serial();
        let mut speaking = lock(&session.speaking);
        let handle = tokio::spawn(async move {
            let session = task_session;
            let _permit = if ordered { Arc::clone(&session.speech).acquire_owned().await.ok() } else { None };
            let speech = text.await;
            let thread_id = session.thread_id();
            if let Some(thread_id) = thread_id.filter(|_| !speech.is_empty() && engine.has(&session)) {
                let said = request_record(
                    session.client.as_ref(),
                    "thread/realtime/appendSpeech",
                    json!({ "threadId": thread_id, "text": speech }),
                )
                .await;
                if let Err(error) = said {
                    tracing::warn!(error = %error, "Live voice could not say an answer.");
                }
            }
            lock(&session.speaking).remove(&serial);
        });
        speaking.insert(serial, handle.abort_handle());
    }

    fn relay_failure(&self, message: String, agent_id: &str) -> String {
        if matching_source_keys(&message).is_empty() { self.start_failure(&message, agent_id) } else { message }
    }

    fn start_failure(&self, message: &str, agent_id: &str) -> String {
        if let Some(plain) = self.plain_text(message, agent_id) {
            return plain;
        }
        if is_fixed_source_text(message) {
            return message.to_owned();
        }
        let full_reason = failed_reason(message).map_or_else(|| self.hooks.redact(message), str::to_owned);
        tracing::warn!(reason = utf16_prefix(&full_reason, REASON_LIMIT), "Codex could not start live voice.");
        let reason = code_point_prefix(&full_reason, START_REASON_LIMIT);
        text_with("error.voice.live.startFailed", &[("reason", Param::Text(reason))])
    }

    fn reason(&self, message: Option<&str>, agent_id: &str) -> String {
        let Some(message) = message.filter(|message| !message.is_empty()) else {
            return text("error.voice.live.disconnected");
        };
        self.plain_text(message, agent_id).unwrap_or_else(|| {
            let redacted = self.hooks.redact(message);
            text_with("error.voice.live.failed", &[("reason", Param::Text(utf16_prefix(&redacted, REASON_LIMIT)))])
        })
    }

    fn plain_text(&self, message: &str, agent_id: &str) -> Option<String> {
        if unauthorized(message) {
            let key = if self.hooks.other_accounts(agent_id) {
                "error.voice.live.chooseAccount"
            } else {
                "error.voice.live.signIn"
            };
            return Some(text(key));
        }
        let key = if call_not_found(message) {
            "error.voice.live.unavailable"
        } else if forbidden(message) {
            "error.voice.live.refused"
        } else {
            return None;
        };
        let redacted = self.hooks.redact(message);
        tracing::warn!(text = key, reason = utf16_prefix(&redacted, REASON_LIMIT), "OpenAI refused the live voice call.");
        Some(text(key))
    }

    async fn stop_session(self: &Arc<Self>, session: &Arc<Session>) {
        if !self.has(session) {
            return;
        }
        if let Some(thread_id) = session.thread_id() {
            let stop = request_record(session.client.as_ref(), "thread/realtime/stop", json!({ "threadId": thread_id }));
            tokio::select! {
                biased;
                _ = stop => {}
                () = self.timers.sleep(ANSWER_TIMEOUT) => {}
            }
        }
        self.end(session, None, true);
    }

    /// `#end`: the session is over; its client stops, its folder goes, and (`announce`) the renderer hears it.
    fn end(self: &Arc<Self>, session: &Arc<Session>, error: Option<String>, announce: bool) {
        {
            let mut state = lock(&self.state);
            let Some(index) = state.sessions.iter().position(|known| Arc::ptr_eq(known, session)) else {
                return;
            };
            state.sessions.remove(index);
            state.asks.retain(|ask| !Arc::ptr_eq(&ask.session, session));
        }
        session.ended.cancel();
        for (_, speaking) in lock(&session.speaking).drain() {
            speaking.abort();
        }
        session.settle_answer(Err(error.clone().unwrap_or_else(|| text("error.voice.live.disconnected"))));
        let serial = self.next_serial();
        let engine = Arc::clone(self);
        let closing_session = Arc::clone(session);
        let mut state = lock(&self.state);
        let handle = tokio::spawn(async move {
            stop_toolless(closing_session.client.as_ref()).await;
            discard_toolless_directory(closing_session.cwd.clone());
            lock(&engine.state).closing.remove(&serial);
        });
        state.closing.insert(serial, handle);
        drop(state);
        if announce {
            self.hooks.emit(json!({ "type": "ended", "sessionId": session.id, "error": error }), session.member());
        }
    }
}

/// A JavaScript truthy value.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(on) => *on,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0 && !number.is_nan()),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `trackUserLine(session, final, text)`.
fn track_user_line(state: &mut SessionState, is_final: bool, said: &str) {
    if !is_final {
        if state.user_line.is_none() {
            state.user_lines += 1;
            state.user_line = Some(UserLine::new());
        }
        if let Some(line) = &state.user_line {
            lock(&line.text).push_str(said);
        }
        return;
    }
    match state.user_line.take() {
        Some(line) => line.finish(),
        None if !state.user_line_given => state.user_lines += 1,
        None => {}
    }
    state.user_line_given = false;
}

/// `takePartial(session, pending)`: the open user line, when the ask did not wait for its end.
fn take_partial(state: &mut SessionState, pending: Option<&Arc<UserLine>>, rule: &str) -> Option<Line> {
    let pending = pending?;
    let current = state.user_line.as_ref().is_some_and(|line| Arc::ptr_eq(line, pending));
    if !current || pending.is_done() {
        return None;
    }
    state.user_line = None;
    state.user_line_given = true;
    let said = lock(&pending.text);
    let said = js_trim(&said);
    (!said.is_empty() && one_line(said) != rule).then(|| Line { user: true, text: said.to_owned() })
}

/// `toolResult(reply)`: a long successful answer starts with [`LONG_ANSWER_MARK`].
fn tool_result(success: bool, reply: &str) -> Value {
    let long = success && reply.len() > RELAY_VERBATIM_BYTES;
    let text = if long { format!("{LONG_ANSWER_MARK}\n{reply}") } else { reply.to_owned() };
    json!({ "contentItems": [{ "type": "inputText", "text": text }], "success": success })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_follow_the_typescript_expressions() {
        assert!(unauthorized("request failed with status 401 Unauthorized"));
        assert!(unauthorized("HTTP 401 Unauthorized"));
        assert!(!unauthorized("status 4011"));
        assert!(!unauthorized("xstatus 401"));
        assert!(call_not_found("unexpected status 404 Not Found: POST /v1/realtime/calls"));
        assert!(!call_not_found("/v1/realtime/calls status 404"));
        assert!(!call_not_found("status 404 /realtime/callsx"));
        assert!(forbidden("realtime call: status 403 Forbidden"));
        assert!(forbidden("status 403 at the realtime endpoint"));
        assert!(!forbidden("status 403 Forbidden"));
        assert!(!forbidden("realtimes 403 Forbidden"));
    }

    #[test]
    fn relayed_requests_and_words() {
        assert_eq!(relay_request("plain"), "plain");
        assert_eq!(
            relay_request("<realtime_delegation> <input> a &amp;lt; </input></realtime_delegation>"),
            "a &lt;"
        );
        assert_eq!(request_words("  Run the TESTS!! "), "run the tests");
        assert_eq!(failed_reason("Live voice stopped: x"), Some("x"));
        assert_eq!(failed_reason("Live voice stopped: "), None);
    }

    #[test]
    fn the_tool_result_marks_long_answers() {
        assert_eq!(tool_result(true, "hi")["contentItems"][0]["text"], "hi");
        let long = "é".repeat(301);
        assert!(tool_result(true, &long)["contentItems"][0]["text"].as_str().unwrap().starts_with("[long answer]\n"));
        assert_eq!(tool_result(false, &long)["contentItems"][0]["text"], long.as_str());
    }
}
