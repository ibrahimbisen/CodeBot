use super::vault::AgentVault;
use crate::host::AgentHost;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::browser::attention::{VaultCards, VaultChanged, VaultWriteEnd};
use serde_json::Value;
use std::sync::{Arc, Weak};

pub(super) struct HostCards(pub(super) Weak<AgentHost>);

impl HostCards {
    fn vault(&self) -> Option<Arc<dyn AgentVault>> {
        self.0.upgrade()?.attention().vault().filter(|vault| vault.ready())
    }
}

impl VaultCards for HostCards {
    fn card_secret(&self, card_id: &str, agent_id: &str) -> Option<Value> {
        self.vault()?.card_secret(card_id, agent_id)
    }

    fn card_fill_approved(&self, card_id: &str, page: &str, frames: &[String]) -> bool {
        self.vault().is_some_and(|vault| vault.card_fill_approved(card_id, page, frames))
    }

    fn approve_card_fill(&self, card_id: &str, page: &str, frames: &[String], end: VaultWriteEnd) -> Result<(), ToolError> {
        let vault = self.vault().ok_or_else(|| ToolError::failed("The Vault is not open."))?;
        let (card_id, page, frames) = (card_id.to_string(), page.to_string(), frames.to_vec());
        std::thread::spawn(move || {
            let written = vault.approve_card_fill(&card_id, &page, &frames);
            end.written(written.map(|()| Box::new(|| {}) as VaultChanged).map_err(|error| ToolError::failed(error.message)));
        });
        Ok(())
    }
}
