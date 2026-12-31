//! Windows path forms and dev servers on a real Windows computer (`.github/workflows/windows-remote-host.yml`); on a
//! Mac or Linux the same tests run with their own path forms.
use codebot_agent_host::dev_servers::{Launch, dev_servers};
use codebot_agent_host::workspace_files::{
    PathOptions, WorkspaceAgent, is_within, list_workspace_directory, resolve_shared_file, resolve_workspace_file,
    shared_path_from_input, workspace_path_from_input,
};
use std::path::Path;
use std::time::Duration;

/// The text of the real path as `std::fs::canonicalize` gives it: `\\?\C:\...` on Windows.
fn canonical(path: &Path) -> String {
    std::fs::canonicalize(path).unwrap().to_string_lossy().into_owned()
}

/// The path as a person or an agent writes it: without `\\?\`.
fn written(path: &Path) -> String {
    canonical(path).trim_start_matches(r"\\?\").to_owned()
}

#[test]
fn a_file_of_the_folder_is_inside_it_in_every_path_form() {
    let holder = tempfile::tempdir().unwrap();
    let root = holder.path().join("Work Space");
    let other = holder.path().join("Work Space 2");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(root.join("sub").join("a.txt"), "x").unwrap();
    std::fs::write(other.join("a.txt"), "x").unwrap();
    let file = root.join("sub").join("a.txt");

    assert!(is_within(&canonical(&root), &canonical(&file)), "canonical forms");
    assert!(is_within(&written(&root), &canonical(&file)), "written root, canonical file");
    assert!(is_within(&canonical(&root), &written(&file)), "canonical root, written file");
    assert!(!is_within(&canonical(&root), &canonical(&other.join("a.txt"))), "a folder with a longer name");
    assert!(!is_within(&canonical(&root), &format!("{}/sub/../../Work Space 2/a.txt", written(&root))), "`..`");
    if cfg!(windows) {
        assert!(is_within(&written(&root).to_uppercase(), &written(&file).to_lowercase()), "letter case");
        assert!(is_within(&written(&root).replace('\\', "/"), &written(&file)), "forward slashes");
    }

    let root_text = written(&root);
    let from_name = workspace_path_from_input(&root_text, "agent-x", "sub/a.txt", &root_text, "/nowhere");
    assert_eq!(canonical(Path::new(&from_name)), canonical(&file), "a relative name");
    let from_full = workspace_path_from_input(&root_text, "agent-x", &written(&file), &root_text, "/nowhere");
    assert_eq!(canonical(Path::new(&from_full)), canonical(&file), "a full path");
    let shared = shared_path_from_input(&root_text, "Shared/sub/a.txt");
    assert_eq!(canonical(Path::new(&shared)), canonical(&file), "a shared reference");
}

#[test]
fn files_open_and_list_and_a_link_does_not_leave_the_folder() {
    let holder = tempfile::tempdir().unwrap();
    let root = holder.path().join("Work Space");
    let outside = holder.path().join("outside");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("sub").join("a.txt"), "x").unwrap();
    std::fs::write(outside.join("secret.txt"), "x").unwrap();
    let link = root.join("out");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    // A junction needs no rights, unlike a symbolic link.
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(&outside).status().unwrap().success());

    let root_text = written(&root);
    let agent = WorkspaceAgent { id: "agent-x".into(), workspace_path: root_text.clone(), working_directory: root_text.clone() };
    let options = PathOptions::default();
    let open = |input: &str| resolve_workspace_file(&agent, input, &options, "/nowhere");
    for input in ["sub/a.txt".to_owned(), written(&root.join("sub").join("a.txt")), canonical(&root.join("sub").join("a.txt"))] {
        let file = open(&input).unwrap_or_else(|error| panic!("{input}: {}", error.message));
        assert_eq!((file.name.as_str(), file.inside_workspace), ("a.txt", Some(true)), "{input}");
    }
    assert!(open("out/secret.txt").is_err(), "a link out of the folder");
    assert!(open("sub/../../outside/secret.txt").is_err(), "`..`");
    assert!(open(&written(&outside.join("secret.txt"))).is_err(), "a path outside");
    assert!(resolve_shared_file(&root_text, "Shared/sub/a.txt", false, true).is_ok());
    assert!(resolve_shared_file(&root_text, "out/secret.txt", false, false).is_err(), "a link out of the shared folder");

    let listed = list_workspace_directory(&agent, "sub", &options, "/nowhere").unwrap().to_string();
    assert!(listed.contains("./sub/a.txt"), "{listed}");
}

fn launch(command: &str, cwd: &str) -> Launch {
    Launch {
        name: String::new(),
        command: command.to_owned(),
        cwd: cwd.to_owned(),
        agent_id: None,
        script_id: None,
        path: None,
        confinement: None,
    }
}

async fn finished(command: &str, cwd: &str) -> (String, String) {
    let started = dev_servers().start(launch(command, cwd)).await.unwrap();
    let id = started["id"].as_str().unwrap().to_owned();
    for _ in 0..300 {
        if !matches!(dev_servers().info(&id).unwrap()["status"].as_str(), Some("starting" | "running")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = dev_servers().info(&id).unwrap()["status"].as_str().unwrap().to_owned();
    (status, dev_servers().logs(&id, None).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dev_server_runs_commands_in_a_folder() {
    let holder = tempfile::tempdir().unwrap();
    let folder = holder.path().join("My Project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("marker.txt"), "marker-text").unwrap();

    for cwd in [written(&folder), canonical(&folder)] {
        let show = if cfg!(windows) { "type marker.txt" } else { "cat marker.txt" };
        let (status, log) = finished(&format!("echo \"two words\" && {show}"), &cwd).await;
        assert_eq!(status, "exited", "{cwd}: {log}");
        assert!(log.contains("two words") && log.contains("marker-text"), "{log}");
    }

    if cfg!(windows) {
        std::fs::write(folder.join("tool.cmd"), "@echo from-cmd %1\r\n").unwrap();
        let (status, log) = finished("tool one && npm --version && python --version", &written(&folder)).await;
        assert_eq!(status, "exited", "{log}");
        assert!(log.contains("from-cmd one") && log.contains("Python 3"), "{log}");
    }
}

async fn open(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

async fn port_report(port: u16) -> String {
    let mut report = format!("port {port} answers: {}", open(port).await);
    let filter = format!("-iTCP:{port}");
    let probes: [(&str, Vec<&str>); 2] = if cfg!(windows) {
        [("netstat", vec!["-ano"]), ("tasklist", vec![])]
    } else {
        [("lsof", vec!["-nP", filter.as_str()]), ("ps", vec!["-A", "-o", "pid,ppid,pgid,stat,command"])]
    };
    for (program, args) in probes {
        let asked = std::time::Instant::now();
        let output = tokio::time::timeout(Duration::from_secs(20), tokio::process::Command::new(program).args(&args).kill_on_drop(true).output()).await;
        let text = match output {
            Ok(Ok(output)) => format!("{}\n{}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "no answer in 20 s".to_owned(),
        };
        report.push_str(&format!("\n--- {program} {} ({:?}): {text}", args.join(" "), asked.elapsed()));
    }
    report
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_server_shows_its_port_stops_with_its_children_and_starts_again() {
    let holder = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let python = if cfg!(windows) { "python" } else { "python3" };
    // The shell stays the parent, so the server is a child process of it.
    let command = format!("echo begin && {python} -m http.server {port} --bind 127.0.0.1 && echo end");
    let started = dev_servers().start(launch(&command, &written(holder.path()))).await.unwrap();
    let id = started["id"].as_str().unwrap().to_owned();

    for round in ["start", "restart"] {
        let asked = std::time::Instant::now();
        while !open(port).await && asked.elapsed() < Duration::from_secs(90) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let answered = asked.elapsed();
        let info = dev_servers().wait_for_port(&id, Duration::from_secs(30)).await.unwrap();
        let log = dev_servers().logs(&id, None).unwrap();
        assert_eq!(info["status"], "running", "{round}: {log}");
        if info["ports"] != serde_json::json!([port]) {
            let report = port_report(port).await;
            panic!("{round}: the ports are {}, the server answered after {answered:?}: {log}\n{report}", info["ports"]);
        }
        assert!(open(port).await, "{round}");
        if round == "start" {
            dev_servers().restart(&id).await.unwrap();
        }
    }
    let stopped = dev_servers().stop(&id).await.unwrap();
    assert_eq!(stopped["status"], "stopped");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!open(port).await, "the child process still listens");
}
