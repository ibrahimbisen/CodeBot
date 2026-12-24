//! The skills of the agents (`SkillMarketplaceService` of `src/main/skill-marketplace-service.ts` and its
//! `LocalSkillLibrary`, `src/main/local-skill-library.ts`) as the other channel groups use them.
//!
//! Owner: CATALOG (`skills`; `crates/app-catalog`). The `skills:*` channels are the owner's own. The methods here are
//! those that other groups call: CATALOG-B (`agent-marketplace-service.ts`, `agent-template-service.ts`,
//! `agent-import-service.ts`, `hermes-import-service.ts`) and PREFS (`agent:admin:*`).
//!
//! Not ready (the defaults, [`NotReadySkills`]): every call fails with [`ServiceError::not_ready`]. Values are JSON in
//! the shapes of the TS types named in the docs.
use crate::ServiceError;
use async_trait::async_trait;
use serde_json::Value;

fn not_ready<T>() -> Result<T, ServiceError> {
    Err(ServiceError::not_ready())
}

#[async_trait]
#[allow(unused_variables)]
pub trait SkillService: Send + Sync {
    /// `listInstalled(agentId): InstalledSkill[]`.
    async fn list_installed(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `listPublishable(agentId): MarketplaceAgentSkill[]`.
    async fn list_publishable(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `listTemplateSkills(agentId): AgentTemplateSkill[]`.
    async fn list_template_skills(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `installVersion({ agentId, skillId, versionId }): InstalledSkill`. `accept_update` is true when the user saw the
    /// file changes of a community skill update and confirmed them.
    async fn install_version(&self, agent_id: &str, skill_id: &str, version_id: &str, accept_update: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// Saves the installed skills of an agent (the lock and the skill folders) before a change that may fail. The answer
    /// is a token for [`restore_skills`](Self::restore_skills) or [`discard_skills_snapshot`](Self::discard_skills_snapshot).
    async fn snapshot_skills(&self, agent_id: &str) -> Result<String, ServiceError> {
        not_ready()
    }

    /// Puts the saved skills back and deletes the snapshot.
    async fn restore_skills(&self, agent_id: &str, token: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// Deletes a snapshot that is not needed.
    async fn discard_skills_snapshot(&self, token: &str) {}

    /// `uninstall({ agentId, skillId })`.
    async fn uninstall(&self, agent_id: &str, skill_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `installLocal({ agentId, skillId, revision }): InstalledSkill`.
    async fn install_local(&self, agent_id: &str, skill_id: &str, revision: u64) -> Result<Value, ServiceError> {
        not_ready()
    }

    // The skill channels of `agentAdmin` (PREFS: `agent:admin:install-skill`, `uninstall-skill`, `set-skill-enabled`,
    // `read-github-skills`; `list-skills` calls `list_installed`). The inputs are the decoded TS inputs.

    /// `install(input: InstallSkillInput): InstalledSkill` (`{ agentId, skillId, versionId?, replaceModified? }`).
    async fn install(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `uninstall(input: UninstallSkillInput)` with all its fields (`{ agentId, skillId, removeModified? }`).
    async fn uninstall_input(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `setEnabled(input: SetEnabledSkillInput): InstalledSkill` (`{ agentId, skillId, enabled }`).
    async fn set_enabled(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `readGithub(link): GithubSkillSource`.
    async fn read_github(&self, link: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listInstalledForChatTags(agentId, { problems }): InstalledSkill[]` (AGENT-STORE: `agent:list-installed-skills`):
    /// the managed skills, the folder skills (with a problem only when `problems`), the enabled locked skills and the
    /// home folder skills, by name.
    async fn list_installed_for_chat_tags(&self, agent_id: &str, problems: bool) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    // The local skill library (`requireLocalLibrary()`: each call fails with `error.skill.localLibraryUnavailable`
    // when the app has no library).

    /// `requireLocalLibrary().list(): MarketplaceSkillDetail[]`.
    async fn library_list(&self) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `requireLocalLibrary().listWithUnreadable()`: `{ skills, unreadable: [{ skillId, error }] }`.
    async fn library_listing(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `requireLocalLibrary().create(agentId, sourcePath): MarketplaceSkillDetail` (`sourcePath`: a folder relative to
    /// the agent's workspace, `/` separated).
    async fn library_create(&self, agent_id: &str, source_path: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `requireLocalLibrary().revise(agentId, id, expectedRevision, sourcePath): MarketplaceSkillDetail`.
    async fn library_revise(
        &self,
        agent_id: &str,
        id: &str,
        expected_revision: u64,
        source_path: &str,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `requireLocalLibrary().bundle(id, revision): Uint8Array` (the zip of the revision).
    async fn library_bundle(&self, id: &str, revision: u64) -> Result<Vec<u8>, ServiceError> {
        not_ready()
    }

    /// `requireLocalLibrary().withdraw(id, revision)`.
    async fn library_withdraw(&self, id: &str, revision: u64) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `localSkillLearner(skills).read(skillId)` (`src/main/local-skill-learner.ts`): `{ description, instructions,
    /// revision }` of the skill's latest revision. GAPS2.
    async fn learner_read(&self, skill_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `localSkillLearner(skills).save(agentId, draft)`: makes or revises the skill, installs it for the agent and
    /// answers the `SkillConversationEvent` `{ action, skillId, revision, skillName }`. `draft` is a
    /// `LearnedSkillDraft`: `{ action: "create", name, description, instructions }` or `{ action: "update", skillId,
    /// expectedRevision, description, instructions }`. GAPS2.
    async fn learner_save(&self, agent_id: &str, draft: Value) -> Result<Value, ServiceError> {
        not_ready()
    }
}

/// The skills before their owner installs them.
pub struct NotReadySkills;

impl SkillService for NotReadySkills {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_methods_are_methods_of_the_typescript_services() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/");
        let marketplace = std::fs::read_to_string(format!("{root}skill-marketplace-service.ts")).unwrap();
        for name in [
            "listInstalled",
            "listPublishable",
            "listTemplateSkills",
            "installVersion",
            "uninstall",
            "installLocal",
            "install",
            "setEnabled",
            "readGithub",
            "listInstalledForChatTags",
        ] {
            assert!(marketplace.contains(&format!("  {name}(")), "{name}");
        }
        let library = std::fs::read_to_string(format!("{root}local-skill-library.ts")).unwrap();
        for name in ["list", "create", "revise", "bundle", "withdraw"] {
            assert!(library.contains(&format!("  {name}(")), "{name}");
        }
    }

    #[tokio::test]
    async fn the_not_ready_skills_refuse() {
        assert_eq!(NotReadySkills.list_installed("a").await, Err(ServiceError::not_ready()));
        assert_eq!(NotReadySkills.library_withdraw("s", 1).await, Err(ServiceError::not_ready()));
    }
}
