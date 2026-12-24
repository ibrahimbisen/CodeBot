//! `background-processes:list` and `background-processes:stop` (`src/main/ipc/background-process-handlers.ts` over
//! `src/main/background-processes.ts`): the processes that an agent left running after its app process ended.
//!
//! Owner: AGENT-ATTN. A left process is a process of this user whose parent is `init` (pid 1) or a `systemd --user`
//! reaper, and whose environment has `CODEBOT_AGENT_PROCESS=1` (`AGENT_PROCESS_VARIABLE` of `server-memory.ts`). The
//! list gives each one with the listening TCP ports of its process tree and the agent whose workspace holds its working
//! folder. Stop sends `SIGTERM` to the tree, waits up to 3 s, then sends `SIGKILL` to what is still the same process.
//!
//! The steps run the same commands, with the same arguments, limits and fallbacks, as the TypeScript module:
//! `ps -A -ww -o pid=,ppid=,uid=,lstart=,command=` (with `LC_ALL=C`), the marker read (`/proc/<pid>/environ` on Linux,
//! `ps -ww -E` elsewhere), and two `lsof -nP -F pn` reads. The machine is behind [`ProcessSystem`], so the replay test
//! (`tests/background_processes.rs`, fixture recorded from the real module) scripts it.
use crate::error::{AgentError, AgentResult, reference_from};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, require_string, scoped_payload};
use async_trait::async_trait;
use codebot_bridge::server::Registry;
use codebot_runtime::js_text::{is_js_space, utf16_head, utf16_len};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

pub const METHODS: &[&str] = &[LIST, STOP];

const LIST: &str = "background-processes:list";
const STOP: &str = "background-processes:stop";

/// `COMMAND_TIMEOUT_MS`.
pub const COMMAND_TIMEOUT_MS: u64 = 5_000;
/// `COMMAND_MAX_BUFFER`: the most bytes of one output stream (Node's `maxBuffer`).
pub const COMMAND_MAX_BUFFER: usize = 32 * 1024 * 1024;
const MAX_COMMAND_LENGTH: usize = 500;
const STOP_GRACE_MS: u64 = 3_000;
const STOP_CHECK_INTERVAL_MS: u64 = 100;
/// `Effect.forEach(..., { concurrency: 16 })` of the marker and workspace reads.
const READ_CONCURRENCY: usize = 16;
/// `AGENT_PROCESS_VARIABLE` (`src/main/server-memory.ts`).
pub const AGENT_PROCESS_VARIABLE: &str = "CODEBOT_AGENT_PROCESS";
const MARKER: &str = "CODEBOT_AGENT_PROCESS=1";

pub fn agent_process_marker() -> (String, String) {
    (AGENT_PROCESS_VARIABLE.to_owned(), "1".to_owned())
}

/// `NodeJS.Platform` as the module tests it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
    /// macOS and every other platform: the `ps -E` marker read.
    Other,
}

impl Platform {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "linux" => Platform::Linux,
            "windows" => Platform::Windows,
            _ => Platform::Other,
        }
    }

    /// From `process.platform` (the name that a fixture keeps).
    pub fn from_node(name: &str) -> Self {
        match name {
            "linux" => Platform::Linux,
            "win32" => Platform::Windows,
            _ => Platform::Other,
        }
    }
}

/// The signals of the module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// `0`: the liveness probe.
    Probe,
    Term,
    Kill,
}

/// A failed `execFile` (the Node error that `runCauseEffect` throws to the renderer).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandFailure {
    /// `error.message`: `Command failed: <command> <args>\n<stderr>`, `spawn <command> <errno>`, or
    /// `stdout maxBuffer length exceeded`.
    pub message: String,
    /// A string `error.code` (`ENOENT`, `ERR_CHILD_PROCESS_STDIO_MAXBUFFER`). The numeric code of a non-zero exit is
    /// in `exit_code`.
    pub code: Option<String>,
    /// The numeric `error.code`: the status of a process that ended by itself with a non-zero status.
    pub exit_code: Option<i32>,
    /// `error.name` when it is not `Error` (`RangeError` for the buffer limit).
    pub name: Option<String>,
}

impl CommandFailure {
    /// `Command failed: <cmd>\n<stderr>`: Node's text for a non-zero exit, a signal or the timeout.
    pub fn failed(command: &str, args: &[String], stderr: &str, exit_code: Option<i32>) -> Self {
        let mut cmd = command.to_string();
        if !args.is_empty() {
            cmd.push(' ');
            cmd.push_str(&args.join(" "));
        }
        Self { message: format!("Command failed: {cmd}\n{stderr}"), code: None, exit_code, name: None }
    }

    /// The error of the channel: `errorReference` reads a string `code` before the message rules, and the error's
    /// name last.
    pub fn into_agent_error(self) -> AgentError {
        let mut error = AgentError::new(self.message);
        if let Some(reference) = self.code.as_deref().and_then(code_reference) {
            error.reference = Some(reference);
        }
        if let Some(name) = self.name {
            if error.reference.is_none() {
                error.reference = reference_from(&["error", &name]);
            }
            error.name = Some(name);
        }
        error
    }
}

/// `codeReference` of a code that is a reference part.
fn code_reference(code: &str) -> Option<String> {
    let part = !code.is_empty()
        && code.len() <= 40
        && code.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !part {
        return None;
    }
    let upper = |rest: &str| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    if code.strip_prefix("SQLITE_").is_some_and(upper) {
        return reference_from(&["sqlite", code]);
    }
    if code.strip_prefix("ERR_").is_some_and(upper) || code.strip_prefix('E').is_some_and(upper) {
        return reference_from(&["errno", code]);
    }
    reference_from(&["code", code])
}

/// The machine as the module uses it.
#[async_trait]
pub trait ProcessSystem: Send + Sync {
    fn platform(&self) -> Platform;
    /// `run(command, args)` of the module: `execFile(command, args, { encoding: "utf8", timeout: 5000, maxBuffer: 32
    /// MiB, env })` with `LC_ALL=C` for `ps`; an `lsof` that ends with status 1 gives its output.
    async fn run(&self, command: &str, args: &[String]) -> Result<String, CommandFailure>;
    /// `readFile("/proc/<pid>/environ", "latin1")`; `None` when it fails.
    async fn read_environ(&self, pid: i64) -> Option<Vec<u8>>;
    /// `realpath(path)`; `None` when it fails.
    async fn realpath(&self, path: &str) -> Option<String>;
    /// `process.getuid?.() ?? -1`.
    fn uid(&self) -> i64;
    /// `process.pid`.
    fn pid(&self) -> i64;
    /// `process.kill(pid, signal)`: true when it did not throw.
    fn signal(&self, pid: i64, signal: Signal) -> bool;
    /// `Effect.sleep(ms)`.
    async fn sleep(&self, ms: u64);
    /// `path.sep`.
    fn separator(&self) -> char {
        std::path::MAIN_SEPARATOR
    }
}

/// One row of the process table.
#[derive(Debug, Clone, PartialEq)]
struct ProcessRow {
    pid: i64,
    ppid: i64,
    uid: i64,
    started_at: i64,
    command: String,
}

struct LeftProcess {
    root: ProcessRow,
    tree: Vec<ProcessRow>,
}

/// An agent as the list reads it (`BackgroundProcessAgent`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessAgent {
    pub id: String,
    pub workspace_path: String,
}

impl ProcessAgent {
    /// From an `AgentSummary`.
    pub fn from_summary(summary: &Value) -> Option<Self> {
        Some(Self {
            id: summary.get("id")?.as_str()?.to_string(),
            workspace_path: summary.get("workspacePath")?.as_str()?.to_string(),
        })
    }
}

/// `.` of a JavaScript `u` regex without `s`: any code point but a line terminator.
fn dot(c: char) -> bool {
    !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn take_digits(text: &str) -> (&str, &str) {
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    text.split_at(end)
}

fn skip_spaces(text: &str) -> &str {
    text.trim_start_matches(is_js_space)
}

/// `\s+` before a token that cannot start with a space: all the spaces, at least one.
fn spaces1(text: &str) -> Option<&str> {
    let rest = skip_spaces(text);
    (rest.len() < text.len()).then_some(rest)
}

/// `\d+` before `\s+`: the whole run of digits, at least one.
fn digits1(text: &str) -> Option<(&str, &str)> {
    let (digits, rest) = take_digits(text);
    (!digits.is_empty()).then_some((digits, rest))
}

/// `\w{3}` before `\s+`: exactly three ASCII word characters.
fn word3(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    (bytes.len() >= 3 && bytes[..3].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')).then(|| &text[3..])
}

/// `^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\w{3}\s+\w{3}\s+\d+\s+[\d:]{8}\s+\d{4})\s+(.+?)\s*$` (with `u`): pid, ppid, uid,
/// start text and command. Each token before the command is followed by a space that it cannot contain, so it has one
/// way to match; the command is the rest without its trailing spaces, as the backtracking engine finds it.
fn match_row(line: &str) -> Option<(&str, &str, &str, &str, &str)> {
    let (pid, rest) = digits1(skip_spaces(line))?;
    let (ppid, rest) = digits1(spaces1(rest)?)?;
    let (uid, rest) = digits1(spaces1(rest)?)?;
    let start_begin = spaces1(rest)?;
    let rest = spaces1(word3(start_begin)?)?;
    let rest = spaces1(word3(rest)?)?;
    let (_, rest) = digits1(rest)?;
    let rest = spaces1(rest)?;
    if rest.bytes().take_while(|b| b.is_ascii_digit() || *b == b':').count() != 8 {
        return None;
    }
    let rest = spaces1(&rest[8..])?;
    let (year, after_year) = take_digits(rest);
    if year.len() != 4 {
        return None;
    }
    let start = &start_begin[..start_begin.len() - after_year.len()];
    let tail = spaces1(after_year)?;
    let spaces = &after_year[..after_year.len() - tail.len()];
    let command = tail.trim_end_matches(is_js_space);
    if !command.is_empty() {
        // `.+?` cannot cross a line terminator, and `\s*$` must take all that follows.
        return command.chars().all(dot).then_some((pid, ppid, uid, start, command));
    }
    // Only spaces after the year: `\s+` gives back the last space that `.` can take, keeping at least one.
    let (index, last) = spaces.char_indices().skip(1).filter(|(_, c)| dot(*c)).last()?;
    Some((pid, ppid, uid, start, &spaces[index..index + last.len_utf8()]))
}

/// JavaScript's `Number(text)` (`StringToNumber`): decimal (with sign, fraction and exponent), `0x`/`0o`/`0b`
/// integers, `Infinity`; an empty or all-space text is 0; anything else is NaN.
pub fn js_number(text: &str) -> f64 {
    let text = text.trim_matches(is_js_space);
    if text.is_empty() {
        return 0.0;
    }
    for (prefixes, radix) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(digits) = text.strip_prefix(prefixes[0]).or_else(|| text.strip_prefix(prefixes[1])) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |value, c| value * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)));
        }
    }
    let (sign, body) = match text.as_bytes()[0] {
        b'+' => (1.0, &text[1..]),
        b'-' => (-1.0, &text[1..]),
        _ => (1.0, text),
    };
    if body == "Infinity" {
        return sign * f64::INFINITY;
    }
    let bytes = body.as_bytes();
    let integer = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let mut index = integer;
    let mut fraction = 0;
    if bytes.get(index) == Some(&b'.') {
        fraction = bytes[index + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
        index += 1 + fraction;
    }
    if integer == 0 && fraction == 0 {
        return f64::NAN;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        let mut exponent = index + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let digits = bytes[exponent..].iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            return f64::NAN;
        }
        index = exponent + digits;
    }
    if index != bytes.len() {
        return f64::NAN;
    }
    body.parse::<f64>().map_or(f64::NAN, |value| sign * value)
}

/// A whole number that an `i64` holds exactly (`Number.isInteger`, for the pid keys and the ports).
fn whole(value: f64) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    (value.is_finite() && value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_992.0).then_some(value as i64)
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];

/// `Date.parse` of an `lstart` text (`Thu Dec 10 01:43:45 2026` with `LC_ALL=C`) as V8 reads it: a local time in
/// `zone` (a repeated hour takes the earlier time, a skipped one moves forward), the weekday word ignored, the month by
/// its name. A day past the month's end carries over (`MakeDay`). `None` is NaN.
pub fn parse_lstart(text: &str, zone: &jiff::tz::TimeZone) -> Option<i64> {
    let parts: Vec<&str> = text.split(is_js_space).filter(|part| !part.is_empty()).collect();
    let [_weekday, month, day, clock, year] = parts.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|name| month.eq_ignore_ascii_case(name))?;
    let day: i64 = day.parse().ok()?;
    let clock: Vec<&str> = clock.split(':').collect();
    let [hour, minute, second] = clock.as_slice() else {
        return None;
    };
    let number = |text: &str| -> Option<i64> {
        (!text.is_empty() && text.len() <= 2 && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().ok())?
    };
    let (hour, minute, second) = (number(hour)?, number(minute)?, number(second)?);
    let year: i16 = year.parse().ok()?;
    if !(1..=31).contains(&day) || minute > 59 || second > 59 || hour > 24 || (hour == 24 && (minute > 0 || second > 0)) {
        return None;
    }
    let month = i8::try_from(month + 1).ok()?;
    let first = jiff::civil::date(year, month, 1).to_datetime(jiff::civil::Time::midnight());
    let local = first
        .checked_add(jiff::Span::new().days(day - 1))
        .ok()?
        .checked_add(jiff::Span::new().hours(hour).minutes(minute).seconds(second))
        .ok()?;
    let timestamp = zone.to_ambiguous_timestamp(local).compatible().ok()?;
    Some(timestamp.as_millisecond())
}

fn parse_process_table(text: &str, zone: &jiff::tz::TimeZone) -> Vec<ProcessRow> {
    let mut rows = Vec::new();
    for line in text.split('\n') {
        let Some((pid, ppid, uid, started, command)) = match_row(line) else {
            continue;
        };
        let Some(started_at) = parse_lstart(started, zone) else {
            continue;
        };
        let (Ok(pid), Ok(ppid), Ok(uid)) = (pid.parse(), ppid.parse(), uid.parse()) else {
            continue;
        };
        rows.push(ProcessRow { pid, ppid, uid, started_at, command: command.to_string() });
    }
    rows
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

/// `readProcessTable`.
async fn read_process_table(
    system: &dyn ProcessSystem,
    zone: &jiff::tz::TimeZone,
) -> Result<Vec<ProcessRow>, CommandFailure> {
    let text = system.run("ps", &strings(&["-A", "-ww", "-o", "pid=,ppid=,uid=,lstart=,command="])).await?;
    Ok(parse_process_table(&text, zone))
}

/// `^\s*(\d+)\s(.*)$` (with `u`): the pid and the rest of a `ps -E` line.
fn match_marked_line(line: &str) -> Option<(&str, &str)> {
    let (pid, rest) = digits1(skip_spaces(line))?;
    let first = rest.chars().next().filter(|c| is_js_space(*c))?;
    let tail = &rest[first.len_utf8()..];
    tail.chars().all(dot).then_some((pid, tail))
}

/// Runs the futures together and gives their results in order (`Effect.forEach` of reads that cannot fail).
async fn join_all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    let mut futures: Vec<_> = futures.into_iter().map(Box::pin).collect();
    let mut results: Vec<Option<F::Output>> = futures.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        let mut done = true;
        for (future, result) in futures.iter_mut().zip(results.iter_mut()) {
            if result.is_none() {
                match future.as_mut().poll(context) {
                    std::task::Poll::Ready(value) => *result = Some(value),
                    std::task::Poll::Pending => done = false,
                }
            }
        }
        if done { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await;
    results.into_iter().flatten().collect()
}

/// `markedProcesses(platform, candidates)`.
async fn marked_processes(system: &dyn ProcessSystem, candidates: &[i64]) -> Result<HashSet<i64>, CommandFailure> {
    let mut marked = HashSet::new();
    if candidates.is_empty() {
        return Ok(marked);
    }
    if system.platform() == Platform::Linux {
        let needle = format!("\0{MARKER}\0");
        for chunk in candidates.chunks(READ_CONCURRENCY) {
            let environments = join_all(chunk.iter().map(|pid| system.read_environ(*pid)).collect()).await;
            for (pid, environment) in chunk.iter().zip(environments) {
                let Some(environment) = environment else { continue };
                let mut framed = Vec::with_capacity(environment.len() + 2);
                framed.push(0);
                framed.extend_from_slice(&environment);
                framed.push(0);
                if framed.windows(needle.len()).any(|window| window == needle.as_bytes()) {
                    marked.insert(*pid);
                }
            }
        }
        return Ok(marked);
    }
    let list = candidates.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let text = system.run("ps", &strings(&["-ww", "-E", "-o", "pid=,command=", "-p", &list])).await?;
    let needle = format!(" {MARKER} ");
    for line in text.split('\n') {
        if let Some((pid, rest)) = match_marked_line(line)
            && format!(" {rest} ").contains(&needle)
            && let Ok(pid) = pid.parse()
        {
            marked.insert(pid);
        }
    }
    Ok(marked)
}

/// `(^|\/)systemd --user\b`.
fn is_user_reaper(command: &str) -> bool {
    const NEEDLE: &str = "systemd --user";
    command.match_indices(NEEDLE).any(|(start, _)| {
        let end = start + NEEDLE.len();
        let before = start == 0 || command.as_bytes()[start - 1] == b'/';
        let after = command.as_bytes().get(end).is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
        before && after
    })
}

/// `findLeftProcesses(platform)`.
async fn find_left_processes(
    system: &dyn ProcessSystem,
    zone: &jiff::tz::TimeZone,
) -> Result<Vec<LeftProcess>, CommandFailure> {
    let rows = read_process_table(system, zone).await?;
    let uid = system.uid();
    let own_pid = system.pid();
    let mut children: HashMap<i64, Vec<usize>> = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        children.entry(row.ppid).or_default().push(index);
    }
    let reapers: HashSet<i64> =
        rows.iter().filter(|row| row.uid == uid && is_user_reaper(&row.command)).map(|row| row.pid).collect();
    let candidates: Vec<usize> = (0..rows.len())
        .filter(|index| {
            let row = &rows[*index];
            row.uid == uid && row.pid != own_pid && (row.ppid == 1 || reapers.contains(&row.ppid))
        })
        .collect();
    let marked = marked_processes(system, &candidates.iter().map(|index| rows[*index].pid).collect::<Vec<_>>()).await?;
    let mut left = Vec::new();
    for root in candidates {
        if !marked.contains(&rows[root].pid) {
            continue;
        }
        let mut tree = vec![root];
        // A row that is its own ancestor (pid 0 on macOS) would make the TypeScript walk endless; no root reaches one.
        let mut seen = HashSet::from([root]);
        let mut index = 0;
        while index < tree.len() {
            for kid in children.get(&rows[tree[index]].pid).map(Vec::as_slice).unwrap_or_default() {
                if seen.insert(*kid) {
                    tree.push(*kid);
                }
            }
            index += 1;
        }
        if tree.iter().any(|row| rows[*row].pid == own_pid) {
            continue;
        }
        left.push(LeftProcess { root: rows[root].clone(), tree: tree.into_iter().map(|row| rows[row].clone()).collect() });
    }
    Ok(left)
}

fn process_id(row: &ProcessRow) -> String {
    format!("{}:{}", row.pid, row.started_at)
}

/// `parseLsof`: the `n` lines after each `p` line, by pid (a repeated pid starts a new list).
fn parse_lsof(text: &str) -> HashMap<i64, Vec<String>> {
    let mut names: HashMap<i64, Vec<String>> = HashMap::new();
    // `None` before the first `p` line; `Some(None)` after a `p` line whose pid no integer pid can equal.
    let mut current: Option<Option<i64>> = None;
    for line in text.split('\n') {
        if let Some(pid) = line.strip_prefix('p') {
            let key = whole(js_number(pid));
            if let Some(key) = key {
                names.insert(key, Vec::new());
            }
            current = Some(key);
        } else if let Some(name) = line.strip_prefix('n')
            && let Some(Some(key)) = current
            && let Some(list) = names.get_mut(&key)
        {
            list.push(name.to_string());
        }
    }
    names
}

/// `lsof(args)`: an empty map when the command fails.
async fn lsof(system: &dyn ProcessSystem, args: &[&str]) -> HashMap<i64, Vec<String>> {
    let mut all = strings(&["-nP", "-F", "pn"]);
    all.extend(strings(args));
    system.run("lsof", &all).await.map(|text| parse_lsof(&text)).unwrap_or_default()
}

/// `ownerOf(cwd, agents)`: the agent with the longest workspace path that holds `cwd`.
fn owner_of(cwd: Option<&str>, agents: &[ProcessAgent], separator: char) -> Option<String> {
    let cwd = cwd?;
    let mut owner: Option<&ProcessAgent> = None;
    for agent in agents {
        let inside = cwd == agent.workspace_path
            || cwd.strip_prefix(agent.workspace_path.as_str()).is_some_and(|rest| rest.starts_with(separator));
        let longer =
            owner.is_none_or(|current| utf16_len(&agent.workspace_path) > utf16_len(&current.workspace_path));
        if inside && longer {
            owner = Some(agent);
        }
    }
    owner.map(|agent| agent.id.clone())
}

/// `listBackgroundProcesses(platform, agents)`: `None` on Windows. `redact` is `redactText`.
pub async fn list_background_processes(
    system: &dyn ProcessSystem,
    zone: &jiff::tz::TimeZone,
    agents: &[ProcessAgent],
    redact: &(dyn Fn(&str) -> String + Sync),
) -> Result<Option<Vec<Value>>, CommandFailure> {
    if system.platform() == Platform::Windows {
        return Ok(None);
    }
    let left = find_left_processes(system, zone).await?;
    if left.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let roots = left.iter().map(|process| process.root.pid.to_string()).collect::<Vec<_>>().join(",");
    let every_pid =
        left.iter().flat_map(|process| process.tree.iter().map(|row| row.pid.to_string())).collect::<Vec<_>>().join(",");
    let cwd_args = ["-a", "-d", "cwd", "-p", roots.as_str()];
    let listen_args = ["-a", "-iTCP", "-sTCP:LISTEN", "-p", every_pid.as_str()];
    let (cwds, listening) = tokio::join!(lsof(system, &cwd_args), lsof(system, &listen_args));
    let mut workspaces = Vec::with_capacity(agents.len());
    for chunk in agents.chunks(READ_CONCURRENCY) {
        let paths = join_all(chunk.iter().map(|agent| system.realpath(&agent.workspace_path)).collect()).await;
        for (agent, path) in chunk.iter().zip(paths) {
            let workspace_path = path.unwrap_or_else(|| agent.workspace_path.clone());
            workspaces.push(ProcessAgent { id: agent.id.clone(), workspace_path });
        }
    }
    let separator = system.separator();
    let mut processes: Vec<(i64, Value)> = left
        .iter()
        .map(|LeftProcess { root, tree }| {
            let mut ports: Vec<i64> = Vec::new();
            for row in tree {
                for address in listening.get(&row.pid).map(Vec::as_slice).unwrap_or_default() {
                    let tail = address.rfind(':').map_or(address.as_str(), |colon| &address[colon + 1..]);
                    if let Some(port) = whole(js_number(tail))
                        && port > 0
                        && !ports.contains(&port)
                    {
                        ports.push(port);
                    }
                }
            }
            ports.sort_unstable();
            let cwd = cwds.get(&root.pid).and_then(|names| names.first()).map(String::as_str);
            let process = json!({
                "id": process_id(root),
                "pid": root.pid,
                "command": utf16_head(&redact(&root.command), MAX_COMMAND_LENGTH),
                "startedAt": root.started_at,
                "ports": ports,
                "agentId": owner_of(cwd, &workspaces, separator),
            });
            (root.started_at, process)
        })
        .collect();
    processes.sort_by_key(|(started_at, _)| std::cmp::Reverse(*started_at));
    Ok(Some(processes.into_iter().map(|(_, process)| process).collect()))
}

/// `stopBackgroundProcess(platform, id)`.
pub async fn stop_background_process(
    system: &dyn ProcessSystem,
    zone: &jiff::tz::TimeZone,
    id: &str,
) -> Result<(), CommandFailure> {
    if system.platform() == Platform::Windows {
        return Ok(());
    }
    let left = find_left_processes(system, zone).await?;
    let Some(found) = left.into_iter().find(|process| process_id(&process.root) == id) else {
        return Ok(());
    };
    let pids: Vec<i64> = found.tree.iter().map(|row| row.pid).collect();
    for pid in &pids {
        system.signal(*pid, Signal::Term);
    }
    let mut waited = 0;
    while waited < STOP_GRACE_MS {
        if !pids.iter().any(|pid| system.signal(*pid, Signal::Probe)) {
            return Ok(());
        }
        system.sleep(STOP_CHECK_INTERVAL_MS).await;
        waited += STOP_CHECK_INTERVAL_MS;
    }
    let current: HashMap<i64, i64> =
        read_process_table(system, zone).await?.into_iter().map(|row| (row.pid, row.started_at)).collect();
    for row in &found.tree {
        if current.get(&row.pid) == Some(&row.started_at) {
            system.signal(row.pid, Signal::Kill);
        }
    }
    Ok(())
}

/// The machine of this process.
pub struct SystemProcesses;

#[async_trait]
impl ProcessSystem for SystemProcesses {
    fn platform(&self) -> Platform {
        Platform::current()
    }

    async fn run(&self, command: &str, args: &[String]) -> Result<String, CommandFailure> {
        system::exec_file(command, args).await
    }

    async fn read_environ(&self, pid: i64) -> Option<Vec<u8>> {
        tokio::fs::read(format!("/proc/{pid}/environ")).await.ok()
    }

    async fn realpath(&self, path: &str) -> Option<String> {
        tokio::fs::canonicalize(path).await.ok().map(|path| path.to_string_lossy().into_owned())
    }

    fn uid(&self) -> i64 {
        system::uid()
    }

    fn pid(&self) -> i64 {
        i64::from(std::process::id())
    }

    fn signal(&self, pid: i64, signal: Signal) -> bool {
        system::signal(pid, signal)
    }

    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

mod system {
    use super::{COMMAND_MAX_BUFFER, COMMAND_TIMEOUT_MS, CommandFailure, Signal};
    use std::process::Stdio;
    use tokio::io::{AsyncRead, AsyncReadExt};

    #[cfg(unix)]
    pub fn uid() -> i64 {
        i64::from(nix::unistd::getuid().as_raw())
    }

    #[cfg(not(unix))]
    pub fn uid() -> i64 {
        -1
    }

    #[cfg(unix)]
    pub fn signal(pid: i64, signal: Signal) -> bool {
        use nix::sys::signal::{Signal as Unix, kill};
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        let number = match signal {
            Signal::Probe => None,
            Signal::Term => Some(Unix::SIGTERM),
            Signal::Kill => Some(Unix::SIGKILL),
        };
        kill(nix::unistd::Pid::from_raw(pid), number).is_ok()
    }

    #[cfg(not(unix))]
    pub fn signal(_pid: i64, _signal: Signal) -> bool {
        false
    }

    /// Node's name of a spawn errno (`uv_err_name`) for the failures that a spawn can have.
    fn errno_name(error: &std::io::Error) -> &'static str {
        #[cfg(unix)]
        if let Some(code) = error.raw_os_error() {
            return match code {
                libc::ENOENT => "ENOENT",
                libc::EACCES => "EACCES",
                libc::EPERM => "EPERM",
                libc::ENOEXEC => "ENOEXEC",
                libc::E2BIG => "E2BIG",
                libc::ENOMEM => "ENOMEM",
                libc::EAGAIN => "EAGAIN",
                libc::EMFILE => "EMFILE",
                libc::ENFILE => "ENFILE",
                libc::ENOTDIR => "ENOTDIR",
                libc::ELOOP => "ELOOP",
                libc::ENAMETOOLONG => "ENAMETOOLONG",
                _ => "UNKNOWN",
            };
        }
        match error.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            _ => "UNKNOWN",
        }
    }

    /// A stream up to the buffer limit; true when it went over.
    async fn read_limited(mut stream: impl AsyncRead + Unpin) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => return (out, false),
                Ok(read) => {
                    out.extend_from_slice(&buffer[..read]);
                    if out.len() > COMMAND_MAX_BUFFER {
                        return (out, true);
                    }
                }
            }
        }
    }

    /// `run(command, args)` of the module: `execFile` with Node's errors; an `lsof` that ends with status 1 gives its
    /// output.
    pub async fn exec_file(command: &str, args: &[String]) -> Result<String, CommandFailure> {
        let mut process = tokio::process::Command::new(command);
        process.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        codebot_bridge::process::hide_console(process.as_std_mut());
        if command == "ps" {
            process.env("LC_ALL", "C");
        }
        let mut child = match process.spawn() {
            Ok(child) => child,
            Err(error) => {
                let code = errno_name(&error);
                return Err(CommandFailure {
                    message: format!("spawn {command} {code}"),
                    code: Some(code.to_string()),
                    exit_code: None,
                    name: None,
                });
            }
        };
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(CommandFailure::failed(command, args, "", None));
        };
        let output = async {
            let ((out, out_over), (err, err_over)) = tokio::join!(read_limited(stdout), read_limited(stderr));
            (out, err, out_over, err_over)
        };
        tokio::pin!(output);
        let timeout = tokio::time::sleep(std::time::Duration::from_millis(COMMAND_TIMEOUT_MS));
        tokio::pin!(timeout);
        let mut timed_out = false;
        let (out, err, out_over, err_over) = tokio::select! {
            read = &mut output => read,
            () = &mut timeout => {
                // Node sends `SIGTERM` (`killSignal`) and reports when the process has ended.
                timed_out = true;
                if let Some(pid) = child.id() {
                    signal(i64::from(pid), Signal::Term);
                }
                output.await
            }
        };
        if out_over || err_over {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(CommandFailure {
                message: format!("{} maxBuffer length exceeded", if out_over { "stdout" } else { "stderr" }),
                code: Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER".to_string()),
                exit_code: None,
                name: Some("RangeError".to_string()),
            });
        }
        let exit_code = child.wait().await.ok().and_then(|status| status.code());
        let stdout = String::from_utf8_lossy(&out).into_owned();
        if !timed_out && (exit_code == Some(0) || (command == "lsof" && exit_code == Some(1))) {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&err);
        Err(CommandFailure::failed(command, args, &stderr, if timed_out { None } else { exit_code }))
    }
}

/// The payload of `background-processes:stop`: `requireString(value, "id", INPUT_LIMITS.identifier)`.
fn decode_id(params: &Value) -> AgentResult<String> {
    let payload = scoped_payload(params)?;
    require_string(Some(&payload), "id", IDENTIFIER_LIMIT)
}

/// The agents of the list: `service.listAgents()` of the installed agent service.
async fn process_agents(host: &AgentHost) -> AgentResult<Vec<ProcessAgent>> {
    let agents = codebot_app_services::AgentService::list_agents(host).await.map_err(|error| {
        let mut failure = AgentError::new(error.message);
        failure.reference = error.reference;
        failure
    })?;
    Ok(agents.iter().filter_map(ProcessAgent::from_summary).collect())
}

/// The time zone of `Date.parse` (the process's local zone).
pub fn system_zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC)
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let list_host = Arc::clone(host);
    registry.register(LIST, move |call| {
        let host = Arc::clone(&list_host);
        async move {
            host.remember(&call);
            scoped_payload(&call.params)?;
            let agents = process_agents(&host).await?;
            let redact = |text: &str| host.parts().redact_text(text);
            let listed = list_background_processes(&SystemProcesses, &system_zone(), &agents, &redact)
                .await
                .map_err(CommandFailure::into_agent_error)?;
            Ok(listed.map_or(Value::Null, Value::from))
        }
    });
    let stop_host = Arc::clone(host);
    registry.register(STOP, move |call| {
        let host = Arc::clone(&stop_host);
        async move {
            host.remember(&call);
            let id = decode_id(&call.params)?;
            stop_background_process(&SystemProcesses, &system_zone(), &id)
                .await
                .map_err(CommandFailure::into_agent_error)?;
            Ok(Value::Null)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_match_like_the_regex() {
        let line = "  4321     1   501 Thu Dec 10 01:43:45 2026     /bin/sleep 100   ";
        assert_eq!(match_row(line), Some(("4321", "1", "501", "Thu Dec 10 01:43:45 2026", "/bin/sleep 100")));
        assert_eq!(match_row("1 2 3 Thu Dec  4 01:43:45 2026 x").map(|row| row.3), Some("Thu Dec  4 01:43:45 2026"));
        assert_eq!(match_row("1 2 3 Thu Dec 4 01:43:45 2026   ").map(|row| row.4), Some(" "));
        assert_eq!(match_row("1 2 3 Thu Dec 4 01:43:45 2026 "), None);
        assert_eq!(match_row("1 2 3 Thu Dec 4 01:43:45 2026 a\rb"), None);
        assert_eq!(match_row("1 2 3 Thu Dec 4 01:43:45 2026 ab \r").map(|row| row.4), Some("ab"));
        assert_eq!(match_row("1 2 3 Thurs Dec 4 01:43:45 2026 x"), None);
        assert_eq!(match_row("1 2 3 Thu Dec 4 1:43:45 2026 x"), None);
        assert_eq!(match_row("1 2 3 Thu Dec 4 01:43:45 20261 x"), None);
    }

    #[test]
    fn numbers_like_javascript() {
        assert_eq!(js_number("3000"), 3000.0);
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" 80 "), 80.0);
        assert_eq!(js_number("0x1A"), 26.0);
        assert_eq!(js_number("1e3"), 1000.0);
        assert!(js_number("*").is_nan());
        assert!(js_number("12a").is_nan());
        assert_eq!(js_number("-Infinity"), f64::NEG_INFINITY);
    }

    #[test]
    fn lstart_is_local_time() {
        let chicago = jiff::tz::TimeZone::get("America/Chicago").unwrap();
        assert_eq!(parse_lstart("Thu Dec 10 01:43:45 2026", &chicago), Some(1_796_888_625_000));
        assert_eq!(parse_lstart("Mon Feb 30 00:00:00 2026", &jiff::tz::TimeZone::UTC), parse_lstart("x Mar 2 00:00:00 2026", &jiff::tz::TimeZone::UTC));
        assert_eq!(parse_lstart("Thu Dek 10 01:43:45 2026", &chicago), None);
        // `TZ=America/Chicago node -e 'Date.parse("Mon Feb 30 00:00:00 2026")'`: the day overflows into March.
        assert_eq!(parse_lstart("Mon Feb 30 00:00:00 2026", &chicago), Some(1_772_431_200_000));
    }

    #[test]
    fn lsof_fields() {
        let parsed = parse_lsof("p12\nn/work\np13\nn*:3000\nn127.0.0.1:8080\nnx\n");
        assert_eq!(parsed.get(&12), Some(&vec!["/work".to_string()]));
        assert_eq!(parsed.get(&13).map(Vec::len), Some(3));
    }

    #[test]
    fn reapers_and_owners() {
        assert!(is_user_reaper("/lib/systemd/systemd --user"));
        assert!(is_user_reaper("systemd --user"));
        assert!(!is_user_reaper("xsystemd --user"));
        assert!(!is_user_reaper("/lib/systemd/systemd --users"));
        let agents = [
            ProcessAgent { id: "a".into(), workspace_path: "/w".into() },
            ProcessAgent { id: "b".into(), workspace_path: "/w/b".into() },
        ];
        assert_eq!(owner_of(Some("/w/b/c"), &agents, '/').as_deref(), Some("b"));
        assert_eq!(owner_of(Some("/w/bc"), &agents, '/').as_deref(), Some("a"));
        assert_eq!(owner_of(Some("/x"), &agents, '/'), None);
        assert_eq!(owner_of(None, &agents, '/'), None);
    }

    #[test]
    fn errors_keep_node_texts_and_references() {
        let failed = CommandFailure::failed("ps", &strings(&["-A"]), "boom", Some(1)).into_agent_error();
        assert_eq!(failed.message, "Command failed: ps -A\nboom");
        assert_eq!(failed.reference, None);
        let missing = CommandFailure { message: "spawn ps ENOENT".into(), code: Some("ENOENT".into()), exit_code: None, name: None };
        assert_eq!(missing.into_agent_error().reference.as_deref(), Some("errno/ENOENT"));
    }
}
