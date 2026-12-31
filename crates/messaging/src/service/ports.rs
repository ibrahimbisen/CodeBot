//! What the Rust messaging service needs from the rest of the app, and the values that cross.
//!
//! The service loop (`engine.rs`) runs in Rust; the agent threads, the agents, the credential file and the relay
//! links are still TypeScript. [`ServicePorts`] is that seam: in the app it is [`super::bridge::BridgePorts`] (a call
//! goes to the TypeScript service as an event and comes back as `messaging:service.reply`); the tests use fakes.
//! Field names follow the TypeScript objects (camelCase), so the values cross the bridge unchanged.
use crate::store::{
    AllowedRole, ConnectionChanges, ConnectionRecord, Link, MessagingStore, Ping, PingInput,
    StoreError,
};
use crate::types::{AnswerFile, Decision, InboundFile, Platform};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// A port call failed (the TypeScript side threw, or the bridge is gone).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PortError(pub String);

pub type PortResult<T> = Result<T, PortError>;

fn port_error(error: StoreError) -> PortError {
    PortError(error.to_string())
}

/// `replyTo` of `MessagingOrigin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplyTo {
    pub author_name: String,
    pub text: String,
    pub sent_at: String,
}

/// `MessagingOrigin` (mailbox-store.ts): who wrote the message a turn answers. `linkId` is absent in a receive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Origin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_id: Option<String>,
    pub author_id: String,
    pub author_name: String,
    pub platform_message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
}

/// `MessagingReceiveInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveInput {
    pub connection_id: String,
    pub agent_id: String,
    pub platform_channel_id: String,
    pub thread_key: String,
    pub is_direct: bool,
    pub title: String,
    pub text: String,
    pub source_paths: Vec<String>,
    pub origin: Origin,
    pub idempotency_key: String,
}

/// `MessagingReceiveResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ReceiveResult {
    #[serde(rename_all = "camelCase")]
    Queued {
        link: Link,
        delivery_id: String,
        waiting: bool,
    },
    Duplicate,
    Busy {
        link: Link,
    },
}

/// `MessagingDiscordMention`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscordMention {
    pub connection_id: String,
    pub server_name: String,
    pub channel_id: String,
    pub channel_name: String,
    pub message_id: String,
    pub author_id: String,
    pub author_name: String,
    pub author_role_ids: Vec<String>,
    pub text: String,
    pub files: Vec<InboundFile>,
    pub received_at: String,
}

/// `MessagingTelegramMention`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramMention {
    pub connection_id: String,
    pub chat_name: String,
    pub chat_id: String,
    pub thread_key: String,
    pub message_id: String,
    pub author_id: String,
    pub author_name: String,
    pub text: String,
    pub received_at: String,
}

/// `MessagingSlackMention`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackMention {
    pub connection_id: String,
    pub workspace_name: String,
    pub channel_id: String,
    pub channel_name: String,
    pub message_id: String,
    pub thread_id: String,
    pub author_id: String,
    pub author_name: String,
    pub text: String,
    pub files: Vec<InboundFile>,
    pub received_at: String,
}

/// A first message in a place: the workflows of the platform may take it (`workflowMention`,
/// `workflowTelegramMention`, `slackWorkflowMention` of messaging-threads.ts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "lowercase")]
pub enum Mention {
    Discord(DiscordMention),
    Telegram(TelegramMention),
    Slack(SlackMention),
}

/// `MessagingMentionResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MentionResult {
    None,
    Started,
    Skipped,
}

/// `teammateRequest` of messaging-threads.ts: the conversation a teammate works for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeammateRequest {
    pub link: Link,
    pub origin: Origin,
}

/// The part of `AgentSummary` the service reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
}

/// `AgentApproval` (ipc-approvals.ts), the fields the service reads. `requestId` is a string or a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub request_id: Value,
    pub agent_id: String,
    pub turn_id: String,
    pub kind: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Only the owner may answer (a chat app never can): the post has a text and no buttons.
    #[serde(default)]
    pub owner_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnStatusWire {
    Completed,
    Failed,
    Interrupted,
}

/// `MessagingActivity` of messaging-threads.ts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Activity {
    #[serde(rename_all = "camelCase")]
    Started {
        link: Link,
        turn_id: String,
        origin: Option<Origin>,
        follow_up: bool,
        teammate_request: bool,
    },
    #[serde(rename_all = "camelCase")]
    Finished {
        link: Link,
        turn_id: Option<String>,
        status: TurnStatusWire,
        origin: Option<Origin>,
        follow_up: bool,
        teammate_request: bool,
        answer: Option<String>,
        files: Vec<AnswerFile>,
        #[serde(default)]
        reason: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Cancelled { link: Link, origin: Origin },
    #[serde(rename_all = "camelCase")]
    Progress {
        link: Link,
        turn_id: String,
        origin: Origin,
        text: String,
    },
}

impl Activity {
    pub fn link(&self) -> &Link {
        match self {
            Activity::Started { link, .. }
            | Activity::Finished { link, .. }
            | Activity::Cancelled { link, .. }
            | Activity::Progress { link, .. } => link,
        }
    }

    pub fn origin(&self) -> Option<&Origin> {
        match self {
            Activity::Started { origin, .. } | Activity::Finished { origin, .. } => origin.as_ref(),
            Activity::Cancelled { origin, .. } | Activity::Progress { origin, .. } => Some(origin),
        }
    }
}

/// What the service asks of the TypeScript side. Every call may fail with a [`PortError`].
#[async_trait]
pub trait ServicePorts: Send + Sync {
    /// `threads.receive`: hands a platform message to the agent of the conversation.
    async fn receive(&self, input: &ReceiveInput) -> PortResult<ReceiveResult>;
    /// `threads.stop`: stops the turns that answer this author in the conversation. True when one stopped.
    async fn stop_link(&self, link_id: &str, author_id: &str) -> PortResult<bool>;
    /// `threads.workflowMention` / `workflowTelegramMention` / `slackWorkflowMention`.
    async fn mention(&self, mention: &Mention) -> PortResult<MentionResult>;
    /// `threads.received`: a delivery with this idempotency key reached the agent before.
    async fn received(&self, idempotency_key: &str) -> PortResult<bool>;
    /// `threads.isPending`: the message still waits for or runs its turn.
    async fn is_pending(&self, link_id: &str, platform_message_id: &str) -> PortResult<bool>;
    /// `threads.runningOrigin(linkId)?.origin`.
    async fn running_origin(&self, link_id: &str) -> PortResult<Option<Origin>>;
    /// `threads.teammateRequest`.
    async fn teammate_request(
        &self,
        agent_id: &str,
        turn_id: &str,
    ) -> PortResult<Option<TeammateRequest>>;
    /// `threads.awaitsTeammate`.
    async fn awaits_teammate(&self, link_id: &str) -> PortResult<bool>;
    /// `agents.listAgents()` (ids and names).
    async fn agents(&self) -> PortResult<Vec<AgentInfo>>;
    /// `agents.respondToApproval`.
    async fn respond_to_approval(&self, request_id: &Value, decision: Decision) -> PortResult<()>;
    /// `credentials.get`: the stored values of a connection (a direct connection's have no token).
    async fn credentials(&self, connection_id: &str)
    -> PortResult<Option<HashMap<String, String>>>;
    /// `credentials.set`.
    async fn set_credentials(
        &self,
        connection_id: &str,
        values: &HashMap<String, String>,
    ) -> PortResult<()>;
    /// Ends the relay link of a connection whose token or bot is gone (`telegramApp.unlink`, `discordConnect.unlink`,
    /// Slack `connect.unlink`).
    async fn unlink(&self, platform: Platform, workspace_id: &str) -> PortResult<()>;
    /// `threads.noteUndelivered`: the conversation's agent learns that its WhatsApp answer did not arrive.
    async fn note_undelivered(&self, link_id: &str, text: &str) -> PortResult<()>;
    /// `redactPostText` of `@codebot/logging` on each text (the secrets the app registered, and key formats).
    async fn redact_post_texts(&self, texts: &[String]) -> PortResult<Vec<String>>;
    /// `redactText` of `@codebot/logging`.
    async fn redact_text(&self, text: &str) -> PortResult<String>;
}

/// The settings of a connection that change what the service posts. Only WhatsApp has them (the number's settings
/// in `whatsapp-connect.ts`); its driver registers them with [`super::drivers::DriverRegistry::register`]. The
/// other platforms use [`NoConnectionHooks`].
pub trait ConnectionHooks: Send + Sync {
    /// `workingMessage(connectionId) === false`: no status post, only the answer.
    fn without_status_post(&self, _connection_id: &str) -> bool {
        false
    }
    /// `postsAsOwner(connectionId, place)`: the place gets no status texts at the end.
    fn quiet_end(&self, _connection_id: &str, _platform_channel_id: &str) -> bool {
        false
    }
    /// `statusReactions(connectionId) !== false`.
    fn status_reactions(&self, _connection_id: &str) -> bool {
        true
    }
}

pub struct NoConnectionHooks;

impl ConnectionHooks for NoConnectionHooks {}

/// What the loop reads and writes of the messaging tables. In the app the TypeScript side owns `codebot.db` (one
/// writer at a time), so [`super::bridge::BridgePorts`] answers these over the bridge from its store; any
/// [`MessagingStore`] (the memory store, `DbMessagingStore` once the Rust db host owns the file) is one too.
#[async_trait]
pub trait LoopStore: Send + Sync {
    async fn connection(&self, connection_id: &str) -> PortResult<Option<ConnectionRecord>>;
    async fn update_connection(
        &self,
        connection_id: &str,
        changes: &ConnectionChanges,
    ) -> PortResult<()>;
    async fn allowed_roles(&self, connection_id: &str) -> PortResult<Vec<AllowedRole>>;
    async fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> PortResult<Option<Link>>;
    async fn link_for_thread(&self, thread_id: &str) -> PortResult<Option<Link>>;
    async fn pings(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> PortResult<Vec<Ping>>;
    async fn save_pings(&self, input: &PingInput) -> PortResult<()>;
}

#[async_trait]
impl<T: MessagingStore + ?Sized> LoopStore for T {
    async fn connection(&self, connection_id: &str) -> PortResult<Option<ConnectionRecord>> {
        MessagingStore::try_connection(self, connection_id).map_err(port_error)
    }
    async fn update_connection(
        &self,
        connection_id: &str,
        changes: &ConnectionChanges,
    ) -> PortResult<()> {
        MessagingStore::update_connection(self, connection_id, changes.clone());
        Ok(())
    }
    async fn allowed_roles(&self, connection_id: &str) -> PortResult<Vec<AllowedRole>> {
        MessagingStore::try_allowed_roles(self, connection_id).map_err(port_error)
    }
    async fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> PortResult<Option<Link>> {
        MessagingStore::try_link_by_key(self, connection_id, platform_channel_id, thread_key)
            .map_err(port_error)
    }
    async fn link_for_thread(&self, thread_id: &str) -> PortResult<Option<Link>> {
        Ok(MessagingStore::link_for_thread(self, thread_id))
    }
    async fn pings(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> PortResult<Vec<Ping>> {
        MessagingStore::try_pings(self, connection_id, platform_channel_id, thread_key)
            .map_err(port_error)
    }
    async fn save_pings(&self, input: &PingInput) -> PortResult<()> {
        MessagingStore::save_pings(self, input);
        Ok(())
    }
}
