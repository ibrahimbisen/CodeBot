//! Conformance against behaviour recorded from the TypeScript code (tests/golden/record.mjs -> golden.json).

use codebot_remote::cua::{self, ArtifactInput};
use codebot_remote::sunshine;
use serde_json::Value;
use std::path::PathBuf;

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/golden.json")).unwrap()
}

#[test]
fn sunshine_password_hash_matches_ts() {
    for case in golden()["hash"].as_array().unwrap() {
        let got = sunshine::password_hash(case["password"].as_str().unwrap(), case["salt"].as_str().unwrap());
        assert_eq!(got, case["hash"].as_str().unwrap());
    }
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn cua_endpoint_matches_ts() {
    for case in golden()["endpoints"].as_array().unwrap() {
        let i = &case["input"];
        let got = cua::resolve_endpoint(
            i["platform"].as_str().unwrap(),
            i["userDataPath"].as_str().unwrap(),
            i["temporaryDirectory"].as_str().unwrap(),
            i["runtimeDirectory"].as_str(),
        )
        .unwrap();
        assert_eq!(serde_json::to_value(&got).unwrap(), case["output"]);
    }
}

#[test]
fn cua_command_alias_matches_ts() {
    for case in golden()["aliases"].as_array().unwrap() {
        let i = &case["input"];
        let got = cua::command_alias(i["platform"].as_str().unwrap(), i["isPackaged"].as_bool().unwrap(), i["appImagePath"].as_str(), i["userDataPath"].as_str().unwrap());
        assert_eq!(got.map(|p| p.to_string_lossy().into_owned()), case["output"].as_str().map(String::from));
    }
}

#[cfg(unix)]
#[test]
fn cua_resolve_matches_ts() {
    use std::os::unix::fs::PermissionsExt;
    let g = &golden()["cuaResolve"]["rootRelative"];
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("build/cua-driver/darwin/arm64");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("cua-driver"), "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(bin.join("cua-driver"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let input = ArtifactInput {
        resources_path: root.path().join("res"),
        source_root: root.path().to_path_buf(),
        platform: "darwin".into(),
        architecture: "arm64".into(),
        home_directory: root.path().join("home"),
        path_variable: Some(String::new()),
        ..Default::default()
    };
    let found = cua::resolve_driver(&input).map(|p| p.strip_prefix(root.path()).unwrap().to_string_lossy().into_owned());
    // TS recorded the path after `root`, with a leading slash.
    assert_eq!(found.map(|p| format!("/{p}")), g["found"].as_str().map(String::from));
    assert_eq!(cua::resolve_driver(&ArtifactInput { platform: "freebsd".into(), ..input.clone() }), None);
    assert!(g["unsupported"].is_null() && g["missing"].is_null());
    assert_eq!(cua::resolve_driver(&ArtifactInput { source_root: PathBuf::from("/nonexistent-x"), ..input }), None);
}

#[test]
fn runtime_paths_missing_like_ts() {
    assert!(golden()["desktopMissing"].is_null());
    assert_eq!(codebot_remote::lock::resolve_runtime(std::path::Path::new("/nonexistent/x"), None, "darwin", "arm64"), None);
    assert_eq!(codebot_remote::lock::resolve_runtime(std::path::Path::new("/x"), None, "win32", "arm64"), None);
}
