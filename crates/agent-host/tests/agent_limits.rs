//! The folder limits of an agent hold in CodeBot's own tools too, on a real host with one saved agent.
#[path = "support/agent_world.rs"]
mod agent_world;

use agent_world::{World, add_agent, world_in};
use codebot_agent_host::dev_servers::{Launch, dev_servers};
use codebot_agent_host::engine_routes::workspace::{ProjectContextSource, check_agent_folders, set_project_context_source};
use codebot_agent_host::tools::default_gate;
use codebot_app_services::agents::AgentService;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

struct OneProject(Value);

impl ProjectContextSource for OneProject {
    fn context_of(&self, _agent_id: &str) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// A host with an agent, the folder of its project and a folder that nobody gave it.
struct Place {
    world: World,
    project: PathBuf,
    other: PathBuf,
}

impl Place {
    async fn new() -> Self {
        // The temporary folders are open to each agent, so the files of this host are in the build folder.
        let world = world_in(tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()).await;
        let base = codebot_bridge::paths::real_path(world.host.home().parent().unwrap()).unwrap();
        let (project, other) = (base.join("shop"), base.join("other"));
        for folder in [&project, &other] {
            std::fs::create_dir_all(folder).unwrap();
        }
        Self { world, project, other }
    }

    /// The agent works in the project with the folder lock `level`.
    async fn lock(&self, level: &str) {
        let folder = self.project.display().to_string();
        let context = json!({ "projectId": "p1", "projectName": "Shop", "mainFolder": folder, "workspace": folder,
            "folders": [folder], "accessLevel": level, "replyRule": "", "instructions": "" });
        set_project_context_source(&self.world.host, Some(Arc::new(OneProject(context))));
        let agent = Value::Object(self.world.host.store().unwrap().existing(&self.world.agent).unwrap());
        check_agent_folders(&self.world.host, &agent).await;
    }

    fn shared(&self) -> PathBuf {
        self.world.host.store().unwrap().shared_root().to_path_buf()
    }
}

/// The links and the file list of a chat lead to the folder where the agent works, not only to its private one.
#[tokio::test(flavor = "multi_thread")]
async fn the_person_opens_the_files_of_the_project_from_the_chat() {
    let place = Place::new().await;
    let (host, id) = (&place.world.host, place.world.agent.as_str());
    let agent = Value::Object(host.store().unwrap().existing(id).unwrap());
    let private = codebot_bridge::paths::real_path(agent["workspacePath"].as_str().unwrap()).unwrap();
    let main = place.project.join("src").join("main.rs");
    let button = place.project.join("packages").join("ui").join("src").join("Button.tsx");
    let (plan, notes) = (private.join("plan.md"), place.other.join("notes.txt"));
    for file in [&main, &button, &plan, &notes] {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, "text").unwrap();
    }
    place.lock("open").await;
    let open = |written: String, exact: bool| async move {
        let file = host.resolve_local_workspace_file(id, &written, exact).await;
        file.map(|file| PathBuf::from(file["path"].as_str().unwrap())).map_err(|error| error.message)
    };
    for written in ["src/main.rs".to_string(), "./src/main.rs:12".to_string(), main.display().to_string()] {
        assert_eq!(open(written.clone(), false).await, Ok(main.clone()), "{written}");
    }
    assert_eq!(open(plan.display().to_string(), true).await, Ok(plan));
    assert!(open(notes.display().to_string(), false).await.is_err(), "a folder that is not the agent's");
    let listed = host.list_local_workspace_directory(id, ".").await.unwrap();
    let names: Vec<&str> = listed["entries"].as_array().unwrap().iter().filter_map(|entry| entry["name"].as_str()).collect();
    assert_eq!((listed["name"].as_str(), names), (Some("shop"), vec!["packages", "src"]));

    // The agent worked in a folder of the project and names a file as it saw it there.
    assert!(open("src/Button.tsx".into(), false).await.is_err());
    let folder = place.project.join("packages").join("ui");
    host.file_history().record(id, agent["threadId"].as_str().unwrap(), &json!([]), &json!([folder]));
    assert_eq!(open("src/Button.tsx".into(), false).await, Ok(button));
    assert!(open("src/Button.tsx".into(), true).await.is_err(), "an exact path");
}

fn picture(file: &Path) {
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30])).save(file).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_locked_project_hides_the_other_files_from_every_tool() {
    let place = Place::new().await;
    let world = &place.world;
    let files = [
        place.other.join("a.png"),
        place.project.join("b.png"),
        place.shared().join("Transfers").join("transfer-1").join("c.png"),
        place.shared().join("d.png"),
    ];
    files.iter().for_each(|file| picture(file));
    for (level, open) in [
        ("normal", [false, true, true, false]),
        ("strict", [false, true, true, false]),
        ("edit", [true; 4]),
        ("open", [true; 4]),
    ] {
        place.lock(level).await;
        for (file, open) in files.iter().zip(open) {
            let what = format!("{level} {}", file.display());
            let read = world.tool("read_image", json!({ "path": file })).await;
            assert_eq!(read.contains("sourceWidth"), open, "{what}: {read}");
            let avatar = world.tool("update_profile", json!({ "agentId": world.agent, "avatarPath": file })).await;
            assert_eq!(avatar.contains("Folder lock"), !open, "{what}: {avatar}");
            let upload = world.tool_of("codebot_browser", "upload_files", json!({ "target": { "ref": "e1" }, "paths": [file] })).await;
            assert_eq!(upload.contains("Folder lock"), !open, "{what}: {upload}");
        }
        let shared = world.tool("attach_files_to_response", json!({ "paths": ["Shared/d.png"] })).await;
        assert_eq!(shared.contains("\"attached\""), open[3], "{level}: {shared}");
    }
}

/// The app opens the files of a message, and the app has no limits.
#[tokio::test(flavor = "multi_thread")]
async fn a_locked_agent_sends_only_files_that_it_may_read() {
    let place = Place::new().await;
    let world = &place.world;
    world.host.tools().set_gate(Arc::new(|| {
        let mut gate = default_gate();
        gate.features.insert("channels".into(), true);
        gate
    }));
    let ben = add_agent(&world.host, "Ben").await;
    let (notes, plan) = (place.other.join("notes.txt"), place.project.join("plan.md"));
    std::fs::write(&notes, "notes").unwrap();
    std::fs::write(&plan, "plan").unwrap();
    for (level, open) in [("normal", false), ("strict", false), ("edit", true), ("open", true)] {
        place.lock(level).await;
        let send = |path: Value| world.tool("send_message", json!({ "recipientAgentIds": [ben], "text": "Look.", "paths": [path] }));
        let post = |path: Value| world.tool("send_to_channel", json!({ "channelId": ben, "text": "Look.", "paths": [path] }));
        for (what, answer) in [("message", send(json!(notes)).await), ("channel", post(json!(notes)).await)] {
            assert_eq!(answer.contains("Folder lock"), !open, "{level} {what}: {answer}");
        }
        let sent = async |path: Value| {
            let answer = send(path).await;
            let sent: Value = serde_json::from_str(&answer).unwrap_or_else(|_| panic!("{level}: {answer}"));
            place.shared().join("Transfers").join(sent["messageId"].as_str().unwrap()).join("plan.md")
        };
        let received = sent(json!(plan)).await;
        for path in [json!("plan.md"), json!(received)] {
            assert_eq!(std::fs::read_to_string(sent(path).await).unwrap(), "plan", "{level}");
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_link_does_not_lead_out_of_a_locked_project() {
    let place = Place::new().await;
    picture(&place.other.join("a.png"));
    std::os::unix::fs::symlink(&place.other, place.project.join("link")).unwrap();
    place.lock("normal").await;
    let read = place.world.tool("read_image", json!({ "path": "link/a.png" })).await;
    assert!(read.contains("Folder lock"), "{read}");
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_command_of_a_strict_project_does_not_see_other_folders() {
    let place = Place::new().await;
    std::fs::write(place.other.join("notes.txt"), "private words").unwrap();
    std::fs::write(place.project.join("own.txt"), "words of the project").unwrap();
    place.lock("strict").await;
    let command = format!("cat own.txt; cat '{}'; echo ended", place.other.join("notes.txt").display());
    let started = place.world.tool_json("dev_server_start", json!({ "command": command, "waitSeconds": 5 })).await;
    let output = started["output"].as_str().unwrap();
    assert!(output.contains("words of the project") && output.contains("ended"), "{started}");
    assert!(!output.contains("private words"), "{started}");
    assert!(started["sandbox"].as_str().unwrap().contains(&place.project.display().to_string()), "{started}");
}

async fn by_the_person(cwd: &Path) -> String {
    let launch = Launch {
        name: String::new(),
        command: "echo private words".into(),
        cwd: cwd.display().to_string(),
        agent_id: None,
        script_id: None,
        path: None,
        confinement: None,
    };
    let id = dev_servers().start(launch).await.unwrap()["id"].as_str().unwrap().to_string();
    dev_servers().wait_for_port(&id, Duration::from_secs(10)).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_of_a_locked_project_sees_only_the_dev_servers_of_its_folders() {
    let place = Place::new().await;
    let world = &place.world;
    let (own, other) = (by_the_person(&place.project).await, by_the_person(&place.other).await);
    place.lock("open").await;
    let listed = world.tool("dev_server_list", json!({ "all": true })).await;
    assert!(listed.contains(&own) && listed.contains(&other), "{listed}");

    place.lock("normal").await;
    let listed = world.tool("dev_server_list", json!({ "all": true })).await;
    assert!(listed.contains(&own) && !listed.contains(&other), "{listed}");
    let read = world.tool("dev_server_logs", json!({ "id": own })).await;
    assert!(read.contains("private words"), "{read}");
    for tool in ["dev_server_logs", "dev_server_stop", "dev_server_restart"] {
        let answer = world.tool(tool, json!({ "id": other })).await;
        assert!(answer.contains("There is no dev server"), "{tool}: {answer}");
    }
    let restarted = world.tool("dev_server_restart", json!({ "id": own })).await;
    assert!(restarted.contains("you did not start this dev server"), "{restarted}");
    for (tool, arguments) in [
        ("dev_server_start", json!({ "command": "ls", "folder": place.other })),
        ("project_scripts", json!({ "folder": place.other })),
    ] {
        let answer = world.tool(tool, arguments).await;
        assert!(answer.contains("Folder lock"), "{tool}: {answer}");
    }
}
