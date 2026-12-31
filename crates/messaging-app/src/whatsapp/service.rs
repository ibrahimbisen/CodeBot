//! The WhatsApp part of `MessagingService` (src/backend/messaging/messaging-service.ts): `whatsappOverview`,
//! `whatsappLinkState`, `startWhatsAppLink`, `cancelWhatsAppLink`, the number's senders, requests and settings
//! (`WhatsAppConnect` behind `#requireWhatsApp`), `disconnectWhatsAppNumber`, and the connect hooks
//! `#prepareWhatsApp` and `#finishWhatsApp`.
use async_trait::async_trait;
use codebot_messaging::store::ConnectionChanges;
use codebot_messaging::types::Platform;
use codebot_whatsapp::app::connect::{ConnectError, StartLinkInput, WhatsAppConnectPorts, WhatsAppLinkState, WhatsAppSender};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Weak};

use super::WhatsAppPart;
use crate::app::MessagingApp;
use crate::credentials::CredentialState;
use crate::error::{AppError, AppResult};
use crate::texts;

/// `#requireWhatsApp`.
fn require(app: &MessagingApp) -> AppResult<&Arc<WhatsAppPart>> {
    app.whatsapp().ok_or_else(|| AppError::new(texts::WHATSAPP_UNSUPPORTED))
}

/// `toMessagingOperationFailed` of a `WhatsAppConnectFailed`: its cause, a plain `Error`.
fn failed(error: ConnectError) -> AppError {
    AppError::new(error.0)
}

fn to_value<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// `whatsappOverview`: the numbers with credentials, and their accounts.
pub(crate) fn overview(app: &MessagingApp) -> Value {
    let mut overview = app.overview(Platform::Whatsapp);
    let accounts = app.whatsapp().map(|part| part.accounts()).unwrap_or_default();
    overview["accounts"] = Value::Array(accounts);
    overview
}

/// `whatsappLinkState`.
pub(crate) fn link_state(app: &MessagingApp) -> Value {
    let state = app.whatsapp().map_or_else(WhatsAppLinkState::idle, |part| part.connect.link_state());
    to_value(&state)
}

/// `startWhatsAppLink`.
pub(crate) async fn start_link(app: &MessagingApp, input: StartLinkInput) -> AppResult<Value> {
    let part = require(app)?;
    Ok(to_value(&part.connect.start_link(input).await))
}

/// `cancelWhatsAppLink`.
pub(crate) async fn cancel_link(app: &MessagingApp) {
    if let Some(part) = app.whatsapp() {
        part.connect.cancel_link().await;
    }
}

/// `listWhatsAppGroups`: `{ groups }`.
pub(crate) async fn groups(app: &MessagingApp, workspace_id: &str) -> AppResult<Value> {
    let groups = require(app)?.connect.groups(workspace_id).await.map_err(failed)?;
    Ok(json!({ "groups": groups }))
}

/// `addWhatsAppSender`.
pub(crate) async fn add_sender(app: &MessagingApp, workspace_id: &str, sender: WhatsAppSender) -> AppResult<()> {
    require(app)?.connect.add_sender(workspace_id, sender).await.map_err(failed)
}

/// `removeWhatsAppSender`.
pub(crate) fn remove_sender(app: &MessagingApp, workspace_id: &str, sender_id: &str) -> AppResult<()> {
    require(app)?.connect.remove_sender(workspace_id, sender_id).map_err(failed)
}

/// `setWhatsAppSenderReadOnly`.
pub(crate) fn set_sender_read_only(app: &MessagingApp, workspace_id: &str, sender_id: &str, on: bool) -> AppResult<()> {
    require(app)?.connect.set_sender_read_only(workspace_id, sender_id, on).map_err(failed)
}

/// `answerWhatsAppRequest`.
pub(crate) async fn answer_request(app: &MessagingApp, workspace_id: &str, code: &str, approve: bool) -> AppResult<()> {
    require(app)?.connect.answer_request(workspace_id, code, approve).await.map_err(failed)
}

/// `setWhatsAppOwnNumber`.
pub(crate) async fn set_own_number(app: &MessagingApp, workspace_id: &str, on: bool) -> AppResult<()> {
    require(app)?.connect.set_own_number(workspace_id, on).await.map_err(failed)
}

/// `setWhatsAppWorkingMessage`.
pub(crate) async fn set_working_message(app: &MessagingApp, workspace_id: &str, on: bool) -> AppResult<()> {
    require(app)?.connect.set_working_message(workspace_id, on).await.map_err(failed)
}

/// `setWhatsAppStatusReactions`.
pub(crate) async fn set_status_reactions(app: &MessagingApp, workspace_id: &str, on: bool) -> AppResult<()> {
    require(app)?.connect.set_status_reactions(workspace_id, on).await.map_err(failed)
}

/// `disconnectWhatsAppNumber` (uninterruptible: it runs to its end in its own task even when the call is dropped).
/// The phone is logged out, the connection stops, its device store, history, files and credentials are deleted, the
/// number is off, its pairing requests end, and an orchestrator no other number shares is deleted.
pub(crate) async fn disconnect(app: &Arc<MessagingApp>, workspace_id: &str) -> AppResult<()> {
    let app = Arc::clone(app);
    let workspace_id = workspace_id.to_owned();
    match tokio::spawn(async move { disconnect_number(&app, &workspace_id).await }).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        // The runtime ends (the app quits).
        Err(_) => Err(AppError::not_ready()),
    }
}

async fn disconnect_number(app: &MessagingApp, workspace_id: &str) -> AppResult<()> {
    let part = require(app)?;
    let record = app.require_connection(Platform::Whatsapp, workspace_id)?;
    let orphan = app.orphaned_orchestrator(&record).await?;
    let store_id = app
        .credentials()
        .get(&record.connection_id)
        .and_then(|values| values.get("storeId").cloned())
        .filter(|store_id| !store_id.is_empty());
    let handle = store_id.as_deref().and_then(|store_id| part.runtime.get(store_id));
    if let Some(handle) = handle {
        handle.session.logout().await;
    }
    app.stop_connection(&record.connection_id).await;
    if let Some(store_id) = &store_id {
        part.runtime.delete(store_id);
    }
    app.history().forget(&record.connection_id);
    part.runtime
        .delete_files(&record.connection_id)
        .map_err(|error| AppError::io(&error, "rm", &part.runtime.files_path(&record.connection_id)))?;
    app.credentials().clear(&record.connection_id).await?;
    app.store().update_connection(
        &record.connection_id,
        ConnectionChanges { enabled: Some(false), last_error_code: Some(None), ..ConnectionChanges::default() },
    );
    part.connect.forget(workspace_id);
    if let Some(orphan) = orphan {
        app.delete_orchestrator(&orphan).await;
    }
    Ok(())
}

/// What `WhatsAppConnect` needs of the service: the credential file and the hooks `#prepareWhatsApp` and
/// `#finishWhatsApp`.
pub(crate) struct ConnectPorts {
    pub app: Weak<MessagingApp>,
}

impl ConnectPorts {
    fn app(&self) -> Result<Arc<MessagingApp>, String> {
        self.app.upgrade().ok_or_else(|| texts::NOT_READY.to_owned())
    }
}

#[async_trait]
impl WhatsAppConnectPorts for ConnectPorts {
    fn credentials(&self, connection_id: &str) -> Option<HashMap<String, String>> {
        self.app.upgrade()?.credentials().get(connection_id)
    }

    fn has_credentials(&self, connection_id: &str) -> bool {
        self.app.upgrade().is_some_and(|app| app.credentials().status(connection_id) != CredentialState::Missing)
    }

    async fn set_credentials(&self, connection_id: &str, values: HashMap<String, String>) -> Result<(), String> {
        self.app()?.credentials().set(connection_id, values).await.map_err(|error| error.message)
    }

    /// `#prepareWhatsApp`: the connection of the number (made when new); a running connection stops.
    async fn prepare(&self, workspace_id: &str, workspace_name: &str) -> Result<String, String> {
        let app = self.app()?;
        let record = app
            .store()
            .ensure_connection(Platform::Whatsapp, workspace_id, workspace_name)
            .map_err(|error| error.to_string())?;
        app.stop_connection(&record.connection_id).await;
        Ok(record.connection_id)
    }

    /// `#finishWhatsApp`: the credentials are saved; the number is on, keeps or shares an orchestrator, and starts.
    async fn finish(&self, connection_id: &str, values: HashMap<String, String>) -> Result<(), String> {
        let app = self.app()?;
        let record = app
            .store()
            .try_connection(connection_id)
            .map_err(|error| error.to_string())?
            .ok_or("The WhatsApp connection does not exist.")?;
        let orchestrator = app.orchestrator_for(&record).await.map_err(|error| error.message)?;
        app.credentials().set(connection_id, values).await.map_err(|error| error.message)?;
        let changes = ConnectionChanges {
            enabled: Some(true),
            last_error_code: Some(None),
            orchestrator_agent_id: Some(orchestrator),
            ..ConnectionChanges::default()
        };
        app.update_and_start(connection_id, changes).await;
        Ok(())
    }
}
