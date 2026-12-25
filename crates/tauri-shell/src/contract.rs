//! The renderer's IPC contract as the shell needs it: every channel of `IPC_ENDPOINTS`
//! (`packages/contracts/src/ipc-endpoints.ts`) with its kind and server scope.
//!
//! `contract/table.rs` comes from that file through `crates/tauri-shell/tools/ipc-coverage.ts` (`--write`; `--check`
//! fails when the table is not current). A test also compares the table with the TypeScript file.
//!
//! Scoped channels carry `{ serverId, payload }` (`AgentIpcRequest`). Electron main checks the server id
//! (`parseAgentRequest` in src/main/ipc/agent-inputs.ts), answers the local server itself and sends every other server
//! through `remote-server-manager.ts` (`routeToServer`). The shell has no remote server client yet. Thus it answers
//! only the local server and refuses the other servers ([`require_local_server`]): a call for another computer never
//! gets an answer from the data of this computer.
use codebot_bridge::protocol::RpcError;
use serde_json::Value;

use crate::routes::{LOCAL_SERVER_ID, agent_scope, text};

mod table;
pub use table::ENDPOINTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Request,
    Event,
}

/// The `scope` of a request endpoint: `scopedRequest` (`Payload`) or `scopedQuery` (`Empty`: the payload is `null`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Payload,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    pub channel: &'static str,
    pub kind: Kind,
    pub scope: Option<Scope>,
}

/// The endpoint of `channel`, if it is a channel of the contract.
pub fn endpoint(channel: &str) -> Option<&'static Endpoint> {
    ENDPOINTS.binary_search_by(|endpoint| endpoint.channel.cmp(channel)).ok().map(|index| &ENDPOINTS[index])
}

/// The channels that only the main window's page may call: `requireMainRenderer` of
/// `src/main/ipc/main-renderer-sender.ts`, which `src/main/index.ts` gives the live pages (`live-pages-handlers.ts`)
/// and their shares (`live-page-shares-handlers.ts`), and Velm (`velm-handlers.ts`; with `velm:save-file`).
pub const MAIN_WINDOW_PREFIXES: [&str; 3] = ["velm:", "live-pages:", "live-page-shares:"];

pub const PAGE_WINDOW_CHANNELS: [&str; 4] =
    ["live-pages:open", "live-pages:close", "live-pages:reload", "live-pages:place"];

/// The refusal of a call to a channel of [`MAIN_WINDOW_PREFIXES`] from another window (`requireMainRenderer`).
pub const OUTSIDE_MAIN_WINDOW: &str = "Rejected IPC request outside the main window.";

/// Refuses a call to a channel of [`MAIN_WINDOW_PREFIXES`] from a window other than the main one (`label` is the
/// caller's web view label), before its input is read (`authorizedHandler`). Other channels pass.
pub fn require_main_window(channel: &str, label: &str) -> Result<(), String> {
    let main_only = MAIN_WINDOW_PREFIXES.iter().any(|prefix| channel.starts_with(prefix));
    let own_page = label.starts_with(crate::shell::PAGE_WINDOW_PREFIX) && PAGE_WINDOW_CHANNELS.contains(&channel);
    if main_only && !own_page && label != crate::shell::MAIN_LABEL { Err(OUTSIDE_MAIN_WINDOW.to_owned()) } else { Ok(()) }
}

/// For a scoped channel: the checks of `parseAgentRequest` ([`agent_scope`]), then the local server only. Other channels
/// pass. The refusal is the Electron text for a client that cannot do the call on a server.
pub fn require_local_server(channel: &str, payload: &Value) -> Result<(), String> {
    if endpoint(channel).is_none_or(|endpoint| endpoint.scope.is_none()) {
        return Ok(());
    }
    if agent_scope(payload)? == LOCAL_SERVER_ID { Ok(()) } else { Err(remote_refusal(channel).to_owned()) }
}

/// The text of a failed renderer call, as Electron main makes it (`withReference` in src/main/trusted-ipc.ts): an error
/// with a reference (`data.reference`, valid for `safeReference` of packages/user-errors) gives
/// `Error[ref:<reference>]: <message>`; an error whose `data.errorName` is one of Electron's runtime errors
/// ([`RUNTIME_ERRORS`]: `withReference` sends them as they are, without a reference) gives `<name>: <message>`, for
/// example `TypeError: fetch failed`; every other error its message. The shim (`remoteMethodError`) then puts
/// `Error invoking remote method '<channel>': ` before the text, and `Error: ` before a text without one of these
/// names, as Electron's `ipcRenderer.invoke` does. The renderer reads the reference from that text (`errorReference`).
pub fn rejection(error: RpcError) -> String {
    let data = error.data.as_ref();
    let name = data.and_then(|data| data.get("errorName")).and_then(Value::as_str);
    if let Some(name) = name.filter(|name| RUNTIME_ERRORS.contains(name)) {
        return format!("{name}: {}", error.message);
    }
    let reference = data.and_then(|data| data.get("reference")).and_then(Value::as_str);
    match reference.filter(|reference| safe_reference(reference)) {
        Some(reference) => format!("Error[ref:{reference}]: {}", error.message),
        None => error.message,
    }
}

/// `RUNTIME_ERRORS` of `src/main/trusted-ipc.ts`: errors that keep their own name and get no reference.
pub const RUNTIME_ERRORS: [&str; 4] = ["TypeError", "SyntaxError", "ReferenceError", "RangeError"];

/// `safeReference` (packages/user-errors/src/reference.ts):
/// `^(?=.{3,64}$)[a-z][a-z0-9_-]{0,15}(?:\/[A-Za-z0-9_.-]{1,40}){1,3}$`.
pub fn safe_reference(value: &str) -> bool {
    let mut parts = value.split('/');
    let head = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    let head_valid = (1..=16).contains(&head.len())
        && head.starts_with(|c: char| c.is_ascii_lowercase())
        && head.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    let rest_valid = (1..=3).contains(&rest.len())
        && rest.iter().all(|part| {
            (1..=40).contains(&part.len())
                && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        });
    (3..=64).contains(&value.len()) && head_valid && rest_valid
}

fn remote_refusal(channel: &str) -> &'static str {
    if channel.starts_with("explorer:") { text::EXPLORER_CLIENT_UNSUPPORTED } else { text::REMOTE_SERVER_NOT_FOUND }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    /// The scope of each request channel of the TypeScript file, read from the text of its entry (`scopedRequest<`,
    /// `scopedQuery<`), as `codebot_core::domain_endpoints::contract_request_channels` reads the channels.
    fn scopes_in(contract: &str) -> Vec<(String, Option<Scope>)> {
        let mut scopes = Vec::new();
        for (at, marker) in contract.match_indices("()(") {
            let rest = contract[at + marker.len()..].trim_start();
            let Some(channel) = rest.strip_prefix('"').and_then(|rest| rest.find('"').map(|end| &rest[..end])) else {
                continue;
            };
            let start = contract[..at].rfind(",\n").max(contract[..at].rfind("{\n")).unwrap_or(0);
            let entry = &contract[start..at];
            let scope = if entry.contains("scopedRequest<") {
                Some(Scope::Payload)
            } else if entry.contains("scopedQuery<") {
                Some(Scope::Empty)
            } else {
                None
            };
            scopes.push((channel.to_owned(), scope));
        }
        scopes
    }

    #[test]
    fn the_table_is_the_contract() {
        let contract = std::fs::read_to_string(codebot_core::domain_endpoints::contract_file()).unwrap();
        let requests = codebot_core::domain_endpoints::contract_request_channels(&contract);
        let events = codebot_core::domain_endpoints::contract_event_channels(&contract);
        let table_requests: BTreeSet<String> =
            ENDPOINTS.iter().filter(|e| e.kind == Kind::Request).map(|e| e.channel.to_owned()).collect();
        let table_events: BTreeSet<String> =
            ENDPOINTS.iter().filter(|e| e.kind == Kind::Event).map(|e| e.channel.to_owned()).collect();
        assert_eq!(table_requests, requests, "run `bun crates/tauri-shell/tools/ipc-coverage.ts --write`");
        assert_eq!(table_events, events, "run `bun crates/tauri-shell/tools/ipc-coverage.ts --write`");
        for (channel, scope) in scopes_in(&contract) {
            assert_eq!(endpoint(&channel).map(|e| e.scope), Some(scope), "scope of {channel}");
        }
        // Sorted and without a duplicate: `endpoint` searches it.
        assert!(ENDPOINTS.windows(2).all(|pair| pair[0].channel < pair[1].channel));
        assert_eq!(ENDPOINTS.len(), requests.len() + events.len());
    }

    #[test]
    fn known_scopes() {
        assert_eq!(endpoint("explorer:list").unwrap().scope, Some(Scope::Payload));
        assert_eq!(endpoint("storage:get-machine-metrics").unwrap().scope, Some(Scope::Empty));
        assert_eq!(endpoint("velm:status").unwrap().scope, None);
        assert_eq!(endpoint("explorer:changed").unwrap().kind, Kind::Event);
        assert!(endpoint("explorer:nope").is_none());
        assert!(endpoint("shell:dialog.open").is_none());
    }

    #[test]
    fn scoped_calls_are_answered_for_the_local_server_only() {
        let local = json!({ "serverId": "local", "payload": { "agentId": "a" } });
        let remote = json!({ "serverId": "srv-1", "payload": { "agentId": "a" } });
        assert_eq!(require_local_server("explorer:list", &local), Ok(()));
        assert_eq!(require_local_server("explorer:list", &remote), Err(text::EXPLORER_CLIENT_UNSUPPORTED.to_owned()));
        // Another scoped group gets the text of an unknown server.
        assert_eq!(require_local_server("workflows:list", &remote), Err(text::REMOTE_SERVER_NOT_FOUND.to_owned()));
        // The checks of `parseAgentRequest` come first.
        assert_eq!(require_local_server("explorer:list", &json!("x")), Err("Invalid agent request.".to_owned()));
        assert_eq!(
            require_local_server("explorer:list", &json!({ "payload": {} })),
            Err("serverId is required.".into())
        );
        assert_eq!(
            require_local_server("explorer:list", &json!({ "serverId": "x".repeat(129) })),
            Err("serverId is too long.".to_owned())
        );
        // Unscoped channels and names that are not channels pass unchanged.
        assert_eq!(require_local_server("velm:status", &json!(null)), Ok(()));
        assert_eq!(require_local_server("spike:ping", &json!(null)), Ok(()));
    }

    /// The scoped requests that the app answers only for the computer that it runs on.
    const ONLY_HERE: &[&str] = &[
        "agent:read-subagent-transcript",
        "agent:stop-subagents",
        "explorer:checkpoint-restore",
        "explorer:checkpoints",
        "explorer:git-action-plan",
        "explorer:git-action-run",
        "servers:mcp:claude-import",
        "servers:mcp:claude-list",
        "servers:mcp:claude-set-enabled",
    ];

    /// A request with a branch for another server also needs a place in the `remote` list of its group. Without it, the
    /// shell refuses the call before it reaches that branch.
    #[test]
    fn each_scoped_request_goes_to_a_joined_computer_or_is_known_to_stay_here() {
        let requests = ENDPOINTS.iter().filter(|endpoint| endpoint.kind == Kind::Request && endpoint.scope.is_some());
        let routed = |channel: &&str| codebot_core::channels::routes_remote(channel) || crate::routes::handles(channel);
        let here: BTreeSet<&str> = requests.map(|endpoint| endpoint.channel).filter(|channel| !routed(channel)).collect();
        assert_eq!(here, BTreeSet::from_iter(ONLY_HERE.iter().copied()));
    }

    #[test]
    fn a_reference_travels_as_electron_sends_it() {
        let mut error = RpcError::internal("permission denied, open '/x'");
        error.data = Some(json!({ "reference": "errno/EACCES" }));
        assert_eq!(rejection(error), "Error[ref:errno/EACCES]: permission denied, open '/x'");
        // No reference, or one that `safeReference` refuses: the message alone.
        assert_eq!(rejection(RpcError::internal("plain")), "plain");
        for bad in ["Errno/EACCES", "errno", "e/", "errno/EAC CES", "a/b/c/d/e", "x"] {
            let mut error = RpcError::internal("m");
            error.data = Some(json!({ "reference": bad }));
            assert_eq!(rejection(error), "m", "{bad}");
        }
        for good in ["errno/EACCES", "sqlite/SQLITE_BUSY", "http/404", "network/fetch", "code/x.y-z/1/2"] {
            assert!(safe_reference(good), "{good}");
        }
        assert!(!safe_reference(&format!("a/{}", "b".repeat(41))));
    }

    #[test]
    fn only_the_main_window_calls_the_live_pages_their_shares_and_velm() {
        let main = crate::shell::MAIN_LABEL;
        for channel in ["live-pages:list", "live-pages:place", "live-page-shares:add", "velm:connect-info"] {
            assert_eq!(require_main_window(channel, main), Ok(()), "{channel}");
            for other in ["chat-1", "island", "dock", "pip"] {
                assert_eq!(require_main_window(channel, other).unwrap_err(), OUTSIDE_MAIN_WINDOW, "{channel} {other}");
            }
        }
        for channel in PAGE_WINDOW_CHANNELS {
            assert_eq!(require_main_window(channel, "page-window-1a"), Ok(()), "{channel}");
        }
        for channel in ["live-pages:list", "live-pages:window.release", "live-page-shares:add", "velm:connect-info"] {
            assert_eq!(require_main_window(channel, "page-window-1a").unwrap_err(), OUTSIDE_MAIN_WINDOW, "{channel}");
        }
        assert_eq!(require_main_window("explorer:list", "chat-1"), Ok(()), "other channels keep their rules");
        // The text and the users of Electron's guard.
        let read =
            |path: &str| std::fs::read_to_string(format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(
            read("src/main/ipc/main-renderer-sender.ts")
                .contains(&format!("throw new Error(\"{OUTSIDE_MAIN_WINDOW}\");"))
        );
        let index = read("src/main/index.ts");
        assert!(index.contains("requireMainRenderer: requireMainRenderer(() => windowHolder.current),"));
        assert!(index.contains("fromMainRenderer: requireMainRenderer(() => windowHolder.current),"));
        assert!(
            read("src/main/ipc/velm-handlers.ts")
                .contains("const fromMainWindow = requireMainRenderer(getMainWindow);")
        );
        for (file, guard, count) in [
            ("live-pages-handlers.ts", "authorizedHandler(requireMainRenderer,", 9),
            ("live-page-shares-handlers.ts", "authorizedHandler(fromMainRenderer,", 5),
        ] {
            assert_eq!(read(&format!("src/main/ipc/{file}")).matches(guard).count(), count, "{file}");
        }
        let live = ENDPOINTS.iter().filter(|e| e.kind == Kind::Request && e.channel.starts_with("live-page"));
        assert_eq!(live.count(), 14, "every live page request of the contract is guarded");
    }

    #[test]
    fn a_runtime_error_keeps_its_name_and_gets_no_reference() {
        let named = |name: &str, reference: Option<&str>| {
            let mut error = RpcError::internal("fetch failed");
            error.data = Some(json!({ "errorName": name, "reference": reference }));
            rejection(error)
        };
        assert_eq!(named("TypeError", None), "TypeError: fetch failed");
        assert_eq!(named("SyntaxError", Some("network/fetch")), "SyntaxError: fetch failed");
        assert_eq!(named("RangeError", None), "RangeError: fetch failed");
        // Other names are no runtime error: the reference (or the message alone) as before.
        assert_eq!(
            named("AuthApiError", Some("http/401/unauthorized")),
            "Error[ref:http/401/unauthorized]: fetch failed"
        );
        assert_eq!(named("Error", None), "fetch failed");
        let trusted =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/trusted-ipc.ts")).unwrap();
        assert!(trusted.contains(&format!("const RUNTIME_ERRORS = [{}];", RUNTIME_ERRORS.join(", "))));
        let shim = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/web/src/electron-shim.ts")).unwrap();
        assert!(shim.contains(&format!("|{})", RUNTIME_ERRORS.join("|"))), "the shim keeps the same names");
        assert!(!safe_reference(&format!("{}/b", "a".repeat(17))));
    }

    #[test]
    fn the_explorer_methods_of_the_core_are_scoped() {
        // `ipc_invoke` checks the server of every scoped renderer method of the core (the explorer today).
        let explorer = codebot_core::domain_endpoints::RENDERER_METHODS.iter().filter(|m| m.starts_with("explorer:"));
        for method in explorer {
            assert_eq!(endpoint(method).map(|endpoint| endpoint.scope), Some(Some(Scope::Payload)), "{method}");
        }
    }
}
