//! `createProfileClient(provider, accountId?)` (`#sideClient(provider, accountId, "profile")`) of
//! `src/backend/agent/provider-runtime.ts` (AGENT-MODEL): a fresh client of a provider that is connected, for a
//! one-shot generation (profile, side question). The caller starts it, takes its events and stops it.
//!
//! Not ported: the person accounts (`providerAccounts`: the account's environment and CLI; the runtime has none) and
//! the profile variants of the drivers (`driver.createProfileClient`: Claude, Pi, Muse; their Rust clients are not in
//! the factory yet, so each provider's normal client is made).
use super::*;

impl ProviderRuntime {
    /// The profile clients that run now.
    pub fn profile_clients(&self) -> &crate::profile::clients::ProfileClients {
        &self.profile_clients
    }

    /// `createProfileClient(provider, accountId)`.
    pub fn create_profile_client(&self, provider: &str, account_id: Option<&str>) -> Result<Arc<ClientHandle>, ProviderError> {
        self.require_provider_on(provider)?;
        let cli = {
            let state = self.state();
            if provider == "acp" && state.removing_custom_runtime {
                return Err(ProviderError::Other(text("error.provider.registryRemoveBusy")));
            }
            match state.cli.get(provider) {
                Some(cli) if state.has_client(provider) => cli.clone(),
                _ => return Err(ProviderError::Other(text("error.provider.connectBeforeProfile"))),
            }
        };
        let context = self.client_context(provider, account_id)?;
        let created = read(&self.factory).create(provider, &cli, self.request_timeout, &*context).map_err(ProviderError::Other)?;
        let client = ClientHandle::new(created, Some(self.io.clone()));
        self.describe(&client);
        Ok(client)
    }
}
