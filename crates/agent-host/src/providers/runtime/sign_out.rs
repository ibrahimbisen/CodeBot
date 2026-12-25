//! `signOutProvider(provider)` of `src/backend/agent/provider-runtime.ts` with `ProviderAccounts.signOutDefault`: the
//! provider's own sign-out command (`driver.signOut`, `homeSupport(provider).signOut`) on the app's CLI, then the
//! signed-out client stops (`#endSignedOutClient`). Muse: `muse logout`; Antigravity and Copilot: the ACP sign-out;
//! Mistral: the ACP `_auth/signOut`; Devin: `devin auth logout`.
use super::sign_in as si;
use super::*;

/// `signOut.timeoutMs`.
const SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(30);

/// `ProviderCliCommand` of a sign-out: the arguments and variables, or the ACP sign-out (`acpLogout`).
enum SignOutCommand {
    Cli { argv: &'static [&'static str], env: Vec<(String, String)> },
    Acp,
}

/// `ProviderAccounts.signOutCommand(provider)`.
fn sign_out_command(provider: &str, cli: &CliInfo) -> Option<SignOutCommand> {
    let variable = |name: &str, value: &str| vec![(name.to_string(), value.to_string())];
    Some(match provider {
        "codex" => SignOutCommand::Cli { argv: &["logout"], env: Vec::new() },
        "claude" => SignOutCommand::Cli {
            argv: &["auth", "logout"],
            env: if cli.source == CliSource::Managed { variable("DISABLE_AUTOUPDATER", "1") } else { Vec::new() },
        },
        "grok" => SignOutCommand::Cli { argv: &["--no-auto-update", "logout"], env: Vec::new() },
        "cursor" => SignOutCommand::Cli { argv: &["logout"], env: Vec::new() },
        "kimi" => SignOutCommand::Cli { argv: &["logout"], env: variable("KIMI_CLI_NO_AUTO_UPDATE", "1") },
        "muse" => SignOutCommand::Cli { argv: &["logout"], env: variable("MUSE_NO_AUTO_UPDATE", "1") },
        "antigravity" | "copilot" | "mistral" => SignOutCommand::Acp,
        "devin" => SignOutCommand::Cli { argv: &["auth", "logout"], env: Vec::new() },
        _ => return None,
    })
}

/// `error.provider.signOutUnsupported`.
fn unsupported(provider: &str) -> ProviderError {
    ProviderError::Other(with_provider("error.provider.signOutUnsupported", provider))
}

impl ProviderRuntime {
    /// `signOutProvider(provider)`: the status after the sign-out.
    pub async fn sign_out_provider(&self, provider: &str) -> Result<Value, ProviderError> {
        let cli = self.state().cli.get(provider).cloned();
        let Some(cli) = cli else { return Err(unsupported(provider)) };
        let Some(command) = sign_out_command(provider, &cli) else { return Err(unsupported(provider)) };
        let runtime = self.arc();
        let owner = provider.to_string();
        self.run_provider_connection_command(provider, false, move || {
            Box::pin(async move {
                let provider = owner.as_str();
                if runtime.hooks().is_provider_busy(provider) {
                    return Err(ProviderError::Other(with_provider("error.provider.cliBusySignOut", provider)));
                }
                if provider == "codex" {
                    runtime.cancel_running_codex_login().await;
                } else {
                    runtime.cancel_cli_login(provider, None).await;
                }
                let disposals = runtime.state().disposals;
                runtime.run_sign_out(provider, &cli, command).await?;
                runtime.forget_usage(provider);
                runtime.end_signed_out_client(provider, disposals, &cli.version).await;
                Ok(runtime.status())
            })
        })
        .await
    }

    /// `#runSignOut(provider, cli, command, {})`.
    async fn run_sign_out(&self, provider: &str, cli: &CliInfo, command: SignOutCommand) -> Result<(), ProviderError> {
        let message = |text: String| ProviderError::Other(self.redact_mcp(&codebot_runtime::redaction::redact_text(&text)));
        match command {
            SignOutCommand::Acp => {
                let process = si::start_acp_logout(&self.io, provider, cli).await?;
                let result = tokio::time::timeout(SIGN_OUT_TIMEOUT, process.done).await;
                if let Some(child) = &process.child {
                    child.stop().await;
                }
                for folder in &process.folders {
                    let _ = std::fs::remove_dir_all(folder);
                }
                match result {
                    Ok(done) => done,
                    Err(_) => Err(message("Provider sign-out did not finish in time.".to_string())),
                }
            }
            SignOutCommand::Cli { argv, env } => {
                let argv: Vec<String> = argv.iter().map(|argument| argument.to_string()).collect();
                let spawned = si::spawn_login(&self.io, &cli.executable, &argv, &si::login_env(cli, &env)).map_err(message)?;
                let child = spawned.child;
                child.close_input();
                let ended = tokio::time::timeout(SIGN_OUT_TIMEOUT, child.wait()).await;
                match ended {
                    Ok(Some(0)) => Ok(()),
                    Ok(code) => {
                        child.stop().await;
                        let code = code.map_or_else(|| "a signal".to_string(), |code| format!("code {code}"));
                        Err(message(format!("Provider sign-out stopped with {code}.")))
                    }
                    Err(_) => {
                        child.stop().await;
                        Err(message("Provider sign-out did not finish in time.".to_string()))
                    }
                }
            }
        }
    }

    /// `#endSignedOutClient(provider, disposals, version)`.
    pub(super) async fn end_signed_out_client(&self, provider: &str, disposals: u64, version: &str) {
        if self.disposed(disposals) {
            return;
        }
        self.stop_provider_client(provider).await;
        let error = ProviderError::SignIn(self.sign_in_required_message(provider));
        self.set_provider_connection_failure(provider, &error, Some(version), None, false);
    }
}
