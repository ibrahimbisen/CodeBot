//! `storage:open-file`, `storage:get-library-folders`, `storage:change-library-folders`
//! (`src/main/ipc/storage-handlers.ts`: `openFile`, `getLibraryFolders`, `changeLibraryFolders`).
use super::library::{Action, Folder, Snapshot, decode_snapshot, parse_action};
use super::parse::parse_open_file;
use super::{Context, Storage, storage};
use crate::agent_groups::attachments::AttachmentChannels;
use crate::agent_groups::{Failure, inputs};
use codebot_app_services::{AppServices, RemoteRequestInit};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use serde_json::{Value, json};
use std::sync::Arc;

/// `LIBRARY_FOLDERS_CAPABILITY`, `LIBRARY_FOLDERS_ROUTES`.
const CAPABILITY: &str = "library-folders-v1";
const READ_ROUTE: &str = "/v1/library-folders";
const ACTIONS_ROUTE: &str = "/v1/library-folders/actions";
/// `sourceText("error.team.libraryFoldersUnsupported")`.
const UNSUPPORTED: &str = "Library folders are not supported by this connection.";

fn plain(text: String) -> RpcError {
    RpcError::from(Failure::plain(text))
}

/// The attachment channels of the app, the one `agentAttachments` uses (`context.shared`).
fn attachments(context: &Context) -> Arc<AttachmentChannels> {
    context.shared(|context| {
        AttachmentChannels::new(context.services.clone(), super::super::agent_attachments::preview_pages(context))
            .with_user_data(context.user_data.clone())
    })
}

/// `openFile`: `openAttachmentForServer` with `{ attachmentId: fileId, action }`.
async fn open_file(files: Arc<AttachmentChannels>, params: Value) -> Result<Value, RpcError> {
    let (server, (file_id, action)) = inputs::agent_request(&params, parse_open_file).map_err(plain)?;
    files.open_stored_file(&server, &file_id, &action).await.map_err(RpcError::from)
}

/// `getLibraryFolders`: this computer's snapshot, or the server's (`null` when it has no such capability).
async fn get_library_folders(shared: Arc<Storage>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(&params).map_err(plain)?;
    if server == inputs::LOCAL_SERVER_ID {
        return Ok(shared.library.snapshot()?.to_value());
    }
    let servers = services.servers();
    if !servers.supports_capability(&server, CAPABILITY).await {
        return Ok(Value::Null);
    }
    let snapshot = servers.request_decoded(&server, READ_ROUTE, RemoteRequestInit::post(json!({})), decode).await?;
    Ok(snapshot)
}

/// `changeLibraryFolders`: the action is parsed first, then run here or on the server.
async fn change_library_folders(shared: Arc<Storage>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let (server, action) = inputs::agent_request(&params, parse_action).map_err(plain)?;
    if server == inputs::LOCAL_SERVER_ID {
        return Ok(shared.library.change(&action).await?.to_value());
    }
    let servers = services.servers();
    if !servers.supports_capability(&server, CAPABILITY).await {
        return Err(plain(UNSUPPORTED.to_owned()));
    }
    let snapshot = servers.request_decoded(&server, ACTIONS_ROUTE, RemoteRequestInit::post(action_value(&action)), decode).await?;
    Ok(snapshot)
}

/// `decodeLibraryFoldersSnapshot`, as the value the renderer reads.
fn decode(value: &Value) -> Result<Value, String> {
    decode_snapshot(value).map(|snapshot: Snapshot| snapshot.to_value())
}

/// The parsed action as the remote server reads it (the body of the request).
fn action_value(action: &Action) -> Value {
    let folder = |folder: &Folder| {
        let mut value = json!({ "id": folder.id, "agentId": folder.agent_id, "name": folder.name });
        if let Some(parent) = &folder.parent_id {
            value["parentId"] = json!(parent);
        }
        value
    };
    match action {
        Action::Create { id, agent_id, name, parent_id, file_ids } => {
            let mut value = json!({ "type": "create", "id": id, "agentId": agent_id, "name": name });
            if let Some(parent) = parent_id {
                value["parentId"] = json!(parent);
            }
            if let Some(files) = file_ids {
                value["fileIds"] = json!(files);
            }
            value
        }
        Action::Rename { folder_id, name } => json!({ "type": "rename", "folderId": folder_id, "name": name }),
        Action::Delete { folder_id } => json!({ "type": "delete", "folderId": folder_id }),
        Action::Move { folder_id, parent_id, before_folder_id } => {
            json!({ "type": "move", "folderId": folder_id, "parentId": parent_id, "beforeFolderId": before_folder_id })
        }
        Action::Place { file_ids, folder_id } => json!({ "type": "place", "fileIds": file_ids, "folderId": folder_id }),
        Action::Restore { folders, placement } => json!({
            "type": "restore",
            "folders": folders.iter().map(|(index, entry)| json!({ "index": index, "folder": folder(entry) })).collect::<Vec<_>>(),
            "placement": placement,
        }),
    }
}

pub(super) fn register(registry: &mut Registry, context: &Context) {
    let files = attachments(context);
    registry.register("storage:open-file", move |call: Call| open_file(Arc::clone(&files), call.params));
    let (shared, services) = (storage(context), context.services.clone());
    registry.register("storage:get-library-folders", {
        let (shared, services) = (Arc::clone(&shared), services.clone());
        move |call: Call| get_library_folders(Arc::clone(&shared), services.clone(), call.params)
    });
    registry.register("storage:change-library-folders", move |call: Call| {
        change_library_folders(Arc::clone(&shared), services.clone(), call.params)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use base64::Engine;
    use codebot_app_services::{AgentService, RemoteServers, ServiceError, ShellEffects};
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../../tests/fixtures/storage-open-library.json")).unwrap()
    }

    /// The recorded TS run: `crates/core/tests/ts/record-storage-open-library.ts`.
    struct Shell {
        downloads: PathBuf,
        save: Mutex<Option<PathBuf>>,
        calls: Mutex<Vec<Value>>,
    }

    #[async_trait]
    impl ShellEffects for Shell {
        async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
            self.calls.lock().unwrap().push(json!(["save", options]));
            Ok(match &*self.save.lock().unwrap() {
                Some(path) => json!({ "canceled": false, "filePath": path }),
                None => json!({ "canceled": true }),
            })
        }
        async fn open_path(&self, path: &Path) -> Result<String, ServiceError> {
            self.calls.lock().unwrap().push(json!(["openPath", path]));
            Ok(String::new())
        }
        async fn show_item_in_folder(&self, path: &Path) -> Result<(), ServiceError> {
            self.calls.lock().unwrap().push(json!(["reveal", path]));
            Ok(())
        }
        fn downloads_folder(&self) -> Option<PathBuf> {
            Some(self.downloads.clone())
        }
    }

    /// The mailbox: `path` is what `resolveAttachment` finds (nothing when `None`).
    struct Mailbox(Mutex<Option<(String, PathBuf)>>);

    #[async_trait]
    impl AgentService for Mailbox {
        async fn resolve_attachment(&self, _: &str) -> Result<Option<Value>, ServiceError> {
            Ok(self.0.lock().unwrap().as_ref().map(|(name, path)| json!({ "name": name, "path": path })))
        }
    }

    struct Remote(Mutex<(String, String)>);

    #[async_trait]
    impl RemoteServers for Remote {
        async fn download_attachment(&self, _: &str, _: &str, _: Value) -> Result<Value, ServiceError> {
            let (name, text) = self.0.lock().unwrap().clone();
            let bytes = base64::engine::general_purpose::STANDARD.encode(text);
            Ok(json!({ "name": name, "mimeType": "application/octet-stream", "bytes": bytes }))
        }
    }

    fn listing(folder: &Path) -> Value {
        let mut files: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        files.sort();
        Value::Object(files.into_iter().map(|name| (name.clone(), json!(std::fs::read_to_string(folder.join(&name)).unwrap()))).collect())
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[tokio::test]
    async fn open_file_matches_ts() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let downloads = root.join("Downloads");
        std::fs::create_dir(&downloads).unwrap();
        let source = root.join("a.txt");
        std::fs::write(&source, "hello").unwrap();
        let shell = Arc::new(Shell { downloads: downloads.clone(), save: Mutex::new(None), calls: Mutex::new(Vec::new()) });
        let mailbox = Arc::new(Mailbox(Mutex::new(None)));
        let remote = Arc::new(Remote(Mutex::new((String::new(), String::new()))));
        let services = AppServices::default();
        services.install_shell(shell.clone());
        services.install_agents(mailbox.clone());
        services.install_servers(remote.clone());
        let files = AttachmentChannels::new(services, Arc::new(Default::default())).with_user_data(root.join("data"));
        let page = root.join("page.html");
        let binary = root.join("x.bin");
        let local = |name: &str, path: Option<&PathBuf>| *mailbox.0.lock().unwrap() = path.map(|path| (name.to_owned(), path.clone()));
        let chosen = root.join("chosen.txt");
        let remote_chosen = root.join("remote-chosen.txt");

        let recorded = fixture()["open"].as_array().unwrap().clone();
        assert_eq!(recorded.len(), 18);
        for step in recorded {
            let label = step["label"].as_str().unwrap();
            let (server, action) = (if label.starts_with("remote") { "s1" } else { "local" }, label);
            let (name, path, action): (&str, Option<&PathBuf>, &str) = match action {
                "save" | "save again" | "save third" => ("a.txt", Some(&source), "save"),
                "save no extension" | "save no extension again" => ("notes", Some(&source), "save"),
                "save unsafe name" => ("../we<ird>:name?.txt.  ", Some(&source), "save"),
                "save empty name" => ("", Some(&source), "save"),
                "save unknown attachment" => ("x", None, "save"),
                "open text" => ("a.txt", Some(&source), "open"),
                "open html" => ("page.html", Some(&page), "open"),
                "open unknown type" => ("x.bin", Some(&binary), "open"),
                "reveal" => ("a.txt", Some(&source), "reveal"),
                "download canceled" | "download chosen" => ("a.txt", Some(&source), "download"),
                "remote save" => ("r.txt", None, "save"),
                "remote save again" => ("r.txt", None, "save"),
                "remote save empty name" => ("", None, "save"),
                "remote download" => ("r.txt", None, "download"),
                other => panic!("{other}"),
            };
            local(name, path);
            if server == "s1" {
                let text = if label == "remote save again" { "again" } else { "remote" };
                *remote.0.lock().unwrap() = (name.to_owned(), text.to_owned());
            }
            if label == "download chosen" {
                *shell.save.lock().unwrap() = Some(chosen.clone());
            }
            if label == "remote download" {
                *shell.save.lock().unwrap() = Some(remote_chosen.clone());
            }
            shell.calls.lock().unwrap().clear();
            let params = json!({ "serverId": server, "payload": { "fileId": if server == "s1" { "att2" } else { "att1" }, "action": action } });
            let (_, (id, action)) = inputs::agent_request(&params, parse_open_file).unwrap();
            let result = files.open_stored_file(server, &id, &action).await;
            let mut got = match result {
                Ok(_) => json!({ "label": label, "ok": null }),
                Err(error) => json!({ "label": label, "error": error.message }),
            };
            got["downloads"] = listing(&downloads);
            got["calls"] = Value::Array(shell.calls.lock().unwrap().clone());
            let got = serde_json::from_str::<Value>(&got.to_string().replace(root.to_str().unwrap(), "<root>").replace("\"Attachment\"", "\"dialog.filter.attachment\"")).unwrap();
            assert_eq!(got, step, "{label}");
        }
        assert_eq!(std::fs::read_to_string(&chosen).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(&remote_chosen).unwrap(), "remote");
    }

    #[test]
    fn library_actions_and_snapshots_match_ts() {
        let library = &fixture()["library"];
        for case in library["actions"].as_array().unwrap() {
            let got = match parse_action(&case["input"]) {
                Ok(action) => json!({ "input": case["input"], "ok": action_value(&action) }),
                Err(error) => json!({ "input": case["input"], "error": error }),
            };
            assert_eq!(&got, case);
        }
        for case in library["snapshots"].as_array().unwrap() {
            let got = match decode(&case["input"]) {
                Ok(snapshot) => json!({ "input": case["input"], "ok": snapshot }),
                Err(error) => json!({ "input": case["input"], "error": error }),
            };
            assert_eq!(&got, case);
        }
    }

    #[test]
    fn an_action_is_sent_to_a_server_as_parsed() {
        for action in [
            json!({ "type": "create", "id": "f", "agentId": "a", "name": "Docs", "parentId": "p", "fileIds": ["x"] }),
            json!({ "type": "move", "folderId": "f", "parentId": null, "beforeFolderId": "g" }),
        ] {
            assert_eq!(action_value(&parse_action(&action).unwrap()), action);
        }
    }
}
