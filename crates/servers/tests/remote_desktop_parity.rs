//! Replays the answers of the Electron code of the group `remoteDesktop` (`remote-desktop-manager.ts`, the
//! `remoteDesktop` handlers of `ipc/team-handlers.ts`, the remote desktop methods of `RemoteServerManager`), recorded
//! over fake services by `tests/ts/record-srv1b.ts` (`tests/fixtures/remote_desktop.json`), against
//! [`RemoteDesktopManager`] and its handlers over the same fakes: each result or error (text and reference), the
//! calls to the host and the joined servers, and the `changed` events of each step.
use async_trait::async_trait;
use codebot_app_services::{
    AppServices, Decoder, HostService, RemoteDesktopFailure, RemoteRequestInit, RemoteServers, ServiceError,
};
use codebot_servers::remote_desktop::{RemoteDesktopManager, handlers};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/remote_desktop.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn js(value: &Value) -> String {
    codebot_team::js::stringify(value)
}

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<Value>>,
    events: Mutex<Vec<Value>>,
}

impl Recorder {
    fn call(&self, value: Value) {
        self.calls.lock().unwrap().push(value);
    }
}

struct FakeHost {
    world: Value,
    recorder: Arc<Recorder>,
}

#[async_trait]
impl HostService for FakeHost {
    async fn check_remote_desktop_setup(&self) -> Result<Value, ServiceError> {
        self.recorder.call(json!("checkRemoteDesktopSetup"));
        Ok(self.world["host"]["setup"].clone())
    }

    async fn open_remote_desktop_setup(&self, action: &str) -> Result<(), ServiceError> {
        self.recorder.call(json!({ "openRemoteDesktopSetup": action }));
        if action == self.world["host"]["openFails"] {
            return Err(ServiceError::new(self.world["host"]["openFailText"].as_str().unwrap()));
        }
        Ok(())
    }

    async fn test_local_remote_desktop(&self, session_id: &str, action: &str) -> Result<Value, ServiceError> {
        self.recorder.call(json!({ "testLocalRemoteDesktop": [session_id, action] }));
        Ok(self.world["host"]["test"].clone())
    }

    async fn create_local_remote_desktop_test_session(&self) -> Result<Value, ServiceError> {
        self.recorder.call(json!("createLocalRemoteDesktopTestSession"));
        Ok(self.world["host"]["session"].clone())
    }

    async fn close_local_remote_desktop_test_session(&self, session_id: &str) -> Result<(), ServiceError> {
        self.recorder.call(json!({ "closeLocalRemoteDesktopTestSession": session_id }));
        Ok(())
    }
}

/// The failure of a request, as `RemoteServerManager.request` gives it: the error, and the code of a
/// `RemoteRequestError`.
type Failed = (ServiceError, Option<String>);

struct FakeServers {
    world: Value,
    recorder: Arc<Recorder>,
}

impl FakeServers {
    fn answer(&self, server_id: &str, path: &str, init: &RemoteRequestInit, decode: Decoder) -> Result<Value, Failed> {
        self.recorder.call(json!({ "request": {
            "serverId": server_id, "path": path, "method": init.method, "body": init.body, "timeoutMs": init.timeout_ms,
        } }));
        let Some(server) = self.world["answers"].get(server_id) else {
            return Err((ServiceError::server_not_found(), None));
        };
        let value = server.get(path).cloned().unwrap_or(Value::Null);
        if let Some(fail) = value.get("fail") {
            let status = fail["status"].as_u64().unwrap();
            let code = fail["code"].as_str().map(str::to_string);
            let reference = match &code {
                Some(code) => format!("http/{status}/{code}"),
                None => format!("http/{status}"),
            };
            return Err((ServiceError::with_reference(fail["message"].as_str().unwrap(), reference), code));
        }
        decode(&value).map_err(|_| {
            (ServiceError::with_reference(codebot_app_services::servers::TEXT_UNSAFE_DATA, "code/protocol_error"), None)
        })
    }
}

#[async_trait]
impl RemoteServers for FakeServers {
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        capability == "remote-desktop-setup" && self.world["capable"].as_array().unwrap().iter().any(|id| id == server_id)
    }

    async fn request_decoded(
        &self,
        server_id: &str,
        path: &str,
        init: RemoteRequestInit,
        decode: Decoder,
    ) -> Result<Value, ServiceError> {
        self.answer(server_id, path, &init, decode).map_err(|(error, _)| error)
    }

    async fn create_remote_desktop_session(&self, server_id: &str) -> Result<Value, RemoteDesktopFailure> {
        let init = RemoteRequestInit { method: Some("POST".into()), body: Some(json!({})), timeout_ms: Some(60_000) };
        self.answer(server_id, "/v1/remote-screen/sessions", &init, codebot_servers::decode::remote_desktop_session)
            .map_err(|(error, request_code)| RemoteDesktopFailure { error, request_code })
    }
}

#[tokio::test]
async fn remote_desktop_matches_the_recorded_electron_answers() {
    let fixture = fixture();
    let mut checked = 0;
    for scenario in fixture["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let recorder = Arc::new(Recorder::default());
        let services = AppServices::not_ready();
        let world = fixture["world"].clone();
        services.install_host(Arc::new(FakeHost { world: world.clone(), recorder: Arc::clone(&recorder) }));
        services.install_servers(Arc::new(FakeServers { world, recorder: Arc::clone(&recorder) }));
        let events = Arc::clone(&recorder);
        let manager =
            RemoteDesktopManager::new(services.clone(), Arc::new(move |sessions| events.events.lock().unwrap().push(sessions)));
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            recorder.calls.lock().unwrap().clear();
            recorder.events.lock().unwrap().clear();
            let outcome = match step["op"].as_str().unwrap() {
                "ipc" => match handlers::answer(&services, &manager, step["channel"].as_str().unwrap(), &step["payload"]).await {
                    Ok(result) => json!({ "result": result }),
                    Err(error) => json!({ "error": {
                        "message": error.message,
                        "reference": error.data.as_ref().and_then(|data| data.get("reference")).cloned().unwrap_or(Value::Null),
                    } }),
                },
                "stop" => {
                    manager.stop().await;
                    Value::Null
                }
                other => panic!("unknown step {other}"),
            };
            let label = format!("{name} step {index} {}", js(step).chars().take(160).collect::<String>());
            assert_eq!(js(&outcome), js(&step["outcome"]), "{label}: outcome");
            assert_eq!(js(&json!(*recorder.calls.lock().unwrap())), js(&step["calls"]), "{label}: calls");
            assert_eq!(js(&json!(*recorder.events.lock().unwrap())), js(&step["events"]), "{label}: events");
            checked += 1;
        }
    }
    assert!(checked >= 40, "only {checked} steps");
}

#[tokio::test]
async fn without_a_host_or_servers_the_app_is_not_ready_and_no_server_is_known() {
    let services = AppServices::not_ready();
    let manager = RemoteDesktopManager::new(services.clone(), Arc::new(|_| {}));
    let error = handlers::answer(&services, &manager, "remote-desktop:check-setup", &json!("local")).await.unwrap_err();
    assert_eq!(error.message, "CodeBot is not ready.");
    let error = handlers::answer(&services, &manager, "remote-desktop:connect", &json!({ "serverId": "s" })).await.unwrap_err();
    assert_eq!(error.message, "Remote server not found.");
    let error = handlers::answer(&services, &manager, "remote-desktop:check-setup", &json!("s")).await.unwrap_err();
    assert_eq!(error.message, "Update CodeBot on the host to check remote desktop setup.");
    assert_eq!(handlers::answer(&services, &manager, "remote-desktop:list", &Value::Null).await, Ok(json!([])));
}
