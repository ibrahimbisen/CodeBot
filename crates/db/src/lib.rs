//! codebot-db: Rust replacement of `src/backend/agent-data/agent-database-host.ts`.
//!
//! The host reads one JSON request per line on stdin and writes one JSON
//! response per line on stdout, after a first `{"kind":"ready"}` line. The
//! wire format is frozen (see `agent-database-protocol.ts`). The TS supervisor
//! keeps the kill-on-block deadline: it kills this process if a statement runs
//! past its deadline, which is why requests are handled strictly one at a time.

pub mod agent_state;
pub mod agent_tables;
pub mod agent_threads;
pub mod agent_waits;
pub mod area_sql;
pub mod authorizer;
pub mod backup;
pub mod browser;
pub mod case;
pub mod conversation_queries;
pub mod conversation_writer;
pub mod emoji_pattern;
pub mod endpoints;
pub mod hosted_site;
pub mod line_json;
pub mod routines;
pub mod host;
pub mod mailbox_projection;
pub mod channel_memory;
pub mod channel_writes;
pub mod channels;
pub mod crm;
pub mod mcp;
pub mod memory;
pub mod mailbox;
pub mod messaging;
pub mod messaging_memory;
pub mod migrations;
pub mod pricing;
pub mod project_migrations;
pub mod projects;
pub mod provider_history;
pub mod protocol;
pub mod roster;
pub mod routine_extras;
pub mod schema;
pub mod store;
pub mod thread_messages;
pub mod thread_misc;
pub mod thread_replay;
pub mod thread_rewinds;
pub mod threads;
pub mod unreadable_messages;
pub mod usage;
pub mod validators;
pub mod webhook_routes;
pub mod workflow_runs;
pub mod workflows;

pub use host::Host;
pub use protocol::{READY_LINE, handle_line};
