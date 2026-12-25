//! `instanceTransfer` (`IPC_ENDPOINTS.instanceTransfer`), owner TRANSFER. Electron: `src/main/ipc/instance-transfer-handlers.ts`.
//! The service and the channels are in `codebot_instance_transfer`; this module gives them the data folder paths.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
mod ports;

use super::{Context, Group};
use codebot_bridge::server::Registry;
use codebot_instance_transfer::handlers::InstanceTransferChannels;
use codebot_instance_transfer::service::{InstanceTransfer, InstanceTransferOptions};
use std::sync::Arc;

// The channels of `codebot_instance_transfer::handlers::METHODS`, written out for the coverage tool.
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
    remote: &[
        "instance-transfer:summary",
        "instance-transfer:export",
        "instance-transfer:choose",
        "instance-transfer:apply",
        "instance-transfer:discard",
        "instance-transfer:copy",
    ],
    events: &["instance-transfer:upload-progress"],
    register,
};

fn transfer(context: &Context) -> InstanceTransfer {
    InstanceTransfer::new(InstanceTransferOptions {
        services: context.services.clone(),
        shared_root: super::agent::codebot_folder(context).join("Shared"),
        upload_directory: Some(context.user_data.join("instance-transfer-uploads")),
        app_version: context.app_version.clone().unwrap_or_default(),
    })
    .with_extras(ports::extras(context))
    .with_parts(ports::parts(context))
}

/// One service per app: the staged transfer files live in it, also those of the other computers.
pub fn shared(context: &Context) -> Arc<InstanceTransferChannels> {
    context.shared(|context| {
        let emitter = context.clone();
        let service = transfer(context)
            .with_upload_progress(Arc::new(move |progress| emitter.emit("instance-transfer:upload-progress", progress)));
        InstanceTransferChannels::new(Arc::new(service))
    })
}

fn register(registry: &mut Registry, context: &Context) {
    codebot_instance_transfer::handlers::register(registry, &shared(context));
}

#[cfg(test)]
mod tests;
