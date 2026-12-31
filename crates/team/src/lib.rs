//! Rust port of the Team protocol codec, the Team API authorization layer and a first route group.
//! Plan and call sites: `69bec9a41:docs/rust-migration/team-plan.md`.

pub mod api;
pub mod audit;
pub mod auth;
pub mod capabilities;
pub mod dispatch;
pub mod error;
pub mod framing;
pub mod js;
pub mod routes;
pub mod support;
/// `Date.parse` (V8), shared with the routine schedules.
pub use codebot_workflows::jsdate;
pub mod wire;
pub mod wire_native;
pub mod v1_adapter;
pub mod v1_http;
pub mod conversation;
pub mod conversation_changes;
pub mod v2_adapter;
pub mod tz;
pub mod ipc;
pub mod v4_adapter;
pub mod marks;
pub mod webrtc_adapter;
pub mod side;
pub mod events;
pub mod event_adapter;
pub mod agent_events;
pub mod store;
pub mod host;
pub mod server;
pub mod service;
pub mod egress;
pub mod egress_link;
pub mod client_events;
pub mod client;
