//! The Hermes CLI check of the provider runtime (AGENT-MODEL): `resolveHermesCli` of `src/backend/cli.ts`
//! (`hermes acp --version`, then `hermes --version`; `hermesMissing` / `hermesNotStarted`) and the status row it gives
//! (`not-installed`, as Electron, not `not-started`). The CLIs here are shell scripts in a temp folder under
//! `$OBC/data/agent-model/`; no real Hermes runs.
#![cfg(unix)]
#[path = "../../bridge/tests/support/executable.rs"]
mod executable;
use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::cli::{self, CliError, CliInfo, InstalledFirstChoice};
use codebot_agent_host::providers::runtime::{CliLookup, ProviderRuntimeOptions};
use codebot_agent_host::providers::BoxFuture;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn folder(name: &str) -> PathBuf {
    // The finish folder when `OBC` is set (a development Mac), else the temp folder (a CI runner).
    let base = std::env::var("OBC").map_or_else(|_| std::env::temp_dir(), |obc| PathBuf::from(obc).join("data/agent-model"));
    let path = base.join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("a test folder");
    path
}

fn script(folder: &Path, name: &str, body: &str) -> String {
    let path = folder.join(name);
    executable::write(&path, format!("#!/bin/sh\n{body}\n"));
    path.display().to_string()
}

async fn resolve(candidates: Vec<String>) -> Result<CliInfo, CliError> {
    cli::resolve_cli("hermes", Some(&candidates), None).await
}

#[tokio::test]
async fn hermes_acp_version_gives_the_version() {
    let dir = folder("version");
    let hermes = script(&dir, "hermes", "case \"$1\" in acp) echo 'Hermes Agent v1.2.3 (2026.1.1)';; *) exit 1;; esac");
    let found = resolve(vec![hermes.clone()]).await.expect("the CLI resolves");
    assert_eq!((found.version.as_str(), found.executable.as_str()), ("1.2.3", hermes.as_str()));
    assert_eq!(found.source, cli::CliSource::System);
}

#[tokio::test]
async fn hermes_falls_back_to_plain_version_and_reads_a_bare_number() {
    let dir = folder("plain");
    let hermes = script(&dir, "hermes", "case \"$1\" in --version) printf 'banner\\n0.9.10\\n';; *) exit 2;; esac");
    let found = resolve(vec![hermes]).await.expect("the CLI resolves");
    assert_eq!(found.version, "0.9.10");
}

#[tokio::test]
async fn hermes_errors_follow_cli_ts() {
    let dir = folder("errors");
    let missing = resolve(vec![dir.join("nothing").display().to_string()]).await.unwrap_err();
    assert_eq!((missing.code, missing.message.as_str()), ("missing", "Hermes Agent is not installed. Install it, then try again."));
    let broken = script(&dir, "broken", "exit 3");
    let unreadable = script(&dir, "unreadable", "echo hello");
    for candidate in [broken, unreadable] {
        let failed = resolve(vec![candidate]).await.unwrap_err();
        assert_eq!(
            (failed.code, failed.message.as_str()),
            ("invalid", "Hermes Agent could not start. Run `hermes --version` in a terminal.")
        );
    }
    // A failing candidate is skipped; the next one is tried.
    let good = script(&dir, "good", "echo 4.5.6");
    let broken = script(&dir, "broken2", "exit 3");
    assert_eq!(resolve(vec![broken, good]).await.expect("the second resolves").version, "4.5.6");
}

/// Hermes is looked up with the fixed candidates; every other CLI is found.
struct Lookup {
    hermes: Vec<String>,
}

impl CliLookup for Lookup {
    fn choose(&self, cli_provider: &str, _bundled: Option<String>, _prefer: bool, _chosen: bool) -> BoxFuture<Result<InstalledFirstChoice, CliError>> {
        let provider = cli_provider.to_string();
        let hermes = self.hermes.clone();
        Box::pin(async move {
            if provider == "hermes" {
                let cli = cli::resolve_cli("hermes", Some(&hermes), None).await?;
                return Ok(InstalledFirstChoice { cli, passed_over: None });
            }
            let cli = cli::resolve_cli(&provider, Some(&[]), None).await?;
            Ok(InstalledFirstChoice { cli, passed_over: None })
        })
    }
}

fn row(status: &Value, id: &str) -> Value {
    status["providers"].as_array().and_then(|rows| rows.iter().find(|row| row["id"] == id)).cloned().expect("a provider row")
}

async fn status_after_start(candidates: Vec<String>, dir: &Path) -> Value {
    let hooks = HostHooks { providers: ProviderRuntimeOptions::default(), ..HostHooks::default() };
    let host: Arc<AgentHost> = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: dir.join("userData"),
            home: dir.join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: AppServices::not_ready(),
        },
        hooks,
    );
    host.providers().set_cli_lookup(Arc::new(Lookup { hermes: candidates }));
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        host.run(|host| async move { host.providers().ensure_provider("hermes").await }),
    )
    .await;
    host.providers().status()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_row_of_a_missing_hermes_is_not_installed() {
    let dir = folder("row-missing");
    let status = status_after_start(vec![dir.join("nothing").display().to_string()], &dir).await;
    let hermes = row(&status, "hermes");
    assert_eq!(hermes["state"], "not-installed", "{hermes}");
    assert_eq!(hermes["version"], Value::Null);
    assert_eq!(hermes["message"], "Hermes Agent is not installed. Install it, then try again.");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_status_row_of_a_broken_hermes_is_an_error_with_its_text() {
    let dir = folder("row-broken");
    let broken = script(&dir, "hermes", "exit 3");
    let status = status_after_start(vec![broken], &dir).await;
    let hermes = row(&status, "hermes");
    assert_eq!(hermes["state"], "error", "{hermes}");
    assert_eq!(hermes["message"], "Hermes Agent could not start. Run `hermes --version` in a terminal.");
}
