use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::store::{MemberSummary, SharedTeamStore};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Map, Value, json};

use crate::error::HostError;
use crate::preference::PreferenceStore;
use crate::remote_control::REMOTE_CONTROL_ACCESS;

pub const REMOTE_TOOLS_POLICY_FILE: &str = "codebot-remote-tools-policy-v1.json";

const READ_CHUNK: usize = 64 * 1024;
const ANSWER_CHUNK: usize = 64 * 1024;
const MAX_INPUT: usize = 128 * 1024;
const MAX_WAITING_INPUT: usize = 8 * 1024 * 1024;
const MIN_SIZE: u64 = 2;
const MAX_SIZE: u64 = 1000;
const SWEEP: Duration = Duration::from_secs(5);
const ROOM_CHECK: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub per_member: usize,
    pub total: usize,
    pub kept_output: usize,
    pub unread_output: usize,
    pub follows: Duration,
    pub idle: Duration,
    pub ended: Duration,
    pub longest_wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_member: 8,
            total: 16,
            kept_output: 1024 * 1024,
            unread_output: 256 * 1024,
            follows: Duration::from_secs(10),
            idle: Duration::from_secs(30 * 60),
            ended: Duration::from_secs(5 * 60),
            longest_wait: Duration::from_secs(10),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolsError {
    Forbidden,
    Closed,
    TooMany,
    InputOrder,
    InputFull,
    InputTooLong,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalRecord {
    pub opened: bool,
    pub member_id: String,
    pub member_name: String,
}

pub type Recorder = Box<dyn Fn(TerminalRecord) + Send + Sync>;

pub fn default_policy() -> Map<String, Value> {
    Map::from_iter([("access".to_string(), Value::from("owner"))])
}

fn decode_policy(parsed: &Value) -> Option<Map<String, Value>> {
    let record = parsed.as_object()?;
    if record.get("version") != Some(&json!(1)) {
        return None;
    }
    parse_policy(parsed)
}

pub fn parse_policy(value: &Value) -> Option<Map<String, Value>> {
    let access = value.get("access").and_then(Value::as_str).filter(|access| REMOTE_CONTROL_ACCESS.contains(access))?;
    Some(Map::from_iter([("access".to_string(), Value::from(access))]))
}

fn allows_role(access: &str, role: TeamRole) -> bool {
    match access {
        "members" => true,
        "admins" => can_administer_server(Some(role)),
        _ => role == TeamRole::Owner,
    }
}

#[derive(Clone, Debug)]
struct Holder {
    member_id: String,
    session_id: String,
    name: String,
    role: TeamRole,
    stored_role: Option<TeamRole>,
}

impl Holder {
    fn is(&self, member: &MemberSummary, session_id: &str) -> bool {
        self.member_id == member.id && self.session_id == session_id
    }
}

struct Control {
    master: Box<dyn MasterPty + Send>,
    killer: Box<dyn ChildKiller + Send + Sync>,
}

struct Input {
    sequence: u64,
    queue: mpsc::Sender<String>,
    waiting: Arc<AtomicUsize>,
}

impl Input {
    fn start(mut writer: Box<dyn Write + Send>) -> std::io::Result<Self> {
        let (queue, queued) = mpsc::channel::<String>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = Arc::clone(&waiting);
        std::thread::Builder::new().name("remote-terminal-write".into()).spawn(move || {
            for data in queued {
                let written = writer.write_all(data.as_bytes()).and_then(|()| writer.flush());
                left.fetch_sub(data.len(), Ordering::Relaxed);
                if written.is_err() {
                    break;
                }
            }
        })?;
        Ok(Self { sequence: 0, queue, waiting })
    }

    fn write(&mut self, sequence: u64, data: &str) -> Result<u64, ToolsError> {
        if sequence <= self.sequence {
            return Ok(self.sequence);
        }
        if sequence != self.sequence + 1 {
            return Err(ToolsError::InputOrder);
        }
        if self.waiting.load(Ordering::Relaxed) + data.len() > MAX_WAITING_INPUT {
            return Err(ToolsError::InputFull);
        }
        self.waiting.fetch_add(data.len(), Ordering::Relaxed);
        self.queue.send(data.to_owned()).map_err(|_| ToolsError::Closed)?;
        self.sequence = sequence;
        Ok(sequence)
    }
}

struct Output {
    text: String,
    start: u64,
    confirmed: u64,
    readers: usize,
    last_read: Instant,
    exit: Option<Option<u32>>,
    ended_at: Option<Instant>,
    closed: bool,
}

impl Output {
    fn new() -> Self {
        Self {
            text: String::new(),
            start: 0,
            confirmed: 0,
            readers: 0,
            last_read: Instant::now(),
            exit: None,
            ended_at: None,
            closed: false,
        }
    }

    fn end(&self) -> u64 {
        self.start + self.text.len() as u64
    }

    fn append(&mut self, data: &str, limit: usize) {
        self.text.push_str(data);
        if self.text.len() > limit {
            let mut cut = self.text.len() - limit;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
            self.start += cut as u64;
        }
    }

    fn unread(&self) -> usize {
        usize::try_from(self.end() - self.confirmed.clamp(self.start, self.end())).unwrap_or(usize::MAX)
    }

    fn followed(&self, follows: Duration) -> bool {
        self.readers > 0 || self.last_read.elapsed() < follows
    }

    fn after(&self, position: u64) -> (u64, String) {
        let from = position.clamp(self.start, self.end());
        let mut first = usize::try_from(from - self.start).unwrap_or(self.text.len());
        while !self.text.is_char_boundary(first) {
            first += 1;
        }
        let mut last = self.text.len().min(first + ANSWER_CHUNK);
        while !self.text.is_char_boundary(last) {
            last -= 1;
        }
        (self.start + first as u64, self.text[first..last].to_owned())
    }
}

struct Terminal {
    id: String,
    key: String,
    holder: Holder,
    shell: String,
    cwd: String,
    started_at: u64,
    control: Mutex<Option<Control>>,
    input: Mutex<Input>,
    output: Mutex<Output>,
    room: Condvar,
    news: tokio::sync::Notify,
    recorded_end: AtomicBool,
}

struct Reading<'a>(&'a Terminal);

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        let mut output = self.0.output();
        output.readers = output.readers.saturating_sub(1);
        output.last_read = Instant::now();
    }
}

impl Terminal {
    fn output(&self) -> MutexGuard<'_, Output> {
        self.output.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn info(&self) -> Value {
        json!({
            "id": self.id,
            "shell": self.shell,
            "cwd": self.cwd,
            "startedAt": self.started_at,
            "running": self.output().exit.is_none(),
        })
    }

    fn start_reading(&self, position: u64) -> Reading<'_> {
        let mut output = self.output();
        output.readers += 1;
        output.confirmed = output.confirmed.max(position);
        drop(output);
        self.room.notify_all();
        Reading(self)
    }

    fn answer(&self, position: u64, at_once: bool) -> Result<Option<Value>, ToolsError> {
        let input_sequence = self.input.lock().unwrap_or_else(PoisonError::into_inner).sequence;
        let output = self.output();
        if output.closed {
            return Err(ToolsError::Closed);
        }
        let (from, data) = output.after(position);
        let next = from + data.len() as u64;
        let all = next == output.end();
        if data.is_empty() && output.exit.is_none() && !at_once {
            return Ok(None);
        }
        let ended = output.exit.filter(|_| all);
        Ok(Some(json!({
            "data": data,
            "from": from,
            "next": next,
            "inputSequence": input_sequence,
            "running": ended.is_none(),
            "exitCode": ended.flatten(),
        })))
    }

    fn has_room(&self, limits: &Limits) -> bool {
        let mut output = self.output();
        while !output.closed && output.unread() > limits.unread_output && output.followed(limits.follows) {
            output = self.room.wait_timeout(output, ROOM_CHECK).unwrap_or_else(PoisonError::into_inner).0;
        }
        !output.closed
    }

    fn append(&self, data: &str, limits: &Limits) {
        self.output().append(data, limits.kept_output);
        self.news.notify_waiters();
    }

    fn exited(&self, code: Option<u32>) {
        {
            let mut output = self.output();
            output.exit = Some(code);
            output.ended_at = Some(Instant::now());
        }
        self.news.notify_waiters();
    }

    fn end(&self) {
        {
            let mut output = self.output();
            output.closed = true;
            output.text = String::new();
        }
        self.room.notify_all();
        self.news.notify_waiters();
        let control = self.control.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(mut control) = control {
            let _ = control.killer.kill();
        }
    }
}

#[derive(Default)]
struct Open {
    terminals: HashMap<String, Arc<Terminal>>,
    sweeping: bool,
}

pub struct RemoteTools {
    policy: PreferenceStore,
    limits: Limits,
    open: Mutex<Open>,
    opening: Mutex<()>,
    members: OnceLock<SharedTeamStore>,
    recorder: OnceLock<Recorder>,
}

pub struct OpenTerminal {
    pub key: String,
    pub cwd: Option<String>,
    pub cols: u64,
    pub rows: u64,
}

fn size_of(cols: u64, rows: u64) -> PtySize {
    let side = |value: u64| u16::try_from(value.clamp(MIN_SIZE, MAX_SIZE)).unwrap_or(80);
    PtySize { cols: side(cols), rows: side(rows), pixel_width: 0, pixel_height: 0 }
}

fn working_folder(requested: Option<&str>) -> PathBuf {
    requested
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .or_else(std::env::home_dir)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn shell_name(command: &CommandBuilder) -> String {
    let program = command.get_argv().first().map(|arg| arg.to_string_lossy().into_owned()).unwrap_or_default();
    let name = Path::new(program.trim_start_matches('-')).file_name().map(|name| name.to_string_lossy().into_owned());
    name.unwrap_or(program)
}

fn login_shell(cwd: &Path) -> CommandBuilder {
    let mut command = CommandBuilder::new_default_prog();
    command.cwd(cwd);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "CodeBot");
    for name in codebot_bridge::process::OWN_VARIABLES {
        command.env_remove(name);
    }
    for (name, left) in codebot_bridge::app_image::changes_for_programs() {
        match left {
            Some(left) => command.env(name, left),
            None => command.env_remove(name),
        }
    }
    command
}

fn complete_utf8_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(3) {
        let byte = bytes[len - back];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let needed = match byte {
            b if b & 0b1110_0000 == 0b1100_0000 => 2,
            b if b & 0b1111_0000 == 0b1110_0000 => 3,
            b if b & 0b1111_1000 == 0b1111_0000 => 4,
            _ => 1,
        };
        return if needed > back { len - back } else { len };
    }
    len
}

fn pump(mut reader: impl Read, terminal: &Terminal, limits: &Limits) {
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut pending: Vec<u8> = Vec::new();
    while terminal.has_room(limits) {
        let read = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        pending.extend_from_slice(&buffer[..read]);
        let complete = complete_utf8_len(&pending);
        if complete == 0 {
            continue;
        }
        terminal.append(&String::from_utf8_lossy(&pending[..complete]), limits);
        pending.drain(..complete);
    }
    if !pending.is_empty() {
        terminal.append(&String::from_utf8_lossy(&pending), limits);
    }
}

fn failed(error: impl std::fmt::Display) -> ToolsError {
    tracing::warn!(%error, "A terminal for another device did not start.");
    ToolsError::Failed
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| u64::try_from(time.as_millis()).unwrap_or(0))
}

impl RemoteTools {
    pub fn new(user_data: &Path) -> Arc<Self> {
        Self::with_limits(user_data, Limits::default())
    }

    pub fn with_limits(user_data: &Path, limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            policy: PreferenceStore::new(user_data.join(REMOTE_TOOLS_POLICY_FILE), default_policy(), decode_policy),
            limits,
            open: Mutex::default(),
            opening: Mutex::new(()),
            members: OnceLock::new(),
            recorder: OnceLock::new(),
        })
    }

    pub fn set_members(&self, members: SharedTeamStore) {
        let _ = self.members.set(members);
    }

    pub fn set_recorder(&self, recorder: Recorder) {
        let _ = self.recorder.set(recorder);
    }

    fn open_terminals(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn all(&self) -> Vec<Arc<Terminal>> {
        self.open_terminals().terminals.values().cloned().collect()
    }

    pub fn policy(&self) -> Result<Value, HostError> {
        self.policy.get().map(Value::Object)
    }

    pub fn set_policy(&self, policy: Map<String, Value>) -> Result<Value, HostError> {
        let saved = self.policy.set(policy)?;
        self.sweep();
        Ok(Value::Object(saved))
    }

    fn access(&self) -> String {
        let policy = self.policy.get().unwrap_or_else(|_| default_policy());
        policy.get("access").and_then(Value::as_str).unwrap_or("owner").to_owned()
    }

    pub fn require(&self, member: &MemberSummary) -> Result<(), ToolsError> {
        if !member.disabled && allows_role(&self.access(), member.role) {
            return Ok(());
        }
        self.end_member(&member.id);
        Err(ToolsError::Forbidden)
    }

    fn stored(&self, member_id: &str) -> Option<MemberSummary> {
        self.members.get().and_then(|members| members.lock().member(member_id))
    }

    fn find(&self, member: &MemberSummary, session_id: &str, id: &str) -> Result<Arc<Terminal>, ToolsError> {
        let open = self.open_terminals();
        open.terminals.get(id).filter(|terminal| terminal.holder.is(member, session_id)).cloned().ok_or(ToolsError::Closed)
    }

    pub fn list(&self, member: &MemberSummary, session_id: &str) -> Result<Value, ToolsError> {
        self.require(member)?;
        let mut own: Vec<Arc<Terminal>> =
            self.all().into_iter().filter(|terminal| terminal.holder.is(member, session_id)).collect();
        own.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.id.cmp(&b.id)));
        Ok(json!({ "terminals": own.iter().map(|terminal| terminal.info()).collect::<Vec<_>>() }))
    }

    pub fn open(self: &Arc<Self>, member: &MemberSummary, session_id: &str, input: &OpenTerminal) -> Result<Value, ToolsError> {
        self.require(member)?;
        let _one_at_a_time = self.opening.lock().unwrap_or_else(PoisonError::into_inner);
        let known = self.all();
        if let Some(same) = known.iter().find(|terminal| terminal.key == input.key && terminal.holder.is(member, session_id)) {
            return Ok(same.info());
        }
        let running: Vec<_> = known.iter().filter(|terminal| terminal.output().exit.is_none()).collect();
        let own = running.iter().filter(|terminal| terminal.holder.member_id == member.id).count();
        if own >= self.limits.per_member || running.len() >= self.limits.total {
            return Err(ToolsError::TooMany);
        }
        let holder = Holder {
            member_id: member.id.clone(),
            session_id: session_id.to_owned(),
            name: member.name.clone().filter(|name| !name.trim().is_empty()).unwrap_or_else(|| member.username.clone()),
            role: member.role,
            stored_role: self.stored(&member.id).map(|stored| stored.role),
        };
        let terminal = self.spawn(holder, input)?;
        let info = terminal.info();
        self.sweep();
        self.find(member, session_id, &terminal.id)?;
        Ok(info)
    }

    fn spawn(self: &Arc<Self>, holder: Holder, input: &OpenTerminal) -> Result<Arc<Terminal>, ToolsError> {
        let cwd = working_folder(input.cwd.as_deref());
        let command = login_shell(&cwd);
        let shell = shell_name(&command);
        let pair = native_pty_system().openpty(size_of(input.cols, input.rows)).map_err(failed)?;
        let reader = pair.master.try_clone_reader().map_err(failed)?;
        let writer = pair.master.take_writer().map_err(failed)?;
        let writes = Input::start(writer).map_err(failed)?;
        let mut child = pair.slave.spawn_command(command).map_err(failed)?;
        drop(pair.slave);
        let terminal = Arc::new(Terminal {
            id: format!("rterm-{}", uuid::Uuid::new_v4()),
            key: input.key.clone(),
            holder,
            shell,
            cwd: cwd.to_string_lossy().into_owned(),
            started_at: now_ms(),
            control: Mutex::new(Some(Control { master: pair.master, killer: child.clone_killer() })),
            input: Mutex::new(writes),
            output: Mutex::new(Output::new()),
            room: Condvar::new(),
            news: tokio::sync::Notify::new(),
            recorded_end: AtomicBool::new(false),
        });
        self.keep(&terminal);
        self.record(&terminal, true);
        let (tools, shown) = (Arc::downgrade(self), Arc::clone(&terminal));
        let limits = self.limits;
        let spawned = std::thread::Builder::new().name("remote-terminal-read".into()).spawn(move || {
            pump(reader, &shown, &limits);
            let code = child.wait().map(|status| status.exit_code()).ok();
            shown.exited(code);
            if let Some(tools) = tools.upgrade() {
                tools.record(&shown, false);
            }
        });
        if let Err(error) = spawned {
            self.remove(&terminal.id);
            return Err(failed(error));
        }
        Ok(terminal)
    }

    fn keep(self: &Arc<Self>, terminal: &Arc<Terminal>) {
        let mut open = self.open_terminals();
        open.terminals.insert(terminal.id.clone(), Arc::clone(terminal));
        if open.sweeping {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        open.sweeping = true;
        let tools = Arc::downgrade(self);
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(SWEEP).await;
                let Some(tools) = tools.upgrade() else { return };
                tools.sweep();
                let mut open = tools.open_terminals();
                if open.terminals.is_empty() {
                    open.sweeping = false;
                    return;
                }
            }
        });
    }

    fn record(&self, terminal: &Terminal, opened: bool) {
        if !opened && terminal.recorded_end.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(recorder) = self.recorder.get() {
            recorder(TerminalRecord {
                opened,
                member_id: terminal.holder.member_id.clone(),
                member_name: terminal.holder.name.clone(),
            });
        }
    }

    fn remove(&self, id: &str) {
        let removed = self.open_terminals().terminals.remove(id);
        if let Some(terminal) = removed {
            terminal.end();
            self.record(&terminal, false);
        }
    }

    fn end_where(&self, ends: impl Fn(&Terminal) -> bool) {
        for terminal in self.all().iter().filter(|terminal| ends(terminal)) {
            self.remove(&terminal.id);
        }
    }

    pub fn end_member(&self, member_id: &str) {
        self.end_where(|terminal| terminal.holder.member_id == member_id);
    }

    pub fn end_session(&self, session_id: &str) {
        self.end_where(|terminal| terminal.holder.session_id == session_id);
    }

    pub fn end_all(&self) {
        self.end_where(|_| true);
    }

    fn lost_access(&self, holder: &Holder, access: &str) -> bool {
        if !allows_role(access, holder.role) {
            return true;
        }
        let Some(role) = holder.stored_role else { return false };
        match self.stored(&holder.member_id) {
            None => true,
            Some(stored) => stored.disabled || (stored.role != role && !allows_role(access, stored.role)),
        }
    }

    pub fn sweep(&self) {
        let access = self.access();
        self.end_where(|terminal| {
            let (idle, ended) = {
                let output = terminal.output();
                (
                    output.readers == 0 && output.last_read.elapsed() >= self.limits.idle,
                    output.ended_at.is_some_and(|at| at.elapsed() >= self.limits.ended),
                )
            };
            idle || ended || self.lost_access(&terminal.holder, &access)
        });
    }

    pub async fn read(&self, member: &MemberSummary, session_id: &str, id: &str, after: u64, wait: Duration) -> Result<Value, ToolsError> {
        self.require(member)?;
        let terminal = self.find(member, session_id, id)?;
        let _reading = terminal.start_reading(after);
        let deadline = tokio::time::Instant::now() + wait.min(self.limits.longest_wait);
        loop {
            let news = terminal.news.notified();
            tokio::pin!(news);
            news.as_mut().enable();
            if let Some(answer) = terminal.answer(after, false)? {
                return Ok(answer);
            }
            if tokio::time::timeout_at(deadline, news).await.is_err() {
                return terminal.answer(after, true)?.ok_or(ToolsError::Closed);
            }
        }
    }

    pub fn write(&self, member: &MemberSummary, session_id: &str, id: &str, sequence: u64, data: &str) -> Result<Value, ToolsError> {
        self.require(member)?;
        if data.len() > MAX_INPUT {
            return Err(ToolsError::InputTooLong);
        }
        let terminal = self.find(member, session_id, id)?;
        let written = terminal.input.lock().unwrap_or_else(PoisonError::into_inner).write(sequence, data)?;
        Ok(json!({ "sequence": written }))
    }

    pub fn resize(&self, member: &MemberSummary, session_id: &str, id: &str, cols: u64, rows: u64) -> Result<(), ToolsError> {
        self.require(member)?;
        let terminal = self.find(member, session_id, id)?;
        let control = terminal.control.lock().unwrap_or_else(PoisonError::into_inner);
        match control.as_ref() {
            Some(control) => control.master.resize(size_of(cols, rows)).map_err(failed),
            None => Err(ToolsError::Closed),
        }
    }

    pub fn close(&self, member: &MemberSummary, session_id: &str, id: &str) -> Result<(), ToolsError> {
        self.require(member)?;
        if let Ok(terminal) = self.find(member, session_id, id) {
            self.remove(&terminal.id);
        }
        Ok(())
    }
}
