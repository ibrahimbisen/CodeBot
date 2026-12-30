//! The messaging service (`messaging-service.ts`) in Rust: the loop (`engine`: live connections, inbound messages to
//! agents, status posts, approvals, outbound posts), what it needs of the app (`ports`, over the bridge in
//! `bridge`), the drivers it runs connections with (`drivers`), what a turn's end posts (`outcome`), the status posts
//! file, the texts and the orchestrator profiles. The parts replay cases recorded from the TypeScript
//! (`tools/record-service.ts`; `tests/service_golden.rs`, `tests/service_loop.rs`).
pub mod bridge;
pub mod drivers;
pub mod engine;
pub mod inbox;
pub mod orchestrators;
pub mod outcome;
pub mod ports;
pub mod status_posts;
pub mod texts;

use serde::{Deserialize, Deserializer};

/// A field that must be present and may be `null` (`Schema.NullOr`). Serde lets a missing `Option` pass.
pub(crate) fn required_nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}
