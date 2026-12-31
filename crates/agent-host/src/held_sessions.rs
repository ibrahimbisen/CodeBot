//! What keeps an idle agent session loaded although its idle timer ran out: programs the agent keeps running.
//!
//! - A dev server of the agent (`dev_server_start`) that is starting or running. CodeBot owns these processes (own
//!   process group), so an unload does not end them; the agent stays loaded anyway, so that it can still see and use
//!   its server without a reload.
//! - A server that the agent started itself in its provider process group (for example `npm run dev &` or `nohup` in
//!   a shell command of Claude Code). When the provider process of the session ends, its whole process group gets
//!   SIGTERM and SIGKILL (`end_group_after_exit` of `codebot_claude::process`), so an unload would end the server. A
//!   process of the group other than the provider process itself that listens on a TCP port counts as such a server.
//!
//! When neither runs, the session is released as before; the idle timer runs again while one runs.
use crate::dev_servers::dev_servers;
use std::time::Duration;

#[cfg_attr(target_os = "linux", allow(dead_code))]
const LSOF_TIMEOUT: Duration = Duration::from_secs(5);

/// Whether one of the dev servers (the `info` JSON of [`dev_servers`]) belongs to `agent_id` and runs.
pub fn runs_dev_server(servers: &[serde_json::Value], agent_id: &str) -> bool {
    servers.iter().any(|server| {
        server["agentId"].as_str() == Some(agent_id)
            && matches!(server["status"].as_str(), Some("starting" | "running"))
    })
}

/// Whether the agent has a running dev server now.
pub fn agent_runs_dev_server(agent_id: &str) -> bool {
    runs_dev_server(&dev_servers().list(None), agent_id)
}

/// The pids in the `lsof -t` output that are no provider process (`leaders`).
pub fn listeners_besides(output: &str, leaders: &[u32]) -> Vec<u32> {
    output
        .lines()
        .filter_map(|line| line.trim().parse::<u32>().ok())
        .filter(|pid| !leaders.contains(pid))
        .collect()
}

/// Whether a process in the process groups led by `leaders` (other than a leader) listens on a TCP port.
#[cfg(target_os = "linux")]
pub async fn group_listens(leaders: &[u32]) -> bool {
    use crate::listeners::{PROC, members_besides_leaders, ports_of};
    let leaders = leaders.to_vec();
    tokio::task::spawn_blocking(move || {
        let proc = std::path::Path::new(PROC);
        members_besides_leaders(proc, &leaders).into_iter().any(|pid| !ports_of(proc, pid).is_empty())
    })
    .await
    .unwrap_or(false)
}

#[cfg(all(unix, not(target_os = "linux")))]
pub async fn group_listens(leaders: &[u32]) -> bool {
    if leaders.is_empty() {
        return false;
    }
    let groups = leaders
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    // No console flag: macOS and Linux only.
    let mut command = tokio::process::Command::new("lsof");
    command
        .args(["-nP", "-a", "-g", &groups, "-iTCP", "-sTCP:LISTEN", "-t"])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    match tokio::time::timeout(LSOF_TIMEOUT, command.output()).await {
        // `lsof` exits with 1 when it finds nothing; the output is what counts.
        Ok(Ok(output)) => {
            !listeners_besides(&String::from_utf8_lossy(&output.stdout), leaders).is_empty()
        }
        _ => false,
    }
}

#[cfg(not(unix))]
pub async fn group_listens(_leaders: &[u32]) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_running_dev_server_of_the_agent_counts() {
        let servers = [
            json!({"agentId": "a1", "status": "running"}),
            json!({"agentId": "a2", "status": "stopped"}),
            json!({"agentId": "a3", "status": "starting"}),
        ];
        assert!(runs_dev_server(&servers, "a1"));
        assert!(!runs_dev_server(&servers, "a2"));
        assert!(runs_dev_server(&servers, "a3"));
        assert!(!runs_dev_server(&servers, "a4"));
    }

    #[test]
    fn the_provider_process_itself_is_no_server() {
        assert_eq!(listeners_besides("100\n205\n\n", &[100]), vec![205]);
        assert!(listeners_besides("100\n", &[100]).is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_listening_child_in_the_group_counts() {
        use std::os::unix::process::CommandExt;
        // A group leader (a shell) with a child that listens on a free TCP port, like `npm run dev &`.
        let script = "python3 -c 'import socket,time;s=socket.socket();s.bind((\"127.0.0.1\",0));s.listen();time.sleep(30)' & wait";
        let mut leader = std::process::Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = leader.id();
        let mut found = false;
        for _ in 0..50 {
            if group_listens(&[pid]).await {
                found = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        let _ = leader.wait();
        assert!(found, "the listening child was not found");
        assert!(
            !group_listens(&[pid]).await,
            "a group without processes still counts"
        );
    }
}
