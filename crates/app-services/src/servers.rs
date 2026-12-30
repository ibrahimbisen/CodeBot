//! The remote servers (`RemoteServerManager` of `src/main/remote-server-manager.ts`) as the other channel groups use
//! them: every scoped call of a group to another server goes through [`RemoteServers::request`].
//!
//! Owner: SRV1 (`servers`, `remoteDesktop`, `hostBorrow`; `crates/servers`). The `servers:*` channels are the owner's
//! own. The methods here are those that other groups call (their `*RemoteServers` interfaces and `Pick`s): `request`
//! and `supportsCapability` (almost every group), `list` and `activeServerId`, the attachment and transfer helpers
//! (REV-BD, AUTH `instanceTransfer`, CATALOG `agentImport`) and the browser computer sharing (PREFS `agentAdmin`).
//!
//! Not ready (the defaults, [`NoRemoteServers`]): no server is known. `list` is empty, the active server is `"local"`,
//! no capability is supported, and a call to a server fails with [`ServiceError::server_not_found`] (as
//! `RemoteServerStore.require` for a server that is not in the list).
use crate::ServiceError;
use crate::error::TEXT_AGENT_SETTINGS_UNSUPPORTED;
use async_trait::async_trait;
use serde_json::Value;

/// `LOCAL_SERVER_ID`: this computer.
pub const LOCAL_SERVER_ID: &str = "local";

/// `RemoteRequestInit` (`src/main/remote-server-client.ts`): `{ method?, body?, timeoutMs? }`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RemoteRequestInit {
    /// `GET` when `None`.
    pub method: Option<String>,
    pub body: Option<Value>,
    pub timeout_ms: Option<u64>,
}

impl RemoteRequestInit {
    pub fn post(body: Value) -> Self {
        Self { method: Some("POST".to_owned()), body: Some(body), timeout_ms: None }
    }
}

/// `error.remote.unsafeData`.
pub const TEXT_UNSAFE_DATA: &str = "The host returned data that this app could not safely use.";

/// The caller's decoder of [`RemoteServers::request_decoded`]: the decoded value, or the decoder's text. (A type alias,
/// so that `async_trait` keeps the reference's lifetime free: written in the method, `&Value` got the method's lifetime
/// and the default body did not compile, E0597.)
pub type Decoder = fn(&Value) -> Result<Value, String>;

fn not_found<T>() -> Result<T, ServiceError> {
    Err(ServiceError::server_not_found())
}

#[async_trait]
#[allow(unused_variables)]
pub trait RemoteServers: Send + Sync {
    /// `list(): ServerSummary[]`. No servers: empty.
    async fn list(&self) -> Vec<Value> {
        Vec::new()
    }

    /// `activeServerId: string`. No servers: `"local"`.
    async fn active_server_id(&self) -> String {
        LOCAL_SERVER_ID.to_owned()
    }

    /// `supportsCapability(serverId, capability: TeamCurrentCapability): boolean`. No servers: false.
    async fn supports_capability(&self, server_id: &str, capability: &str) -> bool {
        false
    }

    /// `request(serverId, path, decoder, init?)`: a team API call on the server; the answer is the JSON body (the
    /// caller decodes it, as the TS `decoder` does), with the same errors and connection reports as Electron.
    async fn request(&self, server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `request(serverId, path, decoder, init?)` with the caller's decoder (it gives the decoded value or the
    /// decoder's text). A refused answer fails as `decodeOrProtocolError` makes it fail:
    /// `RemoteProtocolError("protocol_error", error.remote.unsafeData)`, reference `code/protocol_error`. The default
    /// decodes the answer of [`RemoteServers::request`]; the owner overrides it to report the failure to the
    /// connection and to apply `addRemotePreviewUrls` after the decoder, as `RemoteServerClient.request` does.
    async fn request_decoded(
        &self,
        server_id: &str,
        path: &str,
        init: RemoteRequestInit,
        decode: Decoder,
    ) -> Result<Value, ServiceError> {
        let value = self.request(server_id, path, init).await?;
        decode(&value).map_err(|_| ServiceError::with_reference(TEXT_UNSAFE_DATA, "code/protocol_error"))
    }

    /// `refreshIdentity(serverId): ServerSummary`: the server's name, logo and appearance read again.
    async fn refresh_identity(&self, server_id: &str) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `applyAppearance(serverId, appearance: ServerAppearance | null): ServerSummary`.
    async fn apply_appearance(&self, server_id: &str, appearance: Value) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `requestDirectoryRefresh()`: the server list is read again from the account service (in Electron, the
    /// account channels' `refreshServers`, after an accepted ownership transfer). No servers: nothing runs.
    async fn request_directory_refresh(&self) {}

    /// `refreshRuntimeSnapshots()`: each joined server sends its runtime snapshot again (as an `agent` event of the
    /// server hub); the remote branch of `agent:get-runtime-snapshot` and the main window's load call it. No servers:
    /// nothing runs.
    async fn refresh_runtime_snapshots(&self) {}

    /// `browserComputerSharing(serverId): BrowserComputerSharing | null`. No servers: none.
    async fn browser_computer_sharing(&self, server_id: &str) -> Option<Value> {
        None
    }

    /// `setBrowserComputerSharing(serverId, sharing)`. No servers: fails with
    /// `error.team.agentSettingsUnsupported`, as for a server without browser computer sharing.
    async fn set_browser_computer_sharing(&self, server_id: &str, sharing: bool) -> Result<(), ServiceError> {
        Err(ServiceError::new(TEXT_AGENT_SETTINGS_UNSUPPORTED))
    }

    /// `hasActiveTransfers(): boolean`: a file transfer runs (the restart readiness of the updater). No server:
    /// false.
    async fn has_active_transfers(&self) -> bool {
        false
    }

    /// `forgetCachedAttachments(serverId)`. No servers: nothing cached.
    async fn forget_cached_attachments(&self, server_id: &str) {}

    /// `downloadAttachment(attachmentId, serverId?, preview?, size?, queued?): RemoteAttachment`. The last three TS
    /// arguments are `options`: `{ preview, size, queued }` (`Value::Null` when absent).
    async fn download_attachment(
        &self,
        attachment_id: &str,
        server_id: &str,
        options: Value,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `downloadAttachmentPreview(attachmentId, serverId): RemoteAttachment` (the `codebot-remote-attachment`
    /// protocol's preview): `{ bytes: <base64>, name, mimeType }` as for `download_attachment`.
    async fn download_attachment_preview(&self, attachment_id: &str, server_id: &str) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `downloadAgentAvatar(agentId, serverId, version?): RemotePicture` (`{ bytes: <base64>, mimeType }`, the
    /// `codebot-remote-avatar` scheme of the shell). No server: not found.
    async fn download_agent_avatar(
        &self,
        agent_id: &str,
        server_id: &str,
        version: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `downloadChannelImage(channelId, serverId, version?): RemotePicture` as for `download_agent_avatar`.
    async fn download_channel_image(
        &self,
        channel_id: &str,
        server_id: &str,
        version: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    fn hide_servers(&self, server_ids: Vec<String>) {}

    /// `syncRemoteHosts()` as far as this app has it: the account's host list is fetched (`GET /v2/remote/hosts/`), as
    /// the signed-in branch of `index.ts` does. No servers: nothing to synchronize.
    async fn sync_remote_hosts(&self) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `forgetSavedPictures()`: the saved pictures of the joined servers are removed (Electron's sign-out in
    /// `index.ts`). No servers: nothing is saved.
    async fn forget_saved_pictures(&self) {}

    /// `disconnectRemoteSessions()`: the connections to the joined servers and what the app kept of them end with the
    /// account that they belong to. No servers: no connections.
    async fn disconnect_remote_sessions(&self) {}

    /// `downloadServerLogo(serverId, version): RemotePicture` (the `codebot-remote-server-logo` scheme of the shell).
    async fn download_server_logo(&self, server_id: &str, version: &str) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `stopAttachmentDownload(attachmentId, serverId)`. No servers: nothing runs.
    async fn stop_attachment_download(&self, attachment_id: &str, server_id: &str) {}

    /// `uploadAttachment(name, mimeType, bytes, serverId?, requestId?): AttachmentSummary`.
    async fn upload_attachment(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
        server_id: &str,
        request_id: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// The picture of an agent or of a group chat of a joined computer: `PUT` of the image to `route`, or `DELETE`
    /// without one. The answer is the changed agent or chat.
    async fn set_picture(
        &self,
        server_id: &str,
        route: &str,
        params: &[(&str, &str)],
        image: Option<(String, Vec<u8>)>,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `downloadSharedFile(sharedPath, serverId?, maxBytes?): { bytes, name }` as `(bytes, name)`.
    async fn download_shared_file(
        &self,
        shared_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
    ) -> Result<(Vec<u8>, String), ServiceError> {
        not_found()
    }

    /// `downloadWorkspaceFile(agentId, workspacePath, serverId?, maxBytes?, exactPath?): { bytes, name }`.
    async fn download_workspace_file(
        &self,
        agent_id: &str,
        workspace_path: &str,
        server_id: &str,
        max_bytes: Option<u64>,
        exact_path: bool,
    ) -> Result<(Vec<u8>, String), ServiceError> {
        not_found()
    }

    async fn exchange_bytes(
        &self,
        server_id: &str,
        path: &str,
        content_type: &'static str,
        body: Vec<u8>,
        timeout_ms: u64,
    ) -> Result<Vec<u8>, ServiceError> {
        not_found()
    }

    /// `stageAgentImport(serverId, bytes): AgentImportPreview`.
    async fn stage_agent_import(&self, server_id: &str, bytes: Vec<u8>) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `stageAgentImportInParts(serverId, path, size): AgentImportPreview`.
    async fn stage_agent_import_in_parts(&self, server_id: &str, path: &str, size: u64) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `stageInstanceTransfer(serverId, bytes): InstanceTransferPreview`.
    async fn stage_instance_transfer(&self, server_id: &str, bytes: Vec<u8>) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `downloadInstanceTransfer(serverId, input: ExportInstanceInput): Uint8Array`.
    async fn download_instance_transfer(&self, server_id: &str, input: Value) -> Result<Vec<u8>, ServiceError> {
        not_found()
    }

    /// `readInstanceTransferPart(serverId, { exportId, index }): Uint8Array`.
    async fn read_instance_transfer_part(
        &self,
        server_id: &str,
        export_id: &str,
        index: u32,
    ) -> Result<Vec<u8>, ServiceError> {
        not_found()
    }

    /// `sendInstanceTransferPart(serverId, { uploadId, index, sha256 }, bytes, onProgress?)`. The progress callback
    /// is the caller's: it gets the sent byte count.
    async fn send_instance_transfer_part(
        &self,
        server_id: &str,
        part: Value,
        bytes: Vec<u8>,
        on_progress: Option<Box<dyn Fn(u64) + Send + Sync>>,
    ) -> Result<(), ServiceError> {
        not_found()
    }

    /// `notificationLevels(serverId): AgentNotificationLevelsSnapshot`.
    async fn notification_levels(&self, server_id: &str) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `setAgentNotificationLevel(serverId, { agentId, level }): AgentNotificationLevelsSnapshot` (`level`: a
    /// `ServerNotificationLevel` or `None`). For the local server: the owner's entry of the local level store; the
    /// caller (`agent:notification-levels:set`, AGENT-STORE) has checked the input.
    async fn set_agent_notification_level(
        &self,
        server_id: &str,
        agent_id: &str,
        level: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// The owner mutes an agent or a chat of the local server until `until` (ms since 1970): the level `nothing` with an
    /// end time. A joined server does not keep an end time.
    async fn mute_agent_until(&self, server_id: &str, agent_id: &str, until: u64) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `readAgentConversationPage(agentId, anchor?, limit?, serverId?): ConversationPage`. `anchor`: the TS
    /// `ConversationPageAnchor` (`{ "type": "latest" }` when absent).
    async fn read_agent_conversation_page(
        &self,
        agent_id: &str,
        anchor: Value,
        limit: u32,
        server_id: &str,
    ) -> Result<Value, ServiceError> {
        not_found()
    }

    /// `createRemoteDesktopSession(serverId): RemoteDesktopSession` (SRV1-B `remoteDesktop`): `POST
    /// /v1/remote-screen/sessions` with `{}` (60 s limit on HTTP), decoded by `decodeRemoteDesktopSession`. A failure
    /// keeps the `code` of a `RemoteRequestError` (the host answered with an error status), because
    /// `RemoteDesktopManager.connect` turns the codes of `REMOTE_DESKTOP_ERROR_CODES` into a refusal. No servers: the
    /// server is not found.
    async fn create_remote_desktop_session(&self, server_id: &str) -> Result<Value, RemoteDesktopFailure> {
        Err(RemoteDesktopFailure { error: ServiceError::server_not_found(), request_code: None })
    }
}

/// The failure of [`RemoteServers::create_remote_desktop_session`]: the error as the renderer sees it, and the `code`
/// of the host's answer when the cause is a `RemoteRequestError` (else `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDesktopFailure {
    pub error: ServiceError,
    pub request_code: Option<String>,
}

/// The remote servers before their owner installs them: no server is known.
pub struct NoRemoteServers;

impl RemoteServers for NoRemoteServers {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_methods_are_methods_of_the_typescript_manager() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/remote-server-manager.ts"))
                .unwrap();
        let ours = include_str!("servers.rs");
        let mut checked = 0;
        for line in ours.lines() {
            let Some(name) =
                line.trim_start().strip_prefix("/// `").and_then(|rest| rest.split(['(', ':', '`']).next())
            else {
                continue;
            };
            if !name.chars().next().is_some_and(char::is_lowercase) || !name.chars().all(char::is_alphanumeric) {
                continue;
            }
            let defined =
                [format!("  {name}("), format!("  {name}<"), format!("  readonly {name} ="), format!("get {name}()")];
            assert!(defined.iter().any(|needle| source.contains(needle.as_str())), "{name}");
            checked += 1;
        }
        assert!(checked >= 20, "only {checked} methods checked");
        let host = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../packages/contracts/src/ipc-team-host.ts"
        ))
        .unwrap();
        assert!(host.contains(&format!("export const LOCAL_SERVER_ID = \"{LOCAL_SERVER_ID}\";")));
    }

    struct OneServer;

    #[async_trait]
    impl RemoteServers for OneServer {
        async fn request(&self, server_id: &str, path: &str, _init: RemoteRequestInit) -> Result<Value, ServiceError> {
            Ok(serde_json::json!({ "server": server_id, "path": path }))
        }
    }

    fn only_server_s1(value: &Value) -> Result<Value, String> {
        if value["server"] == "s1" { Ok(value["path"].clone()) } else { Err("another server".to_owned()) }
    }

    #[tokio::test]
    async fn the_default_decoded_request_decodes_the_answer_or_fails_as_unsafe_data() {
        let decoded = OneServer.request_decoded("s1", "/a", RemoteRequestInit::default(), only_server_s1).await;
        assert_eq!(decoded, Ok(Value::from("/a")));
        let refused = OneServer.request_decoded("s2", "/a", RemoteRequestInit::default(), only_server_s1).await;
        assert_eq!(refused, Err(ServiceError::with_reference(TEXT_UNSAFE_DATA, "code/protocol_error")));
        let missing = NoRemoteServers.request_decoded("s1", "/a", RemoteRequestInit::default(), only_server_s1).await;
        assert_eq!(missing, Err(ServiceError::server_not_found()));
    }

    #[tokio::test]
    async fn no_server_is_known() {
        let servers = NoRemoteServers;
        assert_eq!(servers.download_attachment("a", "s1", Value::Null).await, Err(ServiceError::server_not_found()));
        assert_eq!(
            servers.set_browser_computer_sharing("s1", true).await,
            Err(ServiceError::new(TEXT_AGENT_SETTINGS_UNSUPPORTED))
        );
        assert_eq!(servers.browser_computer_sharing("s1").await, None);
    }
}
