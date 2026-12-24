#![cfg(unix)]
use codebot_claude::launch::ProcessCommand;
use codebot_claude::process::{self, ProcessExit, STDERR_TAIL_BYTES, Spawned};
use std::path::Path;
use std::time::{Duration, Instant};

fn sh(script: &str) -> ProcessCommand {
    ProcessCommand {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        cwd: None,
        env: vec![],
        windows_verbatim: false,
        own_group: true,
        tree_kill: false,
        refuse_cloud_downloads: false,
    }
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

async fn alive(pid: &str) -> bool {
    tokio::process::Command::new("kill").args(["-0", pid]).status().await.is_ok_and(|status| status.success())
}

#[tokio::test(flavor = "multi_thread")]
async fn close_ends_input_and_lets_the_cli_exit_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let Spawned { control, stdin, stdout: _stdout, .. } =
        process::spawn(&sh(&format!("cat >/dev/null; sleep 0.3; echo bye > {}", quoted(&marker))), true).unwrap();
    drop(stdin);
    control.close();
    let exit = tokio::time::timeout(Duration::from_secs(3), control.wait_exit()).await.unwrap();
    assert_eq!(exit, ProcessExit { code: Some(0), signal: None });
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "bye\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn close_sends_sigterm_after_the_two_second_grace() {
    let Spawned { control, stdin: _stdin, stdout: _stdout, .. } =
        process::spawn(&sh("trap 'exit 143' TERM; while :; do sleep 0.05; done"), true).unwrap();
    let started = Instant::now();
    control.close();
    let exit = tokio::time::timeout(Duration::from_secs(6), control.wait_exit()).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(exit, ProcessExit { code: Some(143), signal: None });
    assert!(elapsed >= Duration::from_millis(1_900), "SIGTERM came after {elapsed:?}");
    assert!(elapsed < Duration::from_millis(4_000), "SIGTERM came after {elapsed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn close_kills_a_cli_that_ignores_sigterm_after_seven_seconds() {
    let Spawned { control, stdin: _stdin, stdout: _stdout, .. } =
        process::spawn(&sh("trap '' TERM; while :; do sleep 0.05; done"), true).unwrap();
    let started = Instant::now();
    control.close();
    let exit = tokio::time::timeout(Duration::from_secs(12), control.wait_exit()).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(exit, ProcessExit { code: None, signal: Some("SIGKILL".into()) });
    assert!(elapsed >= Duration::from_millis(6_900), "SIGKILL came after {elapsed:?}");
    assert!(elapsed < Duration::from_millis(9_500), "SIGKILL came after {elapsed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_group_ends_when_the_leader_exits() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let Spawned { control, stdin: _stdin, stdout: _stdout, .. } =
        process::spawn(&sh(&format!("sleep 30 & echo $! > {}; exit 0", quoted(&pid_file))), true).unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(3), control.wait_exit()).await.unwrap();
    assert_eq!(exit, ProcessExit { code: Some(0), signal: None });
    let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
    let deadline = Instant::now() + Duration::from_secs(3);
    while alive(&pid).await {
        assert!(Instant::now() < deadline, "the background child {pid} is still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signal_exit_is_reported_by_name() {
    let Spawned { control, stdin: _stdin, stdout: _stdout, .. } = process::spawn(&sh("kill -TERM $$"), true).unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(3), control.wait_exit()).await.unwrap();
    assert_eq!(exit, ProcessExit { code: None, signal: Some("SIGTERM".into()) });
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stderr_tail_keeps_the_end_and_is_complete_at_exit() {
    let Spawned { control, stdin: _stdin, stdout: _stdout, stderr_tail } =
        process::spawn(&sh("head -c 40000 /dev/zero | tr '\\0' a >&2; printf end >&2; exit 4"), true).unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(3), control.wait_exit()).await.unwrap();
    assert_eq!(exit, ProcessExit { code: Some(4), signal: None });
    let text = stderr_tail.lock().unwrap().text();
    assert!(text.ends_with("aaend"), "{}", &text[text.len().saturating_sub(20)..]);
    assert!(text.len() >= STDERR_TAIL_BYTES && text.len() <= 2 * STDERR_TAIL_BYTES);
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_environment_replaces_the_parent_one() {
    let mut command = sh("printf '%s|%s' \"$ONLY\" \"$HOME\" >&2");
    command.env = vec![("ONLY".into(), "yes".into())];
    let Spawned { control, stdin: _stdin, stdout: _stdout, stderr_tail } = process::spawn(&command, false).unwrap();
    control.wait_exit().await;
    assert_eq!(stderr_tail.lock().unwrap().text(), "yes|");
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_failures_carry_the_node_error_code() {
    let missing = process::spawn(&ProcessCommand { command: "/nonexistent/claude".into(), args: vec![], ..sh("") }, true);
    assert_eq!(process::errno_name(&missing.err().unwrap()), "ENOENT");
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("claude");
    std::fs::write(&plain, "#!/bin/sh\n").unwrap();
    let denied = process::spawn(&ProcessCommand { command: plain.display().to_string(), args: vec![], ..sh("") }, true);
    assert_eq!(process::errno_name(&denied.err().unwrap()), "EACCES");
}
