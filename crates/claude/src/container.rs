//! The container driver of the folder lock (`src/backend/lock/container.ts`): one Docker or Podman container per
//! project. The container mounts the lock's folders (read-only where the lock says so), runs `sleep infinity`, and
//! each agent process starts in it with `exec` ([`crate::launch::container_exec_target`]).
//!
//! The policy is `CODEBOT_LOCK_CONTAINER=auto|always|never`; the image is `CODEBOT_LOCK_CONTAINER_IMAGE`.
use crate::launch::{ContainerMount, ContainerPlan};
use crate::lock::Platform;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const IMAGE_VARIABLE: &str = "CODEBOT_LOCK_CONTAINER_IMAGE";
const POLICY_VARIABLE: &str = "CODEBOT_LOCK_CONTAINER";
const DEFAULT_IMAGE: &str = "docker.io/library/ubuntu:24.04";
const MOUNTS_LABEL: &str = "codebot.lock.mounts";
const NAME_PREFIX: &str = "codebot-lock-";
const TOOLS: [&str; 2] = ["docker", "podman"];
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
const ERROR_LIMIT: usize = 400;

/// `ContainerPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Auto,
    Always,
    Never,
}

/// `containerPolicy()`.
pub fn policy() -> Policy {
    match std::env::var(POLICY_VARIABLE).unwrap_or_default().trim().to_lowercase().as_str() {
        "always" => Policy::Always,
        "never" => Policy::Never,
        _ => Policy::Auto,
    }
}

/// The folders where Docker, Podman, OrbStack and Rancher Desktop put their CLI on macOS. An app that the Finder
/// starts has a short `PATH` without them.
fn mac_tool_folders(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        home.join(".docker/bin"),
        home.join(".orbstack/bin"),
        home.join(".rd/bin"),
        PathBuf::from("/opt/podman/bin"),
        PathBuf::from("/Applications/Docker.app/Contents/Resources/bin"),
    ]
}

/// `findContainerTool()`: the first `docker` or `podman` program in `PATH` (on macOS also in the usual install
/// folders).
pub fn find_tool() -> Option<String> {
    let platform = Platform::current();
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    if platform == Platform::Darwin
        && let Some(home) = std::env::home_dir()
    {
        folders.extend(mac_tool_folders(&home));
    }
    let suffixes: &[&str] = if platform == Platform::Windows { &[".exe", ".cmd", ".bat"] } else { &[""] };
    TOOLS.iter().find_map(|tool| {
        folders.iter().filter(|folder| !folder.as_os_str().is_empty()).find_map(|folder| {
            suffixes.iter().map(|suffix| folder.join(format!("{tool}{suffix}"))).find(|candidate| candidate.is_file())
        })
    })
    .map(|found| found.to_string_lossy().into_owned())
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn container_name(project_id: &str, mounts: &str) -> String {
    let safe: String = project_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') { c } else { '-' })
        .take(48)
        .collect();
    format!("{NAME_PREFIX}{safe}-{}-{mounts}", &sha256_hex(project_id)[..8])
}

fn platform_name(platform: Platform) -> &'static str {
    match platform {
        Platform::Darwin => "darwin",
        Platform::Linux => "linux",
        Platform::Windows => "win32",
    }
}

/// `currentUser()`: `uid:gid` of this process.
fn current_user() -> Option<String> {
    if !cfg!(unix) {
        return None;
    }
    static USER: OnceLock<Option<String>> = OnceLock::new();
    USER.get_or_init(|| {
        let id = |flag: &str| {
            let output = std::process::Command::new("/usr/bin/id").arg(flag).output().ok()?;
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            (output.status.success() && !text.is_empty()).then_some(text)
        };
        Some(format!("{}:{}", id("-u")?, id("-g")?))
    })
    .clone()
}

fn unique(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !out.contains(value) {
            out.push(value.clone());
        }
    }
    out
}

/// `containerPlan(input)`.
pub fn plan(tool: &str, project_id: &str, writable_folders: &[String], read_only_folders: &[String], workdir: &str) -> ContainerPlan {
    let platform = Platform::current();
    let writable = unique(writable_folders);
    let read_only: Vec<String> = unique(read_only_folders).into_iter().filter(|folder| !writable.contains(folder)).collect();
    let image = std::env::var(IMAGE_VARIABLE).ok().map(|image| image.trim().to_string()).filter(|image| !image.is_empty());
    let mut mounts: Vec<ContainerMount> = writable.into_iter().map(|host| ContainerMount { host, read_only: false }).collect();
    mounts.extend(read_only.into_iter().map(|host| ContainerMount { host, read_only: true }));
    let mut plan = ContainerPlan {
        tool: tool.to_string(),
        tool_args: Vec::new(),
        name: String::new(),
        workdir: crate::launch::container_path(workdir, platform_name(platform)),
        platform: platform_name(platform).to_string(),
        image: image.unwrap_or_else(|| DEFAULT_IMAGE.to_string()),
        mounts,
        user: current_user(),
    };
    plan.name = container_name(project_id, &mounts_key(&plan));
    plan
}

/// `mountsKey(plan)`.
fn mounts_key(plan: &ContainerPlan) -> String {
    let mounts: Vec<serde_json::Value> =
        plan.mounts.iter().map(|mount| json!({ "host": mount.host, "readOnly": mount.read_only })).collect();
    sha256_hex(&json!([plan.image, plan.user, mounts]).to_string())[..16].to_string()
}

/// `containerRunArgs(plan)`.
fn run_args(plan: &ContainerPlan) -> Vec<String> {
    let mut args: Vec<String> = ["run", "--detach", "--init", "--name"].map(String::from).to_vec();
    args.push(plan.name.clone());
    args.push("--label".into());
    args.push(format!("{MOUNTS_LABEL}={}", mounts_key(plan)));
    args.extend(["--security-opt", "no-new-privileges", "--cap-drop", "ALL", "--tmpfs", "/tmp"].map(String::from));
    if let Some(user) = &plan.user {
        args.push("--user".into());
        args.push(user.clone());
    }
    for mount in &plan.mounts {
        args.push("--volume".into());
        let inside = crate::launch::container_path(&mount.host, &plan.platform);
        args.push(format!("{}:{inside}{}", mount.host, if mount.read_only { ":ro" } else { "" }));
    }
    args.push("--workdir".into());
    args.push(plan.workdir.clone());
    args.push(plan.image.clone());
    args.push("sleep".into());
    args.push("infinity".into());
    args
}

/// The environment of the container tool: this app's, with the tool's folder first in `PATH` (Docker finds its
/// credential helpers there).
fn tool_environment(tool: &str) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = codebot_bridge::process::environment().filter(|(name, _)| name != "PATH").collect();
    let mut folders: Vec<PathBuf> = Path::new(tool).parent().map(Path::to_path_buf).into_iter().collect();
    if let Some(path) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&path));
    }
    if let Ok(path) = std::env::join_paths(folders) {
        env.push(("PATH".into(), path.to_string_lossy().into_owned()));
    }
    env
}

/// Runs the container tool: `Ok(stdout)` or `Err(what failed)`.
async fn run(plan: &ContainerPlan, args: &[String]) -> Result<String, String> {
    let mut command = tokio::process::Command::new(&plan.tool);
    command
        .args(&plan.tool_args)
        .args(args)
        .env_clear()
        .envs(tool_environment(&plan.tool))
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    codebot_bridge::process::hide_console(command.as_std_mut());
    let output = match tokio::time::timeout(RUN_TIMEOUT, command.output()).await {
        Err(_) => return Err(format!("{} did not answer in {} seconds", plan.tool, RUN_TIMEOUT.as_secs())),
        Ok(Err(error)) => return Err(format!("{} could not start: {error}", plan.tool)),
        Ok(Ok(output)) => output,
    };
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let status = output.status.code().map_or_else(|| "a signal".to_string(), |code| format!("code {code}"));
    Err(if stderr.is_empty() { format!("{} exited with {status}", plan.tool) } else { stderr })
}

fn start_gate(name: &str) -> Arc<tokio::sync::Mutex<()>> {
    static GATES: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Mutex::default);
    Arc::clone(GATES.lock().unwrap_or_else(PoisonError::into_inner).entry(name.to_string()).or_default())
}

pub async fn ensure(plan: &ContainerPlan) -> Result<(), String> {
    let gate = start_gate(&plan.name);
    let _turn = gate.lock().await;
    let format = format!("{{{{.State.Running}}}} {{{{index .Config.Labels \"{MOUNTS_LABEL}\"}}}}");
    let inspected = run(plan, &["inspect".into(), "--format".into(), format, plan.name.clone()]).await;
    if let Ok(state) = &inspected {
        if *state == format!("true {}", mounts_key(plan)) {
            return Ok(());
        }
        let _ = run(plan, &["rm".into(), "--force".into(), plan.name.clone()]).await;
    }
    run(plan, &run_args(plan)).await.map(|_| ()).map_err(|error| error.chars().take(ERROR_LIMIT).collect())
}

/// `removeProjectContainer(plan)`.
pub async fn remove(plan: &ContainerPlan) {
    let _ = run(plan, &["rm".into(), "--force".into(), plan.name.clone()]).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_keys_follow_the_old_app() {
        let name = container_name("proj/one two", "0123456789abcdef");
        assert!(name.starts_with("codebot-lock-proj-one-two-") && name.ends_with("-0123456789abcdef"));
        assert_eq!(name.len(), "codebot-lock-proj-one-two-".len() + 8 + 17);
        let plan = ContainerPlan {
            tool: "docker".into(),
            tool_args: Vec::new(),
            name,
            workdir: "/p".into(),
            platform: "linux".into(),
            image: DEFAULT_IMAGE.into(),
            mounts: vec![ContainerMount { host: "/p".into(), read_only: false }, ContainerMount { host: "/r".into(), read_only: true }],
            user: Some("501:20".into()),
        };
        let args = run_args(&plan);
        assert!(args.windows(2).any(|pair| pair == ["--volume", "/r:/r:ro"]));
        assert!(args.windows(2).any(|pair| pair == ["--user", "501:20"]));
        assert_eq!(args.last().map(String::as_str), Some("infinity"));
    }

    #[test]
    fn two_agents_of_a_project_with_other_folders_have_their_own_container() {
        let of = |folder: &str| plan("docker", "project", &[folder.to_string()], &[], folder).name;
        assert_eq!(of("/work/one"), of("/work/one"));
        assert_ne!(of("/work/one"), of("/work/two"));
    }
}
