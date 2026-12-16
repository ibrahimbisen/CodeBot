//! The Vault and the password managers of the app, as the attention registry reads them (`vaultItems` and
//! `passwordVault` of `AgentService`; `src/backend/vault-items.ts`, `src/backend/password-vault.ts`). The app gives them
//! with [`crate::AgentHost::attention`]`.set_vault` (the owner is `crates/core/src/agent_vault.rs`).
//!
//! The agent reads logins, cards and contacts through the registry, and a saved login goes into the page through the
//! secure input of the browser: the secret travels from here to the browser and never to the model.
use codebot_runtime::attention_approvals::registry::PortError;
use serde_json::Value;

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
    /// `vaultItems.reload()`: opens a closed Vault again (a wait; call it from an async task).
    fn reload(&self) -> codebot_runtime::tools::net::BoxFuture<'_, ()>;
}
