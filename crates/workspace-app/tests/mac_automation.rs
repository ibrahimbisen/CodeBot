//! Replays `tests/fixtures/mac-automation.json`, recorded from the Electron handler of `mac-automation:request` by
//! `tools/record-mac-automation.test.ts` with a fake `osascript` (never the real one), against
//! `codebot_workspace_app::mac_automation` with the same fake: the answers, the input errors and every run of the
//! program with its arguments, for macOS and the other systems.
//!
//! Unix only: the fake is a shell script.
#![cfg(unix)]

#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use codebot_app_services::ServiceError;
use codebot_workspace_app::mac_automation::MacAutomation;
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

/// The runs that the fake logged (each one's arguments), as the recorder reads them; the log is emptied.
fn calls(log: &Path) -> Vec<Vec<String>> {
    let Ok(text) = std::fs::read_to_string(log) else { return Vec::new() };
    std::fs::remove_file(log).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    let mut found = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        if let Some(count) = lines[index].strip_prefix("call ").and_then(|count| count.parse::<usize>().ok()) {
            let mut arguments = Vec::new();
            for _ in 0..count {
                let mut parts = Vec::new();
                index += 1;
                while lines[index] != "<end>" {
                    parts.push(lines[index]);
                    index += 1;
                }
                arguments.push(parts.join("\n"));
            }
            found.push(arguments);
        }
        index += 1;
    }
    found
}

#[tokio::test]
async fn the_requests_answer_as_electron() {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mac-automation.json")).unwrap();
    let fixture: Value = serde_json::from_str(&text).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (program, log) = (dir.path().join("osascript"), dir.path().join("calls.log"));
    executable::write(&program, fixture["program"].as_str().unwrap().replace("<log>", log.to_str().unwrap()));
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 15);
    for case in cases {
        let automation = MacAutomation {
            program: program.clone().into(),
            deadline: Duration::from_secs(120),
            mac: case["platform"] == "darwin",
        };
        let actual = automation.call(&case["params"]).await;
        let wanted = match case.get("answer") {
            Some(answer) => Ok(answer.clone()),
            None => {
                assert_eq!(case["error"]["name"], "Error");
                Err(ServiceError::new(case["error"]["message"].as_str().unwrap()))
            }
        };
        assert_eq!(actual, wanted, "{} {}", case["platform"], case["params"]);
        let ran: Vec<Vec<String>> = serde_json::from_value(case["calls"].clone()).unwrap();
        assert_eq!(calls(&log), ran, "the runs of {} {}", case["platform"], case["params"]);
    }
}
