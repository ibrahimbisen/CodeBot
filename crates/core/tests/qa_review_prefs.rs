use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use codebot_app_services::{AgentService, AppServices, ServiceError};
use codebot_core::app_prefs::AppPreferences;
use codebot_core::prefs::Prefs;
use codebot_workspace::desktop::RecordingDesktop;
use serde_json::{Value, json};

type Answer<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct Host {
    agents: Mutex<Vec<Value>>,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Host {
    fn snapshot(&self) -> Value {
        json!({ "type": "agents-changed", "agents": self.agents.lock().unwrap().clone() })
    }

    fn send_now(&self) {
        let event = json!({ "serverId": "local", "event": self.snapshot() });
        self.sent.lock().unwrap().push(("agent:event".to_owned(), event));
    }
}

impl AgentService for Host {
    fn list_agents<'s, 'a>(&'s self) -> Answer<'a, Result<Vec<Value>, ServiceError>>
    where
        's: 'a,
        Self: 'a,
    {
        Box::pin(async move { Ok(self.agents.lock().unwrap().clone()) })
    }

    fn update_agent<'s, 'i, 'a>(
        &'s self,
        input: Value,
        _initiating_agent_id: Option<&'i str>,
        _queue_while_busy: bool,
    ) -> Answer<'a, Result<Value, ServiceError>>
    where
        's: 'a,
        'i: 'a,
        Self: 'a,
    {
        Box::pin(async move {
            let updated = {
                let mut agents = self.agents.lock().unwrap();
                let wanted = input["agentId"].as_str().unwrap_or_default().to_owned();
                let agent = agents.iter_mut().find(|agent| agent["id"] == wanted.as_str()).unwrap();
                for (key, value) in input.as_object().unwrap() {
                    if key != "agentId" {
                        agent[key] = value.clone();
                    }
                }
                agent.clone()
            };
            self.send_now();
            Ok(updated)
        })
    }

    fn notify_agents_changed<'s, 'a>(&'s self) -> Answer<'a, ()>
    where
        's: 'a,
        Self: 'a,
    {
        Box::pin(async move { self.send_now() })
    }
}

fn prefs_with(agents: Vec<Value>, desktop: Arc<RecordingDesktop>) -> (tempfile::TempDir, Prefs, Arc<Mutex<Vec<(String, Value)>>>) {
    let folder = tempfile::tempdir().unwrap();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(Host { agents: Mutex::new(agents), sent: Arc::clone(&sent) }));
    let app = Arc::new(AppPreferences::new(folder.path().to_path_buf()));
    let prefs = Prefs::with_desktop(folder.path(), app, services, desktop);
    (folder, prefs, sent)
}

#[test]
fn rp007_last_agents_changed_event_shows_the_new_access() {
    let (_folder, prefs, sent) =
        prefs_with(vec![json!({ "id": "a1", "access": "workspace" })], Arc::new(RecordingDesktop::default()));
    let record = Arc::clone(&sent);
    let emit = move |event: &'static str, payload: Value| record.lock().unwrap().push((event.to_owned(), payload));
    let answer = prefs
        .answer(
            "agent:admin:update-settings",
            &json!({ "serverId": "local", "payload": { "agentId": "a1", "access": "full", "autoApprove": true } }),
            &emit,
        )
        .expect("a prefs channel")
        .expect("the update is done");
    assert_eq!(answer["access"], "full");
    let seen = sent.lock().unwrap().clone();
    let last = seen
        .iter()
        .rev()
        .find(|(name, payload)| name == "agent:event" && payload["event"]["type"] == "agents-changed")
        .expect("an agents-changed event");
    assert_eq!(
        last.1["event"]["agents"][0]["access"], "full",
        "the renderer keeps the last agents-changed list; Electron sends the grant's list before the access update"
    );
}

#[cfg(windows)]
#[test]
fn rp006_reveal_gives_explorer_a_path_without_the_verbatim_prefix() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("AGENTS.md"), "x").unwrap();
    let desktop = Arc::new(RecordingDesktop::default());
    let (_folder, prefs, _sent) =
        prefs_with(vec![json!({ "id": "a1", "workspacePath": workspace.path() })], Arc::clone(&desktop));
    prefs.answer("agent:instructions:reveal", &json!("a1"), &|_, _| {}).expect("a prefs channel").expect("revealed");
    let revealed = desktop.revealed.lock().unwrap().clone();
    assert_eq!(revealed.len(), 1);
    assert!(!revealed[0].to_string_lossy().starts_with(r"\\?\"), "explorer /select cannot read {revealed:?}");
}
