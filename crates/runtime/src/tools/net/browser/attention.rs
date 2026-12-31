//! [`BrowserAttention`] over the RT-A2 attention registry (`attention_approvals::registry`): the takeovers
//! (`surfaceBrowserTakeover`), the Vault flows and the Vault card fill approvals.
//!
//! The registry is synchronous over its ports, and the wiring owns it: the [`AttentionCell`] lends the registry and its
//! ports for one step at a time. A takeover that waits for the user is a queued call ([`TakeoverAnswer::Waiting`]):
//! whoever drives the registry (answers, timers, releases) hands the ended takeover calls (`take_takeover_results`) to
//! [`RegistryAttention::deliver_takeover_results`]; the steps of this module hand over their own. A dropped takeover
//! wait (the call was interrupted) runs `interrupt_takeover_call`.
//!
//! Card fills go on where the TS goes on. A held card fill approval resumes inside the decision (`pending.decide`),
//! before the registry ends that step. The wiring's ports keep the held fills ([`CardFills`]): their
//! `ApprovalPorts::tool_decided` runs [`CardFills::decided`], and their `ApprovalPorts::emit` runs
//! [`CardFills::emitted`] (a newly held approval with the request id of a held fill replaces it, as `#approvals.set`
//! does). A refused fill is answered inside the decision. An accepted one starts its Vault write there
//! ([`VaultCards::approve_card_fill`]), and goes on where that write ends, unless its call was interrupted during the
//! write (the TS write is uninterruptible, and the interrupted fiber stops right after it). The abort of a request is
//! [`RegistryAttention::abort_request`]. `69bec9a41:docs/rust-migration/status/rt-net.md` has the full order and the recorded
//! TS races (`tests/browser_card_fill.rs`).
use super::router::{
    AbortCourse, ApproveAnswer, BrowserAttention, CardVault, RequestedByPerson,
};
use crate::attention_approvals::registry::{
    AttentionPorts, AttentionRegistry, PortError, TakeoverAnswer,
};
use crate::attention_approvals::vault::{
    CardFillStart, DeleteStart, LoginList, delete_refused, login_list_answer,
};
use crate::attention_approvals::{ApprovalFailure, Decision};
use crate::attention_prompts::browser_takeover_error;
use crate::tools::ToolError;
use crate::tools::net::BoxFuture;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

/// Where the wiring keeps the attention registry and its ports.
pub trait AttentionCell: Send + Sync {
    /// Runs `f` once with the registry and its ports, one caller at a time.
    fn with_registry(&self, f: &mut dyn FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts));
    fn logins_for(
        &self,
        _origin: String,
        _agent_id: Option<String>,
    ) -> Option<BoxFuture<'static, Result<Option<Vec<Value>>, PortError>>> {
        None
    }
}

/// The Vault side of card fills (`vaultItems.cardSecret`, `cardFillApproved` and `approveCardFill`).
pub trait VaultCards: Send + Sync {
    fn card_secret(&self, card_id: &str, agent_id: &str) -> Option<Value>;
    fn card_fill_approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool;
    /// `vaultItems.approveCardFill(cardId, page, frames)` for a fill that the owner accepted. It runs inside the
    /// registry step of the decision (where the TS starts it), so it must not use the registry. As
    /// `VaultService.#change`:
    /// - The checks run here: the Vault status, the card, and the size of the new record. A failed check is the
    ///   error, and the fill fails in this step.
    /// - Otherwise the write starts, and this returns `Ok`. An abort does not stop the write (`VaultStore.update` is
    ///   uninterruptible). When it ends, call [`VaultWriteEnd::written`] once, outside any registry step: with
    ///   `Ok(changed)` once the approval is written, or with the error of a failed write. `changed` is the rest of
    ///   `#change` (`registerSecrets` and the change events: the agent event `vault-changed` and the Vault state). Do
    ///   not run it yourself: the fill runs it unless its call was interrupted during the write.
    ///
    /// `AttentionPorts::vault_approve_card_fill` is not used for card fills: it would write inside the decision.
    fn approve_card_fill(
        &self,
        card_id: &str,
        page: &str,
        frames: &[String],
        end: VaultWriteEnd,
    ) -> Result<(), ToolError>;
}

/// The rest of `VaultService.#change` after a written card fill approval: `registerSecrets` and the change events.
pub type VaultChanged = Box<dyn FnOnce() + Send>;

/// Takes the end of the Vault write that [`VaultCards::approve_card_fill`] started.
pub struct VaultWriteEnd {
    run: Arc<FillRun>,
}

impl VaultWriteEnd {
    /// The write ended: `Ok(changed)` (written) or the error of the write. Call it outside any registry step: it runs
    /// one. Inside that step, the fill goes on (`changed`, then its answer) unless its call was interrupted during
    /// the write (its request aborted, or [`CardVault::interrupt`]); then `changed` is dropped without running.
    pub fn written(self, result: Result<VaultChanged, ToolError>) {
        self.run.written(result);
    }
}

fn failure(error: ApprovalFailure) -> ToolError {
    // Every attention failure is an `Error` (or wraps one) in the TS: `String(cause)` is `Error: <message>`.
    ToolError::failed(error.message())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The takeover calls that wait for the registry, by call id. A result that comes before its waiter is kept for it.
#[derive(Default)]
struct Waiters {
    takeovers: Mutex<WaitMap>,
}

#[derive(Default)]
struct WaitMap {
    waiting: HashMap<u64, oneshot::Sender<Value>>,
    early: HashMap<u64, Value>,
}

impl Waiters {
    fn takeover(&self, call_id: u64) -> oneshot::Receiver<Value> {
        let (sender, receiver) = oneshot::channel();
        let mut map = lock(&self.takeovers);
        match map.early.remove(&call_id) {
            Some(value) => {
                let _ = sender.send(value);
            }
            None => {
                map.waiting.insert(call_id, sender);
            }
        }
        receiver
    }

    fn deliver_takeover(&self, call_id: u64, result: Value) {
        let mut map = lock(&self.takeovers);
        match map.waiting.remove(&call_id) {
            Some(sender) => {
                let _ = sender.send(result);
            }
            None => {
                map.early.insert(call_id, result);
            }
        }
    }

    fn forget_takeover(&self, call_id: u64) {
        let mut map = lock(&self.takeovers);
        map.waiting.remove(&call_id);
        map.early.remove(&call_id);
    }
}

/// The wiring's registry, and the takeover calls that wait for it.
struct Shared {
    cell: Arc<dyn AttentionCell>,
    waiters: Waiters,
}

impl Shared {
    /// One registry step; the takeover calls that it ended are delivered.
    fn step<R>(
        &self,
        mut f: impl FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts) -> R,
    ) -> Option<R> {
        let mut out = None;
        let mut ended = Vec::new();
        self.cell.with_registry(&mut |registry, ports| {
            out = Some(f(registry, ports));
            ended = registry.take_takeover_results();
        });
        for (call_id, result) in ended {
            self.waiters.deliver_takeover(call_id, result);
        }
        out
    }
}

/// The held card fill approvals, by the request id of their approval (the registry keys its approvals by request id
/// alone, as the TS `#approvals` map does). The wiring's ports keep a clone of the one given to
/// [`RegistryAttention::new`], and run:
/// - [`CardFills::decided`] in `ApprovalPorts::tool_decided`;
/// - [`CardFills::emitted`] in `ApprovalPorts::emit`.
#[derive(Clone, Default)]
pub struct CardFills(Arc<Mutex<HashMap<String, Held>>>);

/// What waits for the decision of a held approval.
enum Held {
    /// A card fill.
    Fill(Arc<FillRun>),
    /// A Vault delete: the decision goes to the call, which deletes only on `accept`.
    Delete(oneshot::Sender<String>),
}

fn fill_key(request_id: &Value) -> String {
    // The JSON text keeps `7` and `"7"` apart, as the registry's `Value` keys do.
    request_id.to_string()
}

impl CardFills {
    /// For `ApprovalPorts::tool_decided`, inside the registry step of the decision: the held approval of a card fill
    /// was decided (or cancelled). The TS `approve` resumes right there. A refused fill (another decision, or a failed
    /// Vault check) is answered here. An accepted fill starts its Vault write here ([`VaultCards::approve_card_fill`])
    /// and goes on when the write ends. The decisions of other approvals are left alone.
    pub fn decided(&self, decision: &Decision) {
        let held = lock(&self.0).remove(&fill_key(&decision.request_id));
        match held {
            Some(Held::Fill(run)) => run.decide(&decision.decision),
            Some(Held::Delete(sender)) => {
                let _ = sender.send(decision.decision.clone());
            }
            None => {}
        }
    }

    /// For `ApprovalPorts::emit`: an `approval` event holds a new approval. One with the request id of a held card fill
    /// replaced the fill's approval (`#approvals.set`): the TS never resumes that fill, and no decision reaches it.
    pub fn emitted(&self, event: &Value) {
        if event.get("type").and_then(Value::as_str) != Some("approval") {
            return;
        }
        let Some(request_id) = event.get("approval").and_then(|a| a.get("requestId")) else {
            return;
        };
        // The replaced fill waits until its call is interrupted.
        let replaced = lock(&self.0).remove(&fill_key(request_id));
        drop(replaced);
    }

    /// Holds a fill. One held with the same request id was replaced: it never goes on.
    fn hold(&self, request_id: &Value, run: Arc<FillRun>) {
        let replaced = lock(&self.0).insert(fill_key(request_id), Held::Fill(run));
        drop(replaced);
    }

    /// Holds a Vault delete. A replaced one is dropped: its call reads that as "no answer", and deletes nothing.
    fn hold_delete(&self, request_id: &Value, sender: oneshot::Sender<String>) {
        let replaced = lock(&self.0).insert(fill_key(request_id), Held::Delete(sender));
        drop(replaced);
    }

    /// Forgets the hold of a Vault delete whose call ended before its decision.
    fn forget_delete(&self, request_id: &Value) {
        let key = fill_key(request_id);
        let mut held = lock(&self.0);
        if matches!(held.get(&key), Some(Held::Delete(_))) {
            held.remove(&key);
        }
    }

    /// Forgets the hold of an interrupted fill, unless another fill holds the request id now.
    fn forget(&self, request_id: &Value, run: &Arc<FillRun>) {
        let key = fill_key(request_id);
        let forgotten = {
            let mut fills = lock(&self.0);
            match fills.get(&key) {
                Some(Held::Fill(held)) if Arc::ptr_eq(held, run) => fills.remove(&key),
                _ => None,
            }
        };
        drop(forgotten);
    }
}

/// One card fill approval of a call (`approve`), from the step that asks the owner to the answer.
struct FillRun {
    shared: Arc<Shared>,
    vault: Arc<dyn VaultCards>,
    card_id: String,
    page: String,
    frames: Vec<String>,
    approval: Arc<FillApproval>,
    /// The caller's answer (`approve_then`), given once, where the TS fill goes on.
    answer: Mutex<Option<ApproveAnswer>>,
    /// Wakes the `approve_then` that waits for the decision, once the answer was given.
    wake: Mutex<Option<oneshot::Sender<()>>>,
}

impl FillRun {
    /// The decision of the owner, inside the registry step that decides it.
    fn decide(self: &Arc<Self>, decision: &str) {
        if decision != "accept" {
            return self.refuse(Ok(false));
        }
        // `vaultItems.approveCardFill`: the checks run now, the write ends later.
        self.approval.set(FillState::Writing);
        let end = VaultWriteEnd { run: self.clone() };
        if let Err(error) = self
            .vault
            .approve_card_fill(&self.card_id, &self.page, &self.frames, end)
        {
            self.refuse(Err(error));
        }
    }

    /// The end of the Vault write: one registry step, as the TS ends the write in a task of its own (an abort comes
    /// before it or after it).
    fn written(&self, result: Result<VaultChanged, ToolError>) {
        let mut result = Some(result);
        self.shared.cell.with_registry(&mut |_, _| {
            let Some(result) = result.take() else {
                return;
            };
            if self.approval.interrupted() {
                // The interrupted TS fiber stops at the end of the uninterruptible write, before the rest of
                // `#change`; the caller that interrupted it drops the fill.
                self.approval.set(FillState::Written);
                return;
            }
            match result {
                Ok(changed) => {
                    changed();
                    self.approval.set(FillState::Written);
                    self.give(Ok(true));
                }
                Err(error) => self.refuse(Err(error)),
            }
        });
    }

    /// The fill ends without filling: declined or cancelled, or the Vault failed.
    fn refuse(&self, outcome: Result<bool, ToolError>) {
        self.approval.set(FillState::Refused {
            aborted: self.approval.cancel.is_cancelled(),
        });
        self.give(outcome);
    }

    fn give(&self, outcome: Result<bool, ToolError>) {
        let answer = lock(&self.answer).take();
        if let Some(answer) = answer {
            answer(outcome);
        }
        if let Some(wake) = lock(&self.wake).take() {
            let _ = wake.send(());
        }
    }
}

/// Where the card fill approval of one call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FillState {
    /// Nothing was decided yet.
    Open,
    /// Accepted: the Vault writes the approval.
    Writing,
    /// Accepted and written (the fill went on, or its call was interrupted during the write).
    Written,
    /// The fill ended without filling: refused, cancelled, or the Vault failed. `aborted`: the request was aborted then.
    Refused { aborted: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fill {
    state: FillState,
    /// The caller interrupted the approval ([`CardVault::interrupt`]).
    interrupted: bool,
}

/// The card fill approval of one call: where it is, for an abort or an interruption of the call.
struct FillApproval {
    fill: watch::Sender<Fill>,
    /// The request's token (`request.signal`).
    cancel: CancellationToken,
}

impl FillApproval {
    fn new(cancel: &CancellationToken) -> Self {
        Self {
            fill: watch::Sender::new(Fill {
                state: FillState::Open,
                interrupted: false,
            }),
            cancel: cancel.clone(),
        }
    }

    /// A new approval of the call.
    fn reset(&self) {
        self.fill.send_modify(|fill| {
            *fill = Fill {
                state: FillState::Open,
                interrupted: false,
            }
        });
    }

    fn set(&self, state: FillState) {
        self.fill.send_modify(|fill| fill.state = state);
    }

    /// The TS fiber of the call was interrupted: its request was aborted (the race interrupts the operation), or the
    /// caller interrupted the approval.
    fn interrupted(&self) -> bool {
        self.fill.borrow().interrupted || self.cancel.is_cancelled()
    }

    fn course(&self) -> AbortCourse {
        match self.fill.borrow().state {
            // `cancelRequest` (the abort) resumed the fill, which failed before the race saw the abort; or the fill
            // failed before the abort, and the TS answered then.
            FillState::Refused { aborted } => AbortCourse::Finish { reply: !aborted },
            // No approval, an approval that waits (the abort's `cancelRequest` would have decided one of this call),
            // or an accepted fill: the abort interrupts the operation (after a write in flight, see `interrupt`).
            FillState::Open | FillState::Writing | FillState::Written => AbortCourse::Interrupt,
        }
    }

    /// Interrupts the approval, and waits until a Vault write in flight ended: the TS interruption waits for the
    /// uninterruptible write.
    async fn interrupt(&self) {
        let mut seen = self.fill.subscribe();
        self.fill.send_modify(|fill| fill.interrupted = true);
        let _ = seen
            .wait_for(|fill| fill.state != FillState::Writing)
            .await;
    }
}

/// [`BrowserAttention`] over the registry of an [`AttentionCell`].
pub struct RegistryAttention {
    shared: Arc<Shared>,
    vault: Option<Arc<dyn VaultCards>>,
    fills: CardFills,
}

impl RegistryAttention {
    /// `vault` is `None` when the app has no Vault (`vaultItems` is null: no card fills). `fills` are the held card
    /// fills of the wiring's ports (see [`CardFills`]).
    pub fn new(
        cell: Arc<dyn AttentionCell>,
        vault: Option<Arc<dyn VaultCards>>,
        fills: CardFills,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                cell,
                waiters: Waiters::default(),
            }),
            vault,
            fills,
        }
    }

    /// The ended takeover calls of `registry.take_takeover_results()`.
    pub fn deliver_takeover_results(&self, results: Vec<(u64, Value)>) {
        for (call_id, result) in results {
            self.shared.waiters.deliver_takeover(call_id, result);
        }
    }

    /// The abort of a request: `request.signal` aborts, and the TS `handle` runs its listener
    /// `attention.cancelRequest(client, request.id, providerStoppedWaiting)`. In one registry step, this cancels the
    /// request's token `cancel` (the TS sets `signal.aborted` before the listeners run), then cancels the request.
    /// Cancel the token of a running call only here: a held card fill approval that this step decides sees the abort,
    /// and a router that sees the abort finds its `cancelRequest` done.
    pub fn abort_request(
        &self,
        client: &str,
        request_id: &Value,
        cancel: &CancellationToken,
        provider_stopped_waiting: bool,
    ) {
        self.shared.step(|registry, ports| {
            cancel.cancel();
            registry.cancel_request(ports, client, request_id, provider_stopped_waiting);
        });
    }

    /// One registry step; the takeover calls that it ended are delivered.
    fn step<R>(
        &self,
        f: impl FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts) -> R,
    ) -> Option<R> {
        self.shared.step(f)
    }

    fn defect() -> ToolError {
        ToolError::failed("The attention registry is unavailable.")
    }
}

/// Runs `interrupt_takeover_call` when a takeover wait is dropped before its result.
struct TakeoverGuard<'a> {
    shared: &'a Shared,
    call_id: u64,
    armed: bool,
}

impl Drop for TakeoverGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.shared.waiters.forget_takeover(self.call_id);
            let call_id = self.call_id;
            self.shared
                .step(|registry, ports| registry.interrupt_takeover_call(ports, call_id));
        }
    }
}

impl BrowserAttention for RegistryAttention {
    fn browser_takeover_blocks(
        &self,
        agent_id: &str,
        thread_id: &str,
        tab_id: Option<&str>,
    ) -> bool {
        self.step(|registry, _| registry.browser_takeover_blocks(agent_id, thread_id, tab_id))
            .unwrap_or(false)
    }

    fn surface_browser_takeover<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            match self
                .step(|registry, ports| registry.surface_browser_takeover(ports, client, request))
            {
                Some(TakeoverAnswer::Done(result)) => result,
                Some(TakeoverAnswer::Waiting(call_id)) => {
                    let receiver = self.shared.waiters.takeover(call_id);
                    let mut guard = TakeoverGuard {
                        shared: &self.shared,
                        call_id,
                        armed: true,
                    };
                    let result = receiver.await;
                    guard.armed = false;
                    result.unwrap_or_else(|_| browser_takeover_error(None))
                }
                None => browser_takeover_error(None),
            }
        })
    }

    fn request_vault_item<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ToolError>> {
        Box::pin(async move {
            self.step(|registry, ports| registry.request_vault_item(ports, client, request, params))
                .ok_or_else(Self::defect)?
                .map_err(failure)
        })
    }

    fn list_vault_logins<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let page = self
                .step(|registry, ports| registry.login_list_page(ports, params))
                .ok_or_else(Self::defect)?
                .map_err(failure)?;
            let (origin, agent_id) = match page {
                LoginList::Answer(answer) => return Ok(answer),
                LoginList::Page { origin, agent_id } => (origin, agent_id),
            };
            match self.shared.cell.logins_for(origin, agent_id) {
                Some(listed) => Ok(login_list_answer(listed.await)),
                None => self
                    .step(|registry, ports| registry.list_vault_logins(ports, params))
                    .ok_or_else(Self::defect)?
                    .map_err(failure),
            }
        })
    }

    fn list_vault_items<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            self.step(|registry, ports| registry.list_vault_items(ports, params))
                .ok_or_else(Self::defect)?
                .map_err(failure)
        })
    }

    fn save_vault_item<'a>(
        &'a self,
        params: &'a Value,
        requested_by_person: RequestedByPerson<'a>,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            self.step(|registry, ports| {
                registry.save_vault_item(ports, params, &mut || requested_by_person())
            })
            .ok_or_else(Self::defect)?
            .map_err(failure)
        })
    }

    fn delete_vault_item<'a>(
        &'a self,
        client: &'a str,
        request: &'a Value,
        cancel: &'a CancellationToken,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            // The owner must press approve for every delete: nothing is deleted before an `accept`.
            let (sender, receiver) = oneshot::channel();
            let mut sender = Some(sender);
            let request_id = &request["id"];
            let started = self
                .step(|registry, ports| {
                    let start = registry.delete_vault_item_start(
                        ports,
                        client,
                        request,
                        cancel.is_cancelled(),
                        params,
                    )?;
                    if let (DeleteStart::Waiting, Some(sender)) = (&start, sender.take()) {
                        self.fills.hold_delete(request_id, sender);
                    }
                    Ok::<_, ApprovalFailure>(start)
                })
                .ok_or_else(Self::defect)?
                .map_err(failure)?;
            let decision = match started {
                DeleteStart::Done(result) => return Ok(result),
                DeleteStart::Decided(decision) => decision,
                DeleteStart::Waiting => {
                    struct Forget<'a>(&'a CardFills, &'a Value);
                    impl Drop for Forget<'_> {
                        fn drop(&mut self) {
                            self.0.forget_delete(self.1);
                        }
                    }
                    let _forget = Forget(&self.fills, request_id);
                    // A dropped sender (a replaced approval) is no answer.
                    receiver.await.unwrap_or_else(|_| "cancel".to_string())
                }
            };
            if decision != "accept" {
                return Ok(delete_refused(&decision));
            }
            self.step(|registry, ports| registry.delete_vault_item_approved(ports, params))
                .ok_or_else(Self::defect)?
                .map_err(failure)
        })
    }

    fn card_vault(
        &self,
        client: &str,
        request: &Value,
        params: &Value,
        cancel: &CancellationToken,
    ) -> Option<Arc<dyn CardVault>> {
        let vault = self.vault.clone()?;
        let agent_id = params
            .get("ownerAgentId")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())?
            .to_string();
        Some(Arc::new(RegistryCardVault {
            shared: self.shared.clone(),
            fills: self.fills.clone(),
            vault,
            agent_id,
            client: client.to_string(),
            request: request.clone(),
            params: params.clone(),
            approval: Arc::new(FillApproval::new(cancel)),
        }))
    }
}

/// `cardVault(client, request, params)` of the registry.
struct RegistryCardVault {
    shared: Arc<Shared>,
    fills: CardFills,
    vault: Arc<dyn VaultCards>,
    agent_id: String,
    client: String,
    request: Value,
    params: Value,
    approval: Arc<FillApproval>,
}

/// The first step of an approval.
enum Started {
    /// Answered at once (by the caller's future, after the step).
    Done(Result<bool, ToolError>),
    /// The answer comes later: from the decision, or from the end of the Vault write.
    Waiting(oneshot::Receiver<()>),
}

/// A dropped `approve_then` before its answer (the call was interrupted): the hold is forgotten, and a Vault write in
/// flight ends without the fill.
struct DropGuard<'a> {
    fills: &'a CardFills,
    request_id: &'a Value,
    run: &'a Arc<FillRun>,
    armed: bool,
}

impl Drop for DropGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.fills.forget(self.request_id, self.run);
            self.run
                .approval
                .fill
                .send_modify(|fill| fill.interrupted = true);
        }
    }
}

impl CardVault for RegistryCardVault {
    fn secret(&self, card_id: &str) -> Option<Value> {
        self.vault.card_secret(card_id, &self.agent_id)
    }

    fn approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        self.vault.card_fill_approved(card_id, page, frames)
    }

    fn approve<'a>(
        &'a self,
        card_id: &'a str,
        page: &'a str,
        frames: &'a [String],
    ) -> BoxFuture<'a, Result<bool, ToolError>> {
        Box::pin(async move {
            let (sender, receiver) = oneshot::channel();
            let answer: ApproveAnswer = Box::new(move |outcome| {
                let _ = sender.send(outcome);
            });
            self.approve_then(card_id, page, frames, answer).await;
            // `approve_then` ended: the answer was given.
            receiver
                .await
                .unwrap_or_else(|_| Err(RegistryAttention::defect()))
        })
    }

    fn approve_then<'a>(
        &'a self,
        card_id: &'a str,
        page: &'a str,
        frames: &'a [String],
        answer: ApproveAnswer,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let request_id = &self.request["id"];
            let (wake, woken) = oneshot::channel();
            let run = Arc::new(FillRun {
                shared: self.shared.clone(),
                vault: self.vault.clone(),
                card_id: card_id.to_string(),
                page: page.to_string(),
                frames: frames.to_vec(),
                approval: self.approval.clone(),
                answer: Mutex::new(Some(answer)),
                wake: Mutex::new(Some(wake)),
            });
            let mut woken = Some(woken);
            let started = self.shared.step(|registry, ports| {
                // `request.signal?.aborted`, read in the step: an abort is a registry step too (`abort_request`).
                let aborted = self.approval.cancel.is_cancelled();
                self.approval.reset();
                let start = registry.card_fill_approve_start(
                    ports,
                    &self.client,
                    &self.request,
                    aborted,
                    &self.params,
                    card_id,
                    page,
                    frames,
                );
                match start {
                    Err(error) => Started::Done(Err(failure(error))),
                    Ok(CardFillStart::NoVault | CardFillStart::Refused) => Started::Done(Ok(false)),
                    // Decided without asking (the request was aborted): the TS goes on at once.
                    Ok(CardFillStart::Decided(decision)) if decision != "accept" => {
                        Started::Done(Ok(false))
                    }
                    // Accepted without asking (not reached for card fills: only the owner answers them). The TS
                    // starts the Vault write at once.
                    Ok(CardFillStart::Decided(_)) => {
                        run.decide("accept");
                        Started::Waiting(woken.take().expect("one start"))
                    }
                    Ok(CardFillStart::Waiting) => {
                        self.fills.hold(request_id, run.clone());
                        Started::Waiting(woken.take().expect("one start"))
                    }
                }
            });
            match started {
                None => run.give(Err(RegistryAttention::defect())),
                Some(Started::Done(outcome)) => run.give(outcome),
                Some(Started::Waiting(woken)) => {
                    let mut guard = DropGuard {
                        fills: &self.fills,
                        request_id,
                        run: &run,
                        armed: true,
                    };
                    // Given by the decision or by the end of the Vault write. A replaced approval never wakes it: the
                    // TS never resumes that fill.
                    if woken.await.is_err() {
                        std::future::pending::<()>().await;
                    }
                    guard.armed = false;
                }
            }
        })
    }

    fn on_abort(&self) -> AbortCourse {
        // In a registry step: the step of the abort (`abort_request`) has ended, and it decided a held approval of
        // this call.
        let mut course = AbortCourse::Interrupt;
        self.shared
            .cell
            .with_registry(&mut |_, _| course = self.approval.course());
        course
    }

    fn interrupt<'a>(&'a self) -> BoxFuture<'a, ()> {
        Box::pin(self.approval.interrupt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn takeover_results_reach_their_waiters_in_any_order() {
        let waiters = Waiters::default();
        waiters.deliver_takeover(2, json!("early"));
        let first = waiters.takeover(1);
        let second = waiters.takeover(2);
        waiters.deliver_takeover(1, json!("late"));
        assert_eq!(first.await.unwrap(), json!("late"));
        assert_eq!(second.await.unwrap(), json!("early"));
        let dropped = waiters.takeover(3);
        waiters.forget_takeover(3);
        assert!(dropped.await.is_err());
    }

    /// These tests never run a registry step.
    struct NoCell;

    impl AttentionCell for NoCell {
        fn with_registry(
            &self,
            _f: &mut dyn FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts),
        ) {
            unreachable!("no registry step here");
        }
    }

    /// A Vault whose checks fail.
    struct FailingVault;

    impl VaultCards for FailingVault {
        fn card_secret(&self, _card_id: &str, _agent_id: &str) -> Option<Value> {
            None
        }
        fn card_fill_approved(&self, _card_id: &str, _page: &str, _frames: &[String]) -> bool {
            false
        }
        fn approve_card_fill(
            &self,
            _card_id: &str,
            _page: &str,
            _frames: &[String],
            end: VaultWriteEnd,
        ) -> Result<(), ToolError> {
            // A failed check never ends a write.
            drop(end);
            Err(ToolError::failed("The Vault is locked."))
        }
    }

    type Answers = Arc<Mutex<Vec<Result<bool, ToolError>>>>;

    fn run(token: &CancellationToken) -> (Arc<FillRun>, Answers, oneshot::Receiver<()>) {
        let answers = Answers::default();
        let (wake, woken) = oneshot::channel();
        let answer: ApproveAnswer = {
            let answers = answers.clone();
            Box::new(move |outcome| lock(&answers).push(outcome))
        };
        let run = Arc::new(FillRun {
            shared: Arc::new(Shared {
                cell: Arc::new(NoCell),
                waiters: Waiters::default(),
            }),
            vault: Arc::new(FailingVault),
            card_id: "card-1".into(),
            page: "https://shop.example".into(),
            frames: Vec::new(),
            approval: Arc::new(FillApproval::new(token)),
            answer: Mutex::new(Some(answer)),
            wake: Mutex::new(Some(wake)),
        });
        (run, answers, woken)
    }

    #[test]
    fn held_fills_follow_the_approvals_of_the_registry() {
        let fills = CardFills::default();
        let token = CancellationToken::new();
        let count = |fills: &CardFills| lock(&fills.0).len();
        let (first, first_answers, _) = run(&token);
        let (second, second_answers, _) = run(&token);
        fills.hold(&json!(7), first.clone());
        // Another fill holds the same request id: the first is never decided.
        fills.hold(&json!(7), second.clone());
        fills.decided(&Decision {
            request_id: json!(7),
            decision: "decline".into(),
            phone: None,
        });
        assert!(lock(&first_answers).is_empty());
        assert_eq!(*lock(&second_answers), vec![Ok(false)]);
        assert_eq!(count(&fills), 0);
        let (third, _, _) = run(&token);
        fills.hold(&json!(7), third.clone());
        // Forgetting the replaced fill leaves the one that holds the id now.
        fills.forget(&json!(7), &first);
        assert_eq!(count(&fills), 1);
        // Other events, and approvals of other request ids (`"7"` is not `7`), leave it alone.
        fills.emitted(
            &json!({ "type": "agent-input-resolved", "kind": "approval", "requestId": 7 }),
        );
        fills.emitted(&json!({ "type": "approval", "approval": { "requestId": "7" } }));
        assert_eq!(count(&fills), 1);
        // A newly held approval with its request id replaced it.
        fills.emitted(&json!({ "type": "approval", "approval": { "requestId": 7 } }));
        assert_eq!(count(&fills), 0);
        // Forgetting a fill that is gone is harmless.
        fills.forget(&json!(7), &third);
    }

    #[tokio::test]
    async fn a_refused_fill_is_answered_in_its_decision() {
        let token = CancellationToken::new();
        let fills = CardFills::default();
        let (declined, answers, woken) = run(&token);
        fills.hold(&json!(7), declined.clone());
        fills.decided(&Decision {
            request_id: json!(7),
            decision: "decline".into(),
            phone: None,
        });
        assert_eq!(*lock(&answers), vec![Ok(false)]);
        assert!(woken.await.is_ok());
        assert_eq!(
            declined.approval.course(),
            AbortCourse::Finish { reply: true }
        );
        // An accepted fill whose Vault check fails is refused with the error; aborted then, nothing is answered.
        token.cancel();
        let (accepted, answers, woken) = run(&token);
        fills.hold(&json!(8), accepted.clone());
        fills.decided(&Decision {
            request_id: json!(8),
            decision: "accept".into(),
            phone: None,
        });
        assert_eq!(
            *lock(&answers),
            vec![Err(ToolError::failed("The Vault is locked."))]
        );
        assert!(woken.await.is_ok());
        assert_eq!(
            accepted.approval.course(),
            AbortCourse::Finish { reply: false }
        );
    }

    #[test]
    fn the_end_of_an_approval_sets_the_course_of_an_abort() {
        let token = CancellationToken::new();
        let approval = FillApproval::new(&token);
        assert_eq!(approval.course(), AbortCourse::Interrupt);
        for state in [FillState::Writing, FillState::Written] {
            approval.set(state);
            assert_eq!(approval.course(), AbortCourse::Interrupt);
        }
        approval.set(FillState::Refused { aborted: false });
        assert_eq!(approval.course(), AbortCourse::Finish { reply: true });
        approval.set(FillState::Refused { aborted: true });
        assert_eq!(approval.course(), AbortCourse::Finish { reply: false });
        approval.reset();
        assert_eq!(approval.course(), AbortCourse::Interrupt);
    }

    #[tokio::test]
    async fn an_interruption_waits_for_the_vault_write() {
        let token = CancellationToken::new();
        let approval = Arc::new(FillApproval::new(&token));
        // No write in flight: at once.
        approval.interrupt().await;
        assert!(approval.interrupted());
        approval.reset();
        assert!(!approval.interrupted());
        approval.set(FillState::Writing);
        let waiting = tokio::spawn({
            let approval = approval.clone();
            async move { approval.interrupt().await }
        });
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished());
        assert!(approval.interrupted());
        approval.set(FillState::Written);
        waiting.await.unwrap();
        // The abort of the request interrupts too.
        approval.reset();
        token.cancel();
        assert!(approval.interrupted());
    }

    #[tokio::test]
    async fn a_dropped_approval_is_forgotten_and_interrupted() {
        let token = CancellationToken::new();
        let fills = CardFills::default();
        let (dropped, answers, _) = run(&token);
        fills.hold(&json!(7), dropped.clone());
        drop(DropGuard {
            fills: &fills,
            request_id: &json!(7),
            run: &dropped,
            armed: true,
        });
        assert!(lock(&fills.0).is_empty());
        assert!(dropped.approval.interrupted());
        assert!(lock(&answers).is_empty());
        // A guard disarmed after the answer leaves both alone.
        let (answered, _, _) = run(&token);
        fills.hold(&json!(8), answered.clone());
        drop(DropGuard {
            fills: &fills,
            request_id: &json!(8),
            run: &answered,
            armed: false,
        });
        assert_eq!(lock(&fills.0).len(), 1);
        assert!(!answered.approval.interrupted());
    }
}
