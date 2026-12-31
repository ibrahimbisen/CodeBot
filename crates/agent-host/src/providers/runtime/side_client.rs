//! `createProfileClient(provider, accountId?)` (`#sideClient(provider, accountId, "profile")`) of
//! `src/backend/agent/provider-runtime.ts` (AGENT-MODEL): a fresh client of a provider that is connected, for a
//! one-shot generation (profile, side question). The caller starts it, takes its events and stops it.
//!
//! The variants of the drivers (`driver.createProfileClient`, `driver.createMediaClient`) come from
//! [`ClientFactory::create_profile`] and [`ClientFactory::create_media`].
use super::*;

impl ProviderRuntime {
    /// The profile clients that run now.
    pub fn profile_clients(&self) -> &crate::profile::clients::ProfileClients {
        &self.profile_clients
    }

    /// `createProfileClient(provider, accountId)`.
    pub fn create_profile_client(&self, provider: &str, account_id: Option<&str>) -> Result<Arc<ClientHandle>, ProviderError> {
        self.side_client(provider, account_id, false)
    }

    /// `createMediaClient(provider, accountId)`: the client of a turn that makes a picture or a video.
    pub fn create_media_client(&self, provider: &str, account_id: Option<&str>) -> Result<Arc<ClientHandle>, ProviderError> {
        self.side_client(provider, account_id, true)
    }

    fn side_client(&self, provider: &str, account_id: Option<&str>, media: bool) -> Result<Arc<ClientHandle>, ProviderError> {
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
        let (context, cli) = match self.stored_account(provider, account_id) {
            Some(account) => (self.account_context(&account)?, self.account_cli(&account, cli)),
            None => (self.context(), cli),
        };
        let factory = read(&self.factory);
        let created = if media {
            factory.create_media(provider, &cli, self.request_timeout, &*context)
        } else {
            factory.create_profile(provider, &cli, self.request_timeout, &*context)
        };
        let client = ClientHandle::new(created.map_err(ProviderError::Other)?, Some(self.io.clone()));
        self.describe(&client, &cli);
        Ok(client)
    }

    pub fn side_codex_home(&self, account_id: Option<&str>) -> Result<std::path::PathBuf, ProviderError> {
        let context = self.client_context("codex", account_id)?;
        let mut environment = context.agent_environment();
        environment.extend(context.provider_environment("codex"));
        environment.extend(context.account_environment());
        Ok(crate::codex_commands::codex_home(&environment))
    }
}
