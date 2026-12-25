use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use codebot_app_services::ServiceError;
use codebot_instance_transfer::members::{export_member_preferences, import_member_preferences};
use codebot_instance_transfer::parts::{MemberPreferences, MemberPreferencesPort, TransferPin, WorkflowsPort};
use codebot_instance_transfer::ports::Outcome;
use codebot_instance_transfer::workflows::{export_workflows, import_workflows};
use serde_json::{Value, json};

fn fixture(part: &str) -> Value {
    let recorded: Value = serde_json::from_str(include_str!("fixtures/transfer-parts.json")).unwrap();
    recorded[part].clone()
}

fn list(value: &Value) -> Vec<Value> {
    value.as_array().unwrap().clone()
}

fn texts(value: &Value) -> Vec<String> {
    list(value).iter().map(|entry| entry.as_str().unwrap().to_owned()).collect()
}

fn ids(value: &Value) -> HashMap<String, String> {
    pairs(value).into_iter().collect()
}

fn pairs(value: &Value) -> Vec<(String, String)> {
    value.as_object().unwrap().iter().map(|(key, id)| (key.clone(), id.as_str().unwrap().to_owned())).collect()
}

#[derive(Default)]
struct Workflows {
    created: Mutex<Vec<Value>>,
}

#[async_trait]
impl WorkflowsPort for Workflows {
    async fn list(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    async fn create(&self, input: Value) -> Result<Value, ServiceError> {
        if input["title"] == "Fails" {
            return Err(ServiceError::new("The store is full."));
        }
        self.created.lock().unwrap().push(input);
        Ok(Value::Null)
    }
}

#[test]
fn the_export_of_workflows_matches_the_old_app() {
    let recorded = fixture("workflows");
    let mut warnings = Vec::new();
    let exported =
        export_workflows(&list(&recorded["stored"]), &ids(&recorded["agentKeys"]), &ids(&recorded["channelKeys"]), &mut warnings);
    assert_eq!(json!(exported), recorded["exported"]);
    assert_eq!(warnings, texts(&recorded["exportWarnings"]));
}

#[tokio::test]
async fn the_import_of_workflows_matches_the_old_app() {
    let recorded = fixture("workflows");
    let port = Workflows::default();
    let mut warnings = Vec::new();
    import_workflows(
        &list(&recorded["values"]),
        &port,
        &ids(&recorded["agentIds"]),
        &ids(&recorded["channelIds"]),
        &mut warnings,
    )
    .await;
    let created = port.created.into_inner().unwrap();
    assert_eq!(created.len(), list(&recorded["created"]).len());
    for (made, expected) in created.iter().zip(list(&recorded["created"])) {
        assert_eq!(*made, expected, "{}", expected["title"]);
    }
    assert_eq!(warnings, texts(&recorded["importWarnings"]));
}

#[tokio::test]
async fn the_account_of_an_image_step_is_chosen_again_on_the_new_server() {
    let step = |account: &str| json!({ "id": "n1", "kind": "image", "at": { "x": 0, "y": 0 }, "fields": { "prompt": "A cat", "account": account } });
    let graph = |account: &str| json!({ "nodes": [step(account)], "edges": [], "strokes": [] });
    let stored = json!({ "summary": { "title": "Pictures" }, "graph": graph("account-1") });
    let exported = export_workflows(&[stored], &HashMap::new(), &HashMap::new(), &mut Vec::new());
    assert_eq!(exported[0]["graph"], graph("account-1"));

    let port = Workflows::default();
    import_workflows(&exported, &port, &HashMap::new(), &HashMap::new(), &mut Vec::new()).await;
    assert_eq!(port.created.into_inner().unwrap()[0]["graph"], graph(""));
}

struct Members {
    stored: Vec<MemberPreferences>,
    applied: Mutex<Vec<Value>>,
}

fn member(value: &Value) -> MemberPreferences {
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    MemberPreferences {
        account_id: text(&value["accountId"]),
        server: value["server"].as_str().map(str::to_owned),
        agents: list(&value["agents"]).iter().map(|entry| (text(&entry["agentId"]), text(&entry["level"]))).collect(),
        pins: list(&value["pins"]).iter().map(|pin| TransferPin { kind: text(&pin["kind"]), id: text(&pin["id"]) }).collect(),
    }
}

fn member_json(member: &MemberPreferences) -> Value {
    json!({
        "accountId": member.account_id,
        "server": member.server,
        "agents": member.agents.iter().map(|(id, level)| json!({ "agentId": id, "level": level })).collect::<Vec<_>>(),
        "pins": member.pins.iter().map(|pin| json!({ "kind": pin.kind, "id": pin.id })).collect::<Vec<_>>(),
    })
}

#[async_trait]
impl MemberPreferencesPort for Members {
    fn read(&self) -> Vec<MemberPreferences> {
        self.stored.clone()
    }

    async fn apply(&self, preferences: MemberPreferences, owner: bool) -> Outcome<bool> {
        self.applied.lock().unwrap().push(json!({ "preferences": member_json(&preferences), "owner": owner }));
        if preferences.account_id == "user-fails" {
            return Err(Some("no".to_owned()));
        }
        Ok(true)
    }
}

#[tokio::test]
async fn the_choices_of_members_match_the_old_app() {
    let recorded = fixture("members");
    let port = Members { stored: list(&recorded["stored"]).iter().map(member).collect(), applied: Mutex::default() };
    let keys = vec![("alpha".to_owned(), "alpha".to_owned())];
    assert_eq!(json!(export_member_preferences(&port, &keys, &[])), recorded["exported"]);

    let agent_ids = json!({ "alpha": "new-alpha" });
    let mut warnings = Vec::new();
    import_member_preferences(
        &port,
        &list(&recorded["values"]),
        agent_ids.as_object().unwrap(),
        json!({}).as_object().unwrap(),
        true,
        &mut warnings,
    )
    .await;
    assert_eq!(Value::Array(port.applied.into_inner().unwrap()), recorded["applied"]);
    assert_eq!(warnings, texts(&recorded["warnings"]));
}
