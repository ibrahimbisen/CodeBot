//! Velm in the shell (flag `CODEBOT_VELM`, off by default; crate `codebot-velm-host`, registered by
//! `codebot_core::Services` like in the sidecar):
//! - at start the host gets the app's folders ([`configure`]): the boards go to `<app data>/velm`, and the bundled
//!   velmd is found under the resource folder or next to the shell's executable (where Tauri's `bundle.externalBin`
//!   puts it);
//! - the renderer calls only the eight renderer methods (`velm:status`, `velm:connect-info`, ...; the allow-list is
//!   `codebot_core::domain_endpoints::RENDERER_METHODS`) and gets the three events (`velm:changed`,
//!   `velm:open-requested`, `velm:flush-requested`); never `velm:configure`, `velm:start` or `velm:stop`;
//! - only the main window calls Velm and gets its events ([`check_caller`], [`main_window_only`]): the Velm page lives
//!   there, and `velm:connect-info` hands out velmd's token (the Electron app has the same rule,
//!   `src/main/ipc/velm-handlers.ts` and `velmRendererSender`);
//! - the Velm web bundle is part of the renderer build: `scripts/stage-velm-web.ts` puts it in the renderer's public
//!   folder, which the shell's Vite build copies to `/velm/` (`web/vite.config.ts`). So the Velm iframe is
//!   same-origin with the app, and no extra route is needed;
//! - before the app exits, velmd stops in order after the page pushed its edits ([`ExitGate`], `velm:stop`).
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use codebot_velm_host::Configure;
use codebot_velm_host::settings::default_app_origins;

/// Refuses a Velm call from a window other than the main one (`webview` is the caller's label), with Electron's text
/// (`requireMainRenderer`; the rule of every main-window channel, [`crate::contract::require_main_window`]).
pub fn check_caller(channel: &str, webview: &str) -> Result<(), String> {
    crate::contract::require_main_window(channel, webview)
}

/// True for the core events that go to the main window only (Velm's), not to every window.
pub fn main_window_only(channel: &str) -> bool {
    channel.starts_with("velm:")
}

/// The shell's Vite development server (`web/vite.config.ts`). Allowed as a renderer origin in debug builds only.
pub const DEV_ORIGIN: &str = "http://localhost:5199";

/// The longest an exit waits for Velm: the page's flush (7 s at most) and velmd's ordered stop (about 7 s at most).
/// The same limit as the Electron app (`VELM_STOP_TIMEOUT_MS` in `src/main/rust-bridge/velm.ts`).
pub const STOP_LIMIT: Duration = Duration::from_secs(16);

/// The folders and origins the shell gives the Velm host at start. Origins: the host's defaults (they hold
/// `tauri://localhost` and `http://tauri.localhost`), plus [`DEV_ORIGIN`] when `development`.
pub fn configure(user_data: PathBuf, resources: Option<PathBuf>, development: bool) -> Configure {
    let app_origins = development.then(|| {
        let mut origins = default_app_origins(&|name| std::env::var(name).ok());
        if !origins.iter().any(|origin| origin == DEV_ORIGIN) {
            origins.push(DEV_ORIGIN.to_owned());
        }
        origins
    });
    Configure { user_data: Some(user_data), resources_dir: resources, app_origins }
}

/// Holds the first exit while velmd runs, so that it can stop in order first.
#[derive(Default)]
pub struct ExitGate {
    stopping: AtomicBool,
}

impl ExitGate {
    /// True once: for the first exit request while velmd runs or starts (`velm_active`), and not for a restart
    /// (Tauri ignores a held restart). The caller then holds the exit, stops velmd and asks to exit again; that second
    /// request, and every later one, passes.
    pub fn hold(&self, velm_active: bool, code: Option<i32>) -> bool {
        velm_active && code != Some(tauri::RESTART_EXIT_CODE) && !self.stopping.swap(true, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_gives_its_folders_and_adds_the_dev_origin_only_in_development() {
        let data = std::env::temp_dir().join("codebot-velm-shell");
        let release = configure(data.clone(), Some(PathBuf::from("/Applications/OpenBot Code.app/Contents/Resources")), false);
        assert_eq!(release.user_data, Some(data.clone()));
        assert_eq!(release.resources_dir, Some(PathBuf::from("/Applications/OpenBot Code.app/Contents/Resources")));
        // The host keeps its defaults (`tauri://localhost`, `http://tauri.localhost`, `codebot-app://app`).
        assert_eq!(release.app_origins, None);
        let development = configure(data, None, true);
        let origins = development.app_origins.expect("origins in development");
        for origin in ["tauri://localhost", "http://tauri.localhost", DEV_ORIGIN] {
            assert!(origins.iter().any(|o| o == origin), "{origin} missing from {origins:?}");
        }
        assert_eq!(origins.iter().filter(|o| *o == DEV_ORIGIN).count(), 1);
    }

    #[test]
    fn the_exit_is_held_once_and_only_while_velmd_runs() {
        let gate = ExitGate::default();
        assert!(!gate.hold(false, Some(0)), "nothing to stop");
        assert!(!gate.hold(true, Some(tauri::RESTART_EXIT_CODE)), "a restart cannot be held");
        assert!(gate.hold(true, None));
        assert!(!gate.hold(true, Some(0)), "the exit after the stop passes");
        assert!(!gate.hold(true, None));
    }

    #[test]
    fn only_the_main_window_calls_velm_and_gets_its_events() {
        assert!(check_caller("velm:connect-info", crate::shell::MAIN_LABEL).is_ok());
        let refused = check_caller("velm:connect-info", "chat-1").unwrap_err();
        assert_eq!(refused, crate::contract::OUTSIDE_MAIN_WINDOW);
        assert!(check_caller("velm:status", "chat-1").is_err());
        // The saves of Velm files (`velm_save_file`) too: no other window, overlays included.
        assert!(check_caller(crate::velm_save::CHANNEL, crate::shell::MAIN_LABEL).is_ok());
        for label in ["chat-1", "island-1", "dock-1", "pip-1"] {
            assert!(check_caller(crate::velm_save::CHANNEL, label).is_err(), "{label}");
        }
        assert!(check_caller("explorer:list", "chat-1").is_ok(), "other groups keep their rules");
        for channel in ["velm:changed", "velm:open-requested", "velm:flush-requested"] {
            assert!(main_window_only(channel), "{channel}");
        }
        assert!(!main_window_only("explorer:changed"));
    }

    /// A CSP for the whole shell (today `null`: each page has its own rule, `page_rule.rs`) must keep what the Velm
    /// pages under `/velm/` need, and the Tauri asset server gives their WebAssembly and JSON files the types the
    /// browser needs (instantiateStreaming).
    #[test]
    fn the_velm_pages_load_in_the_shell() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json is JSON");
        assert_eq!(config["build"]["frontendDist"], "./web/dist");
        let csp = &config["app"]["security"]["csp"];
        if let Some(policy) = csp.as_str() {
            for needed in ["'wasm-unsafe-eval'", "http://127.0.0.1:*", "frame-src 'self'"] {
                assert!(policy.contains(needed), "the shell CSP must allow {needed} for /velm/: {policy}");
            }
        } else {
            assert!(csp.is_null(), "{csp}");
        }
        let vite = include_str!("../web/vite.config.ts");
        assert!(vite.contains(r#"publicDir: resolve(repo, "src/renderer/public")"#), "/velm/ is served from there");
        use tauri::utils::mime_type::MimeType;
        assert_eq!(MimeType::parse(b"\0asm\x01\0\0\0", "/velm/vellum_web_bg.wasm"), "application/wasm");
        assert_eq!(MimeType::parse(b"{}", "/velm/codebot-velm.json"), "application/json");
        assert_eq!(MimeType::parse(b"export {}", "/velm/vellum_web.mjs"), "text/javascript");
    }
}
