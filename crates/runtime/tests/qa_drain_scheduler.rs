//! QA-RT: the drain scheduler's delivery start (`crates/runtime/src/drain_scheduler/start.rs`) under a provider session
//! that stays busy for a long time.
//!
//! The TypeScript `#retryBusySession` (src/backend/agent/drain-scheduler.ts) waits
//! `Math.min(15_000 * 2 ** (refusals - 1), 120_000)` ms: float math, so the wait stays 2 minutes however many refusals
//! there were. The port computed `(15_000 * 2_i64.pow(refusals - 1)).min(120_000)` in i64. From the 51st refusal in a
//! row (about 1.6 hours of a busy session: 15 s, 30 s, 60 s, then 2 minutes each) the product no longer fit: a debug
//! build panicked, a release build wrapped to a negative or zero delay, so the retries stopped waiting and spun
//! (QA bug #7, fixed: the wait is capped with checked maths).
//!
//! The test drives the real `DrainScheduler` with the recorded TypeScript run of `session-busy-retries`
//! (`tests/fixtures/start-delivery.json`): every retry of the lane gets the answers the TypeScript dependencies gave
//! (the start fails with `ProviderSessionBusyError` each time), and each `timers.set` delay is collected.
use codebot_runtime::drain_scheduler::DrainScheduler;
use codebot_runtime::turn_lifecycle::{PortError, PortResult, TurnPorts};
use serde_json::{Map, Value, json};

/// Answers each call from a recorded list of the same operation, by position; only the names must match (the
/// arguments of later retries carry other times and delays). `timers.set` answers a fresh handle.
struct Lenient {
    blobs: Vec<Value>,
    script: Vec<Value>,
    at: usize,
    next_handle: u64,
    delays: Vec<i64>,
    label: String,
}

impl Lenient {
    fn resolve(&self, value: &Value) -> Value {
        match value {
            Value::Object(map) if map.len() == 1 && map.contains_key("$snap") => self.blobs[map["$snap"].as_u64().unwrap() as usize].clone(),
            Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect::<Map<_, _>>()),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }
}

impl TurnPorts for Lenient {
    fn call(&mut self, name: &str, args: &[Value]) -> PortResult {
        // Ports that only the Rust runtime has: the TS code reads the project template and file map directly.
        if let Some(answer) = rust_only_port(name) {
            return Ok(answer);
        }
        let want = self.script.get(self.at).unwrap_or_else(|| panic!("{}: extra call #{} {name}", self.label, self.at)).clone();
        assert_eq!(want["k"].as_str().unwrap(), name, "{}: call #{}", self.label, self.at);
        self.at += 1;
        if name == "timers.set" {
            self.delays.push(args[0].as_f64().map_or(i64::MIN, |d| d as i64));
            self.next_handle += 1;
            return Ok(json!(self.next_handle));
        }
        if let Some(error) = want.get("e").and_then(Value::as_str) {
            return Err(PortError(error.to_string()));
        }
        Ok(self.resolve(want.get("r").unwrap_or(&Value::Null)))
    }

    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
}

/// The busy waits of `refusals` refusals in a row, as the Rust scheduler sets them.
fn busy_delays(refusals: usize) -> Vec<i64> {
    let path = format!("{}/tests/fixtures/start-delivery.json", env!("CARGO_MANIFEST_DIR"));
    let all: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let scenario = all["scenarios"].as_array().unwrap().iter().find(|s| s["name"] == "session-busy-retries").expect("scenario").clone();
    let ops = scenario["ops"].as_array().unwrap();
    let (first, retry) = (&ops[0], &ops[1]);
    assert_eq!(first["op"]["op"], "drainAgent");
    assert_eq!(retry["op"]["op"], "fire");
    let mut ports = Lenient {
        blobs: all["blobs"].as_array().unwrap().clone(),
        script: first["calls"].as_array().unwrap().clone(),
        at: 0,
        next_handle: 0,
        delays: Vec::new(),
        label: "drainAgent".into(),
    };
    let mut scheduler = DrainScheduler::new();
    let mut now = first["now"].as_i64().unwrap();
    scheduler.set_now(now);
    scheduler.drain_agent(&mut ports, "a1").unwrap();
    scheduler.run_scheduled(&mut ports).unwrap();
    for n in 1..refusals {
        let handle = ports.next_handle;
        now += *ports.delays.last().unwrap();
        ports.script = retry["calls"].as_array().unwrap().clone();
        ports.at = 0;
        ports.label = format!("retry {n}");
        scheduler.set_now(now);
        scheduler.fire_timer(&mut ports, &json!(handle)).unwrap();
        scheduler.run_scheduled(&mut ports).unwrap();
        assert_eq!(ports.at, ports.script.len(), "{}: fewer calls than the TypeScript retry", ports.label);
    }
    ports.delays
}

/// What `Math.min(15_000 * 2 ** (refusals - 1), 120_000)` gives.
fn ts_delay(refusals: u32) -> i64 {
    (15_000.0 * 2f64.powi(refusals as i32 - 1)).min(120_000.0) as i64
}

/// `scaffold.*` of the Rust agent-host: TS calls `project-scaffold.ts` in-process, so the recorded calls have no such step.
fn rust_only_port(name: &str) -> Option<Value> {
    match name {
        "scaffold.workingFolderParams" => Some(Value::Object(Default::default())),
        "scaffold.refreshAgentFileMap" => Some(Value::Null),
        "workspace.cliReadsWorkspace" => Some(Value::Bool(true)),
        _ => None,
    }
}

#[test]
fn qa_busy_session_backoff_for_the_first_fifty_refusals() {
    let delays = busy_delays(50);
    let want: Vec<i64> = (1..=50).map(ts_delay).collect();
    assert_eq!(delays, want);
}

/// QA bug #7 (fixed by REV-RT): from the 51st refusal in a row the wait overflowed i64 (panic in debug, wrap in
/// release). `busy_retry_delay_ms` now caps it like the TS float maths.
#[test]
fn qa_bug_7_busy_session_backoff_stays_two_minutes_after_fifty_refusals() {
    let delays = std::panic::catch_unwind(|| busy_delays(70)).unwrap_or_else(|_| panic!("the scheduler panicked (i64 overflow of the busy wait)"));
    let want: Vec<i64> = (1..=70).map(ts_delay).collect();
    assert_eq!(delays, want);
}

/// The release-build arithmetic of the old busy wait, for the bug report: what the sidecar asked the timer for before
/// the fix (plain i64 maths). It no longer runs in the scheduler; kept as the record of why the wait is capped.
#[test]
fn qa_bug_7_release_arithmetic_of_the_busy_wait() {
    let wrapped = |refusals: u32| 15_000_i64.wrapping_mul(2_i64.wrapping_pow(refusals - 1)).min(120_000);
    assert_eq!(wrapped(50), 120_000);
    assert!(wrapped(51) < 0, "{}", wrapped(51));
    assert_eq!(wrapped(64), 0);
    assert_eq!(ts_delay(51), 120_000);
}
