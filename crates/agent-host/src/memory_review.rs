//! The driver of the memory review (`MemoryReview` of `src/backend/agent/memory-review.ts`, wired in `agent-service.ts`):
//! after enough turns of a chat (Server settings > Memory review: every 10, 20 or 40 turns, or off), or when a chat
//! with some turns is idle or its thread is closed, a background model reads the new part of the chat and adds,
//! updates or forgets memories of the agent. The chat shows a line that says what changed.
//!
//! The state machine is the runtime's ([`codebot_runtime::memory::review::MemoryReview`]); this module carries out its
//! steps: the model call on a profile client, the idle timers and the interrupts. With skill learning on (Server
//! settings > Skill learning, `codebot-skill-learning-v1.json`), the review also looks for a skill: in `automatic` mode
//! it learns the skill ([`crate::skill_learning::learn`]) and the chat says so; in `ask` mode the chat shows the
//! question, which [`crate::skill_suggestion`] saves when the user agrees. The user's browsing steps come from [`codebot_host_admin::browsing`] when Server settings > Browsing memory is on.
use crate::host::AgentHost;
use codebot_runtime::memory::cursors::{FsCursorFile, MemoryReviewCursors};
use codebot_runtime::memory::review::{
    Begin, MEMORY_REVIEW_INTERVAL, MEMORY_REVIEW_MESSAGES, MemoryReview, ReviewFailure, ReviewHost, ReviewRequest, SkillFound, Step,
    skill_suggestion_message,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

/// `MEMORY_REVIEW_PREFERENCE_FILE` (`{ version: 1, interval }`).
const PREFERENCE_FILE: &str = "codebot-memory-review-v1.json";
/// `MEMORY_REVIEW_INTERVALS`.
const INTERVALS: [i64; 4] = [0, 10, 20, 40];
/// The file of the read cursors, next to the app data (`memory-review-cursors.json`).
const CURSORS_FILE: &str = "memory-review-cursors.json";
const EVENT_TYPE: &str = "thread.memory-reviewed";
/// `SKILL_LEARNING_PREFERENCE_FILE` (`{ version: 1, mode }`).
const SKILL_LEARNING_FILE: &str = "codebot-skill-learning-v1.json";
/// `INPUT_LIMITS.agentSkills`.
const AGENT_SKILLS_LIMIT: usize = 32;

struct State {
    review: MemoryReview<FsCursorFile>,
    /// The armed idle timer of each conversation: a timer fires only while its token is the armed one.
    idle: HashMap<String, u64>,
    next_token: u64,
    /// The cancel flag of the running review's model call (`Step::Interrupt`).
    running: Option<(String, Arc<AtomicBool>)>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

type States = Mutex<Vec<(Weak<AgentHost>, Arc<Mutex<State>>)>>;
static STATES: States = Mutex::new(Vec::new());

/// The review of this host (made at the first use, with the cursors file of the host's app data).
fn state(host: &Arc<AgentHost>) -> Arc<Mutex<State>> {
    let mut states = lock(&STATES);
    states.retain(|(known, _)| known.strong_count() > 0);
    if let Some((_, state)) = states.iter().find(|(known, _)| std::ptr::eq(known.as_ptr(), Arc::as_ptr(host))) {
        return Arc::clone(state);
    }
    let cursors = MemoryReviewCursors::new(host.user_data().join(CURSORS_FILE), FsCursorFile);
    let created = Arc::new(Mutex::new(State {
        review: MemoryReview::new(Some(cursors)),
        idle: HashMap::new(),
        next_token: 1,
        running: None,
    }));
    states.push((Arc::downgrade(host), Arc::clone(&created)));
    created
}

/// `memoryReview.get().interval`: the saved interval of the server settings, else the default (20 turns).
fn interval(host: &AgentHost) -> i64 {
    let path = host.user_data().join(PREFERENCE_FILE);
    let parsed = std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let Some(parsed) = parsed.filter(|parsed| parsed.get("version").and_then(Value::as_f64) == Some(1.0)) else {
        return MEMORY_REVIEW_INTERVAL;
    };
    match parsed.get("interval").and_then(Value::as_f64) {
        Some(value) if value.fract() == 0.0 && INTERVALS.contains(&(value as i64)) => value as i64,
        _ => MEMORY_REVIEW_INTERVAL,
    }
}

/// `skillLearning.get().mode`: `automatic` (the default), `ask` or `off`.
fn skill_learning_mode(host: &AgentHost) -> String {
    let path = host.user_data().join(SKILL_LEARNING_FILE);
    let parsed = std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    parsed
        .filter(|parsed| parsed.get("version").and_then(Value::as_f64) == Some(1.0))
        .and_then(|parsed| parsed.get("mode").and_then(Value::as_str).map(str::to_string))
        .filter(|mode| matches!(mode.as_str(), "automatic" | "ask" | "off"))
        .unwrap_or_else(|| "automatic".to_string())
}

pub fn install(host: &Arc<AgentHost>) {
    use crate::engine_routes::thread_ports::set_option_source;
    let weak = Arc::downgrade(host);
    set_option_source(
        host,
        "memoryReview",
        Arc::new(move |_: &[Value]| json!(weak.upgrade().is_some_and(|host| interval(&host) > 0))),
    );
    let weak = Arc::downgrade(host);
    set_option_source(
        host,
        "skillLearning",
        Arc::new(move |_: &[Value]| weak.upgrade().map_or(Value::Null, |host| json!(skill_learning_mode(&host)))),
    );
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// What the review reads of the skills of the agent before it starts (`skills`, `skillsFull`, `skillLearning`).
struct Skills {
    mode: String,
    /// `None` when the skills could not be listed.
    listed: Option<(Vec<Value>, bool)>,
}

/// `skills(agentId)` and `skillsFull(agentId)`: the agent's skills (`{ skillId, name, description }`) and whether it
/// can get a new one.
async fn read_skills(host: &Arc<AgentHost>, agent_id: &str) -> Skills {
    let mode = skill_learning_mode(host);
    if mode == "off" {
        return Skills { mode, listed: None };
    }
    let services = host.services();
    let skills = services.skills();
    let listed = match skills.list_installed_for_chat_tags(agent_id, false).await {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(error = %error, "Could not list the agent's skills for its memory review.");
            return Skills { mode, listed: None };
        }
    };
    let full = skills.list_installed(agent_id).await.map(|locked| locked.len() >= AGENT_SKILLS_LIMIT).unwrap_or(false);
    let reviewed = listed
        .iter()
        .filter_map(|skill| {
            let skill_id = text(skill, "skillId")?;
            let mut entry = json!({ "skillId": skill_id, "name": host.redact_mcp(text(skill, "name").unwrap_or_default()) });
            if let Some(description) = text(skill, "description") {
                entry["description"] = json!(host.redact_mcp(description));
            }
            Some(entry)
        })
        .collect();
    Skills { mode, listed: Some((reviewed, !full)) }
}

/// `earlierSkillLines(messages)`: the skill questions and the saved skill changes that the chat shows.
fn earlier_skill_lines(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| {
            if crate::skill_suggestion::suggestion_target(message).is_some() {
                return Some(text(message, "text").unwrap_or_default().to_string());
            }
            let (action, _, name) = crate::skill_suggestion::conversation_event(message)?;
            (action != "installed").then(|| format!("Saved a change to the skill \"{name}\"."))
        })
        .map(Value::String)
        .collect()
}

/// The app side of the review (`MemoryReviewOptions` of `agent-service.ts`, with the browsing steps).
struct Host<'a> {
    host: &'a Arc<AgentHost>,
    skills: Option<&'a Skills>,
}

impl Host<'_> {
    /// `chat(agentId, sideThreadId)` of a side thread: the latest stored messages of the thread.
    fn side_chat(&self, agent_id: &str, thread_id: &str) -> Result<Vec<Value>, String> {
        let requested = i64::try_from(MEMORY_REVIEW_MESSAGES).unwrap_or(i64::MAX);
        let page = self
            .host
            .with_db(|db| {
                codebot_db::conversation_queries::read_conversation_page(
                    db.connection(),
                    agent_id,
                    Some(thread_id),
                    &json!({ "type": "latest" }),
                    requested,
                    &json!({}),
                )
            })
            .map_err(|error| error.message)?
            .map_err(|error| error.to_string())?;
        Ok(page.get("messages").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

impl ReviewHost for Host<'_> {
    fn interval(&mut self) -> i64 {
        interval(self.host)
    }
    fn stopping(&mut self) -> bool {
        self.host.is_stopping()
    }
    fn has_spare(&mut self) -> bool {
        self.host.providers().profile_clients().has_spare()
    }
    fn chat(&mut self, agent_id: &str, thread_id: Option<&str>) -> Result<Vec<Value>, String> {
        let Some(thread_id) = thread_id else {
            let snapshot = crate::conversation::read(self.host, agent_id).map_err(|error| error.message)?;
            let active = text(&snapshot, "activeTurnId").map(str::to_string);
            let mut messages: Vec<Value> = snapshot
                .get("messages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|message| active.is_none() || text(message, "turnId") != active.as_deref())
                .cloned()
                .collect();
            if messages.len() > MEMORY_REVIEW_MESSAGES {
                messages.drain(..messages.len() - MEMORY_REVIEW_MESSAGES);
            }
            return Ok(messages);
        };
        self.side_chat(agent_id, thread_id)
    }
    fn turn_active(&mut self, agent_id: &str, thread_id: Option<&str>) -> bool {
        crate::conversation::turn_active(self.host, agent_id, thread_id).unwrap_or(false)
    }
    fn append_system_message(&mut self, agent_id: &str, thread_id: Option<&str>, message: &Value) -> Result<(), String> {
        let appended = match thread_id {
            None => crate::conversation::append_system_message(self.host, agent_id, message.clone(), EVENT_TYPE),
            Some(thread_id) => {
                crate::conversation::append_side_thread_system_message(self.host, agent_id, thread_id, message.clone(), EVENT_TYPE)
            }
        };
        appended.map_err(|error| error.message)
    }
    fn agent(&mut self, agent_id: &str) -> Option<Value> {
        let agents = crate::lifecycle::list_agents(self.host).ok()?;
        agents.into_iter().find(|agent| crate::store::agent::id(agent) == agent_id).map(Value::Object)
    }
    fn background_model(&mut self, agent: &Value) -> Result<Option<Value>, String> {
        Ok(crate::skill_suggestion::background_model(agent, &crate::status::list_models(self.host)))
    }
    fn redact(&mut self, text: &str) -> String {
        self.host.redact_mcp(text)
    }
    fn new_id(&mut self) -> String {
        uuid::Uuid::new_v4().to_string()
    }
    fn now_iso(&mut self) -> String {
        codebot_db::schema::now_iso()
    }
    fn warn(&mut self, message: &str, detail: Option<&str>) {
        tracing::warn!(error = detail.unwrap_or_default(), "{message}");
    }
    fn skill_learning_on(&mut self) -> bool {
        self.skills.map_or_else(|| skill_learning_mode(self.host) != "off", |skills| skills.mode != "off")
    }
    fn browsing_pending(&mut self, agent_id: &str) -> Vec<Value> {
        if !codebot_host_admin::browsing::enabled(self.host.user_data()) {
            return Vec::new();
        }
        codebot_host_admin::browsing::shared(self.host.user_data()).pending(agent_id)
    }
    fn browsing_reviewed(&mut self, agent_id: &str, through: f64) {
        codebot_host_admin::browsing::shared(self.host.user_data()).reviewed(agent_id, through);
    }
    fn skill_input(&mut self, _agent_id: &str, messages: &[Value]) -> Option<Value> {
        let skills = self.skills.filter(|skills| skills.mode != "off")?;
        let (listed, can_create) = skills.listed.as_ref()?;
        let earlier: Vec<Value> = earlier_skill_lines(messages)
            .into_iter()
            .map(|line| json!(self.host.redact_mcp(line.as_str().unwrap_or_default())))
            .collect();
        Some(json!({
            "skills": listed,
            "earlierSuggestions": earlier,
            "automatic": skills.mode == "automatic",
            "canCreate": can_create,
        }))
    }
}

/// Runs `work` on the review with the app side.
fn with_review<R>(host: &Arc<AgentHost>, work: impl FnOnce(&mut State, &mut Host<'_>) -> R) -> R {
    with_review_skills(host, None, work)
}

fn with_review_skills<R>(host: &Arc<AgentHost>, skills: Option<&Skills>, work: impl FnOnce(&mut State, &mut Host<'_>) -> R) -> R {
    let state = state(host);
    let mut state = lock(&state);
    work(&mut state, &mut Host { host, skills })
}

/// Carries out the steps of the review.
fn run_steps(host: &Arc<AgentHost>, steps: Vec<Step>) {
    for step in steps {
        match step {
            Step::Review(request) => {
                let cancelled = Arc::new(AtomicBool::new(false));
                with_review(host, |state, _| state.running = Some((request.key.clone(), Arc::clone(&cancelled))));
                host.spawn(move |host| async move { review(&host, request, cancelled).await });
            }
            Step::ArmIdle { key, id, ms } => {
                let token = with_review(host, |state, _| {
                    let token = state.next_token;
                    state.next_token += 1;
                    state.idle.insert(key.clone(), token);
                    token
                });
                host.spawn(move |host| async move {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    let steps = with_review(&host, |state, app| {
                        if state.idle.get(&key) != Some(&token) {
                            return Vec::new();
                        }
                        state.idle.remove(&key);
                        state.review.idle_fired(app, &key, id)
                    });
                    run_steps(&host, steps);
                });
            }
            Step::DisarmIdle { key } => with_review(host, |state, _| {
                state.idle.remove(&key);
            }),
            Step::Interrupt { key } => with_review(host, |state, _| {
                if let Some((_, cancelled)) = state.running.as_ref().filter(|(running, _)| *running == key) {
                    cancelled.store(true, Ordering::SeqCst);
                }
            }),
        }
    }
}

/// `#review(conversation)`: the model call between `begin` and `complete`, then `finished`.
async fn review(host: &Arc<AgentHost>, request: ReviewRequest, cancelled: Arc<AtomicBool>) {
    // The models of the agent's provider are listed once the provider runs (`options.models(agent)`).
    let provider = crate::lifecycle::list_agents(host)
        .ok()
        .and_then(|agents| agents.into_iter().find(|agent| crate::store::agent::id(agent) == request.agent_id))
        .and_then(|agent| agent.get("provider").and_then(Value::as_str).map(str::to_string));
    if let Some(provider) = provider {
        let _ = host.providers().ensure_provider(&provider).await;
    }
    let skills = read_skills(host, &request.agent_id).await;
    let begin = host
        .memories()
        .with(host, |memories| with_review_skills(host, Some(&skills), |state, app| state.review.begin(app, memories, &request)));
    if let Begin::Model { agent, model, prompt } = begin {
        let answer = generate(host, &agent, &model, &prompt, &cancelled).await;
        if !cancelled.load(Ordering::SeqCst) {
            let found = host
                .memories()
                .with(host, |memories| with_review(host, |state, app| state.review.complete(app, memories, &request, answer)));
            if let Some(found) = found {
                show_skill(host, &agent, &model, found).await;
            }
        }
    }
    let steps = with_review(host, |state, app| {
        if state.running.as_ref().is_some_and(|(key, _)| *key == request.key) {
            state.running = None;
        }
        state.review.finished(app, &request.key)
    });
    run_steps(host, steps);
}

/// The skill line of a review: the learned skill (automatic mode), else the question to save it.
async fn show_skill(host: &Arc<AgentHost>, agent: &Value, model: &Value, found: SkillFound) {
    let learned = if found.automatic {
        let lesson = crate::skill_learning::Lesson {
            skill_id: (text(&found.suggestion, "action") == Some("update"))
                .then(|| text(&found.suggestion, "skillId").map(str::to_string))
                .flatten(),
            name: text(&found.suggestion, "name").unwrap_or_default().to_string(),
            message: text(&found.suggestion, "message").unwrap_or_default().to_string(),
        };
        let ports = crate::skill_learning::HostPorts { host: Arc::clone(host) };
        crate::skill_learning::learn(&ports, agent, model, &lesson, &found.excerpt, &found.turn_id, false).await
    } else {
        None
    };
    let line = learned.unwrap_or_else(|| {
        skill_suggestion_message(&found.turn_id, &found.suggestion, &codebot_db::schema::now_iso(), &mut |text| host.redact_mcp(text))
    });
    with_review(host, |state, app| state.review.show_line(app, &found, line));
}

/// `generateTextWithoutTools(client, withBackgroundEffort(model), prompt, cancelled)` on a profile client.
async fn generate(host: &Arc<AgentHost>, agent: &Value, model: &Value, prompt: &str, cancelled: &AtomicBool) -> Result<String, ReviewFailure> {
    use crate::profile::generation::{GENERATION_TIMEOUT, GenerationFailure, generate_text_observed};
    let provider = text(agent, "provider").unwrap_or_default();
    let account = text(agent, "providerAccountId");
    let providers = host.providers();
    let client = providers.create_profile_client(provider, account).map_err(|error| ReviewFailure::Other(error.message()))?;
    let run = providers.profile_clients().begin(provider);
    let model = crate::profile::service::with_background_effort(model);
    let stop = || run.cancelled() || cancelled.load(Ordering::SeqCst);
    let observe = usage_observer(host, agent, provider, &model);
    generate_text_observed(&client, &model, prompt, &stop, GENERATION_TIMEOUT, &observe).await.map_err(|failure| match failure {
        GenerationFailure::UsageLimit { .. } => ReviewFailure::UsageLimit,
        other => ReviewFailure::Other(other.said().unwrap_or(other.message()).to_string()),
    })
}

/// `usageObserver(agent, model)`: the tokens of a review count as the agent's usage.
pub fn usage_observer(host: &Arc<AgentHost>, agent: &Value, provider: &str, model: &Value) -> impl Fn(&str, &Value) + Send + Sync + 'static {
    let id = |value: &Value| text(value, "id").unwrap_or_default().to_string();
    crate::usage_collect::side_session_usage_observer(host, "memory-review", &id(agent), provider, &id(model))
}

/// `memoryReview.turnEnded(agentId, sideThreadId, counts, memoryCommitted)` (the `hooks.conversationTurnEnded` port).
/// It runs after the hook answers, outside the turn's own work.
pub fn turn_ended(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>, counts: bool, memory_committed: bool) {
    let (agent_id, thread_id) = (agent_id.to_string(), thread_id.map(str::to_string));
    host.spawn(move |host| async move {
        let steps = with_review(&host, |state, app| {
            state.review.turn_ended(app, &agent_id, thread_id.as_deref(), counts, memory_committed)
        });
        run_steps(&host, steps);
    });
}

/// `memoryReview.threadClosed(agentId, threadId)`: a closed thread with new turns is reviewed.
pub fn thread_closed(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) {
    let steps = with_review(host, |state, app| state.review.thread_closed(app, agent_id, thread_id));
    run_steps(host, steps);
}

/// `memoryReview.forgetThread(agentId, threadId)`: a deleted thread is not reviewed and its cursor goes.
pub fn forget_thread(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) {
    let steps = with_review(host, |state, _| state.review.forget_thread(agent_id, thread_id));
    run_steps(host, steps);
}

/// `memoryReview.chatCleared(agentId)`: the last turns before a clear are reviewed.
pub fn chat_cleared(host: &Arc<AgentHost>, agent_id: &str) {
    let steps = with_review(host, |state, app| state.review.chat_cleared(app, agent_id));
    run_steps(host, steps);
}

/// `memoryReview.cancel(agentId)`: a running review of a deleted agent stops.
pub fn cancel(host: &Arc<AgentHost>, agent_id: &str) {
    codebot_host_admin::browsing::shared(host.user_data()).forget_agent(agent_id);
    let steps = with_review(host, |state, _| state.review.cancel(agent_id));
    run_steps(host, steps);
}
