//! `auth` (`IPC_ENDPOINTS.auth`), owner AUTH. Electron: `src/main/ipc/account-handlers.ts`, and the account of
//! `src/main/application-services.ts` (`createCentralAuthManager`, `centralAuth.initialize()` at the start) and of
//! `src/main/index.ts` (`forwardCentralAuth`, `forwardOwnerTransfersChanged`).
//!
//! The account is `codebot_account::Account`: it answers the `auth:*` channels, sends `auth:event` and
//! `auth:owner-transfers-changed` to the app windows, and is the shared `CentralAuth` of the other groups
//! (`context.services.account()`; its state changes are `changed` events on `context.services.account_events()`).
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, MAC_SECURE_STORAGE_UNAVAILABLE};
use codebot_account::cipher::AppSessionCipher;
use codebot_account::ports::{ServicesBrowser, ServicesHost};
use codebot_account::profile_refresh::PROFILE_REFRESH_TEARDOWN_ORDER;
use codebot_account::rpc::AUTH_EVENT;
use codebot_account::{Account, AccountConfig};
use codebot_app_services::MAIN_WINDOW_FOCUS;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "auth",
    requests: &[
        "auth:get-state",
        "auth:retry",
        "auth:sign-in",
        "auth:cancel-sign-in",
        "auth:password-sign-in",
        "auth:get-service-settings",
        "auth:set-service-url",
        "auth:check-service-url",
        "auth:update-name",
        "auth:update-avatar",
        "auth:update-chat-color",
        "auth:create-mobile-connect",
        "auth:cancel-mobile-connect",
        "auth:get-mobile-connect-link",
        "auth:create-mobile-connect-link",
        "auth:revoke-mobile-connect-link",
        "auth:list-mobile-connected-devices",
        "auth:list-account-sessions",
        "auth:revoke-account-session",
        "auth:revoke-mobile-connected-device",
        "auth:logout",
        "auth:company-sign-in:get",
        "auth:company-sign-in:test",
        "auth:company-sign-in:cancel-test",
        "auth:company-sign-in:set-enabled",
        "auth:company-sign-in:remove",
        "auth:company-sign-in:create-scim-token",
        "auth:company-sign-in:revoke-scim-token",
        "auth:list-owner-transfers",
        "auth:accept-owner-transfer",
        "auth:decline-owner-transfer",
        "auth:create-server-claim",
        "auth:refresh-servers",
    ],
    remote: &[],
    events: &["auth:event", "auth:owner-transfers-changed"],
    register,
};

/// Electron's `signInPageOpener` deletes `CODEBOT_E2E_SIGN_IN_PAGE_FILE` after reading it (child processes do not get
/// it). The shell's `main()` calls this while the process has one thread; the account then uses the value taken.
pub use codebot_account::take_sign_in_page_file;

/// `TEARDOWN_ORDER.centralAuth` of `src/main/application-services.ts`.
const TEARDOWN_ORDER: f64 = 115.0;

/// Electron's `forwardCentralAuth(state)`: the account change goes to the other services first (SRV2 and SRV1 hang the
/// host and remote server effects on `account_events()` "changed"), then `auth:event` to the app windows (the chat
/// windows and the main window); `forwardOwnerTransfersChanged()` goes to the main window only. The profile is read
/// again every 15 minutes while the main window has the focus (the shell's `mainWindowFocus`).
fn register(registry: &mut Registry, context: &Context) {
    let mut config = AccountConfig::from_env(context.user_data.clone(), context.packaged);
    config.cipher = Some(Arc::new(AppSessionCipher::from_cipher(context.cipher(MAC_SECURE_STORAGE_UNAVAILABLE))));
    let account = Account::new(config);
    let windows = context.clone();
    account.set_emitter(Arc::new(move |event: &str, payload: Value| {
        if event == AUTH_EVENT {
            windows.services.account_events().publish("changed", &json!([payload]));
            windows.emit(event, payload);
        } else {
            windows.emit_to_main_window(event, payload);
        }
    }));
    account.set_host(Arc::new(ServicesHost(context.services.clone())));
    account.set_opener(Arc::new(ServicesBrowser(context.services.clone())));
    let servers = context.services.clone();
    account.set_refresh_servers(Arc::new(move || {
        let servers = servers.clone();
        tokio::spawn(async move { servers.servers().request_directory_refresh().await });
    }));
    let transfers = Arc::clone(&account);
    context
        .services
        .server_events()
        .subscribe(move |name, _| {
            if name == "directoryInvalidated" {
                transfers.owner_transfers_changed();
            }
        })
        .keep();
    let focus = account.profile_refresh().clone();
    context
        .services
        .shell_events()
        .subscribe(move |name, args| {
            if name == MAIN_WINDOW_FOCUS {
                focus.main_window_focus(args.get(0).and_then(Value::as_bool).unwrap_or(false));
            }
        })
        .keep();
    context.services.install_account(Arc::new(account.central_auth().clone()));
    crate::agent_feedback::keep_central_auth(context, account.central_auth());
    codebot_account::register(registry, &account);
    account.start();
    let refresh = account.profile_refresh().clone();
    context.on_shutdown(PROFILE_REFRESH_TEARDOWN_ORDER, "account profile refresh", move || async move { refresh.stop() });
    context.on_shutdown(TEARDOWN_ORDER, "the account runtime", move || async move { account.stop().await });
}

#[cfg(test)]
mod tests {
    //! The account in the app's core: the renderer's first `auth:get-state` (the app leaves "Connecting…" on it) is
    //! answered over the line protocol by the installed account, the same one the other groups read from
    //! `services.account()`, and each state change reaches `account_events()` before `auth:event` reaches the windows.
    use super::GROUP;
    use crate::{Services, ServicesConfig};
    use codebot_bridge::server::{ServerConfig, serve};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;

    async fn next<R: tokio::io::AsyncBufRead + Unpin>(lines: &mut tokio::io::Lines<R>) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.expect("timeout").unwrap().expect("closed");
        serde_json::from_str(&line).unwrap()
    }

    #[test]
    fn the_lists_are_those_of_the_account_crate() {
        assert_eq!(GROUP.requests, codebot_account::rpc::RENDERER_METHODS);
        assert_eq!(GROUP.events, codebot_account::rpc::RENDERER_EVENTS);
    }

    #[tokio::test]
    async fn the_first_get_state_is_answered_by_the_shared_account() {
        if std::env::var_os(codebot_account::settings::ENVIRONMENT_VARIABLE).is_some() {
            return; // A fixed account service address: not this test's case (no service is called here).
        }
        let folder = tempfile::tempdir().unwrap();
        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let windows = Arc::clone(&order);
        let mut config = ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf());
        config.app_events = Some(Arc::new(move |event: String, payload: Value| {
            if event == "auth:event" {
                windows.lock().unwrap().push(format!("window {payload}"));
            }
        }));
        let services = Services::register_with(config);
        let hub = Arc::clone(&order);
        let _changed = services.background.services.account_events().subscribe(move |name, args| {
            if name == "changed" {
                hub.lock().unwrap().push(format!("{name} {}", args[0]));
            }
        });
        let shared = services.background.services.account();

        let (client, server_side) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(server_side);
        let stop = CancellationToken::new();
        let server = tokio::spawn(serve(BufReader::new(read), write, services.registry, ServerConfig::default(), stop.clone()));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        assert_eq!(next(&mut lines).await["event"], "$/ready");
        let mut state = Value::Null;
        for id in 1..=50 {
            let frame = json!({ "id": id, "method": "auth:get-state", "params": null });
            client_write.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
            let reply = next(&mut lines).await;
            assert_eq!(reply["id"], id, "{reply}");
            state = reply["result"].clone();
            if state["status"] != "loading" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // The built-in account service address and no stored session: signed out at once, nothing is fetched.
        assert_eq!(state, json!({ "status": "signed_out" }));
        assert_eq!(shared.get_state().await.unwrap(), state, "services.account() is the installed account");
        assert!(!shared.has_session().await);
        let frame = json!({ "id": 99, "method": "auth:get-service-settings", "params": null });
        client_write.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
        let reply = next(&mut lines).await;
        assert_eq!(reply["result"], json!({ "url": codebot_account::settings::DEFAULT_URL, "fixedByEnvironment": false }), "{reply}");
        let settled: Vec<String> = order.lock().unwrap().iter().filter(|line| !line.contains(r#""loading""#)).cloned().collect();
        assert_eq!(
            settled,
            [r#"changed {"status":"signed_out"}"#.to_owned(), r#"window {"status":"signed_out"}"#.to_owned()],
            "forwardCentralAuth: the services first, then the windows"
        );
        stop.cancel();
        let _ = server.await;
        services.background.shutdown().await;
    }
}
