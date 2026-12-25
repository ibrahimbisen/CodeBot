//! The `slash` module against TS-recorded goldens (`tests/fixtures/slash.json`, recorded by
//! `src/main/rust-bridge/claude-slash.test.ts` with RECORD_CLAUDE_SLASH=1).
use codebot_claude::slash::*;
use serde_json::{json, Value};
use std::{fs, path::Path, time::{Duration, UNIX_EPOCH}};

fn fixture() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/slash.json");
    serde_json::from_str(&fs::read_to_string(p).expect("fixture")).expect("json")
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("serialize")
}

#[test]
fn rows_match() {
    for (i, case) in fixture()["rows"].as_array().unwrap().iter().enumerate() {
        assert_eq!(to_value(&decode_claude_slash_commands(&case["input"])), case["output"], "rows case {i}");
    }
}

#[test]
fn session_fold_matches() {
    let hosts = [HostPlugins { project: true, user: false }, HostPlugins { project: false, user: true }];
    for (si, sc) in fixture()["fold"].as_array().unwrap().iter().enumerate() {
        let mut state = ClaudeSessionCommands::default();
        let outputs = sc["outputs"].as_array().unwrap();
        for (i, step) in sc["steps"].as_array().unwrap().iter().enumerate() {
            let value = step.get("value").cloned().unwrap_or(Value::Null);
            let got = match step["op"].as_str().unwrap() {
                "init" => {
                    state.fold_initialization(&value);
                    Value::Null
                }
                "list" => {
                    state.fold_command_list(&value);
                    Value::Null
                }
                "message" => json!({"refetch": state.fold_init_message(&value)}),
                _ => {
                    let h = hosts[step["host"].as_u64().unwrap() as usize];
                    state.report(step["thread"].as_str().unwrap(), h).map_or(Value::Null, |p| json!({
                        "method": "codebot/slashCommands/updated", "params": to_value(&p)}))
                }
            };
            assert_eq!(got, outputs[i], "fold scenario {si} step {i}: {step}");
        }
    }
}

#[test]
fn custom_commands_match() {
    for (ci, case) in fixture()["custom"].as_array().unwrap().iter().enumerate() {
        let root = tempfile::tempdir().unwrap();
        for (path, content) in case["files"].as_object().unwrap() {
            let p = root.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, content.as_str().unwrap()).unwrap();
        }
        for source in ["project", "user"] {
            let got = read_claude_custom_commands(root.path(), source);
            let want = case[source].as_array().unwrap();
            let got_v = to_value(&got);
            for (i, (g, w)) in got_v.as_array().unwrap().iter().zip(want).enumerate() {
                assert_eq!(g, w, "custom case {ci} {source} row {i}");
            }
            assert_eq!(got_v.as_array().unwrap().len(), want.len(), "custom case {ci} {source} length");
        }
    }
}

#[test]
fn context_categories_match() {
    for (i, case) in fixture()["context"].as_array().unwrap().iter().enumerate() {
        let got = claude_context_categories(&case["input"]).map_or(Value::Null, Value::Array);
        assert_eq!(got, case["output"], "context case {i}: {}", case["input"]);
    }
}

#[test]
fn session_folder_matches() {
    let fx = fixture();
    let config = tempfile::tempdir().unwrap();
    let cwd = "/work/some project";
    let folder = config.path().join("projects").join(codebot_claude::sessions::sanitize_path(&codebot_claude::lock::resolve(cwd)));
    fs::create_dir_all(&folder).unwrap();
    for f in fx["sessions"]["files"].as_array().unwrap() {
        let p = folder.join(f["name"].as_str().unwrap());
        fs::write(&p, f["content"].as_str().unwrap()).unwrap();
        let t = UNIX_EPOCH + Duration::from_millis(f["mtimeMs"].as_u64().unwrap());
        fs::OpenOptions::new().write(true).open(&p).unwrap().set_modified(t).unwrap();
    }
    for (ri, run) in fx["sessions"]["runs"].as_array().unwrap().iter().enumerate() {
        let got = read_session_folder(config.path(), Path::new(run["cwd"].as_str().unwrap()), run["limit"].as_u64().unwrap() as usize);
        let want = run["output"].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "run {ri} length");
        for (g, w) in got.iter().zip(want) {
            let mut gv = to_value(g);
            assert!((gv["updatedAt"].as_f64().unwrap() - w["updatedAt"].as_f64().unwrap()).abs() < 1.0);
            gv["updatedAt"] = w["updatedAt"].clone();
            assert_eq!(&gv, w, "run {ri}");
        }
    }
}
