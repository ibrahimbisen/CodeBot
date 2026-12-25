use codebot_runtime::redaction::Redactor;
use codebot_runtime::thread_lifecycle::ThreadLifecycle;
use codebot_runtime::turn_lifecycle::{PortError, PortResult, TurnPorts};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Default)]
struct Ports {
    calls: Vec<(String, Vec<Value>)>,
    files: HashMap<String, String>,
    sessions: Vec<Value>,
    forked: bool,
    tasks: i64,
    codex_forks: bool,
    provider: String,
    result_during_start: Option<(ThreadLifecycle, Value)>,
}

impl Ports {
    fn requests(&self, method: &str) -> Vec<Value> {
        self.calls.iter().filter(|(name, args)| name == "client.request" && args[1] == method).map(|(_, args)| args[2].clone()).collect()
    }
    fn named(&self, name: &str) -> Vec<Vec<Value>> {
        self.calls.iter().filter(|(one, _)| one == name).map(|(_, args)| args.clone()).collect()
    }
    fn handoff(&self) -> String {
        self.files.values().cloned().collect::<Vec<_>>().join("\n")
    }
}

fn message(id: &str, author: &str, text: &str) -> Value {
    json!({ "message": { "id": id, "author": author, "text": text, "createdAt": "2026-12-24T17:00:00.000Z", "status": "completed" } })
}

impl TurnPorts for Ports {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        self.calls.push((name.into(), args.to_vec()));
        Ok(match name {
            "client.request" => match args[1].as_str().unwrap() {
                "thread/start" if self.forked => json!({ "thread": { "id": "new" }, "forked": true }),
                "thread/fork" if !self.codex_forks => return Err(PortError(json!({ "kind": "Error", "message": "no fork" }).to_string())),
                "codebot/session/detach" => json!({ "tasks": self.tasks }),
                _ => json!({ "thread": { "id": "new" } }),
            },
            "fs.readFile" => return Err(PortError(json!({ "kind": "Error", "message": "ENOENT", "code": "ENOENT" }).to_string())),
            "fs.writeFile" => {
                self.files.insert(args[0].as_str().unwrap().into(), args[1].as_str().unwrap().into());
                Value::Null
            }
            "store.database.listProviderSessions" => json!(self.sessions),
            "store.database.readAgentHistory" => {
                let first = args[2].get("before").is_none() && args[2].get("author").is_none();
                json!({ "resetMessageId": null, "messages": if first { json!([message("r1", "assistant", "OK"), message("u1", "user", "APPLE")]) } else { json!([]) } })
            }
            "conversation.openClientFor" => json!({ "$client": "c1", "provider": self.provider, "turnContext": false, "methods": ["releaseThread"] }),
            "crypto.randomUUID" => json!("uuid"),
            "store.list" => json!([]),
            "store.bindProviderSession" => {
                if let Some((mut lifecycle, result)) = self.result_during_start.take() {
                    lifecycle.call(&mut Ports::default(), &Redactor::new(), "addBackgroundResult", &result).unwrap();
                }
                Value::Null
            }
            _ => Value::Null,
        })
    }
    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
}

fn session(provider: &str) -> Value {
    json!({ "id": "s1", "threadId": "pub", "provider": provider, "externalSessionId": "old", "state": "inactive" })
}

fn start(provider: &str, ports: &mut Ports, rewind: Value) -> ThreadLifecycle {
    let mut lifecycle = ThreadLifecycle::default();
    lifecycle.set_pending_rewind("pub", Some(rewind));
    ports.provider = provider.into();
    ports.sessions = vec![session(provider)];
    let agent = json!({ "id": "a1", "name": "Ada", "provider": provider, "threadId": "pub" });
    let client = json!({ "$client": "c1", "provider": provider, "turnContext": false, "methods": [] });
    let params = json!({ "agent": agent, "client": client, "publicThreadId": "pub" });
    let external = lifecycle.call(ports, &Redactor::new(), "startProviderThread", &params);
    assert_eq!(external.unwrap(), "new");
    lifecycle
}

fn rewind(provider: &str) -> Value {
    json!({ "rewindId": "w1", "provider": provider, "source": "old", "beforeIds": ["t2"], "allowWhole": false, "lastTurnId": "t1", "helpers": true })
}

#[test]
fn claude_continues_a_copy_of_the_kept_part() {
    let mut ports = Ports { forked: true, ..Ports::default() };
    let mut lifecycle = start("claude", &mut ports, rewind("claude"));
    let requests = ports.requests("thread/start");
    assert_eq!(requests[0]["forkFrom"], json!({ "threadId": "old", "beforeIds": ["t2"], "allowWhole": false }));
    let handoff = ports.handoff();
    assert!(handoff.contains("went back to an earlier point") && handoff.contains("still run") && !handoff.contains("APPLE"), "{handoff}");
    assert_eq!(ports.named("store.database.useThreadRewind"), [vec![json!("w1")]]);
    let agent = json!({ "id": "a1", "provider": "claude" });
    let client = json!({ "$client": "c1", "provider": "claude", "turnContext": false, "methods": [] });
    lifecycle.call(&mut ports, &Redactor::new(), "startProviderThread", &json!({ "agent": agent, "client": client, "publicThreadId": "pub" })).unwrap();
    assert!(ports.requests("thread/start")[1].get("forkFrom").is_none());
}

#[test]
fn without_a_copy_the_new_session_gets_the_kept_messages() {
    let mut ports = Ports::default();
    start("claude", &mut ports, rewind("claude"));
    let handoff = ports.handoff();
    assert!(handoff.contains("went back to an earlier point") && handoff.contains("APPLE"), "{handoff}");
    let mut ports = Ports::default();
    start("grok", &mut ports, rewind("claude"));
    assert!(ports.requests("thread/start")[0].get("forkFrom").is_none());
    assert!(ports.handoff().contains("APPLE"));
}

#[test]
fn codex_forks_through_the_last_kept_turn_or_starts_again() {
    let mut ports = Ports { codex_forks: true, ..Ports::default() };
    start("codex", &mut ports, rewind("codex"));
    let forks = ports.requests("thread/fork");
    assert_eq!((forks[0]["threadId"].as_str(), forks[0]["lastTurnId"].as_str()), (Some("old"), Some("t1")));
    assert!(ports.requests("thread/start").is_empty() && !ports.handoff().contains("APPLE"));
    let mut ports = Ports::default();
    start("codex", &mut ports, rewind("codex"));
    assert_eq!(ports.requests("thread/start").len(), 1);
    assert!(ports.handoff().contains("APPLE"));
}

#[test]
fn results_of_helpers_wait_for_the_next_message() {
    let redactor = Redactor::new();
    let mut lifecycle = ThreadLifecycle::default();
    lifecycle.set_pending_rewind("pub", Some(rewind("claude")));
    let mut ports = Ports { forked: true, provider: "claude".into(), sessions: vec![session("claude")], tasks: 2, ..Ports::default() };
    let kept = lifecycle.call(&mut ports, &redactor, "leaveThreadContext", &json!({ "threadId": "pub" })).unwrap();
    assert_eq!(kept, 2);
    assert!(ports.named("conversation.unbindThread").is_empty() && !ports.named("conversation.unloadThread").is_empty());
    let agent = json!({ "id": "a1", "name": "Ada", "provider": "claude", "threadId": "pub" });
    lifecycle.call(&mut ports, &redactor, "addBackgroundResult", &json!({ "agent": agent, "threadId": "pub", "text": "SUB-42" })).unwrap();
    assert!(ports.files.is_empty());
    let client = json!({ "$client": "c1", "provider": "claude", "turnContext": false, "methods": [] });
    lifecycle.call(&mut ports, &redactor, "startProviderThread", &json!({ "agent": agent, "client": client, "publicThreadId": "pub" })).unwrap();
    assert!(ports.handoff().contains("SUB-42"));
}

#[test]
fn a_result_that_comes_while_the_new_session_starts_is_told_too() {
    let redactor = Redactor::new();
    let mut lifecycle = ThreadLifecycle::default();
    lifecycle.set_pending_rewind("pub", Some(rewind("claude")));
    let agent = json!({ "id": "a1", "name": "Ada", "provider": "claude", "threadId": "pub" });
    let result = |text: &str| json!({ "agent": agent, "threadId": "pub", "text": text });
    let mut ports = Ports { forked: true, provider: "claude".into(), sessions: vec![session("claude")], ..Ports::default() };
    lifecycle.call(&mut ports, &redactor, "addBackgroundResult", &result("EARLY-1")).unwrap();
    ports.result_during_start = Some((lifecycle.clone(), result("LATE-7")));
    let client = json!({ "$client": "c1", "provider": "claude", "turnContext": false, "methods": [] });
    lifecycle.call(&mut ports, &redactor, "startProviderThread", &json!({ "agent": agent, "client": client, "publicThreadId": "pub" })).unwrap();
    let handoff = ports.handoff();
    assert_eq!((handoff.matches("EARLY-1").count(), handoff.matches("LATE-7").count()), (1, 1), "{handoff}");
    assert_eq!(lifecycle.consume_pending_handoff("new").as_deref(), Some(handoff.as_str()));
}
