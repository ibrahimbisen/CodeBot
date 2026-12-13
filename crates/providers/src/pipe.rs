//! Raw line pipe to a provider CLI. The TS ACP facade (`acp-client.ts`, flavors, sign-in, steering)
//! keeps running in the app and speaks ACP itself; this module only owns the process: spawn with
//! the shared supervisor (process group, tree kill, redacted stderr, crash explanation) and move
//! newline-delimited lines both ways in order.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::process::{ProviderProcess, SpawnSpec, codex_environment, spawn_provider};

#[derive(Debug, Clone)]
pub enum PipeEvent {
    /// One stdout line (without the newline).
    Line(String),
    Diagnostic(String),
    Exit { message: String, detail: Option<String>, code: Option<i32>, signal: Option<i32> },
}

#[derive(Clone)]
pub struct PipeClient {
    writer: mpsc::UnboundedSender<String>,
    process: Arc<ProviderProcess>,
}

impl PipeClient {
    /// Starts the CLI. `extra_env` is added to the host environment. `prepared` is `Some(windows
    /// verbatim)` when the app already built the final command (confinement, `.cmd` launcher).
    pub fn start(
        executable: String,
        args: Vec<String>,
        extra_env: Vec<(String, String)>,
        label: String,
        prepared: Option<bool>,
    ) -> Result<(PipeClient, mpsc::UnboundedReceiver<PipeEvent>), String> {
        let spec = SpawnSpec { executable, args, env: codex_environment(std::env::vars(), &extra_env), cwd: None, label: label.clone(), prepared, cause_line: None };
        let spawned = spawn_provider(&spec).map_err(|error| format!("{label} could not start: {error}"))?;
        let process = Arc::new(spawned.process);
        let (events, rx) = mpsc::unbounded_channel();
        let (writer, mut lines) = mpsc::unbounded_channel::<String>();

        let mut stdin = spawned.stdin;
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
        });

        let out = events.clone();
        let reader = tokio::spawn(async move {
            // Bytes that are not UTF-8 become U+FFFD, as the app's `utf8` stream decoding does; `Lines` would stop at
            // them and drop the rest of the CLI's output.
            let mut stdout = BufReader::new(spawned.stdout);
            let mut line = Vec::new();
            while stdout.read_until(b'\n', &mut line).await.is_ok_and(|read| read > 0) {
                if out.send(PipeEvent::Line(codebot_line_json::line_text(&line).into_owned())).is_err() {
                    break;
                }
                line.clear();
            }
        });

        let out = events.clone();
        let mut diagnostics = spawned.diagnostics;
        let diagnostic_task = tokio::spawn(async move {
            while let Some(message) = diagnostics.recv().await {
                let _ = out.send(PipeEvent::Diagnostic(message));
            }
        });

        let watched = process.clone();
        tokio::spawn(async move {
            let info = watched.wait_exit().await;
            // Let the last output arrive before the exit is reported.
            let _ = tokio::time::timeout(Duration::from_millis(500), reader).await;
            let _ = tokio::time::timeout(Duration::from_millis(500), diagnostic_task).await;
            let detail = if info.signal.is_some() || info.code == Some(0) { None } else { info.detail.clone() };
            let _ = events.send(PipeEvent::Exit { message: info.message, detail, code: info.code, signal: info.signal });
        });

        Ok((PipeClient { writer, process }, rx))
    }

    /// Queues one line for the CLI's stdin. Lines are written in the order queued.
    pub fn write(&self, line: String) -> bool {
        self.writer.send(line).is_ok()
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.pid
    }

    /// Ends the whole process tree and waits for the exit.
    pub async fn stop(&self) {
        self.process.stop().await;
    }
}
