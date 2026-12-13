//! The secret store methods (`dispatch::SECRET_STORE_METHODS`) on real files with the real cipher code. The keys
//! come from a fixed test password (`KeySource::Test`), never from a real Keychain or keyring.
use base64::Engine;
use codebot_os::safe_storage::{Platform, crypto, test_keys};
use codebot_services::dispatch;
use codebot_services::secret_cipher::{KeySource, set_key_source};
use serde_json::{Value, json};
use std::path::Path;

const PASSWORD: &str = "secret stores test password";

fn setup() -> tempfile::TempDir {
    set_key_source(KeySource::Test(Some(PASSWORD.to_owned())));
    tempfile::tempdir().expect("temp dir")
}

fn storage(folder: &Path, platform: &str, available: Value) -> Value {
    json!({
        "platform": platform, "appName": "CodeBot Secret Stores Test", "userData": folder, "keyPath": folder.join("secret-storage.key"),
        "ready": true, "available": available, "linuxBackend": null, "unavailableMessage": "Secure storage is not available.",
    })
}

fn call(method: &str, params: Value) -> Result<Value, (i64, String)> {
    dispatch::call(method, &params).map_err(|e| (e.code, e.message))
}

fn b64(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(text).expect("base64")
}

fn save_input(id: &str, env: Value) -> Value {
    json!({ "id": id, "name": "Agent", "command": "agent-cli", "args": ["--acp"], "env": env, "usagePrompt": null })
}

/// The store state of a result (what the TypeScript store holds after the call), for the next change.
fn state_of(result: &Value) -> Value {
    json!({ "readOnly": result["readOnly"], "entries": result["entries"] })
}

fn empty_state() -> Value {
    json!({ "readOnly": false, "entries": [] })
}

#[test]
fn custom_agents_round_trip_with_safe_storage() {
    let folder = setup();
    let path = folder.path().join("custom-agents.json");
    let storage = storage(folder.path(), "darwin", Value::Null);
    let saved = call(
        "services:agents.save",
        json!({ "path": path, "storage": storage, "state": empty_state(), "input": save_input("custom-a", json!([{ "name": "API_KEY", "value": "sk-test" }, { "name": "B", "value": "2" }])) }),
    )
    .unwrap();
    assert_eq!(saved["readOnly"], false);
    assert_eq!(saved["keyFileMade"], Value::Null);
    assert_eq!(saved["entries"][0]["values"], json!({ "API_KEY": "sk-test", "B": "2" }));
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file["version"], 1);
    let secret = b64(file["agents"][0]["secret"].as_str().unwrap());
    assert_eq!(&secret[..3], b"v10", "macOS safeStorage writes v10");
    // What Electron would read: the same bytes decrypt with the macOS key of the same password.
    let plain = test_keys(Platform::Mac, PASSWORD).decrypt(&secret).unwrap();
    assert_eq!(plain, br#"{"values":{"API_KEY":"sk-test","B":"2"}}"#);
    let loaded = call("services:agents.load", json!({ "path": path, "storage": storage })).unwrap();
    assert_eq!(loaded["entries"], saved["entries"]);
    assert_eq!(loaded["missing"], false);
    // Keeping the values (all null, same names) keeps the sealed text as it is.
    let kept = call(
        "services:agents.save",
        json!({ "path": path, "storage": storage, "state": state_of(&loaded), "input": save_input("custom-a", json!([{ "name": "API_KEY", "value": null }, { "name": "B", "value": null }])) }),
    )
    .unwrap();
    let again: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(again["agents"][0]["secret"], file["agents"][0]["secret"]);
    // A change works on the state it is given, not on the file (like the TypeScript store): the entry that the file
    // lost meanwhile is written again.
    std::fs::write(&path, r#"{"version":1,"agents":[]}"#).unwrap();
    let other = call(
        "services:agents.save",
        json!({ "path": path, "storage": storage, "state": state_of(&kept), "input": save_input("custom-z", json!([])) }),
    )
    .unwrap();
    assert_eq!(other["entries"].as_array().unwrap().len(), 2);
    let removed = call("services:agents.remove", json!({ "path": path, "storage": storage, "state": state_of(&other), "id": "custom-a" })).unwrap();
    assert_eq!(removed["entries"].as_array().unwrap().len(), 1);
    assert_eq!(removed["entries"][0]["stored"]["id"], "custom-z");
    let missing = call("services:agents.load", json!({ "path": folder.path().join("none.json"), "storage": storage })).unwrap();
    assert_eq!(missing["missing"], true);
    // A state that is not a store state is refused before anything is written.
    let bad = call("services:agents.save", json!({ "path": path, "storage": storage, "state": { "readOnly": false, "entries": [{ "stored": { "id": 1 } }] }, "input": save_input("custom-y", json!([])) }));
    assert_eq!(bad.unwrap_err().0, -32602);
    assert_eq!(call("services:agents.remove", json!({ "path": path, "storage": storage, "id": "custom-z" })).unwrap_err().0, -32602);
}

#[test]
fn custom_agents_use_the_key_file_when_electron_has_no_key() {
    let folder = setup();
    let path = folder.path().join("custom-agents.json");
    let off = storage(folder.path(), "darwin", json!(false));
    let saved = call("services:agents.save", json!({ "path": path, "storage": off, "state": empty_state(), "input": save_input("custom-b", json!([{ "name": "K", "value": "v" }])) })).unwrap();
    assert_eq!(saved["keyFileMade"], "unavailable");
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(&b64(file["agents"][0]["secret"].as_str().unwrap())[..4], crypto::OBK1);
    assert!(folder.path().join("secret-storage.key").exists());
    // Electron available again later: obk1 values still read through the key file.
    let on = storage(folder.path(), "darwin", Value::Null);
    let loaded = call("services:agents.load", json!({ "path": path, "storage": on })).unwrap();
    assert_eq!(loaded["entries"][0]["values"], json!({ "K": "v" }));
    assert_eq!(loaded["keyFileMade"], Value::Null);
}

#[test]
fn custom_agents_no_secure_storage_and_read_only_files() {
    let folder = setup();
    let path = folder.path().join("custom-agents.json");
    let not_ready = json!({
        "platform": "win32", "appName": "x", "userData": folder.path(), "keyPath": folder.path().join("k"),
        "ready": true, "available": false, "linuxBackend": null, "unavailableMessage": "u",
    });
    let error = call("services:agents.save", json!({ "path": path, "storage": not_ready, "state": empty_state(), "input": save_input("custom-c", json!([{ "name": "K", "value": "v" }])) })).unwrap_err();
    assert_eq!(error.1, "This computer has no secure storage, so environment values cannot be saved. Remove them and try again.");
    assert!(!path.exists());
    std::fs::write(&path, r#"{"version":2,"agents":[]}"#).unwrap();
    let loaded = call("services:agents.load", json!({ "path": path, "storage": not_ready })).unwrap();
    assert_eq!(loaded["readOnly"], true);
    let error = call("services:agents.remove", json!({ "path": path, "storage": not_ready, "state": state_of(&loaded), "id": "custom-c" })).unwrap_err();
    assert_eq!(error.1, "The saved custom agents were written by a newer version of CodeBot, or the file cannot be read. Update CodeBot to change them.");
    // `1.0` is the version 1 for JSON.parse.
    std::fs::write(&path, r#"{"version":1.0,"agents":[]}"#).unwrap();
    assert_eq!(call("services:agents.load", json!({ "path": path, "storage": not_ready })).unwrap()["readOnly"], false);
}

#[test]
fn connectors_round_trip_each_kind() {
    let folder = setup();
    let storage = storage(folder.path(), "linux", json!(true));
    let records = [
        ("github", json!({ "accessToken": "gho_x", "accessTokenExpiresAt": null, "refreshToken": null, "refreshTokenExpiresAt": null, "login": "octo", "userId": 7, "avatarUrl": null })),
        ("onepassword", json!({ "token": "ops_x", "accountId": null, "connectedAt": 1_700_000_000_000_u64 })),
        ("bitwarden", json!({ "serverUrl": "https://vault.example", "clientId": "user.x", "clientSecret": "s", "masterPassword": "m", "connectedAt": 1 })),
    ];
    for (kind, record) in records {
        let path = folder.path().join(format!("{kind}.json"));
        let written = call("services:connectors.write", json!({ "kind": kind, "path": path, "storage": storage, "record": record })).unwrap();
        assert_eq!(written, json!({ "keyFileMade": null }));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(r#"{"version":1,"record":""#) && text.ends_with("\"}\n"), "{text}");
        let envelope: Value = serde_json::from_str(&text).unwrap();
        let sealed = b64(envelope["record"].as_str().unwrap());
        assert_eq!(&sealed[..3], b"v11", "Linux with a keyring key writes v11");
        assert_eq!(test_keys(Platform::Linux, PASSWORD).decrypt(&sealed).unwrap(), codebot_services::js::stringify(&record).into_bytes());
        let loaded = call("services:connectors.load", json!({ "kind": kind, "path": path, "storage": storage })).unwrap();
        assert_eq!(loaded["error"], Value::Null, "{kind}");
        assert_eq!(loaded["record"], record, "{kind}");
        call("services:connectors.clear", json!({ "kind": kind, "path": path })).unwrap();
        assert!(!path.exists());
        call("services:connectors.clear", json!({ "kind": kind, "path": path })).unwrap();
        assert_eq!(call("services:connectors.load", json!({ "kind": kind, "path": path, "storage": storage })).unwrap()["record"], Value::Null);
    }
}

#[test]
fn connector_files_that_cannot_be_read() {
    let folder = setup();
    let storage = storage(folder.path(), "darwin", Value::Null);
    let path = folder.path().join("github.json");
    let load = || call("services:connectors.load", json!({ "kind": "github", "path": path, "storage": storage })).unwrap();
    let write = |record: Value| call("services:connectors.write", json!({ "kind": "github", "path": path, "storage": storage, "record": record })).unwrap();
    // A required nullable key that is missing (zod `.nullable()`), and an empty token (`min(1)`).
    write(json!({ "accessToken": "t", "refreshToken": null, "refreshTokenExpiresAt": null, "login": "l", "userId": 1, "avatarUrl": null }));
    assert_eq!(load()["error"], "The GitHub connection file is unreadable.");
    write(json!({ "accessToken": "", "accessTokenExpiresAt": null, "refreshToken": null, "refreshTokenExpiresAt": null, "login": "l", "userId": 1, "avatarUrl": null }));
    assert_eq!(load()["error"], "The GitHub connection file is unreadable.");
    std::fs::write(&path, format!("{{\"version\":1,\"record\":\"{}\"}}", "A".repeat(70_000))).unwrap();
    assert_eq!(load()["error"], "The GitHub connection file is too large.");
    std::fs::write(&path, "{\"version\":1,\"record\":\"djEwAAAA\"}").unwrap();
    assert_eq!(load()["error"], "The GitHub connection file is unreadable.");
    // Base64 with line breaks still reads (`Buffer.from(text, "base64")`), and version `1.0` is 1.
    let record = json!({ "accessToken": "t", "accessTokenExpiresAt": 5, "refreshToken": "r", "refreshTokenExpiresAt": null, "login": "l", "userId": 1, "avatarUrl": "https://a" });
    write(record.clone());
    let envelope: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let sealed = envelope["record"].as_str().unwrap();
    std::fs::write(&path, format!("{{\"version\":1.0,\"record\":\"{}\\n{}\"}}", &sealed[..8], &sealed[8..])).unwrap();
    assert_eq!(load()["record"], record);
}

#[test]
fn the_secret_cipher_methods() {
    let folder = setup();
    let linux = storage(folder.path(), "linux", json!(true));
    let sealed = call("services:secretStorage.encrypt", json!({ "storage": linux, "value": "hello" })).unwrap();
    let blob = sealed["value"].as_str().unwrap();
    assert_eq!(&b64(blob)[..3], b"v11");
    assert_eq!(call("services:secretStorage.decrypt", json!({ "storage": linux, "value": blob })).unwrap()["value"], "hello");
    assert_eq!(call("services:secretStorage.canPersist", json!({ "storage": linux })).unwrap()["value"], true);
    // Linux: a value safeStorage cannot decrypt makes the key file; the failure is a value that says so.
    let failed = call("services:secretStorage.decrypt", json!({ "storage": linux, "value": "djExAAAAAAAAAAAAAAAAAAAAAAA=" })).unwrap();
    assert_eq!(failed, json!({ "error": "Error while decrypting the ciphertext provided to safeStorage.decryptString.", "keyFileMade": "decrypt" }));
    let next = call("services:secretStorage.encrypt", json!({ "storage": linux, "value": "after" })).unwrap();
    assert_eq!(next["keyFileMade"], Value::Null, "reported once");
    assert_eq!(&b64(next["value"].as_str().unwrap())[..4], crypto::OBK1);
    let windows = storage(folder.path(), "win32", json!(false));
    let failed = call("services:secretStorage.encrypt", json!({ "storage": windows, "value": "x" })).unwrap();
    assert_eq!(failed, json!({ "error": "Secure storage is not available.", "keyFileMade": null }));
    assert_eq!(call("services:secretStorage.canPersist", json!({ "storage": windows })).unwrap()["value"], false);
    assert_eq!(call("services:secretStorage.prepare", json!({ "storage": windows })).unwrap(), json!({ "value": true, "reason": null }));
    // Bad params stay errors.
    assert_eq!(call("services:secretStorage.decrypt", json!({ "storage": linux, "value": "!!" })).unwrap_err().0, codebot_services::INVALID_PARAMS);
}
