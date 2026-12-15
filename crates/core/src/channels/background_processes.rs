//! `backgroundProcesses` (`IPC_ENDPOINTS.backgroundProcesses`), owner RT-WIRE3. Electron:
//! `src/main/ipc/background-process-handlers.ts`. The handlers are the agent host's (`agent::host`, AGENT-ATTN's
//! `background_processes`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;

pub const GROUP: Group = Group {
    name: "backgroundProcesses",
    requests: &["background-processes:list", "background-processes:stop"],
    remote: crate::prefs::agent_remote::BACKGROUND_PROCESSES,
    events: &[],
    register,
};

fn register(registry: &mut Registry, context: &Context) {
    codebot_agent_host::register_background_processes(registry, &super::agent::host(context));
    super::agent::route_other_servers(registry, context, GROUP.remote);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_channel_has_its_handler_in_the_host() {
        let answered: Vec<&str> = codebot_agent_host::background_process_methods().collect();
        assert_eq!(GROUP.requests, answered.as_slice());
    }
}
