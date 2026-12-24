//! The model list of the custom agents answers the first time too, when no process of the agent runs yet.
use codebot_agent_host::providers::ProviderContext;
use codebot_agent_host::providers::client::RuntimeClient;
use codebot_agent_host::providers::custom_agents_client::CustomAgentsClient;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct OneAgent;

impl ProviderContext for OneAgent {
    fn custom_agent_configs(&self) -> Vec<Value> {
        vec![json!({ "id": "acp-test", "name": "Test", "command": "no-such-agent", "args": [], "env": [] })]
    }
}

#[test]
fn the_first_model_list_of_a_custom_agent_answers() {
    let (answer, list) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
        runtime.block_on(async {
            let client = CustomAgentsClient::create(Duration::from_secs(5), &OneAgent);
            client.start().expect("started");
            let _ = answer.send(client.request("model/list", json!({}), Some(Duration::from_secs(5))).await.ok());
        });
    });
    let list = list.recv_timeout(Duration::from_secs(20)).expect("the list answers");
    assert_eq!(list, Some(json!({ "data": [] })));
}

/// The saved custom agents, as the test changes them.
#[derive(Clone, Default)]
struct Saved(Arc<Mutex<Vec<Value>>>);

impl ProviderContext for Saved {
    fn custom_agent_configs(&self) -> Vec<Value> {
        self.0.lock().unwrap().clone()
    }
    fn saved_custom_agents(&self) -> usize {
        self.0.lock().unwrap().len()
    }
    fn resolve_agent_command(&self, command: &str) -> Result<Option<String>, String> {
        Ok(Some(command.to_string()))
    }
}

/// Before, the first custom agent that the user saved was not in the model list until the app started again.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_saved_custom_agent_starts_and_the_last_removed_one_stops() {
    use std::os::unix::fs::PermissionsExt;
    if !std::process::Command::new("node").arg("--version").output().is_ok_and(|output| output.status.success()) {
        eprintln!("SKIPPED: the fake agent needs Node on PATH.");
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let command = folder.path().join("fake-agent");
    std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake-acp-agent.cjs"), &command).unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    let services = AppServices::not_ready();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: services.clone(),
    });
    let saved = Saved::default();
    host.providers().set_context(Arc::new(saved.clone()));
    services.install_agents(host.clone());
    let models = || host.providers().list_models().iter().filter(|model| model["provider"] == json!("acp")).count();
    let reload = async || services.agents().reload_custom_agents().await.unwrap();

    let _ = host.run(|host| async move { host.providers().refresh_provider("acp").await.map(drop) }).await.unwrap();
    assert_eq!(reload().await, "not-running");
    saved.0.lock().unwrap().push(json!({ "id": "fake", "name": "Fake", "command": command, "args": [], "env": [] }));
    assert_eq!(reload().await, "restarted");
    let listed = async {
        while models() == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), listed).await.expect("the models of the agent are listed");
    saved.0.lock().unwrap().clear();
    reload().await;
    assert!(host.providers().current_client("acp").is_none());
    assert_eq!(models(), 0);
}
