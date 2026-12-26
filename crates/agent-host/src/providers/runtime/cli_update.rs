//! `updateProviderCli(provider, install, signal, onWait)` of `src/backend/agent/provider-runtime.ts`: a newer copy of a
//! provider's CLI takes the place of the one before. The provider starts with it at once. When it does not start, the
//! caller gets the error and keeps the copy before.
use super::*;
use codebot_app_services::{Cancelled, ProviderCliInstall};
use std::path::{Path, PathBuf};

/// The install step, until an idle provider takes it.
type InstallSlot = Arc<Mutex<Option<ProviderCliInstall>>>;

impl ProviderRuntime {
    /// `updateProviderCli(provider, install, signal, onWait)`: waits while the provider works (`on_wait` once).
    pub async fn update_provider_cli(
        &self,
        provider: &str,
        install: ProviderCliInstall,
        mut cancelled: Cancelled,
        on_wait: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(), ProviderError> {
        if self.state().off.contains(provider) {
            return tokio::task::spawn_blocking(install)
                .await
                .map(|_| ())
                .map_err(|error| ProviderError::Other(error.to_string()));
        }
        let waiting_since = Instant::now();
        let mut shown = false;
        let slot: InstallSlot = Arc::new(Mutex::new(Some(install)));
        loop {
            while self.update_waits(provider, waiting_since)? {
                if !shown {
                    shown = true;
                    on_wait();
                }
                tokio::select! {
                    () = &mut cancelled => return Err(ProviderError::Other("The update was cancelled.".into())),
                    () = tokio::time::sleep(PROVIDER_RESTART_POLL) => {}
                }
            }
            let (runtime, key, slot) = (self.arc(), provider.to_string(), Arc::clone(&slot));
            let replaced = self
                .run_provider_connection_command(provider, true, move || {
                    Box::pin(async move { runtime.replace_cli(&key, &slot).await })
                })
                .await?;
            if replaced {
                return Ok(());
            }
        }
    }

    /// The look of `#awaitIdleForUpdate`: true while a turn or background work of the provider still needs its process.
    fn update_waits(&self, provider: &str, waiting_since: Instant) -> Result<bool, ProviderError> {
        if self.hooks().is_stopping() {
            return Err(ProviderError::Other(text("error.provider.closing")));
        }
        Ok(self.hooks().is_provider_busy(provider)
            || (provider != "claude" && waiting_since.elapsed() < PROVIDER_BACKGROUND_WORK_WAIT && self.runs_background_work(provider)))
    }

    pub(in crate::providers::runtime) fn runs_background_work(&self, provider: &str) -> bool {
        self.state().client(provider).is_some_and(|client| client.client.runs_background_work())
    }

    /// `#updateProviderCli(provider, install)`: false when the provider works again, so that the update waits once more.
    async fn replace_cli(&self, provider: &str, slot: &InstallSlot) -> Result<bool, ProviderError> {
        let start = self.state().provider_starts.get(provider).cloned();
        if let Some(start) = start {
            let _ = start.wait().await;
        }
        let limit_zero = text("error.provider.realtimeLimitZero");
        let (stopped_by_limit, previous_version, was_available) = {
            let state = self.state();
            let row = state.row(provider);
            let message = row.as_ref().and_then(|row| row.get("message")).and_then(Value::as_str);
            (message == Some(limit_zero.as_str()), state.cli_version(provider), row.as_ref().and_then(st::row_state) == Some("available"))
        };
        if stopped_by_limit && has_zero_realtime_limit() {
            return Err(ProviderError::Other(limit_zero));
        }
        if self.signs_in(provider) {
            return Err(ProviderError::Other(with_provider("error.provider.cliSigningIn", provider)));
        }
        if self.hooks().is_provider_busy(provider) {
            return Ok(false);
        }
        let Some(install) = lock(slot).take() else { return Ok(true) };
        self.set_provider_connection_state(provider, false);
        self.state().replacing_cli.insert(provider.to_string());
        self.hooks().on_provider_held(provider);
        crate::mailbox::record_restart_activity();
        let mut installed = false;
        let result = self.install_and_start(provider, install, &mut installed).await;
        let result = result.map_err(|cause| {
            let message = cause.message();
            let reason = if matching_source_keys(&message).is_empty() { text("error.provider.tryAgain") } else { redact_text(&message) };
            let failure = ProviderError::Other(text_with(
                "error.provider.cliUpdateFailed",
                &[("provider", Param::Text(label(provider))), ("reason", Param::Text(&reason))],
            ));
            tracing::warn!(
                provider,
                installed,
                message = shorten(&self.redact_mcp(&message)).as_str(),
                "A provider CLI did not change to its new version."
            );
            self.set_provider_connection_failure(
                provider,
                &failure,
                previous_version.as_deref(),
                Some(installed),
                !installed && was_available,
            );
            failure
        });
        self.state().replacing_cli.remove(provider);
        self.hooks().on_provider_resumed(provider);
        if result.is_err() && was_available && !self.state().has_client(provider) {
            self.schedule_restart(provider, SIGN_IN_RECHECK_DELAYS[0], true);
        }
        result?;
        self.restart_providers_of_cli(provider).await;
        Ok(true)
    }

    async fn install_and_start(
        &self,
        provider: &str,
        install: ProviderCliInstall,
        installed: &mut bool,
    ) -> Result<(), ProviderError> {
        let context = self.context();
        let previous = context.bundled_executable(provider).map(PathBuf::from).filter(|path| path.exists());
        let executable =
            tokio::task::spawn_blocking(install).await.map_err(|error| ProviderError::Other(error.to_string()))?;
        *installed = true;
        let first_install = previous.is_none_or(|previous| previous == executable);
        let cli = self.resolve_provider_cli(provider, false).await?;
        if cli.source != CliSource::Managed || Path::new(&cli.executable) != executable {
            return Err(ProviderError::Other(text("error.provider.cliSelectFailed")));
        }
        self.reload_provider_cli(provider, cli, first_install).await?;
        self.cancel_provider_restart(provider);
        let was_chosen = {
            let mut state = self.state();
            state.installed_fallback.remove(provider);
            state.installed_chosen.remove(provider)
        };
        if was_chosen && context.save_installed_cli_choice(provider, false).await.is_err() {
            tracing::warn!(provider, "The provider CLI choice did not save.");
        }
        Ok(())
    }

    /// `#reloadProviderCli(provider, cli, firstInstall)`: an error when the new CLI does not start.
    async fn reload_provider_cli(&self, provider: &str, cli: CliInfo, first_install: bool) -> Result<(), ProviderError> {
        if !self.state().has_client(provider) {
            return self.start_new_cli(provider, &cli, first_install).await;
        }
        let disposals = self.state().disposals;
        let wait = self.long_start_wait(provider);
        let version = cli.version.clone();
        let (client, account) = match self.authenticate_client(provider, &cli, Some(wait)).await {
            Ok(candidate) => candidate,
            Err(ProviderError::SignIn(message)) if message == self.no_account_message(provider) => {
                self.end_signed_out_client(provider, disposals, &version).await;
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if provider == "claude" && self.runs_background_work(provider) {
            client.client.stop().await;
            self.clear_provider_connection_state(provider);
            let mut state = self.state();
            state.environment_reload_pending.insert(provider.to_string());
            state.environment_reload_waits_since.entry(provider.to_string()).or_insert_with(Instant::now);
            return Ok(());
        }
        {
            let mut state = self.state();
            state.environment_reload_pending.remove(provider);
            state.environment_reload_waits_since.remove(provider);
        }
        self.activate_provider_client(provider, client, cli, account, false, disposals).await?;
        self.clear_provider_connection_state(provider);
        Ok(())
    }

    /// The part of `#reloadProviderCli` for a provider that does not run.
    async fn start_new_cli(&self, provider: &str, cli: &CliInfo, first_install: bool) -> Result<(), ProviderError> {
        self.clear_provider_connection_state(provider);
        self.reset_restarts(provider);
        let learned = {
            let mut state = self.state();
            state.cli.remove(provider);
            state.start_failures.remove(provider);
            state.environment_reload_pending.remove(provider);
            state.environment_reload_waits_since.remove(provider);
            state.slow_starts.remove(provider)
        };
        self.connect(
            "starting",
            vec![provider.to_string()],
            ConnectOptions {
                preserve_check_errors: true,
                notify_ready: Some(false),
                start_timeout: Some(learned.unwrap_or(self.long_start_timeout)),
                prefer_installed: Some(false),
                ..Default::default()
            },
        )
        .await?;
        let (timed_out, retries, row) = {
            let mut state = self.state();
            let timed_out = state.slow_starts.contains_key(provider);
            if let Some(learned) = learned.filter(|_| !timed_out) {
                state.slow_starts.insert(provider.to_string(), learned);
            }
            (timed_out, state.restart_timers.contains_key(provider), state.row(provider))
        };
        if first_install && timed_out {
            return Ok(());
        }
        let field = |key: &str| row.as_ref().and_then(|row| row.get(key)).and_then(Value::as_str);
        let message = field("message").unwrap_or_default();
        let shows = |key: &str| message == text(key);
        if shows("error.provider.codexStateBusy")
            || shows("error.provider.realtimeLimitZero")
            || (retries && (message == OPENCODE_INTERNAL_FAILURE || shows("error.provider.opencodeStillStarting")))
        {
            return Ok(());
        }
        if field("version") == Some(cli.version.as_str()) && matches!(field("state"), Some("available" | "sign-in-required")) {
            return Ok(());
        }
        tracing::warn!(provider, version = cli.version.as_str(), message = shorten(message).as_str(), "A new provider CLI did not start.");
        Err(ProviderError::Other(if matching_source_keys(message).is_empty() {
            text("error.provider.cliNewVersionNotStarted")
        } else {
            message.to_string()
        }))
    }

    /// The other providers that run on the same CLI (Pi) start again with the new one.
    async fn restart_providers_of_cli(&self, provider: &str) {
        for other in drivers::BUILT_IN_PROVIDERS {
            if other == provider || drivers::cli_provider(other) != provider || self.state().off.contains(other) {
                continue;
            }
            if self.state().has_client(other) {
                self.restart_when_idle(other).await;
            } else {
                let _ = self.reprobe_provider(other, false).await;
            }
        }
    }
}
