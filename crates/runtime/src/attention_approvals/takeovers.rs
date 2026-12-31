//! The browser takeovers of `AttentionRegistry`: `surfaceBrowserTakeover` (the `request_takeover` and `submit_secret`
//! tools), the secure input and the shared password manager fill, the detach and release timers, and the answers.
//!
//! A takeover call waits for the user. In the TS it is a `Deferred` that the current `pending.resolve` completes; here
//! a call has an id ([`TakeoverAnswer::Waiting`]) and `pending.resolve` is a [`Resolver`]. The `ensuring` step of the
//! TS call (clear the call's timers; cancel the takeover when it still waits) runs after the operation that ended it.
use super::ApprovalFailure;
use super::AttentionFailure;
use super::registry::{
    AttentionPorts, AttentionRegistry, HeldTakeoverResult, PendingTakeover, PortError,
    PreparedSecret, Resolver, TakeoverAnswer, TakeoverCall, TimerKind, str_of,
};
use super::vault::website_url;
use crate::attention_prompts::{
    browser_takeover_error, browser_takeover_expired_result, browser_takeover_late_notes,
    browser_takeover_released_result, browser_takeover_result, browser_takeover_waiting_result,
    get_string, text as source_text, text_with,
};
use crate::js_text::js_trim;
use serde_json::{Map, Value, json};

const TAKEOVER_TAB_ID_MISSING: &str = "Give tabId: the id of the tab, from open or list_tabs.";
const TAKEOVER_TAB_OF_OTHER_CHAT: &str = "This chat cannot use this tab. Open the page in this chat with open, then call this tool with the new tabId.";
const TAKEOVER_ALREADY_WAITING: &str =
    "A takeover of this tab already waits for the user. Wait for it to return.";
const ROUTINE_SAVED_LOGIN_NOT_FILLED: &str = "This is a routine run, so nobody can answer a password card. When this text says how to correct the call, correct it and call submit_secret again with the loginId. Else stop the sign-in and say in your report that the user must sign in, and why CodeBot did not fill the saved login. Do not call submit_secret without loginId or request_takeover.";
const TYPED_PASSWORD_NOT_SAVED: &str = "The password was not saved in the Vault: the secure input did not complete. Tell the user in one short sentence that the password was not saved.";
const NO_PASSWORD_MANAGER: &str =
    "CodeBot did not fill a saved login: no password manager is connected.";
const CODE_FIELDS: &str = "A code field has autocomplete=\"one-time-code\", or is a text, tel, or number input with a word such as otp, totp, authentication code, or verification code in its id, name, aria-label, placeholder, title, or label, or a field named \"code\" or \"passcode\" in a form whose visible text names an authenticator app and no email or SMS. Its name and label have no backup, recovery, mail, phone, SMS, name, label, promo, coupon, voucher, discount, gift, invite, referral, zip, postal, country, card, CVC, CVV, or CSC word.";
const AGENT_SCRIPTED_ORIGIN: &str = "a script that you ran with evaluate can still run in this page or in another open page of this site. First close or navigate each other tab of this site, also a popup or opener tab where you did not run evaluate. A tab of another agent or a channel can also block the fill, and list_tabs does not show it: when no other tab of this site is in list_tabs, ask the user to close the other tabs of this site. Then reload this page with navigate direction=reload, not with evaluate or by opening its address again, and call submit_secret again.";

/// `isDynamicToolCall(params)` of `thread-items.ts`.
pub fn is_dynamic_tool_call(value: &Value) -> bool {
    let Some(record) = value.as_object() else {
        return false;
    };
    let string = |key: &str| record.get(key).is_some_and(Value::is_string);
    string("threadId")
        && string("turnId")
        && string("callId")
        && (string("namespace") || record.get("namespace") == Some(&Value::Null))
        && string("tool")
        && record.contains_key("arguments")
}

/// `heldTakeoverKey(tabId, threadId)`: `JSON.stringify([tabId, threadId])`.
fn held_key(tab_id: &str, thread_id: &str) -> String {
    serde_json::to_string(&json!([tab_id, thread_id])).unwrap_or_default()
}

/// The answer of a `submit_secret` call that the user can type: `{ requestId, agentId, decision, secret?,
/// saveToVault? }` (`LocalBrowserSecretResponse`).
#[derive(Debug, Clone)]
pub struct SecretResponse {
    pub request_id: Value,
    pub agent_id: String,
    /// `submit`, `cancel` or `takeover`.
    pub decision: String,
    pub secret: String,
    pub save_to_vault: bool,
}

pub trait SecretPorts {
    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>>;
    fn secret_submit(
        &mut self,
        handle: &str,
        secret: &str,
        vault: bool,
        code: Option<&str>,
    ) -> Result<String, String>;
    fn logins_for(
        &mut self,
        origin: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<Vec<Value>>, PortError>;
    fn secret_for(
        &mut self,
        login_id: &str,
        origin: &str,
        kind: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, PortError>;
}

struct StepPorts<'a>(&'a mut dyn AttentionPorts);

impl SecretPorts for StepPorts<'_> {
    fn prepare_secret(&mut self, params: &Value) -> Result<PreparedSecret, Option<String>> {
        self.0.prepare_secret(params)
    }

    fn secret_submit(
        &mut self,
        handle: &str,
        secret: &str,
        vault: bool,
        code: Option<&str>,
    ) -> Result<String, String> {
        self.0.secret_submit(handle, secret, vault, code)
    }

    fn logins_for(
        &mut self,
        origin: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<Vec<Value>>, PortError> {
        self.0.logins_for(origin, agent_id)
    }

    fn secret_for(
        &mut self,
        login_id: &str,
        origin: &str,
        kind: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, PortError> {
        self.0.secret_for(login_id, origin, kind, agent_id)
    }
}

/// What `#fillFromVault` found in the password manager.
pub struct Found {
    chosen: Option<String>,
    several: bool,
    other_account: bool,
    secret: Option<String>,
    code: Option<String>,
    unknown: bool,
    list_unread: bool,
    other_logins: bool,
}

#[derive(Clone)]
pub struct FillPlan {
    origin: String,
    agent_id: String,
    kind: &'static str,
    with_code: bool,
    parsed: bool,
    login_id: Option<String>,
    username: Option<String>,
}

impl FillPlan {
    fn fits(&self, login: &Value) -> bool {
        self.kind == "password" || login.get("hasOneTimePassword") == Some(&json!(true))
    }

    fn find(&self, ports: &mut dyn SecretPorts) -> Option<Found> {
        if !self.parsed {
            return None;
        }
        let agent = Some(self.agent_id.as_str());
        let named_login = self.login_id.as_deref().is_some_and(|l| !l.is_empty());
        let candidates: Vec<Value> = if named_login {
            Vec::new()
        } else {
            ports
                .logins_for(&self.origin, agent)
                .ok()?
                .unwrap_or_default()
                .into_iter()
                .filter(|l| self.fits(l))
                .collect()
        };
        let account =
            |name: Option<&str>| name.map(|n| js_trim(n).to_lowercase()).unwrap_or_default();
        let wanted = account(self.username.as_deref());
        let only = (candidates.len() == 1).then(|| &candidates[0]);
        let saved = account(only.and_then(|o| get_string(o, "username")));
        if only.is_some() && !wanted.is_empty() && !saved.is_empty() && saved != wanted {
            return Some(Found::not_chosen(false, true));
        }
        let chosen = self
            .login_id
            .clone()
            .or_else(|| only.and_then(|o| o.get("id")).map(super::registry::id_text))
            .filter(|c| !c.is_empty());
        let Some(chosen) = chosen else {
            return Some(Found::not_chosen(candidates.len() > 1, false));
        };
        let secret = ports
            .secret_for(&chosen, &self.origin, self.kind, agent)
            .ok()?;
        let has_secret = secret.as_deref().is_some_and(|s| !s.is_empty());
        let listed = if has_secret || !named_login {
            None
        } else {
            Some(ports.logins_for(&self.origin, agent))
        };
        let sites_logins: Option<Vec<Value>> = match &listed {
            Some(Ok(list)) => Some(list.clone().unwrap_or_default()),
            _ => None,
        };
        let unknown = sites_logins.as_ref().is_some_and(|list| {
            !list
                .iter()
                .any(|c| c.get("id").map(super::registry::id_text) == self.login_id)
        });
        let code = if self.with_code && has_secret {
            ports
                .secret_for(&chosen, &self.origin, "totp", agent)
                .ok()?
        } else {
            None
        };
        Some(Found {
            chosen: Some(chosen),
            several: false,
            other_account: false,
            secret,
            code,
            unknown,
            list_unread: matches!(listed, Some(Err(_))),
            other_logins: sites_logins.is_some_and(|list| list.iter().any(|l| self.fits(l))),
        })
    }
}

pub enum SecretWork {
    Prepare {
        params: Value,
    },
    Find(FillPlan),
    Submit {
        handle: String,
        secret: String,
        vault: bool,
        code: Option<String>,
    },
}

pub enum SecretDone {
    Prepared(Result<PreparedSecret, Option<String>>),
    Found(Option<Found>),
    Submitted(Result<String, String>),
}

impl SecretWork {
    pub fn run(self, ports: &mut dyn SecretPorts) -> SecretDone {
        match self {
            Self::Prepare { params } => SecretDone::Prepared(ports.prepare_secret(&params)),
            Self::Find(plan) => SecretDone::Found(plan.find(ports)),
            Self::Submit {
                handle,
                secret,
                vault,
                code,
            } => {
                SecretDone::Submitted(ports.secret_submit(&handle, &secret, vault, code.as_deref()))
            }
        }
    }
}

pub(super) enum AfterSecret {
    Prepared {
        request_id: Value,
        oid: u64,
        show: Show,
    },
    Found {
        request_id: Value,
        oid: u64,
        show: Show,
        plan: FillPlan,
    },
    Submitted {
        oid: u64,
        input: SecretResponse,
        secret: PreparedSecret,
        vault_login: Option<String>,
        fill: bool,
    },
}

impl AfterSecret {
    fn unanswered(&self) -> SecretDone {
        match self {
            Self::Prepared { .. } => SecretDone::Prepared(Err(None)),
            Self::Found { .. } => SecretDone::Found(None),
            Self::Submitted { .. } => SecretDone::Submitted(Err(String::new())),
        }
    }
}

impl AttentionRegistry {
    pub(super) fn takeover_index(&self, request_id: &Value) -> Option<usize> {
        self.takeovers.iter().position(|(k, _)| k == request_id)
    }

    pub(super) fn takeover_by_oid(&self, oid: u64) -> Option<&PendingTakeover> {
        self.takeovers
            .iter()
            .find(|(_, t)| t.oid == oid)
            .map(|(_, t)| t)
    }

    fn takeover_mut(&mut self, oid: u64) -> Option<&mut PendingTakeover> {
        self.takeovers
            .iter_mut()
            .find(|(_, t)| t.oid == oid)
            .map(|(_, t)| t)
    }

    /// `this.#takeovers.get(requestId) === pending`.
    fn is_current(&self, request_id: &Value, oid: u64) -> bool {
        self.takeover_index(request_id)
            .is_some_and(|i| self.takeovers[i].1.oid == oid)
    }

    /// `browserTakeoverBlocks(agentId, threadId, tabId)`.
    pub fn browser_takeover_blocks(
        &self,
        agent_id: &str,
        thread_id: &str,
        tab_id: Option<&str>,
    ) -> bool {
        self.takeovers.iter().any(|(_, t)| {
            str_of(&t.request, "agentId") == agent_id
                && (t.request.get("tabId").and_then(Value::as_str) == tab_id
                    || str_of(&t.request, "threadId") == thread_id)
        })
    }

    /// The results of takeover calls that ended since the last call, in the order they ended.
    pub fn take_takeover_results(&mut self) -> Vec<(u64, Value)> {
        std::mem::take(&mut self.results)
    }

    /// The takeover call was interrupted (the tool call fiber ended): runs its `ensuring` step now; its result, if
    /// one comes, is dropped.
    pub fn interrupt_takeover_call(&mut self, ports: &mut dyn AttentionPorts, call_id: u64) {
        let Some(call) = self.calls.iter_mut().find(|c| c.id == call_id) else {
            return;
        };
        if call.done {
            return;
        }
        call.done = true;
        call.interrupted = true;
        self.finalizers.push(call_id);
        self.run_finalizers(ports);
    }

    /// Completes whatever `pending.resolve` names, with `result`.
    pub(super) fn resolve_pending(&mut self, oid: u64, result: Value) {
        let Some(pending) = self
            .takeovers
            .iter_mut()
            .map(|(_, t)| t)
            .find(|t| t.oid == oid)
        else {
            return;
        };
        let resolver = pending.resolve.clone();
        self.apply_resolver(oid, resolver, result);
    }

    /// Like [`Self::resolve_pending`] for a takeover that was already removed from the map (its resolver is given).
    fn apply_resolver(&mut self, oid: u64, resolver: Resolver, result: Value) {
        match resolver {
            Resolver::Call(call_id) => self.complete_call(call_id, result),
            Resolver::Expired(call_id) => {
                self.complete_call(call_id, browser_takeover_expired_result())
            }
            Resolver::Noop => {}
            Resolver::Hold {
                tab_id,
                thread_id,
                turn_id,
                held,
            } => {
                if held {
                    return;
                }
                if let Some(pending) = self.takeover_mut(oid)
                    && let Resolver::Hold { held, .. } = &mut pending.resolve
                {
                    *held = true;
                }
                let key = held_key(&tab_id, &thread_id);
                let entry = HeldTakeoverResult {
                    tab_id,
                    thread_id,
                    turn_id,
                    result,
                };
                match self.held_results.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = entry,
                    None => self.held_results.push((key, entry)),
                }
            }
        }
    }

    fn complete_call(&mut self, call_id: u64, result: Value) {
        let Some(call) = self.calls.iter_mut().find(|c| c.id == call_id) else {
            return;
        };
        if call.done {
            return;
        }
        call.done = true;
        if !call.interrupted {
            self.results.push((call_id, result));
        }
        self.finalizers.push(call_id);
    }

    /// Runs the `ensuring` steps of the takeover calls that ended.
    pub(super) fn run_finalizers(&mut self, ports: &mut dyn AttentionPorts) {
        while !self.finalizers.is_empty() {
            let call_id = self.finalizers.remove(0);
            let Some(index) = self.calls.iter().position(|c| c.id == call_id) else {
                continue;
            };
            let call = self.calls.remove(index);
            self.clear_timer(call.detach_timer);
            self.clear_timer(call.release_timer);
            let waiting = self
                .takeover_by_oid(call.oid)
                .is_some_and(|t| !t.detached && t.released.is_none());
            if self.is_current(&call.request_id, call.oid) && waiting {
                self.resolve_browser_takeover(ports, &call.request_id, call.oid, "cancel", None);
            }
        }
    }

    fn new_call(&mut self, request_id: &Value, oid: u64) -> u64 {
        let id = self.next();
        self.calls.push(TakeoverCall {
            id,
            request_id: request_id.clone(),
            oid,
            detach_timer: None,
            release_timer: None,
            done: false,
            interrupted: false,
        });
        id
    }

    /// `surfaceBrowserTakeover(client, request)`: `request` is `{ id, method, params, subagent?, answerBeforeMs? }`.
    pub fn surface_browser_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> TakeoverAnswer {
        let answer = self.surface_browser_takeover_inner(ports, client, request);
        self.run_finalizers(ports);
        match answer {
            TakeoverAnswer::Waiting(call_id) => {
                match self.results.iter().position(|(id, _)| *id == call_id) {
                    Some(index) => TakeoverAnswer::Done(self.results.remove(index).1),
                    None => TakeoverAnswer::Waiting(call_id),
                }
            }
            done => done,
        }
    }

    fn surface_browser_takeover_inner(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: &str,
        request: &Value,
    ) -> TakeoverAnswer {
        let error = |text: Option<&str>| TakeoverAnswer::Done(browser_takeover_error(text));
        let params = &request["params"];
        if !is_dynamic_tool_call(params) {
            return error(None);
        }
        let thread_id = str_of(params, "threadId").to_string();
        let turn_id = str_of(params, "turnId").to_string();
        let tool = str_of(params, "tool").to_string();
        let agent_id = ports.agent_for_thread(&thread_id).filter(|a| !a.is_empty());
        let public = agent_id
            .as_ref()
            .map(|agent| ports.public_thread_id(agent, &thread_id))
            .filter(|p| !p.is_empty());
        let (Some(agent_id), Some(public)) = (agent_id, public) else {
            return error(None);
        };
        if turn_id.is_empty() {
            return error(None);
        }
        let args = ports.repair_browser_tool_input(&tool, &params["arguments"]);
        let Some(tab_id) = get_string(&args, "tabId")
            .filter(|t| !t.is_empty())
            .map(str::to_string)
        else {
            return error(Some(TAKEOVER_TAB_ID_MISSING));
        };
        let tabs = ports.list_tabs();
        let tab = tabs.iter().find(|t| t.get("id") == Some(&json!(tab_id)));
        let owned = tab.is_some_and(|t| {
            t.get("ownerAgentId") == Some(&json!(agent_id))
                || t.get("ownerThreadId") == Some(&json!(public))
        });
        if !owned {
            return error(Some(&source_text("error.backend.browserTabNotFound")));
        }
        let mut scoped = params.clone();
        scoped["threadId"] = json!(public);
        scoped["ownerAgentId"] = json!(agent_id);
        if !ports.tool_can_use_tab(&scoped, &tab_id) {
            return error(Some(TAKEOVER_TAB_OF_OTHER_CHAT));
        }
        let key = held_key(&tab_id, &thread_id);
        if let Some(index) = self.held_results.iter().position(|(k, _)| *k == key) {
            let (_, held) = self.held_results.remove(index);
            if held.turn_id == turn_id {
                return TakeoverAnswer::Done(held.result);
            }
        }
        let subagent = request.get("subagent") == Some(&json!(true));
        if let Some(index) = self
            .takeovers
            .iter()
            .position(|(_, t)| t.request.get("tabId") == Some(&json!(tab_id)))
        {
            let waiting_id = self.takeovers[index].0.clone();
            let oid = self.takeovers[index].1.oid;
            let pending = &self.takeovers[index].1;
            if pending.released.is_some()
                && str_of(&pending.request, "threadId") == public
                && str_of(&pending.params, "tool") == tool
            {
                if pending.params.get("turnId") == Some(&json!(turn_id)) {
                    return TakeoverAnswer::Done(browser_takeover_released_result(&tool, &tab_id));
                }
                let call = self.new_call(&waiting_id, oid);
                let limit_ms = self.options.user_answer_limit_ms;
                let now = self.now_ms;
                let pending = &mut self.takeovers[index].1;
                pending.released = None;
                pending.client = client.to_string();
                pending.provider_request_id = request["id"].clone();
                pending.params = params.clone();
                pending.request["turnId"] = json!(turn_id);
                pending.release_at = now + limit_ms;
                pending.resolve = Resolver::Call(call);
                pending.subagent = subagent;
                ports.mark_needs_attention(&turn_id);
                ports.emit_runtime_snapshot();
                return self.await_browser_takeover(ports, &waiting_id, oid, request, call, None);
            }
            if !pending.detached
                || pending.params.get("threadId") != Some(&json!(thread_id))
                || pending.params.get("turnId") != Some(&json!(turn_id))
                || str_of(&pending.params, "tool") != tool
            {
                return error(Some(TAKEOVER_ALREADY_WAITING));
            }
            let call = self.new_call(&waiting_id, oid);
            let pending = &mut self.takeovers[index].1;
            pending.client = client.to_string();
            pending.provider_request_id = request["id"].clone();
            pending.resolve = Resolver::Call(call);
            pending.detached = false;
            return self.await_browser_takeover(ports, &waiting_id, oid, request, call, None);
        }
        if tool == "request_takeover" && ports.messaging_request_turn(&agent_id, &turn_id) {
            return error(Some(super::registry::MESSAGING_REQUEST_CARD_REFUSED));
        }
        let request_id = if tool == "submit_secret" {
            json!(ports.new_handle())
        } else {
            request["id"].clone()
        };
        let mut takeover = Map::new();
        takeover.insert("requestId".into(), request_id.clone());
        takeover.insert("agentId".into(), json!(agent_id));
        takeover.insert("threadId".into(), json!(public));
        takeover.insert("turnId".into(), json!(turn_id));
        takeover.insert("tabId".into(), json!(tab_id));
        if tool == "request_takeover" && get_string(&args, "reason") == Some("sign-in-blocked") {
            takeover.insert("reason".into(), json!("sign-in-blocked"));
        }
        let oid = self.next();
        let call = self.new_call(&request_id, oid);
        let pending = PendingTakeover {
            oid,
            client: client.to_string(),
            provider_request_id: request["id"].clone(),
            secret: None,
            submitting: false,
            vault_login_id: None,
            vault_skipped: None,
            person_completed: false,
            member_completed: false,
            person_cancelled: false,
            vault_not_saved: false,
            secure_input_failed: None,
            params: params.clone(),
            request: Value::Object(takeover),
            resolve: Resolver::Call(call),
            release_at: self.now_ms + self.options.user_answer_limit_ms,
            detached: false,
            released: None,
            subagent,
            handle: None,
            shown: false,
        };
        match self.takeover_index(&request_id) {
            Some(index) => self.takeovers[index].1 = pending,
            None => self.takeovers.push((request_id.clone(), pending)),
        }
        let show = Show {
            agent_id,
            turn_id,
            tool,
            args,
            scoped,
        };
        self.await_browser_takeover(ports, &request_id, oid, request, call, Some(show))
    }

    /// `#awaitBrowserTakeover(requestId, pending, request, completion, show)`.
    fn await_browser_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        request: &Value,
        call: u64,
        show: Option<Show>,
    ) -> TakeoverAnswer {
        let detach = request
            .get("answerBeforeMs")
            .and_then(Value::as_f64)
            .map(|ms| self.set_timer(ms, TimerKind::TakeoverDetach(request_id.clone(), oid)));
        let release_at = self
            .takeover_by_oid(oid)
            .map_or(self.now_ms, |t| t.release_at);
        let release = self.set_timer(
            (release_at - self.now_ms).max(0.0),
            TimerKind::TakeoverRelease(request_id.clone(), oid),
        );
        if let Some(entry) = self.calls.iter_mut().find(|c| c.id == call) {
            entry.detach_timer = detach;
            entry.release_timer = Some(release);
        }
        if let Some(show) = show {
            self.show_takeover(ports, request_id, oid, show);
        }
        TakeoverAnswer::Waiting(call)
    }

    /// The `show` step of `surfaceBrowserTakeover`: prepare the secure input or begin the takeover, try the password
    /// manager, then show the card (or answer the call when nobody can answer it).
    fn show_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        show: Show,
    ) {
        if show.tool != "submit_secret" {
            let tab = self
                .takeover_by_oid(oid)
                .map(|t| str_of(&t.request, "tabId").to_string())
                .unwrap_or_default();
            let begun = ports.begin_takeover(&tab);
            self.takeover_prepared(ports, request_id, oid, show, begun);
        } else if !self.options.can_prepare_secret {
            let unavailable = Some(source_text("error.backend.secureAuthUnavailable"));
            self.takeover_prepared(ports, request_id, oid, show, Err(unavailable));
        } else {
            let work = SecretWork::Prepare {
                params: show.scoped.clone(),
            };
            let after = AfterSecret::Prepared {
                request_id: request_id.clone(),
                oid,
                show,
            };
            let _ = self.start_secret_work(ports, work, after);
        }
    }

    fn start_secret_work(
        &mut self,
        ports: &mut dyn AttentionPorts,
        work: SecretWork,
        after: AfterSecret,
    ) -> Result<Option<u64>, AttentionFailure> {
        if ports.defers_secret_work() {
            let id = self.next();
            self.secret_work.push((id, work));
            self.secret_waits.push((id, after));
            return Ok(Some(id));
        }
        let done = work.run(&mut StepPorts(ports));
        self.continue_secret_work(ports, after, done).map(|()| None)
    }

    pub fn take_secret_work(&mut self) -> Vec<(u64, SecretWork)> {
        std::mem::take(&mut self.secret_work)
    }

    pub fn finish_secret_work(
        &mut self,
        ports: &mut dyn AttentionPorts,
        id: u64,
        done: Option<SecretDone>,
    ) -> Result<(), AttentionFailure> {
        let Some(index) = self.secret_waits.iter().position(|(wait, _)| *wait == id) else {
            return Ok(());
        };
        let (_, after) = self.secret_waits.remove(index);
        let done = done.unwrap_or_else(|| after.unanswered());
        let result = self.continue_secret_work(ports, after, done);
        self.run_finalizers(ports);
        result
    }

    fn continue_secret_work(
        &mut self,
        ports: &mut dyn AttentionPorts,
        after: AfterSecret,
        done: SecretDone,
    ) -> Result<(), AttentionFailure> {
        match (after, done) {
            (
                AfterSecret::Prepared {
                    request_id,
                    oid,
                    show,
                },
                SecretDone::Prepared(prepared),
            ) => {
                let prepared =
                    prepared.map(|secret| self.keep_prepared(ports, &request_id, oid, secret));
                self.takeover_prepared(ports, &request_id, oid, show, prepared);
                Ok(())
            }
            (
                AfterSecret::Found {
                    request_id,
                    oid,
                    show,
                    plan,
                },
                SecretDone::Found(found),
            ) => {
                self.fill_found(ports, &request_id, oid, show, &plan, found);
                Ok(())
            }
            (
                AfterSecret::Submitted {
                    oid,
                    input,
                    secret,
                    vault_login,
                    fill,
                },
                SecretDone::Submitted(outcome),
            ) => {
                let answered =
                    self.secret_submitted(ports, oid, &input, &secret, vault_login, outcome);
                if !fill {
                    return answered;
                }
                self.fill_ended(ports, &input.request_id, oid, answered.is_ok());
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn keep_prepared(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        secret: PreparedSecret,
    ) {
        if !self.is_current(request_id, oid) {
            ports.secret_cancel(&secret.handle);
            return;
        }
        let http = website_url(str_of(&secret.request, "origin"))
            .is_some_and(|url| url.scheme() == "http");
        let request = secret.request.clone();
        if let Some(pending) = self.takeover_mut(oid) {
            pending.secret = Some(secret);
            if !http {
                pending.request["secret"] = request;
            }
        }
    }

    fn takeover_prepared(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        show: Show,
        prepared: Result<(), Option<String>>,
    ) {
        match prepared {
            Ok(()) => {
                if !self.is_current(request_id, oid) {
                    return;
                }
                let Some(plan) = self.plan_fill(ports, oid) else {
                    self.show_card(ports, request_id, oid, &show);
                    return;
                };
                let work = SecretWork::Find(plan.clone());
                let after = AfterSecret::Found {
                    request_id: request_id.clone(),
                    oid,
                    show,
                    plan,
                };
                let _ = self.start_secret_work(ports, work, after);
            }
            Err(message) => {
                if !self.is_current(request_id, oid) {
                    return;
                }
                let index = self.takeover_index(request_id).expect("takeover");
                let (_, pending) = self.takeovers.remove(index);
                let result = match message {
                    Some(text) if show.tool == "submit_secret" => {
                        browser_takeover_error(Some(&text))
                    }
                    _ => browser_takeover_error(None),
                };
                self.apply_resolver(oid, pending.resolve, result);
                ports.emit_runtime_snapshot();
            }
        }
    }

    fn show_card(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        show: &Show,
    ) {
        let refuse = |registry: &mut Self, ports: &mut dyn AttentionPorts, text: String| {
            registry.resolve_pending(oid, browser_takeover_error(Some(&text)));
            registry.resolve_browser_takeover(ports, request_id, oid, "cancel", None);
        };
        let skipped = self
            .takeover_by_oid(oid)
            .and_then(|t| t.vault_skipped.clone());
        let skipped_or_none = skipped
            .clone()
            .unwrap_or_else(|| NO_PASSWORD_MANAGER.to_string());
        if ports.messaging_request_turn(&show.agent_id, &show.turn_id) {
            refuse(
                self,
                ports,
                super::registry::MESSAGING_REQUEST_CARD_REFUSED.to_string(),
            );
            return;
        }
        if get_string(&show.args, "loginId").is_some_and(|l| !l.is_empty())
            && ports.runs_turn(&show.turn_id)
        {
            refuse(
                self,
                ports,
                format!("{skipped_or_none} {ROUTINE_SAVED_LOGIN_NOT_FILLED}"),
            );
            return;
        }
        let pending = self.takeover_by_oid(oid).expect("takeover");
        let with_code = pending.secret.as_ref().is_some_and(|s| s.with_code);
        let http = pending.secret.as_ref().is_some_and(|s| {
            website_url(str_of(&s.request, "origin")).is_some_and(|url| url.scheme() == "http")
        });
        let agent_script = str_of(&pending.request, "vaultSkip") == "agent-script";
        if with_code {
            refuse(
                self,
                ports,
                format!(
                    "{skipped_or_none} Correct the call, or use request_takeover so that the user signs in."
                ),
            );
        } else if http {
            refuse(
                self,
                ports,
                format!(
                    "{skipped_or_none} On an HTTP page, CodeBot fills only a saved login. Use request_takeover so that the user signs in."
                ),
            );
        } else if agent_script {
            let skipped = skipped.unwrap_or_else(|| "undefined".to_string());
            refuse(
                self,
                ports,
                format!(
                    "{skipped} When CodeBot still does not fill the saved login, call submit_secret without loginId so that the user types the password, or use request_takeover."
                ),
            );
        } else {
            if let Some(pending) = self.takeover_mut(oid) {
                pending.shown = true;
            }
            ports.mark_needs_attention(&show.turn_id);
            let request = self.takeover_by_oid(oid).expect("takeover").request.clone();
            ports.emit(&json!({ "type": "browser-takeover-requested", "request": request }));
        }
    }

    /// `#releaseBrowserTakeover(requestId, pending)`: the user did not answer in time; the call ends, and the card stays
    /// for a late answer when the chat can take one.
    pub(super) fn release_browser_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
    ) {
        let Some(pending) = self.takeover_by_oid(oid) else {
            return;
        };
        if !self.is_current(request_id, oid) || pending.detached || pending.released.is_some() {
            return;
        }
        let answer_call = pending.resolve.clone();
        let (agent, thread, turn, tool, tab) = (
            str_of(&pending.request, "agentId").to_string(),
            str_of(&pending.request, "threadId").to_string(),
            str_of(&pending.request, "turnId").to_string(),
            str_of(&pending.params, "tool").to_string(),
            str_of(&pending.request, "tabId").to_string(),
        );
        let Some(target) = ports.late_answer_target(&agent, &thread) else {
            if let Some(pending) = self.takeover_mut(oid) {
                pending.resolve = match answer_call {
                    Resolver::Call(call) | Resolver::Expired(call) => Resolver::Expired(call),
                    other => other,
                };
            }
            self.resolve_browser_takeover(ports, request_id, oid, "cancel", None);
            return;
        };
        if let Some(pending) = self.takeover_mut(oid) {
            pending.released = Some(target);
            pending.resolve = Resolver::Noop;
        }
        ports.mark_running_for_turn(Some(&turn));
        ports.emit_runtime_snapshot();
        self.apply_resolver(
            oid,
            answer_call,
            browser_takeover_released_result(&tool, &tab),
        );
    }

    /// `#detachBrowserTakeover(requestId, pending)`: the provider stops the call before the user answered; the answer
    /// is held for the next call of the same tool in the same turn.
    pub(super) fn detach_browser_takeover(
        &mut self,
        _ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
    ) {
        let Some(pending) = self.takeover_by_oid(oid) else {
            return;
        };
        if !self.is_current(request_id, oid) || pending.detached || pending.released.is_some() {
            return;
        }
        let answer_call = pending.resolve.clone();
        let thread_id = str_of(&pending.params, "threadId").to_string();
        let turn_id = str_of(&pending.params, "turnId").to_string();
        let tool = str_of(&pending.params, "tool").to_string();
        let tab_id = str_of(&pending.request, "tabId").to_string();
        if let Some(pending) = self.takeover_mut(oid) {
            pending.detached = true;
            pending.resolve = Resolver::Hold {
                tab_id: tab_id.clone(),
                thread_id,
                turn_id,
                held: false,
            };
        }
        self.apply_resolver(
            oid,
            answer_call,
            browser_takeover_waiting_result(&tool, &tab_id),
        );
    }

    /// `respondToBrowserTakeover({ requestId, decision }, fromMember)`.
    pub fn respond_to_browser_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        decision: &str,
        from_member: bool,
    ) -> Result<(), AttentionFailure> {
        let Some(index) = self.takeover_index(request_id) else {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.takeoverInactive",
            )));
        };
        let pending = &self.takeovers[index].1;
        if pending.submitting {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.authSubmitting",
            )));
        }
        let oid = pending.oid;
        if let Some(secret) = &pending.secret {
            ports.secret_cancel(&secret.handle);
        }
        let turn = str_of(&pending.request, "turnId").to_string();
        ports.mark_running_for_turn(Some(&turn));
        if let Some(pending) = self.takeover_mut(oid) {
            if decision == "complete" {
                pending.person_completed = true;
                if from_member {
                    pending.member_completed = true;
                }
            } else {
                pending.person_cancelled = true;
            }
        }
        self.resolve_browser_takeover(ports, request_id, oid, decision, None);
        self.run_finalizers(ports);
        Ok(())
    }

    /// `respondToBrowserSecret(input, vaultCode?)`.
    pub fn respond_to_browser_secret(
        &mut self,
        ports: &mut dyn AttentionPorts,
        input: &SecretResponse,
        vault_code: Option<&str>,
    ) -> Result<(), AttentionFailure> {
        self.start_browser_secret_answer(ports, input, vault_code)
            .map(drop)
    }

    pub fn start_browser_secret_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        input: &SecretResponse,
        vault_code: Option<&str>,
    ) -> Result<Option<u64>, AttentionFailure> {
        let result = self.begin_secret_answer(ports, input, vault_code, false);
        self.run_finalizers(ports);
        result
    }

    fn begin_secret_answer(
        &mut self,
        ports: &mut dyn AttentionPorts,
        input: &SecretResponse,
        vault_code: Option<&str>,
        fill: bool,
    ) -> Result<Option<u64>, AttentionFailure> {
        let request_id = &input.request_id;
        let found = self.takeover_index(request_id).and_then(|i| {
            let pending = &self.takeovers[i].1;
            let secret = pending.secret.clone()?;
            (str_of(&pending.request, "agentId") == input.agent_id).then_some((pending.oid, secret))
        });
        let Some((oid, secret)) = found else {
            return Err(ApprovalFailure::Inactive(source_text(
                "error.backend.authRequestInactive",
            )));
        };
        if self.takeover_by_oid(oid).is_some_and(|t| t.submitting) {
            return Err(ApprovalFailure::Failed(source_text(
                "error.backend.authSubmitting",
            )));
        }
        if input.decision == "cancel" {
            ports.secret_cancel(&secret.handle);
            if let Some(pending) = self.takeover_mut(oid) {
                pending.person_cancelled = true;
            }
            self.resolve_browser_takeover(ports, request_id, oid, "cancel", None);
            return Ok(None);
        }
        if input.decision == "takeover" {
            ports.secret_cancel(&secret.handle);
            return self
                .hand_to_person(ports, oid, input, &secret)
                .map(|()| None);
        }
        let vault_login = self
            .takeover_by_oid(oid)
            .and_then(|t| t.vault_login_id.clone());
        if let Some(pending) = self.takeover_mut(oid) {
            pending.submitting = true;
        }
        let work = SecretWork::Submit {
            handle: secret.handle.clone(),
            secret: input.secret.clone(),
            vault: vault_login.is_some(),
            code: vault_code.map(str::to_string),
        };
        let after = AfterSecret::Submitted {
            oid,
            input: input.clone(),
            secret,
            vault_login,
            fill,
        };
        self.start_secret_work(ports, work, after)
    }

    fn secret_submitted(
        &mut self,
        ports: &mut dyn AttentionPorts,
        oid: u64,
        input: &SecretResponse,
        secret: &PreparedSecret,
        vault_login: Option<String>,
        outcome: Result<String, String>,
    ) -> Result<(), AttentionFailure> {
        let request_id = &input.request_id;
        let method = str_of(&secret.request, "method").to_string();
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(reason) => {
                if let Some(pending) = self.takeover_mut(oid) {
                    pending.secure_input_failed = Some(reason);
                }
                "takeover".to_string()
            }
        };
        if let Some(pending) = self.takeover_mut(oid) {
            pending.submitting = false;
        }
        if !self.is_current(request_id, oid) {
            return Ok(());
        }
        if outcome == "submitted" {
            let vault = match &vault_login {
                Some(login) => Some(format!(
                    "CodeBot filled saved login {login}; the user did not type it."
                )),
                None if input.save_to_vault && method == "password" => {
                    Some(self.save_typed_password(
                        ports,
                        oid,
                        str_of(&secret.request, "origin"),
                        &input.secret,
                    ))
                }
                None => None,
            };
            if !self.is_current(request_id, oid) {
                return Ok(());
            }
            self.resolve_browser_takeover(ports, request_id, oid, "complete", vault.as_deref());
            return Ok(());
        }
        let turn = self
            .takeover_by_oid(oid)
            .map(|t| str_of(&t.request, "turnId").to_string())
            .unwrap_or_default();
        if let Some(login) = &vault_login
            && ports.runs_turn(&turn)
        {
            let failed = self
                .takeover_by_oid(oid)
                .and_then(|t| t.secure_input_failed.clone());
            let reason = match failed.as_deref() {
                Some(text) if !text.is_empty() => format!(" {text}"),
                _ => String::new(),
            };
            self.resolve_pending(
                oid,
                browser_takeover_error(Some(&format!(
                    "CodeBot could not finish filling saved login {login}.{reason} {ROUTINE_SAVED_LOGIN_NOT_FILLED}"
                ))),
            );
            self.resolve_browser_takeover(ports, request_id, oid, "cancel", None);
            return Ok(());
        }
        self.hand_to_person(ports, oid, input, secret)
    }

    fn hand_to_person(
        &mut self,
        ports: &mut dyn AttentionPorts,
        oid: u64,
        input: &SecretResponse,
        secret: &PreparedSecret,
    ) -> Result<(), AttentionFailure> {
        ports.secret_cancel(&secret.handle);
        let method = str_of(&secret.request, "method");
        let submit = input.decision == "submit";
        let tab = {
            let pending = self.takeover_mut(oid).expect("takeover");
            pending.secret = None;
            pending.vault_login_id = None;
            if let Some(request) = pending.request.as_object_mut() {
                request.remove("vaultSkip");
            }
            if submit && input.save_to_vault && method == "password" {
                pending.vault_not_saved = true;
            }
            let shown = pending
                .request
                .get("secret")
                .filter(|s| s.is_object())
                .cloned();
            match (submit, shown) {
                (true, Some(mut shown)) => {
                    shown["requiresReload"] = json!(true);
                    pending.request["secret"] = shown;
                }
                _ => {
                    if let Some(request) = pending.request.as_object_mut() {
                        request.remove("secret");
                    }
                }
            }
            str_of(&pending.request, "tabId").to_string()
        };
        ports
            .begin_takeover(&tab)
            .map_err(|message| ApprovalFailure::Failed(message.unwrap_or_default()))?;
        if let Some(pending) = self.takeover_mut(oid) {
            pending.shown = true;
        }
        let request = self
            .takeover_by_oid(oid)
            .map(|t| t.request.clone())
            .unwrap_or(Value::Null);
        ports.emit(&json!({ "type": "browser-takeover-requested", "request": request }));
        ports.emit_runtime_snapshot();
        Ok(())
    }

    /// `#saveTypedPassword(pending, origin, password)`: the note for the agent.
    fn save_typed_password(
        &mut self,
        ports: &mut dyn AttentionPorts,
        oid: u64,
        origin: &str,
        password: &str,
    ) -> String {
        if !self.options.has_vault_items {
            return "The password was not saved: no Vault is available.".to_string();
        }
        let Some(pending) = self.takeover_by_oid(oid) else {
            return String::new();
        };
        let agent_id = str_of(&pending.request, "agentId").to_string();
        let thread_id = str_of(&pending.request, "threadId").to_string();
        let turn_id = str_of(&pending.request, "turnId").to_string();
        let arguments = pending.params["arguments"].clone();
        let args = match ports.parse_browser_tool_call("submit_secret", &arguments) {
            Ok(call) if str_of(&call, "tool") == "submit_secret" => Some(call["args"].clone()),
            _ => None,
        };
        let login_id = args
            .as_ref()
            .and_then(|a| get_string(a, "loginId"))
            .filter(|l| !l.is_empty());
        let chosen = match login_id {
            Some(login_id) if self.options.has_password_vault => {
                let logins = match ports.logins_for(origin, Some(&agent_id)) {
                    Ok(logins) => logins.map(Value::from),
                    Err(error) => error.logins.map(|logins| *logins),
                };
                logins
                    .and_then(|list| list.as_array().cloned())
                    .and_then(|list| {
                        list.into_iter()
                            .find(|l| l.get("id") == Some(&json!(login_id)))
                    })
            }
            _ => None,
        };
        let username = chosen
            .as_ref()
            .and_then(|c| get_string(c, "username"))
            .or_else(|| args.as_ref().and_then(|a| get_string(a, "username")))
            .unwrap_or("")
            .to_string();
        let agent = super::registry::vault_agent(ports, &agent_id);
        let login = json!({ "origin": origin, "username": username, "password": password });
        let saved = match ports.vault_save_login(&login, &agent) {
            Ok(saved) => saved,
            Err(_) => return "The password was not saved in the Vault.".to_string(),
        };
        let name = str_of(&saved, "name").to_string();
        if saved.get("changed") == Some(&json!(true)) {
            let key = if saved.get("created") == Some(&json!(true)) {
                "status.agent.vaultAdded"
            } else {
                "status.agent.vaultUpdated"
            };
            ports.note_vault_change(
                &agent_id,
                &thread_id,
                &turn_id,
                &text_with(key, &[("name", &name)]),
            );
        }
        format!(
            "The user saved this password in the Vault as login {} ({name}).",
            super::registry::id_text(saved.get("id").unwrap_or(&Value::Null))
        )
    }

    fn plan_fill(&mut self, ports: &mut dyn AttentionPorts, oid: u64) -> Option<FillPlan> {
        if !self.options.has_password_vault || !ports.password_vault_connected() {
            return None;
        }
        let pending = self.takeover_by_oid(oid)?;
        let secret = pending.secret.clone()?;
        let method = str_of(&secret.request, "method").to_string();
        if method == "otp" {
            return None;
        }
        let kind = if method == "password" {
            "password"
        } else {
            "totp"
        };
        let origin = str_of(&secret.request, "origin").to_string();
        let agent_id = str_of(&pending.request, "agentId").to_string();
        let arguments = pending.params["arguments"].clone();
        let parsed = ports.parse_browser_tool_call("submit_secret", &arguments);
        let args = match &parsed {
            Ok(call) if str_of(call, "tool") == "submit_secret" => Some(call["args"].clone()),
            _ => None,
        };
        let login_id = args
            .as_ref()
            .and_then(|a| get_string(a, "loginId"))
            .map(str::to_string);
        let named = |card: &str| {
            login_id
                .as_ref()
                .filter(|l| !l.is_empty())
                .map(|_| card.to_string())
        };
        if secret.agent_scripted_origin {
            self.skip_fill(oid, AGENT_SCRIPTED_ORIGIN, named("agent-script"));
            return None;
        }
        let with_code = secret.with_code;
        if !secret.vault_fillable {
            let note = if with_code {
                format!(
                    "the field target is not a password input, or the code targets are not code fields. {CODE_FIELDS}"
                )
            } else if kind == "password" {
                "the field target is not a password input.".to_string()
            } else {
                format!("the field targets are not code fields. {CODE_FIELDS}")
            };
            self.skip_fill(oid, &note, named("field-kind"));
            return None;
        }
        Some(FillPlan {
            origin,
            agent_id,
            kind,
            with_code,
            parsed: parsed.is_ok(),
            username: args
                .as_ref()
                .and_then(|a| get_string(a, "username"))
                .map(str::to_string),
            login_id,
        })
    }

    fn chosen_login(
        &mut self,
        oid: u64,
        plan: &FillPlan,
        found: Option<Found>,
    ) -> Option<(String, String, Option<String>)> {
        let Some(login) = found else {
            if let Some(pending) = self.takeover_mut(oid) {
                pending.vault_skipped = Some(
                    "CodeBot did not fill a saved login: the password manager could not be read."
                        .to_string(),
                );
                if plan.parsed {
                    pending.request["vaultSkip"] = json!("vault-unreadable");
                }
            }
            return None;
        };
        let Some(chosen) = login.chosen.clone() else {
            if login.other_account {
                self.skip_fill(
                    oid,
                    "the only saved login for this site has another username than this sign-in, so the user types the password. When the sign-in is for that saved account, call list_logins and use its loginId.",
                    None,
                );
                return None;
            }
            self.skip_fill(
                oid,
                "no saved login matches this site, or several match and the call has no loginId from list_logins.",
                login.several.then(|| "login-choice".to_string()),
            );
            return None;
        };
        if login.unknown {
            self.skip_fill(
                oid,
                &format!("no saved login for this site has the id {chosen}. Call list_logins and give the id of a login exactly as list_logins shows it, with its prefix, for example codebot:."),
                login.other_logins.then(|| "login-choice".to_string()),
            );
            return None;
        }
        let Some(secret_value) = login.secret.clone().filter(|s| !s.is_empty()) else {
            let what = if plan.kind == "password" {
                "password"
            } else {
                "authenticator key"
            };
            self.skip_fill(
                oid,
                &format!("saved login {chosen} has no {what} for this site."),
                (!login.list_unread).then(|| "no-secret".to_string()),
            );
            return None;
        };
        let code = login.code.clone().filter(|c| !c.is_empty());
        if plan.with_code && code.is_none() {
            self.skip_fill(
                oid,
                &format!("saved login {chosen} has no authenticator key for this site."),
                None,
            );
            return None;
        }
        Some((chosen, secret_value, login.code))
    }

    fn fill_found(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        show: Show,
        plan: &FillPlan,
        found: Option<Found>,
    ) {
        let open = self
            .takeover_by_oid(oid)
            .is_some_and(|t| t.secret.is_some() && !t.submitting);
        if !open || !self.is_current(request_id, oid) {
            return;
        }
        let Some((login, secret, code)) = self.chosen_login(oid, plan, found) else {
            self.show_card(ports, request_id, oid, &show);
            return;
        };
        if let Some(pending) = self.takeover_mut(oid) {
            pending.vault_login_id = Some(login);
        }
        let response = SecretResponse {
            request_id: request_id.clone(),
            agent_id: plan.agent_id.clone(),
            decision: "submit".to_string(),
            secret,
            save_to_vault: false,
        };
        if self
            .begin_secret_answer(ports, &response, code.as_deref(), true)
            .is_err()
        {
            self.fill_ended(ports, request_id, oid, false);
        }
    }

    fn fill_ended(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        answered: bool,
    ) {
        if !self.is_current(request_id, oid) {
            return;
        }
        if !answered {
            self.resolve_browser_takeover(ports, request_id, oid, "cancel", None);
            return;
        }
        let turn = self
            .takeover_by_oid(oid)
            .map(|t| str_of(&t.request, "turnId").to_string())
            .unwrap_or_default();
        ports.mark_needs_attention(&turn);
    }

    /// `skip(reason, note, { card })` of `#fillFromVault`.
    fn skip_fill(&mut self, oid: u64, note: &str, card: Option<String>) {
        if let Some(pending) = self.takeover_mut(oid) {
            pending.vault_skipped = Some(format!("CodeBot did not fill a saved login: {note}"));
            if let Some(card) = card {
                pending.request["vaultSkip"] = json!(card);
            }
        }
    }

    /// `#resolveBrowserTakeover(requestId, pending, decision, vault?)`.
    pub(super) fn resolve_browser_takeover(
        &mut self,
        ports: &mut dyn AttentionPorts,
        request_id: &Value,
        oid: u64,
        decision: &str,
        vault: Option<&str>,
    ) {
        let Some(position) = self.takeovers.iter().position(|(_, t)| t.oid == oid) else {
            return;
        };
        if let Some(secret) = &self.takeovers[position].1.secret {
            ports.secret_cancel(&secret.handle);
        }
        let turn = str_of(&self.takeovers[position].1.request, "turnId").to_string();
        ports.mark_running_for_turn(Some(&turn));
        // `#takeovers.delete(requestId)`: the callers pass the key `pending` is stored under.
        debug_assert!(self.takeovers[position].0 == *request_id);
        let (_, pending) = self.takeovers.remove(position);
        let tab = str_of(&pending.request, "tabId").to_string();
        let sign_in_missing = decision == "complete"
            && pending.member_completed
            && str_of(&pending.request, "reason") == "sign-in-blocked"
            && ports.takeover_sign_in_arrived(&tab) == Some(false);
        if !self
            .takeovers
            .iter()
            .any(|(_, t)| str_of(&t.request, "tabId") == tab)
        {
            ports.end_takeover(&tab, pending.person_completed);
        }
        ports.emit(&json!({
            "type": "browser-takeover-resolved",
            "requestId": pending.request.get("requestId").cloned().unwrap_or(Value::Null),
            "agentId": pending.request.get("agentId").cloned().unwrap_or(Value::Null),
        }));
        ports.emit_runtime_snapshot();
        let vault_note = vault.map(str::to_string).or_else(|| {
            pending
                .vault_not_saved
                .then(|| TYPED_PASSWORD_NOT_SAVED.to_string())
        });
        if let Some(released) = &pending.released
            && (decision == "complete" || pending.person_cancelled)
        {
            let key = if decision == "complete" {
                "status.agent.takeoverLateCompleted"
            } else {
                "status.agent.takeoverLateCancelled"
            };
            let late = text_with(key, &[("tabId", &tab)]);
            let notes = browser_takeover_late_notes(
                vault_note.as_deref(),
                pending.vault_skipped.as_deref(),
                sign_in_missing,
                pending.secure_input_failed.as_deref(),
            );
            let text = if notes.is_empty() {
                late
            } else {
                format!("{late}\n{notes}")
            };
            ports.send_late_answer(str_of(&pending.request, "agentId"), released, &text, None);
        }
        let result = browser_takeover_result(
            decision,
            vault_note.as_deref(),
            pending.vault_skipped.as_deref(),
            sign_in_missing,
            pending.person_cancelled,
            pending.secure_input_failed.as_deref(),
        );
        self.apply_resolver(oid, pending.resolve, result);
    }

    /// `clearBrowserTakeovers(client?)`.
    pub fn clear_browser_takeovers(
        &mut self,
        ports: &mut dyn AttentionPorts,
        client: Option<&str>,
    ) {
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if client.is_some_and(|c| pending.client != c || pending.released.is_some()) {
                continue;
            }
            self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
        }
        self.run_finalizers(ports);
    }

    /// `cancelTakeoversForMissingTabs(tabs)`.
    pub fn cancel_takeovers_for_missing_tabs(
        &mut self,
        ports: &mut dyn AttentionPorts,
        tabs: &[Value],
    ) {
        let open = |tab: &str| tabs.iter().any(|t| t.get("id") == Some(&json!(tab)));
        let entries: Vec<(Value, u64)> = self
            .takeovers
            .iter()
            .map(|(k, t)| (k.clone(), t.oid))
            .collect();
        for (key, oid) in entries {
            let Some(pending) = self.takeover_by_oid(oid) else {
                continue;
            };
            if !open(str_of(&pending.request, "tabId")) {
                self.resolve_browser_takeover(ports, &key, oid, "cancel", None);
            }
        }
        self.held_results.retain(|(_, held)| open(&held.tab_id));
        self.run_finalizers(ports);
    }
}

impl Found {
    fn not_chosen(several: bool, other_account: bool) -> Self {
        Self {
            chosen: None,
            several,
            other_account,
            secret: None,
            code: None,
            unknown: false,
            list_unread: false,
            other_logins: false,
        }
    }
}

/// What the `show` step of `surfaceBrowserTakeover` needs.
pub(super) struct Show {
    agent_id: String,
    turn_id: String,
    tool: String,
    args: Value,
    scoped: Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_tool_call_shape() {
        assert!(is_dynamic_tool_call(
            &json!({ "threadId": "t", "turnId": "u", "callId": "c", "namespace": null, "tool": "x", "arguments": {} })
        ));
        assert!(!is_dynamic_tool_call(
            &json!({ "threadId": "t", "turnId": "u", "callId": "c", "tool": "x", "arguments": {} })
        ));
        assert_eq!(held_key("a\"b", "t"), "[\"a\\\"b\",\"t\"]");
    }
}
