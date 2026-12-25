mod common;

use codebot_bridge::server::Registry;
use codebot_connectors::onepassword::OnePasswordParts;
use codebot_connectors::{Connectors, ConnectorsConfig};
use common::{Client, FakeEffects, scoped, use_test_keys};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MOCK_OP: &str = r#"#!/bin/sh
printf '%s|%s\n' "${OP_SERVICE_ACCOUNT_TOKEN:-}" "$*" >> "$MOCK_DIR/calls.log"
case "$*" in
  "--version") echo "2.30.0" ;;
  "account list --format json") cat "$MOCK_DIR/accounts.json" ;;
  "vault list --account acc-1 --format json") echo '[{"id":"v1","name":"Private"}]' ;;
  "vault create Shared with CodeBot --description Logins that CodeBot agents may use to sign in to sites. --account acc-1 --format json")
    if [ -f "$MOCK_DIR/forbidden" ]; then echo "[ERROR] 2026/12/10 You do not have permission (403) Forbidden" >&2; exit 1; fi
    echo '{"id":"v2","name":"Shared with CodeBot"}' ;;
  "service-account create CodeBot on test-host --vault v2:read_items --account acc-1 --raw") echo "ops_mock_service_account_token_0123456789" ;;
  "vault list --format json")
    if [ "$OP_SERVICE_ACCOUNT_TOKEN" = "bad" ]; then echo "[ERROR] 2026/12/10 invalid service account token" >&2; exit 1; fi
    if [ "$OP_SERVICE_ACCOUNT_TOKEN" = "empty" ]; then echo '[]'; exit 0; fi
    echo '[{"id":"v2","name":"Shared with CodeBot"}]' ;;
  "item list --vault v2 --format json") echo '[{"id":"i1","title":"Site","category":"LOGIN","urls":[{"href":"https://example.com","primary":true}]},{"id":"n1","title":"Note","category":"SECURE_NOTE"}]' ;;
  "item get i1 --vault v2 --format json") echo '{"id":"i1","fields":[{"id":"username","type":"STRING","value":"me"},{"id":"password","type":"CONCEALED","value":"pw"},{"id":"TOTP_1","type":"OTP","value":"otpauth://x","totp":"123456"}],"urls":[{"href":"https://example.com"}]}' ;;
  *) echo "[ERROR] unknown command: $*" >&2; exit 1 ;;
esac
"#;

fn write_mock(folder: &Path) -> PathBuf {
    let path = folder.join("op");
    std::fs::write(&path, MOCK_OP).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        folder.join("accounts.json"),
        r#"[{"account_uuid":"acc-1","email":"a@x.test","url":"my.1password.com"},{"account_uuid":"acc-2"}]"#,
    )
    .unwrap();
    path
}

async fn start(folder: &Path, with_cli: bool) -> (Arc<Connectors>, Arc<FakeEffects>, Client) {
    use_test_keys();
    let op = write_mock(folder);
    let mock_dir = folder.to_string_lossy().into_owned();
    let mut config = ConnectorsConfig::new(folder.join("data"));
    config.onepassword_parts = Some(OnePasswordParts {
        host_name: "test-host".into(),
        installer: None,
        find_cli: Arc::new(move || if with_cli { vec![op.clone()] } else { Vec::new() }),
        parent_env: Arc::new(move || BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("MOCK_DIR".to_owned(), mock_dir.clone())])),
        now: Arc::new(|| 1_700_000_000_000.0),
    });
    let connectors = Connectors::new(config);
    connectors.start().await;
    let effects = Arc::new(FakeEffects::default());
    connectors.set_effects(effects.clone());
    let mut registry = Registry::new();
    codebot_connectors::register(&mut registry, &connectors);
    (connectors, effects, Client::start(registry))
}

fn status(state: &str, setup: Value, accounts: Value, vaults: Value, logins: Value, error: Value) -> Value {
    json!({ "state": state, "setup": setup, "accounts": accounts, "vaultNames": vaults, "loginCount": logins, "error": error })
}

fn calls(folder: &Path) -> Vec<String> {
    std::fs::read_to_string(folder.join("calls.log")).unwrap_or_default().lines().map(str::to_owned).collect()
}

#[cfg_attr(windows, ignore = "the test runs a shell script")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn onepassword_channels_answer_like_electron() {
    let folder = tempfile::tempdir().unwrap();
    let (connectors, effects, mut client) = start(folder.path(), true).await;
    let text = codebot_connectors::text::text;
    let checking = json!({ "cli": "checking", "cliVersion": null, "canInstall": false, "appIntegration": null });
    let ready = json!({ "cli": "ready", "cliVersion": "2.30.0", "canInstall": false, "appIntegration": true });

    let reply = client.call("onepassword-connector:status", Value::Null).await;
    assert_eq!(reply.ok(), &status("disconnected", checking.clone(), json!([]), json!([]), Value::Null, Value::Null));

    let reply = client.call("onepassword-connector:check-setup", Value::Null).await;
    let checked = status("disconnected", ready.clone(), json!([]), json!([]), Value::Null, Value::Null);
    assert_eq!(reply.ok(), &checked);
    assert_eq!(reply.events, vec![("onepassword-connector:changed".to_owned(), checked.clone())]);

    for (payload, message) in [
        (json!("x"), "Invalid 1Password connect input."),
        (json!({}), "accountId is required."),
        (json!({ "accountId": " " }), "accountId is required."),
        (json!({ "accountId": "a".repeat(129) }), "accountId is too long."),
    ] {
        let reply = client.call("onepassword-connector:connect", payload).await;
        assert_eq!(reply.message(), message);
    }
    assert_eq!(client.call("onepassword-connector:connect-with-token", json!("  ")).await.message(), "token is required.");
    assert_eq!(client.call("onepassword-connector:connect-with-token", json!("a".repeat(4097))).await.message(), "token is too long.");
    assert_eq!(client.call("onepassword-connector:host-connect-with-token", scoped(json!(5))).await.message(), "Invalid 1Password connect input.");
    assert_eq!(client.call("onepassword-connector:host-connect-with-token", json!({ "serverId": "s1", "payload": { "token": "x" } })).await.message(), codebot_connectors::text::text("error.team.connectorsUnsupported"));

    let reply = client.call("onepassword-connector:connect", json!({ "accountId": null })).await;
    let choose = status(
        "choose-account",
        ready.clone(),
        json!([{ "id": "acc-1", "label": "a@x.test (my.1password.com)" }, { "id": "acc-2", "label": "acc-2" }]),
        json!([]),
        Value::Null,
        Value::Null,
    );
    assert_eq!(reply.ok(), &choose);
    assert_eq!(reply.event_names(), vec!["onepassword-connector:changed", "onepassword-connector:changed"]);
    assert_eq!(reply.events[0].1["state"], "connecting");

    let reply = client.call("onepassword-connector:connect", json!({ "accountId": "acc-9" })).await;
    assert_eq!(reply.ok(), &status("disconnected", ready.clone(), json!([]), json!([]), Value::Null, json!(text("error.connector.onePasswordCliSignedOut"))));

    std::fs::write(folder.path().join("forbidden"), "").unwrap();
    let reply = client.call("onepassword-connector:connect", json!({ "accountId": "acc-1" })).await;
    assert_eq!(reply.ok()["error"], json!(text("error.connector.onePasswordCliForbidden")));
    std::fs::remove_file(folder.path().join("forbidden")).unwrap();

    std::fs::remove_file(folder.path().join("calls.log")).unwrap();
    let reply = client.call("onepassword-connector:connect", json!({ "accountId": "acc-1" })).await;
    let connected = status("connected", ready.clone(), json!([]), json!(["Shared with CodeBot"]), json!(1), Value::Null);
    assert_eq!(reply.ok(), &connected);
    assert_eq!(
        calls(folder.path()),
        vec![
            "|account list --format json",
            "|vault list --account acc-1 --format json",
            "|vault create Shared with CodeBot --description Logins that CodeBot agents may use to sign in to sites. --account acc-1 --format json",
            "|service-account create CodeBot on test-host --vault v2:read_items --account acc-1 --raw",
            "ops_mock_service_account_token_0123456789|vault list --format json",
            "ops_mock_service_account_token_0123456789|item list --vault v2 --format json",
        ]
    );
    let file = std::fs::read_to_string(folder.path().join("data").join(codebot_connectors::ONEPASSWORD_CONNECTOR_FILE)).unwrap();
    let envelope: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(envelope.as_object().unwrap().keys().collect::<Vec<_>>(), vec!["version", "record"]);
    assert!(!file.contains("ops_mock"));

    let logins = connectors.onepassword().logins_for("https://example.com").await.unwrap().unwrap();
    assert_eq!(logins, vec![json!({ "id": "i1", "title": "Site", "username": "me", "hasOneTimePassword": true })]);
    assert_eq!(connectors.onepassword().secret_for("i1", "https://example.com", "password").await.unwrap().as_deref(), Some("pw"));
    assert_eq!(connectors.onepassword().secret_for("i1", "https://example.com", "totp").await.unwrap().as_deref(), Some("123456"));
    assert_eq!(connectors.onepassword().secret_for("i1", "https://other.test", "password").await.unwrap(), None);

    let reply = client.call("onepassword-connector:host-status", scoped(Value::Null)).await;
    assert_eq!(reply.ok(), &connected);

    let reply = client.call("onepassword-connector:disconnect", Value::Null).await;
    assert_eq!(reply.ok(), &status("disconnected", ready.clone(), json!([]), json!([]), Value::Null, Value::Null));
    assert!(!folder.path().join("data").join(codebot_connectors::ONEPASSWORD_CONNECTOR_FILE).exists());

    let reply = client.call("onepassword-connector:connect-with-token", json!(" bad ")).await;
    assert_eq!(reply.ok(), &status("disconnected", ready.clone(), json!([]), json!([]), Value::Null, json!(text("error.connector.onePasswordTokenRejected"))));
    let reply = client.call("onepassword-connector:connect-with-token", json!("empty")).await;
    assert_eq!(reply.ok()["error"], json!(text("error.connector.onePasswordNoVault")));
    let reply = client.call("onepassword-connector:host-connect-with-token", scoped(json!({ "token": " good-token " }))).await;
    assert_eq!(reply.ok(), &connected);
    assert!(calls(folder.path()).iter().any(|line| line == "good-token|vault list --format json"));

    let reply = client.call("onepassword-connector:cancel", Value::Null).await;
    assert_eq!(reply.ok(), &connected);
    let reply = client.call("onepassword-connector:host-disconnect", scoped(Value::Null)).await;
    assert_eq!(reply.ok()["state"], "disconnected");

    let reply = client.call("onepassword-connector:open-app", Value::Null).await;
    assert_eq!(reply.ok(), &Value::Null);
    assert_eq!(*effects.links.lock().unwrap(), vec!["onepassword://".to_owned()]);
    *effects.link_error.lock().unwrap() = Some("no handler".to_owned());
    let reply = client.call("onepassword-connector:open-app", Value::Null).await;
    assert_eq!(reply.message(), "no handler");
    assert_eq!(effects.links.lock().unwrap().last().map(String::as_str), Some("https://1password.com/downloads/"));

    let reply = client.call("onepassword-connector:install-cli", Value::Null).await;
    assert_eq!(reply.ok()["state"], "disconnected");
    connectors.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn onepassword_without_a_cli_says_so() {
    let folder = tempfile::tempdir().unwrap();
    let (_connectors, _effects, mut client) = start(folder.path(), false).await;
    let reply = client.call("onepassword-connector:connect", json!({ "accountId": null })).await;
    let missing = json!({ "cli": "missing", "cliVersion": null, "canInstall": false, "appIntegration": null });
    assert_eq!(
        reply.ok(),
        &status("disconnected", missing, json!([]), json!([]), Value::Null, json!(codebot_connectors::text::text("error.connector.onePasswordCliMissing")))
    );
}
