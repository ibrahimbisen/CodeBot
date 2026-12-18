//! `instanceTransfer` (`IPC_ENDPOINTS.instanceTransfer`), owner TRANSFER. Electron: `src/main/ipc/instance-transfer-handlers.ts`.
//! The service and the channels are in `codebot_instance_transfer`; this module gives them the data folder paths.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::codebot_root;
use codebot_bridge::server::Registry;
use codebot_instance_transfer::handlers::InstanceTransferChannels;
use codebot_instance_transfer::service::{InstanceTransfer, InstanceTransferOptions};
use std::sync::Arc;

// The channels of `codebot_instance_transfer::handlers::METHODS`, written out for the coverage tool. The scoped
// channels stay local: another server is answered as a server without the capability.
pub const GROUP: Group = Group {
    name: "instanceTransfer",
    requests: &[
        "instance-transfer:summary",
        "instance-transfer:export",
        "instance-transfer:show-export",
        "instance-transfer:choose",
        "instance-transfer:apply",
        "instance-transfer:discard",
        "instance-transfer:copy",
    ],
    remote: &[],
    events: &["instance-transfer:upload-progress"],
    register,
};

/// One service per app (`Context::shared`): the staged transfer files live in it.
fn register(registry: &mut Registry, context: &Context) {
    let channels: Arc<InstanceTransferChannels> = context.shared(|context| {
        let emitter = context.clone();
        let service = InstanceTransfer::new(InstanceTransferOptions {
            services: context.services.clone(),
            shared_root: codebot_root().join("Shared"),
            upload_directory: None,
            app_version: context.app_version.clone().unwrap_or_default(),
        })
        .with_upload_progress(Arc::new(move |progress| emitter.emit("instance-transfer:upload-progress", progress)));
        InstanceTransferChannels::new(Arc::new(service))
    });
    codebot_instance_transfer::handlers::register(registry, &channels);
}
