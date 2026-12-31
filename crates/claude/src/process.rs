use crate::launch::ProcessCommand;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch};

pub const CLOSE_GRACE: Duration = Duration::from_millis(2_000);
pub const TERM_GRACE: Duration = Duration::from_millis(5_000);
pub const GROUP_KILL_GRACE: Duration = Duration::from_millis(2_000);
pub const SHUTDOWN_GRACE: Duration = Duration::from_millis(800);
pub const STDERR_DRAIN: Duration = Duration::from_millis(200);
pub const STDERR_TAIL_BYTES: usize = 8_192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessExit {
    pub code: Option<i32>,
    pub signal: Option<String>,
}

#[derive(Default)]
pub struct StderrTail {
    text: String,
    carry: Vec<u8>,
}

impl StderrTail {
    pub fn push(&mut self, bytes: &[u8]) {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(bytes);
        let mut rest: &[u8] = &data;
        loop {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    self.text.push_str(valid);
                    break;
                }
                Err(error) => {
                    let (valid, after) = rest.split_at(error.valid_up_to());
                    self.text.push_str(std::str::from_utf8(valid).unwrap_or_default());
                    match error.error_len() {
                        Some(length) => {
                            self.text.push('\u{FFFD}');
                            rest = &after[length..];
                        }
                        None => {
                            self.carry = after.to_vec();
                            break;
                        }
                    }
                }
            }
        }
        if self.text.len() > 2 * STDERR_TAIL_BYTES {
            let mut cut = self.text.len() - STDERR_TAIL_BYTES;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
        }
    }

    pub fn text(&self) -> String {
        self.text.clone()
    }
}

pub struct Spawned {
    pub control: Arc<ProcessControl>,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub stderr_tail: Arc<Mutex<StderrTail>>,
}

pub struct ProcessControl {
    pid: Option<u32>,
    own_group: bool,
    tree_kill: bool,
    kill_leader: mpsc::UnboundedSender<()>,
    exit: watch::Receiver<Option<ProcessExit>>,
    closing: AtomicBool,
}

pub fn spawn(command: &ProcessCommand, inherit_env: bool) -> std::io::Result<Spawned> {
    // A working folder that the system refuses (macOS privacy) makes the CLI stop at once: the text says how to allow it.
    if let Some(cwd) = &command.cwd
        && let Err(text) = codebot_runtime::folder_access::check_working_folder(cwd)
    {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, text));
    }
    let mut cmd = Command::new(&command.command);
    #[cfg(windows)]
    {
        if command.windows_verbatim {
            for argument in &command.args {
                cmd.raw_arg(argument);
            }
        } else {
            cmd.args(&command.args);
        }
        cmd.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    cmd.args(&command.args);
    #[cfg(unix)]
    if command.own_group {
        cmd.process_group(0);
    }
    if let Some(cwd) = &command.cwd {
        cmd.current_dir(cwd);
    }
    if !inherit_env {
        cmd.env_clear();
    }
    refuse_cloud_downloads(&mut cmd, command.refuse_cloud_downloads);
    cmd.envs(command.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    codebot_bridge::process::leave_out_own_variables(cmd.as_std_mut());
    let mut child = codebot_bridge::process::start_installed(|| cmd.spawn())?;
    let pid = child.id();
    let stdin = child.stdin.take().ok_or_else(|| std::io::Error::other("no stdin pipe"))?;
    let stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout pipe"))?;
    let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr pipe"))?;
    let stderr_tail = Arc::new(Mutex::new(StderrTail::default()));
    let mut stderr_done = tokio::spawn(read_stderr(stderr, stderr_tail.clone()));
    let (kill_leader, mut kill_requests) = mpsc::unbounded_channel::<()>();
    let (exit_tx, exit) = watch::channel(None);
    let own_group = command.own_group;
    tokio::spawn(async move {
        let status = loop {
            tokio::select! {
                status = child.wait() => break status,
                Some(()) = kill_requests.recv() => {
                    let _ = child.start_kill();
                }
            }
        };
        let exit = match &status {
            Ok(status) => ProcessExit { code: status.code(), signal: exit_signal(status) },
            Err(_) => ProcessExit { code: None, signal: None },
        };
        let group = tokio::spawn(end_group_after_exit(own_group, pid));
        if tokio::time::timeout(STDERR_DRAIN, &mut stderr_done).await.is_err() {
            stderr_done.abort();
        }
        let _ = exit_tx.send(Some(exit));
        let _ = group.await;
    });
    let control = Arc::new(ProcessControl {
        pid,
        own_group: command.own_group,
        tree_kill: command.tree_kill,
        kill_leader,
        exit,
        closing: AtomicBool::new(false),
    });
    Ok(Spawned { control, stdin, stdout, stderr_tail })
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn refuse_cloud_downloads(cmd: &mut Command, refuse: bool) {
    if refuse {
        unsafe {
            cmd.pre_exec(crate::cloud_config::platform::refuse_process_downloads);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn refuse_cloud_downloads(_cmd: &mut Command, _refuse: bool) {}

async fn read_stderr(mut stderr: ChildStderr, tail: Arc<Mutex<StderrTail>>) {
    let mut buffer = vec![0u8; 8_192];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if let Ok(mut tail) = tail.lock() {
                    tail.push(&buffer[..read]);
                }
            }
        }
    }
}

#[cfg(unix)]
async fn end_group_after_exit(own_group: bool, pid: Option<u32>) {
    if let (true, Some(pid)) = (own_group, pid)
        && signal_group(pid, "TERM").await
    {
        tokio::time::sleep(GROUP_KILL_GRACE).await;
        signal_group(pid, "KILL").await;
    }
}

#[cfg(not(unix))]
async fn end_group_after_exit(_own_group: bool, _pid: Option<u32>) {}

impl ProcessControl {
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn exit(&self) -> Option<ProcessExit> {
        self.exit.borrow().clone()
    }

    pub async fn wait_exit(&self) -> ProcessExit {
        let mut exit = self.exit.clone();
        loop {
            if let Some(info) = exit.borrow_and_update().clone() {
                return info;
            }
            if exit.changed().await.is_err() {
                return ProcessExit { code: None, signal: None };
            }
        }
    }

    pub async fn exited_within(&self, wait: Duration) -> bool {
        tokio::time::timeout(wait, self.wait_exit()).await.is_ok()
    }

    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    pub fn close(self: &Arc<Self>) {
        if self.closing.swap(true, Ordering::SeqCst) || self.exit().is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.kill_now();
            return;
        };
        let control = self.clone();
        runtime.spawn(async move {
            if control.exited_within(CLOSE_GRACE).await {
                return;
            }
            control.terminate_leader().await;
            if control.exited_within(TERM_GRACE).await {
                return;
            }
            control.kill_final().await;
        });
    }

    pub async fn shutdown(&self) {
        self.closing.store(true, Ordering::SeqCst);
        if self.exited_within(SHUTDOWN_GRACE).await {
            return;
        }
        self.kill_everything().await;
        let _ = self.exited_within(SHUTDOWN_GRACE).await;
    }

    pub fn kill_now(&self) {
        let _ = self.kill_leader.send(());
    }

    async fn terminate_leader(&self) {
        #[cfg(unix)]
        if let (Some(pid), None) = (self.pid, self.exit()) {
            signal_process(pid, "TERM").await;
        }
    }

    async fn kill_final(&self) {
        if self.tree_kill
            && let (Some(pid), None) = (self.pid, self.exit())
        {
            kill_tree(pid).await;
        }
        self.kill_now();
    }

    async fn kill_everything(&self) {
        if let (true, Some(pid)) = (self.own_group, self.pid) {
            signal_group(pid, "KILL").await;
        }
        self.kill_final().await;
    }
}

pub fn errno_name(error: &std::io::Error) -> &'static str {
    #[cfg(unix)]
    if let Some(raw) = error.raw_os_error() {
        let name = match raw {
            1 => Some("EPERM"),
            2 => Some("ENOENT"),
            7 => Some("E2BIG"),
            8 => Some("ENOEXEC"),
            12 => Some("ENOMEM"),
            13 => Some("EACCES"),
            20 => Some("ENOTDIR"),
            21 => Some("EISDIR"),
            22 => Some("EINVAL"),
            23 => Some("ENFILE"),
            24 => Some("EMFILE"),
            26 => Some("ETXTBSY"),
            30 => Some("EROFS"),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            11 => Some("EAGAIN"),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            36 => Some("ENAMETOOLONG"),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            40 => Some("ELOOP"),
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            35 => Some("EAGAIN"),
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            62 => Some("ELOOP"),
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            63 => Some("ENAMETOOLONG"),
            _ => None,
        };
        if let Some(name) = name {
            return name;
        }
    }
    #[cfg(windows)]
    if let Some(raw) = error.raw_os_error() {
        let name = match raw {
            2 | 3 | 267 => Some("ENOENT"),
            5 => Some("EPERM"),
            8 | 14 => Some("ENOMEM"),
            87 => Some("EINVAL"),
            193 => Some("EFTYPE"),
            206 => Some("ENAMETOOLONG"),
            _ => None,
        };
        if let Some(name) = name {
            return name;
        }
    }
    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::NotADirectory => "ENOTDIR",
        std::io::ErrorKind::ReadOnlyFilesystem => "EROFS",
        std::io::ErrorKind::InvalidFilename => "ENAMETOOLONG",
        std::io::ErrorKind::ArgumentListTooLong => "E2BIG",
        std::io::ErrorKind::OutOfMemory => "ENOMEM",
        _ => "UNKNOWN",
    }
}

#[cfg(unix)]
async fn run_kill(args: &[String]) -> bool {
    Command::new("kill")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[cfg(unix)]
async fn signal_group(leader: u32, signal: &str) -> bool {
    run_kill(&[format!("-{signal}"), "--".into(), format!("-{leader}")]).await
}

#[cfg(not(unix))]
async fn signal_group(_leader: u32, _signal: &str) -> bool {
    false
}

#[cfg(unix)]
async fn signal_process(pid: u32, signal: &str) -> bool {
    run_kill(&[format!("-{signal}"), "--".into(), pid.to_string()]).await
}

#[cfg(windows)]
async fn kill_tree(pid: u32) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let taskkill = std::path::Path::new(&root).join("System32").join("taskkill.exe");
    let _ = Command::new(taskkill)
        .args(["/pid", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .status()
        .await;
}

#[cfg(not(windows))]
async fn kill_tree(_pid: u32) {}

#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().and_then(signal_name).map(str::to_string)
}

#[cfg(not(unix))]
fn exit_signal(_status: &std::process::ExitStatus) -> Option<String> {
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn signal_name(number: i32) -> Option<&'static str> {
    Some(match number {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 => "SIGUSR1",
        11 => "SIGSEGV",
        12 => "SIGUSR2",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        16 => "SIGSTKFLT",
        17 => "SIGCHLD",
        18 => "SIGCONT",
        19 => "SIGSTOP",
        20 => "SIGTSTP",
        21 => "SIGTTIN",
        22 => "SIGTTOU",
        23 => "SIGURG",
        24 => "SIGXCPU",
        25 => "SIGXFSZ",
        26 => "SIGVTALRM",
        27 => "SIGPROF",
        28 => "SIGWINCH",
        29 => "SIGIO",
        30 => "SIGPWR",
        31 => "SIGSYS",
        _ => return None,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn signal_name(number: i32) -> Option<&'static str> {
    Some(match number {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGEMT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 => "SIGBUS",
        11 => "SIGSEGV",
        12 => "SIGSYS",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        16 => "SIGURG",
        17 => "SIGSTOP",
        18 => "SIGTSTP",
        19 => "SIGCONT",
        20 => "SIGCHLD",
        21 => "SIGTTIN",
        22 => "SIGTTOU",
        23 => "SIGIO",
        24 => "SIGXCPU",
        25 => "SIGXFSZ",
        26 => "SIGVTALRM",
        27 => "SIGPROF",
        28 => "SIGWINCH",
        29 => "SIGINFO",
        30 => "SIGUSR1",
        31 => "SIGUSR2",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stderr_tail_decodes_split_utf8_and_keeps_the_end() {
        let mut tail = StderrTail::default();
        let text = "grüße";
        let bytes = text.as_bytes();
        tail.push(&bytes[..3]);
        tail.push(&bytes[3..]);
        assert_eq!(tail.text(), text);
        tail.push(&[0xff, b'a']);
        assert_eq!(tail.text(), "grüße\u{FFFD}a");
        let long = "x".repeat(3 * STDERR_TAIL_BYTES);
        tail.push(long.as_bytes());
        assert_eq!(tail.text().len(), STDERR_TAIL_BYTES);
    }
}
