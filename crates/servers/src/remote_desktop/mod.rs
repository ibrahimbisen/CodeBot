//! The group `remoteDesktop`: the remote desktop sessions of this app (`src/main/remote-desktop-manager.ts`,
//! [`manager`]) and the app channels (the `remoteDesktop` handlers of `src/main/ipc/team-handlers.ts`, [`handlers`]).
//! The remote screen runtime of this computer (Sunshine, Moonlight, `crates/remote`, `CODEBOT_RUST_REMOTE`) is the
//! host's: the `local` calls go to the shared `HostService`. Owner: SRV1-B.
pub mod handlers;
pub mod manager;
pub(crate) mod viewer_proxy;

pub use manager::RemoteDesktopManager;
