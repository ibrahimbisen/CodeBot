//! The approval half of `AttentionRegistry` (`src/backend/agent/attention-registry.ts`): the pending approvals, how they
//! are surfaced, answered without asking, answered by the user, cancelled and listed.
//!
//! Built against the [`ApprovalPorts`] trait: one method per TS call (`conversation.*`, `routines.*`, `client.*`, the
//! `emit` hooks, the automation policy), in the same order, so the replay (`tests/attention_approvals.rs`, fixture
//! `attention-approvals.json`, recorded from the real class with logging fakes) compares the whole call log.
//!
//! The prompt half, the browser takeovers and the vault, API-key and password flows are in [`registry`]
//! (`AttentionRegistry`, which holds an `ApprovalRegistry` and combines the queries). A registry that holds only
//! approvals answers the queries (`hasAttentionFor`, `waitsFor`, `agentIdForRequest`, ...) exactly like the TS class
//! does when it holds no prompts and no takeovers.
//!
//! `awaitToolApproval` is a Deferred in the TS. Here the caller gets [`ToolAnswer::Decided`] at once or
//! [`ToolAnswer::Waiting`], and the answer of a waiting one is collected with [`ApprovalRegistry::take_decisions`] after the
//! user answered or the approval was cancelled, in the order the TS resolved them.
use crate::attention_prompts::{
    approval_permissions, command_text, compact_runtime_approval, get_array, get_string, limit,
    text as source_text,
};
use serde_json::{Map, Value, json};

pub mod registry;
pub mod takeovers;
pub mod vault;

const TOOL_APPROVAL_METHOD: &str = "codebot/tool-approval";

/// What the registry asks of the rest of the runtime. A client is named by an id (the TS compares objects).
pub trait ApprovalPorts {
    /// `conversation.agentForThread(threadId)`.
    fn agent_for_thread(&mut self, thread_id: &str) -> Option<String>;
    fn subagent_parent(&mut self, _child_thread_id: &str) -> Option<Value> {
        None
    }
    /// `conversation.publicThreadId(agentId, threadId)`.
    fn public_thread_id(&mut self, agent_id: &str, thread_id: &str) -> String;
    /// `approvalChatThread(agentId, threadId)`.
    fn approval_chat_thread(&mut self, agent_id: &str, thread_id: &str) -> String;
    /// `workspaceSandboxed(agentId)`.
    fn workspace_sandboxed(&mut self, agent_id: &str) -> bool;
    /// `confinedWritesAllowed(agentId, paths)`.
    fn confined_writes_allowed(&mut self, agent_id: &str, paths: &[String]) -> bool;
    /// `approvalAutomation.autoApproves(agentId)`.
    fn auto_approves(&mut self, agent_id: &str) -> bool;
    /// `routines.markNeedsAttention(turnId)`.
    fn mark_needs_attention(&mut self, turn_id: &str);
    /// `routines.markRunningForTurn(turnId)`.
    fn mark_running_for_turn(&mut self, turn_id: Option<&str>);
    /// `emit(event)`.
    fn emit(&mut self, event: &Value);
    /// `emitError(code, error, agentId)`.
    fn emit_error(&mut self, code: &str, error: &str, agent_id: Option<&str>);
    /// `emitRuntimeSnapshot()`.
    fn emit_runtime_snapshot(&mut self);
    /// `client.respond(requestId, reply)`; an error is what the TS client threw.
    fn client_respond(
        &mut self,
        client: &str,
        request_id: &Value,
        reply: &Value,
    ) -> Result<(), String>;
    /// `client.running`.
    fn client_running(&mut self, client: &str) -> bool;
    /// `randomUUID()` for a local handle.
    fn new_handle(&mut self) -> String;
    /// A held tool approval was decided (also put in [`ApprovalRegistry::take_decisions`]). The TS resumes the waiting
    /// call right here, before the rest of the answer runs: a caller whose follow-up work makes port calls (the card
    /// fill of [`registry::AttentionRegistry::card_fill_approve_start`]) can do it here to keep that order.
    fn tool_decided(&mut self, _decision: &Decision) {}
}

pub(crate) fn chat_owner<P: ApprovalPorts + ?Sized>(ports: &mut P, request: &Value, field: &str) -> (Option<String>, Option<Value>) {
    let Some(thread_id) = get_string(&request["params"], field).filter(|thread| !thread.is_empty()) else { return (None, None) };
    if let Some(agent_id) = ports.agent_for_thread(thread_id).filter(|agent| !agent.is_empty()) {
        return (Some(agent_id), None);
    }
    let Some(parent) = ports.subagent_parent(thread_id) else { return (None, None) };
    let (parent_agent, parent_thread) = (str_of(&parent, "agentId").to_string(), str_of(&parent, "threadId").to_string());
    if ports.agent_for_thread(&parent_thread).as_deref() != Some(parent_agent.as_str()) {
        return (None, None);
    }
    let mut owned = request.clone();
    owned["params"][field] = json!(parent_thread);
    owned["params"]["turnId"] = parent["turnId"].clone();
    (Some(parent_agent), Some(owned))
}

/// `InactiveAttentionRequest`, `ForbiddenAttentionAnswer`, any other failure (`Error` in the TS, wrapped in
/// `AttentionOperationFailed`), or a throw from the client outside an attention step (a defect in the TS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalFailure {
    Inactive(String),
    Forbidden(String),
    Failed(String),
    Defect(String),
}

/// The failures of every registry operation (the prompt half and the takeovers use the same kinds).
pub type AttentionFailure = ApprovalFailure;

impl ApprovalFailure {
    pub fn message(&self) -> &str {
        match self {
            ApprovalFailure::Inactive(m)
            | ApprovalFailure::Forbidden(m)
            | ApprovalFailure::Failed(m)
            | ApprovalFailure::Defect(m) => m,
        }
    }

    /// The class name of the TS error (`InactiveAttentionRequest`, `ForbiddenAttentionAnswer`, `Error`, `Defect`).
    pub fn kind(&self) -> &'static str {
        match self {
            ApprovalFailure::Inactive(_) => "InactiveAttentionRequest",
            ApprovalFailure::Forbidden(_) => "ForbiddenAttentionAnswer",
            ApprovalFailure::Failed(_) => "Error",
            ApprovalFailure::Defect(_) => "Defect",
        }
    }
}

/// Who answers: `ApprovalResponder` (`person` is not read by the registry).
#[derive(Debug, Clone, Default)]
pub struct Responder {
    pub owner: bool,
    pub phone: Option<Value>,
}

/// `awaitToolApproval` options.
#[derive(Debug, Clone, Copy, Default)]
pub struct AwaitOptions {
    pub always_ask: bool,
    pub owner_only: bool,
    pub needs_phone: bool,
}

/// The answer of a tool approval: the decision (`accept`, `decline`, `cancel`) and the phone of a phone answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub request_id: Value,
    pub decision: String,
    pub phone: Option<Value>,
}

pub enum ToolAnswer {
    /// Decided without asking (aborted request, or an agent that approves on its own).
    Decided(Decision),
    /// Held: the answer comes from [`ApprovalRegistry::take_decisions`].
    Waiting,
}

struct Pending {
    client: String,
    id: Value,
    method: String,
    params: Value,
    approval: Value,
    execution_thread_id: String,
    decide: bool,
    always_ask: bool,
    owner_only: bool,
    needs_phone: bool,
    handle: Option<String>,
}

/// The pending approvals, in the insertion order of the TS `Map` (a repeated id keeps its place).
#[derive(Default)]
pub struct ApprovalRegistry {
    approvals: Vec<Pending>,
    decisions: Vec<Decision>,
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `String(request.id)`.
fn id_text(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `approvalReply(method, params, decision, rejection)`.
pub fn approval_reply(method: &str, params: &Value, decision: &str, rejection: &str) -> Value {
    if method == "item/permissions/requestApproval" {
        let permissions = if decision == "accept" {
            params
                .get("permissions")
                .filter(|p| p.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}))
        } else {
            json!({})
        };
        return json!({ "permissions": permissions, "scope": "turn" });
    }
    if method == "applyPatchApproval" || method == "execCommandApproval" {
        return if decision == "accept" {
            json!({ "decision": "approved" })
        } else {
            json!({ "decision": { "denied": { "rejection": rejection } } })
        };
    }
    json!({ "decision": decision })
}

impl ApprovalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.approvals.len()
    }

    pub fn is_empty(&self) -> bool {
        self.approvals.is_empty()
    }

    fn find(&self, id: &Value) -> Option<usize> {
        self.approvals.iter().position(|p| &p.id == id)
    }

    // ---- queries ----

    /// `agentIdForRequest(requestId)` (approvals only).
    pub fn agent_id_for_request(&self, request_id: &Value) -> Option<String> {
        self.find(request_id)
            .map(|i| str_of(&self.approvals[i].approval, "agentId").to_string())
    }

    /// `pendingApproval(requestId)`.
    pub fn pending_approval(&self, request_id: &Value) -> Option<Value> {
        self.find(request_id)
            .map(|i| self.approvals[i].approval.clone())
    }

    /// `hasAttentionFor(agentId)` (approvals only).
    pub fn has_attention_for(&self, agent_id: &str) -> bool {
        self.approvals
            .iter()
            .any(|p| str_of(&p.approval, "agentId") == agent_id)
    }

    /// `waitsFor(agentId)` (approvals only): `["approval"]` or nothing.
    pub fn waits_for(&self, agent_id: &str) -> Vec<&'static str> {
        if self.has_attention_for(agent_id) {
            vec!["approval"]
        } else {
            vec![]
        }
    }

    /// `hasAttentionForTurn(threadId, turnId)` (approvals only).
    pub fn has_attention_for_turn(&self, thread_id: &str, turn_id: &str) -> bool {
        self.approvals.iter().any(|p| {
            let thread = get_string(&p.params, "threadId")
                .or_else(|| get_string(&p.params, "conversationId"));
            thread == Some(thread_id)
                && get_string(&p.params, "turnId").unwrap_or(turn_id) == turn_id
        })
    }

    /// `approvalExecutionThreadId(requestId)`.
    pub fn approval_execution_thread_id(&self, request_id: &Value) -> Option<String> {
        self.find(request_id)
            .map(|i| self.approvals[i].execution_thread_id.clone())
    }

    /// Only the owner may answer this request (a chat app answers as a non-owner, so it cannot).
    pub fn approval_owner_only(&self, request_id: &Value) -> bool {
        self.find(request_id).is_some_and(|i| self.approvals[i].owner_only)
    }

    /// `localAttention(agentId)` with no prompts and no takeovers: `{ prompts: [], approvals, browserTakeovers: [] }`.
    pub fn local_attention(&mut self, ports: &mut dyn ApprovalPorts, agent_id: &str) -> Value {
        let mut approvals = Vec::new();
        for pending in self
            .approvals
            .iter_mut()
            .filter(|p| str_of(&p.approval, "agentId") == agent_id)
        {
            let handle = pending
                .handle
                .get_or_insert_with(|| ports.new_handle())
                .clone();
            let mut entry: Map<String, Value> =
                pending.approval.as_object().cloned().unwrap_or_default();
            entry.insert("requestId".into(), json!(handle));
            approvals.push(Value::Object(entry));
        }
        json!({ "prompts": [], "approvals": approvals, "browserTakeovers": [] })
    }

    /// `runtimeAttention()` with no prompts and no takeovers.
    pub fn runtime_attention(&self) -> Value {
        let max = limit("runtimeAttention");
        let approvals = self.compact_approvals(max);
        json!({ "attentionComplete": self.approvals.len() <= max, "pendingPrompts": [], "pendingApprovals": approvals, "pendingBrowserTakeovers": [] })
    }

    /// The first `take` approvals, compacted for the runtime snapshot.
    pub(crate) fn compact_approvals(&self, take: usize) -> Vec<Value> {
        self.approvals
            .iter()
            .take(take)
            .map(|p| compact_runtime_approval(&p.approval))
            .collect()
    }

    /// The approvals of `agent_id` for `localAttention`, each with its local handle (made on first use).
    pub(crate) fn local_approvals(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        agent_id: &str,
    ) -> Vec<Value> {
        match self.local_attention(ports, agent_id)["approvals"].take() {
            Value::Array(list) => list,
            _ => Vec::new(),
        }
    }

    /// The `clearForTurn` part of the approvals: cancels the approvals of `thread_id` (of `turn_id`, or with no turn).
    pub(crate) fn clear_for_turn(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        thread_id: &str,
        turn_id: &str,
    ) {
        let ids: Vec<Value> = self.approvals.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            let Some(index) = self.find(&id) else {
                continue;
            };
            let params = &self.approvals[index].params;
            let thread = get_string(params, "threadId")
                .or_else(|| get_string(params, "conversationId"));
            let turn = get_string(params, "turnId").filter(|t| !t.is_empty());
            if thread == Some(thread_id) && turn.is_none_or(|t| t == turn_id) {
                let pending = self.approvals.remove(index);
                self.cancel_approval(ports, &pending);
            }
        }
    }

    /// The `cancelRequest` part of the approvals: cancels the approval `request_id` of `client`. True when one was.
    pub(crate) fn cancel_request(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request_id: &Value,
    ) -> bool {
        let Some(index) = self.find(request_id) else {
            return false;
        };
        if self.approvals[index].client != client {
            return false;
        }
        let turn = str_of(&self.approvals[index].approval, "turnId").to_string();
        ports.mark_running_for_turn(Some(&turn));
        let pending = self.approvals.remove(index);
        self.cancel_approval(ports, &pending);
        true
    }

    // ---- surfacing ----

    fn answers_for_agent(&self, ports: &mut dyn ApprovalPorts, agent_id: &str) -> bool {
        !ports.workspace_sandboxed(agent_id) && ports.auto_approves(agent_id)
    }

    fn confined_write(
        &self,
        ports: &mut dyn ApprovalPorts,
        params: &Value,
        approval: &Value,
    ) -> bool {
        if str_of(approval, "kind") != "file-change" {
            return false;
        }
        let paths: Vec<String> = get_array(params, "confinedWritePaths")
            .iter()
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect();
        ports.confined_writes_allowed(str_of(approval, "agentId"), &paths)
    }

    fn answer_without_asking(
        &self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request: &Value,
        approval: &Value,
    ) -> Result<bool, String> {
        let agent_id = str_of(approval, "agentId");
        if !self.answers_for_agent(ports, agent_id)
            && !self.confined_write(ports, &request["params"], approval)
        {
            return Ok(false);
        }
        ports.client_respond(
            client,
            &request["id"],
            &approval_reply(str_of(request, "method"), &request["params"], "accept", ""),
        )?;
        Ok(true)
    }

    fn respond_to_malformed(
        &self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        let reply = approval_reply(
            str_of(request, "method"),
            &request["params"],
            "decline",
            "CodeBot could not identify this approval.",
        );
        ports.client_respond(client, &request["id"], &reply)
    }

    #[allow(clippy::too_many_arguments)]
    fn hold(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        id: &Value,
        method: &str,
        params: &Value,
        approval: &Value,
        decide: bool,
        options: AwaitOptions,
    ) {
        let execution_thread_id = str_of(approval, "threadId").to_string();
        let chat_thread =
            ports.approval_chat_thread(str_of(approval, "agentId"), &execution_thread_id);
        let mut held = approval.as_object().cloned().unwrap_or_default();
        held.insert("threadId".into(), json!(chat_thread));
        let approval = Value::Object(held);
        let pending = Pending {
            client: client.to_string(),
            id: id.clone(),
            method: method.to_string(),
            params: params.clone(),
            approval: approval.clone(),
            execution_thread_id,
            decide,
            always_ask: options.always_ask,
            owner_only: options.owner_only,
            needs_phone: options.needs_phone,
            handle: None,
        };
        match self.find(id) {
            Some(index) => {
                // `Map.set` of a known key keeps its place; the local handle belonged to the replaced object.
                self.approvals[index] = pending;
            }
            None => self.approvals.push(pending),
        }
        ports.mark_needs_attention(str_of(&approval, "turnId"));
        ports.emit(&json!({ "type": "approval", "approval": approval }));
    }

    /// `surfaceApproval(client, request, kind)`; `request` is `{ id, method, params }`.
    pub fn surface_approval(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request: &Value,
        kind: &str,
    ) -> Result<(), String> {
        let (agent_id, owned) = chat_owner(ports, request, "threadId");
        let request = owned.as_ref().unwrap_or(request);
        let params = &request["params"];
        let thread_id = get_string(params, "threadId").map(str::to_string);
        let turn_id = get_string(params, "turnId")
            .map(str::to_string)
            .or_else(|| (kind == "file-change").then(|| id_text(&request["id"])));
        let (Some(thread_id), Some(turn_id), Some(agent_id)) = (
            thread_id.filter(|t| !t.is_empty()),
            turn_id.filter(|t| !t.is_empty()),
            agent_id.filter(|a| !a.is_empty()),
        ) else {
            return self.respond_to_malformed(ports, client, request);
        };
        let public = ports.public_thread_id(&agent_id, &thread_id);
        let approval = json!({
            "requestId": request["id"],
            "agentId": agent_id,
            "threadId": public,
            "turnId": turn_id,
            "kind": kind,
            "command": command_text(params),
            "cwd": get_string(params, "cwd"),
            "reason": get_string(params, "reason"),
            "grantRoot": get_string(params, "grantRoot"),
            "permissions": if kind == "permissions" { approval_permissions(params) } else { Value::Null },
        });
        if self.answer_without_asking(ports, client, request, &approval)? {
            return Ok(());
        }
        self.hold(
            ports,
            client,
            &request["id"],
            str_of(request, "method"),
            params,
            &approval,
            false,
            AwaitOptions::default(),
        );
        Ok(())
    }

    /// `surfaceLegacyApproval(client, request)`.
    pub fn surface_legacy_approval(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request: &Value,
    ) -> Result<(), String> {
        let (agent_id, owned) = chat_owner(ports, request, "conversationId");
        let request = owned.as_ref().unwrap_or(request);
        let params = &request["params"];
        let thread_id = get_string(params, "conversationId").map(str::to_string);
        let (Some(thread_id), Some(agent_id)) = (
            thread_id.filter(|t| !t.is_empty()),
            agent_id.filter(|a| !a.is_empty()),
        ) else {
            return self.respond_to_malformed(ports, client, request);
        };
        let kind = if str_of(request, "method") == "execCommandApproval" {
            "command"
        } else {
            "file-change"
        };
        let public = ports.public_thread_id(&agent_id, &thread_id);
        let approval = json!({
            "requestId": request["id"],
            "agentId": agent_id,
            "threadId": public,
            "turnId": get_string(params, "turnId").map_or_else(|| id_text(&request["id"]), str::to_string),
            "kind": kind,
            "command": command_text(params),
            "cwd": get_string(params, "cwd"),
            "reason": get_string(params, "reason"),
            "grantRoot": get_string(params, "grantRoot"),
            "permissions": Value::Null,
        });
        if self.answer_without_asking(ports, client, request, &approval)? {
            return Ok(());
        }
        self.hold(
            ports,
            client,
            &request["id"],
            str_of(request, "method"),
            params,
            &approval,
            false,
            AwaitOptions::default(),
        );
        Ok(())
    }

    /// `#awaitToolAnswer(client, request, approval, options)`; `request` is `{ id, params }` and `aborted` is
    /// `request.signal?.aborted`.
    pub fn await_tool_answer(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        client: &str,
        request: &Value,
        aborted: bool,
        approval: &Value,
        options: AwaitOptions,
    ) -> ToolAnswer {
        let decided = |decision: &str| {
            ToolAnswer::Decided(Decision {
                request_id: request["id"].clone(),
                decision: decision.to_string(),
                phone: None,
            })
        };
        if aborted {
            return decided("cancel");
        }
        let always_ask = options.always_ask || options.owner_only;
        if !always_ask && self.answers_for_agent(ports, str_of(approval, "agentId")) {
            return decided("accept");
        }
        let held = AwaitOptions {
            always_ask,
            ..options
        };
        self.hold(
            ports,
            client,
            &request["id"],
            TOOL_APPROVAL_METHOD,
            &request["params"],
            approval,
            true,
            held,
        );
        ToolAnswer::Waiting
    }

    /// The answers of the waiting tool approvals that were decided since the last call, in the order they were decided.
    pub fn take_decisions(&mut self) -> Vec<Decision> {
        std::mem::take(&mut self.decisions)
    }

    // ---- answering ----

    fn emit_input_resolved(
        &self,
        ports: &mut dyn ApprovalPorts,
        request_id: &Value,
        agent_id: &str,
    ) {
        ports.emit(&json!({ "type": "agent-input-resolved", "kind": "approval", "requestId": request_id, "agentId": agent_id }));
    }

    /// `respondToApproval({ requestId, decision }, responder?)`.
    pub fn respond_to_approval(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        request_id: &Value,
        decision: &str,
        responder: Option<&Responder>,
    ) -> Result<(), ApprovalFailure> {
        let Some(index) = self.find(request_id) else {
            return Err(ApprovalFailure::Inactive(source_text(
                "error.backend.approvalInactive",
            )));
        };
        {
            let value = &self.approvals[index];
            if value.owner_only && responder.is_some_and(|r| !r.owner) {
                return Err(ApprovalFailure::Forbidden(source_text(
                    "error.backend.approvalOwnerOnly",
                )));
            }
            if value.needs_phone
                && decision == "accept"
                && responder.and_then(|r| r.phone.as_ref()).is_none()
            {
                return Err(ApprovalFailure::Forbidden(source_text(
                    "error.backend.feedbackNeedsPhone",
                )));
            }
            if responder.is_some_and(|r| r.phone.is_some()) && !value.needs_phone {
                return Err(ApprovalFailure::Inactive(source_text(
                    "error.backend.approvalInactive",
                )));
            }
        }
        let (client, id, method, params, decide, agent_id) = {
            let p = &self.approvals[index];
            (
                p.client.clone(),
                p.id.clone(),
                p.method.clone(),
                p.params.clone(),
                p.decide,
                str_of(&p.approval, "agentId").to_string(),
            )
        };
        ports.mark_running_for_turn(get_string(&params, "turnId"));
        if decide {
            let decided = Decision {
                request_id: id.clone(),
                decision: decision.to_string(),
                phone: responder.and_then(|r| r.phone.clone()),
            };
            ports.tool_decided(&decided);
            self.decisions.push(decided);
        } else {
            let reply =
                approval_reply(&method, &params, decision, "The user declined this action.");
            ports
                .client_respond(&client, &id, &reply)
                .map_err(ApprovalFailure::Defect)?;
        }
        if let Some(at) = self.find(request_id) {
            self.approvals.remove(at);
        }
        self.emit_input_resolved(ports, request_id, &agent_id);
        ports.emit_runtime_snapshot();
        Ok(())
    }

    /// `respondToLocalAttention(agentId, { kind: "approval", requestId, decision })`.
    pub fn respond_to_local_approval(
        &mut self,
        ports: &mut dyn ApprovalPorts,
        agent_id: &str,
        handle: &str,
        decision: &str,
    ) -> Result<(), ApprovalFailure> {
        let found = self
            .approvals
            .iter()
            .find(|p| {
                str_of(&p.approval, "agentId") == agent_id && p.handle.as_deref() == Some(handle)
            })
            .map(|p| p.id.clone());
        let Some(id) = found else {
            return Err(ApprovalFailure::Inactive(source_text(
                "error.backend.approvalInactive",
            )));
        };
        self.respond_to_approval(
            ports,
            &id,
            decision,
            Some(&Responder {
                owner: false,
                phone: None,
            }),
        )
    }

    /// `answerGrantedRequests()`, approvals only: answers every held approval whose agent now approves on its own.
    pub fn answer_granted_requests(&mut self, ports: &mut dyn ApprovalPorts) {
        let held: Vec<(Value, String, bool)> = self
            .approvals
            .iter()
            .map(|p| {
                (
                    p.id.clone(),
                    str_of(&p.approval, "agentId").to_string(),
                    p.always_ask,
                )
            })
            .collect();
        for (id, agent_id, always_ask) in held {
            if always_ask || !self.answers_for_agent(ports, &agent_id) {
                continue;
            }
            if let Err(failure) = self.respond_to_approval(ports, &id, "accept", None) {
                ports.emit_error("auto_approval_failed", failure.message(), Some(&agent_id));
            }
        }
    }

    // ---- clearing ----

    fn cancel_approval(&mut self, ports: &mut dyn ApprovalPorts, pending: &Pending) {
        self.emit_input_resolved(ports, &pending.id, str_of(&pending.approval, "agentId"));
        if pending.decide {
            let decided = Decision {
                request_id: pending.id.clone(),
                decision: "cancel".to_string(),
                phone: None,
            };
            ports.tool_decided(&decided);
            self.decisions.push(decided);
            return;
        }
        if !ports.client_running(&pending.client) {
            return;
        }
        let reply = approval_reply(
            &pending.method,
            &pending.params,
            "decline",
            "This approval request is no longer pending.",
        );
        // The TS logs a warning when the client throws; nothing else happens.
        let _ = ports.client_respond(&pending.client, &pending.id, &reply);
    }

    /// `clearApprovals(client?)`.
    pub fn clear_approvals(&mut self, ports: &mut dyn ApprovalPorts, client: Option<&str>) {
        let ids: Vec<Value> = self.approvals.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            let Some(index) = self.find(&id) else {
                continue;
            };
            if client.is_some_and(|c| self.approvals[index].client != c) {
                continue;
            }
            let pending = self.approvals.remove(index);
            self.cancel_approval(ports, &pending);
        }
    }
}
