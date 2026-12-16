//! `MemoryReview` of `agent/memory-review.ts`: after a conversation has had enough turns (or has been idle, or was
//! cleared or closed), a background model call reads the new part of the chat and answers which memories to add, update
//! or forget. This module is the state machine around that call: the turn counters, the read cursors, the idle timer,
//! the one review that runs at a time, the waiting queue and the lines that are held while a turn runs.
//!
//! The skill part: a host that answers [`ReviewHost::skill_input`] gets the skill rules in the prompt, and
//! [`MemoryReview::complete`] returns the accepted skill suggestion ([`SkillFound`]). The host learns the skill
//! (automatic mode) or shows the question ([`skill_suggestion_message`]) with [`MemoryReview::show_line`]. What it
//! leaves out: the user browsing log.
//!
//! The TypeScript runs on effects and fibers; this port has no clock and no threads. It returns [`Step`]s that the
//! driver carries out, and the driver calls back:
//!
//! 1. [`MemoryReview::turn_ended`] (and the other events) return steps. `Step::Review` asks for a review: the driver
//!    calls [`MemoryReview::begin`], makes the model call when it returns [`Begin::Model`], then calls
//!    [`MemoryReview::complete`] with the answer, and at last [`MemoryReview::finished`] (also after an interrupt).
//! 2. `Step::ArmIdle` asks for a timer: when it fires the driver calls [`MemoryReview::idle_fired`]. `Step::DisarmIdle`
//!    cancels it. `Step::Interrupt` cancels the model call of the running review.

use super::agent_memories::{AgentMemories, MemoryHost, ReviewBase, ReviewOperation};
use super::backend::MemoryBackend;
use super::changes::memory_changes_message;
use super::cursors::{CursorFile, MemoryReviewCursors, conversation_key};
use crate::js_text::{js_trim, utf16_len};
use crate::memory_review::{accepted_suggestion, memory_review_prompt};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub const MEMORY_REVIEW_INTERVAL: i64 = 20;
pub const MEMORY_REVIEW_IDLE_MS: u64 = 15 * 60_000;
pub const MEMORY_REVIEW_IDLE_TURNS: i64 = 3;
pub const MEMORY_REVIEW_MESSAGES: usize = 200;
pub const REVIEW_TURN_PREFIX: &str = "memory-review-";
const REVIEW_OPERATION_LIMIT: usize = 20;
const AGENT_MEMORY_TEXT: usize = 500;
const IDENTIFIER_MAX: usize = 128;
const SITE_MAX: usize = 2048;
const CONTEXT_RESET_ITEM_TYPE: &str = "context-reset";
const SKILL_NAME_CHARACTERS: usize = 80;
const SKILL_SUGGESTION_CHARACTERS: usize = 600;
const SKILL_SUGGESTION_NAME_CHARACTERS: usize = 200;

/// How the review fails (the TypeScript logs `Could not review the agent's memories.` unless the usage limit was hit).
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewFailure {
    /// `GenerationUsageLimitError`: no log line.
    UsageLimit,
    Other(String),
}

/// What the review needs from the app (`MemoryReviewOptions`, without the skill and browsing parts).
pub trait ReviewHost {
    /// `interval()`: reviews per this many turns; 0 or less turns the review off.
    fn interval(&mut self) -> i64 {
        MEMORY_REVIEW_INTERVAL
    }
    fn idle_ms(&mut self) -> u64 {
        MEMORY_REVIEW_IDLE_MS
    }
    fn stopping(&mut self) -> bool;
    /// `profileClients.hasSpare()`.
    fn has_spare(&mut self) -> bool;
    /// `chat(agentId, threadId)`: the messages of the conversation.
    fn chat(&mut self, agent_id: &str, thread_id: Option<&str>) -> Result<Vec<Value>, String>;
    fn turn_active(&mut self, agent_id: &str, thread_id: Option<&str>) -> bool;
    fn append_system_message(
        &mut self,
        agent_id: &str,
        thread_id: Option<&str>,
        message: &Value,
    ) -> Result<(), String>;
    /// `listAgents().find(id)`.
    fn agent(&mut self, agent_id: &str) -> Option<Value>;
    /// `backgroundModel(agent, models(agent))`: `None` when the agent has no model for it.
    fn background_model(&mut self, agent: &Value) -> Result<Option<Value>, String>;
    fn redact(&mut self, text: &str) -> String;
    /// `randomUUID()`.
    fn new_id(&mut self) -> String;
    /// `new Date().toISOString()`.
    fn now_iso(&mut self) -> String;
    /// The logger of the TypeScript (`logger.warn`).
    fn warn(&mut self, _message: &str, _detail: Option<&str>) {}
    /// `#skillLearningOn()`: the host lists skills and the skill learning setting is not `off`.
    fn skill_learning_on(&mut self) -> bool {
        false
    }
    /// `#skillInput(agentId, messages)`: `{ skills, earlierSuggestions, automatic, canCreate }`, or `None`.
    fn skill_input(&mut self, _agent_id: &str, _messages: &[Value]) -> Option<Value> {
        None
    }
    /// `options.browsing.pending(agentId)`: the steps of the user in the agent's browser that no review has read.
    fn browsing_pending(&mut self, _agent_id: &str) -> Vec<Value> {
        Vec::new()
    }
    /// `options.browsing.reviewed(agentId, through)`.
    fn browsing_reviewed(&mut self, _agent_id: &str, _through: f64) {}
}

/// The skill suggestion of a review: the host learns it (`automatic`) or shows it as a question.
#[derive(Debug, Clone, PartialEq)]
pub struct SkillFound {
    pub key: String,
    pub id: u64,
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub turn_id: String,
    /// `SkillReviewSuggestion`: `{ action, skillId?, name, message }`.
    pub suggestion: Value,
    pub excerpt: Vec<Value>,
    pub automatic: bool,
}

/// What the driver has to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Run this review (see the module doc).
    Review(ReviewRequest),
    ArmIdle {
        key: String,
        id: u64,
        ms: u64,
    },
    DisarmIdle {
        key: String,
    },
    /// Cancel the model call of the running review of this conversation, then call `finished`.
    Interrupt {
        key: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewRequest {
    pub key: String,
    pub agent_id: String,
    pub thread_id: Option<String>,
}

/// The result of [`MemoryReview::begin`].
#[derive(Debug, Clone, PartialEq)]
pub enum Begin {
    /// Nothing to ask the model: the review is over (call `finished`).
    Done,
    /// Ask the model: `generateTextWithoutTools(client, withBackgroundEffort(model), prompt, ...)`, then call `complete`.
    Model {
        agent: Value,
        model: Value,
        prompt: String,
    },
}

struct Conversation {
    id: u64,
    key: String,
    agent_id: String,
    thread_id: Option<String>,
    turns: i64,
    cursor: Option<String>,
    held_lines: Vec<Value>,
    idle: bool,
    waiting: bool,
}

struct Running {
    key: String,
    agent_id: String,
}

/// What `begin` keeps for `complete`.
struct Pending {
    key: String,
    id: u64,
    agent_id: String,
    thread_id: Option<String>,
    base: ReviewBase,
    hidden: HashSet<String>,
    memory_enabled: bool,
    skill_input: Option<Value>,
    excerpt: Vec<Value>,
    /// The time of the last browsing step in the prompt.
    browsing_through: Option<f64>,
}

pub struct MemoryReview<F: CursorFile> {
    conversations: Vec<Conversation>,
    running: Option<Running>,
    pending: Option<Pending>,
    cursors: Option<MemoryReviewCursors<F>>,
    next_id: u64,
}

impl<F: CursorFile> MemoryReview<F> {
    pub fn new(cursors: Option<MemoryReviewCursors<F>>) -> Self {
        Self {
            conversations: Vec::new(),
            running: None,
            pending: None,
            cursors,
            next_id: 1,
        }
    }

    pub fn cursors(&mut self) -> Option<&mut MemoryReviewCursors<F>> {
        self.cursors.as_mut()
    }

    /// `running()`: the review is on.
    pub fn is_on<H: ReviewHost>(&self, host: &mut H) -> bool {
        host.interval() > 0
    }

    fn off<H: ReviewHost>(host: &mut H) -> bool {
        host.interval() <= 0
    }

    fn index(&self, key: &str) -> Option<usize> {
        self.conversations.iter().position(|c| c.key == key)
    }

    /// `#conversation(agentId, threadId)`: the known conversation, or a new one that starts at the saved cursor.
    fn conversation(&mut self, agent_id: &str, thread_id: Option<&str>) -> usize {
        let key = conversation_key(agent_id, thread_id);
        if let Some(index) = self.index(&key) {
            return index;
        }
        let cursor = self.cursors.as_mut().and_then(|c| {
            c.load();
            c.get(agent_id, thread_id).map(str::to_string)
        });
        let id = self.next_id;
        self.next_id += 1;
        self.conversations.push(Conversation {
            id,
            key,
            agent_id: agent_id.into(),
            thread_id: thread_id.map(str::to_string),
            turns: 0,
            cursor,
            held_lines: Vec::new(),
            idle: false,
            waiting: false,
        });
        self.conversations.len() - 1
    }

    fn save_cursor(&mut self, key: &str, id: u64) {
        let Some(index) = self.index(key) else { return };
        if self.conversations[index].id != id {
            return;
        }
        let (agent, thread, cursor) = {
            let c = &self.conversations[index];
            (c.agent_id.clone(), c.thread_id.clone(), c.cursor.clone())
        };
        if let Some(cursors) = self.cursors.as_mut() {
            cursors.set(&agent, thread.as_deref(), cursor.as_deref());
        }
    }

    fn stop_idle(&mut self, index: usize, steps: &mut Vec<Step>) {
        let conversation = &mut self.conversations[index];
        if std::mem::take(&mut conversation.idle) {
            steps.push(Step::DisarmIdle {
                key: conversation.key.clone(),
            });
        }
    }

    /// `#flush`: show the held lines once no turn runs.
    fn flush<H: ReviewHost>(&mut self, index: usize, host: &mut H) {
        let (agent, thread) = {
            let c = &self.conversations[index];
            (c.agent_id.clone(), c.thread_id.clone())
        };
        if self.conversations[index].held_lines.is_empty()
            || host.turn_active(&agent, thread.as_deref())
        {
            return;
        }
        let lines = std::mem::take(&mut self.conversations[index].held_lines);
        for line in lines {
            if let Err(error) = host.append_system_message(&agent, thread.as_deref(), &line) {
                host.warn("Could not show the memory review's changes.", Some(&error));
            }
        }
    }

    fn move_cursor(&mut self, index: usize, messages: &[Value]) {
        if let Some(id) = messages
            .last()
            .and_then(|m| m.get("id"))
            .and_then(Value::as_str)
        {
            self.conversations[index].cursor = Some(id.to_string());
        }
    }

    /// `turnEnded(agentId, threadId, counts, memoryCommitted)`.
    pub fn turn_ended<H: ReviewHost>(
        &mut self,
        host: &mut H,
        agent_id: &str,
        thread_id: Option<&str>,
        counts: bool,
        memory_committed: bool,
    ) -> Vec<Step> {
        let mut steps = Vec::new();
        let index = self.conversation(agent_id, thread_id);
        self.stop_idle(index, &mut steps);
        self.flush(index, host);
        if counts && memory_committed {
            self.conversations[index].turns = 0;
            if host.skill_learning_on() {
                return steps;
            }
            let messages = host.chat(agent_id, thread_id).unwrap_or_default();
            self.move_cursor(index, &messages);
            let (key, id) = (
                self.conversations[index].key.clone(),
                self.conversations[index].id,
            );
            self.save_cursor(&key, id);
            return steps;
        }
        if counts {
            self.conversations[index].turns += 1;
        }
        if self.conversations[index].turns >= host.interval() {
            self.start(index, host, &mut steps);
        }
        self.start_waiting(host, &mut steps);
        self.start_idle(index, host, &mut steps);
        steps
    }

    /// `chatCleared(agentId)`.
    pub fn chat_cleared<H: ReviewHost>(&mut self, host: &mut H, agent_id: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        let index = self.conversation(agent_id, None);
        self.stop_idle(index, &mut steps);
        self.flush(index, host);
        self.start(index, host, &mut steps);
        steps
    }

    /// `threadClosed(agentId, threadId)`.
    pub fn thread_closed<H: ReviewHost>(
        &mut self,
        host: &mut H,
        agent_id: &str,
        thread_id: &str,
    ) -> Vec<Step> {
        let mut steps = Vec::new();
        let Some(index) = self.index(&conversation_key(agent_id, Some(thread_id))) else {
            return steps;
        };
        self.stop_idle(index, &mut steps);
        self.flush(index, host);
        if self.conversations[index].turns > 0 {
            self.start(index, host, &mut steps);
        }
        steps
    }

    /// `forgetThread(agentId, threadId)`.
    pub fn forget_thread(&mut self, agent_id: &str, thread_id: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        let key = conversation_key(agent_id, Some(thread_id));
        if let Some(index) = self.index(&key) {
            self.stop_idle(index, &mut steps);
            self.conversations.remove(index);
        }
        if self.running.as_ref().is_some_and(|r| r.key == key) {
            steps.push(Step::Interrupt { key });
        }
        if let Some(cursors) = self.cursors.as_mut() {
            cursors.set(agent_id, Some(thread_id), None);
        }
        steps
    }

    /// `cancel(agentId)`.
    pub fn cancel(&mut self, agent_id: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        while let Some(index) = self
            .conversations
            .iter()
            .position(|c| c.agent_id == agent_id)
        {
            self.stop_idle(index, &mut steps);
            self.conversations.remove(index);
        }
        if let Some(running) = self.running.as_ref().filter(|r| r.agent_id == agent_id) {
            steps.push(Step::Interrupt {
                key: running.key.clone(),
            });
        }
        if let Some(cursors) = self.cursors.as_mut() {
            cursors.forget_agent(agent_id);
        }
        steps
    }

    /// `dispose()`.
    pub fn dispose(&mut self) {
        self.running = None;
        self.pending = None;
        self.conversations.clear();
    }

    fn start_idle<H: ReviewHost>(&mut self, index: usize, host: &mut H, steps: &mut Vec<Step>) {
        if self.conversations[index].turns < MEMORY_REVIEW_IDLE_TURNS
            || Self::off(host)
            || host.stopping()
        {
            return;
        }
        let conversation = &mut self.conversations[index];
        conversation.idle = true;
        steps.push(Step::ArmIdle {
            key: conversation.key.clone(),
            id: conversation.id,
            ms: host.idle_ms(),
        });
    }

    /// The idle timer of `Step::ArmIdle` fired.
    pub fn idle_fired<H: ReviewHost>(&mut self, host: &mut H, key: &str, id: u64) -> Vec<Step> {
        let mut steps = Vec::new();
        let Some(index) = self.index(key) else {
            return steps;
        };
        if self.conversations[index].id != id {
            return steps;
        }
        self.conversations[index].idle = false;
        if self.conversations[index].turns < MEMORY_REVIEW_IDLE_TURNS {
            return steps;
        }
        let (agent, thread) = (
            self.conversations[index].agent_id.clone(),
            self.conversations[index].thread_id.clone(),
        );
        if host.turn_active(&agent, thread.as_deref()) {
            return steps;
        }
        self.start(index, host, &mut steps);
        steps
    }

    fn start<H: ReviewHost>(&mut self, index: usize, host: &mut H, steps: &mut Vec<Step>) {
        if Self::off(host) || host.stopping() {
            return;
        }
        if self.running.is_some() || !host.has_spare() {
            self.conversations[index].waiting = true;
            return;
        }
        let conversation = &mut self.conversations[index];
        conversation.waiting = false;
        self.running = Some(Running {
            key: conversation.key.clone(),
            agent_id: conversation.agent_id.clone(),
        });
        steps.push(Step::Review(ReviewRequest {
            key: conversation.key.clone(),
            agent_id: conversation.agent_id.clone(),
            thread_id: conversation.thread_id.clone(),
        }));
    }

    fn start_waiting<H: ReviewHost>(&mut self, host: &mut H, steps: &mut Vec<Step>) {
        if self.running.is_some() {
            return;
        }
        if let Some(index) = self.conversations.iter().position(|c| c.waiting) {
            self.start(index, host, steps);
        }
    }

    /// The review of this conversation is over (done, failed or interrupted): the next waiting one may start.
    pub fn finished<H: ReviewHost>(&mut self, host: &mut H, key: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        if self.running.as_ref().is_some_and(|r| r.key == key) {
            self.running = None;
        }
        self.pending = None;
        self.start_waiting(host, &mut steps);
        steps
    }

    fn fail<H: ReviewHost>(
        &mut self,
        host: &mut H,
        request: &ReviewRequest,
        id: u64,
        failure: ReviewFailure,
    ) {
        if let ReviewFailure::Other(detail) = &failure {
            host.warn("Could not review the agent's memories.", Some(detail));
        }
        self.save_cursor(&request.key, id);
    }

    /// The part of `#review` up to the model call.
    pub fn begin<H, B, MH>(
        &mut self,
        host: &mut H,
        memories: &mut AgentMemories<B, MH>,
        request: &ReviewRequest,
    ) -> Begin
    where
        H: ReviewHost,
        B: MemoryBackend,
        MH: MemoryHost,
    {
        let Some(index) = self.index(&request.key) else {
            return Begin::Done;
        };
        let id = self.conversations[index].id;
        let (agent_id, thread_id) = (request.agent_id.as_str(), request.thread_id.as_deref());
        let messages = match host.chat(agent_id, thread_id) {
            Ok(m) => m,
            Err(e) => {
                self.fail(host, request, id, ReviewFailure::Other(e));
                return Begin::Done;
            }
        };
        let before = (
            self.conversations[index].turns,
            self.conversations[index].cursor.clone(),
        );
        self.conversations[index].turns = 0;
        let excerpt = review_excerpt(&messages, self.conversations[index].cursor.as_deref());
        self.move_cursor(index, &messages);
        if !excerpt
            .iter()
            .any(|m| m.get("author").and_then(Value::as_str) == Some("user"))
        {
            self.save_cursor(&request.key, id);
            return Begin::Done;
        }
        let Some(agent) = host.agent(agent_id) else {
            return Begin::Done;
        };
        if host.stopping() {
            return Begin::Done;
        }
        let memory_enabled = agent.get("memory").and_then(Value::as_bool) != Some(false);
        if !memory_enabled && !host.skill_learning_on() {
            self.save_cursor(&request.key, id);
            return Begin::Done;
        }
        let model = match host.background_model(&agent) {
            Ok(m) => m,
            Err(e) => {
                self.fail(host, request, id, ReviewFailure::Other(e));
                return Begin::Done;
            }
        };
        if host.stopping() {
            return Begin::Done;
        }
        let Some(model) = model else {
            self.save_cursor(&request.key, id);
            return Begin::Done;
        };
        if !host.has_spare() {
            let conversation = &mut self.conversations[index];
            conversation.turns += before.0;
            conversation.cursor = before.1;
            conversation.waiting = true;
            return Begin::Done;
        }
        let base = match memories.review_base(agent_id) {
            Ok(b) => b,
            Err(e) => {
                self.fail(host, request, id, ReviewFailure::Other(e.message));
                return Begin::Done;
            }
        };
        let mut hidden = HashSet::new();
        let mut shown = base.clone();
        for entry in &mut shown.memories {
            let text = host.redact(&entry.memory.text);
            if text != entry.memory.text {
                hidden.insert(entry.memory.id.clone());
            }
            entry.memory.text = text;
        }
        let skill_input = host.skill_input(agent_id, &messages);
        if !memory_enabled && skill_input.is_none() {
            self.save_cursor(&request.key, id);
            return Begin::Done;
        }
        let mut base_json = serde_json::to_value(&shown).unwrap_or(Value::Null);
        if !memory_enabled && let Some(memories) = base_json.get_mut("memories") {
            *memories = json!([]);
        }
        let lines: Vec<Value> = excerpt.iter().map(|m| redacted_message(m, host)).collect();
        let browsing: Vec<Value> = if memory_enabled { host.browsing_pending(agent_id) } else { Vec::new() };
        let browsing_through = browsing.last().and_then(|step| step.get("at")).and_then(Value::as_f64);
        let steps: Vec<Value> = browsing.iter().map(|step| redacted_step(step, host)).collect();
        let prompt = memory_review_prompt(&agent, &base_json, &lines, skill_input.as_ref().unwrap_or(&Value::Null), &steps);
        self.pending = Some(Pending {
            key: request.key.clone(),
            id,
            agent_id: agent_id.to_string(),
            thread_id: request.thread_id.clone(),
            base,
            hidden,
            memory_enabled,
            skill_input,
            excerpt,
            browsing_through,
        });
        Begin::Model {
            agent,
            model,
            prompt,
        }
    }

    /// The part of `#review` after the model call. `answer` is the text of the model, or why the call failed. The
    /// accepted skill suggestion, if any, is returned for the host to learn or to show.
    pub fn complete<H, B, MH>(
        &mut self,
        host: &mut H,
        memories: &mut AgentMemories<B, MH>,
        request: &ReviewRequest,
        answer: Result<String, ReviewFailure>,
    ) -> Option<SkillFound>
    where
        H: ReviewHost,
        B: MemoryBackend,
        MH: MemoryHost,
    {
        let pending = self.pending.take().filter(|p| p.key == request.key)?;
        let id = pending.id;
        let answer = match answer {
            Ok(a) => a,
            Err(failure) => {
                self.fail(host, request, id, failure);
                return None;
            }
        };
        let decoded = extract_json_object(&answer).and_then(|json| decode_operations(&json).map(|ops| (json, ops)));
        let (json, operations) = match decoded {
            Ok(decoded) => decoded,
            Err(e) => {
                self.fail(host, request, id, ReviewFailure::Other(e));
                return None;
            }
        };
        if let Some(through) = pending.browsing_through {
            host.browsing_reviewed(&pending.agent_id, through);
        }
        let operations: Vec<ReviewOperation> = operations
            .into_iter()
            .filter(|op| {
                pending.memory_enabled
                    && match op {
                        ReviewOperation::Add { .. } => true,
                        ReviewOperation::Update { memory_id, .. } | ReviewOperation::Forget { memory_id } => {
                            !pending.hidden.contains(memory_id)
                        }
                    }
            })
            .collect();
        let suggestion = pending
            .skill_input
            .as_ref()
            .and_then(|input| reviewed_suggestion(&json, input, &pending.excerpt));
        if host.stopping() {
            return None;
        }
        if operations.is_empty() && suggestion.is_none() {
            self.save_cursor(&request.key, id);
            return None;
        }
        host.agent(&pending.agent_id)?;
        let turn_id = format!("{REVIEW_TURN_PREFIX}{}", host.new_id());
        let changes = if operations.is_empty() {
            Vec::new()
        } else {
            match memories.apply_review(&pending.agent_id, &pending.base, &operations, &turn_id) {
                Ok(c) => c,
                Err(e) => {
                    self.fail(host, request, id, ReviewFailure::Other(e.message));
                    return None;
                }
            }
        };
        self.save_cursor(&request.key, id);
        let found = suggestion.map(|suggestion| SkillFound {
            key: request.key.clone(),
            id,
            agent_id: pending.agent_id.clone(),
            thread_id: pending.thread_id.clone(),
            turn_id: turn_id.clone(),
            suggestion,
            excerpt: pending.excerpt.clone(),
            automatic: pending.skill_input.as_ref().and_then(|input| input.get("automatic")).and_then(Value::as_bool) == Some(true),
        });
        let now = host.now_iso();
        let redact_all = |text: &str| text.to_string();
        let mut lines = Vec::new();
        // the redaction of the changes message goes through the host, as `options.redact` does
        let redacted: Vec<_> = changes
            .iter()
            .map(|c| {
                let mut c = c.clone();
                c.text = host.redact(&c.text);
                c.previous_text = c.previous_text.as_ref().map(|p| host.redact(p));
                c
            })
            .collect();
        if let Some(line) = memory_changes_message(&turn_id, &redacted, &redact_all, &now) {
            lines.push(line);
        }
        if host.turn_active(&pending.agent_id, pending.thread_id.as_deref()) {
            // the lines belong to the conversation object of this review: when it was forgotten they are dropped
            if let Some(index) = self
                .index(&request.key)
                .filter(|i| self.conversations[*i].id == id)
            {
                self.conversations[index].held_lines.extend(lines);
            }
            return found;
        }
        for line in lines {
            if let Err(e) =
                host.append_system_message(&pending.agent_id, pending.thread_id.as_deref(), &line)
            {
                self.fail(host, request, id, ReviewFailure::Other(e));
                return found;
            }
        }
        found
    }

    /// Shows a line of the review of `found`: held while a turn of its conversation runs, else appended.
    pub fn show_line<H: ReviewHost>(&mut self, host: &mut H, found: &SkillFound, line: Value) {
        if host.turn_active(&found.agent_id, found.thread_id.as_deref()) {
            if let Some(index) = self.index(&found.key).filter(|i| self.conversations[*i].id == found.id) {
                self.conversations[index].held_lines.push(line);
            }
            return;
        }
        if let Err(error) = host.append_system_message(&found.agent_id, found.thread_id.as_deref(), &line) {
            host.warn("Could not show the memory review's changes.", Some(&error));
        }
    }
}

fn trimmed_within(value: Option<&Value>, limit: usize) -> Option<String> {
    let text = js_trim(value?.as_str()?);
    (!text.is_empty() && utf16_len(text) <= limit).then(|| text.to_string())
}

/// `Schema.decodeUnknownEffect(SkillReviewResult)(json)` and `acceptedSuggestion(skill, skills, canCreate)`; an update
/// of a skill that the excerpt already shows as saved is dropped.
fn reviewed_suggestion(json: &Map<String, Value>, input: &Value, excerpt: &[Value]) -> Option<Value> {
    let skill = json.get("skill").filter(|skill| !skill.is_null())?;
    let action = skill.get("action").and_then(Value::as_str).filter(|a| matches!(*a, "create" | "update"))?;
    skill
        .get("signal")
        .and_then(Value::as_str)
        .filter(|signal| matches!(*signal, "correction" | "technique" | "outdated_skill"))?;
    let skill_id = match skill.get("skillId") {
        None => None,
        Some(Value::String(id)) => Some(id.clone()),
        Some(_) => return None,
    };
    let mut decoded = json!({
        "action": action,
        "name": trimmed_within(skill.get("name"), SKILL_NAME_CHARACTERS)?,
        "message": trimmed_within(skill.get("message"), SKILL_SUGGESTION_CHARACTERS)?,
    });
    if let Some(skill_id) = skill_id {
        decoded["skillId"] = json!(skill_id);
    }
    let skills = input.get("skills").and_then(Value::as_array).cloned().unwrap_or_default();
    let can_create = input.get("canCreate").and_then(Value::as_bool) == Some(true);
    let accepted = accepted_suggestion(&decoded, &skills, can_create);
    if !accepted.is_object() {
        return None;
    }
    let saved_in_excerpt = accepted.get("action").and_then(Value::as_str) == Some("update")
        && excerpt.iter().any(|message| {
            !is_review_turn(message.get("turnId").and_then(Value::as_str))
                && skill_event_id(message) == accepted.get("skillId").and_then(Value::as_str)
        });
    (!saved_in_excerpt).then_some(accepted)
}

/// The skill id of a `skillConversationEvent(message)` line.
fn skill_event_id(message: &Value) -> Option<&str> {
    let is = |key: &str, value: &str| message.get(key).and_then(Value::as_str) == Some(value);
    if !(is("author", "system") && is("source", "system") && is("status", "completed")) {
        return None;
    }
    let rest = message.get("itemType").and_then(Value::as_str)?.strip_prefix("skill-event:")?;
    let parts: Vec<&str> = rest.split(':').collect();
    match parts[..] {
        ["created" | "revised" | "installed", skill_id, _] if !skill_id.is_empty() => Some(skill_id),
        _ => None,
    }
}

/// `skillSuggestionMessage(turnId, suggestion, redact)`: the question to save the skill.
pub fn skill_suggestion_message(turn_id: &str, suggestion: &Value, created_at: &str, redact: &mut dyn FnMut(&str) -> String) -> Value {
    let text = |key: &str| suggestion.get(key).and_then(Value::as_str).unwrap_or_default();
    let item_type = match (text("action"), text("skillId")) {
        ("update", skill_id) if !skill_id.is_empty() => format!("skill-suggestion:update:{skill_id}"),
        _ => "skill-suggestion:create".to_string(),
    };
    let name = String::from_utf16_lossy(&redact(text("name")).encode_utf16().take(SKILL_SUGGESTION_NAME_CHARACTERS).collect::<Vec<u16>>());
    json!({
        "id": format!("{turn_id}:skill-suggestion"),
        "turnId": turn_id,
        "author": "system",
        "source": "system",
        "status": "completed",
        "createdAt": created_at,
        "itemType": item_type,
        "text": redact(text("message")),
        "skillSuggestion": { "name": name },
    })
}

/// `redactedStep(step, redact)`: the path, the title and the name of a browsing step.
fn redacted_step<H: ReviewHost>(step: &Value, host: &mut H) -> Value {
    let mut out = step.clone();
    if let Some(map) = out.as_object_mut() {
        for key in ["path", "title", "name"] {
            if let Some(text) = map.get(key).and_then(Value::as_str) {
                let redacted = host.redact(text);
                map.insert(key.into(), Value::String(redacted));
            }
        }
    }
    out
}

/// `redactedMessage(message, redact)`.
fn redacted_message<H: ReviewHost>(message: &Value, host: &mut H) -> Value {
    let mut out = message.clone();
    let Some(map) = out.as_object_mut() else {
        return out;
    };
    if let Some(text) = map.get("text").and_then(Value::as_str) {
        let redacted = host.redact(text);
        map.insert("text".into(), Value::String(redacted));
    }
    if let Some(trace) = map.get_mut("trace").and_then(Value::as_object_mut)
        && let Some(steps) = trace.get_mut("steps").and_then(Value::as_array_mut)
    {
        for step in steps {
            let Some(step) = step.as_object_mut() else {
                continue;
            };
            for key in ["text", "command", "error"] {
                if let Some(text) = step.get(key).and_then(Value::as_str) {
                    let redacted = host.redact(text);
                    step.insert(key.into(), Value::String(redacted));
                }
            }
        }
    }
    out
}

fn is_context_reset(message: &Value) -> bool {
    let is = |key: &str, value: &str| message.get(key).and_then(Value::as_str) == Some(value);
    is("author", "system")
        && is("source", "system")
        && is("status", "completed")
        && is("itemType", CONTEXT_RESET_ITEM_TYPE)
}

/// `reviewExcerpt(messages, cursor)`: the messages after the cursor (or the last context reset), without trailing resets.
pub fn review_excerpt(messages: &[Value], cursor: Option<&str>) -> Vec<Value> {
    let mut end = messages.len();
    while end > 0 && is_context_reset(&messages[end - 1]) {
        end -= 1;
    }
    let mut start = 0;
    for index in (0..end).rev() {
        let message = &messages[index];
        if cursor.is_some_and(|c| message.get("id").and_then(Value::as_str) == Some(c))
            || is_context_reset(message)
        {
            start = index + 1;
            break;
        }
    }
    messages[start..end].to_vec()
}

/// `extractJsonObject(response)` of `structured-output.ts`.
pub fn extract_json_object(response: &str) -> Result<Map<String, Value>, String> {
    let fail = || "The provider returned no JSON object.".to_string();
    let trimmed = js_trim(response);
    let unfenced = match trimmed.strip_prefix("```") {
        Some(rest) => {
            let rest = rest.strip_prefix("json").unwrap_or(rest);
            js_trim(rest).to_string()
        }
        None => trimmed.to_string(),
    };
    let unfenced = match unfenced.strip_suffix("```") {
        Some(rest) => js_trim(rest).to_string(),
        None => unfenced,
    };
    let candidate = if unfenced.starts_with('{') {
        unfenced.clone()
    } else {
        balanced_object(&unfenced).unwrap_or(unfenced)
    };
    match serde_json::from_str::<Value>(&candidate) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(fail()),
    }
}

fn balanced_object(value: &str) -> Option<String> {
    let start = value.find('{')?;
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (offset, character) in value[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(value[start..start + offset + 1].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// `MemoryReviewResult`: `{ operations: [...] }` with at most 20 valid operations. A text is trimmed, then it must not be
/// empty and fit 500 characters.
pub fn decode_operations(json: &Map<String, Value>) -> Result<Vec<ReviewOperation>, String> {
    let invalid = |what: &str| format!("The review answer is not valid: {what}.");
    let Some(Value::Array(items)) = json.get("operations") else {
        return Err(invalid("operations is missing"));
    };
    if items.len() > REVIEW_OPERATION_LIMIT {
        return Err(invalid("too many operations"));
    }
    let text = |item: &Value| -> Result<String, String> {
        let raw = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("text"))?;
        let trimmed = js_trim(raw);
        if trimmed.is_empty() || utf16_len(trimmed) > AGENT_MEMORY_TEXT {
            return Err(invalid("text"));
        }
        Ok(trimmed.to_string())
    };
    let memory_id = |item: &Value| -> Result<String, String> {
        let id = item
            .get("memoryId")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("memoryId"))?;
        if id.is_empty() || utf16_len(id) > IDENTIFIER_MAX {
            return Err(invalid("memoryId"));
        }
        Ok(id.to_string())
    };
    let site = |item: &Value| -> Result<Option<String>, String> {
        match item.get("site") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if utf16_len(s) <= SITE_MAX => Ok(Some(s.clone())),
            _ => Err(invalid("site")),
        }
    };
    let mut out = Vec::new();
    for item in items {
        out.push(match item.get("type").and_then(Value::as_str) {
            Some("add") => {
                let inclusion = item
                    .get("inclusion")
                    .and_then(Value::as_str)
                    .filter(|i| matches!(*i, "essential" | "searchable"));
                ReviewOperation::Add {
                    text: text(item)?,
                    inclusion: inclusion.ok_or_else(|| invalid("inclusion"))?.to_string(),
                    site: site(item)?,
                }
            }
            Some("update") => ReviewOperation::Update {
                memory_id: memory_id(item)?,
                text: text(item)?,
                site: site(item)?,
            },
            Some("forget") => ReviewOperation::Forget {
                memory_id: memory_id(item)?,
            },
            _ => return Err(invalid("type")),
        });
    }
    Ok(out)
}

/// A review turn id (`isReviewTurn`).
pub fn is_review_turn(turn_id: Option<&str>) -> bool {
    turn_id.is_some_and(|t| t.starts_with(REVIEW_TURN_PREFIX))
}

/// The line that the TypeScript shows for a memory-only review answer: `json!` of the operations for a test.
pub fn operations_json(operations: &[ReviewOperation]) -> Value {
    json!(
        operations
            .iter()
            .map(|op| match op {
                ReviewOperation::Add {
                    text,
                    inclusion,
                    site,
                } => json!({ "type": "add", "text": text, "inclusion": inclusion, "site": site }),
                ReviewOperation::Update {
                    memory_id,
                    text,
                    site,
                } => json!({ "type": "update", "memoryId": memory_id, "text": text, "site": site }),
                ReviewOperation::Forget { memory_id } =>
                    json!({ "type": "forget", "memoryId": memory_id }),
            })
            .collect::<Vec<_>>()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::cursors::FsCursorFile;

    #[derive(Default)]
    struct Host {
        interval: i64,
        spare: bool,
        active: bool,
        stopping: bool,
        messages: Vec<Value>,
        appended: Vec<Value>,
    }

    impl ReviewHost for Host {
        fn interval(&mut self) -> i64 {
            self.interval
        }
        fn stopping(&mut self) -> bool {
            self.stopping
        }
        fn has_spare(&mut self) -> bool {
            self.spare
        }
        fn chat(&mut self, _: &str, _: Option<&str>) -> Result<Vec<Value>, String> {
            Ok(self.messages.clone())
        }
        fn turn_active(&mut self, _: &str, _: Option<&str>) -> bool {
            self.active
        }
        fn append_system_message(
            &mut self,
            _: &str,
            _: Option<&str>,
            message: &Value,
        ) -> Result<(), String> {
            self.appended.push(message.clone());
            Ok(())
        }
        fn agent(&mut self, id: &str) -> Option<Value> {
            Some(json!({ "id": id, "name": "Agent" }))
        }
        fn background_model(&mut self, _: &Value) -> Result<Option<Value>, String> {
            Ok(Some(json!({ "id": "m" })))
        }
        fn redact(&mut self, text: &str) -> String {
            text.to_string()
        }
        fn new_id(&mut self) -> String {
            "id".into()
        }
        fn now_iso(&mut self) -> String {
            "2026-01-01T00:00:00.000Z".into()
        }
    }

    fn host() -> Host {
        Host {
            interval: 3,
            spare: true,
            ..Host::default()
        }
    }

    fn review() -> MemoryReview<FsCursorFile> {
        MemoryReview::new(None)
    }

    fn reviews(steps: &[Step]) -> Vec<&ReviewRequest> {
        steps
            .iter()
            .filter_map(|s| {
                if let Step::Review(r) = s {
                    Some(r)
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn a_review_starts_after_the_interval_and_one_runs_at_a_time() {
        let (mut review, mut host) = (review(), host());
        assert!(
            review
                .turn_ended(&mut host, "a", None, true, false)
                .is_empty()
        );
        assert!(
            review
                .turn_ended(&mut host, "a", None, true, false)
                .is_empty()
        );
        let steps = review.turn_ended(&mut host, "a", None, true, false);
        assert_eq!(reviews(&steps).len(), 1, "{steps:?}");
        let key = reviews(&steps)[0].key.clone();
        // the idle timer is armed for the conversation that has 3 turns
        assert!(
            steps.iter().any(|s| matches!(
                s,
                Step::ArmIdle {
                    ms: MEMORY_REVIEW_IDLE_MS,
                    ..
                }
            )),
            "{steps:?}"
        );
        // another conversation reaches the interval while the first review runs: it waits
        for _ in 0..3 {
            let steps = review.turn_ended(&mut host, "b", None, true, false);
            assert!(reviews(&steps).is_empty());
        }
        let steps = review.finished(&mut host, &key);
        assert_eq!(reviews(&steps).len(), 1);
        assert_eq!(reviews(&steps)[0].agent_id, "b");
    }

    #[test]
    fn a_turn_that_committed_memory_resets_the_count_and_moves_the_cursor() {
        let (mut review, mut host) = (review(), host());
        host.messages = vec![json!({ "id": "m1", "author": "user", "text": "hi" })];
        review.turn_ended(&mut host, "a", None, true, false);
        review.turn_ended(&mut host, "a", None, true, true);
        assert_eq!(review.conversations[0].turns, 0);
        assert_eq!(review.conversations[0].cursor.as_deref(), Some("m1"));
        assert!(!review.conversations[0].idle);
    }

    #[test]
    fn the_idle_timer_starts_a_review_unless_a_turn_runs() {
        let (mut review, mut host) = (
            review(),
            Host {
                interval: 20,
                spare: true,
                ..Host::default()
            },
        );
        let mut armed = None;
        for _ in 0..3 {
            for step in review.turn_ended(&mut host, "a", None, true, false) {
                if let Step::ArmIdle { key, id, .. } = step {
                    armed = Some((key, id));
                }
            }
        }
        let (key, id) = armed.expect("armed after 3 turns");
        host.active = true;
        assert!(
            review.idle_fired(&mut host, &key, id).is_empty(),
            "a running turn keeps the review back"
        );
        let steps = review.idle_fired(&mut host, &key, id);
        assert!(steps.is_empty());
        host.active = false;
        let steps = review.idle_fired(&mut host, &key, id);
        assert_eq!(reviews(&steps).len(), 1);
        // a stale timer (another conversation object) does nothing
        assert!(review.idle_fired(&mut host, &key, id + 99).is_empty());
    }

    #[test]
    fn no_spare_client_or_review_off_or_stopping_hold_the_review_back() {
        let (mut review, mut host) = (review(), host());
        host.spare = false;
        for _ in 0..3 {
            review.turn_ended(&mut host, "a", None, true, false);
        }
        assert!(review.conversations[0].waiting);
        host.spare = true;
        let steps = review.turn_ended(&mut host, "a", None, false, false);
        assert_eq!(
            reviews(&steps).len(),
            1,
            "a waiting review starts at the next event"
        );
        let mut off = Host {
            interval: 0,
            spare: true,
            ..Host::default()
        };
        let mut review = self::tests::review();
        for _ in 0..5 {
            assert!(
                review
                    .turn_ended(&mut off, "a", None, true, false)
                    .is_empty()
            );
        }
        let mut stopping = Host {
            interval: 1,
            spare: true,
            stopping: true,
            ..Host::default()
        };
        assert!(
            self::tests::review()
                .turn_ended(&mut stopping, "a", None, true, false)
                .is_empty()
        );
    }

    #[test]
    fn forget_thread_and_cancel_interrupt_the_running_review() {
        let (mut review, mut host) = (review(), host());
        let steps = review.chat_cleared(&mut host, "a");
        let key = reviews(&steps)[0].key.clone();
        let steps = review.cancel("a");
        assert!(
            steps.contains(&Step::Interrupt { key: key.clone() }),
            "{steps:?}"
        );
        assert!(review.conversations.is_empty());
        assert!(review.finished(&mut host, &key).is_empty());
        let steps = review.thread_closed(&mut host, "a", "t1");
        assert!(steps.is_empty(), "an unknown thread is ignored");
        review.turn_ended(&mut host, "a", Some("t1"), true, false);
        let steps = review.thread_closed(&mut host, "a", "t1");
        assert_eq!(
            reviews(&steps).len(),
            1,
            "a closed thread with turns is reviewed once"
        );
        let steps = review.forget_thread("a", "t1");
        assert!(steps.iter().any(|s| matches!(s, Step::Interrupt { .. })));
    }

    #[test]
    fn held_lines_are_shown_when_the_turn_ends() {
        let (mut review, mut host) = (review(), host());
        review.turn_ended(&mut host, "a", None, false, false);
        review.conversations[0]
            .held_lines
            .push(json!({ "id": "line" }));
        host.active = true;
        review.turn_ended(&mut host, "a", None, false, false);
        assert!(host.appended.is_empty());
        host.active = false;
        review.turn_ended(&mut host, "a", None, false, false);
        assert_eq!(host.appended, [json!({ "id": "line" })]);
    }

    #[test]
    fn the_excerpt_starts_after_the_cursor_or_the_last_context_reset() {
        let reset = json!({ "id": "r", "author": "system", "source": "system", "status": "completed", "itemType": "context-reset" });
        let m = |id: &str| json!({ "id": id, "author": "user" });
        let all = vec![m("1"), m("2"), reset.clone(), m("3"), m("4"), reset.clone()];
        let ids = |v: Vec<Value>| {
            v.iter()
                .map(|m| m["id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(review_excerpt(&all, None)), ["3", "4"]);
        assert_eq!(ids(review_excerpt(&all, Some("3"))), ["4"]);
        assert_eq!(ids(review_excerpt(&all[..2], Some("1"))), ["2"]);
        assert_eq!(ids(review_excerpt(&all[..2], Some("gone"))), ["1", "2"]);
    }

    #[test]
    fn json_objects_are_found_in_the_model_answer() {
        let ok = |text: &str| extract_json_object(text).map(|m| Value::Object(m).to_string());
        assert_eq!(ok("{\"a\":1}").unwrap(), "{\"a\":1}");
        assert_eq!(ok("```json\n{\"a\":1}\n```").unwrap(), "{\"a\":1}");
        assert_eq!(
            ok("Here it is: {\"a\":{\"b\":\"}\"}} thanks").unwrap(),
            "{\"a\":{\"b\":\"}\"}}"
        );
        assert!(ok("no json").is_err() && ok("[1]").is_err() && ok("{\"a\":").is_err());
    }

    #[test]
    fn operations_are_checked_like_the_schema() {
        let decode = |v: Value| decode_operations(v.as_object().unwrap());
        let ok = decode(json!({ "operations": [
            { "type": "add", "text": "  likes tea ", "inclusion": "searchable", "site": null },
            { "type": "update", "memoryId": "m1", "text": "x", "site": "docs.rs", "extra": 1 },
            { "type": "forget", "memoryId": "m2" },
        ] }))
        .unwrap();
        assert_eq!(
            ok[0],
            ReviewOperation::Add {
                text: "likes tea".into(),
                inclusion: "searchable".into(),
                site: None
            }
        );
        assert_eq!(ok.len(), 3);
        for bad in [
            json!({}),
            json!({ "operations": "x" }),
            json!({ "operations": [{ "type": "add", "text": "  ", "inclusion": "essential" }] }),
            json!({ "operations": [{ "type": "add", "text": "a", "inclusion": "automatic" }] }),
            json!({ "operations": [{ "type": "forget", "memoryId": "" }] }),
            json!({ "operations": [{ "type": "other" }] }),
            json!({ "operations": (0..21).map(|_| json!({ "type": "forget", "memoryId": "m" })).collect::<Vec<_>>() }),
            json!({ "operations": [{ "type": "add", "text": "a".repeat(501), "inclusion": "essential" }] }),
        ] {
            assert!(decode(bad.clone()).is_err(), "{bad}");
        }
    }
}
