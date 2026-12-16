//! `app` (`IPC_ENDPOINTS.app`), owner CORE3-B (from CORE3). Electron: `src/main/ipc/app-handlers.ts`.
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
//!
//! The preference channels of the group are in `crate::app_prefs` (`RENDERER_METHODS`); the shell answers the window,
//! link and info channels. This module has the channels that read the stores of other parts, the setup, the remote
//! network route, the installed fonts and the external pages.
use super::{Context, Group};
use crate::agent_groups::Failure;
use crate::app_prefs::{self, Damage, Kind, Preference};
use crate::prefs::Prefs;
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(crate) mod fonts;
mod network;

/// `app:get-approval-automation`: `approvalAutomation.current()` (`app-handlers.ts`; the store is PREFS's
/// `prefs::approval`, the one that `agent:admin:update-settings` changes).
pub const GET_APPROVAL_AUTOMATION: &str = "app:get-approval-automation";
/// `app:get-sent-message-stats`: `service.readSentMessageStats()`, the main database's
/// `readSentMessageStats` (`{ firstSentAt, sentCount }` of the user's messages, routine runs not counted).
pub const GET_SENT_MESSAGE_STATS: &str = "app:get-sent-message-stats";
/// `app:save-setup`: `writeSetupState`, then `service.setPreferredProvider` and `initializeAgent()`.
pub const SAVE_SETUP: &str = "app:save-setup";
/// `app:setup-state` (event, every window): the setup that `defaultProvider.set` saved (`application-services.ts`).
pub const SETUP_STATE_EVENT: &str = "app:setup-state";
pub const GET_REMOTE_NETWORK_ROUTE: &str = "app:get-remote-network-route";
pub const SET_REMOTE_NETWORK_ROUTE: &str = "app:set-remote-network-route";
pub const LIST_INSTALLED_FONTS: &str = "app:list-installed-fonts";
pub const OPEN_EXTERNAL: &str = "app:open-external";
pub const OPEN_HTML_IN_BROWSER: &str = "app:open-html-in-browser";
/// `app:check-folder-access`: the folders (the app's data folder and the agents' working folders that the renderer
/// names) that the system refuses to the app (macOS privacy). The renderer shows a banner at the start for them.
pub const CHECK_FOLDER_ACCESS: &str = "app:check-folder-access";
/// The most folders that one `app:check-folder-access` call checks.
const FOLDER_CHECK_LIMIT: usize = 200;
/// `INPUT_LIMITS.htmlBrowserCopy`.
const HTML_BROWSER_COPY_LIMIT: usize = 4 * 1024 * 1024;
/// `sourceText("error.appUpdate.noServer")`.
const NO_UPDATE_SERVER: &str = "No update server is set. Enter the update server URL in Settings > Updates.";

pub const GROUP: Group = Group {
    name: "app",
    requests: &[
        "app:get-approval-automation",
        "app:get-sent-message-stats",
        "app:save-setup",
        "app:get-remote-network-route",
        "app:set-remote-network-route",
        "app:list-installed-fonts",
        "app:open-external",
        "app:open-html-in-browser",
        "app:check-folder-access",
    ],
    remote: &[],
    events: &["app:setup-state"],
    register,
};

/// `REMOTE_NETWORK_ROUTE_PREFERENCE_FILE` and `createRemoteNetworkRoutePreferenceStore`: `{ route }`, `codebot` by
/// default; a file of another version or route keeps the default.
pub static REMOTE_NETWORK_ROUTE: Kind = Kind {
    file: "codebot-remote-network-route-v1.json",
    default: || json!({ "route": "codebot" }),
    decode: |parsed| {
        let record = app_prefs::versioned(parsed, 1.0)?;
        let route = app_prefs::one_of(&network::ROUTES, record.get("route"))?;
        Some(json!({ "route": route }))
    },
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};

/// The route preference of the app (one per app, as Electron keeps one `PreferenceStore`).
struct NetworkRoute(Arc<Preference>);

/// The one route preference of the app (`remoteNetworkRoute`).
pub(super) fn network_route(context: &Context) -> Arc<Preference> {
    let shared = context.shared(|context| {
        NetworkRoute(Arc::new(Preference::new(&REMOTE_NETWORK_ROUTE, context.preferences.folder())))
    });
    Arc::clone(&shared.0)
}

/// What `app:open-external` needs to make the `report-problem` link (`feedbackFacts()`).
#[derive(Clone)]
struct Facts {
    version: Option<String>,
    packaged: bool,
}

fn register(registry: &mut Registry, context: &Context) {
    let prefs = Prefs::shared(context);
    registry.register(GET_APPROVAL_AUTOMATION, move |_call: Call| approval_automation(Arc::clone(&prefs)));
    let db = Arc::clone(&context.db);
    registry.register(GET_SENT_MESSAGE_STATS, move |_call: Call| sent_message_stats(Arc::clone(&db)));

    let folder = context.preferences.folder().to_path_buf();
    let services = context.services.clone();
    registry.register(SAVE_SETUP, move |call: Call| save_setup(folder.clone(), services.clone(), call.params));

    let route = network_route(context);
    let read = Arc::clone(&route);
    registry.register(GET_REMOTE_NETWORK_ROUTE, move |_call: Call| network::get_route(Arc::clone(&read)));
    let services = context.services.clone();
    registry.register(SET_REMOTE_NETWORK_ROUTE, move |call: Call| {
        network::set_route(Arc::clone(&route), services.clone(), call.params)
    });

    registry.register(LIST_INSTALLED_FONTS, |_call: Call| async { Ok::<_, RpcError>(json!(fonts::list().await)) });

    let services = context.services.clone();
    let facts = Facts { version: context.app_version.clone(), packaged: context.packaged };
    registry.register(OPEN_EXTERNAL, move |call: Call| open_external(services.clone(), facts.clone(), call.params));
    let services = context.services.clone();
    registry.register(OPEN_HTML_IN_BROWSER, move |call: Call| open_html_in_browser(services.clone(), call.params));
    let user_data = context.user_data.clone();
    registry.register(CHECK_FOLDER_ACCESS, move |call: Call| {
        let user_data = user_data.clone();
        async move {
            tokio::task::spawn_blocking(move || check_folder_access(&user_data, &call.params))
                .await
                .map_err(|error| RpcError::internal(format!("The folder check failed: {error}")))?
                .map_err(plain)
        }
    });
}

/// `app:check-folder-access({ folders })`: `{ blocked: [{ path, displayPath, cloud, appData, pane }] }`, the app's data
/// folder first. A missing folder is not listed (the agent's chat names it when the agent starts).
pub fn check_folder_access(user_data: &Path, params: &Value) -> Result<Value, String> {
    use codebot_runtime::folder_access::{self as access, FolderBlock};
    let folders = params.get("folders").and_then(Value::as_array).ok_or("Folders are required.")?;
    if folders.len() > FOLDER_CHECK_LIMIT || folders.iter().any(|folder| !folder.is_string()) {
        return Err("Invalid folders.".to_owned());
    }
    let home = access::home_dir();
    let data = user_data.to_string_lossy().into_owned();
    let mut seen = std::collections::HashSet::new();
    let mut blocked = Vec::new();
    let named = folders.iter().filter_map(Value::as_str).map(str::trim).filter(|folder| Path::new(folder).is_absolute());
    for (path, app_data) in std::iter::once((data.as_str(), true)).chain(named.map(|folder| (folder, false))) {
        if !seen.insert(path.to_owned()) || access::check_folder(Path::new(path)) != Err(FolderBlock::Blocked) {
            continue;
        }
        let pane = if access::privacy_settings_url(path, home.as_deref()) == access::FILES_AND_FOLDERS_URL {
            "mac-files-and-folders"
        } else {
            "mac-full-disk-access"
        };
        blocked.push(json!({
            "path": path,
            "displayPath": access::display_path(path, home.as_deref()),
            "cloud": access::is_cloud_folder(path),
            "appData": app_data,
            "pane": pane,
        }));
    }
    Ok(json!({ "blocked": blocked }))
}

/// `sendToRenderer(window, IPC_ENDPOINTS.app.setupState, state)` for every window: the owner of the local
/// `defaultProvider.set` (`provider-admin`) calls this after it saved the setup.
pub fn emit_setup_state(context: &Context, state: Value) {
    context.emit(SETUP_STATE_EVENT, state);
}

fn plain(text: impl Into<String>) -> RpcError {
    RpcError::from(Failure::plain(text.into()))
}

/// The file work runs off the runtime threads; the known agents come from the agent service.
async fn approval_automation(prefs: Arc<Prefs>) -> Result<Value, RpcError> {
    tokio::task::spawn_blocking(move || prefs.approval_automation())
        .await
        .map_err(|error| RpcError::internal(format!("The preference task failed: {error}")))?
        .map_err(crate::prefs::fail::Failure::into_rpc)
}

async fn sent_message_stats(db: Arc<MainDb>) -> Result<Value, RpcError> {
    tokio::task::spawn_blocking(move || db.call("db:threads.queries.sentMessageStats", &json!({})))
        .await
        .map_err(|error| RpcError::internal(format!("The database task failed: {error}")))?
        .map_err(|error| RpcError::internal(error.message))
}

/// `parseSetup` (`app-inputs.ts`): `{ preferredProvider, preferredModel }`, the model a known one or `null` (a
/// missing model is unknown, as `undefined` is in JavaScript).
pub fn parse_setup(input: &Value) -> Result<(String, Option<String>), String> {
    let record = input.as_object().ok_or("Setup input is required.")?;
    let provider = app_prefs::one_of(&app_prefs::AGENT_PROVIDERS, record.get("preferredProvider"))
        .ok_or("Unknown provider.")?;
    let model = match record.get("preferredModel") {
        Some(Value::Null) => None,
        model if app_prefs::is_agent_model(model) => model.and_then(Value::as_str).map(str::to_owned),
        _ => return Err("Unknown model.".to_owned()),
    };
    Ok((provider.to_owned(), model))
}

/// `writeSetupState(path, input)`: `{ version: 2, preferredProvider, preferredModel?, completedAt }` written at once;
/// the answer is `{ completed: true, ...input }`.
pub fn write_setup_state(folder: &Path, provider: &str, model: Option<&str>) -> Result<Value, String> {
    let mut stored = json!({ "version": 2, "preferredProvider": provider });
    if let Some(model) = model {
        stored["preferredModel"] = json!(model);
    }
    stored["completedAt"] = json!(codebot_os::machine::iso_time(std::time::SystemTime::now()));
    codebot_services::fsutil::write_atomically(&folder.join(app_prefs::SETUP_FILE), &format!("{stored}\n"), false)
        .map_err(|error| error.to_string())?;
    Ok(json!({ "completed": true, "preferredProvider": provider, "preferredModel": model }))
}

async fn save_setup(folder: PathBuf, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let (provider, model) = parse_setup(&params).map_err(plain)?;
    let (written_provider, written_model) = (provider.clone(), model.clone());
    let state =
        tokio::task::spawn_blocking(move || write_setup_state(&folder, &written_provider, written_model.as_deref()))
            .await
            .map_err(|error| RpcError::internal(format!("The setup write failed: {error}")))?
            .map_err(RpcError::internal)?;
    let agents = services.agents();
    agents.set_preferred_provider(&provider, model.as_deref()).await?;
    agents.initialize_agent().await?;
    Ok(state)
}

/// `parseExternalDestination` and `EXTERNAL_DESTINATIONS`: the page of a destination name, `None` for `download`
/// (the installer address of the update feed) and an error for another value.
pub fn external_destination(input: &Value, report_problem: impl FnOnce() -> String) -> Result<Option<String>, String> {
    let page = match input.as_str() {
        Some("agent-setup") => "https://github.com/ibrahimbisen/CodeBot/blob/main/docs/TROUBLESHOOTING.md",
        Some("opencode-install") => "https://opencode.ai/docs/",
        Some("opencode-auth") => "https://opencode.ai/auth",
        Some("claude-install") => "https://code.claude.com/docs",
        Some("hermes-install") => "https://hermes-agent.nousresearch.com/docs/getting-started/installation",
        Some("feedback" | "discord") => "https://github.com/ibrahimbisen/CodeBot/issues",
        Some("report-problem") => return Ok(Some(report_problem())),
        Some("changelog") => "https://github.com/ibrahimbisen/CodeBot/releases",
        Some("guides") => "https://github.com/ibrahimbisen/CodeBot/tree/main/docs",
        Some("github") => "https://github.com/ibrahimbisen/CodeBot",
        Some("grok-bot-export") => "https://x.ai/bot/pOUBH2kQK8CKvM7nW8stG",
        Some("mac-screen-recording") => {
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ScreenCapture"
        }
        Some("mac-full-disk-access") => codebot_runtime::folder_access::FULL_DISK_ACCESS_URL,
        Some("mac-files-and-folders") => codebot_runtime::folder_access::FILES_AND_FOLDERS_URL,
        Some("download") => return Ok(None),
        _ => return Err("Unknown external destination.".to_owned()),
    };
    Ok(Some(page.to_owned()))
}

/// `bugReportFormUrl(feedbackFacts())`: the bug form with the platform, the version and the system.
fn report_problem_url(facts: &Facts) -> String {
    use codebot_runtime::tools::net::feedback::{BugDetails, FeedbackFacts, bug_report_form_url};
    let platform = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "Linux",
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let system = fonts::system_version().unwrap_or_default();
    let facts = FeedbackFacts {
        platform: platform.to_owned(),
        version: facts.version.clone().filter(|version| !version.is_empty()),
        os: Some(format!("{platform} {system} ({arch})")),
        built_from_source: !facts.packaged,
        host: None,
    };
    bug_report_form_url(&facts, &BugDetails::default())
}

async fn open_external(services: AppServices, facts: Facts, params: Value) -> Result<Value, RpcError> {
    let page = external_destination(&params, || report_problem_url(&facts)).map_err(plain)?;
    let shell = services.shell();
    let link = match page {
        Some(page) => page,
        None => shell.installer_download_url().await.ok_or_else(|| plain(NO_UPDATE_SERVER))?,
    };
    shell.open_link(&link).await?;
    Ok(Value::Null)
}

/// `stringPayload("HTML", INPUT_LIMITS.htmlBrowserCopy)` (`requireString`).
pub fn html_input(input: &Value) -> Result<&str, String> {
    let html = input.as_str().filter(|text| !text.trim_matches(app_prefs::js_space).is_empty());
    let html = html.ok_or("HTML is required.")?;
    if app_prefs::js_length(html) > HTML_BROWSER_COPY_LIMIT {
        return Err("HTML is too long.".to_owned());
    }
    Ok(html)
}

async fn open_html_in_browser(services: AppServices, params: Value) -> Result<Value, RpcError> {
    let html = html_input(&params).map_err(plain)?;
    services.shell().open_html_in_browser(html).await?;
    Ok(Value::Null)
}

#[cfg(test)]
mod tests;
