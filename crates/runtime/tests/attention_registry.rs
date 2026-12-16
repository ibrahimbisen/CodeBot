//! Replays `tests/fixtures/attention-registry.json` (recorded by `tools/record-attention-registry.ts`): the whole real
//! `AttentionRegistry` driven through its prompts, timers, browser takeovers, Vault tools, card fill approvals and
//! queries, with logging fakes. The fake ports answer from the recorded calls in order (the chat snapshots are kept by
//! the fake, like the recorder keeps them), and the whole call log (as JSON text, so key order counts), the results,
//! the failures and the answers of the waiting calls must equal the TS ones, op by op.
use codebot_runtime::attention_approvals::registry::{
    AttentionOptions, AttentionPorts, AttentionRegistry, PortError, PreparedSecret,
    PromptResponder, SurfacedUiBlock, TakeoverAnswer,
};
use codebot_runtime::attention_approvals::takeovers::SecretResponse;
use codebot_runtime::attention_approvals::vault::{CardFillStart, card_fill_approve_finish};
use codebot_runtime::attention_approvals::{ApprovalFailure, ApprovalPorts, Decision, Responder};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

type Log = Rc<RefCell<Vec<Value>>>;

struct Fake {
    returns: HashMap<String, VecDeque<Value>>,
    log: Log,
    handles: usize,
    snapshots: HashMap<String, Value>,
    seed_welcome: bool,
    sign_in_check: bool,
    /// The card fills that wait for the owner, and the answers of the card fills decided in this op.
    cards: Vec<PendingCard>,
    settled: Vec<Value>,
}

/// A log entry in the recorder's key order: `k`, the fields, then `ret`.
fn entry(kind: &str, fields: Value, ret: Option<&Value>) -> Value {
    let mut map = Map::new();
    map.insert("k".into(), json!(kind));
    if let Value::Object(fields) = fields {
        for (key, value) in fields {
            map.insert(key, value);
        }
    }
    if let Some(ret) = ret {
        map.insert("ret".into(), ret.clone());
    }
    Value::Object(map)
}

impl Fake {
    fn call(&mut self, kind: &str, fields: Value) -> Value {
        let ret = self
            .returns
            .get_mut(kind)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| panic!("unexpected call {kind} {fields}"));
        self.log.borrow_mut().push(entry(kind, fields, Some(&ret)));
        ret
    }
    fn note(&mut self, kind: &str, fields: Value) {
        self.log.borrow_mut().push(entry(kind, fields, None));
    }
    fn string(&mut self, kind: &str, fields: Value) -> Option<String> {
        self.call(kind, fields).as_str().map(str::to_string)
    }
    fn bool(&mut self, kind: &str, fields: Value) -> bool {
        self.call(kind, fields).as_bool().unwrap()
    }
    fn port<T>(
        &mut self,
        kind: &str,
        fields: Value,
        ok: impl Fn(&Value) -> T,
    ) -> Result<T, PortError> {
        let ret = self.call(kind, fields);
        match ret.get("fail") {
            Some(fail) => Err(PortError {
                message: fail["message"].as_str().unwrap().to_string(),
                plain: fail["plain"].as_bool().unwrap(),
                sources: fail.get("sources").map(|s| {
                    s.as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_string())
                        .collect()
                }),
                logins: fail.get("logins").cloned().map(Box::new),
            }),
            None => Ok(ok(&ret["ok"])),
        }
    }
}

impl ApprovalPorts for Fake {
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String> {
        self.string("agentForThread", json!({ "threadId": thread_id }))
    }
    fn public_thread_id(&mut self, agent_id: &str, thread_id: &str) -> String {
        self.string(
            "publicThreadId",
            json!({ "agentId": agent_id, "threadId": thread_id }),
        )
        .unwrap()
    }
    fn approval_chat_thread(&mut self, agent_id: &str, thread_id: &str) -> String {
        self.string(
            "approvalChatThread",
            json!({ "agentId": agent_id, "threadId": thread_id }),
        )
        .unwrap()
    }
    fn workspace_sandboxed(&mut self, agent_id: &str) -> bool {
        self.bool("workspaceSandboxed", json!({ "agentId": agent_id }))
    }
    fn confined_writes_allowed(&mut self, agent_id: &str, paths: &[String]) -> bool {
        self.bool(
            "confinedWritesAllowed",
            json!({ "agentId": agent_id, "paths": paths }),
        )
    }
    fn auto_approves(&mut self, agent_id: &str) -> bool {
        self.bool("autoApproves", json!({ "agentId": agent_id }))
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
        self.bool("running", json!({ "client": client }))
    }
    fn new_handle(&mut self) -> String {
        self.handles += 1;
        format!("h{}", self.handles)
    }
    fn tool_decided(&mut self, decision: &Decision) {
        let Some(index) = self
            .cards
            .iter()
            .rposition(|c| c.request_id == decision.request_id)
        else {
            return;
        };
        let card = self.cards.remove(index);
        self.cards.retain(|c| c.request_id != decision.request_id);
        let answer = card_fill_approve_finish(
            self,
            &decision.decision,
            &card.card_id,
            &card.page,
            &card.frames,
        );
        self.settled.push(match answer {
            Ok(value) => json!({ "call": card.label, "value": value }),
            Err(failure) => json!({ "call": card.label, "failure": failure.message }),
        });
    }
}

impl AttentionPorts for Fake {
    fn ensure_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Value {
        self.note(
            "ensureSnapshot",
            json!({ "agentId": agent_id, "threadId": thread_id }),
        );
        let seed = self.seed_welcome && agent_id == "a1" && thread_id == "pub-t1";
        self.snapshots
            .entry(format!("{agent_id}|{thread_id}"))
            .or_insert_with(|| {
                let messages = if seed {
                    json!([{ "id": "welcome-1", "turnId": "turn-1", "author": "assistant", "text": "Hi", "itemType": "agent_welcome" }])
                } else {
                    json!([])
                };
                json!({ "agentId": agent_id, "threadId": thread_id, "messages": messages })
            })
            .clone()
    }
    fn emit_conversation(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        snapshot: &Value,
        reason: Option<&str>,
        details: Option<&Value>,
    ) -> Result<(), String> {
        self.snapshots
            .insert(format!("{agent_id}|{thread_id}"), snapshot.clone());
        let ret = self.call(
            "emitConversation",
            json!({ "snapshot": snapshot, "reason": reason, "details": details }),
        );
        if ret == "ok" {
            Ok(())
        } else {
            Err("emit failed".to_string())
        }
    }
    fn messaging_thread(&mut self, thread_id: &str) -> bool {
        self.bool("messagingThread", json!({ "threadId": thread_id }))
    }
    fn messaging_request_turn(&mut self, agent_id: &str, turn_id: &str) -> bool {
        self.bool(
            "messagingRequestTurn",
            json!({ "agentId": agent_id, "turnId": turn_id }),
        )
    }
    fn runs_turn(&mut self, turn_id: &str) -> bool {
        self.bool("runsTurn", json!({ "turnId": turn_id }))
    }
    fn codex_subagent_parent(&mut self, child_thread_id: &str) -> Option<Value> {
        Some(self.call(
            "codexSubagentParent",
            json!({ "childThreadId": child_thread_id }),
        ))
        .filter(|v| !v.is_null())
    }
    fn late_answer_target(&mut self, agent_id: &str, public_thread_id: &str) -> Option<Value> {
        Some(self.call(
            "lateAnswerTarget",
            json!({ "agentId": agent_id, "publicThreadId": public_thread_id }),
        ))
        .filter(|v| !v.is_null())
    }
    fn send_late_answer(
        &mut self,
        agent_id: &str,
        target: &Value,
        text: &str,
        sender: Option<&Value>,
    ) {
        self.note(
            "sendLateAnswer",
            json!({ "agentId": agent_id, "target": target, "text": text, "sender": sender }),
        );
    }
    fn agent_name(&mut self, agent_id: &str) -> Option<String> {
        self.string("agentName", json!({ "agentId": agent_id }))
    }
    fn note_vault_change(&mut self, agent_id: &str, thread_id: &str, turn_id: &str, text: &str) {
        self.note(
            "noteVaultChange",
            json!({ "agentId": agent_id, "threadId": thread_id, "turnId": turn_id, "text": text }),
        );
    }
    fn client_user_input_note(&mut self, client: &str) -> bool {
        self.bool("userInputNote", json!({ "client": client }))
    }
    fn client_provider(&mut self, client: &str) -> String {
        self.string("provider", json!({ "client": client }))
            .unwrap()
    }
    fn redact_text(&mut self, text: &str) -> String {
        self.string("redactText", json!({ "text": text })).unwrap()
    }
    fn register_secret_value(&mut self, value: &str) {
        self.note("registerSecretValue", json!({ "value": value }));
    }
    fn two_step_key_valid(&mut self, text: &str) -> bool {
        !self
            .call("normalizeTwoStepKey", json!({ "text": text }))
            .is_null()
    }
    fn two_step_key_secret(&mut self, text: &str) -> Option<String> {
        self.string("twoStepKeySecret", json!({ "text": text }))
    }
    fn api_keys_save(
        &mut self,
        agent: &Value,
        name: &str,
        value: &str,
    ) -> Result<Value, PortError> {
        self.port(
            "apiKeysSave",
            json!({ "agent": agent, "name": name, "value": value }),
            Value::clone,
        )
    }
    fn api_keys_remove(&mut self, agent_id: &str, name: &str) -> Result<(), PortError> {
        self.port(
            "apiKeysRemove",
            json!({ "agentId": agent_id, "name": name }),
            |_| (),
        )
    }
    fn api_keys_list(&mut self, agent_id: &str) -> Result<Vec<Value>, PortError> {
        self.port("apiKeysList", json!({ "agentId": agent_id }), |v| {
            v.as_array().unwrap().clone()
        })
    }
    fn vault_ready(&mut self) -> bool {
        self.bool("vaultReady", json!({}))
    }
    fn vault_status(&mut self) -> String {
        self.string("vaultStatus", json!({})).unwrap()
    }
    fn vault_save_api_key(
        &mut self,
        api_key: &Value,
        agent: &Value,
        only: bool,
    ) -> Result<Value, PortError> {
        self.port(
            "vaultSaveApiKey",
            json!({ "apiKey": api_key, "agent": agent, "only": only }),
            Value::clone,
        )
    }
    fn vault_add_entered(&mut self, item: &Value, agent: &Value) -> Result<Value, PortError> {
        self.port(
            "vaultAddEntered",
            json!({ "item": item, "agent": agent }),
            Value::clone,
        )
    }
    fn vault_list_for_agent(&mut self, agent_id: &str) -> Result<Value, String> {
        let ret = self.call("vaultListForAgent", json!({ "agentId": agent_id }));
        match ret.get("throw") {
            Some(message) => Err(message.as_str().unwrap().to_string()),
            None => Ok(ret["ok"].clone()),
        }
    }
    fn vault_save(&mut self, change: &Value, agent: &Value) -> Result<Value, PortError> {
        self.port(
            "vaultSave",
            json!({ "change": change, "agent": agent }),
            Value::clone,
        )
    }
    fn vault_save_login(&mut self, login: &Value, agent: &Value) -> Result<Value, PortError> {
        self.port(
            "vaultSaveLogin",
            json!({ "login": login, "agent": agent }),
            Value::clone,
        )
    }
    fn vault_delete(&mut self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError> {
        self.port(
            "vaultDelete",
            json!({ "id": id, "agentId": agent_id }),
            |v| Some(v.clone()).filter(|v| !v.is_null()),
        )
    }
    fn vault_approve_card_fill(
        &mut self,
        card_id: &str,
        page: &str,
        frames: &[String],
    ) -> Result<(), PortError> {
        self.port(
            "vaultApproveCardFill",
            json!({ "cardId": card_id, "page": page, "frames": frames }),
            |_| (),
        )
    }
    fn password_vault_connected(&mut self) -> bool {
        self.bool("passwordVaultConnected", json!({}))
    }
    fn logins_for(
        &mut self,
        origin: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<Vec<Value>>, PortError> {
        self.port(
            "loginsFor",
            json!({ "origin": origin, "agentId": agent_id }),
            |v| v.as_array().cloned(),
        )
    }
    fn secret_for(
        &mut self,
        login_id: &str,
        origin: &str,
        kind: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, PortError> {
        self.port(
            "secretFor",
            json!({ "loginId": login_id, "origin": origin, "kind": kind, "agentId": agent_id }),
            |v| v.as_str().map(str::to_string),
        )
    }
    fn list_tabs(&mut self) -> Vec<Value> {
        self.call("listTabs", json!({})).as_array().unwrap().clone()
    }
    fn tool_can_use_tab(&mut self, params: &Value, tab_id: &str) -> bool {
        self.bool(
            "toolCanUseTab",
            json!({ "params": params, "tabId": tab_id }),
        )
    }
    fn begin_takeover(&mut self, tab_id: &str) -> Result<(), Option<String>> {
        let ret = self.call("beginTakeover", json!({ "tabId": tab_id }));
        match ret.get("fail") {
            Some(message) => Err(message.as_str().map(str::to_string)),
            None => Ok(()),
        }
    }
    fn end_takeover(&mut self, tab_id: &str, completed: bool) {
        self.note(
            "endTakeover",
            json!({ "tabId": tab_id, "completed": completed }),
        );
    }
    fn takeover_sign_in_arrived(&mut self, tab_id: &str) -> Option<bool> {
        if !self.sign_in_check {
            return None;
        }
        Some(self.bool("takeoverSignInArrived", json!({ "tabId": tab_id })))
    }
    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>> {
        let ret = self.call("prepareSecret", json!({ "params": params }));
        if let Some(message) = ret.get("fail") {
            return Err(message.as_str().map(str::to_string));
        }
        Ok(PreparedSecret {
            handle: ret["handle"].as_str().unwrap().to_string(),
            request: ret["request"].clone(),
            agent_scripted_origin: ret["agentScriptedOrigin"] != json!(false),
            vault_fillable: ret["vaultFillable"] == json!(true),
            with_code: ret["withCode"] == json!(true),
        })
    }
    fn secret_cancel(&mut self, handle: &str) {
        self.note("secretCancel", json!({ "secret": handle }));
    }
    fn secret_submit(
        &mut self,
        handle: &str,
        secret: &str,
        vault: bool,
        code: Option<&str>,
    ) -> Result<String, String> {
        let ret = self.call(
            "secretSubmit",
            json!({ "secret": handle, "value": secret, "vault": vault, "code": code }),
        );
        match ret.get("fail") {
            Some(reason) => Err(reason.as_str().unwrap().to_string()),
            None => Ok(ret.as_str().unwrap().to_string()),
        }
    }
    fn parse_browser_tool_call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let ret = self.call(
            "parseBrowserToolCall",
            json!({ "tool": tool, "args": args }),
        );
        match ret.get("throw") {
            Some(message) => Err(message.as_str().unwrap().to_string()),
            None => Ok(ret["ok"].clone()),
        }
    }
    fn repair_browser_tool_input(&mut self, tool: &str, args: &Value) -> Value {
        self.call(
            "repairBrowserToolInput",
            json!({ "tool": tool, "args": args }),
        )
    }
}

/// The failure fields of an op: `failure` for a failed Effect, `thrown` for a defect.
fn failed(failure: ApprovalFailure, out: &mut (Value, Value)) {
    match failure {
        ApprovalFailure::Defect(message) => out.1 = json!(message),
        other => out.0 = json!({ "kind": other.kind(), "message": other.message() }),
    }
}

fn responder_of(value: &Value) -> Option<PromptResponder> {
    if value.is_null() {
        return None;
    }
    Some(PromptResponder {
        sender: value.get("sender").cloned(),
        privileged: value["privileged"].as_bool().unwrap(),
        automatic: false,
    })
}

fn opt_str(value: &Value) -> Option<&str> {
    value.as_str()
}

struct PendingCard {
    label: String,
    request_id: Value,
    card_id: String,
    page: String,
    frames: Vec<String>,
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn attention_registry_matches_ts() {
    let path = format!(
        "{}/tests/fixtures/attention-registry.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let start = all["start"].as_f64().unwrap();
    let (mut ops_done, mut settled_count) = (0usize, 0usize);
    for (n, scenario) in all["scenarios"].as_array().unwrap().iter().enumerate() {
        let options = &scenario["options"];
        let mut registry = AttentionRegistry::new(AttentionOptions {
            user_answer_limit_ms: options["userAnswerLimitMs"].as_f64().unwrap_or(600_000.0),
            has_api_keys: options["hasApiKeys"] == json!(true),
            has_vault_items: options["hasVaultItems"] == json!(true),
            has_password_vault: options["hasPasswordVault"] == json!(true),
            can_prepare_secret: options["canPrepareSecret"] == json!(true),
        });
        registry.set_now(start);
        let log: Log = Rc::new(RefCell::new(Vec::new()));
        let mut fake = Fake {
            returns: HashMap::new(),
            log: log.clone(),
            handles: 0,
            snapshots: HashMap::new(),
            seed_welcome: options["seedWelcome"] == json!(true),
            sign_in_check: options["hasSignInCheck"] == json!(true),
            cards: Vec::new(),
            settled: Vec::new(),
        };
        let mut calls: HashMap<u64, String> = HashMap::new();
        let mut labels: HashMap<String, u64> = HashMap::new();
        for (m, op) in scenario["ops"].as_array().unwrap().iter().enumerate() {
            fake.returns.clear();
            for e in op["log"].as_array().unwrap() {
                if let Some(ret) = e.get("ret") {
                    fake.returns
                        .entry(e["k"].as_str().unwrap().to_string())
                        .or_default()
                        .push_back(ret.clone());
                }
            }
            log.borrow_mut().clear();
            let kind = op["kind"].as_str().unwrap();
            let input = &op["input"];
            let at = format!("scenario {n} op {m} ({kind})");
            let mut result = Value::Null;
            let mut out = (Value::Null, Value::Null);
            let mut settled: Vec<Value> = Vec::new();
            let client = input["client"].as_str().unwrap_or("");
            let surfaced = |r: Result<(), String>, out: &mut (Value, Value)| {
                if let Err(message) = r {
                    out.1 = json!(message);
                }
            };
            match kind {
                "dynamic" => surfaced(
                    registry.surface_dynamic_prompt(&mut fake, client, &input["request"]),
                    &mut out,
                ),
                "prompt" => surfaced(
                    registry.surface_prompt(&mut fake, client, &input["request"]),
                    &mut out,
                ),
                "mcp" => surfaced(
                    registry.surface_mcp_elicitation(&mut fake, client, &input["request"]),
                    &mut out,
                ),
                "uiblock" => {
                    let b = &input["block"];
                    let block = SurfacedUiBlock {
                        block_id: b["blockId"].as_str().unwrap().to_string(),
                        spec: b["spec"].clone(),
                        api_key: b.get("apiKey").map(|k| {
                            (
                                k["name"].as_str().unwrap().to_string(),
                                k.get("vault") == Some(&json!(true)),
                            )
                        }),
                        vault_kind: b
                            .get("vault")
                            .map(|v| v["kind"].as_str().unwrap().to_string()),
                        location: b.get("location") == Some(&json!(true)),
                    };
                    let auto = &input["autoAnswer"];
                    let auto = (!auto.is_null()).then(|| {
                        (
                            auto["actionId"].as_str().unwrap(),
                            auto["afterMs"].as_f64().unwrap(),
                        )
                    });
                    surfaced(
                        registry.surface_ui_block(
                            &mut fake,
                            client,
                            &input["request"],
                            block,
                            auto,
                        ),
                        &mut out,
                    );
                }
                "answer" => {
                    let responder = responder_of(&input["responder"]);
                    if let Err(failure) = registry.respond_to_prompt(
                        &mut fake,
                        &input["requestId"],
                        &input["answers"],
                        responder.as_ref(),
                    ) {
                        failed(failure, &mut out);
                    }
                }
                "local" => {
                    let agent = input["agentId"].as_str().unwrap();
                    result = registry.local_attention(&mut fake, agent);
                    let request = json!({ "kind": "prompt", "requestId": input["handle"], "answers": input["answers"] });
                    if let Err(failure) =
                        registry.respond_to_local_attention(&mut fake, agent, &request)
                    {
                        failed(failure, &mut out);
                    }
                }
                "granted" => registry.answer_granted_requests(&mut fake),
                "clearTurn" => registry.clear_for_turn(
                    &mut fake,
                    input["threadId"].as_str().unwrap(),
                    input["turnId"].as_str().unwrap(),
                    input["completed"].as_bool().unwrap(),
                ),
                "release" => registry.release_for_user_message(
                    &mut fake,
                    input["agentId"].as_str().unwrap(),
                    input["threadId"].as_str().unwrap(),
                    input["turnId"].as_str().unwrap(),
                ),
                "closeDetached" => registry.close_detached_for_user_message(
                    &mut fake,
                    input["agentId"].as_str().unwrap(),
                    input["threadId"].as_str().unwrap(),
                ),
                "expireDetached" => registry.expire_detached(
                    &mut fake,
                    opt_str(&input["agentId"]),
                    opt_str(&input["threadId"]),
                ),
                "clearPrompts" => registry.clear_prompts(&mut fake, opt_str(&input["client"])),
                "cancel" => registry.cancel_request(
                    &mut fake,
                    client,
                    &input["requestId"],
                    input["stopped"].as_bool().unwrap(),
                ),
                "detachOf" => {
                    registry.detach_prompts_of(&mut fake, input["provider"].as_str().unwrap())
                }
                "advance" => registry.advance_to(&mut fake, op["now"].as_f64().unwrap()),
                "queries" => {
                    let agent = input["agentId"].as_str().unwrap();
                    let thread = input["threadId"].as_str().unwrap();
                    let turn = input["turnId"].as_str().unwrap();
                    result = json!({
                        "agentIdForRequest": registry.agent_id_for_request(&input["requestId"]),
                        "hasAttentionFor": registry.has_attention_for(agent),
                        "waitsFor": registry.waits_for(agent),
                        "hasAttentionForTurn": registry.has_attention_for_turn(thread, turn),
                        "blocks": registry.browser_takeover_blocks(agent, thread, opt_str(&input["tabId"])),
                        "pendingPrompts": registry.pending_prompts(),
                        "runtimeAttention": registry.runtime_attention(),
                        "localAttention": registry.local_attention(&mut fake, agent),
                    });
                }
                "approval" => surfaced(
                    registry.surface_approval(&mut fake, client, &input["request"], "command"),
                    &mut out,
                ),
                "respondApproval" => {
                    let responder = (!input["responder"].is_null()).then(|| Responder {
                        owner: input["responder"]["owner"].as_bool().unwrap(),
                        phone: None,
                    });
                    if let Err(failure) = registry.respond_to_approval(
                        &mut fake,
                        &input["requestId"],
                        input["decision"].as_str().unwrap(),
                        responder.as_ref(),
                    ) {
                        failed(failure, &mut out);
                    }
                }
                "takeover" => {
                    let label = input["call"].as_str().unwrap().to_string();
                    match registry.surface_browser_takeover(&mut fake, client, &input["request"]) {
                        TakeoverAnswer::Done(value) => {
                            settled.push(json!({ "call": label, "value": value }))
                        }
                        TakeoverAnswer::Waiting(id) => {
                            calls.insert(id, label.clone());
                            labels.insert(label, id);
                        }
                    }
                }
                "takeoverAnswer" => {
                    if let Err(failure) = registry.respond_to_browser_takeover(
                        &mut fake,
                        &input["requestId"],
                        input["decision"].as_str().unwrap(),
                        input["fromMember"].as_bool().unwrap(),
                    ) {
                        failed(failure, &mut out);
                    }
                }
                "secretAnswer" => {
                    let decision = input["decision"].as_str().unwrap().to_string();
                    let response = SecretResponse {
                        request_id: input["requestId"].clone(),
                        agent_id: input["agentId"].as_str().unwrap().to_string(),
                        secret: if decision == "submit" {
                            input["secret"].as_str().unwrap().to_string()
                        } else {
                            String::new()
                        },
                        decision,
                        save_to_vault: input["saveToVault"].as_bool().unwrap(),
                    };
                    if let Err(failure) = registry.respond_to_browser_secret(
                        &mut fake,
                        &response,
                        opt_str(&input["vaultCode"]),
                    ) {
                        failed(failure, &mut out);
                    }
                }
                "clearTakeovers" => {
                    registry.clear_browser_takeovers(&mut fake, opt_str(&input["client"]))
                }
                "missingTabs" => {
                    let tabs = input["tabs"].as_array().unwrap().clone();
                    registry.cancel_takeovers_for_missing_tabs(&mut fake, &tabs);
                }
                "interrupt" => {
                    if let Some(label) = input["call"].as_str() {
                        let id = labels[label];
                        registry.interrupt_takeover_call(&mut fake, id);
                        settled.push(json!({ "call": label, "interrupted": true }));
                    }
                }
                "listVault" => match registry.list_vault_items(&mut fake, &input["params"]) {
                    Ok(value) => result = value,
                    Err(failure) => failed(failure, &mut out),
                },
                "saveVault" => {
                    let person = input["person"].as_array().unwrap().clone();
                    let mut asked = 0;
                    let person_log = log.clone();
                    let mut requested = || {
                        let ret = person.get(asked).and_then(Value::as_bool).unwrap_or(false);
                        asked += 1;
                        person_log.borrow_mut().push(entry(
                            "requestedByPerson",
                            json!({}),
                            Some(&json!(ret)),
                        ));
                        ret
                    };
                    match registry.save_vault_item(&mut fake, &input["params"], &mut requested) {
                        Ok(value) => result = value,
                        Err(failure) => failed(failure, &mut out),
                    }
                }
                "requestVault" => {
                    match registry.request_vault_item(
                        &mut fake,
                        client,
                        &input["request"],
                        &input["params"],
                    ) {
                        Ok(value) => result = value.unwrap_or(Value::Null),
                        Err(failure) => failed(failure, &mut out),
                    }
                }
                "deleteVault" => match registry.delete_vault_item_approved(&mut fake, &input["params"]) {
                    Ok(value) => result = value,
                    Err(failure) => failed(failure, &mut out),
                },
                "listLogins" => match registry.list_vault_logins(&mut fake, &input["params"]) {
                    Ok(value) => result = value,
                    Err(failure) => failed(failure, &mut out),
                },
                "cardFill" => {
                    let label = input["call"].as_str().unwrap().to_string();
                    let card_id = input["cardId"].as_str().unwrap().to_string();
                    let page = input["page"].as_str().unwrap().to_string();
                    let frames = strings(&input["frames"]);
                    let start = registry.card_fill_approve_start(
                        &mut fake,
                        client,
                        &input["request"],
                        input["aborted"].as_bool().unwrap(),
                        &input["params"],
                        &card_id,
                        &page,
                        &frames,
                    );
                    match start {
                        Ok(CardFillStart::NoVault) => result = json!("none"),
                        Ok(CardFillStart::Refused) => {
                            settled.push(json!({ "call": label, "value": false }))
                        }
                        Ok(CardFillStart::Decided(decision)) => {
                            settled.push(
                                match card_fill_approve_finish(
                                    &mut fake, &decision, &card_id, &page, &frames,
                                ) {
                                    Ok(value) => json!({ "call": label, "value": value }),
                                    Err(failure) => {
                                        json!({ "call": label, "failure": failure.message })
                                    }
                                },
                            );
                        }
                        Ok(CardFillStart::Waiting) => fake.cards.push(PendingCard {
                            label,
                            request_id: input["request"]["id"].clone(),
                            card_id,
                            page,
                            frames,
                        }),
                        Err(ApprovalFailure::Defect(message)) => {
                            settled.push(json!({ "call": label, "defect": message }))
                        }
                        Err(failure) => {
                            settled.push(json!({ "call": label, "failure": failure.message() }))
                        }
                    }
                }
                other => panic!("{at}: unknown op {other}"),
            }
            for (id, value) in registry.take_takeover_results() {
                settled.push(json!({ "call": calls[&id], "value": value }));
            }
            registry.take_decisions();
            settled.append(&mut fake.settled);
            let got_log = serde_json::to_string(&*log.borrow()).unwrap();
            let want_log = serde_json::to_string(&op["log"]).unwrap();
            if got_log != want_log {
                let got: Vec<Value> = log.borrow().clone();
                let want = op["log"].as_array().unwrap();
                // As JSON text: key order counts.
                #[allow(clippy::cmp_owned)]
                let first = got
                    .iter()
                    .zip(want.iter())
                    .position(|(a, b)| a.to_string() != b.to_string())
                    .unwrap_or(got.len().min(want.len()));
                panic!(
                    "{at}: log differs at entry {first}\n got: {}\nwant: {}\ninput: {input}",
                    got.get(first).map_or("<end>".into(), Value::to_string),
                    want.get(first).map_or("<end>".into(), Value::to_string),
                );
            }
            assert_eq!(
                serde_json::to_string(&result).unwrap(),
                serde_json::to_string(&op["result"]).unwrap(),
                "{at}: result"
            );
            assert_eq!(out.0, op["failure"], "{at}: failure");
            assert_eq!(out.1, op["thrown"], "{at}: thrown");
            let sort = |list: &mut Vec<Value>| {
                list.sort_by_key(|v| v["call"].as_str().unwrap_or("").to_string())
            };
            let mut want_settled = op["settled"].as_array().unwrap().clone();
            sort(&mut settled);
            sort(&mut want_settled);
            assert_eq!(
                serde_json::to_string(&settled).unwrap(),
                serde_json::to_string(&want_settled).unwrap(),
                "{at}: settled"
            );
            settled_count += settled.len();
            ops_done += 1;
        }
    }
    assert!(
        ops_done > 4000 && settled_count > 300,
        "{ops_done} ops, {settled_count} settled"
    );
}
