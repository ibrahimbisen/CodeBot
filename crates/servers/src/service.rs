//! The manager as the shared `codebot_app_services::RemoteServers` of the other channel groups.
//!
//! The attachment and transfer helpers are those of [`crate::files`]. A downloaded attachment is the value
//! `{ bytes: <base64>, name, mimeType }`; a stopped download fails with [`crate::files::ATTACHMENT_DOWNLOAD_STOPPED`]
//! and the reference `error/AttachmentDownloadStopped`.
use crate::decode;
use crate::error::Failure;
use crate::http::{self, Decoder};
use crate::manager::{RemoteServerManager, RequestInit};
use crate::urls;
use async_trait::async_trait;
use codebot_app_services::{RemoteDesktopFailure, RemoteRequestInit, RemoteServers, ServiceError};
use serde_json::{Value, json};
use std::sync::Arc;

/// `REMOTE_DESKTOP_SESSION_HTTP_TIMEOUT_MS`.
const REMOTE_DESKTOP_SESSION_HTTP_TIMEOUT_MS: u64 = 60_000;

/// A failure as the other groups see it: its message and reference.
pub fn service_error(failure: Failure) -> ServiceError {
    match failure.reference() {
        Some(reference) => ServiceError::with_reference(failure.message(), reference),
        None => ServiceError::new(failure.message()),
    }
}

/// Why the host gives no remote desktop session. Its own "no" is a 403 without a code (`team_api_error` over WebRTC):
/// the person at that computer declined, or the role of this member may not control it. Only the text tells which.
fn remote_desktop_refusal(failure: &Failure) -> Option<String> {
    let Failure::Request { status, code, message, .. } = failure else { return None };
    if *status != 403 || code.as_deref().is_some_and(|code| code != "team_api_error") {
        return code.clone();
    }
    let declined = *message == crate::texts::text("error.remote.controlDeclined");
    Some(if declined { "control_declined" } else { "control_not_allowed" }.to_string())
}

fn init(init: RemoteRequestInit) -> RequestInit {
    RequestInit { method: init.method, body: init.body, timeout_ms: init.timeout_ms }
}

/// The caller's decoder as a decoder of the client: its refusal is `decodeOrProtocolError`'s protocol error.
fn caller_decoder(decode: codebot_app_services::servers::Decoder) -> Decoder {
    Arc::new(move |value: Value| decode(&value))
}

/// A `RemotePicture` as the shell's schemes get it: `{ bytes: <base64>, mimeType }`.
pub fn picture_value(picture: &crate::pictures::Picture) -> Value {
    use base64::Engine;
    json!({
        "bytes": base64::engine::general_purpose::STANDARD.encode(&picture.bytes),
        "mimeType": picture.mime_type,
    })
}

#[async_trait]
impl RemoteServers for RemoteServerManager {
    async fn list(&self) -> Vec<Value> {
        RemoteServerManager::list(self)
    }

    async fn active_server_id(&self) -> String {
        RemoteServerManager::active_server_id(self)
    }

    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        RemoteServerManager::supports_capability(self, server_id, capability)
    }

    async fn request(&self, server_id: &str, path: &str, request: RemoteRequestInit) -> Result<Value, ServiceError> {
        RemoteServerManager::request(self, server_id, path, &http::keep(), init(request)).await.map_err(service_error)
    }

    async fn request_decoded(
        &self,
        server_id: &str,
        path: &str,
        request: RemoteRequestInit,
        decode: codebot_app_services::servers::Decoder,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::request(self, server_id, path, &caller_decoder(decode), init(request))
            .await
            .map_err(service_error)
    }

    async fn refresh_identity(&self, server_id: &str) -> Result<Value, ServiceError> {
        RemoteServerManager::refresh_identity(self, server_id).await.map_err(service_error)
    }

    async fn apply_appearance(&self, server_id: &str, appearance: Value) -> Result<Value, ServiceError> {
        RemoteServerManager::apply_appearance(self, server_id, appearance).await.map_err(service_error)
    }

    async fn request_directory_refresh(&self) {
        RemoteServerManager::request_directory_refresh(self);
    }

    async fn refresh_runtime_snapshots(&self) {
        RemoteServerManager::refresh_runtime_snapshots(self).await;
    }

    async fn notification_levels(&self, server_id: &str) -> Result<Value, ServiceError> {
        RemoteServerManager::notification_levels(self, server_id).await.map_err(service_error)
    }

    async fn read_agent_conversation_page(
        &self,
        agent_id: &str,
        anchor: Value,
        limit: u32,
        server_id: &str,
    ) -> Result<Value, ServiceError> {
        let path = format!(
            "/v1/agents/{}/conversation-page{}",
            urls::encode_uri_component(agent_id),
            urls::page_query(&anchor, i64::from(limit))
        );
        RemoteServerManager::request(self, server_id, &path, &http::keep(), RequestInit::default())
            .await
            .map_err(service_error)
    }

    async fn set_agent_notification_level(
        &self,
        server_id: &str,
        agent_id: &str,
        level: Option<&str>,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::set_agent_notification_level(self, server_id, agent_id, level).await.map_err(service_error)
    }

    async fn mute_agent_until(&self, server_id: &str, agent_id: &str, until: u64) -> Result<Value, ServiceError> {
        RemoteServerManager::mute_agent_until(self, server_id, agent_id, until).await.map_err(service_error)
    }

    async fn forget_cached_attachments(&self, server_id: &str) {
        RemoteServerManager::forget_cached_attachments(self, server_id);
    }

    async fn download_attachment(&self, attachment_id: &str, server_id: &str, options: Value) -> Result<Value, ServiceError> {
        let preview = options.get("preview").and_then(Value::as_bool).unwrap_or(false);
        let size = options.get("size").and_then(Value::as_f64).filter(|size| *size >= 0.0).map(|size| size as u64);
        let queued = options.get("queued").and_then(Value::as_bool).unwrap_or(preview);
        RemoteServerManager::download_attachment(self, attachment_id, server_id, preview, size, queued)
            .await
            .map(|attachment| crate::files::attachment_value(&attachment))
            .map_err(service_error)
    }

    async fn download_attachment_preview(&self, attachment_id: &str, server_id: &str) -> Result<Value, ServiceError> {
        RemoteServerManager::download_attachment_preview(self, attachment_id, server_id)
            .await
            .map(|attachment| crate::files::attachment_value(&attachment))
            .map_err(service_error)
    }

    /// The file transfers of the WebRTC transport (as Electron reports them).
    async fn has_active_transfers(&self) -> bool {
        self.0.webrtc.has_active_transfers()
    }

    async fn download_agent_avatar(
        &self,
        agent_id: &str,
        server_id: &str,
        version: Option<&str>,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::download_agent_avatar(self, agent_id, server_id, version)
            .await
            .map(|picture| picture_value(&picture))
            .map_err(service_error)
    }

    async fn download_channel_image(
        &self,
        channel_id: &str,
        server_id: &str,
        version: Option<&str>,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::download_channel_image(self, channel_id, server_id, version.unwrap_or_default())
            .await
            .map(|picture| picture_value(&picture))
            .map_err(service_error)
    }

    fn hide_servers(&self, server_ids: Vec<String>) {
        self.set_unlisted_servers(server_ids);
    }

    async fn sync_remote_hosts(&self) -> Result<(), ServiceError> {
        RemoteServerManager::sync_remote_hosts(self).await.map_err(service_error)
    }

    async fn forget_saved_pictures(&self) {
        RemoteServerManager::forget_saved_pictures(self).await;
    }

    async fn disconnect_remote_sessions(&self) {
        RemoteServerManager::disconnect_remote_sessions(self).await;
    }

    async fn download_server_logo(&self, server_id: &str, version: &str) -> Result<Value, ServiceError> {
        RemoteServerManager::download_server_logo(self, server_id, version)
            .await
            .map(|picture| picture_value(&picture))
            .map_err(service_error)
    }

    async fn stop_attachment_download(&self, attachment_id: &str, server_id: &str) {
        RemoteServerManager::stop_attachment_download(self, attachment_id, server_id);
    }

    async fn upload_attachment(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        server_id: &str,
        request_id: Option<&str>,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::upload_attachment(self, name, mime_type, bytes, server_id, request_id).await.map_err(service_error)
    }

    async fn set_picture(
        &self,
        server_id: &str,
        route: &str,
        params: &[(&str, &str)],
        image: Option<(String, Vec<u8>)>,
    ) -> Result<Value, ServiceError> {
        RemoteServerManager::set_picture(self, server_id, route, params, image).await.map_err(service_error)
    }

    async fn download_shared_file(
        &self,
        shared_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
    ) -> Result<(Vec<u8>, String), ServiceError> {
        RemoteServerManager::download_shared_file(self, shared_path, server_id, max_bytes).await.map_err(service_error)
    }

    async fn download_workspace_file(
        &self,
        agent_id: &str,
        workspace_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
        exact_path: bool,
    ) -> Result<(Vec<u8>, String), ServiceError> {
        RemoteServerManager::download_workspace_file(self, agent_id, workspace_path, server_id, max_bytes, exact_path)
            .await
            .map_err(service_error)
    }

    async fn stage_agent_import(&self, server_id: &str, bytes: Vec<u8>) -> Result<Value, ServiceError> {
        RemoteServerManager::stage_agent_import(self, server_id, bytes).await.map_err(service_error)
    }

    async fn stage_agent_import_in_parts(&self, server_id: &str, path: &str, size: u64) -> Result<Value, ServiceError> {
        RemoteServerManager::stage_agent_import_in_parts(self, server_id, path, size).await.map_err(service_error)
    }

    async fn exchange_bytes(
        &self,
        server_id: &str,
        path: &str,
        content_type: &'static str,
        body: Vec<u8>,
        timeout_ms: u64,
    ) -> Result<Vec<u8>, ServiceError> {
        RemoteServerManager::exchange_bytes(self, server_id, path, content_type, body, timeout_ms).await.map_err(service_error)
    }

    async fn stage_instance_transfer(&self, server_id: &str, bytes: Vec<u8>) -> Result<Value, ServiceError> {
        RemoteServerManager::stage_instance_transfer(self, server_id, bytes).await.map_err(service_error)
    }

    async fn download_instance_transfer(&self, server_id: &str, input: Value) -> Result<Vec<u8>, ServiceError> {
        RemoteServerManager::download_instance_transfer(self, server_id, &input).await.map_err(service_error)
    }

    async fn read_instance_transfer_part(
        &self,
        server_id: &str,
        export_id: &str,
        index: u32,
    ) -> Result<Vec<u8>, ServiceError> {
        RemoteServerManager::read_instance_transfer_part(self, server_id, export_id, index).await.map_err(service_error)
    }

    /// The progress callback is not called: over HTTP Electron has no upload progress either.
    async fn send_instance_transfer_part(
        &self,
        server_id: &str,
        part: Value,
        bytes: Vec<u8>,
        _on_progress: Option<Box<dyn Fn(u64) + Send + Sync>>,
    ) -> Result<(), ServiceError> {
        RemoteServerManager::send_instance_transfer_part(self, server_id, &part, bytes).await.map_err(service_error)
    }

    async fn create_remote_desktop_session(&self, server_id: &str) -> Result<Value, RemoteDesktopFailure> {
        let failed = |failure: Failure| {
            let request_code = remote_desktop_refusal(&failure);
            RemoteDesktopFailure { error: service_error(failure), request_code }
        };
        let server = self.find(server_id).ok_or_else(|| failed(Failure::text("error.remote.serverNotFound")))?;
        let mut request = RequestInit::post(json!({}));
        if !server.is_webrtc() {
            request.timeout_ms = Some(REMOTE_DESKTOP_SESSION_HTTP_TIMEOUT_MS);
        }
        let mut session = RemoteServerManager::request(
            self,
            server_id,
            "/v1/remote-screen/sessions",
            &decode::decoder(decode::remote_desktop_session),
            request,
        )
        .await
        .map_err(failed)?;
        if !server.is_webrtc() {
            return Ok(session);
        }
        let session_id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let viewer_path = format!("/v1/remote-screen/sessions/{}/viewer", urls::encode_uri_component(&session_id));
        let viewer_url = self.0.viewer_proxy.viewer_url(server_id, &viewer_path).await.map_err(failed)?;
        if let Some(record) = session.as_object_mut() {
            record.insert("viewerUrl".into(), Value::String(viewer_url));
        }
        Ok(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(status: u16, code: Option<&str>, message: &str) -> Option<String> {
        let failure = Failure::Request { status, message: message.into(), code: code.map(str::to_string), reference: None };
        remote_desktop_refusal(&failure)
    }

    #[test]
    fn the_no_of_the_other_computer_is_told_from_a_failure() {
        for code in [None, Some("team_api_error")] {
            let declined = refused(403, code, &crate::texts::text("error.remote.controlDeclined"));
            assert_eq!(declined.as_deref(), Some("control_declined"));
            let role = refused(403, code, "The owner of this computer does not let your role control it.");
            assert_eq!(role.as_deref(), Some("control_not_allowed"));
            assert_eq!(refused(500, code, "Request failed.").as_deref(), code, "the viewer tries this again");
        }
        let full = refused(429, Some("session_capacity_reached"), "Four remote screens are already open on this computer.");
        assert_eq!(full.as_deref(), Some("session_capacity_reached"));
        assert_eq!(remote_desktop_refusal(&Failure::Timeout), None);
    }
}
