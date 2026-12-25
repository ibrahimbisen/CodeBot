use super::lock;
use codebot_runtime::prompts::turn_context::TurnContext;
use codebot_runtime::redaction::process_redactor;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

/// What CodeBot tells a ChatGPT session in front of its turns: the saved memories, the teammates of its section, the
/// saved logins and the file map (`codexTurnContext` of `agent-service.ts`). All clients of the app share it, so a
/// client that goes on with the sessions of an earlier one knows what they already got.
#[derive(Clone, Default)]
pub struct CodexTurnContext(Arc<Mutex<TurnContext>>);

/// The part of one client: the shared context and the threads with a turn that still runs (`#openTurns`).
#[derive(Clone, Default)]
pub(super) struct TurnBlocks {
    context: CodexTurnContext,
    open_turns: Arc<Mutex<HashSet<String>>>,
}

/// A `turn/start` on its way. The blocks go out again with the next turn when this one gets no answer.
pub(super) struct SentTurn {
    blocks: TurnBlocks,
    thread_id: String,
    answered: bool,
}

impl SentTurn {
    pub(super) fn answered(mut self) {
        self.answered = true;
    }
}

impl Drop for SentTurn {
    fn drop(&mut self) {
        if !self.answered {
            lock(&self.blocks.open_turns).remove(&self.thread_id);
            self.blocks.resend(&self.thread_id);
        }
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

impl TurnBlocks {
    pub(super) fn new(context: CodexTurnContext) -> Self {
        Self { context, open_turns: Arc::default() }
    }

    fn resend(&self, thread_id: &str) {
        lock(&self.context.0).resend(thread_id);
    }

    pub(super) fn forget(&self, thread_id: &str) {
        lock(&self.context.0).forget(thread_id);
    }

    /// `#wireParams` for `turn/start`: the blocks that the session does not have yet, in front of the input.
    pub(super) fn start_turn(&self, params: &mut Value) -> Option<SentTurn> {
        let thread_id = text(params, "threadId")?.to_string();
        let input = params.get_mut("input").and_then(Value::as_array_mut)?;
        let redactor = process_redactor();
        let blocks = lock(&self.context.0).take(&thread_id, false, &redactor);
        input.splice(0..0, blocks.into_iter().map(|text| json!({ "type": "text", "text": text })));
        lock(&self.open_turns).insert(thread_id.clone());
        Some(SentTurn { blocks: self.clone(), thread_id, answered: false })
    }

    /// `#trackTurnContext`.
    pub(super) fn answered(&self, method: &str, params: &Value, result: &Value) {
        if matches!(method, "thread/start" | "thread/fork") {
            if let Some(thread_id) = result.get("thread").and_then(|thread| text(thread, "id")) {
                lock(&self.context.0).set(thread_id, params, false);
            }
            return;
        }
        let Some(thread_id) = text(params, "threadId") else { return };
        match method {
            "thread/resume" => lock(&self.context.0).set(thread_id, params, true),
            "thread/archive" | "thread/delete" => self.forget(thread_id),
            "thread/revert" => self.resend(thread_id),
            _ => {}
        }
    }

    /// `#observeTurnContext`. The mark of a turn that the client ended itself stays here.
    pub(super) fn observe(&self, method: &str, params: &mut Value) {
        let abandoned = params.as_object_mut().and_then(|params| params.remove("codebotAbandoned")).is_some();
        let Some(thread_id) = text(params, "threadId") else { return };
        let completed = method == "turn/completed";
        if completed {
            lock(&self.open_turns).remove(thread_id);
        }
        let failed = completed && params.get("turn").and_then(|turn| text(turn, "status")) == Some("failed");
        let compacted = method == "thread/compacted"
            || (method == "item/completed"
                && params.get("item").and_then(|item| text(item, "type")) == Some("contextCompaction"));
        if failed || compacted || abandoned {
            self.resend(thread_id);
        }
    }

    /// `#resendOpenTurns`: the provider ended, so nobody knows what its open turns read.
    pub(super) fn provider_ended(&self) {
        let open = std::mem::take(&mut *lock(&self.open_turns));
        for thread_id in &open {
            self.resend(thread_id);
        }
    }
}

#[cfg(test)]
mod tests;
