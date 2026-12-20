//! T-SESSION: under each folder lock level, can the confined provider process read its own earlier session files and
//! the database file of the app? The test runs `/bin/cat` under the real confinement and writes the answer to
//! `.codebot-build/lock-session-files/report.json`, one row per provider and level.
#![cfg(target_os = "macos")]
use codebot_agent_host::providers::confinement::{Env, LockStrategy, ProcessConfinement, confine_spawn_target, lock_facts, lock_strategy, pi_state_paths};
use codebot_providers::process::SpawnTarget;
use serde_json::{Value, json};

fn read_under(target: SpawnTarget, file: &std::path::Path) -> Value {
    let mut command = std::process::Command::new(&target.command);
    command.args(&target.args).arg(file);
    match command.output() {
        Ok(output) => json!({ "readable": output.status.success(), "exitCode": output.status.code(), "output": String::from_utf8_lossy(&output.stdout) }),
        Err(error) => json!({ "readable": false, "error": error.to_string() }),
    }
}

#[test]
fn the_confined_process_and_its_session_files_are_measured_and_written_to_a_report() {
    let folder = tempfile::tempdir().expect("a folder");
    let state = folder.path().join("pi-agent");
    let sessions = state.join("sessions");
    let other_chat = sessions.join("other-chat");
    std::fs::create_dir_all(&other_chat).expect("a folder");
    let session_file = other_chat.join("secret.jsonl");
    std::fs::write(&session_file, "session-secret\n").expect("a file");
    let user_data = tempfile::tempdir().expect("a folder");
    let database = user_data.path().join("codebot.db");
    std::fs::write(&database, "database-secret\n").expect("a file");
    let workspace = tempfile::tempdir().expect("a folder");
    let env = vec![("PI_CODING_AGENT_DIR".to_string(), state.to_string_lossy().into_owned())];
    let mut rows = Vec::new();
    for provider in ["claude", "codex", "pi"] {
        for (level, strict) in [("strict", true), ("normal", false)] {
            let (facts, _) = lock_facts(provider, strict);
            let strategy = lock_strategy(&facts);
            if provider != "pi" || !matches!(strategy, LockStrategy::Native) {
                rows.push(json!({
                    "provider": provider, "level": level, "strategy": format!("{strategy:?}"), "run": false,
                    "sessionFileReadable": null, "databaseReadable": null,
                }));
                continue;
            }
            let confinement = ProcessConfinement {
                writable_roots: vec![workspace.path().to_string_lossy().into_owned()],
                strict,
                ..ProcessConfinement::default()
            };
            let paths = pi_state_paths(&Env(&env));
            let target = |file: &std::path::Path| {
                let plain = SpawnTarget { command: "/bin/cat".into(), args: Vec::new(), windows_verbatim: false };
                let confined = confine_spawn_target(plain, &confinement, &paths).expect("a confined command");
                read_under(confined, file)
            };
            let (session, data) = (target(&session_file), target(&database));
            rows.push(json!({
                "provider": provider, "level": level, "strategy": format!("{strategy:?}"), "run": true,
                "sessionFileReadable": session["readable"], "databaseReadable": data["readable"],
                "sessionOutput": session, "databaseOutput": data,
            }));
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(".codebot-build/lock-session-files");
    std::fs::create_dir_all(&root).expect("the report folder");
    std::fs::write(root.join("report.json"), serde_json::to_string_pretty(&json!({ "rows": rows })).expect("JSON")).expect("the report");
    let ran = rows.iter().filter(|row| row["run"] == true).count();
    assert_eq!(ran, 2, "the confined-process provider runs at both levels on this Mac: {rows:?}");
}
