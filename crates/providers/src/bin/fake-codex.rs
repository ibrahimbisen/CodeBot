//! Scripted stand-in for `codex app-server --listen stdio://`. Test support only.
//! Env: FAKE_CRASH_ON=<method> (panic-style exit), FAKE_NO_INTERRUPT=1 (ignore interrupts),
//! FAKE_LOG=<path> (append every received line).
//! Prompt words: "approve" asks for command approval, "hang" never completes.
use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn send(value: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{value}").unwrap();
    out.flush().unwrap();
}

fn note(method: &str, params: Value) {
    send(json!({ "method": method, "params": params }));
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("codex-cli 0.0.0-fake");
        return;
    }
    let crash_on = std::env::var("FAKE_CRASH_ON").ok();
    let no_interrupt = std::env::var("FAKE_NO_INTERRUPT").is_ok();
    let log = std::env::var("FAKE_LOG").ok();
    let mut lines = std::io::stdin().lock().lines();
    let mut turns = 0u32;
    while let Some(Ok(line)) = lines.next() {
        if let Some(path) = &log
            && let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path)
        {
            let _ = writeln!(file, "{line}");
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let (Some(method), id) = (message["method"].as_str(), message.get("id").cloned()) else { continue };
        let params = &message["params"];
        if crash_on.as_deref() == Some(method) {
            for index in 0..std::env::var("FAKE_LAST_NOTES").ok().and_then(|count| count.parse().ok()).unwrap_or(0u32) {
                note("item/agentMessage/delta", json!({ "threadId": "thr_1", "delta": index.to_string() }));
            }
            eprintln!("2026-01-01T00:00:00Z thread 'main' panicked at fake.rs:1: boom sk-secretsecret123");
            std::process::exit(101);
        }
        let reply = |result: Value| send(json!({ "id": id, "result": result }));
        match method {
            "initialize" => reply(json!({ "userAgent": "fake-codex/0" })),
            "initialized" => {}
            "model/list" => reply(json!({
                "data": [{ "id": "gpt-5.5", "model": "gpt-5.5", "displayName": "GPT-5.5" }, { "id": "gpt-5.5-mini", "model": "gpt-5.5-mini", "displayName": "Mini" }],
                "nextCursor": null,
            })),
            "thread/start" => reply(json!({ "thread": { "id": "thr_1" } })),
            "thread/resume" => reply(json!({ "thread": { "id": params["threadId"] } })),
            "turn/start" => {
                turns += 1;
                let (thread, turn) = (params["threadId"].clone(), format!("turn_{turns}"));
                let text = params["input"][0]["text"].as_str().unwrap_or_default().to_owned();
                reply(json!({ "turn": { "id": turn, "status": "inProgress" } }));
                note("turn/started", json!({ "threadId": thread, "turn": { "id": turn } }));
                if text.contains("hang") {
                    continue;
                }
                if text.contains("approve") {
                    send(json!({
                        "id": 900, "method": "item/commandExecution/requestApproval",
                        "params": { "threadId": thread, "turnId": turn, "itemId": "cmd_1", "command": "ls" },
                    }));
                    // Wait for the client's answer.
                    while let Some(Ok(answer)) = lines.next() {
                        if serde_json::from_str::<Value>(&answer).is_ok_and(|v| v["id"] == 900) {
                            break;
                        }
                    }
                }
                note("item/agentMessage/delta", json!({ "threadId": thread, "turnId": turn, "itemId": "msg_1", "delta": "hello" }));
                note("turn/completed", json!({ "threadId": thread, "turn": { "id": turn, "status": "completed" } }));
            }
            "turn/interrupt" => {
                reply(json!({}));
                if !no_interrupt {
                    note("turn/completed", json!({ "threadId": params["threadId"], "turn": { "id": params["turnId"], "status": "interrupted" } }));
                }
            }
            "thread/turns/list" => {
                let cursor = params["cursor"].as_str();
                match cursor {
                    None => reply(json!({ "data": [{ "id": "t2", "status": "completed" }], "nextCursor": "c1" })),
                    _ => reply(json!({ "data": [{ "id": "t1", "status": "completed" }], "nextCursor": null })),
                }
            }
            "thread/items/list" => reply(json!({
                "data": [{ "turnId": params["turnId"], "item": { "type": "agentMessage", "id": "i1", "text": "x" } }],
                "nextCursor": null,
            })),
            _ if id.is_some() => reply(json!({})),
            _ => {}
        }
    }
}
