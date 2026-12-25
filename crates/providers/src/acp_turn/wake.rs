//! A turn of the Antigravity CLI and the work that goes on after its prompt ended (`acp_facade/wake.rs`).
use super::*;
use crate::codex::is_turn_context_block;

/// `ownReply`: what the agent says while no prompt is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnReply {
    /// Only that a step ended.
    Reported,
    /// It works or writes.
    Open,
    /// Its reply is over.
    Ended,
}

/// What still runs when the prompt of a turn ended.
#[derive(Debug, Default)]
pub struct WorkLeft {
    /// A step is still in progress.
    pub any: bool,
    /// [`TurnMapper::running_commands`].
    pub commands: Vec<String>,
    /// The names of these commands by their id.
    pub names: Vec<(String, String)>,
    /// The commands of an earlier turn that still run.
    pub earlier: Vec<String>,
}

/// `selfWakeTools`: a step that starts work of its own, which wakes the agent when it ends.
fn starts_helper() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| Regex::new(r"\b(?:start|invoke)_subagent\b|^(?:Run(?:ning)? )?schedule\??$").expect("regex"))
}

fn has_status(item: &Map<String, Value>, status: &str) -> bool {
    item.get("status").and_then(Value::as_str) == Some(status)
}

/// `ownReplyStep`.
pub fn own_reply_step(update: &Value) -> Option<OwnReply> {
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "tool_call_update" => {
            matches!(update.get("status").and_then(Value::as_str), Some("completed" | "failed")).then_some(OwnReply::Reported)
        }
        "agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "plan" => Some(OwnReply::Open),
        _ => None,
    }
}

impl TurnMapper {
    /// A turn for work that went on after the last prompt. `prompted`: a prompt of the app asks for its result; else the
    /// agent goes on by itself.
    pub fn new_wake(options: TurnOptions, prompted: bool) -> Self {
        Self { wake: true, before_echo: prompted.then(Vec::new), awaits_commands: !prompted, ..Self::new(options) }
    }

    pub fn is_wake(&self) -> bool {
        self.wake
    }

    /// Commands that an earlier turn left: the agent reports their end only with the id.
    pub fn know_commands(&mut self, names: &[(String, String)]) {
        for (id, name) in names {
            Self::remember(&mut self.tool_names, id, name);
            Self::remember(&mut self.tool_kinds, id, "execute");
        }
    }

    /// `awaitingCommands`: the prompt of the turn ended, and the turn waits for a command of the agent.
    pub fn await_commands(&mut self, waits: bool) {
        self.awaits_commands = waits;
        if waits {
            self.own_reply = None;
            self.answer_paused = true;
        }
    }

    pub fn awaits_commands(&self) -> bool {
        self.awaits_commands
    }

    pub fn own_reply(&self) -> Option<OwnReply> {
        self.own_reply
    }

    /// No step other than a command still runs.
    pub fn only_commands_run(&self) -> bool {
        self.tool_items.iter().all(|(_, item)| item.get("toolKind").and_then(Value::as_str) == Some("execute"))
    }

    pub(super) fn note_own_reply(&mut self, update: &Value) {
        let step = own_reply_step(update).filter(|_| self.awaits_commands);
        if step == Some(OwnReply::Open) || (step.is_some() && self.own_reply.is_none()) {
            self.own_reply = step;
        }
    }

    pub(super) fn end_own_reply(&mut self) {
        if self.awaits_commands && self.own_reply == Some(OwnReply::Open) {
            self.own_reply = Some(OwnReply::Ended);
        }
    }

    /// `beforeWakeEcho`: the agent repeats the prompt that asks for the result before it answers. What it says before that
    /// is a reply to itself, and it says it again.
    pub(super) fn waits_for_echo(&mut self, update: &Value, kind: &str, out: &mut Vec<Notification>) -> bool {
        if self.before_echo.is_none() {
            return false;
        }
        if kind == "user_message_chunk" {
            if update.pointer("/content/text").and_then(Value::as_str).is_some_and(is_turn_context_block) {
                self.before_echo = None;
            }
            return true;
        }
        if STATE_UPDATES.contains(&kind) || kind == "tool_call_update" {
            return true;
        }
        if kind == "tool_call" {
            self.release_before_echo(out);
            return false;
        }
        self.answered = true;
        self.before_echo.get_or_insert_default().push(update.clone());
        true
    }

    /// `#releaseBeforeWakeEcho`: the agent does not repeat the prompt, so what it said is its answer.
    pub(super) fn release_before_echo(&mut self, out: &mut Vec<Notification>) {
        for update in self.before_echo.take().unwrap_or_default() {
            let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("").to_string();
            self.apply_turn_update(&update, &kind, out);
        }
    }

    /// `#backgroundCommands`: the commands that still run and whose end wakes the agent.
    pub fn running_commands(&self) -> Vec<String> {
        let failed = self.provider_error.is_some() || self.failure_at.is_some() || acp_gemini::answer_is_failure(&self.text);
        if self.stopped || failed {
            return Vec::new();
        }
        let waits = |item: &Map<String, Value>| {
            item.get("toolKind").and_then(Value::as_str) == Some("execute")
                && has_status(item, "in_progress")
                && item.get("arguments").and_then(|input| input.get("IsDaemon")) != Some(&Value::Bool(true))
        };
        self.tool_items.iter().filter(|(_, item)| waits(item)).map(|(id, _)| id.clone()).collect()
    }

    /// Read before the turn ends. `earlier`: the commands that an earlier turn left.
    pub fn work_left(&self, earlier: &[String]) -> WorkLeft {
        let ended = |id: &str| {
            self.messages.iter().any(|item| {
                item.get("type").and_then(Value::as_str) == Some("toolCall") && item.get("id").and_then(Value::as_str) == Some(id)
            })
        };
        let runs = |id: &str| {
            let open = self.tool_items.iter().find(|(known, _)| known == id);
            !ended(id) && open.is_none_or(|(_, item)| !item.contains_key("status") || has_status(item, "in_progress"))
        };
        let commands = self.running_commands();
        WorkLeft {
            any: self.tool_items.iter().any(|(_, item)| has_status(item, "in_progress")),
            names: commands.iter().filter_map(|id| Some((id.clone(), Self::remembered(&self.tool_names, id)?))).collect(),
            commands,
            earlier: earlier.iter().filter(|id| runs(id)).cloned().collect(),
        }
    }

    /// `#selfWakesStarted`: how many subagents and timers the turn started. Read after the turn ended.
    pub fn helpers_started(&self) -> usize {
        let text = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        self.messages
            .iter()
            .filter(|item| text(item, "type") == "toolCall" && text(item, "toolKind") == "other" && text(item, "status") != "failed")
            .filter(|item| starts_helper().is_match(&text(item, "name")))
            .map(|item| item.pointer("/arguments/Subagents").and_then(Value::as_array).map_or(1, |list| list.len().max(1)))
            .sum()
    }
}
