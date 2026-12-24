//! The drain gates that the scheduler asks before every drain (`drain_scheduler.rs` `may_drain`, `start.rs`):
//! `duplication.mayDrain` (`DuplicationGate`) and `profileSave.mayDrain` (`ProfileSave` of `agent:save-profile`), both
//! AGENT-STORE's `host.lifecycle()`, and, while their owners' parts are not in the host, the answers of an app without
//! them, so that the drain runs:
//! - `memory.*`: `MemoryHold` with no host memory monitor (`memory-hold.ts` with `memory: null`): every agent may
//!   drain, a reservation is nothing, the turn limit is the chosen one (option source `turnLimit`) or none.
//! - `routines.mayDrain` (`RoutineScheduler`, REV-BD): no routine deletion runs.
//! - `channels.*` and `messaging.*` of a delivery (AGENT-TASKS): the scheduler asks them for every delivery, as
//!   `drain-scheduler.ts` does of its channel and messaging services, which answer nothing for a delivery that is
//!   not theirs (`prepare` and `accepted` of a plain agent message). Without an answer a plain message failed to start
//!   in the packaged app ("The app has no port channels.prepare."). The channel and messaging deliveries themselves
//!   are not ported: the stand-ins give them no execution (the scheduler interrupts such a delivery).
//!
//! A stand-in is set only for a port with no answer yet, at the end of `engine_routes::install`; the owner's answer
//! replaces it (a later answer replaces an earlier one).
//!
//! Owner: AGENT-ENGINES.
use super::thread_ports;
use crate::host::AgentHost;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

/// `SLOT_RETRY_INTERVAL` of `memory-hold.ts`.
const SLOT_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// `MemoryHold.turnLimit()` with no host memory: `chosenTurnLimit()` (`hostTurnLimits?.turnLimit()`), `"unlimited"`
/// and none give no limit.
fn chosen_turn_limit(host: &AgentHost) -> Value {
    match thread_ports::option(host, "turnLimit", &[]) {
        Some(Value::Number(limit)) => Value::Number(limit),
        _ => Value::Null,
    }
}

/// `MemoryHold.start()` with no host memory: while the user limits how many chats work at the same time, the chats that
/// wait for a place are tried again from time to time.
pub fn retry_waiting_chats(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.spawn(move |host| async move {
        drop(host);
        loop {
            tokio::time::sleep(SLOT_RETRY_INTERVAL).await;
            let Some(host) = weak.upgrade().filter(|host| !host.is_stopping()) else { return };
            if chosen_turn_limit(&host).is_number() {
                super::drain::retry_slot_waiters(&host);
            }
        }
    });
}

/// Registers the gates (the stand-ins only where no part answers yet).
pub(super) fn register_ports(host: &Arc<AgentHost>) {
    let ports = host.ports();
    let weak = Arc::downgrade(host);
    ports.answer("drain", "duplication.mayDrain", super::port_now(&weak, |host, request| {
        Ok(json!(host.lifecycle().may_drain(request.arg(0).as_str().unwrap_or_default())))
    }));
    ports.answer("drain", "profileSave.mayDrain", super::port_now(&weak, |host, request| {
        let agent_id = request.arg(0).as_str().unwrap_or_default();
        Ok(json!(host.lifecycle().profile_may_drain(agent_id) && !crate::access_end::holds_queue(host, agent_id)))
    }));
    let id_of = |request: &crate::ports::PortRequest<'_>| request.arg(0)["delivery"]["id"].as_str().unwrap_or_default().to_string();
    ports.answer("drain", "channels.prepare", super::port_now(&weak, move |host, request| {
        let id = id_of(request);
        crate::channels::delivery::prepare(host, &id).map_err(|e| e.message)
    }));
    ports.answer("drain", "channels.accepted", super::port_now(&weak, |host, request| {
        let id = request.arg(0).as_str().unwrap_or_default().to_string();
        let turn = request.arg(2).as_str().unwrap_or_default().to_string();
        crate::channels::delivery::accepted(host, &id, &turn).map_err(|e| e.message)?;
        Ok(Value::Null)
    }));
    ports.answer("drain", "channels.deliveryFailed", super::port_now(&weak, |host, request| {
        let id = request.arg(0).as_str().unwrap_or_default().to_string();
        let reason = request.arg(1).as_str().unwrap_or_default().to_string();
        crate::channels::delivery::delivery_failed(host, &id, &reason).map_err(|e| e.message)?;
        Ok(Value::Null)
    }));
    ports.answer("drain", "channels.deliveryUncertain", super::port_now(&weak, |host, request| {
        let id = request.arg(0).as_str().unwrap_or_default().to_string();
        crate::channels::delivery::delivery_uncertain(host, &id).map_err(|e| e.message)?;
        Ok(Value::Null)
    }));
    crate::messaging_threads::register_ports(host);
    let answered = ports.answered("drain");
    let missing = |name: &str| !answered.iter().any(|known| known == name);
    let stand_in = |name: &'static str, answer: fn() -> Value| {
        if missing(name) {
            ports.answer("drain", name, move |_| Ok(answer()));
        }
    };
    stand_in("memory.mayDrain", || json!(true));
    stand_in("memory.held", || Value::Null);
    stand_in("memory.reserveTurn", || Value::Null);
    stand_in("memory.releaseTurn", || Value::Null);
    stand_in("routines.mayDrain", || json!(true));
    for name in [
        "channels.prepare",
        "channels.accepted",
        "channels.deliveryFailed",
        "channels.deliveryUncertain",
        "channels.delta",
    ] {
        stand_in(name, || Value::Null);
    }
    for name in ["channels.resumesAfterSubtasks", "channels.sendsDelta"] {
        stand_in(name, || json!(false));
    }
    if missing("memory.turnLimit") {
        ports.answer("drain", "memory.turnLimit", super::port_now(&weak, |host, _| Ok(chosen_turn_limit(host))));
    }
}
