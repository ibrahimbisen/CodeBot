//! Behaviour tests with fake CLI scripts and real files. Nothing here calls a real `bw`, `op` or `pass` binary
//! and no real secret is read: every value below is made up for the test.
#[cfg(unix)]
#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use codebot_services::FakeCipher;
use codebot_services::bitwarden::{self, BitwardenService, BwCli, BwRunner, ProcessRunner, RunError};
use codebot_services::connectors::{BitwardenRecord, ConnectorStore};
use codebot_services::custom_agents::{self, CustomAgentStore};
use std::collections::BTreeMap;

#[test]
fn bw_environment_is_clean_and_carries_only_what_is_needed() {
    let parent: BTreeMap<String, String> = [
        ("HOME", "/home/x"),
        ("PATH", "/bin"),
        ("OPENAI_API_KEY", "sk-not-for-bw"),
        ("BW_SESSION", "stale-session"),
        ("BW_PASSWORD", "stale-password"),
        ("BITWARDENCLI_APPDATA_DIR", "/data"),
        ("TMP", ""),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();
    let extra = BTreeMap::from([("BW_SESSION".to_owned(), "fresh".to_owned())]);
    let env = bitwarden::cli_environment(&parent, &extra);
    assert_eq!(env.get("BITWARDENCLI_INTERACTIVE").map(String::as_str), Some("false"));
    assert_eq!(env.get("HOME").map(String::as_str), Some("/home/x"));
    assert_eq!(env.get("BITWARDENCLI_APPDATA_DIR").map(String::as_str), Some("/data"));
    assert_eq!(env.get("BW_SESSION").map(String::as_str), Some("fresh"));
    assert!(!env.contains_key("OPENAI_API_KEY"), "unrelated secrets must not reach bw");
    assert!(!env.contains_key("BW_PASSWORD"), "a stale password must not reach bw");
    assert!(!env.contains_key("TMP"), "empty values are skipped like the TypeScript code");
}

#[cfg(unix)]
mod fake_cli {
    use super::*;

    fn script(dir: &std::path::Path, body: &str) -> String {
        let path = dir.join("bw");
        crate::executable::write(&path, format!("#!/bin/sh\n{body}\n"));
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn process_runner_runs_the_script_with_the_clean_environment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe = script(
            dir.path(),
            r#"case "$1" in
  env) echo "interactive=$BITWARDENCLI_INTERACTIVE session=$BW_SESSION leaked=${OPENAI_API_KEY:-none}";;
  fail) echo oops >&2; exit 3;;
  backfill) echo "KeyIdBackfillError: x" >&2; exit 1;;
  big) head -c 9000000 /dev/zero | tr '\0' a;;
esac"#,
        );
        let parent = BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned()), ("OPENAI_API_KEY".to_owned(), "sk-no".to_owned())]);
        let runner = ProcessRunner { parent_env: parent };
        let extra = BTreeMap::from([("BW_SESSION".to_owned(), "abc".to_owned())]);
        let out = runner.run(&exe, &["env".to_owned()], &extra).expect("runs");
        assert_eq!(out.trim(), "interactive=false session=abc leaked=none");
        assert_eq!(runner.run(&exe, &["fail".to_owned()], &BTreeMap::new()), Err(RunError::Failed));
        assert_eq!(runner.run(&exe, &["backfill".to_owned()], &BTreeMap::new()), Err(RunError::KeyIdBackfill));
        assert_eq!(runner.run(&exe, &["big".to_owned()], &BTreeMap::new()), Err(RunError::Failed), "output over 8 MiB fails");
        assert_eq!(runner.run("/nonexistent/bw", &[], &BTreeMap::new()), Err(RunError::Failed));
    }

    #[test]
    fn service_end_to_end_over_a_fake_bw_script() {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = "11111111-1111-4111-8111-111111111111";
        let item = "22222222-2222-4222-8222-222222222222";
        let one = format!(
            r#"{{"id":"{item}","name":"Example","type":1,"folderId":"{folder}","reprompt":0,"login":{{"username":"u@example.com","password":"fake-pw","totp":"otpauth://x","uris":[{{"uri":"https://example.com"}}]}}}}"#
        );
        let exe = script(
            dir.path(),
            &format!(
                r#"[ "$BW_SESSION" = "fake-key" ] || exit 9
case "$1 $2" in
  "sync ") ;;
  "list folders") echo '[{{"id":"{folder}","name":"Shared with CodeBot"}}]';;
  "list items") [ "$4" = "{folder}" ] || exit 8; echo '[{one}]';;
  "get item") echo '{one}';;
  "get totp") echo 123456;;
  *) exit 7;;
esac"#
            ),
        );
        let finder = |exe: String| -> bitwarden::Finder { Box::new(move |_| Ok(BwCli { executable: exe.clone(), launch_path: None })) };
        let mut service = BitwardenService::new(Box::new(ProcessRunner::from_environment()), finder(exe.clone()), None);
        let status = service.connect("fake-key").expect("connects");
        assert!(status.connected);
        let logins = service.logins_for("https://example.com").expect("logins").expect("connected");
        assert_eq!(logins.len(), 1);
        assert_eq!(logins[0].username.as_deref(), Some("u@example.com"));
        assert!(logins[0].has_one_time_password);
        assert_eq!(service.secret_for(item, "https://example.com", "password").expect("secret").as_deref(), Some("fake-pw"));
        assert_eq!(service.secret_for(item, "https://example.com", "totp").expect("totp").as_deref(), Some("123456"));
        assert_eq!(service.secret_for(item, "https://evil.example", "password").expect("secret"), None, "another origin gets nothing");
        // A wrong session key makes the script exit 9: the service reports the generic failure text.
        let mut wrong = BitwardenService::new(Box::new(ProcessRunner::from_environment()), finder(exe), None);
        let error = wrong.connect("other-key").expect_err("fails");
        assert_eq!(error.text(), bitwarden::text::FAILED);
        assert!(!wrong.status().connected);
    }
}

#[test]
fn bw_argument_lists_never_hold_secrets() {
    assert_eq!(bitwarden::args::unlock(), ["unlock", "--passwordenv", "BW_PASSWORD", "--raw"]);
    assert_eq!(bitwarden::args::login_api_key(), ["login", "--apikey"]);
}

#[test]
fn host_connection_record_file_holds_no_plain_secret() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = ConnectorStore::<BitwardenRecord>::new(dir.path().join("c.json"), Box::new(FakeCipher { persist: true }));
    let record = BitwardenRecord {
        server_url: "https://v.example.com".into(),
        client_id: "client-id-xyz".into(),
        client_secret: "client-secret-xyz".into(),
        master_password: "master-password-xyz".into(),
        connected_at: 1.0,
    };
    assert_eq!(store.write(record, || true), Ok(true));
    let file = std::fs::read_to_string(dir.path().join("c.json")).expect("read");
    assert!(!file.contains("client-secret-xyz") && !file.contains("master-password-xyz"));
}

#[test]
fn custom_agent_secret_values_are_not_in_the_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("custom-agents.json");
    let mut store = CustomAgentStore::new(&path, Box::new(FakeCipher { persist: true }), Box::new(|_| None));
    let input = custom_agents::parse_save(
        &serde_json::json!({ "id": "agent-one", "name": "One", "command": "one", "env": [{ "name": "TOKEN", "value": "plain-token-value" }] }),
        "darwin",
    )
    .expect("valid");
    store.save(&input).expect("saved");
    let file = std::fs::read_to_string(&path).expect("read");
    assert!(!file.contains("plain-token-value"), "values are sealed");
    assert!(file.contains("TOKEN"), "names are listed");
    let listed = serde_json::to_string(&store.list()).expect("json");
    assert!(!listed.contains("plain-token-value"), "the summary has names only");
}

#[test]
fn skill_learning_default_is_automatic_and_writes_need_a_folder() {
    use codebot_services::skill_state as s;
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(s::load_learning_mode(&dir.path().join("none.json")).expect("default"), "automatic");
    assert!(s::set_learning_mode(&dir.path().join("missing/pref.json"), "ask").is_err(), "the TypeScript store does not create the folder");
    assert!(s::set_learning_mode(&dir.path().join("pref.json"), "sometimes").is_err());
}
