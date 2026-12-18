use super::*;
use crate::domain_endpoints::{
    RENDERER_METHODS, contract_event_channels, contract_file, contract_request_channels,
    renderer_may_receive as any_event,
};
use crate::{Services, ServicesConfig};
use std::collections::{BTreeMap, BTreeSet};

/// The groups of `IPC_ENDPOINTS` in their order, each with its request and event channels and its scoped requests.
struct ContractGroup {
    requests: BTreeSet<String>,
    events: BTreeSet<String>,
    scoped: BTreeSet<String>,
}

fn contract_groups() -> (Vec<String>, BTreeMap<String, ContractGroup>) {
    let contract = std::fs::read_to_string(contract_file()).unwrap();
    let start = contract.find("export const IPC_ENDPOINTS = {").expect("IPC_ENDPOINTS");
    let body = &contract[start..];
    let body = &body[..body.find("\n};").expect("the end of IPC_ENDPOINTS")];
    let mut order = Vec::new();
    let mut groups = BTreeMap::new();
    let lines: Vec<(usize, &str)> = body.match_indices('\n').map(|(at, _)| (at + 1, &body[at + 1..])).collect();
    for (index, (at, rest)) in lines.iter().enumerate() {
        let line = rest.split('\n').next().unwrap_or_default();
        let Some(name) = line.strip_prefix("  ").and_then(|line| line.strip_suffix(": {")) else { continue };
        if !name.chars().all(char::is_alphanumeric) {
            continue;
        }
        let end = lines[index..]
            .iter()
            .find(|(_, rest)| rest.starts_with("  },"))
            .map(|(end, _)| *end)
            .expect("the end of a group");
        let block = &body[*at..end];
        let requests = contract_request_channels(block);
        let scoped = requests
            .iter()
            .filter(|channel| {
                // The channel is the argument of the endpoint call: `()("<channel>")`, or on its own line after
                // `()(` when the call is long. The endpoint starts at its key (`    <name>: `).
                let quoted = format!("\"{channel}\"");
                let at = block
                    .match_indices(&quoted)
                    .map(|(at, _)| at)
                    .find(|at| block[..*at].trim_end().ends_with('('))
                    .unwrap_or_else(|| panic!("the endpoint call of {channel}"));
                let from = block[..at]
                    .match_indices("\n    ")
                    .map(|(line, _)| line + 5)
                    .filter(|line| {
                        let key = &block[*line..at];
                        let name = key.split(':').next().unwrap_or_default();
                        !name.is_empty()
                            && name.chars().all(char::is_alphanumeric)
                            && key[name.len()..].starts_with(": ")
                    })
                    .last()
                    .unwrap_or(0);
                block[from..at].contains("scopedRequest") || block[from..at].contains("scopedQuery")
            })
            .cloned()
            .collect();
        order.push(name.to_owned());
        groups.insert(name.to_owned(), ContractGroup { requests, events: contract_event_channels(block), scoped });
    }
    (order, groups)
}

fn snake(name: &str) -> String {
    name.chars().fold(String::new(), |mut out, c| {
        if c.is_ascii_uppercase() {
            out.push('_');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
        out
    })
}

#[test]
fn every_module_is_in_the_table_once_in_the_order_of_the_contract() {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/channels");
    let mut files: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter_map(|name| name.strip_suffix(".rs").map(str::to_owned))
        .filter(|name| name != "mod" && name != "tests")
        .collect();
    files.sort();
    let mut modules: Vec<String> = GROUPS.iter().map(|group| snake(group.name)).collect();
    modules.sort();
    assert_eq!(modules, files, "one module file per entry of GROUPS");
    let names: Vec<&str> = GROUPS.iter().map(|group| group.name).collect();
    let (order, _) = contract_groups();
    // `leftover` is the one exception: it must come after `agent`, whose service its first check reads.
    let in_order: Vec<&str> = order.iter().map(String::as_str).filter(|name| names.contains(name) && *name != "leftover").collect();
    let without_leftover: Vec<&str> = names.iter().copied().filter(|name| *name != "leftover").collect();
    assert_eq!(without_leftover, in_order, "GROUPS is in the order of IPC_ENDPOINTS, each group once");
    let place = |name: &str| names.iter().position(|each| *each == name).unwrap();
    assert!(place("leftover") > place("agent"), "leftover registers after agent");
    assert_eq!(order.len(), 77, "the contract has {} groups; check the groups without a module", order.len());
}

#[test]
fn every_name_is_a_channel_of_the_contract() {
    let (_, contract) = contract_groups();
    let all_events: BTreeSet<&String> = contract.values().flat_map(|group| &group.events).collect();
    for group in GROUPS {
        let own = contract.get(group.name).unwrap_or_else(|| panic!("{} is not a group of IPC_ENDPOINTS", group.name));
        for channel in group.requests {
            assert!(own.requests.contains(*channel), "{channel} is not a request of IPC_ENDPOINTS.{}", group.name);
        }
        for channel in group.remote {
            assert!(group.requests.contains(channel), "{channel} of `remote` is not in `requests` of {}", group.name);
            assert!(own.scoped.contains(*channel), "{channel} is not a scoped request");
        }
        // A group may send an event of another group (memories send `agent:event`).
        for event in group.events {
            assert!(all_events.contains(&event.to_string()), "{event} is not an event of IPC_ENDPOINTS");
        }
    }
}

#[tokio::test]
async fn no_request_is_in_two_places_or_an_internal_method() {
    let mut seen = BTreeSet::new();
    for group in GROUPS {
        for channel in group.requests {
            assert!(seen.insert(*channel), "{channel} is in two groups");
            assert!(!RENDERER_METHODS.contains(channel), "{channel} is also in RENDERER_METHODS");
        }
    }
    // The sidecar of the Electron app registers every internal method and no group.
    let sidecar: BTreeSet<String> = Services::register_with(ServicesConfig::with_shared_folders(Vec::new()))
        .registry
        .methods()
        .into_iter()
        .collect();
    for channel in &seen {
        assert!(!sidecar.contains(*channel), "{channel} is also an internal method");
    }
}

#[tokio::test]
async fn the_app_answers_every_request_of_the_lists() {
    let folder = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
    );
    let methods: BTreeSet<String> = services.registry.methods().into_iter().collect();
    for group in GROUPS {
        for channel in group.requests {
            assert!(methods.contains(*channel), "{channel} of {} is not registered", group.name);
            assert!(crate::domain_endpoints::renderer_may_call(channel), "{channel} is not allowed");
            assert_eq!(group_of(channel).map(|found| found.name), Some(group.name));
        }
        for event in group.events {
            assert!(any_event(event), "{event} does not reach the renderer");
        }
    }
    for channel in ["db:init", "runtime:planContinuation.init", "os:secrets.keyring.get", "workflows:cron.next"] {
        assert!(!renderer_may_call(channel) && !routes_remote(channel), "{channel}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sharing_channels_answer_for_the_local_server_and_route_other_servers() {
    use codebot_bridge::server::EventSink;
    use serde_json::json;
    crate::channels::use_test_keys(None);
    let folder = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
    );
    for channel in ["projects:get-sharing", "projects:set-sharing", "projects:list-share-chats", "projects:leave"] {
        assert!(routes_remote(channel), "{channel} routes other servers");
    }
    let call = |channel: &'static str, server: &str, payload: serde_json::Value| {
        let (events, _received) = EventSink::channel(8);
        let params = json!({ "serverId": server, "payload": payload });
        let registry = &services.registry;
        async move { registry.call_in_process(channel, params, events).await }
    };
    let missing = call("projects:get-sharing", "local", json!("no-such-project")).await.unwrap_err();
    assert_eq!(missing.message, "This project no longer exists.");
    let invalid = call("projects:set-sharing", "local", json!("not an object")).await.unwrap_err();
    assert_eq!(invalid.message, "Invalid project request.");
    let other = call("projects:leave", "no-such-server", json!("p1")).await.unwrap_err();
    assert_eq!(other.message, "This server does not support projects. Update CodeBot on the computer that runs it.");
}

#[tokio::test]
async fn the_stop_steps_run_once_in_the_teardown_order() {
    let teardown = Teardown::default();
    let ran = Arc::new(Mutex::new(Vec::new()));
    for (order, name) in [(90.0, "host"), (60.0, "remote servers"), (115.0, "account"), (60.0, "second at 60")] {
        let ran = Arc::clone(&ran);
        teardown.add(order, name, Box::new(move || Box::pin(async move { ran.lock().unwrap().push(name) })));
    }
    assert_eq!(teardown.len(), 4);
    teardown.run().await;
    teardown.run().await;
    assert_eq!(*ran.lock().unwrap(), ["remote servers", "second at 60", "host", "account"]);
    assert!(teardown.is_empty());
}

#[tokio::test]
async fn only_declared_events_reach_the_renderer_and_shutdown_runs_the_steps() {
    let folder = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
    );
    let sent = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&sent);
    let emit: Emit = Arc::new(move |event, payload| record.lock().unwrap().push(("app windows", event, payload)));
    let record = Arc::clone(&sent);
    let main: Emit = Arc::new(move |event, payload| record.lock().unwrap().push(("main window", event, payload)));
    let preferences = services.background.app.clone().expect("the app's preference files");
    let context = Context::new(
        App { user_data: folder.path().to_path_buf(), ..App::default() },
        Arc::new(MainDb::new(Some(folder.path().to_path_buf()))),
        preferences,
        services.background.clone(),
        Renderer { app_windows: Some(emit), main_window: Some(main) },
    );
    context.emit("app:language-preference", serde_json::json!({ "language": "en" }));
    context.emit("runtime:host.call", serde_json::json!({}));
    context.emit_to_main_window("agent:event", serde_json::json!({ "type": "agents-changed" }));
    context.emit_to_main_window("runtime:host.call", serde_json::json!({}));
    let targets: Vec<(&str, String)> =
        sent.lock().unwrap().iter().map(|(target, event, _)| (*target, event.clone())).collect();
    assert_eq!(
        targets,
        [("app windows", "app:language-preference".to_owned()), ("main window", "agent:event".to_owned())]
    );
    // Without a main window (no shell) a main-window event goes nowhere, never to the app windows.
    let alone = Context::new(
        App { user_data: folder.path().to_path_buf(), ..App::default() },
        Arc::new(MainDb::new(Some(folder.path().to_path_buf()))),
        services.background.app.clone().unwrap(),
        services.background.clone(),
        Renderer {
            app_windows: Some(Arc::new(|event, _| panic!("{event} reached the app windows"))),
            main_window: None,
        },
    );
    alone.emit_to_main_window("agent:event", serde_json::json!({}));
    let stopped = Arc::new(Mutex::new(false));
    let flag = Arc::clone(&stopped);
    context.on_shutdown(60.0, "test", move || async move { *flag.lock().unwrap() = true });
    services.background.shutdown().await;
    assert!(*stopped.lock().unwrap(), "the core's shutdown runs the groups' stop steps");
}

#[test]
fn the_app_cipher_has_the_names_and_texts_of_the_electron_app() {
    let read =
        |path: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
    let catalog = read("../../packages/i18n/src/messages/en/error/app.ts");
    for (key, text) in [
        ("error.app.secretStorageUnavailable", SECRET_STORAGE_UNAVAILABLE),
        ("error.app.macSecureStorageUnavailable", MAC_SECURE_STORAGE_UNAVAILABLE),
    ] {
        assert!(catalog.contains(&format!("\"{key}\": \"{text}\",")), "{key} is not {text:?} in the catalog");
    }
    assert!(
        read("../../src/main/secret-storage-cipher.ts")
            .contains(&format!("export const SECRET_STORAGE_KEY_FILE = \"{SECRET_STORAGE_KEY_FILE}\";"))
    );
    assert!(read("../../src/main/index.ts").contains(&format!("app.setName(\"{KEY_STORE_APP_NAME}\")")));
}

#[tokio::test]
async fn the_ciphers_of_the_groups_share_one_key_store_and_the_test_keys_never_open_the_system_store() {
    use codebot_services::Cipher;
    // `Context::new` chooses the test keys in the unit tests of the core (the shell's test mode does the same).
    let folder = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
    );
    let context = Context::new(
        App { user_data: folder.path().to_path_buf(), ..App::default() },
        Arc::new(MainDb::new(Some(folder.path().to_path_buf()))),
        services.background.app.clone().unwrap(),
        services.background.clone(),
        Renderer::default(),
    );
    let sealed = context.cipher(SECRET_STORAGE_UNAVAILABLE).encrypt("token").unwrap();
    // Another group's cipher (another text) opens it: one key store per key file.
    assert_eq!(context.cipher(MAC_SECURE_STORAGE_UNAVAILABLE).decrypt(&sealed).unwrap(), "token");
    assert!(!use_test_keys(Some("another".to_owned())), "the key source is chosen once per process");
}

#[tokio::test]
async fn the_groups_share_one_instance_of_a_shared_service() {
    struct Connectors(usize);
    struct Other;
    let folder = tempfile::tempdir().unwrap();
    let services = Services::register_with(
        ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
    );
    let context = Context::new(
        App { user_data: folder.path().to_path_buf(), ..App::default() },
        Arc::new(MainDb::new(Some(folder.path().to_path_buf()))),
        services.background.app.clone().unwrap(),
        services.background.clone(),
        Renderer::default(),
    );
    let made = Arc::new(Mutex::new(0));
    let make = |made: &Arc<Mutex<usize>>| {
        let made = Arc::clone(made);
        move |_: &Context| {
            *made.lock().unwrap() += 1;
            Connectors(*made.lock().unwrap())
        }
    };
    let first = context.shared(make(&made));
    // Another group gets the context as a clone.
    let second = context.clone().shared(make(&made));
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!((*made.lock().unwrap(), first.0), (1, 1));
    // `make` may ask for another shared service.
    let other = context.shared(|context| {
        context.shared(|_| Other);
        7_u8
    });
    assert_eq!(*other, 7);
    assert!(Arc::ptr_eq(&context.shared(|_| Other), &context.clone().shared(|_| Other)));
}

/// The explorer has no group module; its scoped channels reach the other server's team API (WS, RP-013), so the shell
/// lets a call for another server through (`routes_remote`).
#[test]
fn the_scoped_explorer_channels_route_other_servers() {
    for channel in codebot_workspace::handlers::SCOPED_EXPLORER {
        assert!(routes_remote(channel), "{channel}");
    }
}
