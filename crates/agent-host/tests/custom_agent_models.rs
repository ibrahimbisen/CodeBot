//! The model list of the custom agents answers the first time too, when no process of the agent runs yet.
use codebot_agent_host::providers::ProviderContext;
use codebot_agent_host::providers::client::RuntimeClient;
use codebot_agent_host::providers::custom_agents_client::CustomAgentsClient;
use serde_json::{Value, json};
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
