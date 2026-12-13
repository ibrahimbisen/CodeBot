//! Owner: RT-WIRE3-B (was VOICE-B). The agent service side of live voice over the host: the hooks that `AgentService` gives
//! `new LiveVoice({...})` (`src/backend/agent-service.ts`), and `startLiveVoice` / `stopLiveVoice`.
//!
//! The hooks that read the host's own state are here: `agent` (the store), `reply` (`#liveVoiceReply`: the mailbox
//! delivery and `#turnAnswer`), `busy` (`drain.ownChatHold`), `answer`, `emit` (`this.emit("liveVoice", event,
//! memberId)`), `redact` (`#mcp.redact`) and `send` (`#sendUserMessage(..., relayed)`: `delivery::send_message`
//! with [`SendMessageInput::relayed`]). The three that need the provider part (AGENT-PROV) are [`LiveVoiceSeams`]
//! (the Codex profile client, the side generation and the live voice account). Until the provider part installs them
//! ([`LiveVoiceService::set_seams`]), a start answers `error.app.notReady` as the not-ready `AgentService` does, and a
//! stop does nothing.
//!
//! Every call of the engine runs on the agent thread (`host.run`), so its tasks run there too, as the TypeScript
//! engine runs on the event loop of the service.
use super::LiveVoiceRelayed;
use super::engine::{LiveVoice, LiveVoiceHooks, LiveVoiceOwner, LiveVoiceRelay, LiveVoiceReply, TokioTimers};
use crate::delivery::{SendMessageInput, send_message};
use crate::host::AgentHost;
use crate::texts::text;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock, Weak};

/// The service event of a live voice event (`AgentServiceEvents.liveVoice`: `[event, memberId | null]`).
pub const LIVE_VOICE_EVENT: &str = "liveVoice";

/// The parts of `AgentService` that live voice needs from the provider part (AGENT-PROV).
#[async_trait]
pub trait LiveVoiceSeams: Send + Sync + 'static {
    /// `#liveVoiceRelay(agent)` (AGENT-PROV): `ensureProvider("codex")` (a failure is `error.voice.live.signIn` when
    /// `signInRequired("codex")`, else the failure's cause), `#sideCodexModel()` (none: `error.provider.noModel`), and
    /// `createProfileClient("codex", #liveVoiceAccountId(agent))`: the client, the model id and its default effort.
    async fn relay(&self, host: &Arc<AgentHost>, agent: &Value) -> Result<LiveVoiceRelay, String>;
    /// `#liveVoiceSummary(agentId, prompt)` (AGENT-PROV, `generateTextWithoutTools` with a Codex profile client).
    async fn summarize(&self, host: &Arc<AgentHost>, agent_id: &str, prompt: &str) -> Result<String, String>;
    /// `providers.otherCodexAccounts(#liveVoiceAccountId(agent) ?? DEFAULT_PROVIDER_ACCOUNT_ID)` (AGENT-PROV).
    fn other_accounts(&self, host: &Arc<AgentHost>, agent_id: &str) -> bool;
}

/// The live voice part of the host: `#liveVoice` and `#liveVoiceRelayed`.
pub struct LiveVoiceService {
    host: Weak<AgentHost>,
    relayed: Arc<LiveVoiceRelayed>,
    engine: OnceLock<Arc<LiveVoice>>,
}

impl LiveVoiceService {
    pub fn new(host: &Arc<AgentHost>, relayed: Arc<LiveVoiceRelayed>) -> Arc<Self> {
        Arc::new(Self { host: Arc::downgrade(host), relayed, engine: OnceLock::new() })
    }

    pub fn ready(&self) -> bool {
        self.engine.get().is_some()
    }

    /// `#liveVoiceRelayed`.
    pub fn relayed(&self) -> &Arc<LiveVoiceRelayed> {
        &self.relayed
    }

    /// Installs the seams: the engine starts. A second call keeps the first.
    pub fn set_seams(&self, seams: Arc<dyn LiveVoiceSeams>) {
        let hooks = HostHooks { host: Weak::clone(&self.host), seams };
        if self.engine.set(LiveVoice::new(Arc::new(hooks), Arc::new(TokioTimers))).is_err() {
            tracing::warn!("The live voice seams were already set.");
        }
    }

    /// `startLiveVoice(input, voice, owner)`: `{ sessionId, sdp }`.
    pub async fn start(&self, input: Value, voice: Option<String>, owner: Value) -> Result<Value, String> {
        let (Some(host), Some(engine)) = (self.host.upgrade(), self.engine.get().cloned()) else {
            return Err(text("error.app.notReady"));
        };
        let owner = LiveVoiceOwner::from_value(&owner);
        host.run(move |_| async move { engine.start(&input, voice.as_deref(), owner).await })
            .await
            .map_err(|error| error.message)?
    }

    /// `stopLiveVoice(sessionId, memberId)`.
    pub async fn stop(&self, session_id: String, member_id: Option<String>) {
        let (Some(host), Some(engine)) = (self.host.upgrade(), self.engine.get().cloned()) else {
            return;
        };
        let _ = host.run(move |_| async move { engine.stop(&session_id, member_id.as_deref()).await }).await;
    }

    /// `this.#liveVoice?.observe(event)` in `#emit`.
    pub fn observe(&self, event: &Value) {
        if let Some(engine) = self.engine.get() {
            engine.observe(event);
        }
    }

    /// `this.#liveVoice.dispose()` at the service's stop.
    pub async fn dispose(&self) {
        if let Some(engine) = self.engine.get().cloned() {
            engine.dispose().await;
        }
    }
}

struct HostHooks {
    host: Weak<AgentHost>,
    seams: Arc<dyn LiveVoiceSeams>,
}

impl HostHooks {
    fn host(&self) -> Result<Arc<AgentHost>, String> {
        self.host.upgrade().ok_or_else(|| text("error.app.notReady"))
    }

    fn turn_answer(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> Option<String> {
        crate::conversation::turn_answer(host, agent_id, turn_id, None).ok().flatten()
    }
}

#[async_trait]
impl LiveVoiceHooks for HostHooks {
    fn agent(&self, agent_id: &str) -> Result<Value, String> {
        let host = self.host()?;
        let store = host.store().map_err(|error| error.message)?;
        store.get(agent_id).map(Value::Object).ok_or_else(|| text("error.agent.selectedGone"))
    }

    async fn relay(&self, agent: &Value) -> Result<LiveVoiceRelay, String> {
        let host = self.host()?;
        self.seams.relay(&host, agent).await
    }

    /// `#sendUserMessage({ agentId, text: relayed.shown }, sender, undefined, undefined, false, false, relayed)`:
    /// the receipt's first delivery id (none: `error.voice.live.disconnected`). The send records `relayed` for the
    /// delivery ([`super::record_relayed`]).
    async fn send(&self, agent_id: &str, relayed: Value, sender: Option<Value>) -> Result<String, String> {
        let host = self.host()?;
        let input = SendMessageInput {
            agent_id: agent_id.to_owned(),
            text: relayed.get("shown").and_then(Value::as_str).unwrap_or_default().to_owned(),
            relayed: Some(relayed),
            ..SendMessageInput::default()
        };
        let receipt = send_message(&host, input, sender, None, false).await.map_err(|error| error.message)?;
        receipt
            .pointer("/deliveries/0/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| text("error.voice.live.disconnected"))
    }

    /// `#liveVoiceReply(agentId, deliveryId)`.
    fn reply(&self, agent_id: &str, delivery_id: &str) -> Option<LiveVoiceReply> {
        let host = self.host().ok()?;
        let context = host.mailbox().with(|store| store.get_delivery(delivery_id)).ok().flatten();
        let Some(delivery) = context.as_ref().and_then(|context| context.get("delivery")) else {
            return Some(failed("The user removed the request."));
        };
        let field = |name: &str| delivery.get(name).and_then(Value::as_str);
        match field("status") {
            Some("queued" | "starting" | "running") => None,
            Some("cancelled") => Some(failed("The user cancelled the request.")),
            Some("interrupted") => Some(failed("The user stopped the agent before it finished.")),
            Some("failed") => Some(failed(field("error").unwrap_or("The agent could not finish the request."))),
            Some("completed") => {
                let turn_id = field("turnId").filter(|turn| !turn.is_empty()).map(str::to_owned);
                let answer = turn_id.as_deref().and_then(|turn| Self::turn_answer(&host, agent_id, turn));
                Some(LiveVoiceReply {
                    success: true,
                    text: answer.unwrap_or_else(|| "The agent finished and gave no answer.".into()),
                    turn_id,
                })
            }
            _ => None,
        }
    }

    /// `this.#drain.ownChatHold(agentId) !== null`.
    fn busy(&self, agent_id: &str) -> bool {
        self.host()
            .ok()
            .and_then(|host| crate::engine_routes::drain::own_chat_hold(&host, agent_id).ok())
            .is_some_and(|hold| hold.is_some())
    }

    /// `this.#store.get(agentId)?.threadId === threadId ? this.#turnAnswer(agentId, turnId) : null`.
    fn answer(&self, agent_id: &str, thread_id: &str, turn_id: &str) -> Option<String> {
        let host = self.host().ok()?;
        let agent = host.store().ok()?.get(agent_id)?;
        (agent.get("threadId").and_then(Value::as_str) == Some(thread_id))
            .then(|| Self::turn_answer(&host, agent_id, turn_id))
            .flatten()
    }

    async fn summarize(&self, agent_id: &str, prompt: &str) -> Result<String, String> {
        let host = self.host()?;
        self.seams.summarize(&host, agent_id, prompt).await
    }

    fn emit(&self, event: Value, member_id: Option<&str>) {
        if let Ok(host) = self.host() {
            host.services().agent_events().publish(LIVE_VOICE_EVENT, &json!([event, member_id]));
        }
    }

    fn redact(&self, text: &str) -> String {
        self.host().map_or_else(|_| text.to_owned(), |host| host.redact_mcp(text))
    }

    fn other_accounts(&self, agent_id: &str) -> bool {
        self.host().is_ok_and(|host| self.seams.other_accounts(&host, agent_id))
    }
}

fn failed(text: &str) -> LiveVoiceReply {
    LiveVoiceReply { success: false, text: text.to_owned(), turn_id: None }
}
