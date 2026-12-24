//! More host settings of `TeamApiAdmin` for a client on another computer, after [`super::host_settings`]: the agent
//! memory limit (`route-agent-memory-limit.ts`), the memory review, the browsing memory, the prompt cache time, the
//! cache expiry compaction, the three Claude settings (`route-claude-user-setup.ts`, `route-claude-chrome.ts`,
//! `route-claude-compact-window.ts`), the advanced features, the browser switch and tab limit, the project file setting
//! (`route-project-scaffold.ts`), the host key rotation (`route-host-key-rotation.ts`) and the tables of the shared
//! folder (`route-shared-tables.ts`).
//!
//! Each route checks the role of the TS route, then calls the `host-admin:*` channel that the window of this computer
//! uses. The channel keeps the settings of this computer, so the settings page of another computer shows and saves
//! them. A capability is served only when its channels answer here.
//!
//! The key rotation only starts the rotation. The answer codec needs a `publicKey` text, so the answer is
//! `{ "publicKey": "" }`: it never holds key material. The client reads the new identity by itself.
//!
//! Not served here: `agent-access-v1` (its channel answers for the owner of this computer, not for the member who
//! asks, and it does not hide the agents that the member cannot see) and `machine-resources-v1` (the machine use and
//! its alerts are hidden in this app, `MACHINE_RESOURCES_SHOWN`).
use codebot_team::auth::TeamRole;
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::require_admin;
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, RouteServices, ServiceFailure};
use crate::texts::{is_fixed_source_text, text};

pub const MEMORY_LIMIT: &str = "agent-memory-limit-v1";
pub const MEMORY_REVIEW: &str = "memory-review-v1";
pub const BROWSING_MEMORY: &str = "browsing-memory-v1";
pub const PROMPT_CACHE_TTL: &str = "prompt-cache-ttl-v1";
/// Served with [`PROMPT_CACHE_TTL`]: the Pi provider reads the same setting.
pub const PROMPT_CACHE_TTL_PI: &str = "prompt-cache-ttl-pi-v1";
pub const CACHE_EXPIRY: &str = "cache-expiry-compaction-v1";
pub const CLAUDE_USER_SETUP: &str = "claude-user-setup-v1";
pub const CLAUDE_CHROME: &str = "claude-chrome-v1";
pub const CLAUDE_COMPACT_WINDOW: &str = "claude-compact-window-v1";
pub const ADVANCED_FEATURES: &str = "advanced-features-v1";
pub const BROWSER_SWITCH: &str = "browser-switch-v1";
pub const BROWSER_TAB_LIMIT: &str = "browser-tab-limit-v1";
pub const PROJECT_SCAFFOLD: &str = "project-scaffold-v1";
pub const KEY_ROTATION: &str = "host-key-rotation-v1";

const KEY_ROTATE: &str = "/v1/admin/host/key/rotate";
const ROTATE_CHANNEL: &str = "host-admin:rotate-host-key";

pub const SHARED_TABLES: &str = "shared-tables-v1";
const TABLES_LIST: &str = "/v1/admin/shared-tables/list";
const TABLES_DELETE: &str = "/v1/admin/shared-tables/delete";
const LIST_TABLES_CHANNEL: &str = "shared:list-tables";
const DELETE_TABLE_CHANNEL: &str = "shared:delete-table";

/// `BROWSER_AGENT_TAB_LIMIT_MIN`, `BROWSER_AGENT_TAB_LIMIT_MAX`.
const TAB_LIMIT_MIN: i64 = 1;
const TAB_LIMIT_MAX: i64 = 20;
/// The values of `isPromptCacheTtl`.
const PROMPT_CACHE_TTLS: &[&str] = &["1h", "5m"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    MemoryLimit,
    MemoryReview,
    BrowsingMemory,
    PromptCacheTtl,
    CacheExpiry,
    ClaudeUserSetup,
    ClaudeChrome,
    ClaudeCompactWindow,
    AdvancedFeatures,
    BrowserSwitch,
    BrowserTabLimit,
    ProjectScaffold,
}

/// One setting: its capability, its two routes and the two channels that it calls.
struct Setting {
    kind: Kind,
    capability: &'static str,
    settings: &'static str,
    update: &'static str,
    get: &'static str,
    set: &'static str,
    /// The settings route is open to every member (the TS route reads before it checks the role).
    members_read: bool,
}

const SETTINGS: [Setting; 12] = [
    Setting {
        kind: Kind::MemoryLimit,
        capability: MEMORY_LIMIT,
        settings: "/v1/admin/host/agent-memory-limit",
        update: "/v1/admin/host/agent-memory-limit/update",
        get: "host-admin:get-agent-memory-limit",
        set: "host-admin:set-agent-memory-limit",
        members_read: false,
    },
    Setting {
        kind: Kind::MemoryReview,
        capability: MEMORY_REVIEW,
        settings: "/v1/admin/host/memory-review",
        update: "/v1/admin/host/memory-review/update",
        get: "host-admin:get-memory-review",
        set: "host-admin:set-memory-review",
        members_read: false,
    },
    Setting {
        kind: Kind::BrowsingMemory,
        capability: BROWSING_MEMORY,
        settings: "/v1/admin/host/browsing-memory",
        update: "/v1/admin/host/browsing-memory/update",
        get: "host-admin:get-browsing-memory",
        set: "host-admin:set-browsing-memory",
        members_read: false,
    },
    Setting {
        kind: Kind::PromptCacheTtl,
        capability: PROMPT_CACHE_TTL,
        settings: "/v1/admin/host/prompt-cache-ttl",
        update: "/v1/admin/host/prompt-cache-ttl/update",
        get: "host-admin:get-prompt-cache-ttl",
        set: "host-admin:set-prompt-cache-ttl",
        members_read: false,
    },
    Setting {
        kind: Kind::CacheExpiry,
        capability: CACHE_EXPIRY,
        settings: "/v1/admin/host/cache-expiry-compaction",
        update: "/v1/admin/host/cache-expiry-compaction/update",
        get: "host-admin:get-cache-expiry-compaction",
        set: "host-admin:set-cache-expiry-compaction",
        members_read: false,
    },
    Setting {
        kind: Kind::ClaudeUserSetup,
        capability: CLAUDE_USER_SETUP,
        settings: "/v1/admin/host/claude-user-setup",
        update: "/v1/admin/host/claude-user-setup/update",
        get: "host-admin:get-claude-user-setup",
        set: "host-admin:set-claude-user-setup",
        members_read: false,
    },
    Setting {
        kind: Kind::ClaudeChrome,
        capability: CLAUDE_CHROME,
        settings: "/v1/admin/host/claude-chrome",
        update: "/v1/admin/host/claude-chrome/update",
        get: "host-admin:get-claude-chrome",
        set: "host-admin:set-claude-chrome",
        members_read: false,
    },
    Setting {
        kind: Kind::ClaudeCompactWindow,
        capability: CLAUDE_COMPACT_WINDOW,
        settings: "/v1/admin/host/claude-compact-window",
        update: "/v1/admin/host/claude-compact-window/update",
        get: "host-admin:get-claude-compact-window",
        set: "host-admin:set-claude-compact-window",
        members_read: false,
    },
    Setting {
        kind: Kind::AdvancedFeatures,
        capability: ADVANCED_FEATURES,
        settings: "/v1/host/advanced-features",
        update: "/v1/admin/host/advanced-features/update",
        get: "host-admin:get-advanced-features",
        set: "host-admin:set-advanced-feature",
        members_read: true,
    },
    Setting {
        kind: Kind::BrowserSwitch,
        capability: BROWSER_SWITCH,
        settings: "/v1/host/browser-switch",
        update: "/v1/admin/host/browser-switch/update",
        get: "host-admin:get-browser-switch",
        set: "host-admin:set-browser-switch",
        members_read: true,
    },
    Setting {
        kind: Kind::BrowserTabLimit,
        capability: BROWSER_TAB_LIMIT,
        settings: "/v1/host/browser-tab-limit",
        update: "/v1/admin/host/browser-tab-limit/update",
        get: "host-admin:get-browser-tab-limit",
        set: "host-admin:set-browser-tab-limit",
        members_read: true,
    },
    Setting {
        kind: Kind::ProjectScaffold,
        capability: PROJECT_SCAFFOLD,
        settings: "/v1/admin/host/project-scaffold",
        update: "/v1/admin/host/project-scaffold/update",
        get: "host-admin:get-project-scaffold",
        set: "host-admin:set-project-scaffold",
        members_read: false,
    },
];

/// The capabilities these routes serve with the installed app channels.
pub fn capabilities(services: &RouteServices) -> Vec<&'static str> {
    let mut served = Vec::new();
    let Some(app) = services.app.get() else { return served };
    for setting in &SETTINGS {
        if app.has(setting.get) && app.has(setting.set) {
            served.push(setting.capability);
            if setting.kind == Kind::PromptCacheTtl {
                served.push(PROMPT_CACHE_TTL_PI);
            }
        }
    }
    if app.has(ROTATE_CHANNEL) {
        served.push(KEY_ROTATION);
    }
    if app.has(LIST_TABLES_CHANNEL) && app.has(DELETE_TABLE_CHANNEL) {
        served.push(SHARED_TABLES);
    }
    served
}

/// The text of a refused request of a setting that this host does not serve.
fn unsupported(capability: &str) -> String {
    match capability {
        MEMORY_LIMIT => text("error.team.agentMemoryLimitUnsupported"),
        MEMORY_REVIEW => text("error.team.memoryReviewUnsupported"),
        BROWSING_MEMORY => text("error.team.browsingMemoryUnsupported"),
        PROMPT_CACHE_TTL => text("error.team.promptCacheTtlUnsupported"),
        CACHE_EXPIRY => text("error.team.cacheExpiryCompactionUnsupported"),
        CLAUDE_USER_SETUP => text("error.team.claudeUserSetupUnsupported"),
        CLAUDE_CHROME => text("error.team.claudeChromeUnsupported"),
        CLAUDE_COMPACT_WINDOW => text("error.team.claudeCompactWindowUnsupported"),
        PROJECT_SCAFFOLD => text("error.team.projectScaffoldUnsupported"),
        KEY_ROTATION => text("error.team.hostKeyRotationUnsupported"),
        SHARED_TABLES => text("error.team.sharedDataUnsupported"),
        // `error.advanced.*` is not in the generated texts of this crate.
        ADVANCED_FEATURES => "This server does not support the advanced features switches. Update the server.".into(),
        BROWSER_SWITCH => "This server does not support the browser switch. Update the server.".into(),
        _ => "This server does not support the browser tab limit. Update the server.".into(),
    }
}

fn failure(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn bad(message: &str) -> HttpError {
    HttpError::new(400, message)
}

/// A whole number of a JSON value (`Number.isSafeInteger`).
fn whole(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    let float = value.as_f64()?;
    (float.fract() == 0.0 && float.abs() <= 9_007_199_254_740_991.0).then_some(float as i64)
}

fn is_choice(snapshot: &Value, value: Option<i64>) -> bool {
    let Some(value) = value else { return false };
    snapshot
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| choices.iter().any(|choice| whole(Some(choice)) == Some(value)))
}

fn require_owner(request: &RouteRequest<'_>) -> Result<(), HttpError> {
    if request.member.role == TeamRole::Owner {
        Ok(())
    } else {
        Err(HttpError::new(403, text("error.team.ownerRequired")))
    }
}

/// The routes; `None` when no route matches.
pub async fn route_host_more(
    request: &RouteRequest<'_>,
    services: &RouteServices,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let served = capabilities(services);
    if request.path == KEY_ROTATE {
        let app = services.app.get().filter(|_| request.has(KEY_ROTATION) && served.contains(&KEY_ROTATION));
        let Some(app) = app else { return Err(bad(&unsupported(KEY_ROTATION))) };
        require_owner(request)?;
        request.body()?;
        return match app.call(ROTATE_CHANNEL, Value::Null).await {
            Ok(_) => Ok(Some(RouteAnswer::Json(200, json!({ "publicKey": "" })))),
            Err(ServiceFailure::Failed(message)) if is_fixed_source_text(&message) => Err(HttpError::new(409, message)),
            Err(other) => Err(failure(other)),
        };
    }
    if request.path == TABLES_LIST || request.path == TABLES_DELETE {
        let app = services.app.get().filter(|_| request.has(SHARED_TABLES) && served.contains(&SHARED_TABLES));
        let Some(app) = app else { return Err(bad(&unsupported(SHARED_TABLES))) };
        require_admin(request)?;
        let body = request.body()?;
        if request.path == TABLES_LIST {
            let tables = app.call(LIST_TABLES_CHANNEL, Value::Null).await.map_err(failure)?;
            return Ok(Some(RouteAnswer::Json(200, tables)));
        }
        return match app.call(DELETE_TABLE_CHANNEL, Value::Object(body)).await {
            Ok(_) => Ok(Some(RouteAnswer::Json(200, json!({})))),
            Err(ServiceFailure::Failed(message)) => Err(HttpError::new(409, message)),
            Err(other) => Err(failure(other)),
        };
    }
    let Some(setting) = SETTINGS.iter().find(|setting| request.path == setting.settings || request.path == setting.update)
    else {
        return Ok(None);
    };
    let app = services.app.get().filter(|_| request.has(setting.capability) && served.contains(&setting.capability));
    let Some(app) = app else { return Err(bad(&unsupported(setting.capability))) };
    if !setting.members_read {
        require_admin(request)?;
    }
    let body = request.body()?;
    if request.path == setting.settings {
        let value = app.call(setting.get, Value::Null).await.map_err(failure)?;
        return Ok(Some(RouteAnswer::Json(200, value)));
    }
    require_admin(request)?;
    update(request, app.as_ref(), setting, body).await.map(|value| Some(RouteAnswer::Json(200, value)))
}

/// The update route of a setting: the check of its body, then the channel.
async fn update(
    request: &RouteRequest<'_>,
    app: &dyn TeamAppCalls,
    setting: &Setting,
    body: Map<String, Value>,
) -> Result<Value, HttpError> {
    let save = |payload: Value| async move { app.call(setting.set, payload).await.map_err(failure) };
    let flag = |name: &str| body.get(name).and_then(Value::as_bool);
    match setting.kind {
        Kind::MemoryLimit | Kind::MemoryReview => {
            let (field, refused) = if setting.kind == Kind::MemoryLimit {
                ("limit", "Agent memory limit is required.")
            } else {
                ("interval", "Memory review interval is required.")
            };
            let wanted = whole(body.get(field));
            let current = app.call(setting.get, Value::Null).await.map_err(failure)?;
            if !is_choice(&current, wanted) {
                return Err(bad(refused));
            }
            save(json!(wanted)).await
        }
        Kind::BrowsingMemory => match flag("enabled") {
            Some(enabled) => save(json!(enabled)).await,
            None => Err(bad("Browsing memory setting is required.")),
        },
        Kind::PromptCacheTtl => match body.get("ttl").and_then(Value::as_str).filter(|ttl| PROMPT_CACHE_TTLS.contains(ttl)) {
            Some(ttl) => save(json!(ttl)).await,
            None => Err(bad("Prompt cache time is required.")),
        },
        Kind::CacheExpiry | Kind::ClaudeUserSetup | Kind::ClaudeChrome => {
            save(json!(body.get("enabled") == Some(&Value::Bool(true)))).await
        }
        Kind::ClaudeCompactWindow => {
            let tokens = body.get("tokens").filter(|tokens| tokens.is_number()).cloned().unwrap_or(Value::Null);
            save(tokens).await
        }
        Kind::AdvancedFeatures => {
            let change = json!({
                "feature": body.get("feature").cloned().unwrap_or(Value::Null),
                "enabled": body.get("enabled").cloned().unwrap_or(Value::Null),
            });
            app.call(setting.set, change).await.map_err(|refused| match refused {
                ServiceFailure::Input(_) => bad("The advanced feature change is not valid."),
                other => failure(other),
            })
        }
        Kind::BrowserSwitch => match flag("enabled") {
            Some(enabled) => save(json!(enabled)).await,
            None => Err(bad("The advanced feature change is not valid.")),
        },
        Kind::BrowserTabLimit => match whole(body.get("limit")).filter(|limit| (TAB_LIMIT_MIN..=TAB_LIMIT_MAX).contains(limit)) {
            Some(limit) => save(json!(limit)).await,
            None => Err(bad("The browser tab limit must be a whole number from 1 to 20.")),
        },
        Kind::ProjectScaffold => {
            // A new template folder needs the owner, then the channel checks the folder (`checkTemplateFolder`).
            let current = app.call(setting.get, Value::Null).await.map_err(failure)?;
            let changes = body.get("templateFolder").is_some_and(|wanted| Some(wanted) != current.get("templateFolder"));
            if changes {
                require_owner(request)?;
            }
            match save_scaffold(app, setting, body).await {
                Err(ServiceFailure::Input(_)) => Err(bad("A project file setting is required.")),
                Err(ServiceFailure::Failed(_)) if changes => Err(bad(&text("error.team.projectTemplateFolderInvalid"))),
                Err(other) => Err(failure(other)),
                Ok(saved) => Ok(saved),
            }
        }
    }
}

async fn save_scaffold(app: &dyn TeamAppCalls, setting: &Setting, body: Map<String, Value>) -> Result<Value, ServiceFailure> {
    app.call(setting.set, Value::Object(body)).await
}
