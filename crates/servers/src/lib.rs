//! The joined servers of the app (the group `servers`) for an app without a TypeScript main process (the Tauri
//! shell).
//!
//! - [`manager::RemoteServerManager`] is `remote-server-manager.ts`: the list of joined servers
//!   (`codebot-remote-servers-v1.json`, [`store`]), their connection states ([`connections`], [`status`]), the HTTP
//!   client of a host ([`http`], [`client`]), the event socket of each host ([`events`]) and the agent events it
//!   reads again ([`refresh`]). It implements `codebot_app_services::RemoteServers`, through which every scoped call
//!   of another group to a joined server goes.
//! - [`rpc`] answers the renderer channels of `servers` with the payloads ([`inputs`]), results, errors and events of
//!   `team-handlers.ts`.
//! - [`browser`] is the agents' browser of a joined server: the requests of the browser panel, the live view of a tab and
//!   the sign-in of a site on this computer for a tab ([`sign_in`]).
//! - [`remote_desktop`] is `remote-desktop-manager.ts` with the `remoteDesktop` handlers of `team-handlers.ts`, and
//!   [`host_borrow`] is `host-borrow-service.ts` with `host-borrow-handlers.ts` (owner SRV1-B).
//!
//! The parts that other streams own come in through `codebot_app_services` (the local host, the account) and
//! [`ports`] (the local servers of this computer, the token cipher).

pub mod attachments;
pub(crate) mod attention;
pub mod browser;
pub mod client;
pub mod connections;
pub mod decode;
pub mod directory;
pub mod error;
pub mod events;
pub mod files;
pub mod host_borrow;
pub mod http;
pub mod inputs;
pub mod invite;
pub mod js;
pub mod levels;
pub mod manager;
pub mod pictures;
pub mod ports;
pub mod refresh;
pub mod remote_desktop;
pub mod rpc;
pub mod service;
pub mod sign_in;
pub(crate) mod session_cache;
pub mod status;
pub mod store;
pub mod texts;
pub(crate) mod trace;
pub mod urls;
pub(crate) mod webrtc;
pub(crate) mod webrtc_manager;

pub use webrtc::wire_body;

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";

/// `REMOTE_SERVERS_FILE` (application-services.ts).
pub const REMOTE_SERVERS_FILE: &str = "codebot-remote-servers-v1.json";

/// `REMOTE_SESSIONS_FILE` (application-services.ts): the sessions of the `webrtc-v2` servers kept between runs.
pub const REMOTE_SESSIONS_FILE: &str = session_cache::REMOTE_SESSIONS_FILE;
