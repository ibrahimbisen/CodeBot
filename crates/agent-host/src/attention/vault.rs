//! The Vault and the password managers of the app, as the attention registry reads them (`vaultItems` and
//! `passwordVault` of `AgentService`; `src/backend/vault-items.ts`, `src/backend/password-vault.ts`). The app gives them
//! with [`crate::AgentHost::attention`]`.set_vault` (the owner is `crates/core/src/agent_vault.rs`).
//!
//! The agent reads logins, cards and contacts through the registry, and a saved login goes into the page through the
//! secure input of the browser: the secret travels from here to the browser and never to the model.
use codebot_runtime::attention_approvals::registry::PortError;
use serde_json::Value;

pub struct VaultKey {
    pub name: String,
    pub value: String,
    pub own: bool,
}

pub trait AgentVault: Send + Sync {
    /// `vaultItems.ready()`.
    fn ready(&self) -> bool;
    /// `vaultItems.status()`: `ready`, `unavailable` or `unreadable`.
    fn status(&self) -> String;
    /// `vaultItems.listForAgent(agentId)`: `{ logins, cards, contacts }` of the items that the agent may use (no secrets).
    fn list_for_agent(&self, agent_id: &str) -> Result<Value, String>;
    /// `passwordVault.connected()`.
    fn password_connected(&self) -> bool;
    /// `passwordVault.loginsFor(origin, agentId)`: the logins of every source for the page (`None`: no source).
    fn logins_for(&self, origin: &str, agent_id: Option<&str>) -> Result<Option<Vec<Value>>, PortError>;
    /// `passwordVault.secretFor(loginId, origin, kind, agentId)`: the id carries the prefix of its source.
    fn secret_for(&self, login_id: &str, origin: &str, kind: &str, agent_id: Option<&str>) -> Result<Option<String>, PortError>;
    /// `vaultItems.save(change, agent)`: `{ id, kind, name, created }`.
    fn save(&self, change: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.saveLogin(login, agent)`: `{ id, kind, name, created, changed }`.
    fn save_login(&self, login: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.saveApiKey(apiKey, agent, only)`: `{ id, kind, name, created }`.
    fn save_api_key(&self, api_key: &Value, agent: &Value, only: bool) -> Result<Value, PortError>;
    fn api_keys(&self, _agent_id: &str) -> Vec<VaultKey> {
        Vec::new()
    }
    fn shared_api_keys(&self) -> Vec<VaultKey> {
        Vec::new()
    }
    fn remove_api_key(&self, _agent_id: &str, _name: &str) -> Result<bool, PortError> {
        Ok(false)
    }
    /// `vaultItems.addEntered(item, agent)`: `{ id, kind, name }`.
    fn add_entered(&self, item: &Value, agent: &Value) -> Result<Value, PortError>;
    /// `vaultItems.delete(id, agentId)`: the deleted item, or `None` (no such item, or an API key).
    fn delete(&self, id: &str, agent_id: &str) -> Result<Option<Value>, PortError>;
    fn card_secret(&self, _card_id: &str, _agent_id: &str) -> Option<Value> {
        None
    }
    fn card_fill_approved(&self, _card_id: &str, _page: &str, _frames: &[String]) -> bool {
        false
    }
    /// `vaultItems.approveCardFill(cardId, page, frames)`: remembers the site; no card number leaves the Vault.
    fn approve_card_fill(&self, card_id: &str, page: &str, frames: &[String]) -> Result<(), PortError>;
    /// `vaultItems.reload()`: opens a closed Vault again (a wait; call it from an async task).
    fn reload(&self) -> codebot_runtime::tools::net::BoxFuture<'_, ()>;
}
