//! The own provider process of an agent (`#ownProcessFor`, `#confinedKey`, `#startConfined` of TS): an agent with an
//! added provider account, or a Workspace only agent of a confined-process provider, runs on its own CLI process. The
//! process of a Workspace only agent is confined to the agent's folders ([`crate::providers::confinement`]).
use super::*;
use crate::providers::ConfinedContext;
use crate::providers::confinement::{self as confine, LockStrategy, ProcessConfinement};
use codebot_claude::launch::ContainerPlan;

/// `OwnProcess`.
#[derive(Clone)]
pub(in crate::providers::runtime) struct OwnProcess {
    pub confinement: Option<ProcessConfinement>,
    pub account: Option<StoredAccount>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// `ProviderLock`: the level, the strategy and the container of an agent's folder lock.
pub(in crate::providers::runtime) struct ProviderLock {
    pub level: String,
    pub strategy: LockStrategy,
    pub container: Option<ContainerPlan>,
}

/// `folderInside(root, path)`.
fn folder_inside(root: &str, path: &str) -> bool {
    if path == root {
        return true;
    }
    let trimmed = root.strip_suffix(['/', '\\']).unwrap_or(root);
    path.strip_prefix(trimmed).is_some_and(|rest| rest.starts_with(['/', '\\']))
}

/// Whether two keys of an own process (`executable|version|activations|confinement|account|revision`) differ only in the
/// program.
fn same_account_and_folders(left: &str, right: &str) -> bool {
    let rest = |key: &str| key.splitn(4, '|').nth(3).map(str::to_string);
    rest(left) == rest(right)
}

impl ProviderRuntime {
    fn agent_host(&self) -> Option<Arc<AgentHost>> {
        self.host.read().unwrap_or_else(PoisonError::into_inner).upgrade()
    }

    /// `lockEnforced(agent)`.
    pub(in crate::providers::runtime) fn agent_lock_enforced(&self, agent: &Value) -> bool {
        match self.agent_host() {
            Some(host) => crate::engine_routes::workspace::lock_enforced(&host, agent),
            None => crate::engine_routes::workspace::workspace_access_enforced(agent),
        }
    }

    /// The `confinement` of `#ownProcessFor(agent)`: `workspaceWritableRoots`, `workspaceExcludedFolders` and the
    /// level and read-only folders of the agent's folder lock.
    fn agent_confinement(&self, agent: &Value) -> ProcessConfinement {
        let shared = json!(self.hooks().shared_root().to_string_lossy());
        let Some(host) = self.agent_host() else {
            let mut writable_roots = vec![agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default().to_string()];
            writable_roots.extend(strings(agent.get("additionalFolders")));
            return ProcessConfinement {
                writable_roots: writable_roots.into_iter().filter(|root| !root.is_empty()).collect(),
                excluded_folders: strings(agent.get("excludedFolders")),
                ..ProcessConfinement::default()
            };
        };
        ProcessConfinement {
            container: self.provider_lock(agent).and_then(|lock| lock.container),
            ..ProcessConfinement::of_agent(&host, agent, &shared)
        }
    }

    /// `providerLock(agent, provider, sharedRoot)`: `None` when the agent is in no locked project.
    pub(in crate::providers::runtime) fn provider_lock(&self, agent: &Value) -> Option<ProviderLock> {
        use crate::engine_routes::workspace as ws;
        let host = self.agent_host()?;
        let shared = json!(self.hooks().shared_root().to_string_lossy());
        let lock = ws::agent_folder_lock(&host, agent, &shared)?;
        let provider = provider_for_agent(agent);
        let level = lock.get("level").and_then(Value::as_str).unwrap_or_default().to_string();
        let (facts, tool) = confine::lock_facts(&provider, level == "strict");
        let strategy = confine::lock_strategy(&facts);
        let workspace = agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default().to_string();
        let container = match tool {
            Some(tool) if strategy == LockStrategy::Container && facts.enforcement == confine::Enforcement::ConfinedProcess => {
                let allowed = strings(lock.get("allowedFolders"));
                let working = ws::agent_working_directory(&host, agent).as_str().map(str::to_string).unwrap_or_else(|| workspace.clone());
                let workdir = if allowed.iter().any(|folder| folder_inside(folder, &working)) { working } else { workspace.clone() };
                let project = lock.get("projectId").and_then(Value::as_str).map(str::to_string).unwrap_or(workspace);
                Some(codebot_claude::container::plan(&tool, &project, &allowed, &strings(lock.get("readOnlyFolders")), &workdir))
            }
            _ => None,
        };
        Some(ProviderLock { level, strategy, container })
    }

    /// The refusal of `ensureAgentClient` when the agent's folder lock cannot work on this computer.
    pub(in crate::providers::runtime) fn refuse_lock(&self, agent: &Value) -> Result<(), ProviderError> {
        let Some(lock) = self.provider_lock(agent) else { return Ok(()) };
        match lock.strategy {
            LockStrategy::Refuse(reason) => {
                let provider = provider_for_agent(agent);
                Err(ProviderError::Other(confine::lock_refusal_message(reason, crate::providers::drivers::provider_name(&provider), &lock.level)))
            }
            _ => Ok(()),
        }
    }

    /// `#ownProcessFor(agent)`: `None` when the agent runs on the shared process of its provider.
    pub(in crate::providers::runtime) fn own_process_for(&self, agent: &Value) -> Option<OwnProcess> {
        let provider = provider_for_agent(agent);
        let confined = crate::status::needs_confined_process(&provider)
            && crate::status::can_confine_provider(&provider)
            && self.agent_lock_enforced(agent);
        let account = self.agent_account(agent);
        if !confined && account.is_none() {
            return None;
        }
        Some(OwnProcess { confinement: confined.then(|| self.agent_confinement(agent)), account })
    }

    /// `#confinedKey(provider, own)`.
    fn own_client_key(&self, provider: &str, own: &OwnProcess) -> String {
        let revision = own.account.as_ref().and_then(|account| self.account_setup(account)).map(|setup| setup.revision);
        let state = self.state();
        let cli = state.cli.get(provider);
        format!(
            "{}|{}|{}|{}|{}|{}",
            cli.map(|cli| cli.executable.as_str()).unwrap_or_default(),
            cli.map(|cli| cli.version.as_str()).unwrap_or_default(),
            state.activations.get(provider).copied().unwrap_or(0),
            own.confinement.as_ref().map(ProcessConfinement::key).unwrap_or_default(),
            own.account.as_ref().map(|account| account.id.as_str()).unwrap_or_default(),
            revision.unwrap_or_default(),
        )
    }

    /// Whether the agent's running own process is the one that it needs now: `None` when it has no own process.
    pub(in crate::providers::runtime) fn own_client_matches(&self, agent: &Value) -> Option<bool> {
        let agent_id = agent_id_of(agent);
        let key = lock(&self.accounts.clients).get(&agent_id)?.key.clone();
        let provider = provider_for_agent(agent);
        Some(self.own_process_for(agent).is_some_and(|own| key == self.own_client_key(&provider, &own)))
    }

    /// The account of the agent's running own process (`confined.accountId`).
    pub(in crate::providers::runtime) fn own_client_account(&self, agent_id: &str) -> Option<String> {
        lock(&self.accounts.clients).get(agent_id).map(|client| client.account_id.clone())
    }

    /// `ensureAgentClient(agent)` for an agent with an own process (`#startConfined`).
    pub(in crate::providers::runtime) async fn ensure_own_client(&self, agent: &Value, own: OwnProcess) -> Result<SharedClient, ProviderError> {
        let agent_id = agent_id_of(agent);
        let _starting = self.accounts.start_of(&agent_id).lock_owned().await;
        let provider = provider_for_agent(agent);
        let key = self.own_client_key(&provider, &own);
        let current = lock(&self.accounts.clients).get(&agent_id).map(|current| (current.key.clone(), Arc::clone(&current.client)));
        if let Some((current_key, client)) = current {
            // A new program version waits for background work; another account or other folders cannot.
            let waits = client.client.runs_background_work() && same_account_and_folders(&current_key, &key);
            if (current_key == key || waits) && !self.must_replace(&client).await {
                return Ok(self.account_client_of(&agent_id).map(|client| client.shared()).unwrap_or_else(|| client.shared()));
            }
            self.stop_agent_account_client(&agent_id).await;
        }
        let mut cli = self.state().cli.get(&provider).cloned().ok_or_else(|| named("error.provider.cliNotReady", &provider))?;
        if let Some(account) = &own.account {
            cli = self.account_cli(account, cli);
        }
        if own.account.is_some() && !self.accounts_supported(&provider) {
            return Err(named("error.provider.accountsUnsupported", &provider));
        }
        let disposals = self.state().disposals;
        let wait = self.long_start_wait(&provider);
        let mut context: Arc<dyn ProviderContext> = match &own.account {
            Some(account) => self.account_context(account)?,
            None => self.context(),
        };
        if let Some(confinement) = &own.confinement {
            if let Some(container) = &confinement.container {
                codebot_claude::container::ensure(container).await.map_err(|reason| {
                    ProviderError::Other(text_with("error.lock.containerFailed", &[("reason", Param::Text(&reason))]))
                })?;
            }
            context = Arc::new(ConfinedContext { inner: context, confinement: confinement.clone() });
        }
        let started = self.authenticate_client_in(&provider, &cli, Some(wait), context).await;
        let (client, _) = started.map_err(|error| match (error, &own.account) {
            (ProviderError::SignIn(message), Some(account)) if message == self.no_account_message(&provider) => {
                ProviderError::SignIn(self.found_signed_out(account).unwrap_or(message))
            }
            (other, _) => other,
        })?;
        if self.disposed(disposals) || self.hooks().is_stopping() {
            client.client.stop().await;
            return Err(named("error.provider.stoppedBeforeAgentProcess", &provider));
        }
        let account_id = own.account.as_ref().map(|account| account.id.clone()).unwrap_or_default();
        lock(&self.accounts.clients)
            .insert(agent_id.clone(), AccountClient { account_id, key, client: Arc::clone(&client), last_used: Instant::now() });
        self.state().compaction_modes.insert(provider.clone(), compaction_mode(&client));
        tracing::info!(
            provider = provider.as_str(),
            agent_id = agent_id.as_str(),
            confined = own.confinement.is_some(),
            account = own.account.is_some(),
            "Started an agent's own provider process."
        );
        Ok(client.shared())
    }
}

#[cfg(test)]
mod tests {
    use super::same_account_and_folders;

    #[test]
    fn only_the_program_of_an_own_process_can_wait() {
        let key = "/bin/claude|2.1.357|1|lock|work|r1";
        assert!(same_account_and_folders(key, "/bin/claude|2.1.358|2|lock|work|r1"));
        assert!(!same_account_and_folders(key, "/bin/claude|2.1.357|1|lock|other|r1"));
        assert!(!same_account_and_folders(key, "/bin/claude|2.1.357|1|wider|work|r1"));
    }
}
