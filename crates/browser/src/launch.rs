//! Launch Chrome with a profile dir and optional proxy, connect CDP over the DevTools pipe (no TCP port, see `pipe.rs`),
//! and stop the whole process tree. Profiles passed in by callers; this module never picks a profile location.
use crate::{Res, err};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::process::{Child, Command};

#[derive(Clone, Debug)]
pub struct LaunchOpts {
    /// `http://host:port` or `socks5://host:port`.
    pub proxy: Option<String>,
    /// Also send localhost through the proxy (tests only).
    pub proxy_loopback: bool,
    pub headless: bool,
    pub window: (u32, u32),
    pub extra: Vec<String>,
    /// Developer tools only (`examples/golden*.rs`): also open a DevTools TCP port on 127.0.0.1 so a second client (the
    /// TS reference engine) can connect (`Launched::ws_url`). Any local process could use that port, so the host never
    /// sets it; the host's own connection is always the pipe.
    pub debug_port: bool,
}

impl Default for LaunchOpts {
    fn default() -> Self {
        Self {
            proxy: None,
            proxy_loopback: false,
            headless: true,
            window: (1280, 800),
            extra: vec![],
            debug_port: false,
        }
    }
}

pub struct Launched {
    pub child: Child,
    /// Windows: the job the browser runs in (kills the tree, also if this host dies). Empty elsewhere.
    pub tree: crate::jobobject::Tree,
    /// The CDP connection over the browser's DevTools pipe (it already answered `Browser.getVersion`).
    pub cdp: crate::cdp::Cdp,
    /// The DevTools WebSocket URL, only with `LaunchOpts::debug_port` (developer tools).
    pub ws_url: Option<String>,
    pub profile: PathBuf,
    /// From the start of the program to the first CDP answer.
    pub spawn_to_ready_ms: u128,
}

/// How long a starting browser has to answer on its DevTools pipe (the old port file wait: 800 x 25 ms).
const START_TIMEOUT: Duration = Duration::from_secs(20);

/// What a Linux machine reports about running Chrome's sandbox, read from `/proc` and a few folders.
#[derive(Clone, Debug, Default)]
pub struct LinuxProbe {
    /// Effective user id (`/proc/self/status`).
    pub euid: Option<u32>,
    /// `/proc/sys/kernel/unprivileged_userns_clone` (Debian kernels): `0` = unprivileged user namespaces are off.
    pub userns_clone: Option<String>,
    /// `/proc/sys/kernel/apparmor_restrict_unprivileged_userns` (Ubuntu 23.10+): `1` = an unconfined browser cannot make one.
    pub apparmor_restrict_userns: Option<String>,
    /// `/proc/sys/user/max_user_namespaces`: `0` = none allowed.
    pub max_user_namespaces: Option<String>,
    /// Running in a container (Docker, Podman, Kubernetes, LXC): `/dev/shm` is often only 64 MB there.
    pub in_container: bool,
}

/// The effective user id in the text of `/proc/self/status` (`Uid:\treal\teffective\tsaved\tfs`).
pub fn parse_euid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// A cgroup listing that belongs to a container.
pub fn cgroup_is_container(text: &str) -> bool {
    ["docker", "kubepods", "containerd", "libpod", "lxc", "crio"].iter().any(|m| text.contains(m))
}

impl LinuxProbe {
    pub fn read() -> LinuxProbe {
        let file = |p: &str| std::fs::read_to_string(p).ok().map(|t| t.trim().to_string());
        LinuxProbe {
            euid: file("/proc/self/status").as_deref().and_then(parse_euid),
            userns_clone: file("/proc/sys/kernel/unprivileged_userns_clone"),
            apparmor_restrict_userns: file("/proc/sys/kernel/apparmor_restrict_unprivileged_userns"),
            max_user_namespaces: file("/proc/sys/user/max_user_namespaces"),
            in_container: Path::new("/.dockerenv").exists()
                || Path::new("/run/.containerenv").exists()
                || file("/proc/1/cgroup").is_some_and(|t| cgroup_is_container(&t)),
        }
    }

    /// Chrome cannot start its sandbox: it refuses to run as root, and without user namespaces (switched off in the
    /// kernel, or restricted by AppArmor for a program that has no profile) the downloaded Chrome has no other way.
    pub fn sandbox_unavailable(&self) -> bool {
        self.euid == Some(0)
            || self.userns_clone.as_deref() == Some("0")
            || self.apparmor_restrict_userns.as_deref() == Some("1")
            || self.max_user_namespaces.as_deref() == Some("0")
    }
}

/// Arguments a Linux machine needs so Chrome starts at all: `--no-sandbox` only where the sandbox cannot run (the browser
/// would not start otherwise; pages then run without the OS sandbox) and `--disable-dev-shm-usage` in containers.
pub fn linux_args(p: &LinuxProbe) -> Vec<String> {
    let mut args = vec![];
    if p.sandbox_unavailable() {
        args.push("--no-sandbox".to_string());
    }
    if p.in_container {
        args.push("--disable-dev-shm-usage".to_string());
    }
    args
}

/// `linux_args` of this machine on Linux, nothing elsewhere.
pub fn platform_args() -> Vec<String> {
    if cfg!(target_os = "linux") { linux_args(&LinuxProbe::read()) } else { vec![] }
}

/// A DevTools switch other than the pipe: never passed on from `extra` (it would open the browser to other programs).
fn opens_devtools(arg: &str) -> bool {
    ["--remote-debugging-port", "--remote-debugging-address", "--remote-allow-origins", "--remote-debugging-pipe", "--remote-debugging-io-pipes"]
        .iter()
        .any(|s| arg == *s || arg.starts_with(&format!("{s}=")))
}

pub fn chrome_args(profile: &Path, o: &LaunchOpts) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--remote-debugging-pipe".into(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-sync".into(),
        "--password-store=basic".into(),
        "--use-mock-keychain".into(),
        format!("--window-size={},{}", o.window.0, o.window.1),
    ];
    if o.headless {
        args.push("--headless=new".into());
    }
    if let Some(p) = &o.proxy {
        args.push(format!("--proxy-server={p}"));
        if o.proxy_loopback {
            args.push("--proxy-bypass-list=<-loopback>".into());
        }
    }
    if o.debug_port {
        args.push("--remote-debugging-port=0".into());
    }
    args.extend(o.extra.iter().filter(|a| !opens_devtools(a)).cloned());
    args.push("about:blank".into());
    args
}

pub async fn launch(exe: &Path, profile: &Path, o: &LaunchOpts) -> Res<Launched> {
    std::fs::create_dir_all(profile)?;
    let port_file = profile.join("DevToolsActivePort");
    let _ = std::fs::remove_file(&port_file);
    let t0 = Instant::now();
    let mut cmd = Command::new(exe);
    // What this platform needs on top (Linux sandbox and shared memory); what the caller already asked for is not repeated.
    let mut o = o.clone();
    for arg in platform_args() {
        if !o.extra.contains(&arg) {
            o.extra.push(arg);
        }
    }
    let mut pipes = crate::pipe::BrowserPipes::new()?;
    let mut args = chrome_args(profile, &o);
    // Windows: the handles of the pipe (`--remote-debugging-io-pipes`), next to `--remote-debugging-pipe`.
    for (at, arg) in pipes.args().into_iter().enumerate() {
        if !args.contains(&arg) {
            args.insert(at, arg);
        }
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0); // own group so the whole tree can be killed
    // `chrome-headless-shell.exe` is a console program: without this it opens a terminal window (CREATE_NO_WINDOW). The
    // windows of a normal Chrome stay visible: the flag is for consoles only.
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let mut child = pipes.spawn(&mut cmd)?;
    // At once, so the processes Chrome starts while it comes up are in the job too (Windows).
    let tree = crate::jobobject::Tree::attach(&child);
    let crate::pipe::BrowserPipes { to_browser, from_browser, .. } = pipes;
    let cdp = match crate::cdp::Cdp::over_pipe(to_browser, from_browser) {
        Ok(cdp) => cdp,
        Err(e) => {
            kill_with(&tree, &mut child).await;
            return Err(e);
        }
    };
    // Ready when the browser answers on the pipe; a browser that exits first (bad switch, locked profile) is reported.
    let ready = tokio::select! {
        r = cdp.send_timeout("Browser.getVersion", serde_json::json!({}), None, START_TIMEOUT) => r.map(|_| ()),
        status = child.wait() => match status {
            Ok(status) => err(format!("browser exited during start: {status}")),
            Err(e) => Err(e.into()),
        },
    };
    if let Err(e) = ready {
        cdp.close();
        kill_with(&tree, &mut child).await;
        let text = e.to_string();
        return if text.starts_with("browser exited") { Err(e) } else { err(format!("The browser did not answer on its DevTools pipe: {text}")) };
    }
    let mut ws_url = None;
    if o.debug_port {
        for _ in 0..800 {
            if let Ok(s) = std::fs::read_to_string(&port_file) {
                let mut l = s.lines();
                if let (Some(port), Some(path)) = (l.next(), l.next()) {
                    ws_url = Some(format!("ws://127.0.0.1:{port}{path}"));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if ws_url.is_none() {
            cdp.close();
            kill_with(&tree, &mut child).await;
            return err("DevToolsActivePort never appeared");
        }
    }
    Ok(Launched { tree, child, cdp, ws_url, profile: profile.into(), spawn_to_ready_ms: t0.elapsed().as_millis() })
}

/// One step of ending a browser and everything it started.
#[derive(Clone, Debug, PartialEq)]
pub enum KillStep {
    /// Unix: SIGKILL to the whole process group (the browser is its leader, see `launch`).
    Group(u32),
    /// Windows: end every process of the job object at once.
    Job,
    /// Windows: `taskkill /T /F`, the process tree by parent links.
    Taskkill(u32),
}

/// The steps for `os` (`std::env::consts::OS` names), in order. The last resort `Child::kill` always follows.
pub fn kill_plan(os: &str, pid: u32, has_job: bool) -> Vec<KillStep> {
    match os {
        "windows" => {
            let mut plan = vec![];
            if has_job {
                plan.push(KillStep::Job);
            }
            plan.push(KillStep::Taskkill(pid));
            plan
        }
        _ => vec![KillStep::Group(pid)],
    }
}

/// The program and arguments of a step that runs a command (`Job` is a system call, not a command).
pub fn kill_command(step: &KillStep) -> Option<(&'static str, Vec<String>)> {
    match step {
        KillStep::Group(pid) => Some(("kill", vec!["-KILL".into(), "--".into(), format!("-{pid}")])),
        KillStep::Taskkill(pid) => Some(("taskkill", vec!["/PID".into(), pid.to_string(), "/T".into(), "/F".into()])),
        KillStep::Job => None,
    }
}

/// Kill the browser and all its children (own process group on unix; the job object, then `taskkill /T`, on Windows).
pub async fn kill_tree(child: &mut Child) {
    kill_with(&crate::jobobject::Tree::default(), child).await;
}

/// `kill_tree` for a browser that was launched here (uses its job object on Windows).
pub async fn kill_launched(l: &mut Launched) {
    kill_with(&l.tree, &mut l.child).await;
}

async fn kill_with(tree: &crate::jobobject::Tree, child: &mut Child) {
    if let Some(pid) = child.id() {
        for step in kill_plan(std::env::consts::OS, pid, tree.has_job()) {
            match kill_command(&step) {
                None => {
                    tree.terminate();
                }
                Some((program, args)) => {
                    let mut command = Command::new(program);
                    command.args(args).stdout(Stdio::null()).stderr(Stdio::null());
                    // `taskkill` is a console program: no console window may flash up in the app (CREATE_NO_WINDOW).
                    #[cfg(windows)]
                    command.creation_flags(0x0800_0000);
                    let _ = command.status().await;
                }
            }
        }
    }
    let _ = child.kill().await;
}

/// Number of live processes whose command line mentions the profile dir (leak check, unix only).
pub async fn procs_for_profile(profile: &Path) -> usize {
    let Ok(out) = Command::new("ps").args(["-axo", "command="]).output().await else {
        return 0;
    };
    let needle = profile.display().to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(&needle))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_plan_is_the_group_on_unix_and_the_job_then_taskkill_on_windows() {
        assert_eq!(kill_plan("macos", 42, false), vec![KillStep::Group(42)]);
        assert_eq!(kill_plan("linux", 42, true), vec![KillStep::Group(42)]);
        assert_eq!(kill_plan("windows", 42, true), vec![KillStep::Job, KillStep::Taskkill(42)]);
        // No job (the assignment failed): taskkill alone.
        assert_eq!(kill_plan("windows", 42, false), vec![KillStep::Taskkill(42)]);
    }

    #[test]
    fn kill_commands_are_the_documented_ones() {
        assert_eq!(kill_command(&KillStep::Group(7)), Some(("kill", vec!["-KILL".into(), "--".into(), "-7".into()])));
        assert_eq!(
            kill_command(&KillStep::Taskkill(7)),
            Some(("taskkill", vec!["/PID".into(), "7".into(), "/T".into(), "/F".into()]))
        );
        assert_eq!(kill_command(&KillStep::Job), None);
    }

    #[test]
    fn euid_is_the_second_uid_field() {
        let status = "Name:\tchrome\nUmask:\t0022\nUid:\t1000\t0\t1000\t1000\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(parse_euid(status), Some(0));
        assert_eq!(parse_euid("Uid:\t501\t501\t501\t501\n"), Some(501));
        assert_eq!(parse_euid("Uid:\n"), None);
        assert_eq!(parse_euid("Name: x\n"), None);
    }

    #[test]
    fn containers_are_told_by_the_cgroup() {
        assert!(cgroup_is_container("12:cpu:/docker/abc\n"));
        assert!(cgroup_is_container("0::/kubepods/besteffort/pod1\n"));
        assert!(!cgroup_is_container("0::/user.slice/user-1000.slice/session-3.scope\n"));
        assert!(!cgroup_is_container(""));
    }

    #[test]
    fn linux_args_only_where_chrome_would_not_start() {
        let normal = LinuxProbe { euid: Some(1000), userns_clone: Some("1".into()), apparmor_restrict_userns: Some("0".into()), max_user_namespaces: Some("63000".into()), in_container: false };
        assert_eq!(linux_args(&normal), Vec::<String>::new());
        assert_eq!(linux_args(&LinuxProbe::default()), Vec::<String>::new(), "unknown readings change nothing");
        for broken in [
            LinuxProbe { euid: Some(0), ..normal.clone() },
            LinuxProbe { userns_clone: Some("0".into()), ..normal.clone() },
            LinuxProbe { apparmor_restrict_userns: Some("1".into()), ..normal.clone() },
            LinuxProbe { max_user_namespaces: Some("0".into()), ..normal.clone() },
        ] {
            assert_eq!(linux_args(&broken), vec!["--no-sandbox".to_string()], "{broken:?}");
        }
        let docker_root = LinuxProbe { euid: Some(0), in_container: true, ..normal.clone() };
        assert_eq!(linux_args(&docker_root), vec!["--no-sandbox".to_string(), "--disable-dev-shm-usage".to_string()]);
        let docker_user = LinuxProbe { in_container: true, ..normal };
        assert_eq!(linux_args(&docker_user), vec!["--disable-dev-shm-usage".to_string()]);
    }

    #[test]
    fn this_host_adds_nothing_off_linux() {
        if !cfg!(target_os = "linux") {
            assert!(platform_args().is_empty());
        }
    }

    #[test]
    fn chrome_args_use_the_pipe_and_never_a_port() {
        let args = chrome_args(Path::new("/p"), &LaunchOpts::default());
        assert_eq!(args.first().map(String::as_str), Some("--remote-debugging-pipe"));
        assert_eq!(args.last().map(String::as_str), Some("about:blank"));
        assert!(args.contains(&"--headless=new".to_string()) && args.contains(&"--user-data-dir=/p".to_string()));
        assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port")));
        // A DevTools switch in `extra` is dropped; other extras stay.
        let o = LaunchOpts {
            extra: vec!["--remote-debugging-port=9222".into(), "--remote-debugging-address=0.0.0.0".into(), "--remote-allow-origins=*".into(), "--ignore-certificate-errors".into()],
            ..LaunchOpts::default()
        };
        let args = chrome_args(Path::new("/p"), &o);
        assert!(!args.iter().any(|a| a.starts_with("--remote-debugging-port") || a.starts_with("--remote-debugging-address") || a.starts_with("--remote-allow-origins")), "{args:?}");
        assert!(args.contains(&"--ignore-certificate-errors".to_string()));
        assert_eq!(args.iter().filter(|a| *a == "--remote-debugging-pipe").count(), 1);
        // Developer tools only: a port on top of the pipe.
        let args = chrome_args(Path::new("/p"), &LaunchOpts { debug_port: true, ..LaunchOpts::default() });
        assert!(args.contains(&"--remote-debugging-port=0".to_string()) && args.contains(&"--remote-debugging-pipe".to_string()));
    }
}
