//! The agents at work on this computer (`workingAgents()` of the main process), kept for the callers that cannot wait:
//! the ⌘Q guard, the close question and the hidden reload. After each agent event the list is read again from the agent
//! service (`AgentService::working_agents`), 100 ms later, as the local server child does (`report_working_agents`).
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_app_services::{AppServices, Subscription};
use serde_json::Value;
use tauri::{AppHandle, Manager};

const DELAY: Duration = Duration::from_millis(100);

pub struct Working {
    agents: Mutex<Vec<Value>>,
    waiting: AtomicBool,
    _events: Mutex<Option<Subscription>>,
}

impl Working {
    pub fn agents(&self) -> Vec<Value> {
        self.agents.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    async fn read(&self, services: &AppServices) {
        let agents = services.agents().working_agents().await;
        *self.agents.lock().unwrap_or_else(PoisonError::into_inner) = agents;
    }
}

/// Reads the list once and then after each agent event. Nothing without the core.
pub fn start(app: &AppHandle) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>().map(|core| Arc::clone(core.inner())) else { return };
    let services = core.app_services();
    let runtime = core.runtime_handle();
    let working = Arc::new(Working { agents: Mutex::new(Vec::new()), waiting: AtomicBool::new(false), _events: Mutex::new(None) });
    let (first, first_services) = (Arc::clone(&working), services.clone());
    runtime.spawn(async move { first.read(&first_services).await });
    let weak = Arc::downgrade(&working);
    let events = services.clone();
    let subscription = events.agent_events().subscribe(move |name, _| {
        let Some(working) = weak.upgrade() else { return };
        if name != "event" || working.waiting.swap(true, Ordering::SeqCst) {
            return;
        }
        let services = services.clone();
        runtime.spawn(async move {
            tokio::time::sleep(DELAY).await;
            working.waiting.store(false, Ordering::SeqCst);
            working.read(&services).await;
        });
    });
    *working._events.lock().unwrap_or_else(PoisonError::into_inner) = Some(subscription);
    app.manage(working);
}
