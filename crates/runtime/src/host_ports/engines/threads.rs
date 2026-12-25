//! The thread lifecycle behind `runtime:threads.*` and behind the `threads.*` ports of the drain scheduler.
//!
//! An operation holds the lock of the lifecycle while it works and gives it back while it waits for the app, as a
//! `yield*` of the TypeScript code does. So the start of one thread, which can wait long for its provider, holds back no
//! other agent. The lifecycle itself says where it may wait ([`crate::thread_lifecycle::ctx::effect`]).
use super::super::remote::HostTurnPorts;
use super::{RedactionLog, apply_redaction};
use crate::redaction::Redactor;
use crate::thread_lifecycle::ctx::is_defect;
use crate::thread_lifecycle::{Config, ThreadLifecycle};
use crate::turn_lifecycle::{PortResult, StreamedMessage, TextPiece, TurnError, TurnPorts};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::runtime::Handle;
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Default)]
struct Stats {
    requests: u64,
    failed: u64,
    defects: u64,
    host_calls: u64,
}

/// The thread lifecycle: its own lock (see the module docs of [`super`]).
#[derive(Default)]
pub(super) struct ThreadsEngine {
    threads: ThreadLifecycle,
    /// The redactor of the thread lifecycle (instruction texts, handoffs).
    redactor: Arc<Redactor>,
    redaction_applied: usize,
    stats: Stats,
}

impl ThreadsEngine {
    /// A new lifecycle with these construction values; the redactor stays.
    pub(super) fn init(&mut self, config: Config) {
        self.threads = ThreadLifecycle::with_config(config);
    }

    pub(super) fn stats(&self) -> Value {
        json!({
            "requests": self.stats.requests,
            "failed": self.stats.failed,
            "defects": self.stats.defects,
            "hostCalls": self.stats.host_calls,
        })
    }

}

/// The ports of one operation of the lifecycle, which has the engine between its waits.
pub(super) struct ThreadPorts<'a> {
    host: &'a mut HostTurnPorts,
    shared: &'a Arc<Mutex<ThreadsEngine>>,
    /// The lock of `shared`, `None` during a wait.
    engine: Option<OwnedMutexGuard<ThreadsEngine>>,
    /// What the caller gives back too before a wait. It runs at each wait.
    on_wait: &'a mut dyn FnMut(),
    handle: &'a Handle,
}

impl<'a> ThreadPorts<'a> {
    pub(super) fn new(
        host: &'a mut HostTurnPorts,
        shared: &'a Arc<Mutex<ThreadsEngine>>,
        engine: OwnedMutexGuard<ThreadsEngine>,
        on_wait: &'a mut dyn FnMut(),
        handle: &'a Handle,
    ) -> Self {
        Self { host, shared, engine: Some(engine), on_wait, handle }
    }

    /// Runs `threads.<method>` with its named parameters.
    pub(super) fn run(&mut self, redaction: &RedactionLog, method: &str, params: &Value) -> Result<Value, TurnError> {
        let ThreadsEngine { threads, redactor, redaction_applied, .. } = &mut **self.engine();
        apply_redaction(redaction, redaction_applied, Arc::make_mut(redactor));
        let (mut threads, redactor) = (threads.clone(), Arc::clone(redactor));
        threads.call(self, &redactor, method, params)
    }

    /// Counts a request that ended.
    pub(super) fn count(&mut self, result: &Result<Value, TurnError>) {
        let host_calls = self.host.host_calls;
        let stats = &mut self.engine().stats;
        stats.requests += 1;
        stats.host_calls += host_calls;
        if let Err(error) = result {
            stats.failed += 1;
            stats.defects += u64::from(is_defect(error));
        }
    }

    /// The engine, after the operations that have it now.
    fn engine(&mut self) -> &mut OwnedMutexGuard<ThreadsEngine> {
        let (handle, shared) = (self.handle, self.shared);
        self.engine.get_or_insert_with(|| handle.block_on(Arc::clone(shared).lock_owned()))
    }
}

impl TurnPorts for ThreadPorts<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        self.host.call(name, args)
    }

    fn call_waiting(&mut self, name: &str, args: &[Value], on_wait: &mut dyn FnMut()) -> PortResult {
        let Self { host, engine, on_wait: caller, .. } = self;
        let answer = host.call_waiting(name, args, &mut || {
            *engine = None;
            caller();
            on_wait();
        });
        self.engine();
        answer
    }

    fn wait_for_others(&mut self, wait: &mut dyn FnMut()) {
        self.engine = None;
        (self.on_wait)();
        wait();
        self.engine();
    }

    fn put_snapshot(&mut self, agent_id: &str, thread_id: &str, snapshot: &Value) {
        self.host.put_snapshot(agent_id, thread_id, snapshot);
    }

    fn current_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Option<Value> {
        self.host.current_snapshot(agent_id, thread_id)
    }

    fn append_text(&mut self, agent_id: &str, thread_id: &str, piece: &TextPiece<'_>) -> Option<StreamedMessage> {
        self.host.append_text(agent_id, thread_id, piece)
    }
}
