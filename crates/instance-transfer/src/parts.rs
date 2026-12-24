//! The parts of the app behind the history, the channels, the shared skills and the webhook routines of the transfer
//! (`TransferChannelHistory`, `InstanceTransferOptions.sharedSkills` and `.webhookRoutines` in
//! `instance-transfer-service.ts` and `instance-transfer-history.ts`). Each one is optional, as in the TS: without it
//! the step is left out. The values are the TS shapes as JSON.
use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use codebot_app_services::ServiceError;
use serde_json::Value;

use crate::ports::{Outcome, TransferPreferencePort};

/// `TransferChannelHistory`: the message store of the channels and the mailbox copies of their files.
#[async_trait]
pub trait ChannelStorePort: Send + Sync {
    /// `store.messages(channelId, before?, limit?)`: the messages in order; with a `limit` the last ones.
    async fn messages(&self, channel_id: &str, limit: Option<u64>) -> Result<Vec<Value>, ServiceError>;
    /// `store.context(channelId, agentId).threadId`.
    async fn context_thread(&self, channel_id: &str, agent_id: &str) -> Result<String, ServiceError>;
    /// `mailbox.stageGeneratedCopy({ path, name, mimeType, sourcePath, ownerAgentId, ownerThreadId })`: the copy as an
    /// `AttachmentSummary`.
    async fn stage_generated_copy(&self, input: Value) -> Result<Value, ServiceError>;
    /// `mailbox.persistGeneratedAttachmentsWith(staged, "attachment.history-imported", () => store.update(
    /// store.get(channelId), { messages }))`: the staged copies and the messages are saved together.
    async fn persist_messages(&self, channel_id: &str, staged: &[String], messages: Vec<Value>) -> Result<(), ServiceError>;
    /// `mailbox.discardStagedGeneratedAttachments(staged)`.
    async fn discard_staged(&self, staged: &[String]);
}

/// One shared skill of the library (`list()`).
pub struct SharedSkill {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub version: u64,
}

/// `list()`: the skills and the ids of those that could not be read.
pub struct SharedSkillList {
    pub skills: Vec<SharedSkill>,
    pub unreadable: Vec<String>,
}

/// `options.sharedSkills`.
#[async_trait]
pub trait SharedSkillsPort: Send + Sync {
    async fn list(&self) -> Result<SharedSkillList, ServiceError>;
    /// `assigned(agentIds)`: the ids of the skills that the agents have.
    async fn assigned(&self, agent_ids: &[String]) -> Result<HashSet<String>, ServiceError>;
    /// `bundle(id, version)`: the zip of the skill.
    async fn bundle(&self, id: &str, version: u64) -> Result<Vec<u8>, ServiceError>;
    /// `add(bytes)`: adds a zip to the library.
    async fn add(&self, bytes: Vec<u8>) -> Result<(), ServiceError>;
}

/// `options.webhookRoutines` (`events.listRoutines({ owner })`, `events.saveRoutine(input)`). `owner` is an
/// `EventRoutineOwner` as JSON.
#[async_trait]
pub trait WebhookRoutinesPort: Send + Sync {
    /// The `EventRoutine`s of the owner.
    async fn list(&self, owner: Value) -> Result<Vec<Value>, ServiceError>;
    /// `SaveEventRoutineInput` in, `{ routine: { id, ... } }` out.
    async fn save(&self, input: Value) -> Result<Value, ServiceError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPin {
    pub kind: String,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberPreferences {
    pub account_id: String,
    pub server: Option<String>,
    pub agents: Vec<(String, String)>,
    pub pins: Vec<TransferPin>,
}

#[async_trait]
pub trait MemberPreferencesPort: Send + Sync {
    fn read(&self) -> Vec<MemberPreferences>;
    async fn apply(&self, preferences: MemberPreferences, owner: bool) -> Outcome<bool>;
}

#[async_trait]
pub trait WorkflowsPort: Send + Sync {
    async fn list(&self) -> Result<Vec<Value>, ServiceError>;
    async fn create(&self, input: Value) -> Result<Value, ServiceError>;
}

/// What the app adds to the service for these steps.
#[derive(Default, Clone)]
pub struct TransferParts {
    pub channel_store: Option<Arc<dyn ChannelStorePort>>,
    pub shared_skills: Option<Arc<dyn SharedSkillsPort>>,
    pub webhooks: Option<Arc<dyn WebhookRoutinesPort>>,
    pub agent_preferences: Option<Arc<dyn TransferPreferencePort>>,
    pub members: Option<Arc<dyn MemberPreferencesPort>>,
    pub workflows: Option<Arc<dyn WorkflowsPort>>,
}
