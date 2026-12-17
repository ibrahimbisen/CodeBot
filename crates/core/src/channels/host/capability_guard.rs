//! A capability name that the app looks for hides a feature on a joined server when the host does not send the name.
//! This test reads the app's own code for the names, and fails when the host neither advertises a name nor has it in
//! [`KNOWN_GAPS`]. To fix a failure: serve the feature and add the name to the capabilities of its route group (with a
//! test), or add the name here with the reason.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use regex::Regex;
use serde_json::Value;

use crate::channels::{App, Context, MainDb, Renderer};

/// The names that the app looks for and this host does not serve: the feature stays hidden on a joined server.
const KNOWN_GAPS: &[(&str, &str)] = &[
    ("acp-registry-v1", "no route for the list of ACP agents"),
    ("agent-access-v1", "not proven with a test on this host yet"),
    ("agent-import-v1", "no route for the import of agents"),
    ("agent-import-v2", "no route for the import of agents"),
    ("any-file-attachments", "not proven with a test on this host yet"),
    ("attachment-preview-v1", "no route for the preview of an attachment"),
    ("bitwarden-connector-v1", "no connector routes"),
    ("channel-attention-v1", "not proven with a test on this host yet"),
    ("channel-browser-v1", "not proven with a test on this host yet"),
    ("channel-isolation-v1", "not proven with a test on this host yet"),
    ("connectors-v1", "no connector routes"),
    ("crm-v1", "no CRM routes"),
    ("custom-agents-v1", "no routes for custom ACP agents"),
    ("discord-access-v1", "no connector routes"),
    ("eml-attachments", "not proven with a test on this host yet"),
    ("events-v1", "no routes for the events of routines"),
    ("focus-use-v1", "no routes for Focus"),
    ("github-skills-v1", "no route that reads a skill from GitHub"),
    ("hermes-import-v1", "no route for the import of Hermes"),
    ("host-member-update-v1", "no routes that let a member update the server"),
    ("installed-skills", "no route for the skills of an agent"),
    ("instance-transfer-chunks-v1", "no routes for the move of an instance"),
    ("instance-transfer-full-copy-v1", "no routes for the move of an instance"),
    ("instance-transfer-v1", "no routes for the move of an instance"),
    ("leftover-limits-v1", "no routes for the leftover limits"),
    ("live-voice-v1", "no route for the live voice"),
    ("machine-resources-v1", "no route for the resources of the computer"),
    ("media-attachments", "not proven with a test on this host yet"),
    ("mp4-attachments", "not proven with a test on this host yet"),
    ("onepassword-connector-v1", "no connector routes"),
    ("owner-transfer-v1", "no route for a new owner"),
    ("password-managers-v1", "no connector routes"),
    ("provider-sign-in-relay-v2", "only the relay of version 1 is served"),
    ("routine-pause-reasons-v1", "no route for the pause reasons"),
    ("routine-recovery-v1", "no recovery routes"),
    ("routine-results-v1", "no routes for the results of routines"),
    ("routine-run-command-v1", "no route for the shell command of a routine"),
    ("routine-run-place-v1", "no routes for the place of a run"),
    ("routines-once-v1", "no routes for a routine that runs once"),
    ("server-audit-v1", "no route for the audit log"),
    ("shared-tables-v1", "no routes for the shared tables"),
    ("svg-attachments", "not proven with a test on this host yet"),
    ("webhook-agent-secret-v1", "no routes for the events of routines"),
    ("webhook-sender-secret-v1", "no routes for the events of routines"),
    ("webhook-tests-v1", "no routes for the events of routines"),
    ("whatsapp-connector-v1", "no connector routes"),
    ("whatsapp-read-only-v1", "no connector routes"),
    ("whatsapp-status-reactions-v1", "no connector routes"),
    ("whatsapp-working-message-v1", "no connector routes"),
    ("workflows-chats-v1", "needs the results of routines"),
    ("workflows-credit-media-unavailable-v1", "no media on credits at the host"),
    ("workflows-credit-media-v1", "no media on credits at the host"),
    ("workflows-github-v1", "no GitHub service for workflows at the host"),
    ("workflows-portable-v1", "no export of workflow files at the host"),
    ("workspace-directory-v1", "no route for the folder of a workspace"),
    ("zip-attachments", "not proven with a test on this host yet"),
];

/// The names whose absence hides nothing: a state of the server, a name that only the client
/// sends, or a name with another use.
const NOT_A_FEATURE: &[(&str, &str)] = &[
    ("agent-runtime-snapshots", "without it the app reads the same state from the routes"),
    ("host-voice-model-v1", "only a local server child has its own voice model"),
    ("hosted-site-event-markers", "the client sends it, the host reads it"),
    ("live-voice-account-v1", "served only when live voice is ready on the host"),
    ("mac-apps-limit-v1", "the name says that Mac apps are limited on the server"),
    ("opencode", "the app uses this word as the name of a provider"),
    ("prompt-detail-v1", "the client sends it, the host reads it"),
    ("routine-event-markers", "the client sends it, the host reads it"),
    ("routine-quiet-answers-v1", "the client sends it, the host reads it"),
    ("routine-run-event-markers", "the client sends it, the host reads it"),
    ("server-safe-mode-v1", "the name says that the server is in safe mode"),
    ("setting-link-markers-v1", "the client sends it, the host reads it"),
    ("workspace-only-process-limit-v1", "the name says that a Linux server limits its processes"),
];

/// The host side of the code: its names are what it serves, not what it looks for.
const HOST_CODE: &[&str] = &["crates/host/", "crates/team/", "crates/team-webrtc/", "crates/core/src/channels/host/"];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the repository")
}

/// The text of the source files under `folder`, by the path from the repository.
fn sources(folder: &str, extensions: &[&str], files: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(root().join(folder)).unwrap_or_else(|error| panic!("{folder}: {error}")) {
        let name = entry.expect("an entry").file_name().to_string_lossy().into_owned();
        let path = format!("{folder}/{name}");
        if root().join(&path).is_dir() {
            if !["preview", "tests", "node_modules", "target"].contains(&name.as_str()) {
                sources(&path, extensions, files);
            }
        } else if !name.contains(".test.") && extensions.iter().any(|extension| name.ends_with(extension)) {
            files.insert(path.clone(), std::fs::read_to_string(root().join(&path)).expect("a source file"));
        }
    }
}

/// The capability names that the app looks for, each with the first file that does.
fn looked_up() -> BTreeMap<String, String> {
    let registry = std::fs::read_to_string(root().join("crates/team/data/capability-registry.json")).expect("the registry");
    let registry: Value = serde_json::from_str(&registry).expect("JSON");
    let names: HashSet<&str> =
        registry["registry"].as_array().expect("a list").iter().filter_map(|entry| entry["name"].as_str()).collect();
    assert!(names.len() > 100, "the registry has the names of the protocol");

    let mut contracts = BTreeMap::new();
    sources("packages/contracts/src", &[".ts"], &mut contracts);
    let constant = Regex::new(r#"export const (\w+)(?::[^=]+)? =\s*"([^"]+)""#).expect("a pattern");
    let mut words: BTreeMap<String, &str> = BTreeMap::new();
    for text in contracts.values() {
        for found in constant.captures_iter(text) {
            if let Some(name) = names.get(&found[2]).filter(|_| found[1].contains("CAPABILITY")) {
                words.insert(found[1].to_owned(), name);
            }
        }
    }

    let mut files = BTreeMap::new();
    sources("src/renderer/src", &[".ts", ".tsx"], &mut files);
    sources("packages/team-client/src", &[".ts"], &mut files);
    for entry in std::fs::read_dir(root().join("crates")).expect("the crates") {
        let folder = format!("crates/{}/src", entry.expect("an entry").file_name().to_string_lossy());
        if root().join(&folder).is_dir() {
            sources(&folder, &[".rs"], &mut files);
        }
    }
    files.retain(|path, _| !HOST_CODE.iter().any(|host| path.starts_with(host)));

    // An import is not a use, and `capability === "name"` in `server-capabilities.ts` only says how to read a name.
    let skipped = Regex::new(r#"(?s)\bimport\b[^;]*?\bfrom\b|\bcapability === "[^"]+""#).expect("a pattern");
    let token = Regex::new(r#""([a-z0-9-]+)"|\b([A-Z][A-Z0-9_]+)\b"#).expect("a pattern");
    let mut found = BTreeMap::new();
    for (path, text) in &files {
        let rust = path.ends_with(".rs");
        let text = if rust { text.split("#[cfg(test)]\nmod tests").next().unwrap_or_default().into() } else { skipped.replace_all(text, "") };
        for token in token.captures_iter(&text) {
            let name = match (token.get(1), token.get(2)) {
                (Some(text), _) => names.get(text.as_str()).copied(),
                (_, Some(word)) if !rust => words.get(word.as_str()).copied(),
                _ => None,
            };
            if let Some(name) = name {
                found.entry(name.to_owned()).or_insert_with(|| path.clone());
            }
        }
    }
    found
}

/// What the app's host advertises, with the names of the ports that the desktop shell installs at its start.
fn advertised() -> BTreeSet<String> {
    crate::channels::use_test_keys(None);
    let folder = tempfile::tempdir().expect("a folder");
    let user_data = folder.path().to_path_buf();
    let services =
        crate::Services::register_with(crate::ServicesConfig::with_shared_folders(Vec::new()).with_user_data(user_data.clone()));
    let context = Context::new(
        App { user_data: user_data.clone(), ..App::default() },
        Arc::new(MainDb::new(Some(user_data))),
        services.background.app.clone().expect("the app's preference files"),
        services.background.clone(),
        Renderer { app_windows: None, main_window: None },
    );
    let mut names: BTreeSet<String> = super::app_host(&context).team_api().served_capabilities().into_iter().collect();
    let shell = [
        codebot_host::api_routes::host_update::UPDATE_CAPABILITY,
        codebot_host::api_routes::host_update::RELEASE_CAPABILITY,
        codebot_host::api_routes::host_update::RESTART_CAPABILITY,
        codebot_host::api_routes::host_sign_in::PROVIDER_HOST_SIGN_IN_CAPABILITY,
        codebot_host::remote_screen::CAPABILITY,
        codebot_host::remote_screen::SETUP_CAPABILITY,
    ];
    // The provider accounts are served when the shell gives the host its browser.
    let with_browser = codebot_host::api_routes::browser::CAPABILITIES
        .iter()
        .chain(codebot_host::api_routes::provider_accounts::CAPABILITIES.iter());
    names.extend(shell.iter().chain(with_browser).map(|name| (*name).to_owned()));
    names
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_host_advertises_each_name_the_app_looks_for_or_lists_it_as_a_gap() {
    let (looked_up, advertised) = (looked_up(), advertised());
    let listed: BTreeMap<&str, &str> = KNOWN_GAPS.iter().chain(NOT_A_FEATURE).copied().collect();
    assert_eq!(listed.len(), KNOWN_GAPS.len() + NOT_A_FEATURE.len(), "a name is listed twice");
    assert!(looked_up.len() > 100, "found only {} names in the app", looked_up.len());

    let hidden: Vec<String> = looked_up
        .iter()
        .filter(|(name, _)| !advertised.contains(*name) && !listed.contains_key(name.as_str()))
        .map(|(name, path)| format!("{name} ({path})"))
        .collect();
    assert!(hidden.is_empty(), "the host does not advertise these names, so a joined server hides the feature:\n{}", hidden.join("\n"));

    let closed: Vec<&str> = listed.keys().copied().filter(|name| advertised.contains(*name)).collect();
    assert!(closed.is_empty(), "the host advertises these names now; remove them from the list: {closed:?}");
    let unused: Vec<&str> = listed.keys().copied().filter(|name| !looked_up.contains_key(*name)).collect();
    assert!(unused.is_empty(), "the app does not look for these names; remove them from the list: {unused:?}");
}
