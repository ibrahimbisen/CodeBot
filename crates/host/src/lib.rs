//! The Team host of the app (`src/main/host-service.ts`) and the host events (`src/main/host-events-service.ts`), with
//! their app channels (`host:*`, `events:*`). Status: `69bec9a41:docs/rust-migration/status/srv2.md` (owner: SRV2).
// `HostError` carries the fields of a JS error (`name`, `status`, `code`, `_tag`, `reference`, `cause`) that the error
// references and the Team API status mapping read; boxing it would change every port signature for a few bytes.
#![allow(clippy::result_large_err)]
pub mod error;
pub mod events;
pub mod guest_chats;
pub mod guest_door;
pub mod ports;
pub mod preference;
pub mod remote_control;
pub mod status;
pub mod texts;
pub mod service;
pub mod rpc;
pub mod chat;
pub mod app;
pub mod api_server;
pub mod api_routes;
pub mod client_use;
pub mod browser_view;
pub mod remote_screen;
pub mod remote_tools;
pub mod webrtc;
