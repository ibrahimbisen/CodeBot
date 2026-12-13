//! Owner: RT-WIRE3-B (was VOICE-B). `#liveVoice` and `#liveVoiceRelayed` of `AgentService`
//! (`src/backend/agent-service.ts`).
//!
//! `#liveVoiceRelayed`: the requests that live voice relayed to an agent, by delivery id, for the prompt of their turn
//! (`liveVoicePrompt` of `delivery-content.ts`). Two engines read them: the drain scheduler (its hook
//! `liveVoiceRelayed`, the port `hooks.liveVoiceRelayed` of the "drain" scope) and the steer of a queued message
//! (`queue-controls.ts`, the same hook), both `this.#liveVoiceRelayed.get(deliveryId) ?? null`. The writer is
//! `#sendUserMessage(..., relayed)` ([`record_relayed`], called by `delivery.rs` right after the delivery is read
//! back, as in TypeScript), which the `send` hook of the live voice engine calls; it keeps the last
//! [`LIVE_VOICE_RELAYED_LIMIT`].
//!
//! The host's live voice service ([`host_hooks::LiveVoiceService`]) is kept per host here ([`service`]):
//! `AgentService::start_live_voice` / `stop_live_voice` forward to it and the service's stop disposes it.
pub mod engine;
pub mod host_hooks;
pub mod js_text;
pub mod seams;
pub mod toolless;

use crate::host::AgentHost;
use crate::ports::AgentPorts;
use codebot_runtime::host_ports::HostCall;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// `LIVE_VOICE_RELAYED_LIMIT`.
pub const LIVE_VOICE_RELAYED_LIMIT: usize = 50;
/// The hook of the drain scheduler and of the queue controls.
pub const PORT: &str = "hooks.liveVoiceRelayed";
/// The scope of the drain scheduler's hooks.
const DRAIN_SCOPE: &str = "drain";

/// `#liveVoiceRelayed`: a `Map<deliveryId, LiveVoiceRelayed>` (`{ shown, request, heard }`), in insertion order.
#[derive(Default)]
pub struct LiveVoiceRelayed {
    entries: Mutex<Vec<(String, Value)>>,
}

impl LiveVoiceRelayed {
    /// `this.#liveVoiceRelayed.set(deliveryId, relayed)`, then the oldest go while there are more than the limit. A
    /// known delivery keeps its place and takes the new value (`Map.set`).
    pub fn record(&self, delivery_id: &str, relayed: Value) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.iter_mut().find(|(known, _)| known == delivery_id) {
            Some(entry) => entry.1 = relayed,
            None => entries.push((delivery_id.to_owned(), relayed)),
        }
        let excess = entries.len().saturating_sub(LIVE_VOICE_RELAYED_LIMIT);
        entries.drain(..excess);
    }

    /// `this.#liveVoiceRelayed.get(deliveryId)`.
    pub fn get(&self, delivery_id: &str) -> Option<Value> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.iter().find(|(known, _)| known == delivery_id).map(|(_, relayed)| relayed.clone())
    }
}

/// Answers [`PORT`] in `scope` from `relayed` (`get(deliveryId) ?? null`; an id that is not a string finds nothing,
/// as `Map.get` does).
pub fn register_ports(ports: &AgentPorts, scope: &'static str, relayed: Arc<LiveVoiceRelayed>) {
    ports.answer(scope, PORT, move |request| {
        Ok(request.arg(0).as_str().and_then(|delivery_id| relayed.get(delivery_id)).unwrap_or(Value::Null))
    });
}

/// The host's part: one store of relayed requests, answered in the drain scope, and the live voice service, which sees
/// each agent event before it is sent (`this.#liveVoice?.observe(event)` in `#emit`). Returns the service; its
/// engine starts when the owners of its seams install them ([`host_hooks::LiveVoiceService::set_seams`]).
pub fn install(host: &Arc<AgentHost>) -> Arc<host_hooks::LiveVoiceService> {
    let relayed = Arc::new(LiveVoiceRelayed::default());
    register_ports(host.ports(), DRAIN_SCOPE, Arc::clone(&relayed));
    let service = host_hooks::LiveVoiceService::new(host, relayed);
    let observer = Arc::clone(&service);
    host.observe_events_before(move |_, event| observer.observe(event));
    let mut services = SERVICES.lock().unwrap_or_else(PoisonError::into_inner);
    services.retain(|(known, _)| known.strong_count() > 0);
    services.push((Arc::downgrade(host), Arc::clone(&service)));
    service
}

/// The live voice service of each host (the `#liveVoice` field: `host.rs` has no slot for it). A host that is gone
/// is dropped at the next install.
static SERVICES: Mutex<Vec<(Weak<AgentHost>, Arc<host_hooks::LiveVoiceService>)>> = Mutex::new(Vec::new());

/// The live voice service of `host`, once [`install`] ran for it.
pub fn service(host: &AgentHost) -> Option<Arc<host_hooks::LiveVoiceService>> {
    let services = SERVICES.lock().unwrap_or_else(PoisonError::into_inner);
    services.iter().find(|(known, _)| std::ptr::eq(known.as_ptr(), host)).map(|(_, service)| Arc::clone(service))
}

/// `if (relayed) this.#liveVoiceRelayed.set(delivery.delivery.id, relayed)` (and the oldest go past the limit) in
/// `#sendUserMessage`.
pub fn record_relayed(host: &AgentHost, delivery_id: &str, relayed: Option<&Value>) {
    if let (Some(relayed), Some(service)) = (relayed, service(host)) {
        service.relayed().record(delivery_id, relayed.clone());
    }
}

/// `hooks.liveVoiceRelayed(deliveryId)` for a caller outside the drain engine (the queue controls' steer): the
/// relayed request, or `None` (`null`).
pub fn live_voice_relayed(host: &AgentHost, delivery_id: &str) -> Option<Value> {
    host.ports()
        .handle(&HostCall::new(DRAIN_SCOPE, None, PORT, vec![json!(delivery_id)]))
        .ok()
        .filter(|relayed| !relayed.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relayed(request: &str) -> Value {
        json!({ "shown": request, "request": request, "heard": [{ "role": "user", "text": request }] })
    }

    #[test]
    fn the_store_keeps_the_last_fifty_in_map_order() {
        let store = LiveVoiceRelayed::default();
        assert_eq!(store.get("d0"), None);
        for index in 0..LIVE_VOICE_RELAYED_LIMIT {
            store.record(&format!("d{index}"), relayed(&format!("r{index}")));
        }
        // A known delivery keeps its place: d0 is still the oldest.
        store.record("d0", relayed("again"));
        assert_eq!(store.get("d0"), Some(relayed("again")));
        store.record("d50", relayed("r50"));
        assert_eq!(store.get("d0"), None);
        assert_eq!(store.get("d1"), Some(relayed("r1")));
        assert_eq!(store.get("d50"), Some(relayed("r50")));
    }

    #[test]
    fn the_port_answers_the_relayed_request_or_null() {
        let ports = AgentPorts::new();
        let store = Arc::new(LiveVoiceRelayed::default());
        register_ports(&ports, DRAIN_SCOPE, Arc::clone(&store));
        store.record("d1", relayed("Ask the agent."));
        let ask = |args: Vec<Value>| ports.handle(&HostCall::new(DRAIN_SCOPE, None, PORT, args));
        assert_eq!(ask(vec![json!("d1")]), Ok(relayed("Ask the agent.")));
        assert_eq!(ask(vec![json!("d2")]), Ok(Value::Null));
        assert_eq!(ask(vec![json!(1)]), Ok(Value::Null));
        assert_eq!(ask(vec![]), Ok(Value::Null));
    }
}
