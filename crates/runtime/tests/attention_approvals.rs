//! Replays `tests/fixtures/attention-approvals.json`: the approval half of the real `AttentionRegistry` (surfacing,
//! answering without asking, tool approvals, answers, local answers, granted requests, clearing, queries) with logging
//! fakes. The fake ports answer from the recorded calls in order and the whole call log, the failures, the results of
//! the queries and the answers of the waiting tool approvals must equal the TS ones.
use codebot_runtime::attention_approvals::{
    ApprovalFailure, ApprovalPorts, ApprovalRegistry, AwaitOptions, Decision, Responder, ToolAnswer,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

struct Fake {
    returns: HashMap<String, VecDeque<Value>>,
    log: Vec<Value>,
    handles: usize,
    parents: HashMap<String, Value>,
}

impl Fake {
    fn call(&mut self, kind: &str, mut fields: Value) -> Value {
        let ret = self
            .returns
            .get_mut(kind)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("unexpected call {kind}"));
        fields["k"] = json!(kind);
        fields["ret"] = ret.clone();
        self.log.push(fields);
        ret
    }
    fn note(&mut self, kind: &str, mut fields: Value) {
        fields["k"] = json!(kind);
        self.log.push(fields);
    }
}

impl ApprovalPorts for Fake {
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String> {
        self.call("agentForThread", json!({ "threadId": thread_id }))
            .as_str()
            .map(str::to_string)
    }
    fn subagent_parent(&mut self, child_thread_id: &str) -> Option<Value> {
        self.parents.get(child_thread_id).cloned()
    }
    fn public_thread_id(&mut self, agent_id: &str, thread_id: &str) -> String {
        self.call(
            "publicThreadId",
            json!({ "agentId": agent_id, "threadId": thread_id }),
        )
        .as_str()
        .unwrap()
        .to_string()
    }
    fn approval_chat_thread(&mut self, agent_id: &str, thread_id: &str) -> String {
        self.call(
            "approvalChatThread",
            json!({ "agentId": agent_id, "threadId": thread_id }),
        )
        .as_str()
        .unwrap()
        .to_string()
    }
    fn workspace_sandboxed(&mut self, agent_id: &str) -> bool {
        self.call("workspaceSandboxed", json!({ "agentId": agent_id }))
            .as_bool()
            .unwrap()
    }
    fn confined_writes_allowed(&mut self, agent_id: &str, paths: &[String]) -> bool {
        self.call(
            "confinedWritesAllowed",
            json!({ "agentId": agent_id, "paths": paths }),
        )
        .as_bool()
        .unwrap()
    }
    fn auto_approves(&mut self, agent_id: &str) -> bool {
        self.call("autoApproves", json!({ "agentId": agent_id }))
            .as_bool()
            .unwrap()
    }
    fn mark_needs_attention(&mut self, turn_id: &str) {
        self.note("markNeedsAttention", json!({ "turnId": turn_id }));
    }
    fn mark_running_for_turn(&mut self, turn_id: Option<&str>) {
        self.note("markRunningForTurn", json!({ "turnId": turn_id }));
    }
    fn emit(&mut self, event: &Value) {
        self.note("emit", json!({ "event": event }));
    }
    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>) {
        self.note(
            "emitError",
            json!({ "code": code, "error": error, "agentId": agent_id }),
        );
    }
    fn emit_runtime_snapshot(&mut self) {
        self.note("emitRuntimeSnapshot", json!({}));
    }
    fn client_respond(
        &mut self,
        client: &str,
        request_id: &Value,
        reply: &Value,
    ) -> Result<(), String> {
        match self
            .call(
                "respond",
                json!({ "client": client, "requestId": request_id, "reply": reply }),
            )
            .as_str()
        {
            Some("ok") => Ok(()),
            _ => Err("respond failed".to_string()),
        }
    }
    fn client_running(&mut self, client: &str) -> bool {
        self.call("running", json!({ "client": client }))
            .as_bool()
            .unwrap()
    }
    fn new_handle(&mut self) -> String {
        self.handles += 1;
        format!("h{}", self.handles)
    }
}

fn failure_value(failure: &ApprovalFailure) -> Value {
    json!({ "kind": failure.kind(), "message": failure.message() })
}

fn responder_of(value: &Value) -> Option<Responder> {
    if value.is_null() {
        return None;
    }
    Some(Responder {
        owner: value["owner"].as_bool().unwrap_or(false),
        phone: value.get("phone").cloned(),
    })
}

#[test]
fn attention_approvals_match_ts() {
    let path = format!(
        "{}/tests/fixtures/attention-approvals.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let (mut failures, mut thrown_count, mut decided) = (0, 0, 0);
    for (n, scenario) in all["scenarios"].as_array().unwrap().iter().enumerate() {
        let mut registry = ApprovalRegistry::new();
        let mut kinds: HashMap<String, &str> = HashMap::new();
        let mut handles_made = 0;
        for (m, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            let mut returns: HashMap<String, VecDeque<Value>> = HashMap::new();
            for entry in op["log"].as_array().unwrap() {
                if let Some(ret) = entry.get("ret") {
                    returns
                        .entry(entry["k"].as_str().unwrap().to_string())
                        .or_default()
                        .push_back(ret.clone());
                }
            }
            let mut fake = Fake {
                returns,
                log: vec![],
                handles: handles_made,
                parents: HashMap::new(),
            };
            let kind = op["kind"].as_str().unwrap();
            let input = &op["input"];
            let at = format!("scenario {n} op {m} ({kind})");
            let mut result = Value::Null;
            let mut failure = Value::Null;
            let mut thrown = Value::Null;
            let mut immediate: Vec<Decision> = Vec::new();
            let client = input["client"].as_str().unwrap_or("");
            match kind {
                "surface" => {
                    if let Err(message) = registry.surface_approval(
                        &mut fake,
                        client,
                        &input["request"],
                        input["kind"].as_str().unwrap(),
                    ) {
                        thrown = json!(message);
                    }
                }
                "legacy" => {
                    if let Err(message) =
                        registry.surface_legacy_approval(&mut fake, client, &input["request"])
                    {
                        thrown = json!(message);
                    }
                }
                "await" => {
                    let phone = input["phone"].as_bool().unwrap();
                    kinds.insert(
                        input["request"]["id"].to_string(),
                        if phone { "phone" } else { "tool" },
                    );
                    let options = if phone {
                        AwaitOptions {
                            always_ask: false,
                            owner_only: true,
                            needs_phone: true,
                        }
                    } else {
                        AwaitOptions {
                            always_ask: input["options"]["alwaysAsk"].as_bool().unwrap_or(false),
                            owner_only: input["options"]["ownerOnly"].as_bool().unwrap_or(false),
                            needs_phone: false,
                        }
                    };
                    if let ToolAnswer::Decided(decision) = registry.await_tool_answer(
                        &mut fake,
                        client,
                        &input["request"],
                        input["aborted"].as_bool().unwrap(),
                        &input["approval"],
                        options,
                    ) {
                        immediate.push(decision);
                    }
                }
                "respond" => {
                    let responder = responder_of(&input["responder"]);
                    if let Err(f) = registry.respond_to_approval(
                        &mut fake,
                        &input["requestId"],
                        input["decision"].as_str().unwrap(),
                        responder.as_ref(),
                    ) {
                        failure = failure_value(&f);
                    }
                }
                "local" => {
                    let agent = input["agentId"].as_str().unwrap();
                    result = registry.local_attention(&mut fake, agent);
                    if let Err(f) = registry.respond_to_local_approval(
                        &mut fake,
                        agent,
                        input["handle"].as_str().unwrap(),
                        input["decision"].as_str().unwrap(),
                    ) {
                        failure = failure_value(&f);
                    }
                }
                "granted" => registry.answer_granted_requests(&mut fake),
                "clear" => registry.clear_approvals(&mut fake, input["client"].as_str()),
                "queries" => {
                    let request_id = &input["requestId"];
                    let agent = input["agentId"].as_str().unwrap();
                    result = json!({
                        "agentIdForRequest": registry.agent_id_for_request(request_id),
                        "pendingApproval": registry.pending_approval(request_id),
                        "hasAttentionFor": registry.has_attention_for(agent),
                        "waitsFor": registry.waits_for(agent),
                        "hasAttentionForTurn": registry.has_attention_for_turn(input["threadId"].as_str().unwrap(), input["turnId"].as_str().unwrap()),
                        "approvalExecutionThreadId": registry.approval_execution_thread_id(request_id),
                        "runtimeAttention": registry.runtime_attention(),
                    });
                }
                other => panic!("unknown op {other}"),
            }
            handles_made = fake.handles;
            let mut answers = immediate;
            answers.extend(registry.take_decisions());
            let settled: Vec<Value> = answers
                .iter()
                .map(|d| {
                    let phone_kind = kinds.get(&d.request_id.to_string()) == Some(&"phone");
                    let value = if phone_kind {
                        let mut v = json!({ "decision": d.decision });
                        if let Some(phone) = &d.phone {
                            v["phone"] = phone.clone();
                        }
                        v
                    } else {
                        json!(d.decision)
                    };
                    json!({ "requestId": d.request_id, "kind": if phone_kind { "phone" } else { "tool" }, "value": value })
                })
                .collect();
            assert_eq!(Value::Array(fake.log.clone()), op["log"], "{at}: calls");
            assert_eq!(result, op["result"], "{at}: result");
            assert_eq!(failure, op["failure"], "{at}: failure");
            assert_eq!(thrown, op["thrown"], "{at}: thrown");
            assert_eq!(
                Value::Array(settled),
                op["settled"],
                "{at}: answers of tool approvals"
            );
            if !failure.is_null() {
                failures += 1
            }
            if !thrown.is_null() {
                thrown_count += 1
            }
            decided += op["settled"].as_array().unwrap().len();
            *seen.entry(kind.to_string()).or_default() += 1;
        }
    }
    for kind in [
        "surface", "legacy", "await", "respond", "local", "granted", "clear", "queries",
    ] {
        assert!(
            seen.get(kind).copied().unwrap_or(0) > 10,
            "{kind} covered: {seen:?}"
        );
    }
    assert!(
        failures > 10 && thrown_count > 1 && decided > 20,
        "failures {failures} thrown {thrown_count} answers {decided}"
    );
}

#[test]
fn an_approval_of_a_subagent_shows_in_the_chat_of_its_parent() {
    let many = |value: Value| VecDeque::from(vec![value; 4]);
    for (method, field, legacy) in [("item/commandExecution/requestApproval", "threadId", false), ("execCommandApproval", "conversationId", true)] {
        let mut fake = Fake {
            returns: HashMap::from([
                ("agentForThread".to_string(), VecDeque::from([Value::Null, json!("a1")])),
                ("publicThreadId".to_string(), many(json!("pub-parent"))),
                ("approvalChatThread".to_string(), many(json!("pub-parent"))),
                ("workspaceSandboxed".to_string(), many(json!(false))),
                ("autoApproves".to_string(), many(json!(false))),
                ("confinedWritesAllowed".to_string(), many(json!(false))),
                ("respond".to_string(), many(json!("ok"))),
            ]),
            log: Vec::new(),
            handles: 0,
            parents: HashMap::from([("child".to_string(), json!({ "agentId": "a1", "threadId": "parent", "turnId": "turn-parent" }))]),
        };
        let mut registry = ApprovalRegistry::new();
        let mut request = json!({ "id": 7, "method": method, "params": { "turnId": "turn-child", "command": "ls", "cwd": "/w" } });
        request["params"][field] = json!("child");
        if legacy {
            registry.surface_legacy_approval(&mut fake, "codex", &request).expect("surfaced");
        } else {
            registry.surface_approval(&mut fake, "codex", &request, "command").expect("surfaced");
        }
        assert!(!fake.log.iter().any(|call| call["k"] == "respond"), "{:?}", fake.log);
        let shown = registry.pending_approval(&json!(7)).expect("a card");
        assert_eq!((&shown["agentId"], &shown["threadId"], &shown["turnId"]), (&json!("a1"), &json!("pub-parent"), &json!("turn-parent")));
    }
}
