//! The other-server branch of the project sharing channels against a fake server: the capability check
//! (`error.project.serverTooOld`), the routes, the bodies and the decoder of the answer.
use async_trait::async_trait;
use codebot_app_services::{RemoteRequestInit, RemoteServers, ServiceError};
use codebot_workflow_app::projects::{self, Parsed, remote};
use serde_json::{Value, json};
use std::sync::Mutex;

#[derive(Default)]
struct Servers {
    capabilities: Vec<&'static str>,
    answer: Value,
    seen: Mutex<Vec<Value>>,
}

#[async_trait]
impl RemoteServers for Servers {
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        server_id == "team" && self.capabilities.contains(&capability)
    }

    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        self.seen.lock().unwrap().push(json!({ "server": server_id, "path": path, "body": init.body }));
        Ok(self.answer.clone())
    }
}

fn sharing() -> Value {
    json!({
        "projectId": "p1", "revision": 1, "everyone": null, "members": [], "started": [], "trustedFullAccess": false,
        "exposure": {
            "folderLock": "normal", "unlockedAgents": 0, "autoApproveAgents": 0, "needsTrust": false,
            "remoteScreenAllMembers": false, "otherAccess": []
        }
    })
}

fn checked(channel: &str, payload: Value) -> Parsed {
    let (server, parsed) = projects::route(channel, &json!({ "serverId": "team", "payload": payload })).unwrap();
    assert_eq!(server.as_deref(), Some("team"));
    parsed
}

#[tokio::test]
async fn a_server_without_the_capability_gets_the_clear_message_and_no_request() {
    let servers = Servers { capabilities: vec!["projects-v1"], answer: sharing(), ..Servers::default() };
    for (channel, payload) in [
        ("projects:get-sharing", json!("p1")),
        ("projects:set-sharing", json!({ "projectId": "p1", "members": [] })),
        ("projects:list-share-chats", json!({ "projectId": "p1" })),
        ("projects:leave", json!("p1")),
    ] {
        let parsed = checked(channel, payload);
        let failure = remote::call(&servers, "team", channel, &parsed).await.unwrap_err();
        assert_eq!(failure.message, "This server does not support projects. Update CodeBot on the computer that runs it.", "{channel}");
    }
    assert!(servers.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_sharing_calls_reach_their_routes_with_the_project_id_in_an_input() {
    let servers = Servers { capabilities: vec!["projects-v1", "project-sharing-v1"], answer: sharing(), ..Servers::default() };
    let parsed = checked("projects:get-sharing", json!("p1"));
    let answer = remote::call(&servers, "team", "projects:get-sharing", &parsed).await.unwrap();
    assert_eq!(answer["projectId"], "p1");
    let set = json!({ "projectId": "p1", "members": [] });
    let parsed = checked("projects:set-sharing", set.clone());
    remote::call(&servers, "team", "projects:set-sharing", &parsed).await.unwrap();
    let parsed = checked("projects:leave", json!("p1"));
    let left = remote::call(&servers, "team", "projects:leave", &parsed).await.unwrap();
    assert_eq!(left, Value::Null);
    let seen = servers.seen.lock().unwrap().clone();
    assert_eq!(seen[0], json!({ "server": "team", "path": "/v1/projects/sharing/get", "body": { "input": { "projectId": "p1" } } }));
    assert_eq!(seen[1], json!({ "server": "team", "path": "/v1/projects/sharing/set", "body": { "input": set } }));
    assert_eq!(seen[2], json!({ "server": "team", "path": "/v1/projects/sharing/leave", "body": { "input": { "projectId": "p1" } } }));
}

#[tokio::test]
async fn an_answer_that_breaks_the_contract_is_refused() {
    let servers = Servers { capabilities: vec!["projects-v1", "project-sharing-v1"], answer: json!({ "projectId": "p1" }), ..Servers::default() };
    let parsed = checked("projects:get-sharing", json!("p1"));
    let failure = remote::call(&servers, "team", "projects:get-sharing", &parsed).await.unwrap_err();
    assert_eq!(failure.message, "The host returned data that this app could not safely use.");
}
