//! The channels of `instanceTransfer` (`src/main/ipc/instance-transfer-handlers.ts`) for this computer. The save
//! path of an export comes only from the save dialog of the shell (`dialog.showSaveDialog`; in the shell's test mode
//! the harness test path), never from the call. Other servers are not routed here: the shell sends only the local
//! server's calls to these channels, and `copy` of another server answers as a server without the capability.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_app_catalog::agent_text::text;
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_catalog::js::IDENTIFIER_LIMIT;
use codebot_app_catalog::scope;
use codebot_app_services::servers::LOCAL_SERVER_ID;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};

use crate::inputs::{parse_apply_input, parse_copy_input, parse_export_input, parse_token};
use crate::service::{InstanceTransfer, LOCAL_OWNER, archive_limits, service_error};

pub const METHODS: [&str; 7] = [
    "instance-transfer:summary",
    "instance-transfer:export",
    "instance-transfer:show-export",
    "instance-transfer:choose",
    "instance-transfer:apply",
    "instance-transfer:discard",
    "instance-transfer:copy",
];

/// The service with the state of the handlers (`lastExport`).
pub struct InstanceTransferChannels {
    pub(crate) service: Arc<InstanceTransfer>,
    last_export: Mutex<Option<PathBuf>>,
    pub(crate) running_copies: crate::remote::RunningCopies,
}

fn invalid(error: String) -> ChannelError {
    ChannelError::plain(error)
}

impl InstanceTransferChannels {
    pub fn new(service: Arc<InstanceTransfer>) -> Self {
        Self { service, last_export: Mutex::new(None), running_copies: Default::default() }
    }

    /// The transfer itself, for the host of the other computers.
    pub fn service(&self) -> &Arc<InstanceTransfer> {
        &self.service
    }

    pub(crate) fn services(&self) -> &codebot_app_services::AppServices {
        self.service.services()
    }

    fn filters() -> Value {
        json!([{ "name": text("dialog.filter.transfer"), "extensions": ["zip"] }])
    }

    /// `chooseDestination()`: the path of the save dialog, none when canceled.
    pub(crate) async fn choose_destination(&self) -> Outcome<Option<PathBuf>> {
        let shell = self.services().shell();
        let date = codebot_app_catalog::js::iso_string(codebot_app_catalog::js::now_ms()).unwrap_or_default();
        let name = format!("codebot-transfer-{}.zip", date.get(..10).unwrap_or_default());
        let mut options = json!({ "title": text("dialog.saveTransfer"), "filters": Self::filters(), "showsTagField": false });
        options["defaultPath"] = match shell.downloads_folder() {
            Some(folder) => json!(folder.join(&name).to_string_lossy()),
            None => json!(name),
        };
        let answer = shell.show_save_dialog(options).await.map_err(service_error)?;
        Ok(chosen(&answer, "filePath"))
    }

    /// `chooseFile()`: the path of the open dialog, none when canceled.
    pub(crate) async fn choose_file(&self) -> Outcome<Option<PathBuf>> {
        let options = json!({ "title": text("dialog.chooseTransfer"), "properties": ["openFile"], "filters": Self::filters() });
        let answer = self.services().shell().show_open_dialog(options).await.map_err(service_error)?;
        let first = answer.get("filePaths").and_then(|paths| paths.get(0)).cloned().unwrap_or(Value::Null);
        Ok(chosen(&json!({ "canceled": answer["canceled"], "filePath": first }), "filePath"))
    }

    pub(crate) fn remember_export(&self, path: &Path) {
        *self.last_export.lock().unwrap_or_else(PoisonError::into_inner) = Some(path.to_owned());
    }

    async fn export_local(&self, input: &Value) -> Outcome<Value> {
        // `prepareExport` runs before the dialog, so a refused export never asks for a place.
        let prepared = self.service.prepare_export(input, &archive_limits()).await?;
        let Some(path) = self.choose_destination().await? else {
            return Ok(json!({ "saved": false, "fileName": null, "warnings": [] }));
        };
        let result = prepared.write(&path).await?;
        *self.last_export.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
        Ok(result)
    }

    pub async fn call(&self, method: &str, params: Value) -> Outcome<Value> {
        if method == "instance-transfer:show-export" {
            let last = self.last_export.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(path) = last {
                self.services().shell().show_item_in_folder(&path).await.map_err(service_error)?;
            }
            return Ok(Value::Null);
        }
        if method == "instance-transfer:copy" {
            return self.copy(&params).await;
        }
        let (server_id, payload) = scope::parse(&params)?;
        let payload = payload.cloned().unwrap_or(Value::Null);
        if server_id != LOCAL_SERVER_ID {
            return self.call_remote(method, server_id, &payload).await;
        }
        match method {
            "instance-transfer:summary" => self.service.summary().await,
            "instance-transfer:export" => self.export_local(&parse_export_input(&payload).map_err(invalid)?).await,
            "instance-transfer:choose" => match self.choose_file().await? {
                Some(path) => self.service.stage(&path, LOCAL_OWNER, false, archive_limits()).await,
                None => Ok(Value::Null),
            },
            "instance-transfer:apply" => {
                let input = parse_apply_input(&payload).map_err(invalid)?;
                self.service.apply(&input, LOCAL_OWNER, None).await
            }
            "instance-transfer:discard" => {
                self.service.discard(&parse_token(&payload).map_err(invalid)?, LOCAL_OWNER);
                Ok(Value::Null)
            }
            _ => Err(ChannelError::plain(format!("Unknown instance transfer channel {method}."))),
        }
    }

    /// The calls for a joined server: each one needs the server's `instance-transfer-v1` capability.
    async fn call_remote(&self, method: &str, server_id: &str, payload: &Value) -> Outcome<Value> {
        match method {
            "instance-transfer:summary" => self.summary_remote(server_id).await,
            "instance-transfer:export" => self.export_remote(&parse_export_input(payload).map_err(invalid)?, server_id).await,
            "instance-transfer:choose" => self.stage_remote(server_id).await,
            "instance-transfer:apply" => {
                let input = parse_apply_input(payload).map_err(invalid)?;
                let zone = codebot_app_catalog::import::service::system_timezone();
                self.apply_remote(&input, server_id, &zone).await
            }
            "instance-transfer:discard" => self.discard_remote(server_id, &parse_token(payload).map_err(invalid)?).await,
            _ => Err(ChannelError::plain(format!("Unknown instance transfer channel {method}."))),
        }
    }

    /// `copy`: agents from one server to another (this computer is the server `local`).
    async fn copy(&self, params: &Value) -> Outcome<Value> {
        let (server_id, payload) = scope::parse(params)?;
        let input = parse_copy_input(payload.unwrap_or(&Value::Null)).map_err(invalid)?;
        let from = input["fromServerId"].as_str().unwrap_or_default().to_owned();
        self.copy_agents(&from, &input["agentIds"], server_id).await
    }
}

fn chosen(answer: &Value, key: &str) -> Option<PathBuf> {
    let path = answer.get(key).and_then(Value::as_str).filter(|path| !path.is_empty())?;
    (answer.get("canceled").and_then(Value::as_bool) != Some(true)).then(|| Path::new(path).to_owned())
}

pub fn register(registry: &mut Registry, channels: &Arc<InstanceTransferChannels>) {
    let _ = IDENTIFIER_LIMIT;
    for method in METHODS {
        let channels = Arc::clone(channels);
        registry.register(method, move |request| {
            let channels = Arc::clone(&channels);
            async move { channels.call(&request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}
