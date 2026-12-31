use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codebot_team::auth::{TeamRole, can_administer_server};
use codebot_team::store::{MemberSummary, SessionLife, SharedTeamStore};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::{Map, Value, json};

use crate::api_routes::remote_tools::TeamDevServers;
use crate::error::HostError;
use crate::preference::PreferenceStore;

mod programs;
use programs::Program;

pub const REMOTE_TOOLS_POLICY_FILE: &str = "codebot-remote-tools-policy-v1.json";

const READ_CHUNK: usize = 64 * 1024;
const ANSWER_CHUNK: usize = 64 * 1024;
const MAX_INPUT: usize = 128 * 1024;
const MAX_WAITING_INPUT: usize = 8 * 1024 * 1024;
const MIN_SIZE: u64 = 2;
const MAX_SIZE: u64 = 1000;
const SWEEP: Duration = Duration::from_secs(5);
const ROOM_CHECK: Duration = Duration::from_secs(1);
const WRITE_PART: usize = 4 * 1024;
const CHILD_CHECK: Duration = Duration::from_millis(100);
const END_CHECK: Duration = Duration::from_millis(50);

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub per_member: usize,
    pub total: usize,
    pub kept_output: usize,
    pub unread_output: usize,
    pub follows: Duration,
    pub idle: Duration,
    pub working: Duration,
    pub ended: Duration,
    pub ended_kept: usize,
    pub grace: Duration,
    pub quiet: Duration,
    pub last_output: Duration,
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
            working: Duration::from_secs(24 * 60 * 60),
            ended: Duration::from_secs(5 * 60),
            ended_kept: 8,
            grace: Duration::from_millis(1_500),
            quiet: Duration::from_millis(500),
            last_output: Duration::from_secs(3),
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
    NoFolder,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolAction {
    TerminalOpened,
    TerminalClosed,
    DevServerStarted,
    DevServerRestarted,
    ScriptsSaved,
}

impl ToolAction {
    pub fn kind(self) -> &'static str {
        match self {
            Self::TerminalOpened => "terminal-opened",
            Self::TerminalClosed => "terminal-closed",
            Self::DevServerStarted => "dev-server-started",
            Self::DevServerRestarted => "dev-server-restarted",
            Self::ScriptsSaved => "project-scripts-saved",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolRecord {
    pub action: ToolAction,
    pub member_id: String,
    pub member_name: String,
}

pub type Recorder = Box<dyn Fn(ToolRecord) + Send + Sync>;

fn name_of(member: &MemberSummary) -> String {
    member.name.clone().filter(|name| !name.trim().is_empty()).unwrap_or_else(|| member.username.clone())
}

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
    let access = match value.get("access").and_then(Value::as_str)? {
        "owner" | "members" => "owner",
        "admins" => "admins",
        _ => return None,
    };
    Some(Map::from_iter([("access".to_string(), Value::from(access))]))
}

fn allows_role(access: &str, role: TeamRole) -> bool {
    match access {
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
}

impl Holder {
    fn is(&self, member: &MemberSummary, session_id: &str) -> bool {
        self.member_id == member.id && self.session_id == session_id
    }
}

struct Control {
    master: Option<Box<dyn MasterPty + Send>>,
    child: Box<dyn Child + Send + Sync>,
    ended: Option<Option<u32>>,
}

impl Control {
    fn collect(&mut self) -> Option<Option<u32>> {
        if self.ended.is_none() {
            self.ended = match self.child.try_wait() {
                Ok(None) => None,
                Ok(Some(status)) => Some(Some(status.exit_code())),
                Err(_) => Some(None),
            };
        }
        self.ended
    }

    fn shell(&mut self) -> Option<u32> {
        if self.collect().is_some() { None } else { self.child.process_id() }
    }

    fn terminal_name(&self) -> Option<String> {
        self.master.as_ref().and_then(|master| programs::terminal_name(master.as_ref()))
    }
}

struct Input {
    sequence: u64,
    queue: mpsc::Sender<String>,
    waiting: Arc<AtomicUsize>,
    dropped: Arc<AtomicBool>,
}

impl Input {
    fn start(mut writer: Box<dyn Write + Send>) -> std::io::Result<Self> {
        let (queue, queued) = mpsc::channel::<String>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let (left, skip) = (Arc::clone(&waiting), Arc::clone(&dropped));
        std::thread::Builder::new().name("remote-terminal-write".into()).spawn(move || {
            for data in queued {
                let mut parts = data.as_bytes().chunks(WRITE_PART).take_while(|_| !skip.load(Ordering::SeqCst));
                let written = parts.try_for_each(|part| writer.write_all(part).and_then(|()| writer.flush()));
                left.fetch_sub(data.len(), Ordering::Relaxed);
                if written.is_err() {
                    break;
                }
            }
        })?;
        Ok(Self { sequence: 0, queue, waiting, dropped })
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
    last_work: Option<Instant>,
    last_data: Instant,
    leaving: bool,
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
            last_work: None,
            last_data: Instant::now(),
            leaving: false,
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
        self.last_data = Instant::now();
        if self.text.len() > limit + limit / 4 {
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
    remembered: bool,
    expires_at: AtomicI64,
    control: Mutex<Control>,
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

    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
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
        while !output.closed && !output.leaving && output.unread() > limits.unread_output && output.followed(limits.follows) {
            output = self.room.wait_timeout(output, ROOM_CHECK).unwrap_or_else(PoisonError::into_inner).0;
        }
        !output.closed && output.exit.is_none()
    }

    fn append(&self, data: &str, limits: &Limits) {
        {
            let mut output = self.output();
            if output.closed || output.exit.is_some() {
                return;
            }
            output.append(data, limits.kept_output);
        }
        self.news.notify_waiters();
    }

    fn follow_shell(&self, read_all: &mpsc::Receiver<()>, limits: &Limits) {
        let code = loop {
            let ended = self.control().collect();
            if let Some(code) = ended {
                break code;
            }
            std::thread::sleep(CHILD_CHECK);
        };
        let since = Instant::now();
        self.output().leaving = true;
        self.room.notify_all();
        if cfg!(windows) {
            let console = self.control().master.take();
            drop(console);
        }
        while let Err(mpsc::RecvTimeoutError::Timeout) = read_all.recv_timeout(END_CHECK) {
            let output = self.output();
            let quiet = output.last_data.max(since).elapsed() >= limits.quiet;
            if output.closed || quiet || since.elapsed() >= limits.last_output {
                break;
            }
        }
        self.exited(code);
    }

    fn exited(&self, code: Option<u32>) {
        {
            let mut output = self.output();
            output.exit = Some(code);
            output.ended_at = Some(Instant::now());
        }
        self.news.notify_waiters();
    }

    fn works(&self) -> bool {
        let mut control = self.control();
        let shell = control.shell();
        shell.is_some() && control.master.as_ref().is_none_or(|master| programs::works_in_front(master.as_ref(), shell))
    }

    fn out_of_time(&self, limits: &Limits) -> bool {
        let unread = {
            let output = self.output();
            if let Some(at) = output.ended_at {
                return at.elapsed() >= limits.ended;
            }
            if output.readers > 0 {
                return false;
            }
            output.last_read.elapsed()
        };
        if unread < limits.idle {
            return false;
        }
        if self.works() {
            self.output().last_work = Some(Instant::now());
            return unread >= limits.working;
        }
        self.output().last_work.is_none_or(|at| at.elapsed() >= limits.idle)
    }

    fn end(self: &Arc<Self>, with_leftovers: bool, grace: Duration) -> Option<JoinHandle<()>> {
        {
            let mut output = self.output();
            output.closed = true;
            output.text = String::new();
        }
        self.input.lock().unwrap_or_else(PoisonError::into_inner).dropped.store(true, Ordering::SeqCst);
        self.room.notify_all();
        self.news.notify_waiters();
        if !with_leftovers {
            let mut control = self.control();
            if control.collect().is_some() {
                control.master = None;
                return None;
            }
        }
        let ending = Arc::clone(self);
        let started =
            std::thread::Builder::new().name("remote-terminal-end".into()).spawn(move || ending.end_programs(grace));
        match started {
            Ok(thread) => Some(thread),
            Err(_) => {
                self.end_programs(Duration::ZERO);
                None
            }
        }
    }

    fn end_programs(&self, grace: Duration) {
        let hung_up: Vec<Program> = {
            let mut control = self.control();
            let (shell, name) = (control.shell(), control.terminal_name());
            let programs = programs::listed(shell, name.as_deref());
            programs::hang_up(&programs);
            programs
        };
        let deadline = Instant::now() + grace;
        while Instant::now() < deadline && (self.control().collect().is_none() || programs::any_left(&hung_up)) {
            std::thread::sleep(END_CHECK);
        }
        let console = {
            let mut control = self.control();
            let (shell, name) = (control.shell(), control.terminal_name());
            programs::end_now(&programs::still_there(&hung_up, shell, name.as_deref()));
            if cfg!(windows) && shell.is_some() {
                let _ = control.child.kill();
            }
            control.master.take()
        };
        drop(console);
    }
}

pub struct Ending(Vec<JoinHandle<()>>);

impl Ending {
    pub fn wait(self) {
        for thread in self.0 {
            let _ = thread.join();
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
    dev_servers: OnceLock<Arc<dyn TeamDevServers>>,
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

fn working_folder(requested: Option<&str>) -> Result<PathBuf, ToolsError> {
    match requested.map(PathBuf::from) {
        Some(path) if path.is_absolute() && path.is_dir() => Ok(path),
        Some(_) => Err(ToolsError::NoFolder),
        None => Ok(std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))),
    }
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

fn read_all(mut reader: Box<dyn Read + Send>, terminal: &Terminal, limits: &Limits) {
    pump(&mut reader, terminal, limits);
    if cfg!(windows) {
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
    }
}

fn failed(error: impl std::fmt::Display) -> ToolsError {
    tracing::warn!(%error, "A terminal for another device did not start.");
    ToolsError::Failed
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| u64::try_from(time.as_millis()).unwrap_or(0))
}

fn now_ms_signed() -> i64 {
    i64::try_from(now_ms()).unwrap_or(i64::MAX)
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
            dev_servers: OnceLock::new(),
            recorder: OnceLock::new(),
        })
    }

    pub fn set_members(&self, members: SharedTeamStore) {
        let _ = self.members.set(members);
    }

    pub fn set_dev_servers(&self, servers: Arc<dyn TeamDevServers>) {
        let _ = self.dev_servers.set(servers);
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

    pub fn command_running(&self) -> bool {
        cfg!(not(windows)) && self.all().iter().any(|terminal| terminal.works())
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
        if !member.disabled && self.allowed(&self.access(), &member.id, member.role) {
            return Ok(());
        }
        self.sweep();
        Err(ToolsError::Forbidden)
    }

    fn allowed(&self, access: &str, member_id: &str, session_role: TeamRole) -> bool {
        match self.stored(member_id) {
            Some(stored) => !stored.disabled && allows_role(access, session_role) && allows_role(access, stored.role),
            None => session_role == TeamRole::Owner,
        }
    }

    fn stored(&self, member_id: &str) -> Option<MemberSummary> {
        self.members.get().and_then(|members| members.lock().member(member_id))
    }

    fn session_life(&self, session_id: &str) -> Option<SessionLife> {
        self.members.get().and_then(|members| members.lock().session_life(session_id))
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
        let _one_at_a_time = self.opening.lock().unwrap_or_else(PoisonError::into_inner);
        self.require(member)?;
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
            name: name_of(member),
            role: member.role,
        };
        let life = self.session_life(session_id).filter(|life| life.expires_at > now_ms_signed()).ok_or(ToolsError::Failed)?;
        let terminal = self.spawn(holder, life, input)?;
        let info = terminal.info();
        self.drop_old_ended(&member.id);
        self.sweep();
        if self.session_life(session_id).is_none() {
            self.remove(&terminal.id, true);
            return Err(ToolsError::Failed);
        }
        self.find(member, session_id, &terminal.id)?;
        Ok(info)
    }

    fn spawn(self: &Arc<Self>, holder: Holder, life: SessionLife, input: &OpenTerminal) -> Result<Arc<Terminal>, ToolsError> {
        let cwd = working_folder(input.cwd.as_deref())?;
        let command = login_shell(&cwd);
        let shell = shell_name(&command);
        let pair = native_pty_system().openpty(size_of(input.cols, input.rows)).map_err(failed)?;
        let reader = pair.master.try_clone_reader().map_err(failed)?;
        let writer = pair.master.take_writer().map_err(failed)?;
        let writes = Input::start(writer).map_err(failed)?;
        let child = pair.slave.spawn_command(command).map_err(failed)?;
        drop(pair.slave);
        let terminal = Arc::new(Terminal {
            id: format!("rterm-{}", uuid::Uuid::new_v4()),
            key: input.key.clone(),
            holder,
            shell,
            cwd: cwd.to_string_lossy().into_owned(),
            started_at: now_ms(),
            remembered: life.stored,
            expires_at: AtomicI64::new(life.expires_at),
            control: Mutex::new(Control { master: Some(pair.master), child, ended: None }),
            input: Mutex::new(writes),
            output: Mutex::new(Output::new()),
            room: Condvar::new(),
            news: tokio::sync::Notify::new(),
            recorded_end: AtomicBool::new(false),
        });
        self.keep(&terminal);
        self.record_member(ToolAction::TerminalOpened, &terminal.holder.member_id, &terminal.holder.name);
        if let Err(error) = self.follow(&terminal, reader) {
            self.remove(&terminal.id, true);
            return Err(failed(error));
        }
        Ok(terminal)
    }

    fn follow(self: &Arc<Self>, terminal: &Arc<Terminal>, reader: Box<dyn Read + Send>) -> std::io::Result<()> {
        let limits = self.limits;
        let (reading, all_read) = mpsc::channel::<()>();
        let shown = Arc::clone(terminal);
        std::thread::Builder::new().name("remote-terminal-read".into()).spawn(move || {
            read_all(reader, &shown, &limits);
            drop(reading);
        })?;
        let (tools, followed) = (Arc::downgrade(self), Arc::clone(terminal));
        std::thread::Builder::new().name("remote-terminal-wait".into()).spawn(move || {
            followed.follow_shell(&all_read, &limits);
            if let Some(tools) = tools.upgrade() {
                tools.record_end(&followed);
                tools.drop_old_ended(&followed.holder.member_id);
            }
        })?;
        Ok(())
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

    pub fn record(&self, action: ToolAction, member: &MemberSummary) {
        self.record_member(action, &member.id, &name_of(member));
    }

    fn record_end(&self, terminal: &Terminal) {
        if !terminal.recorded_end.swap(true, Ordering::SeqCst) {
            self.record_member(ToolAction::TerminalClosed, &terminal.holder.member_id, &terminal.holder.name);
        }
    }

    fn record_member(&self, action: ToolAction, member_id: &str, member_name: &str) {
        if let Some(recorder) = self.recorder.get() {
            recorder(ToolRecord { action, member_id: member_id.to_owned(), member_name: member_name.to_owned() });
        }
    }

    fn remove(&self, id: &str, with_leftovers: bool) -> Option<JoinHandle<()>> {
        let terminal = self.open_terminals().terminals.remove(id)?;
        let ending = terminal.end(with_leftovers, self.limits.grace);
        self.record_end(&terminal);
        ending
    }

    fn end_where(&self, ends: impl Fn(&Terminal) -> bool) -> Ending {
        let over: Vec<Arc<Terminal>> = self.all().into_iter().filter(|terminal| ends(terminal)).collect();
        Ending(over.iter().filter_map(|terminal| self.remove(&terminal.id, true)).collect())
    }

    fn drop_old_ended(&self, member_id: &str) {
        let mut ended: Vec<(Instant, String)> = self
            .all()
            .iter()
            .filter(|terminal| terminal.holder.member_id == member_id)
            .filter_map(|terminal| Some((terminal.output().ended_at?, terminal.id.clone())))
            .collect();
        ended.sort();
        let over = ended.len().saturating_sub(self.limits.ended_kept);
        for (_, id) in &ended[..over] {
            self.remove(id, false);
        }
    }

    pub fn end_member(&self, member_id: &str) {
        self.end_where(|terminal| terminal.holder.member_id == member_id);
        self.stop_servers_without_right(&self.access());
    }

    pub fn end_session(&self, session_id: &str) {
        self.end_where(|terminal| terminal.holder.session_id == session_id);
    }

    pub fn end_all(&self) -> Ending {
        self.end_where(|_| true)
    }

    fn stop_servers_without_right(&self, access: &str) {
        let (Some(servers), Some(members)) = (self.dev_servers.get(), self.members.get()) else { return };
        for person in servers.starters() {
            let lost = {
                let members = members.lock();
                let allowed = |stored: MemberSummary| !stored.disabled && allows_role(access, stored.role);
                members.configured() && !members.member(&person).is_some_and(allowed)
            };
            if lost {
                servers.stop_started_by(&person);
            }
        }
    }

    fn session_over(&self, terminal: &Terminal) -> bool {
        match self.session_life(&terminal.holder.session_id) {
            Some(life) => terminal.expires_at.store(life.expires_at, Ordering::SeqCst),
            None if terminal.remembered => return true,
            None => {}
        }
        terminal.expires_at.load(Ordering::SeqCst) <= now_ms_signed()
    }

    pub fn sweep(&self) {
        let access = self.access();
        for terminal in self.all() {
            let holder = &terminal.holder;
            if !self.allowed(&access, &holder.member_id, holder.role) || self.session_over(&terminal) {
                self.remove(&terminal.id, true);
            } else if terminal.out_of_time(&self.limits) {
                self.remove(&terminal.id, false);
            }
        }
        self.stop_servers_without_right(&access);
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
        let control = terminal.control();
        match control.master.as_ref() {
            Some(master) => master.resize(size_of(cols, rows)).map_err(failed),
            None => Ok(()),
        }
    }

    pub fn close(&self, member: &MemberSummary, session_id: &str, id: &str) -> Result<(), ToolsError> {
        self.require(member)?;
        if let Ok(terminal) = self.find(member, session_id, id) {
            self.remove(&terminal.id, false);
        }
        Ok(())
    }
}
