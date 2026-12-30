//! One supervised child process: output lines forwarded as diagnostics, exit reported once, stop with a time limit.
//! Follows 69bec9a41:docs/rust-migration/runtime-pattern.md: the watcher task is owned here, cancelled and joined on stop.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcEvent {
    /// A line from stdout or stderr (never contains the newline).
    Output { name: String, line: String },
    Exited { name: String, code: Option<i32> },
}

#[derive(Debug, Clone, Default)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Added on top of the parent environment.
    pub env: HashMap<String, String>,
    /// Keep a piped stdin open (the cua driver exits when it closes). Default: stdin is /dev/null.
    pub pipe_stdin: bool,
}

/// Replaceable so tests (and the host) can use fakes instead of the real programs.
pub trait Spawner: Send + Sync {
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Child>;
}

pub struct RealSpawner;

impl Spawner for RealSpawner {
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Child> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).envs(&spec.env).stdin(if spec.pipe_stdin { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd.spawn()
    }
}

/// The owner task holds the `Child`; it ends when the child exits or `stop` cancels it (then it kills and reaps).
pub struct Supervised {
    name: String,
    stop: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
    exited: watch::Receiver<Option<Option<i32>>>,
    pid: Option<u32>,
}

async fn forward<R: AsyncRead + Unpin>(name: String, reader: R, events: mpsc::Sender<ProcEvent>) {
    let mut lines = BufReader::new(reader).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&line).trim_end_matches('\r').to_string();
        if events.send(ProcEvent::Output { name: name.clone(), line }).await.is_err() {
            break;
        }
    }
}

impl Supervised {
    pub fn start(name: &str, spawner: &dyn Spawner, spec: &SpawnSpec, events: mpsc::Sender<ProcEvent>) -> std::io::Result<Self> {
        let mut child = spawner.spawn(spec)?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stop = CancellationToken::new();
        let (tx, rx) = watch::channel(None);
        let task_stop = stop.clone();
        let owned = name.to_string();
        let mut lifetime_pipe = child.stdin.take();
        let task = tokio::spawn(async move {
            let mut pipes = JoinSet::new();
            if let Some(out) = stdout {
                pipes.spawn(forward(owned.clone(), out, events.clone()));
            }
            if let Some(err) = stderr {
                pipes.spawn(forward(owned.clone(), err, events.clone()));
            }
            let code = tokio::select! {
                status = child.wait() => status.ok().and_then(|s| s.code()),
                () = task_stop.cancelled() => {
                    if lifetime_pipe.take().is_some() {
                        let _ = tokio::time::timeout(Duration::from_millis(1_500), child.wait()).await;
                    }
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    None
                }
            };
            // Let every output line precede the exit event.
            let _ = tokio::time::timeout(Duration::from_millis(500), async { while pipes.join_next().await.is_some() {} }).await;
            pipes.abort_all();
            let _ = tx.send(Some(code));
            if !task_stop.is_cancelled() {
                let _ = events.send(ProcEvent::Exited { name: owned, code }).await;
            }
        });
        Ok(Self { name: name.to_string(), stop, task: Some(task), exited: rx, pid })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn id(&self) -> Option<u32> {
        self.pid
    }

    /// `Some(code)` once the child ended on its own or was stopped.
    pub fn exit(&self) -> Option<Option<i32>> {
        *self.exited.borrow()
    }

    pub async fn wait_exit(&mut self) -> Option<i32> {
        let _ = self.exited.wait_for(Option::is_some).await;
        self.exit().flatten()
    }

    /// Kill and reap, with a time limit. Safe on an exited child. No `Exited` event is sent for a requested stop.
    pub async fn stop(mut self, grace: Duration) {
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let abort = task.abort_handle();
            if tokio::time::timeout(grace, task).await.is_err() {
                abort.abort();
            }
        }
    }
}
