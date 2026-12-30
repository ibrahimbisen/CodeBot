//! `remote-connect-trace.ts` with the part of `trace-file.ts` that it uses: each phase of a connect to a `webrtc-v2`
//! server is a `connect` span (`remote-connect:<phase>`) in `<userData>/logs/trace.ndjson`, for the diagnostics
//! (`summarize_trace` of the core reads the file). The summary of Electron goes to the analytics, which do nothing in
//! this app, so it is not made here.
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const FILE_NAME: &str = "trace.ndjson";
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const FLUSH_DELAY: Duration = Duration::from_millis(1_000);
const MAX_PENDING_LINES: usize = 256;
const MAX_BUFFERED_LINES: usize = 4_096;

/// `RemoteConnectPhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Phase {
    Session,
    Ticket,
    Bridge,
    SignalSocket,
    Signal,
    Channels,
    Auth,
    Compatibility,
    FirstRequest,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Ticket => "ticket",
            Self::Bridge => "bridge",
            Self::SignalSocket => "signal-socket",
            Self::Signal => "signal",
            Self::Channels => "channels",
            Self::Auth => "auth",
            Self::Compatibility => "compatibility",
            Self::FirstRequest => "first-request",
        }
    }
}

struct Attempt {
    id: u64,
    started_at: Instant,
    phases: HashMap<Phase, f64>,
}

#[derive(Default)]
struct State {
    attempts: HashMap<String, Attempt>,
    next_attempt: u64,
    pending: Vec<String>,
    writing: usize,
    flush_scheduled: bool,
}

/// `RemoteConnectTrace` on a `TraceFile`. Cheap to clone; without a folder it records nothing.
#[derive(Clone, Default)]
pub(crate) struct ConnectTrace(Option<Arc<Inner>>);

struct Inner {
    directory: PathBuf,
    state: Mutex<State>,
    writes: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ConnectTrace {
    /// The trace of `<userData>/logs`.
    pub(crate) fn new(logs: Option<PathBuf>) -> Self {
        Self(logs.map(|directory| Arc::new(Inner { directory, state: Mutex::new(State::default()), writes: Mutex::new(()) })))
    }

    /// `begin(hostId)`: a new attempt; its id.
    pub(crate) fn begin(&self, host_id: &str) -> u64 {
        let Some(inner) = &self.0 else { return 0 };
        let id = {
            let mut state = lock(&inner.state);
            state.next_attempt += 1;
            let id = state.next_attempt;
            state.attempts.insert(host_id.to_string(), Attempt { id, started_at: Instant::now(), phases: HashMap::new() });
            id
        };
        inner.write("start", 0.0, "ok", None);
        id
    }

    /// `mark(hostId, phase, outcome)`: the first time of a phase in the host's attempt.
    pub(crate) fn mark(&self, host_id: &str, phase: Phase, outcome: &str) {
        let Some(inner) = &self.0 else { return };
        let elapsed = {
            let mut state = lock(&inner.state);
            let Some(attempt) = state.attempts.get_mut(host_id) else { return };
            if attempt.phases.contains_key(&phase) {
                return;
            }
            let elapsed = attempt.started_at.elapsed().as_secs_f64() * 1000.0;
            attempt.phases.insert(phase, elapsed);
            if phase == Phase::FirstRequest {
                state.attempts.remove(host_id);
            }
            elapsed
        };
        inner.write(phase.name(), elapsed, outcome, None);
    }

    /// `fail(hostId, attemptId, outcome)`: `error` or `cancelled`.
    pub(crate) fn fail(&self, host_id: &str, attempt_id: u64, outcome: &str, reason: Option<&str>) {
        let Some(inner) = &self.0 else { return };
        let elapsed = {
            let mut state = lock(&inner.state);
            if state.attempts.get(host_id).is_none_or(|attempt| attempt.id != attempt_id) {
                return;
            }
            let Some(attempt) = state.attempts.remove(host_id) else { return };
            attempt.started_at.elapsed().as_secs_f64() * 1000.0
        };
        inner.write("failed", elapsed, outcome, reason);
    }

    /// `directory(durationMs, outcome)`: the read of the account's host list.
    pub(crate) fn directory(&self, duration_ms: f64, outcome: &str) {
        if let Some(inner) = &self.0 {
            inner.write("directory", duration_ms, outcome, None);
        }
    }

    /// `TraceFile.flush()` (at the manager's stop).
    pub(crate) async fn flush(&self) {
        let Some(inner) = self.0.clone() else { return };
        let _ = tokio::task::spawn_blocking(move || inner.flush()).await;
    }
}

impl Inner {
    /// `TraceFile.record(span)` with `kind: "connect"`.
    fn write(self: &Arc<Self>, name: &str, duration_ms: f64, outcome: &str, reason: Option<&str>) {
        let mut line = serde_json::json!({
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "kind": "connect",
            "name": format!("remote-connect:{name}"),
            "durationMs": duration_ms.max(0.0).round() as u64,
            "outcome": outcome,
        });
        if let Some(reason) = reason {
            line["reason"] = reason.into();
        }
        let flush_now = {
            let mut state = lock(&self.state);
            if state.pending.len() + state.writing >= MAX_BUFFERED_LINES {
                return;
            }
            state.pending.push(line.to_string());
            if state.pending.len() >= MAX_PENDING_LINES {
                true
            } else if state.flush_scheduled {
                return;
            } else {
                state.flush_scheduled = true;
                false
            }
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let inner = Arc::clone(self);
        runtime.spawn(async move {
            if !flush_now {
                tokio::time::sleep(FLUSH_DELAY).await;
            }
            let _ = tokio::task::spawn_blocking(move || inner.flush()).await;
        });
    }

    /// `TraceFile.flush()`: the pending lines go to the file (rotated at 2 MiB to `trace.ndjson.1`).
    fn flush(&self) {
        let lines = {
            let mut state = lock(&self.state);
            state.flush_scheduled = false;
            let lines = std::mem::take(&mut state.pending);
            state.writing += lines.len();
            lines
        };
        if !lines.is_empty() {
            let _one_at_a_time = lock(&self.writes);
            let _ = self.append(&lines);
        }
        let mut state = lock(&self.state);
        state.writing = state.writing.saturating_sub(lines.len());
    }

    /// `appendRotatingLines(file, lines)`.
    fn append(&self, lines: &[String]) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.directory)?;
        let path = self.directory.join(FILE_NAME);
        if std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() >= MAX_FILE_BYTES) {
            let _ = std::fs::rename(&path, self.directory.join(format!("{FILE_NAME}.1")));
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(format!("{}\n", lines.join("\n")).as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_writes_its_phases_once() {
        let folder = tempfile::tempdir().unwrap();
        let trace = ConnectTrace::new(Some(folder.path().to_path_buf()));
        let id = trace.begin("h");
        trace.mark("h", Phase::Session, "stored");
        trace.mark("h", Phase::Session, "ok");
        trace.mark("h", Phase::FirstRequest, "ok");
        trace.fail("h", id, "error", Some("late"));
        trace.0.as_ref().unwrap().flush();
        let text = std::fs::read_to_string(folder.path().join(FILE_NAME)).unwrap();
        let names: Vec<String> = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .map(|span| format!("{}={}", span["name"].as_str().unwrap(), span["outcome"].as_str().unwrap()))
            .collect();
        assert_eq!(names, ["remote-connect:start=ok", "remote-connect:session=stored", "remote-connect:first-request=ok"]);
    }

    #[test]
    fn a_failed_connect_writes_its_reason() {
        let folder = tempfile::tempdir().unwrap();
        let trace = ConnectTrace::new(Some(folder.path().to_path_buf()));
        let id = trace.begin("h");
        trace.fail("h", id, "error", Some("signal/host_unavailable"));
        trace.0.as_ref().unwrap().flush();
        let text = std::fs::read_to_string(folder.path().join(FILE_NAME)).unwrap();
        let spans: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(spans[0].get("reason"), None);
        assert_eq!(spans[1]["name"], "remote-connect:failed");
        assert_eq!(spans[1]["reason"], "signal/host_unavailable");
    }
}
