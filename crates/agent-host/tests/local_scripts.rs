mod support;

use codebot_agent_host::AgentHost;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{host_with_fake_codex, lock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

struct Script {
    root: PathBuf,
}

impl Script {
    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.root.join(name)).ok()
    }

    async fn files(&self, wanted: bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while ["url", "token", "headers"].iter().any(|name| self.read(name).is_some() != wanted) {
            assert!(Instant::now() < deadline, "the files of the server for scripts: wanted {wanted}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn send(&self, method: &str, path: &str, headers: &str, body: Option<Value>) -> (u16, Value) {
        let url = self.read("url").expect("the address file");
        let place = url.strip_prefix("http://").expect("an http address");
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" };
        let mut stream = TcpStream::connect(place).await.expect("a connection");
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: {place}\r\n{headers}{kind}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").expect("an answer");
        let status = head.split(' ').nth(1).and_then(|status| status.parse().ok()).expect("a status");
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let headers = self.read("headers").expect("the header file").trim().to_owned();
        self.send(method, path, &format!("{headers}\r\n"), body).await
    }
}

async fn allow(host: &Arc<AgentHost>, agent_id: &str, allowed: bool) {
    let agents = host.services().agents();
    agents.update_agent(json!({ "agentId": agent_id, "allowAutomation": allowed }), None, false).await.expect("the switch is saved");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_reaches_only_the_agents_that_allow_it() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let (host, prompts) = host_with_fake_codex(folder.path());
    let agents = host.services().agents();
    let mut ids = Vec::new();
    for name in ["Ada", "Ben"] {
        let input = json!({ "projectId": "project-1", "name": name, "role": "Reviewer", "avatarSeed": "seed-1" });
        ids.push(agents.create_project_agent(input).await.expect("an agent")["id"].as_str().unwrap().to_owned());
    }
    let (ada, ben) = (&ids[0], &ids[1]);
    let script = Script { root: host.store().unwrap().automation_root().to_owned() };
    script.files(false).await;

    allow(&host, ada, true).await;
    script.files(true).await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(script.root.clone()), mode(script.root.join("token"))), (0o700, 0o600));
    }
    let (status, listed) = script.call("GET", "/v1/agents", None).await;
    assert_eq!((status, listed.as_array().map(Vec::len), &listed[0]["id"]), (200, Some(1), &json!(ada)), "{listed}");

    let bearer = script.read("headers").unwrap().trim().to_owned();
    assert_eq!(script.send("GET", "/v1/agents", "", None).await.0, 401);
    assert_eq!(script.send("GET", "/v1/agents", "Authorization: Bearer wrong\r\n", None).await.0, 401);
    assert_eq!(script.send("GET", "/v1/agents", &format!("{bearer}\r\nOrigin: https://evil.test\r\n"), None).await.0, 403);
    assert_eq!(script.call("GET", "/v1/other", None).await.0, 404);
    assert_eq!(script.call("POST", "/v1/agents", None).await.0, 405);
    assert_eq!(script.call("GET", &format!("/v1/agents/{ben}/pending"), None).await.0, 403, "Ben does not allow scripts");
    assert_eq!(script.call("GET", &format!("/v1/agents/{ada}/pending"), None).await.0, 200);

    let path = format!("/v1/agents/{ada}/messages");
    assert_eq!(script.call("POST", &path, Some(json!({ "text": "Build it" }))).await.0, 400, "the message needs an id of the script");
    let (status, receipt) = script.call("POST", &path, Some(json!({ "text": "Build it", "clientMessageId": "build-1" }))).await;
    assert_eq!(status, 202, "{receipt}");
    let delivery = receipt["deliveries"][0]["id"].as_str().or_else(|| receipt["deliveryId"].as_str()).unwrap_or_else(|| panic!("{receipt}")).to_owned();
    let deadline = Instant::now() + Duration::from_secs(30);
    let ended = loop {
        let (status, state) = script.call("GET", &format!("/v1/agents/{ada}/deliveries/{delivery}"), None).await;
        assert_eq!(status, 200, "{state}");
        if state["status"] == "completed" {
            break state;
        }
        assert!(Instant::now() < deadline, "the message did not end: {state}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(ended["answer"], "hello", "{ended}");
    assert!(lock(&prompts)[0].contains("Build it"));

    allow(&host, ada, false).await;
    script.files(false).await;
}
