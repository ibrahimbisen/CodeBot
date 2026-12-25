//! Browser automation for CodeBot over the Chrome DevTools Protocol (plan row S3, decision D1).
//!
//! Layers: `download` (pinned Chrome for Testing) -> `launch` (process + profile + proxy) -> `cdp`
//! (one WebSocket, flattened sessions) -> `tab` (browser/tab lifecycle, waits, dialogs, downloads)
//! -> `snapshot` / `input` / `screencast`. `host` is the line-JSON front end used by the TS adapter.
//! Everything is off by default; nothing here is wired into the Electron app.

pub mod actions;
pub mod app;
pub mod cdp;
pub mod challenge;
pub mod computer;
pub mod consent;
pub mod cookie_import;
#[cfg(feature = "db")]
pub mod db_call;
pub mod download;
pub mod evaluate;
pub mod host;
mod host_ext;
pub mod identity;
pub mod input;
pub mod jobobject;
pub mod launch;
pub mod location;
pub mod pacing;
pub mod pane;
pub mod pipe;
pub mod policy;
pub mod profiles;
pub mod recorder;
pub mod relay;
pub mod screencast;
pub mod scrub;
pub mod settle;
mod shots;
pub mod signin;
pub mod snapshot;
pub mod stores;
pub mod tab;
pub mod tablimits;
pub mod target;
pub mod text;
pub mod typing;

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub fn err<T>(msg: impl Into<String>) -> Res<T> {
    Err(msg.into().into())
}
