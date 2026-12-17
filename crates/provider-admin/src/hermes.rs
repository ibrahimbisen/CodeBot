//! `hermes-installer.ts`: Hermes has no download of its own; the app runs the pinned install script of Hermes, one
//! stage at a time, and shows the stages as the download progress.
use crate::failure::{Failure, Result};
use crate::files;
use crate::http::{HttpClient, Request, read_limited_body};
use crate::status::{Phase, Status};
use serde_json::Value;
use sha2::Digest;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

const VERSION: &str = "0.22.7";
const COMMIT: &str = "b200f5bc60e31588ba2cb60e288029c4a54ba5fa";
const URL: &str =
    "https://raw.githubusercontent.com/NousResearch/hermes-agent/b200f5bc60e31588ba2cb60e288029c4a54ba5fa/scripts/install.sh";
const SHA256: &str = "abf338605dae6dd28d101673ac6aed7995c955745db46d47676bc591a7957209";
const STAGES: [(&str, u32); 7] =
    [("prerequisites", 2), ("repository", 15), ("venv", 8), ("python-deps", 40), ("config", 2), ("products", 30), ("complete", 3)];
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
const STAGE_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const OUTPUT_LIMIT: usize = 64 * 1024;
const EXIT_PIPE_WAIT: Duration = Duration::from_secs(2);
const LOGGED_OUTPUT: usize = 2_000;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// What the installer needs from the app.
pub struct HermesOptions {
    pub download_root: PathBuf,
    /// `refreshProvider()`: the agent service checks Hermes again (`service.refreshProvider("hermes")`).
    pub refresh_provider: Arc<dyn Fn() -> BoxFuture<Result<()>> + Send + Sync>,
    /// `resolveHermesCli()`: true when a working Hermes is found.
    pub hermes_found: Arc<dyn Fn() -> BoxFuture<bool> + Send + Sync>,
    /// `configuredCliPath("hermes")` is set.
    pub configured: Arc<dyn Fn() -> bool + Send + Sync>,
    pub platform: String,
    pub http: HttpClient,
    /// The home folder (the script runs there).
    pub home: PathBuf,
}

/// A running install: its cancel token and a receiver that turns true when the run has ended.
#[derive(Clone)]
struct Task {
    cancel: CancellationToken,
    ended: tokio::sync::watch::Receiver<bool>,
}

impl Task {
    async fn interrupt(self) {
        self.cancel.cancel();
        let mut ended = self.ended;
        let _ = ended.wait_for(|ended| *ended).await;
    }
}

#[derive(Default)]
struct State {
    provider: Option<Value>,
    run: Option<Status>,
    task: Option<Task>,
    stopping: bool,
}

/// `HermesInstaller`.
pub struct HermesInstaller {
    options: HermesOptions,
    state: Mutex<State>,
    listener: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    scope: CancellationToken,
}

fn failed(message: String) -> Status {
    Status { phase: Phase::DownloadError, progress: None, message: Some(message), version: None }
}

impl HermesInstaller {
    pub fn new(options: HermesOptions) -> Arc<Self> {
        Arc::new(Self { options, state: Mutex::default(), listener: Mutex::default(), scope: CancellationToken::new() })
    }

    /// `on("status", listener)`: one listener (the runtime manager).
    pub fn on_status(&self, listener: Arc<dyn Fn() + Send + Sync>) {
        *self.listener.lock().unwrap_or_else(PoisonError::into_inner) = Some(listener);
    }

    fn emit(&self) {
        let listener = self.listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(listener) = listener {
            listener();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn supported(&self) -> bool {
        self.options.platform == "darwin" || self.options.platform == "linux"
    }

    /// `status()`.
    pub fn status(&self) -> Option<Status> {
        let state = self.lock();
        self.status_of(&state)
    }

    fn status_of(&self, state: &State) -> Option<Status> {
        let installable = self.supported() && !(self.options.configured)();
        if installable && let Some(run) = &state.run {
            return Some(run.clone());
        }
        let provider = state.provider.as_ref()?;
        if provider.get("off").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        if provider.get("state").and_then(Value::as_str) != Some("not-installed") {
            let version = provider.get("version").and_then(Value::as_str).map(str::to_owned);
            return Some(Status { phase: Phase::Ready, progress: Some(100), message: None, version });
        }
        installable.then(Status::not_downloaded)
    }

    /// `setProvider(provider)`: the Hermes entry of the agent status (`AgentProviderStatus`), or none.
    pub fn set_provider(&self, provider: Option<Value>) {
        let changed = {
            let mut state = self.lock();
            let before = self.status_of(&state);
            let installed = provider.as_ref().and_then(|p| p.get("state")).and_then(Value::as_str) != Some("not-installed");
            state.provider = provider;
            if state.run.as_ref().is_some_and(|run| run.phase == Phase::DownloadError) && installed {
                state.run = None;
            }
            self.status_of(&state) != before
        };
        if changed {
            self.emit();
        }
    }

    fn set(&self, run: Option<Status>) {
        self.lock().run = run;
        self.emit();
    }

    /// `install()`.
    pub fn install(self: &Arc<Self>) -> Result<()> {
        if !self.supported() {
            return Err(Failure::text("error.provider.runtimesUnsupported"));
        }
        if self.lock().stopping {
            return Err(Failure::text("error.provider.closing"));
        }
        if (self.options.configured)() {
            return Err(Failure::text("error.provider.cliOverride"));
        }
        let (token, sender) = {
            let mut state = self.lock();
            if state.task.is_some() {
                return Ok(());
            }
            if state.provider.as_ref().is_some_and(|p| p.get("state").and_then(Value::as_str) != Some("not-installed")) {
                return Ok(());
            }
            let token = self.scope.child_token();
            let (sender, ended) = tokio::sync::watch::channel(false);
            state.task = Some(Task { cancel: token.clone(), ended });
            (token, sender)
        };
        self.set(Some(Status { phase: Phase::Downloading, progress: Some(0), message: None, version: None }));
        let installer = self.clone();
        tokio::spawn(async move {
            let run = installer.install_and_check(&token).await;
            installer.set(if token.is_cancelled() { None } else { run });
            installer.lock().task = None;
            let _ = sender.send(true);
        });
        Ok(())
    }

    /// `cancel()`: stops a running download and waits until it has ended.
    pub async fn cancel(&self) {
        let task = {
            let state = self.lock();
            match &state.task {
                Some(task) if state.run.as_ref().is_some_and(|run| run.phase == Phase::Downloading) => task.clone(),
                _ => return,
            }
        };
        task.interrupt().await;
    }

    /// `stop()`: no new install starts; a running one stops (its process group is ended).
    pub async fn stop(&self) {
        let task = {
            let mut state = self.lock();
            state.stopping = true;
            state.task.clone()
        };
        self.scope.cancel();
        if let Some(task) = task {
            task.interrupt().await;
        }
    }

    /// `#installAndCheck()`: the status after the run (`None`: no run status, the provider's own status shows).
    async fn install_and_check(&self, token: &CancellationToken) -> Option<Status> {
        if let Err(failure) = self.run_installer(token).await {
            if token.is_cancelled() {
                return None;
            }
            let known = [crate::texts::text("error.provider.hermesNeedsGitCurl"), crate::texts::text("error.provider.hermesInstallFailed")];
            if !known.contains(&failure.message) {
                tracing::warn!(target: "hermes-installer", cause = %crate::secrets::redact(&failure.message), "The Hermes install failed.");
                return Some(failed(crate::texts::text("error.provider.hermesInstallFailed")));
            }
            return Some(failed(failure.message));
        }
        self.set(Some(Status { phase: Phase::Finishing, progress: None, message: None, version: None }));
        let check = async {
            if (self.options.refresh_provider)().await.is_err() {
                tracing::warn!(target: "hermes-installer", "Hermes was not checked after its install.");
            }
            (self.options.hermes_found)().await
        };
        let found = tokio::select! {
            biased;
            () = token.cancelled() => return None,
            found = check => found,
        };
        if found { None } else { Some(failed(crate::texts::text("error.provider.hermesInstallFailed"))) }
    }

    async fn run_installer(&self, token: &CancellationToken) -> Result<()> {
        let script = self.save_installer(token).await?;
        let mut progress = 0;
        for (stage, share) in STAGES {
            run_stage(&script, stage, &self.options.home, token).await?;
            progress += share;
            self.set(Some(Status { phase: Phase::Downloading, progress: Some(progress), message: None, version: None }));
        }
        Ok(())
    }

    async fn save_installer(&self, token: &CancellationToken) -> Result<PathBuf> {
        let failed = || Failure::text("error.provider.hermesInstallFailed");
        let request = Request {
            url: URL.to_owned(),
            headers: Vec::new(),
            timeout: Some(DOWNLOAD_TIMEOUT),
            cancel: Some(token.clone()),
            manual_redirect: false,
            method: None,
            body: None,
        };
        let mut response = self.options.http.fetch(request).await.map_err(|_| {
            tracing::warn!(target: "hermes-installer", "The Hermes installer did not download.");
            failed()
        })?;
        if !response.ok() {
            tracing::warn!(target: "hermes-installer", status = response.status, "The Hermes installer did not download.");
            response.cancel_body();
            return Err(failed());
        }
        let body = read_limited_body(&mut response, &crate::texts::text("error.provider.hermesInstallFailed")).await?;
        let digest = body.as_ref().map(|body| hex::encode(sha2::Sha256::digest(body)));
        let Some(body) = body.filter(|_| digest.as_deref() == Some(SHA256)) else {
            tracing::warn!(target: "hermes-installer", digest = ?digest, "The Hermes installer does not match its pinned hash.");
            return Err(failed());
        };
        let file = self.options.download_root.join(format!("hermes-install-{VERSION}.sh"));
        let (root, path) = (self.options.download_root.clone(), file.clone());
        crate::archive::blocking(move || {
            files::mkdir_p(&root)?;
            files::write_file(&path, &body, Some(0o700))
        })
        .await?;
        Ok(file)
    }
}

/// `stageFrame(stdout, stage)`: the last JSON line of the stage (`{"stage", "ok", "reason"}`).
fn stage_frame(stdout: &str, stage: &str) -> Option<(bool, Option<String>)> {
    for line in crate::versions::js_trim(stdout).split('\n').rev() {
        let Ok(frame) = serde_json::from_str::<Value>(line) else { continue };
        if let Some(object) = frame.as_object()
            && object.get("stage").and_then(Value::as_str) == Some(stage)
            && let Some(ok) = object.get("ok").and_then(Value::as_bool)
        {
            return Some((ok, object.get("reason").and_then(Value::as_str).map(str::to_owned)));
        }
    }
    None
}

fn keep_tail(text: &mut String) {
    let length = text.encode_utf16().count();
    if length > OUTPUT_LIMIT {
        let skip = length - OUTPUT_LIMIT;
        let mut units = 0;
        let start = text.char_indices().find(|(_, c)| {
            let before = units;
            units += c.len_utf16();
            before >= skip
        });
        *text = start.map(|(index, _)| text[index..].to_owned()).unwrap_or_default();
    }
}

async fn read_tail<R: tokio::io::AsyncRead + Unpin>(pipe: Option<R>, text: &Mutex<String>) {
    let Some(mut pipe) = pipe else { return };
    let mut buffer = vec![0u8; 8192];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let mut text = text.lock().unwrap_or_else(PoisonError::into_inner);
                text.push_str(&String::from_utf8_lossy(&buffer[..count]));
                keep_tail(&mut text);
            }
        }
    }
}

/// `forLog(text)`: the end of a text for the log, without the home folder and secrets.
fn for_log(text: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let text = if home.is_empty() { text.to_owned() } else { text.replace(home.as_ref(), "~") };
    let text = crate::secrets::redact(&text);
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = units.len().saturating_sub(LOGGED_OUTPUT);
    String::from_utf16_lossy(&units[start..])
}

/// Sends a signal to the stage's process group (`process.kill(-pid, signal)`); errors are ignored.
fn signal_group(pid: Option<u32>, kill: bool) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        use nix::sys::signal::{Signal, killpg};
        let _ = killpg(nix::unistd::Pid::from_raw(pid), if kill { Signal::SIGKILL } else { Signal::SIGTERM });
    }
    #[cfg(not(unix))]
    let _ = (pid, kill);
}

/// `runStage(script, stage)`: one stage in its own process group. The group is ended (`SIGTERM`, `SIGKILL` two
/// seconds later) when the run is cancelled or after 20 minutes.
async fn run_stage(script: &Path, stage: &str, home: &Path, cancel: &CancellationToken) -> Result<()> {
    // No console flag: macOS and Linux only (`supported`).
    let mut command = tokio::process::Command::new("bash");
    command
        .arg(script)
        .args(["--stage", stage, "--json", "--commit", COMMIT, "--non-interactive", "--skip-browser", "--skip-computer-use"])
        .current_dir(home)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let (out, err) = (Mutex::new(String::new()), Mutex::new(String::new()));
    let code: Option<i32> = match command.spawn() {
        Err(_) => {
            tracing::warn!(target: "hermes-installer", "The Hermes installer did not start.");
            None
        }
        Ok(mut child) => {
            let pid = child.id();
            let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
            let closed = async {
                let reads = async {
                    tokio::join!(read_tail(stdout, &out), read_tail(stderr, &err));
                };
                tokio::pin!(reads);
                let mut reads_done = false;
                let status = loop {
                    tokio::select! {
                        () = &mut reads, if !reads_done => reads_done = true,
                        status = child.wait() => break status,
                    }
                };
                if !reads_done {
                    let _ = tokio::time::timeout(EXIT_PIPE_WAIT, &mut reads).await;
                }
                status.ok().and_then(|status| status.code())
            };
            tokio::pin!(closed);
            let ended = tokio::select! {
                code = &mut closed => Ok(code),
                () = tokio::time::sleep(STAGE_TIMEOUT) => Err(false),
                () = cancel.cancelled() => Err(true),
            };
            match ended {
                Ok(code) => code,
                Err(cancelled) => {
                    signal_group(pid, false);
                    if tokio::time::timeout(Duration::from_secs(2), &mut closed).await.is_err() {
                        signal_group(pid, true);
                        closed.await;
                    }
                    signal_group(pid, true);
                    if cancelled {
                        return Err(Failure::aborted());
                    }
                    tracing::warn!(target: "hermes-installer", stage, code = "timeout", "A Hermes installer stage failed.");
                    return Err(stage_failure(stage));
                }
            }
        }
    };
    let stdout = out.into_inner().unwrap_or_else(PoisonError::into_inner);
    let stderr = err.into_inner().unwrap_or_else(PoisonError::into_inner);
    let frame = stage_frame(&stdout, stage);
    if code == Some(0) && frame.as_ref().is_some_and(|(ok, _)| *ok) {
        return Ok(());
    }
    let reason = frame.and_then(|(_, reason)| reason).filter(|reason| !reason.is_empty()).map(|reason| for_log(&reason, home));
    let output = for_log(if stderr.is_empty() { &stdout } else { &stderr }, home);
    tracing::warn!(target: "hermes-installer", stage, code = ?code.map(|code| code.to_string()), reason = ?reason, output = %output, "A Hermes installer stage failed.");
    Err(stage_failure(stage))
}

fn stage_failure(stage: &str) -> Failure {
    Failure::text(if stage == "prerequisites" { "error.provider.hermesNeedsGitCurl" } else { "error.provider.hermesInstallFailed" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_frames_are_read_from_the_end() {
        let out = "log\n{\"stage\":\"venv\",\"ok\":true}\nmore log\n";
        assert_eq!(stage_frame(out, "venv"), Some((true, None)));
        assert_eq!(stage_frame(out, "config"), None);
        let mut text = "a".repeat(OUTPUT_LIMIT + 5);
        keep_tail(&mut text);
        assert_eq!(text.len(), OUTPUT_LIMIT);
    }
}
