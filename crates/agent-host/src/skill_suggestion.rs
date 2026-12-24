//! `agent:save-skill-suggestion` (GAPS2): `AgentService.saveSkillSuggestion(input)` and the checks of
//! `MemoryReview.saveSuggestion` (`src/backend/agent/memory-review.ts`) that come before the model call, with
//! `skillSuggestionTarget` (`packages/contracts/src/skill-suggestion-events.ts`), `skillConversationEvent` and
//! `skillSuggestionSaved` (`src/backend/agent/skill-suggestion.ts`).
//!
//! A suggestion that the chat does not show as saved is learned ([`crate::skill_learning::learn`]: a background model
//! reads the chat and the app's skill learner writes the skill). The line that says so is appended to the chat, or
//! held while a turn runs ([`flush_held_lines`] shows it when the turn ends: RT-WIRE3 calls it, as TS's
//! `MemoryReview.#flush`).
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use crate::skill_learning::{HostPorts, Lesson, learn};
use codebot_runtime::memory::cursors::conversation_key;
use codebot_runtime::memory::review::{MEMORY_REVIEW_MESSAGES, REVIEW_TURN_PREFIX};
use codebot_runtime::memory_review::{chat_transcript, is_local_library_skill, prompt_json, work_steps};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use tokio::sync::oneshot;

pub const SAVE_SKILL_SUGGESTION: &str = "agent:save-skill-suggestion";
pub const METHODS: &[&str] = &[SAVE_SKILL_SUGGESTION];

const SUGGESTION_PREFIX: &str = "skill-suggestion:";
const EVENT_PREFIX: &str = "skill-event:";
const IDENTIFIER_LIMIT: usize = 128;
const CLEARED_CHAT_CHARACTERS: usize = 24_000;

/// `SkillSuggestionTarget`: `create`, or `update` of a skill.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Create,
    Update(String),
}

fn text<'a>(message: &'a Value, key: &str) -> Option<&'a str> {
    message.get(key).and_then(Value::as_str)
}

fn is_identifier(value: &str) -> bool {
    !value.is_empty() && value.encode_utf16().count() <= IDENTIFIER_LIMIT
}

fn is_system(message: &Value) -> bool {
    text(message, "author") == Some("system") && text(message, "source") == Some("system")
}

/// `parseSaveSkillSuggestion(value)`: `(agentId, messageId)`.
pub fn parse(value: &Value) -> AgentResult<(String, String)> {
    let id = |key: &str| value.get(key).and_then(Value::as_str).filter(|id| is_identifier(id)).map(str::to_string);
    match (value.is_object(), id("agentId"), id("messageId")) {
        (true, Some(agent_id), Some(message_id)) => Ok((agent_id, message_id)),
        _ => Err(AgentError::invalid("Invalid skill suggestion.")),
    }
}

/// `skillSuggestionTarget(message)`.
pub fn suggestion_target(message: &Value) -> Option<Target> {
    if !is_system(message) {
        return None;
    }
    let rest = text(message, "itemType")?.strip_prefix(SUGGESTION_PREFIX)?;
    if rest == "create" {
        return Some(Target::Create);
    }
    let skill_id = rest.strip_prefix("update:")?;
    (is_identifier(skill_id) && is_local_library_skill(skill_id)).then(|| Target::Update(skill_id.to_string()))
}

/// `skillConversationEvent(message)`: `(action, skillId, skillName)`.
pub fn conversation_event(message: &Value) -> Option<(&str, &str, &str)> {
    if !is_system(message) || text(message, "status") != Some("completed") {
        return None;
    }
    let rest = text(message, "itemType")?.strip_prefix(EVENT_PREFIX)?;
    let parts: Vec<&str> = rest.split(':').collect();
    let [action, skill_id, version] = parts[..] else { return None };
    let revision: f64 = version.parse().ok()?;
    let name = codebot_runtime::js_text::js_trim(text(message, "text").unwrap_or_default());
    let valid_revision = revision.fract() == 0.0 && (1.0..=9_007_199_254_740_991.0).contains(&revision);
    (matches!(action, "created" | "revised" | "installed")
        && is_identifier(skill_id)
        && valid_revision
        && format!("{revision}") == version
        && !name.is_empty()
        && name.encode_utf16().count() <= 1000)
        .then_some((action, skill_id, name))
}

fn same_name(a: &str, b: Option<&str>) -> bool {
    let lower = |text: &str| codebot_runtime::js_text::js_trim(text).to_lowercase();
    b.is_some_and(|b| lower(a) == lower(b))
}

/// `skillSuggestionSaved(messages, index)`.
pub fn suggestion_saved(messages: &[Value], index: usize) -> bool {
    let Some(suggestion) = messages.get(index) else { return false };
    let Some(target) = suggestion_target(suggestion) else { return false };
    let name = suggestion.pointer("/skillSuggestion/name").and_then(Value::as_str);
    let mut answers = 0;
    for later in &messages[index + 1..] {
        if text(later, "author") == Some("user") {
            answers += 1;
        }
        let Some((action, skill_id, skill_name)) = conversation_event(later) else { continue };
        let saved = match &target {
            Target::Update(wanted) => skill_id == wanted,
            Target::Create => action == "created" && (answers == 1 || same_name(skill_name, name)),
        };
        if saved {
            return true;
        }
    }
    false
}

/// What `MemoryReview.#saveSuggestion` decides before it asks a model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Decision {
    /// The answer is known.
    Saved(bool),
    /// The skill is to be learned from the chat (not ported: answered `false`).
    Learn,
}

/// The checks of `#saveSuggestion` on the chat: the message must be a named suggestion; one that the chat shows as
/// saved is `true`.
pub fn decide(messages: &[Value], message_id: &str) -> Decision {
    let Some(index) = messages.iter().position(|message| text(message, "id") == Some(message_id)) else {
        return Decision::Saved(false);
    };
    let message = &messages[index];
    let named = message.pointer("/skillSuggestion/name").and_then(Value::as_str).is_some_and(|name| !name.is_empty());
    if suggestion_target(message).is_none() || !named {
        return Decision::Saved(false);
    }
    if suggestion_saved(messages, index) { Decision::Saved(true) } else { Decision::Learn }
}

fn is_reset_marker(message: &Value) -> bool {
    is_system(message) && text(message, "status") == Some("completed") && text(message, "itemType") == Some("context-reset")
}

/// `clearBefore(messages, suggestion)`.
fn clear_before(messages: &[Value], suggestion: usize) -> Option<usize> {
    for index in (0..suggestion).rev() {
        let message = &messages[index];
        if is_reset_marker(message) {
            return Some(index);
        }
        if text(message, "author") != Some("system") {
            return None;
        }
    }
    None
}

/// `clearedChat(messages, clearedAt)`.
fn cleared_chat(messages: &[Value], cleared_at: Option<usize>) -> Option<Vec<Value>> {
    let cleared_at = cleared_at?;
    let mut end = cleared_at;
    while end > 0 && is_reset_marker(&messages[end - 1]) {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !is_reset_marker(&messages[start - 1]) {
        start -= 1;
    }
    let chat = &messages[start..end];
    (!chat.is_empty()).then(|| chat.to_vec())
}

/// `clearedChatBlocks(agentName, chat)`.
fn cleared_chat_blocks(agent_name: &str, chat: &[Value]) -> Vec<String> {
    let transcript = chat_transcript(agent_name, chat, Some(CLEARED_CHAT_CHARACTERS));
    if transcript.as_array().is_none_or(Vec::is_empty) {
        return Vec::new();
    }
    let mut blocks = vec![
        "The user started a new chat after it, so you no longer have the chat that the review read. Here it is:".to_string(),
        "<reviewed_chat>".to_string(),
        prompt_json(&transcript),
        "</reviewed_chat>".to_string(),
    ];
    let steps = work_steps(chat);
    if !steps.is_empty() {
        blocks.extend(["<reviewed_work_steps>".to_string(), prompt_json(&Value::Array(steps)), "</reviewed_work_steps>".to_string()]);
    }
    blocks
}

/// `pendingSkillSuggestionNote(delivery, messages, agentName)`: the note that tells the agent which question the review
/// asked, when the user's message answers it.
pub fn pending_note(delivery_id: &str, sender_kind: &str, messages: &[Value], agent_name: &str) -> Option<String> {
    if sender_kind != "user" {
        return None;
    }
    let mut cleared_at = None;
    for index in (0..messages.len()).rev() {
        let message = &messages[index];
        if text(message, "id") == Some(delivery_id) {
            continue;
        }
        if text(message, "author") == Some("user") {
            return None;
        }
        if is_reset_marker(message) {
            cleared_at = Some(index);
        }
        if let Some(target) = suggestion_target(message) {
            if suggestion_saved(messages, index) {
                return None;
            }
            let chat = cleared_chat(messages, cleared_at.or_else(|| clear_before(messages, index)));
            let blocks = chat.map(|chat| cleared_chat_blocks(agent_name, &chat)).unwrap_or_default();
            return Some(suggestion_note(&target, text(message, "text").unwrap_or_default(), &blocks));
        }
    }
    None
}

fn suggestion_note(target: &Target, question: &str, chat: &[String]) -> String {
    let save = match target {
        Target::Create => "make the skill with create_skill.".to_string(),
        Target::Update(skill_id) => format!(
            "read skill {skill_id} with read_local_skill, change it with revise_skill. revise_skill installs the new revision for you."
        ),
    };
    let agreed = format!("If the user's message below agrees, {save} Write it from this chat and follow codebot-skill-creator:");
    let mut lines = vec![
        "After your last answer, a review of this chat asked the user this question in your name:",
        "--- suggestion ---",
        question,
        "--- end suggestion ---",
    ];
    lines.extend(chat.iter().map(String::as_str));
    lines.extend([
        agreed.as_str(),
        "- Write the procedure first: the steps in their order, with the commands, tools and decision points that worked. Attach each pitfall to its step, as a rule with one clause of why.",
        "- Keep the rules general: no dates, PR or issue numbers, or quotes of the user, and no failed attempts as a method.",
        "- Do not repeat what the workspace instructions or the tool descriptions already say.",
        "- When the skill says something wrong, change that sentence; state each lesson once.",
        "If the user declines, or writes about something else, do not save it and do not ask again.",
    ]);
    lines.join("\n")
}

/// `reviewedChat(messages, index)`.
pub fn reviewed_chat(messages: &[Value], index: usize) -> Vec<Value> {
    let turn_id = messages[index].get("turnId").filter(|id| !id.is_null()).cloned();
    if let Some(cleared) = cleared_chat(messages, clear_before(messages, index)) {
        return cleared;
    }
    let mut start = index;
    while start > 0 && !is_reset_marker(&messages[start - 1]) {
        start -= 1;
    }
    messages[start..index].iter().filter(|message| turn_id.is_none() || message.get("turnId") != turn_id.as_ref()).cloned().collect()
}

/// `backgroundModel(agent, models)` (`src/backend/agent/background-model.ts`).
pub fn background_model(agent: &Value, models: &[Value]) -> Option<Value> {
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default();
    let listed = |id: &str| {
        models.iter().find(|model| text(model, "provider") == Some(provider) && text(model, "id") == Some(id)).cloned()
    };
    let own = listed(agent.get("model").and_then(Value::as_str).unwrap_or_default())?;
    let Some(smaller) = listed(crate::contracts::default_provider_model(provider)) else { return Some(own) };
    let (own_id, smaller_id) = (text(&own, "id").unwrap_or_default(), text(&smaller, "id").unwrap_or_default());
    if smaller_id == own_id {
        return Some(own);
    }
    let own_price = codebot_runtime::usage_pricing::input_price(provider, own_id);
    let smaller_price = codebot_runtime::usage_pricing::input_price(provider, smaller_id);
    match (own_price, smaller_price) {
        (Some(own_price), Some(smaller_price)) if smaller_price < own_price => Some(smaller),
        _ => Some(own),
    }
}

/// `MemoryReview.#saving`, `#saved` and the held lines of its conversations (the host has no field for them).
#[derive(Default)]
struct State {
    saved: Mutex<HashSet<String>>,
    saving: Mutex<HashMap<String, Vec<oneshot::Sender<bool>>>>,
    held: Mutex<Vec<(String, Value)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

static STATES: Mutex<Vec<(Weak<AgentHost>, Arc<State>)>> = Mutex::new(Vec::new());

fn state(host: &Arc<AgentHost>) -> Arc<State> {
    let mut states = lock(&STATES);
    states.retain(|(known, _)| known.strong_count() > 0);
    if let Some((_, state)) = states.iter().find(|(known, _)| std::ptr::eq(known.as_ptr(), Arc::as_ptr(host))) {
        return Arc::clone(state);
    }
    let created = Arc::new(State::default());
    states.push((Arc::downgrade(host), Arc::clone(&created)));
    created
}

/// `chat(agentId, null)` of the review: the chat without the running turn, the latest `MEMORY_REVIEW_MESSAGES`.
fn chat(host: &Arc<AgentHost>, agent_id: &str) -> Vec<Value> {
    let Ok(snapshot) = crate::conversation::read(host, agent_id) else { return Vec::new() };
    let active = snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string);
    let mut messages: Vec<Value> = snapshot
        .get("messages")
        .and_then(Value::as_array)
        .map(|all| all.iter().filter(|m| active.is_none() || text(m, "turnId") != active.as_deref()).cloned().collect())
        .unwrap_or_default();
    if messages.len() > MEMORY_REVIEW_MESSAGES {
        messages.drain(..messages.len() - MEMORY_REVIEW_MESSAGES);
    }
    messages
}

fn append_line(host: &Arc<AgentHost>, agent_id: &str, line: Value) {
    if let Err(error) = crate::conversation::append_system_message(host, agent_id, line, "thread.memory-reviewed") {
        tracing::warn!(error = error.message, "Could not show the saved skill in the chat.");
    }
}

/// `conversation.heldLines.push(line)`: the line waits for the end of the running turn.
pub fn hold_line(host: &Arc<AgentHost>, agent_id: &str, line: Value) {
    lock(&state(host).held).push((agent_id.to_string(), line));
}

/// `MemoryReview.#flush`: the held lines of an agent, once its turn has ended.
pub fn flush_held_lines(host: &Arc<AgentHost>, agent_id: &str) {
    if crate::conversation::turn_active(host, agent_id, None).unwrap_or(false) {
        return;
    }
    let lines: Vec<Value> = {
        let state = state(host);
        let mut held = lock(&state.held);
        let (mine, others): (Vec<_>, Vec<_>) = held.drain(..).partition(|(id, _)| id == agent_id);
        *held = others;
        mine.into_iter().map(|(_, line)| line).collect()
    };
    for line in lines {
        append_line(host, agent_id, line);
    }
}

/// The part of `MemoryReview.#saveSuggestion` after the agent and models are known: `Err(saved)` is an answer
/// without a new skill (a message that is no suggestion, a skill that the chat shows as saved, no model, a failed
/// learning); `Ok(line)` is the system line of the skill that was saved.
pub async fn suggestion_line(
    ports: &dyn crate::skill_learning::Ports,
    agent: &Value,
    models: &[Value],
    messages: &[Value],
    message_id: &str,
    turn_id: &str,
) -> Result<Value, bool> {
    let index = match decide(messages, message_id) {
        Decision::Saved(saved) => return Err(saved),
        Decision::Learn => messages.iter().position(|message| text(message, "id") == Some(message_id)).unwrap_or(0),
    };
    let message = &messages[index];
    let model = background_model(agent, models).ok_or(false)?;
    let lesson = Lesson {
        skill_id: match suggestion_target(message) {
            Some(Target::Update(id)) => Some(id),
            _ => None,
        },
        name: message.pointer("/skillSuggestion/name").and_then(Value::as_str).unwrap_or_default().to_string(),
        message: text(message, "text").unwrap_or_default().to_string(),
    };
    learn(ports, agent, &model, &lesson, &reviewed_chat(messages, index), turn_id, true).await.ok_or(false)
}

/// `MemoryReview.#saveSuggestionOnce`.
async fn save_once(host: &Arc<AgentHost>, agent_id: &str, message_id: &str) -> bool {
    let messages = chat(host, agent_id);
    if let Decision::Saved(saved) = decide(&messages, message_id) {
        return saved;
    }
    let Ok(agents) = crate::lifecycle::list_agents(host) else { return false };
    let Some(agent) = agents.into_iter().find(|agent| crate::store::agent::id(agent) == agent_id) else { return false };
    if host.is_stopping() {
        return false;
    }
    let agent = Value::Object(agent);
    let provider = text(&agent, "provider").unwrap_or_default().to_string();
    let models = match host.providers().ensure_provider(&provider).await {
        Ok(_) => crate::status::list_models(host),
        Err(_) => Vec::new(),
    };
    let turn_id = format!("{REVIEW_TURN_PREFIX}{}", uuid::Uuid::new_v4());
    let ports = HostPorts { host: Arc::clone(host) };
    let line = match suggestion_line(&ports, &agent, &models, &messages, message_id, &turn_id).await {
        Ok(line) => line,
        Err(saved) => return saved,
    };
    if crate::conversation::turn_active(host, agent_id, None).unwrap_or(false) {
        hold_line(host, agent_id, line);
    } else {
        append_line(host, agent_id, line);
    }
    true
}

/// `MemoryReview.saveSuggestion(agentId, null, messageId)`: a second call for the same message waits for the first.
async fn save_suggestion(host: &Arc<AgentHost>, agent_id: &str, message_id: &str) -> bool {
    let state = state(host);
    let key = format!("{}:{message_id}", conversation_key(agent_id, None));
    let waiting = {
        let mut saving = lock(&state.saving);
        match saving.get_mut(&key) {
            Some(waiters) => {
                let (sender, receiver) = oneshot::channel();
                waiters.push(sender);
                Some(receiver)
            }
            None => {
                if lock(&state.saved).contains(&key) {
                    return true;
                }
                saving.insert(key.clone(), Vec::new());
                None
            }
        }
    };
    if let Some(receiver) = waiting {
        return receiver.await.unwrap_or(false);
    }
    let saved = save_once(host, agent_id, message_id).await;
    if saved {
        lock(&state.saved).insert(key.clone());
    }
    for waiter in lock(&state.saving).remove(&key).unwrap_or_default() {
        let _ = waiter.send(saved);
    }
    saved
}

/// `AgentService.saveSkillSuggestion(input)`.
pub async fn save_skill_suggestion(host: &Arc<AgentHost>, agent_id: &str, message_id: &str) -> AgentResult<Value> {
    let listed = crate::lifecycle::list_agents(host)?.iter().any(|agent| crate::store::agent::id(agent) == agent_id);
    if !listed || host.is_stopping() {
        return Ok(json!({ "saved": false }));
    }
    Ok(json!({ "saved": save_suggestion(host, agent_id, message_id).await }))
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let host = Arc::clone(host);
    registry.register(SAVE_SKILL_SUGGESTION, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let (agent_id, message_id) = parse(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { save_skill_suggestion(&host, &agent_id, &message_id).await }).await??)
        }
    });
}
