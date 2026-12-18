//! The remote branches (another server) of the scoped `vault`, `passwordManagers`, `bitwardenConnector` and
//! `onePasswordConnector` channels against the Electron handlers. The fixture `fixtures/remote.cases.json` is recorded
//! from the real TypeScript handlers by `tests/ts/record-remote.ts` (fake server client, same answers):
//!   bun --preload ./crates/connectors/tests/ts/electron-stub.ts crates/connectors/tests/ts/record-remote.ts
//! Each case checks the answer (or the error text), the routes and bodies sent to the server, the copied text and the
//! opened links. RP-013 and RP-017 (`69bec9a41:docs/rust-migration/status/review-port.md`).
mod common;

use codebot_bridge::server::Registry;
use codebot_connectors::{Connectors, ConnectorsConfig};
use common::{Client, FakeEffects, use_test_keys};
use serde_json::{Value, json};
use std::sync::Arc;

const SERVER: &str = "s1";

fn fixture() -> Vec<Value> {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/remote.cases.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|item| item.as_str().unwrap().to_owned()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_branches_match_the_electron_handlers() {
    use_test_keys();
    let folder = tempfile::tempdir().unwrap();
    let connectors = Connectors::new(ConnectorsConfig::new(folder.path().to_path_buf()));
    connectors.start().await;
    let effects = Arc::new(FakeEffects::default());
    connectors.set_effects(effects.clone());
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    let mut client = Client::start(registry);
    let csv_path = folder.path().join("logins.csv");
    let cases = fixture();
    assert!(cases.len() >= 40, "the fixture has {} cases", cases.len());
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        *effects.capabilities.lock().unwrap() = strings(&case["capabilities"]).iter().map(|capability| format!("{SERVER}:{capability}")).collect();
        *effects.remote_answers.lock().unwrap() =
            case["answers"].as_object().unwrap().iter().map(|(path, answer)| (format!("{SERVER}{path}"), answer.clone())).collect();
        effects.remote_calls.lock().unwrap().clear();
        effects.clipboard.lock().unwrap().clear();
        effects.links.lock().unwrap().clear();
        *effects.answer.lock().unwrap() = match case["csv"].as_str() {
            Some(csv) => {
                std::fs::write(&csv_path, csv).unwrap();
                Some(csv_path.clone())
            }
            None => None,
        };
        let reply = client.call(case["channel"].as_str().unwrap(), case["payload"].clone()).await;
        match case["outcome"].get("error") {
            Some(error) => assert_eq!(reply.result.as_ref().err().map(|_| reply.message()), error.as_str(), "{name}: {:?}", reply.result),
            None => assert_eq!(reply.result.as_ref().ok(), Some(&case["outcome"]["result"]), "{name}: {:?}", reply.result),
        }
        let calls: Vec<Value> =
            effects.remote_calls.lock().unwrap().iter().map(|(server, path, body)| {
                assert_eq!(server, SERVER, "{name}");
                json!({ "path": path, "body": body })
            }).collect();
        assert_eq!(Value::Array(calls), case["calls"], "{name}: the server calls");
        assert_eq!(*effects.clipboard.lock().unwrap(), strings(&case["clipboard"]), "{name}: the clipboard");
        assert_eq!(*effects.links.lock().unwrap(), strings(&case["links"]), "{name}: the links");
    }
}

/// RP-017: the secrets that go to another server, or come from it, are given to the redaction (vault-handlers.ts
/// `remoteReveal`, `hostSave`, `remoteImportCsv`; the connect decoders of the Bitwarden, 1Password and password
/// manager handlers).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_secrets_are_redacted() {
    use_test_keys();
    let folder = tempfile::tempdir().unwrap();
    let connectors = Connectors::new(ConnectorsConfig::new(folder.path().to_path_buf()));
    connectors.start().await;
    let effects = Arc::new(FakeEffects::default());
    connectors.set_effects(effects.clone());
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    let mut client = Client::start(registry);
    let cases = fixture();
    let secrets = [
        ("vault reveal v3", "pw-remote-1"),
        ("vault copy v4", "sk-remote-2"),
        ("vault save login v3", "pw-abc"),
        ("vault save login v3", "JBSWY3DPEHPK3PXP"),
        ("vault save card v1", "4242424242424242"),
        ("vault import", "pw-654321"),
        ("bitwarden connect", "bw-client-secret-1"),
        ("password managers connect key", "pass-key-1"),
        ("1password connect with token", "ops_token_1"),
    ];
    for (name, secret) in secrets {
        let case = cases.iter().find(|case| case["name"] == name).unwrap();
        *effects.capabilities.lock().unwrap() = strings(&case["capabilities"]).iter().map(|capability| format!("{SERVER}:{capability}")).collect();
        *effects.remote_answers.lock().unwrap() =
            case["answers"].as_object().unwrap().iter().map(|(path, answer)| (format!("{SERVER}{path}"), answer.clone())).collect();
        if let Some(csv) = case["csv"].as_str() {
            let path = folder.path().join("logins.csv");
            std::fs::write(&path, csv).unwrap();
            *effects.answer.lock().unwrap() = Some(path);
        }
        let _ = client.call(case["channel"].as_str().unwrap(), case["payload"].clone()).await;
        let shown = codebot_connectors::redact::redact_text(&format!("the log shows {secret} here"));
        assert!(!shown.contains(secret), "{name}: {secret} is not redacted: {shown}");
    }
}
