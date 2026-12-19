//! `src/project_service.rs`: the rules of the project service, on a fake disk (the logic) and on the real disk.
use codebot_workflows::dispatch;
use codebot_workflows::project_service::{Checked, DiskFolders, FolderSystem, ProjectRules, path_root, strip_verbatim};
use serde_json::{Value, json};
use std::collections::BTreeSet;

struct Fake {
    dirs: BTreeSet<&'static str>,
    protected: BTreeSet<&'static str>,
}

impl FolderSystem for Fake {
    fn is_directory(&self, path: &str) -> bool {
        self.dirs.contains(path)
    }
    fn real_path(&self, path: &str) -> String {
        path.to_owned()
    }
    fn is_protected(&self, path: &str) -> bool {
        self.protected.contains(path)
    }
}

fn rules() -> ProjectRules<Fake> {
    ProjectRules::new(Fake {
        dirs: ["/work/a", "/work/a/src", "/work/b", "/work", "/secret", "/work/c"].into(),
        protected: ["/secret"].into(),
    })
}

fn project() -> Value {
    json!({
        "id": "project-1", "name": "Site", "color": null, "mainFolder": "/work/a", "additionalFolders": ["/work/b"],
        "accessLevel": "normal", "defaultRuntime": null, "replyRule": null, "instructions": "", "agentIds": ["ag1", "ag2"],
        "agentWorkspaces": { "ag1": "/work/b" }, "ownerId": null, "createdAt": "t0", "updatedAt": "t0", "archivedAt": null,
    })
}

fn failure(result: Result<Value, codebot_workflows::project_service::ProjectFailure>) -> &'static str {
    result.expect_err("a refusal").key
}

#[test]
fn a_folder_is_chosen_missing_or_protected() {
    let r = rules();
    assert_eq!(r.check("/work/a"), Checked::Chosen("/work/a".into()));
    assert_eq!(r.check("/nope"), Checked::Refused { path: "/nope".into(), refusal: "missing" });
    assert_eq!(r.check("/secret"), Checked::Refused { path: "/secret".into(), refusal: "protected" });
    assert_eq!(r.folder_choice("/work/a"), json!({ "outcome": "chosen", "path": "/work/a" }));
    assert_eq!(r.folder_choice("/secret"), json!({ "outcome": "refused", "path": "/secret", "refusal": "protected" }));
}

#[test]
fn create_makes_the_record_and_one_agent_by_default() {
    let input = json!({ "name": "  Site  ", "mainFolder": "/work/a", "additionalFolders": ["/work/a/src", "/work/b", "/nope", "/work", "/work/b"], "replyRule": "   " });
    let plan = rules().plan_create(&input, Some("owner"), "project-9", "2027-01-01T00:00:00.000Z", 0).unwrap();
    let record = &plan["record"];
    assert_eq!(record["name"], "Site");
    assert_eq!(record["mainFolder"], "/work/a");
    // /work/a/src is inside main (dropped); /work/b is kept, then "/work" holds it and replaces it.
    assert_eq!(record["additionalFolders"], json!(["/work"]));
    assert_eq!(record["accessLevel"], "normal");
    assert_eq!(record["replyRule"], Value::Null);
    assert_eq!((&record["ownerId"], &record["agentIds"]), (&json!("owner"), &json!([])));
    assert_eq!(
        plan["agents"],
        json!([{ "projectId": "project-9", "name": "Site Dev", "role": "", "runtime": null, "access": "workspace", "instructions": null }])
    );
}

#[test]
fn create_refuses_a_missing_name_folder_and_too_many_things() {
    let r = rules();
    let ok = json!({ "name": "x", "mainFolder": "/work/a" });
    assert_eq!(
        failure(r.plan_create(&json!({ "name": " ", "mainFolder": "/work/a" }), None, "p", "t", 0)),
        "error.project.nameRequired"
    );
    assert_eq!(
        failure(r.plan_create(&json!({ "name": "x", "mainFolder": "/nope" }), None, "p", "t", 0)),
        "error.project.folderMissing"
    );
    assert_eq!(
        failure(r.plan_create(&json!({ "name": "x", "mainFolder": "/secret" }), None, "p", "t", 0)),
        "error.project.folderProtected"
    );
    let limit = r.plan_create(&ok, None, "p", "t", 100).expect_err("limit");
    assert_eq!(limit.message, "You have the maximum number of projects (100). Delete a project first.");
    let many: Vec<Value> = (0..17).map(|i| json!({ "name": format!("a{i}"), "role": "" })).collect();
    let agents = r
        .plan_create(&json!({ "name": "x", "mainFolder": "/work/a", "agents": many }), None, "p", "t", 0)
        .expect_err("agents");
    assert_eq!(agents.message, "A project can have at most 16 agents.");
}

#[test]
fn an_agent_takes_the_runtime_of_the_input_or_the_project() {
    let mut p = project();
    p["defaultRuntime"] = json!({ "provider": "codex", "model": "m1", "reasoningEffort": "low" });
    p["accessLevel"] = json!("open");
    let own = json!({ "provider": "claude", "model": "m2", "reasoningEffort": "high" });
    let seeds = rules()
        .plan_create_agent(
            &p,
            &json!({ "name": " Ann ", "role": " Writer ", "instructions": " Be brief. ", "runtime": own }),
        )
        .unwrap();
    assert_eq!(
        (seeds["name"].as_str(), seeds["role"].as_str(), seeds["access"].as_str()),
        (Some("Ann"), Some("Writer"), Some("full"))
    );
    assert_eq!(seeds["runtime"], own);
    assert_eq!(seeds["instructions"], " Be brief. ");
    let seeds = rules().plan_create_agent(&p, &json!({ "name": "Bob", "role": "" })).unwrap();
    assert_eq!(seeds["runtime"], p["defaultRuntime"]);
    assert_eq!(
        failure(rules().plan_create_agent(&p, &json!({ "name": " ", "role": "" }))),
        "error.project.agentNameRequired"
    );
    p["archivedAt"] = json!("t1");
    assert_eq!(failure(rules().plan_create_agent(&p, &json!({ "name": "Bob", "role": "" }))), "error.project.archived");
}

#[test]
fn update_builds_the_change_and_the_agent_access() {
    let r = rules();
    let plan = r
        .plan_update(
            &project(),
            &json!({ "name": " New ", "replyRule": " ", "accessLevel": "open", "color": "#aabbcc" }),
        )
        .unwrap();
    assert_eq!(plan["change"], json!({ "name": "New", "replyRule": null, "accessLevel": "open", "color": "#aabbcc" }));
    assert_eq!(plan["agentAccess"], "full");
    let same = r.plan_update(&project(), &json!({ "accessLevel": "normal" })).unwrap();
    assert_eq!(same["agentAccess"], Value::Null);
    // A new main folder drops the extra folders that it holds.
    let moved = r.plan_update(&project(), &json!({ "mainFolder": "/work" })).unwrap();
    assert_eq!(moved["change"], json!({ "mainFolder": "/work", "additionalFolders": [] }));
    assert_eq!(failure(r.plan_update(&project(), &json!({ "name": "" }))), "error.project.nameRequired");
    assert_eq!(
        failure(r.plan_update(&project(), &json!({ "mainFolder": "/secret" }))),
        "error.project.folderProtected"
    );
    // Same main folder: not checked again.
    assert_eq!(r.plan_update(&project(), &json!({ "mainFolder": "/work/a" })).unwrap()["change"], json!({}));
}

#[test]
fn archive_restore_and_delete() {
    let r = rules();
    assert_eq!(r.plan_archive(&project(), true, "t9"), json!({ "change": { "archivedAt": "t9" } }));
    assert_eq!(r.plan_archive(&project(), false, "t9"), json!({ "change": null }));
    let mut archived = project();
    archived["archivedAt"] = json!("t1");
    assert_eq!(r.plan_archive(&archived, true, "t9"), json!({ "change": null }));
    assert_eq!(r.plan_archive(&archived, false, "t9"), json!({ "change": { "archivedAt": null } }));
    let plan = r.plan_delete(&project(), &["ag1".to_owned()]);
    assert_eq!(
        plan["effects"],
        json!([{ "kind": "deleteAgent", "agentId": "ag1" }, { "kind": "setAccess", "agentId": "ag2", "access": "workspace" }])
    );
    assert_eq!((&plan["forgetChatsOf"], &plan["notifyAgents"]), (&json!(["ag1", "ag2"]), &json!(["ag2"])));
}

#[test]
fn folders_are_added_covered_replaced_refused_and_removed() {
    let r = rules();
    let added = r.plan_folder(&project(), true, "/work/c").unwrap();
    assert_eq!(
        added,
        json!({ "outcome": "added", "path": "/work/c", "replaced": [], "change": { "additionalFolders": ["/work/b", "/work/c"] } })
    );
    let covered = r.plan_folder(&project(), true, "/work/a/src").unwrap();
    assert_eq!(covered, json!({ "outcome": "covered", "path": "/work/a/src", "folder": "/work/a", "change": null }));
    let replaced = r.plan_folder(&project(), true, "/work").unwrap();
    assert_eq!(replaced["outcome"], "refused");
    assert_eq!(replaced["refusal"], "contains-main");
    let mut other = project();
    other["mainFolder"] = json!("/elsewhere");
    let replaced = r.plan_folder(&other, true, "/work").unwrap();
    assert_eq!(replaced["outcome"], "added");
    assert_eq!(replaced["replaced"], json!(["/work/b"]));
    assert_eq!(replaced["change"], json!({ "additionalFolders": ["/work"] }));
    assert_eq!(r.plan_folder(&project(), true, "/nope").unwrap()["refusal"], "missing");
    assert_eq!(r.plan_folder(&project(), true, "/secret").unwrap()["refusal"], "protected");
    let mut full = project();
    full["additionalFolders"] = json!((0..32).map(|i| format!("/x/{i}")).collect::<Vec<_>>());
    assert_eq!(r.plan_folder(&full, true, "/work/c").unwrap()["refusal"], "limit");
    assert_eq!(r.plan_folder(&project(), false, "/work/a").unwrap()["refusal"], "main");
    assert_eq!(
        r.plan_folder(&project(), false, "/work/b").unwrap(),
        json!({ "outcome": "removed", "path": "/work/b", "change": { "additionalFolders": [] } })
    );
    assert_eq!(r.plan_folder(&project(), false, "/work/zz").unwrap()["change"], Value::Null);
    let mut archived = project();
    archived["archivedAt"] = json!("t1");
    assert_eq!(failure(r.plan_folder(&archived, true, "/work/c")), "error.project.archived");
    // Removing a folder is allowed in an archived project, as in TypeScript.
    assert!(r.plan_folder(&archived, false, "/work/b").is_ok());
}

#[test]
fn an_agent_workspace_stays_inside_the_project() {
    let r = rules();
    let set = r.plan_workspace(&project(), "ag2", Some("/work/b")).unwrap();
    assert_eq!(set["change"], json!({ "agentWorkspaces": { "ag1": "/work/b", "ag2": "/work/b" } }));
    let main = r.plan_workspace(&project(), "ag1", Some("/work/a")).unwrap();
    assert_eq!(main["change"], json!({ "agentWorkspaces": {} }));
    let reset = r.plan_workspace(&project(), "ag1", None).unwrap();
    assert_eq!(reset["change"], json!({ "agentWorkspaces": {} }));
    assert_eq!(failure(r.plan_workspace(&project(), "ag1", Some("/work/c"))), "error.project.workspaceOutside");
    assert_eq!(failure(r.plan_workspace(&project(), "zz", None)), "error.project.agentNotFound");
    assert_eq!(failure(r.plan_workspace(&project(), "ag1", Some("/nope"))), "error.project.folderMissing");
}

#[test]
fn agents_are_removed_and_moved() {
    let r = rules();
    let gone = r.plan_remove_agent(&project(), "ag1", true).unwrap();
    assert_eq!(gone["change"], json!({ "agentIds": ["ag2"], "agentWorkspaces": {} }));
    assert_eq!(gone["effects"], json!([{ "kind": "deleteAgent", "agentId": "ag1" }]));
    assert_eq!(gone["notifyAgents"], json!(["ag2"]));
    let kept = r.plan_remove_agent(&project(), "ag1", false).unwrap();
    assert_eq!(kept["effects"], json!([{ "kind": "setAccess", "agentId": "ag1", "access": "workspace" }]));
    assert_eq!(kept["notifyAgents"], json!(["ag2", "ag1"]));
    let mut single = project();
    single["agentIds"] = json!(["ag1"]);
    assert_eq!(failure(r.plan_remove_agent(&single, "ag1", true)), "error.project.agentRequired");
    assert_eq!(failure(r.plan_remove_agent(&project(), "zz", true)), "error.project.agentNotFound");

    let mut target = project();
    target["id"] = json!("project-2");
    target["agentIds"] = json!(["ag9"]);
    target["accessLevel"] = json!("open");
    let moved = r.plan_add_agent(&target, Some(&project()), "ag1").unwrap();
    assert_eq!(moved["change"], json!({ "agentIds": ["ag9", "ag1"] }));
    assert_eq!(
        moved["sourceChange"],
        json!({ "projectId": "project-1", "change": { "agentIds": ["ag2"], "agentWorkspaces": {} } })
    );
    assert_eq!(moved["effects"], json!([{ "kind": "setAccess", "agentId": "ag1", "access": "full" }]));
    assert_eq!(r.plan_add_agent(&target, None, "ag9").unwrap(), json!({ "already": true }));
    assert_eq!(r.plan_add_agent(&target, None, "ag5").unwrap()["sourceChange"], Value::Null);
    let mut last = project();
    last["agentIds"] = json!(["ag1"]);
    assert_eq!(failure(r.plan_add_agent(&target, Some(&last), "ag1")), "error.project.agentRequired");
}

#[test]
fn roots_and_verbatim_paths() {
    assert_eq!(path_root("/"), "/");
    assert_eq!(path_root("/home/a"), "/");
    assert_eq!(path_root("C:\\"), "C:\\");
    assert_eq!(path_root("C:/Users"), "C:/");
    assert_eq!(path_root("C:"), "C:");
    assert_eq!(path_root("\\\\server\\share\\dir"), "\\\\server\\share\\");
    assert_eq!(path_root("\\\\server\\share"), "\\\\server\\share");
    assert_eq!(path_root("relative/dir"), "");
    assert_eq!(strip_verbatim(r"\\?\C:\Users\a"), r"C:\Users\a");
    assert_eq!(strip_verbatim(r"\\?\UNC\server\share\a"), r"\\server\share\a");
    assert_eq!(strip_verbatim("/usr/lib"), "/usr/lib");
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("codebot-project-service-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

#[test]
fn the_real_disk_finds_folders_and_protects_the_app_folders() {
    let base = scratch("disk");
    let work = base.join("work");
    let user_data = base.join("app").join("data");
    let shared = base.join("codebot").join("shared");
    for dir in [&work, &user_data, &shared] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(base.join("file.txt"), "x").unwrap();
    let disk = DiskFolders::new(user_data.to_str().unwrap(), shared.to_str().unwrap());
    let real = |p: &std::path::Path| std::fs::canonicalize(p).unwrap().to_string_lossy().into_owned();
    let rules = ProjectRules::new(disk);
    // A normal folder is chosen with its real path; a file and a missing path are "missing".
    let work_text = work.to_string_lossy().into_owned();
    assert_eq!(rules.check(&work_text), Checked::Chosen(strip_verbatim(&real(&work))));
    assert!(matches!(
        rules.check(base.join("file.txt").to_str().unwrap()),
        Checked::Refused { refusal: "missing", .. }
    ));
    assert!(matches!(rules.check(base.join("nope").to_str().unwrap()), Checked::Refused { refusal: "missing", .. }));
    // The app data, the codebot folder (the parent of the shared folder), a folder inside them, and a folder that holds
    // them (the base) are protected.
    for protected in [&user_data, &shared, &base.join("codebot"), &base, &base.join("app")] {
        let found = rules.check(protected.to_str().unwrap());
        assert!(matches!(found, Checked::Refused { refusal: "protected", .. }), "{protected:?}: {found:?}");
    }
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn the_methods_answer_over_the_dispatch() {
    let base = scratch("dispatch");
    let work = base.join("work");
    let user_data = base.join("app");
    let shared = base.join("codebot").join("shared");
    for dir in [&work, &user_data, &shared] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let disk = json!({ "userData": user_data, "sharedRoot": shared });
    let call = |method: &str, extra: Value| {
        let mut params = disk.clone();
        params.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        dispatch::call(method, &params).expect("answered")
    };
    let choice = call("workflows:projectService.checkFolder", json!({ "path": work }));
    assert_eq!(choice["outcome"], "chosen");
    let refused = call("workflows:projectService.checkFolder", json!({ "path": user_data }));
    assert_eq!(refused["refusal"], "protected");
    let plan = call(
        "workflows:projectService.planCreate",
        json!({ "input": { "name": "Site", "mainFolder": work }, "projectId": "project-1", "nowIso": "t", "projectCount": 0 }),
    );
    assert_eq!(plan["record"]["name"], "Site");
    let failed = call(
        "workflows:projectService.planCreate",
        json!({ "input": { "name": "", "mainFolder": work }, "projectId": "project-1", "nowIso": "t" }),
    );
    assert_eq!(failed["failure"]["key"], "error.project.nameRequired");
    let archived =
        call("workflows:projectService.planArchive", json!({ "project": { "archivedAt": null }, "nowIso": "t" }));
    assert_eq!(archived["change"]["archivedAt"], "t");
    assert!(dispatch::call("workflows:projectService.nothing", &json!({})).is_err());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn first_agent_name_is_the_project_name_plus_dev() {
    use codebot_workflows::project_service::first_agent_name;
    assert_eq!(first_agent_name("Open Bot Code"), "Open Bot Code Dev");
    assert_eq!(first_agent_name("Site Dev"), "Site Dev");
    assert_eq!(first_agent_name("site developer"), "site developer");
    assert_eq!(first_agent_name("Devon"), "Devon Dev");
    let long = first_agent_name(&"x".repeat(80));
    assert_eq!(long, format!("{} Dev", "x".repeat(76)));
    assert_eq!(long.encode_utf16().count(), 80);
    let wide = first_agent_name(&"😀".repeat(40));
    assert!(wide.ends_with(" Dev") && wide.encode_utf16().count() <= 80);
}
