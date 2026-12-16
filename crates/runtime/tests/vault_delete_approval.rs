//! An agent's Vault delete always needs the owner's approval: no delete before an `accept`, a "no" or a cancel deletes
//! nothing, and an agent that approves on its own (`auto_approves` is true) is asked anyway. The fakes are those of
//! `browser_card_fill.rs`; the Vault port logs each `vaultDelete`.
#![allow(dead_code)]

use codebot_runtime::attention_approvals::registry::{
    AttentionOptions, AttentionPorts, AttentionRegistry, PortError, PreparedSecret,
};
use codebot_runtime::attention_approvals::{ApprovalPorts, Decision};
use codebot_runtime::tools::net::browser::attention::{AttentionCell, CardFills, RegistryAttention};
use codebot_runtime::tools::net::browser::router::BrowserAttention;
use codebot_runtime::tools::net::browser::schema::{
    parse_browser_tool_call_json, repair_browser_tool_input_json,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Everything the fakes share: the log, the Vault, the client, the page.
struct World {
    log: Mutex<Vec<Value>>,
    page: String,
    frames: Vec<String>,
    approved: Mutex<Vec<Value>>,
    approve_fails: bool,
    write_fails: bool,
    running: Mutex<bool>,
    done: Mutex<bool>,
    fill_done: CancellationToken,
    crash: CancellationToken,
}

impl World {
    fn note(&self, name: &str, value: Option<Value>) {
        lock(&self.log).push(match value {
            Some(value) => json!([name, value]),
            None => json!([name]),
        });
    }

    /// A remembered fill approval covers a fill of the same card on the same page whose frames it all has.
    fn covers(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        lock(&self.approved).iter().any(|a| {
            a["cardId"] == json!(card_id)
                && a["page"] == json!(page)
                && frames.iter().all(|f| {
                    a["frames"]
                        .as_array()
                        .is_some_and(|known| known.contains(&json!(f)))
                })
        })
    }
}

fn card() -> Value {
    json!({ "id": "card-1", "label": "", "last4": "4242" })
}

/// The registry's ports, logging as the TS fakes do (`logged`: `{ args, ret }`), with the held card fills.
struct Ports {
    world: Arc<World>,
    fills: CardFills,
}

impl Ports {
    fn logged(&self, name: &str, args: Value, ret: Value) -> Value {
        self.world
            .note(name, Some(json!({ "args": args, "ret": ret.clone() })));
        ret
    }
}

impl ApprovalPorts for Ports {
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String> {
        let ret = if thread_id == "thread-1" {
            json!("agent-1")
        } else {
            Value::Null
        };
        self.logged("agentForThread", json!([thread_id]), ret)
            .as_str()
            .map(str::to_string)
    }
    fn public_thread_id(&mut self, agent_id: &str, thread_id: &str) -> String {
        let ret = json!(format!("pub-{thread_id}"));
        self.logged("publicThreadId", json!([agent_id, thread_id]), ret)
            .as_str()
            .unwrap_or_default()
            .to_string()
    }
    fn approval_chat_thread(&mut self, agent_id: &str, thread_id: &str) -> String {
        self.world.note(
            "approvalChatThread",
            Some(json!({ "agentId": agent_id, "threadId": thread_id })),
        );
        format!("chat-{thread_id}")
    }
    fn workspace_sandboxed(&mut self, agent_id: &str) -> bool {
        self.logged("workspaceSandboxed", json!([agent_id]), json!(false))
            .as_bool()
            .unwrap_or_default()
    }
    fn confined_writes_allowed(&mut self, agent_id: &str, paths: &[String]) -> bool {
        self.logged(
            "confinedWritesAllowed",
            json!([agent_id, paths]),
            json!(false),
        )
        .as_bool()
        .unwrap_or_default()
    }
    fn auto_approves(&mut self, agent_id: &str) -> bool {
        self.world.note("autoApproves", Some(json!(agent_id)));
        // Every agent approves its own actions: a Vault delete must still ask.
        true
    }
    fn mark_needs_attention(&mut self, turn_id: &str) {
        self.world.note("markNeedsAttention", Some(json!(turn_id)));
    }
    fn mark_running_for_turn(&mut self, turn_id: Option<&str>) {
        self.world.note("markRunningForTurn", Some(json!(turn_id)));
    }
    fn emit(&mut self, event: &Value) {
        self.fills.emitted(event);
        self.world.note("emit", Some(event.clone()));
    }
    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>) {
        self.world.note(
            "emitError",
            Some(json!({ "code": code, "error": error, "agentId": agent_id })),
        );
    }
    fn emit_runtime_snapshot(&mut self) {
        self.world.note("emitRuntimeSnapshot", None);
    }
    fn client_respond(
        &mut self,
        client: &str,
        request_id: &Value,
        reply: &Value,
    ) -> Result<(), String> {
        match client {
            "client-2" => self.world.note(
                "client2.respond",
                Some(json!({ "id": request_id, "result": reply })),
            ),
            _ => self.world.note("reply", Some(reply.clone())),
        }
        Ok(())
    }
    fn client_running(&mut self, client: &str) -> bool {
        client != "client-1" || *lock(&self.world.running)
    }
    fn new_handle(&mut self) -> String {
        "handle-1".into()
    }
    fn tool_decided(&mut self, decision: &Decision) {
        self.fills.decided(decision);
    }
}

impl AttentionPorts for Ports {
    fn ensure_snapshot(&mut self, agent_id: &str, thread_id: &str) -> Value {
        let ret = json!({ "agentId": agent_id, "threadId": thread_id, "messages": [] });
        self.logged("ensureSnapshot", json!([agent_id, thread_id]), ret)
    }
    fn emit_conversation(
        &mut self,
        agent_id: &str,
        thread_id: &str,
        snapshot: &Value,
        reason: Option<&str>,
        details: Option<&Value>,
    ) -> Result<(), String> {
        self.logged(
            "emitConversation",
            json!([agent_id, thread_id, snapshot, reason, details]),
            Value::Null,
        );
        Ok(())
    }
    fn messaging_thread(&mut self, thread_id: &str) -> bool {
        self.logged("messagingThread", json!([thread_id]), json!(false))
            .as_bool()
            .unwrap_or_default()
    }
    fn messaging_request_turn(&mut self, agent_id: &str, turn_id: &str) -> bool {
        self.logged(
            "messagingRequestTurn",
            json!([agent_id, turn_id]),
            json!(false),
        )
        .as_bool()
        .unwrap_or_default()
    }
    fn runs_turn(&mut self, turn_id: &str) -> bool {
        self.logged("runsTurn", json!([turn_id]), json!(false))
            .as_bool()
            .unwrap_or_default()
    }
    fn codex_subagent_parent(&mut self, child_thread_id: &str) -> Option<Value> {
        self.logged("codexSubagentParent", json!([child_thread_id]), Value::Null);
        None
    }
    fn late_answer_target(&mut self, agent_id: &str, public_thread_id: &str) -> Option<Value> {
        self.logged(
            "lateAnswerTarget",
            json!([agent_id, public_thread_id]),
            Value::Null,
        );
        None
    }
    fn send_late_answer(
        &mut self,
        agent_id: &str,
        target: &Value,
        text: &str,
        sender: Option<&Value>,
    ) {
        self.logged(
            "sendLateAnswer",
            json!([agent_id, target, text, sender]),
            Value::Null,
        );
    }
    fn agent_name(&mut self, agent_id: &str) -> Option<String> {
        self.logged("agentName", json!([agent_id]), json!("Ada"))
            .as_str()
            .map(str::to_string)
    }
    fn note_vault_change(&mut self, agent_id: &str, thread_id: &str, turn_id: &str, text: &str) {
        self.logged(
            "noteVaultChange",
            json!([agent_id, thread_id, turn_id, text]),
            Value::Null,
        );
    }
    fn client_user_input_note(&mut self, _client: &str) -> bool {
        false
    }
    fn client_provider(&mut self, _client: &str) -> String {
        "codex".into()
    }
    fn redact_text(&mut self, text: &str) -> String {
        text.to_string()
    }
    fn register_secret_value(&mut self, _value: &str) {}
    fn two_step_key_valid(&mut self, _text: &str) -> bool {
        false
    }
    fn two_step_key_secret(&mut self, _text: &str) -> Option<String> {
        None
    }
    fn api_keys_save(
        &mut self,
        _agent: &Value,
        _name: &str,
        _value: &str,
    ) -> Result<Value, PortError> {
        unreachable!("the TS registry has no apiKeys")
    }
    fn api_keys_remove(&mut self, _agent_id: &str, _name: &str) -> Result<(), PortError> {
        unreachable!("the TS registry has no apiKeys")
    }
    fn api_keys_list(&mut self, _agent_id: &str) -> Result<Vec<Value>, PortError> {
        unreachable!("the TS registry has no apiKeys")
    }
    fn vault_ready(&mut self) -> bool {
        self.world.note("vaultReady", None);
        true
    }
    fn vault_status(&mut self) -> String {
        self.world.note("vaultStatus", None);
        "ready".into()
    }
    fn vault_save_api_key(
        &mut self,
        _api_key: &Value,
        _agent: &Value,
        _only: bool,
    ) -> Result<Value, PortError> {
        unreachable!("vault_save_api_key")
    }
    fn vault_add_entered(&mut self, _item: &Value, _agent: &Value) -> Result<Value, PortError> {
        unreachable!("vault_add_entered")
    }
    fn vault_list_for_agent(&mut self, agent_id: &str) -> Result<Value, String> {
        self.world.note("vaultListForAgent", Some(json!(agent_id)));
        Ok(json!({
            "logins": [{ "id": "login-1", "website": "https://bank.example", "username": "ann@example.com", "hasTwoStepKey": true }],
            "cards": [card()],
            "contacts": [],
        }))
    }
    fn vault_save(&mut self, _change: &Value, _agent: &Value) -> Result<Value, PortError> {
        unreachable!("vault_save")
    }
    fn vault_save_login(&mut self, _login: &Value, _agent: &Value) -> Result<Value, PortError> {
        unreachable!("vault_save_login")
    }
    fn vault_delete(&mut self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError> {
        self.world.note("vaultDelete", Some(json!([id, agent_id])));
        Ok(Some(json!({ "id": id, "kind": "login", "name": "bank.example" })))
    }
    fn vault_approve_card_fill(
        &mut self,
        _card_id: &str,
        _page: &str,
        _frames: &[String],
    ) -> Result<(), PortError> {
        unreachable!("card fills write through VaultCards::approve_card_fill")
    }
    fn password_vault_connected(&mut self) -> bool {
        false
    }
    fn logins_for(
        &mut self,
        _origin: &str,
        _agent_id: Option<&str>,
    ) -> Result<Option<Vec<Value>>, PortError> {
        unreachable!("the TS registry has no passwordVault")
    }
    fn secret_for(
        &mut self,
        _l: &str,
        _o: &str,
        _k: &str,
        _a: Option<&str>,
    ) -> Result<Option<String>, PortError> {
        unreachable!("the TS registry has no passwordVault")
    }
    fn list_tabs(&mut self) -> Vec<Value> {
        self.logged("listTabs", json!([]), json!([]));
        Vec::new()
    }
    fn tool_can_use_tab(&mut self, params: &Value, tab_id: &str) -> bool {
        self.logged("toolCanUseTab", json!([params, tab_id]), json!(true))
            .as_bool()
            .unwrap_or_default()
    }
    fn begin_takeover(&mut self, tab_id: &str) -> Result<(), Option<String>> {
        self.world.note("beginTakeover", Some(json!(tab_id)));
        Ok(())
    }
    fn end_takeover(&mut self, tab_id: &str, completed: bool) {
        self.logged("endTakeover", json!([tab_id, completed]), Value::Null);
    }
    fn takeover_sign_in_arrived(&mut self, _tab_id: &str) -> Option<bool> {
        None
    }
    fn prepare_secret(&mut self, _params: &Value) -> Result<PreparedSecret, Option<String>> {
        unreachable!("the TS host has no prepareSecret")
    }
    fn secret_cancel(&mut self, _handle: &str) {
        unreachable!("secret_cancel")
    }
    fn secret_submit(
        &mut self,
        _h: &str,
        _s: &str,
        _v: bool,
        _c: Option<&str>,
    ) -> Result<String, String> {
        unreachable!("secret_submit")
    }
    fn parse_browser_tool_call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        parse_browser_tool_call_json(tool, args)
    }
    fn repair_browser_tool_input(&mut self, tool: &str, args: &Value) -> Value {
        repair_browser_tool_input_json(tool, args)
    }
}

/// The wiring's cell: the registry and its ports behind one lock.
struct Cell(Mutex<(AttentionRegistry, Ports)>);

impl AttentionCell for Cell {
    fn with_registry(&self, f: &mut dyn FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts)) {
        let mut guard = lock(&self.0);
        let (registry, ports) = &mut *guard;
        f(registry, ports);
    }
}

impl Cell {
    fn with<R>(&self, f: impl FnOnce(&mut AttentionRegistry, &mut Ports) -> R) -> R {
        let mut guard = lock(&self.0);
        let (registry, ports) = &mut *guard;
        f(registry, ports)
    }
}

/// `vaultItems.cardSecret`, `cardFillApproved` and `approveCardFill`.

struct Setup {
    world: Arc<World>,
    cell: Arc<Cell>,
    attention: Arc<RegistryAttention>,
}

fn setup() -> Setup {
    let world = Arc::new(World {
        log: Mutex::new(Vec::new()),
        page: "https://shop.example".into(),
        frames: Vec::new(),
        approved: Mutex::new(Vec::new()),
        approve_fails: false,
        write_fails: false,
        running: Mutex::new(true),
        done: Mutex::new(false),
        fill_done: CancellationToken::new(),
        crash: CancellationToken::new(),
    });
    let fills = CardFills::default();
    let registry = AttentionRegistry::new(AttentionOptions { has_vault_items: true, ..AttentionOptions::default() });
    let cell = Arc::new(Cell(Mutex::new((registry, Ports { world: world.clone(), fills: fills.clone() }))));
    let attention = Arc::new(RegistryAttention::new(cell.clone(), None, fills));
    Setup { world, cell, attention }
}

fn request() -> Value {
    json!({ "id": 7, "method": "item/tool/call", "params": params("login-1") })
}

fn params(id: &str) -> Value {
    json!({
        "namespace": "codebot_browser",
        "tool": "delete_vault_item",
        "threadId": "thread-1",
        "turnId": "turn-1",
        "ownerAgentId": "agent-1",
        "arguments": { "id": id },
    })
}

fn deletes(world: &World) -> usize {
    lock(&world.log).iter().filter(|entry| entry[0] == json!("vaultDelete")).count()
}

fn text_of(result: &Value) -> String {
    result["contentItems"][0]["text"].as_str().unwrap_or_default().to_string()
}

/// Runs the delete call and waits until it asks the owner (a held approval).
async fn start(setup: &Setup, id: &str) -> tokio::task::JoinHandle<Value> {
    let attention = setup.attention.clone();
    let (request, params) = (request(), params(id));
    let call = tokio::spawn(async move {
        let cancel = CancellationToken::new();
        attention.delete_vault_item("client-1", &request, &cancel, &params).await.expect("a result")
    });
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        if call.is_finished() || setup.cell.with(|registry, _| registry.pending_approval(&json!(7)).is_some()) {
            break;
        }
    }
    call
}

fn answer(setup: &Setup, decision: &str) {
    setup.cell.with(|registry, ports| {
        registry.respond_to_approval(ports, &json!(7), decision, None).expect("the approval is held");
    });
}

#[tokio::test]
async fn a_delete_waits_and_deletes_nothing_without_an_answer() {
    let setup = start_setup();
    let call = start(&setup, "login-1").await;
    assert!(!call.is_finished(), "the call waits for the owner");
    assert_eq!(deletes(&setup.world), 0);
    let held = setup.cell.with(|registry, _| registry.pending_approval(&json!(7))).expect("a card");
    let reason = held["reason"].as_str().unwrap_or_default().to_string();
    assert!(reason.contains("login") && reason.contains("ann@example.com") && reason.contains("bank.example"), "{reason}");
    // A timeout (or any cancel) is no approval.
    setup.cell.with(|registry, ports| registry.clear_approvals(ports, None));
    let result = call.await.expect("joined");
    assert_eq!(deletes(&setup.world), 0);
    assert_eq!(result["success"], json!(false));
    assert!(text_of(&result).contains("nothing was deleted"));
}

#[tokio::test]
async fn approve_deletes() {
    let setup = start_setup();
    let call = start(&setup, "login-1").await;
    assert_eq!(deletes(&setup.world), 0);
    answer(&setup, "accept");
    let result = call.await.expect("joined");
    assert_eq!(deletes(&setup.world), 1);
    assert_eq!(result["success"], json!(true));
    assert!(text_of(&result).contains("deleted"));
}

#[tokio::test]
async fn deny_deletes_nothing_and_tells_the_agent() {
    let setup = start_setup();
    let call = start(&setup, "login-1").await;
    answer(&setup, "decline");
    let result = call.await.expect("joined");
    assert_eq!(deletes(&setup.world), 0);
    assert_eq!(result["success"], json!(false));
    assert!(text_of(&result).contains("The user said no"));
}

#[tokio::test]
async fn auto_approve_does_not_skip_the_card() {
    let setup = start_setup();
    // `auto_approves` is true for every agent here.
    let call = start(&setup, "login-1").await;
    assert!(!call.is_finished(), "an agent that approves on its own is still asked");
    assert_eq!(deletes(&setup.world), 0);
    // "Approve all" (the registry's answer to granted requests) leaves it held.
    setup.cell.with(|registry, ports| registry.answer_granted_requests(ports));
    assert!(!call.is_finished());
    assert_eq!(deletes(&setup.world), 0);
    answer(&setup, "accept");
    call.await.expect("joined");
    assert_eq!(deletes(&setup.world), 1);
}

#[tokio::test]
async fn an_unknown_item_asks_nothing_and_deletes_nothing() {
    let setup = start_setup();
    let call = start(&setup, "nope").await;
    let result = call.await.expect("joined");
    assert_eq!(deletes(&setup.world), 0);
    assert!(text_of(&result).contains("No Vault item has this id"));
}

fn start_setup() -> Setup {
    setup()
}
