//! `TurnPorts` over the host link: the production port of the turn loop, boot recovery, thread rotation and the drain
//! scheduler.
//!
//! Every call goes to the TypeScript dependency with the same name (`mailbox.markTerminal`, `conversation.ensureSnapshot`,
//! ...), except the native ones ([`NativePorts`]). `put_snapshot` is the host call `conversation.$putSnapshot`: the TS
//! loop edits the cached snapshot object in place, so the host writes the Rust copy back into that object before the next
//! port call reads it.
//!
//! Deferred effects. When the turn loop meets a branch it has not ported (`TurnError::Unsupported`), the engine hands the
//! event to the TypeScript loop, which then runs it again from the start. Calls that only announce something (UI events,
//! error and failure signals, the drain trigger, usage collection) would then happen twice. In a deferring port they are
//! queued (their answer is not used by the loop: every call site ignores it) and sent only when the event finished in
//! Rust; on `Unsupported` they are dropped. The list is checked against every call site in `turn_lifecycle/`.
use super::native::NativePorts;
use super::timers::TurnTimers;
use super::{HostCall, HostLink};
use crate::turn_lifecycle::{PortError, PortResult, StreamedMessage, TextPiece, TurnPorts};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::runtime::Handle;

/// Ports whose answer no call site of the turn loop reads (see the module docs).
pub const DEFERRED_TURN_PORTS: &[&str] = &[
    "conversation.emitConversation",
    "hooks.emit",
    "hooks.emitError",
    "hooks.emitFailure",
    "hooks.emitRuntimeSnapshot",
    "hooks.emitToolUsage",
    "hooks.scheduleDrain",
    "store.updatePreview",
    "usage.collect",
];

/// The host-call name of `TurnPorts::put_snapshot`.
pub const PUT_SNAPSHOT: &str = "conversation.$putSnapshot";
/// The host-call name of `TurnPorts::current_snapshot`: the cached snapshot object as it is now (no ensure, no load).
pub const CURRENT_SNAPSHOT: &str = "conversation.$currentSnapshot";
/// The host-call name of `TurnPorts::append_text`: the answer is the message that took the piece, or null.
pub const APPEND_TEXT: &str = "conversation.$appendText";
/// The port that starts a finish check. The turn loop only needs to know that the check started (it ignores the
/// answer); the check itself runs in the app for up to 30 s. So the call is not sent while the loop runs: the engine
/// reply names the check (`checks`), the app starts it, and reports its end with `runtime:turns.finishCheckDone`.
pub const CHECK_FINISH: &str = "hooks.checkFinish";
/// The first port call of each abort poll of a finish check (`mayContinue`), which names the turn.
const CHECK_STOPPED_POLL: &str = "hooks.turnStopped";

/// One [`CHECK_FINISH`] call that the loop made: its arguments, and its turn once the first abort poll named it.
#[derive(Debug, Clone, PartialEq)]
pub struct StartedCheck {
    pub agent_id: Value,
    pub input: Value,
    pub turn_id: Option<String>,
}

pub struct HostTurnPorts {
    link: Arc<HostLink>,
    handle: Handle,
    scope: &'static str,
    ctx: Option<String>,
    pub native: NativePorts,
    /// `timers.set` / `timers.clear` of the turn loop (tokio timers that fire back into the engine).
    timers: Option<Arc<TurnTimers>>,
    defer: bool,
    deferred: Vec<HostCall>,
    /// Keep [`CHECK_FINISH`] calls for the engine reply instead of sending them.
    hold_checks: bool,
    started_checks: Vec<StartedCheck>,
    /// Failures of calls that cannot report one to the loop (`put_snapshot`, flushed effects).
    pub quiet_failures: Vec<String>,
    /// Number of host calls made (for the engine stats).
    pub host_calls: u64,
}

impl HostTurnPorts {
    pub fn new(
        link: Arc<HostLink>,
        handle: Handle,
        scope: &'static str,
        ctx: Option<String>,
        native: NativePorts,
    ) -> Self {
        Self {
            link,
            handle,
            scope,
            ctx,
            native,
            timers: None,
            defer: false,
            deferred: Vec::new(),
            hold_checks: false,
            started_checks: Vec::new(),
            quiet_failures: Vec::new(),
            host_calls: 0,
        }
    }

    pub fn with_timers(mut self, timers: Arc<TurnTimers>) -> Self {
        self.timers = Some(timers);
        self
    }

    /// Keep the [`CHECK_FINISH`] calls for the reply (the turn engine; see the constant).
    pub fn holding_checks(mut self) -> Self {
        self.hold_checks = true;
        self
    }

    /// The finish checks the loop started in this request, in order.
    pub fn take_started_checks(&mut self) -> Vec<StartedCheck> {
        std::mem::take(&mut self.started_checks)
    }

    /// Queue the [`DEFERRED_TURN_PORTS`] until [`HostTurnPorts::finish`].
    pub fn set_deferring(&mut self, on: bool) {
        self.defer = on;
    }

    fn host(&mut self, name: &str, args: Vec<Value>) -> PortResult {
        self.host_calls += 1;
        self.link
            .call_blocking(&self.handle, self.host_call(name, args))
            .map_err(|e| PortError(e.message()))
    }

    fn host_call(&self, name: &str, args: Vec<Value>) -> HostCall {
        HostCall { scope: self.scope, ctx: self.ctx.clone(), name: name.to_string(), args }
    }

    /// End of the engine request: send the queued effects in order when `keep`, drop them otherwise.
    pub fn finish(&mut self, keep: bool) {
        let queued = std::mem::take(&mut self.deferred);
        if !keep {
            return;
        }
        for call in queued {
            if let Err(PortError(message)) = self.host(&call.name, call.args) {
                self.quiet_failures.push(format!("{}: {message}", call.name));
            }
        }
    }

    pub fn deferred_len(&self) -> usize {
        self.deferred.len()
    }

    /// Send an event that needs no answer, from the blocking thread of the engine request (ordered with the host calls:
    /// one connection, one writer).
    pub fn notify(&self, event: &'static str, payload: Value) -> bool {
        self.handle.block_on(self.link.notify(event, payload))
    }
}

impl Drop for HostTurnPorts {
    fn drop(&mut self) {
        if let Some(ctx) = &self.ctx {
            self.link.request_ended(self.scope, ctx);
        }
    }
}

impl HostTurnPorts {
    /// The answer of a port that needs no host call.
    fn own(&mut self, name: &str, args: &[Value]) -> Option<PortResult> {
        if let Some(answer) = self.native.call(name, args) {
            return Some(answer);
        }
        if let (Some(timers), Some(op)) = (&self.timers, name.strip_prefix("timers.")) {
            return Some(timers.port(&self.handle, op, args));
        }
        if self.hold_checks && name == CHECK_FINISH {
            let arg = |i: usize| args.get(i).cloned().unwrap_or(Value::Null);
            self.started_checks.push(StartedCheck { agent_id: arg(0), input: arg(1), turn_id: None });
            return Some(Ok(Value::Null));
        }
        if self.hold_checks && name == CHECK_STOPPED_POLL {
            // The first abort poll of a check that started just now names its turn (`hooks.turnStopped(agentId,
            // taskId, turnId)`); a check that does not wait never polls.
            if let Some(check) = self.started_checks.last_mut().filter(|c| c.turn_id.is_none())
                && args.first() == Some(&check.agent_id)
            {
                check.turn_id = args.get(2).and_then(Value::as_str).map(str::to_string);
            }
        }
        if self.defer && DEFERRED_TURN_PORTS.contains(&name) {
            self.deferred.push(self.host_call(name, args.to_vec()));
            return Some(Ok(Value::Null));
        }
        None
    }
}

impl TurnPorts for HostTurnPorts {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        match self.own(name, args) {
            Some(answer) => answer,
            None => self.host(name, args.to_vec()),
        }
    }

    fn call_waiting(&mut self, name: &str, args: &[Value], on_wait: &mut dyn FnMut()) -> PortResult {
        if let Some(answer) = self.own(name, args) {
            return answer;
        }
        self.host_calls += 1;
        self.link
            .call_waiting(&self.handle, self.host_call(name, args.to_vec()), on_wait)
            .map_err(|e| PortError(e.message()))
    }

    fn call_forked(&mut self, name: &str, args: &[Value]) {
        if self.own(name, args).is_none() {
            self.host_calls += 1;
            self.link.call_forked(&self.handle, self.host_call(name, args.to_vec()));
        }
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        if let Err(PortError(message)) =
            self.host(PUT_SNAPSHOT, vec![json!(agent_id), json!(thread_id), snapshot.clone()])
        {
            self.quiet_failures.push(format!("{PUT_SNAPSHOT}: {message}"));
        }
    }

    fn current_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Option<Value> {
        match self.host(CURRENT_SNAPSHOT, vec![json!(agent_id), json!(thread_id)]) {
            Ok(snapshot) if snapshot.is_object() => Some(snapshot),
            Ok(_) => None,
            Err(PortError(message)) => {
                self.quiet_failures.push(format!("{CURRENT_SNAPSHOT}: {message}"));
                None
            }
        }
    }

    fn append_text(&mut self, agent_id: &str, thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
        let part = json!({
            "messageId": piece.message_id, "text": piece.text, "reasoning": piece.reasoning, "newPart": piece.new_part,
        });
        match self.host(APPEND_TEXT, vec![json!(agent_id), json!(thread_id), part]) {
            Ok(message) if message.is_object() => Some(StreamedMessage {
                commentary: message["commentary"] == json!(true),
                created_at: message["createdAt"].clone(),
            }),
            Ok(_) => None,
            Err(PortError(message)) => {
                self.quiet_failures.push(format!("{APPEND_TEXT}: {message}"));
                None
            }
        }
    }
}
