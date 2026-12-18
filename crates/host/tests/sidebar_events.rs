//! The sidebar of a joined computer follows the host through a real `/v1/events` socket: a project made on the host and
//! the agent put in it, the folders inside folders, and the places that the owner sets on the host itself.
#![allow(clippy::result_large_err)]

use std::sync::Arc;
use std::time::Duration;

use codebot_host::api_routes::projects::send_project_event;
use codebot_host::api_server::LoopbackTeamApi;
use codebot_host::ports::{IdleRemoteScreen, NoBrowser, TeamApi};
use codebot_team::store::{SharedTeamStore, TeamStore};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

const PASSWORD: &str = "correct horse battery";

async fn login(port: u16) -> Value {
    let body = json!({ "username": "owner", "password": PASSWORD }).to_string();
    let request = format!(
        "POST /v1/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nCodeBot-Protocol-Version: 10\r\n\
         CodeBot-App-Version: 1.2.3\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.expect("read");
    serde_json::from_str(raw.split_once("\r\n\r\n").expect("a head").1).expect("a session")
}

async fn next(socket: &mut Socket, kind: &str) -> Value {
    let wait = async {
        loop {
            if let Message::Text(text) = socket.next().await.expect("a frame").expect("no error") {
                let event: Value = serde_json::from_str(text.as_str()).expect("JSON");
                if event["type"] == json!(kind) {
                    return event;
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait).await.unwrap_or_else(|_| panic!("no {kind} event"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sidebar_of_a_joined_computer_follows_the_host() {
    let folder = tempfile::tempdir().expect("a folder");
    let mut store = TeamStore::open(folder.path().join("codebot-team-server-v2.json"));
    store.initialize().expect("initialize");
    store.configure("Test Server", "owner", PASSWORD).expect("configure");
    let screen = Arc::new(IdleRemoteScreen::new("darwin", false, false, None));
    let api = LoopbackTeamApi::new(SharedTeamStore::new(store), screen, Arc::new(NoBrowser), None, None);
    api.install_routes(|_| {});
    let port = api.start().await.expect("start").expect("a port");
    let session = login(port).await;
    let token = session["sessionToken"].as_str().expect("a token");
    let member = session["member"]["id"].as_str().expect("a member id");

    let mut request = format!("ws://127.0.0.1:{port}/v1/events").into_client_request().expect("a request");
    request.headers_mut().insert("Sec-WebSocket-Protocol", format!("codebot-team-v1, codebot-token.{token}").parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.expect("the socket opens");
    let capabilities = ["open-providers-v1", "sidebar-layout", "projects-v1", "sidebar-folders-v1", "sidebar-placements-v1"];
    let scope = json!({ "type": "agent-event-scope", "includeConversations": false, "capabilities": capabilities });
    socket.send(Message::text(scope.to_string())).await.expect("the scope");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let events = api.routes().events().cloned().expect("the events of the routes");
    for agents in [json!([]), json!(["agent-1"])] {
        let projects = json!([{ "id": "project-1", "name": "Xpm City", "ownerId": member, "agentIds": agents }]);
        let changed = json!({ "serverId": "local", "projectId": "project-1", "projects": projects });
        send_project_event(&events, "projects:changed", &changed, None);
        assert_eq!(next(&mut socket, "projects-changed").await["projects"], projects);
    }

    let (outer, inner) = ("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222");
    let layout = json!({
        "revision": 2,
        "sections": [{ "id": outer, "name": "Work" }, { "id": inner, "name": "Maps", "parentId": outer }],
        "order": ["people", outer, inner, "unassigned"],
        "agentAssignments": { "agent-1": inner },
        "agentOrder": ["agent-1"],
    });
    api.agent_event(&json!({ "type": "sidebar-layout-changed", "layout": layout }), None);
    assert_eq!(next(&mut socket, "sidebar-folders-changed").await["layout"], layout);

    let places = json!({ "project-1": { "parentId": outer, "beforeSectionId": null } });
    let placed = json!({ "type": "sidebar-placements-changed", "placements": places, "updatedAt": "2026-12-16T00:00:00.000Z" });
    api.agent_event(&placed, Some(member));
    assert_eq!(next(&mut socket, "sidebar-placements-changed").await, placed);
    api.stop().await.expect("stop");
}
