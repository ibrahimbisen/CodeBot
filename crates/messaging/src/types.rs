//! Shared types and the adapter and transport traits (`messaging-types.ts`).
//! JSON field names follow the TypeScript objects (camelCase), so values cross the bridge unchanged.
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Slack,
    Discord,
    Telegram,
    Whatsapp,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Slack => "slack",
            Platform::Discord => "discord",
            Platform::Telegram => "telegram",
            Platform::Whatsapp => "whatsapp",
        }
    }
}

/// `MessagingConnectionState` of the contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Connecting,
    Connected,
    Reconnecting,
    Paused,
    InvalidToken,
    MissingScope,
    RateLimited,
    SecretStorageUnavailable,
    Error,
    RelayUnavailable,
    Removed,
    NotLinked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageTarget {
    pub platform_channel_id: String,
    pub reply_thread_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaceKind {
    Channel,
    Private,
    Thread,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessagingPlace {
    pub id: String,
    pub name: String,
    pub kind: PlaceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MessagingPlaces {
    pub places: Vec<MessagingPlace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundQuote {
    pub author_name: String,
    pub text: String,
    pub mentioned_user_ids: Vec<String>,
    pub sent_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<InboundFile>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundMessage {
    pub dedup_key: String,
    pub platform_channel_id: String,
    pub thread_key: String,
    pub target: MessageTarget,
    pub platform_message_id: String,
    pub is_direct: bool,
    pub requires_link: bool,
    pub author_id: String,
    pub text: String,
    pub mentioned_user_ids: Vec<String>,
    pub files: Vec<InboundFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_role_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<InboundQuote>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Accept,
    Decline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionBase {
    pub token: String,
    pub actor_id: String,
    pub target: MessageTarget,
    pub platform_message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_handle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum InboundAction {
    Approval {
        decision: Decision,
        #[serde(flatten)]
        base: ActionBase,
    },
    Stop {
        #[serde(flatten)]
        base: ActionBase,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ButtonAction {
    Accept,
    Decline,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ButtonStyle {
    Primary,
    Danger,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageButton {
    pub action: ButtonAction,
    pub label: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<ButtonStyle>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MessageBody {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buttons: Option<Vec<MessageButton>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeds: Option<Vec<crate::discord::api::DiscordEmbed>>,
}

impl MessageBody {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            buttons: None,
            embeds: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusReaction {
    Received,
    Done,
    Failed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionIdentity {
    pub workspace_id: String,
    pub workspace_name: String,
    pub bot_user_id: String,
    pub app_id: String,
    pub missing_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEntry {
    pub id: String,
    pub author_name: String,
    pub text: String,
    pub sent_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<InboundFile>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HistoryFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecentMessages {
    pub messages: Vec<ContextEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `MessagingAnswerFile`: a file an agent attaches to its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerFile {
    pub name: String,
    pub path: String,
    pub mime_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UploadResult {
    pub skipped: Vec<String>,
    pub first_id: Option<String>,
}

/// Errors from an adapter call. The variants keep the data the TypeScript error classes kept.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    /// `TelegramCallError`: `code` is `telegram_<errorCode>`.
    #[error("{description}")]
    Telegram {
        error_code: i64,
        description: String,
        retry_after: Option<u64>,
    },
    /// `DiscordApiError`.
    #[error("Discord {op} failed: {code}")]
    Discord {
        op: String,
        code: String,
        retry_after_ms: Option<u64>,
    },
    /// `SlackApiError`.
    #[error("Slack {method} failed: {code}")]
    Slack { method: String, code: String },
    /// `MessagingConnectionError`: the connection must change state (`invalid_token` or `error`).
    #[error("connection {0:?}")]
    Connection(ConnectionState),
    /// `WhatsAppRefusedError`: WhatsApp refused the message, so it was not delivered. `code` is WhatsApp's error
    /// code without the `whatsapp_` prefix the TypeScript class adds.
    #[error("WhatsApp refused the message: {code}")]
    WhatsAppRefused { code: String },
    /// `WhatsAppAnswerPartlySent`: a long answer went out in parts and a later part failed with the inner error.
    #[error("A part of the WhatsApp answer was sent.")]
    WhatsAppPartlySent(Box<AdapterError>),
    #[error("{0}")]
    Other(String),
}

impl AdapterError {
    pub fn other(message: impl Into<String>) -> Self {
        AdapterError::Other(message.into())
    }
}

pub type AdapterResult<T> = Result<T, AdapterError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngressState {
    Online,
    Connecting,
    SignedOut,
    NoHost,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngressAnswer {
    pub status: u16,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "contentType"
    )]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl IngressAnswer {
    pub const OK: IngressAnswer = IngressAnswer {
        status: 200,
        content_type: None,
        body: None,
    };
    pub fn status(status: u16) -> Self {
        Self {
            status,
            content_type: None,
            body: None,
        }
    }
}

/// `IngressDelivery`: what the relay (or a direct client) hands to a transport.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum IngressDelivery {
    Slack {
        kind: SlackDeliveryKind,
        retry_num: Option<u32>,
        body: Vec<u8>,
    },
    Discord(crate::discord::api::DiscordDelivery),
    Telegram {
        bot_id: String,
        body: Vec<u8>,
        linked: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlackDeliveryKind {
    Events,
    Interactivity,
}

/// Where a transport reports to. The methods are plain functions, so an implementation usually
/// pushes the value into a channel. They may be called from any task.
pub trait TransportSink: Send + Sync {
    fn state(&self, state: ConnectionState, retry_at: Option<String>);
    fn message(&self, message: InboundMessage);
    fn take(&self, message: InboundMessage) -> BoxFuture<'static, bool> {
        self.message(message);
        Box::pin(std::future::ready(true))
    }
    fn action(&self, action: InboundAction);
    fn place_created(&self, _platform_channel_id: &str) {}
    fn renamed(&self, _workspace_name: &str) {}
}

#[async_trait]
pub trait MessagingTransport: Send + Sync {
    fn start(&self, sink: Arc<dyn TransportSink>);
    fn reconnect(&self) {}
    async fn stop(&self);
    /// Takes one delivery from the relay (or a direct client). Transports that do not take deliveries answer 503.
    async fn deliver(&self, _delivery: IngressDelivery) -> IngressAnswer {
        IngressAnswer::status(503)
    }
}

#[async_trait]
pub trait MessagingAdapter: Send + Sync {
    fn platform(&self) -> Platform;
    fn searches_history(&self) -> bool {
        false
    }
    async fn identify(&self) -> AdapterResult<ConnectionIdentity>;
    async fn post(&self, target: &MessageTarget, body: &MessageBody) -> AdapterResult<String>;
    async fn edit(
        &self,
        target: &MessageTarget,
        message_id: &str,
        body: &MessageBody,
    ) -> AdapterResult<String>;
    async fn remove(&self, _target: &MessageTarget, _message_id: &str) -> AdapterResult<()> {
        Err(AdapterError::other("remove is not supported"))
    }
    fn can_remove(&self) -> bool {
        false
    }
    async fn post_private(
        &self,
        target: &MessageTarget,
        user_id: &str,
        text: &str,
        reply_handle: Option<&str>,
    ) -> AdapterResult<()>;
    async fn react(
        &self,
        target: &MessageTarget,
        message_id: &str,
        reaction: StatusReaction,
        on: bool,
    ) -> AdapterResult<()>;
    async fn add_emoji(
        &self,
        _target: &MessageTarget,
        _message_id: &str,
        _emoji: &str,
    ) -> AdapterResult<()> {
        Err(AdapterError::other("emoji reactions are not supported"))
    }
    async fn post_answer(
        &self,
        target: &MessageTarget,
        markdown: &str,
        replace_message_id: Option<&str>,
    ) -> AdapterResult<String>;
    async fn post_embeds(
        &self,
        _target: &MessageTarget,
        _markdown: &str,
        _embeds: &[crate::discord::api::DiscordEmbed],
    ) -> AdapterResult<String> {
        Err(AdapterError::other("embeds are not supported"))
    }
    fn remember_post(&self, _target: &MessageTarget, _post_id: &str, _text: &str) {}
    async fn upload(
        &self,
        target: &MessageTarget,
        files: &[AnswerFile],
    ) -> AdapterResult<UploadResult>;
    async fn post_file_with_text(
        &self,
        _target: &MessageTarget,
        _markdown: &str,
        _file: &AnswerFile,
    ) -> AdapterResult<Option<String>> {
        Ok(None)
    }
    async fn history(
        &self,
        platform_channel_id: &str,
        thread_key: &str,
        after_id: Option<&str>,
        before_id: &str,
    ) -> AdapterResult<Vec<ContextEntry>>;
    async fn recent(
        &self,
        platform_channel_id: &str,
        thread_key: Option<&str>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> AdapterResult<RecentMessages>;
    async fn download(
        &self,
        file: &InboundFile,
        destination: &std::path::Path,
        max_bytes: u64,
    ) -> AdapterResult<()>;
    async fn author_name(&self, user_id: &str) -> AdapterResult<String>;
    async fn place_name(&self, platform_channel_id: &str) -> AdapterResult<String>;
    async fn places(&self) -> AdapterResult<MessagingPlaces>;
    async fn roles(&self) -> AdapterResult<Vec<RoleSummary>> {
        Ok(Vec::new())
    }
    fn mention(&self, user_id: &str) -> String;
    async fn join_public_places(&self) -> AdapterResult<()> {
        Ok(())
    }
    async fn join_place(&self, _platform_channel_id: &str) -> AdapterResult<()> {
        Ok(())
    }
    /// `placeId` (WhatsApp): the place id a post names may be a contact's number; this gives the chat id.
    fn place_id(&self, _place_id: &str) -> Option<String> {
        None
    }
    /// `directChat` (WhatsApp): the person and conversation of a one-to-one chat, so the service can record the
    /// post as a ping.
    fn direct_chat(&self, _target: &MessageTarget) -> Option<DirectChat> {
        None
    }
}

/// A one-to-one chat (`directChat` of the TypeScript adapter).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectChat {
    pub user_id: String,
    pub thread_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleSummary {
    pub id: String,
    pub name: String,
}

pub const CANCEL_TEXT: &str = r"^(?i:cancel|stop)$";

/// What the service gives a driver when it makes an adapter.
pub struct DriverOptions {
    pub connection_id: String,
    /// Called with an ISO time when a platform asks the client to wait longer than a few seconds.
    pub rate_limited: Arc<dyn Fn(String) + Send + Sync>,
    /// `isCurrent`: whether the service still runs this connection with this adapter (a stop, a new start or a
    /// removal makes it false for good). An adapter that opens its connection on first use (WhatsApp's) does not
    /// open it once this is false; work it started before goes on.
    pub is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl DriverOptions {
    /// Options without a service: no rate limits are reported, and the adapter is always current.
    pub fn new(connection_id: impl Into<String>) -> Self {
        Self {
            connection_id: connection_id.into(),
            rate_limited: Arc::new(|_| {}),
            is_current: Arc::new(|| true),
        }
    }
}

pub trait MessagingDriver: Send + Sync {
    fn platform(&self) -> Platform;
    fn required_credential(&self) -> &'static str;
    fn create_adapter(
        &self,
        credentials: &std::collections::HashMap<String, String>,
        options: DriverOptions,
    ) -> Result<Arc<dyn MessagingAdapter>, AdapterError>;
    fn create_transport(
        &self,
        credentials: &std::collections::HashMap<String, String>,
        identity: &ConnectionIdentity,
    ) -> Result<Arc<dyn MessagingTransport>, AdapterError>;
}
