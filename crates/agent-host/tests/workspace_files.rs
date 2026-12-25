//! The workspace and shared file calls of the agent host against Electron: `tests/fixtures/workspace-files.json`,
//! recorded from `src/backend/workspace-paths.ts` by `tools/record-workspace-files.ts`. The test makes the same folder
//! tree (folders, files, symbolic links, change times) in a temporary folder and compares each result, or each error's
//! message and Node `code`.
use codebot_agent_host::workspace_files::{
    FileFailure, PathOptions, WorkspaceAgent, list_workspace_directory, resolve_shared_file, resolve_workspace_file,
};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

fn fixture() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workspace-files.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("read the fixture")).expect("parse the fixture")
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// Makes the tree of the fixture under `root`, with the recorded change time on every file and folder.
fn make_tree(root: &Path, tree: &[Value], mtime_ms: f64) {
    for entry in tree {
        let path = root.join(text(&entry["path"]));
        match text(&entry["kind"]) {
            "dir" => std::fs::create_dir(&path).unwrap(),
            "file" => std::fs::write(&path, "x".repeat(entry["size"].as_u64().unwrap() as usize)).unwrap(),
            "link" => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(text(&entry["target"]), &path).unwrap();
            }
            other => panic!("entry kind {other}"),
        }
    }
    let time = UNIX_EPOCH + Duration::from_micros((mtime_ms * 1000.0) as u64);
    let set = |path: &Path| {
        let file = if path.is_dir() {
            std::fs::File::open(path).unwrap()
        } else {
            std::fs::File::options().write(true).open(path).unwrap()
        };
        file.set_modified(time).unwrap();
    };
    for entry in tree.iter().rev() {
        if text(&entry["kind"]) != "link" {
            set(&root.join(text(&entry["path"])));
        }
    }
    set(root);
}

fn strings(value: &Value, root: &str) -> Vec<String> {
    value.as_array().map_or_else(Vec::new, |items| {
        items.iter().map(|item| text(item).replace("$ROOT", root)).collect()
    })
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn the_file_calls_match_electron() {
    let fixture = fixture();
    let folder = tempfile::tempdir().unwrap();
    let root_path = std::fs::canonicalize(folder.path()).unwrap();
    let root = root_path.to_string_lossy().into_owned();
    make_tree(&root_path, fixture["tree"].as_array().unwrap(), fixture["mtimeMs"].as_f64().unwrap());
    let workspace = format!("{root}/Agents/{}", text(&fixture["agentId"]));
    let plain = WorkspaceAgent {
        id: text(&fixture["agentId"]).to_owned(),
        workspace_path: workspace.clone(),
        working_directory: workspace.clone(),
    };
    let project = WorkspaceAgent {
        id: text(&fixture["projectAgentId"]).to_owned(),
        workspace_path: workspace.clone(),
        working_directory: format!("{root}/project"),
    };
    let shared_root = format!("{root}/shared");
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 60, "the fixture has its cases");
    for case in cases {
        let options = &case["options"];
        let input = text(&case["input"]).replace("$ROOT", &root);
        let agent = if case["agent"] == "project" { &project } else { &plain };
        let path_options = PathOptions {
            allow_outside: options["allowOutside"].as_bool().unwrap_or(false),
            allowed_roots: strings(&options["allowedRoots"], &root),
            exact_path: options["exactPath"].as_bool().unwrap_or(false),
            file_history: strings(&options["fileHistory"], &root),
            work_folders: strings(&options["workFolders"], &root),
        };
        let got: Result<Value, FileFailure> = match text(&case["call"]) {
            "shared" => resolve_shared_file(
                &shared_root,
                &input,
                options["allowDirectory"].as_bool().unwrap_or(false),
                options["followLinks"].as_bool().unwrap_or(false),
            )
            .map(|file| file.to_value()),
            "file" => resolve_workspace_file(agent, &input, &path_options, &root).map(|file| file.to_value()),
            "directory" => list_workspace_directory(agent, &input, &path_options, &root),
            other => panic!("call {other}"),
        };
        let label = format!("{} {:?} {}", text(&case["call"]), text(&case["input"]), options);
        match (got, case.get("result"), case.get("error")) {
            (Ok(mut value), Some(expected), None) => {
                let mut expected = expected.clone();
                // The size of a folder is the file system's own number (96 on APFS, 4096 on ext4): compare the rest.
                if value["path"].as_str().is_some_and(|path| std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())) {
                    value["size"] = json!(0);
                    expected["size"] = json!(0);
                }
                let shown = serde_json::to_string(&value).unwrap().replace(&root, "$ROOT");
                assert_eq!(shown, serde_json::to_string(&expected).unwrap(), "{label}");
            }
            (Err(failure), None, Some(expected)) => {
                assert_eq!(failure.message.replace(&root, "$ROOT"), text(&expected["message"]), "message of {label}");
                assert_eq!(json!(failure.code), expected["code"], "code of {label}");
            }
            (got, expected, error) => panic!("{label}: got {got:?}, expected {expected:?} / {error:?}"),
        }
    }
}
