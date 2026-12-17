//! `account/rateLimits/read` of the Claude client (`#readUsageEffect`): the `get_usage` control of a probe query, read
//! from a fake CLI (a shell script) with a canned answer. No real CLI, sign-in or network.
#![cfg(unix)]

use async_trait::async_trait;
use codebot_claude::agent::{ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FAKE_CLI: &str = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"type":"control_request"'*)
      id=$(printf '%s' "$line" | sed 's/.*"request_id":"\([^"]*\)".*/\1/')
      case "$line" in
        *'"subtype":"get_usage"'*)
          printf '%s\n' "$line" >> "$FAKE_LOG"
          [ -n "$FAKE_HANG" ] && sleep 30
          body=$(cat "$FAKE_USAGE") ;;
        *) body='{}' ;;
      esac
      printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":%s}}\n' "$id" "$body" ;;
  esac
done
"#;

struct Host {
    env: Vec<(String, String)>,
}

#[async_trait]
impl ClaudeHost for Host {
    fn process_environment(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
    fn os_home(&self) -> PathBuf {
        PathBuf::from("/obc-test/os-home")
    }
}

struct Fake {
    dir: PathBuf,
    client: ClaudeAgentClient,
}

fn fake(name: &str, answer: &Value, hang: bool) -> Fake {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("obc-claude-usage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cli = dir.join("claude");
    std::fs::write(&cli, FAKE_CLI).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(dir.join("usage.json"), answer.to_string()).unwrap();
    let mut env = vec![
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("HOME".to_string(), dir.to_string_lossy().into_owned()),
        ("CLAUDE_CONFIG_DIR".to_string(), dir.join("config").to_string_lossy().into_owned()),
        ("FAKE_USAGE".to_string(), dir.join("usage.json").to_string_lossy().into_owned()),
        ("FAKE_LOG".to_string(), dir.join("log.jsonl").to_string_lossy().into_owned()),
    ];
    if hang {
        env.push(("FAKE_HANG".into(), "1".into()));
    }
    let cli = ClaudeCli { executable: cli.to_string_lossy().into_owned(), version: "2.1.336".into(), source: CliSource::System, ..ClaudeCli::default() };
    let (client, _events) = ClaudeAgentClient::new(std::sync::Arc::new(Host { env }), cli);
    client.start();
    Fake { dir, client }
}

fn logged(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("log.jsonl")).unwrap_or_default()
}

fn plan_usage() -> Value {
    json!({
        "session": { "total_cost_usd": 0, "total_api_duration_ms": 0, "total_duration_ms": 0, "total_lines_added": 0, "total_lines_removed": 0, "model_usage": {} },
        "subscription_type": "max",
        "rate_limits_available": true,
        "rate_limits": {
            "five_hour": { "utilization": 42.5, "resets_at": "2026-12-11T12:00:00.000000+00:00" },
            "seven_day": { "utilization": 10, "resets_at": "2026-12-15T00:00:00+00:00" },
            "seven_day_opus": { "utilization": 77, "resets_at": "2026-12-16T00:00:00Z" },
            "seven_day_sonnet": null
        }
    })
}

#[tokio::test]
async fn reads_the_five_hour_and_weekly_windows_with_the_get_usage_control() {
    let fake = fake("plain", &plan_usage(), false);
    let answer = fake.client.request("account/rateLimits/read", json!({ "model": "claude-haiku-5-5" }), Some(Duration::from_secs(20))).await.unwrap();
    assert_eq!(
        answer,
        json!({
            "rateLimits": {
                "limitId": "claude",
                "primary": { "usedPercent": 42.5, "windowDurationMins": 300, "resetsAt": 1_796_990_400 },
                "secondary": { "usedPercent": 10, "windowDurationMins": 10_080, "resetsAt": 1_797_292_800 },
            },
            "rateLimitsByLimitId": null,
        })
    );
    let log = logged(&fake.dir);
    assert!(log.contains(r#""subtype":"get_usage""#) && log.contains(r#""skip_behaviors":true"#), "{log}");
    fake.client.stop().await;
    let _ = std::fs::remove_dir_all(&fake.dir);
}

#[tokio::test]
async fn the_fable_week_is_a_group_beside_the_windows_of_all_models() {
    let wait = Some(Duration::from_secs(20));
    let mut usage = plan_usage();
    usage["rate_limits"]["model_scoped"] =
        json!([{ "display_name": "Fable", "utilization": 37, "utilization_precise": 36.6, "resets_at": "2026-12-15T00:00:00+00:00" }]);
    let plan = fake("fable", &usage, false);
    let read = plan.client.request("account/rateLimits/read", json!({ "model": "claude-haiku-5-5" }), wait).await.unwrap();
    let all = json!({
        "name": "All models",
        "models": [],
        "primary": { "usedPercent": 42.5, "windowDurationMins": 300, "resetsAt": 1_796_990_400 },
        "secondary": { "usedPercent": 10, "windowDurationMins": 10_080, "resetsAt": 1_797_292_800 },
    });
    let fable = |used: i64| {
        json!({
            "name": "Fable",
            "models": [],
            "primary": null,
            "secondary": { "usedPercent": used, "windowDurationMins": 10_080, "resetsAt": 1_797_292_800 },
        })
    };
    assert_eq!(read["groups"], json!([all, fable(37)]));
    plan.client.stop().await;
    let _ = std::fs::remove_dir_all(&plan.dir);

    let mut usage = plan_usage();
    usage["rate_limits"]["limits"] = json!([
        { "kind": "weekly_all", "percent": 10, "resets_at": "2026-12-15T00:00:00+00:00", "scope": null },
        { "kind": "weekly_scoped", "percent": 48, "resets_at": "2026-12-15T00:00:00+00:00", "scope": { "model": { "display_name": "Fable", "id": null } } }
    ]);
    let cached = fake("fable-limits", &usage, false);
    let read = cached.client.request("account/rateLimits/read", json!({}), wait).await.unwrap();
    assert_eq!(read["groups"][1], fable(48));
    cached.client.stop().await;
    let _ = std::fs::remove_dir_all(&cached.dir);

    let mut usage = plan_usage();
    usage["rate_limits"]["model_scoped"] = json!([{ "display_name": "Fable", "utilization": null, "resets_at": null }]);
    let unknown = fake("fable-null", &usage, false);
    let read = unknown.client.request("account/rateLimits/read", json!({}), wait).await.unwrap();
    assert_eq!(read.get("groups"), None);
    unknown.client.stop().await;
    let _ = std::fs::remove_dir_all(&unknown.dir);
}

#[tokio::test]
async fn an_opus_model_reads_the_opus_week_and_a_sonnet_model_falls_back_to_the_whole_week() {
    let fake = fake("family", &plan_usage(), false);
    let wait = Some(Duration::from_secs(20));
    let opus = fake.client.request("account/rateLimits/read", json!({ "model": "claude-opus-5-5" }), wait).await.unwrap();
    assert_eq!(opus["rateLimits"]["secondary"]["usedPercent"], json!(77));
    let sonnet = fake.client.request("account/rateLimits/read", json!({ "model": "claude-sonnet-5" }), wait).await.unwrap();
    assert_eq!(sonnet["rateLimits"]["secondary"]["usedPercent"], json!(10));
    let none = fake.client.request("account/rateLimits/read", json!({}), wait).await.unwrap();
    assert_eq!(none["rateLimits"]["secondary"]["usedPercent"], json!(10));
    fake.client.stop().await;
    let _ = std::fs::remove_dir_all(&fake.dir);
}

#[tokio::test]
async fn windows_with_a_percent_and_a_camel_case_reset_are_read_and_bad_windows_are_skipped() {
    let answer = json!({
        "rate_limits_available": true,
        "rate_limits": { "five_hour": { "percent": 5, "resetsAt": "2026-12-11T12:00:00Z" }, "seven_day": { "utilization": "9" } }
    });
    let fake = fake("percent", &answer, false);
    let read = fake.client.request("account/rateLimits/read", json!({}), Some(Duration::from_secs(20))).await.unwrap();
    assert_eq!(read["rateLimits"]["primary"], json!({ "usedPercent": 5, "windowDurationMins": 300, "resetsAt": 1_796_990_400 }));
    assert_eq!(read["rateLimits"]["secondary"], Value::Null);
    fake.client.stop().await;
    let _ = std::fs::remove_dir_all(&fake.dir);
}

#[tokio::test]
async fn a_plan_without_limits_answers_no_reading_and_a_missing_table_is_an_error() {
    let wait = Some(Duration::from_secs(20));
    let api = fake("api", &json!({ "rate_limits_available": false, "rate_limits": null }), false);
    let read = api.client.request("account/rateLimits/read", json!({}), wait).await.unwrap();
    assert_eq!(read, json!({ "rateLimits": null, "rateLimitsByLimitId": null }));
    api.client.stop().await;
    let _ = std::fs::remove_dir_all(&api.dir);

    let broken = fake("broken", &json!({ "rate_limits_available": true, "rate_limits": null }), false);
    let error = broken.client.request("account/rateLimits/read", json!({}), wait).await.unwrap_err();
    assert_eq!(error.to_string(), "Claude could not read the plan usage.");
    broken.client.stop().await;
    let _ = std::fs::remove_dir_all(&broken.dir);
}

#[tokio::test]
async fn a_read_that_the_cli_never_answers_times_out() {
    let fake = fake("hang", &plan_usage(), true);
    let error = fake.client.request("account/rateLimits/read", json!({}), Some(Duration::from_millis(1_500))).await.unwrap_err();
    assert!(error.to_string().contains("account/rateLimits/read"), "{error}");
    fake.client.stop().await;
    let _ = std::fs::remove_dir_all(&fake.dir);
}
