//! The transcript scan (`history_scan`) against `tests/fixtures/history-scan.json`, recorded from the TS
//! `claudeHistoryReader` by `tests/ts/record-history-scan.ts`: the same transcripts, written and read in the same order.
use codebot_claude::history_scan::{HistoryRequest, ScanOptions, scan_claude_history};
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::Write;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/history-scan.json")).unwrap()
}

#[test]
fn scans_match_ts() {
    let all = fixture();
    let thread = all["thread"].as_str().unwrap();
    let scenarios = all["scenarios"].as_array().unwrap();
    assert!(scenarios.len() >= 14);
    for scenario in scenarios {
        let name = scenario["name"].as_str().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("config");
        let project = config.join("projects").join(scenario["project"].as_str().unwrap());
        std::fs::create_dir_all(&project).unwrap();
        let file = project.join(format!("{thread}.jsonl"));
        let options = ScanOptions {
            config_directory: Some(config.clone()),
            project_directory_name: None,
            index_directory: Some(folder.path().join("index")),
            tool_name: codebot_runtime::tool_catalog::claude_bridged_tool_name,
        };
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            if let Some(text) = step["write"].as_str() {
                std::fs::write(&file, text).unwrap();
            } else if let Some(text) = step["append"].as_str() {
                OpenOptions::new().append(true).open(&file).unwrap().write_all(text.as_bytes()).unwrap();
            } else if step.get("remove").is_some() {
                let _ = std::fs::remove_file(&file);
            } else {
                let read = &step["read"];
                let request = HistoryRequest {
                    thread_id: thread.to_owned(),
                    cwd: read["cwd"].as_str().map(str::to_owned),
                    items_full: read["items"] == "full",
                    resume_key: read["resumeKey"].as_str().map(str::to_owned),
                };
                let stop_after = read["stopAfter"].as_u64().map(|n| n as usize);
                let mut fragments: Vec<Value> = Vec::new();
                let mut consume = |fragment: Value| {
                    fragments.push(fragment);
                    Ok(stop_after.is_none_or(|stop| fragments.len() < stop))
                };
                let result = scan_claude_history(&request, &mut consume, &options, &|| false);
                assert_eq!(result.err(), step["error"].as_str().map(str::to_owned), "{name} step {index}");
                assert_eq!(Value::Array(fragments), step["fragments"], "{name} step {index}");
            }
        }
    }
}

#[test]
fn a_message_with_a_cut_character_does_not_hide_the_turns_before_it() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("config/projects/-work");
    std::fs::create_dir_all(&project).unwrap();
    let line = |kind: &str, uuid: &str, parent: &str, text: &str| {
        format!(
            r#"{{"type":"{kind}","uuid":"{uuid}","parentUuid":{parent},"sessionId":"s1","timestamp":"2026-12-01T00:00:00.000Z","message":{{"role":"{kind}","content":[{{"type":"text","text":"{text}"}}]}}}}"#
        )
    };
    let lines = [
        line("user", "u1", "null", "first question"),
        line("assistant", "a1", r#""u1""#, "first answer"),
        line("user", "u2", r#""a1""#, "second question"),
        line("assistant", "a2", r#""u2""#, r"second answer \ud83c"),
        line("user", "u3", r#""a2""#, "third question"),
        line("assistant", "a3", r#""u3""#, "third answer"),
    ];
    std::fs::write(project.join("s1.jsonl"), lines.join("\n") + "\n").unwrap();
    let options = ScanOptions {
        config_directory: Some(folder.path().join("config")),
        project_directory_name: None,
        index_directory: Some(folder.path().join("index")),
        tool_name: codebot_runtime::tool_catalog::claude_bridged_tool_name,
    };
    let request = HistoryRequest { thread_id: "s1".into(), cwd: Some("/work".into()), items_full: true, resume_key: None };
    let mut read = String::new();
    let mut consume = |fragment: Value| {
        read.push_str(&fragment.to_string());
        Ok(true)
    };
    scan_claude_history(&request, &mut consume, &options, &|| false).unwrap();
    for text in ["first question", "first answer", "second question", "second answer", "third question", "third answer"] {
        assert!(read.contains(text), "{text}: {read}");
    }
}
