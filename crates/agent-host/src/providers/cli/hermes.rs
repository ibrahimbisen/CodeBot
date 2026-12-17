//! `resolveHermesCli({ systemCandidates })` of `src/backend/cli.ts` (AGENT-MODEL).
//!
//! The candidates are the system ones only (no copy in the app). For each one that runs, the version comes from
//! `hermes acp --version`, then from `hermes --version` when the first read failed without a timeout. Any other failure
//! (the CLI does not start, no readable version) goes on to the next candidate; a timeout ends the check. A check
//! with no result says `hermesNotStarted` (`invalid`) when a candidate was there, else `hermesMissing` (`missing`).
use super::{
    CliError, CliInfo, CliSource, VersionReadFailure, cli_candidates, is_executable, read_cli_version,
    regex, text,
};

/// `parseHermesVersion(output)`: `/^(?:Hermes Agent v)?(\d+\.\d+\.\d+)\b/mu`.
pub fn parse_hermes_version(output: &str) -> Result<String, CliError> {
    let pattern = regex(r"(?m)^(?:Hermes Agent v)?(\d+\.\d+\.\d+)\b");
    pattern
        .captures(output)
        .and_then(|found| found.get(1).map(|version| version.as_str().to_string()))
        .ok_or_else(|| CliError::new(text("error.provider.hermesVersionUnreadable"), "invalid"))
}

pub async fn resolve_hermes_cli(system_candidates: Option<&[String]>) -> Result<CliInfo, CliError> {
    // `cliCandidates("hermes", systemCandidates, null)`: the configured path is the TS lookup's first candidate.
    let candidates = cli_candidates("hermes", system_candidates, None).await;
    let mut found = false;
    for candidate in &candidates {
        if !is_executable(&candidate.executable) {
            continue;
        }
        found = true;
        let read = |args: &'static [&'static str]| async move {
            match read_cli_version(candidate, "hermes", args).await {
                Ok((stdout, launch_path)) => parse_hermes_version(&stdout).map(|version| CliInfo {
                    executable: candidate.executable.clone(),
                    version,
                    source: CliSource::System,
                    launch_path,
                    incomplete: false,
                }),
                Err(VersionReadFailure::Timeout(error)) => Err(error),
                Err(VersionReadFailure::Start) => Err(CliError::new(String::new(), "start")),
            }
        };
        let attempt = match read(&["acp", "--version"]).await {
            Err(error) if error.code != "timeout" => read(&["--version"]).await,
            other => other,
        };
        match attempt {
            Ok(cli) => return Ok(cli),
            Err(error) if error.code == "timeout" => return Err(error),
            Err(_) => {}
        }
    }
    Err(if found {
        CliError::new(text("error.provider.hermesNotStarted"), "invalid")
    } else {
        CliError::new(text("error.provider.hermesMissing"), "missing")
    })
}
