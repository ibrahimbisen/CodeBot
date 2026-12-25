//! Agent tools that read and draw Velm boards (`velm_*`), for CodeBot's agents.
//!
//! The tools work on Velm's own document model (`vellum-doc`, Loro) against the local velmd: a board is loaded from
//! `/snapshot`, changed in memory, and the change is sent through `/sync`, the route a Velm tab syncs through, so an
//! open tab shows it at its next sync and the board keeps its whole history. Concurrent edits merge in the CRDT.
//!
//! Off unless `CODEBOT_VELM` is on and the system is macOS or Windows ([`flag`]). Where velmd is: [`endpoint`] (the
//! core installs a locator through `rpc::register`, feature `host`; else `$CODEBOT_USER_DATA/velm/runtime.json`, else
//! `CODEBOT_VELM_URL` and `CODEBOT_VELM_TOKEN`). The tools block: run them on a blocking thread.

pub mod answer;
pub mod args;
pub mod color;
pub mod dispatch;
pub mod edit;
pub mod endpoint;
pub mod flag;
pub mod geometry;
pub mod images;
pub mod items;
pub mod layout;
pub mod live;
pub mod look;
pub mod markdown;
pub mod measure;
pub mod paths;
pub mod read;
#[cfg(feature = "host")]
pub mod rpc;
pub mod schema;
pub mod shapes;
pub mod tools;
pub mod velmd;
pub mod widgets;

pub use endpoint::{Endpoint, Locate, clear_locator, set_locator};
pub use flag::{FLAG, enabled, off_reason};
pub use schema::definitions;
pub use tools::{TOOL_NAMES, run};

#[cfg(test)]
mod definitions_file {
    //! `src/backend/agent/velm-tool-definitions.json` is what the TypeScript advertises. It must hold
    //! [`crate::definitions`] (compared as JSON, so the repository's formatter may lay the file out);
    //! `VELM_TOOLS_WRITE_DEFINITIONS=1 cargo test -p codebot-velm-tools definitions_file` rewrites it, then
    //! `npx biome format --write src/backend/agent/velm-tool-definitions.json` lays it out as biome checks it.

    use std::path::PathBuf;

    #[test]
    fn the_typescript_copy_of_the_definitions_is_current() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../src/backend/agent/velm-tool-definitions.json");
        let wanted = serde_json::Value::Array(crate::definitions());
        if std::env::var_os("VELM_TOOLS_WRITE_DEFINITIONS").is_some() {
            std::fs::write(&path, serde_json::to_string_pretty(&wanted).unwrap() + "\n").unwrap();
            return;
        }
        let found = std::fs::read_to_string(&path).unwrap_or_default();
        let found: serde_json::Value = serde_json::from_str(&found).unwrap_or_default();
        assert!(
            found == wanted,
            "{} is out of date. Run: VELM_TOOLS_WRITE_DEFINITIONS=1 cargo test -p codebot-velm-tools definitions_file",
            path.display()
        );
    }
}
