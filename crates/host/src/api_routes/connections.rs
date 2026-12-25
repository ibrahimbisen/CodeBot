//! The connections of this computer for an owner or admin on another computer: GitHub, Slack, Discord, Telegram,
//! WhatsApp and the password managers (`route-connectors.ts`, `route-discord-access.ts`, `route-whatsapp-*.ts`,
//! `route-bitwarden-connector.ts`, `route-onepassword-connector.ts`, `route-password-managers.ts`).
//! A page of a sign-in opens on the computer of the person and not on this one: the `:app.` channels give its address.
use codebot_runtime::redaction::redact_text;
use serde_json::{Map, Value, json};

use super::features::{Feature, Rule};
use super::js_slice;

const ERROR_LIMIT: usize = 2_000;
const SERVER_URL_LIMIT: usize = 2_048;
const SIGN_IN_URL_LIMIT: usize = 8_192;
const VAULT_LIMIT: usize = 500;
const VAULT_NAME_LIMIT: usize = 1_024;

const BITWARDEN: &str = "bitwarden-connector-v1";
const ONEPASSWORD: &str = "onepassword-connector-v1";
const PASSWORD_MANAGERS: &str = "password-managers-v1";

type Routes = &'static [(&'static str, &'static str)];

const fn feature(capability: &'static str, routes: Routes) -> Feature {
    Feature { capability, unsupported: "error.team.connectorsUnsupported", rule: Rule::Admin, refused: 400, routes }
}

pub(super) const FEATURES: &[Feature] = &[
    feature(
        "connectors-v1",
        &[
            ("/v1/admin/connectors/github/status", "github-connector:app.status"),
            ("/v1/admin/connectors/github/connect", "github-connector:app.connect"),
            ("/v1/admin/connectors/github/cancel", "github-connector:app.cancel"),
            ("/v1/admin/connectors/github/disconnect", "github-connector:app.disconnect"),
            ("/v1/admin/connectors/github/repositories", "github-connector:host-repositories"),
            ("/v1/admin/connectors/messaging/overview", "messaging:host-overview"),
            ("/v1/admin/connectors/messaging/connect", "messaging:app.connectPage"),
            ("/v1/admin/connectors/messaging/complete", "messaging:app.completePage"),
            ("/v1/admin/connectors/messaging/disconnect", "messaging:host-disconnect"),
            ("/v1/admin/connectors/messaging/reconnect", "messaging:app.reconnectPage"),
            ("/v1/admin/connectors/messaging/enabled", "messaging:host-set-enabled"),
            ("/v1/admin/connectors/messaging/orchestrator", "messaging:host-add-orchestrator"),
        ],
    ),
    Feature {
        unsupported: "error.team.discordAccessUnsupported",
        ..feature(
            "discord-access-v1",
            &[
                ("/v1/admin/connectors/discord/access", "messaging:host-get-discord-access"),
                ("/v1/admin/connectors/discord/roles", "messaging:host-list-discord-roles"),
                ("/v1/admin/connectors/discord/access/update", "messaging:host-set-discord-access"),
            ],
        )
    },
    feature(
        "whatsapp-connector-v1",
        &[
            ("/v1/admin/connectors/whatsapp/overview", "messaging:host-get-whatsapp-overview"),
            ("/v1/admin/connectors/whatsapp/link/start", "messaging:host-start-whatsapp-link"),
            ("/v1/admin/connectors/whatsapp/link/state", "messaging:host-get-whatsapp-link-state"),
            ("/v1/admin/connectors/whatsapp/link/cancel", "messaging:host-cancel-whatsapp-link"),
            ("/v1/admin/connectors/whatsapp/disconnect", "messaging:host-disconnect-whatsapp-number"),
            ("/v1/admin/connectors/whatsapp/reconnect", "messaging:host-reconnect-whatsapp-number"),
            ("/v1/admin/connectors/whatsapp/enabled", "messaging:host-set-whatsapp-enabled"),
            ("/v1/admin/connectors/whatsapp/orchestrator", "messaging:host-add-whatsapp-orchestrator"),
            ("/v1/admin/connectors/whatsapp/groups", "messaging:host-list-whatsapp-groups"),
            ("/v1/admin/connectors/whatsapp/senders/add", "messaging:host-add-whatsapp-sender"),
            ("/v1/admin/connectors/whatsapp/senders/remove", "messaging:host-remove-whatsapp-sender"),
            ("/v1/admin/connectors/whatsapp/requests/answer", "messaging:host-answer-whatsapp-request"),
            ("/v1/admin/connectors/whatsapp/own-number", "messaging:host-set-whatsapp-own-number"),
        ],
    ),
    feature(
        "whatsapp-read-only-v1",
        &[
            (READ_ONLY, "messaging:host-get-whatsapp-overview"),
            ("/v1/admin/connectors/whatsapp/read-only/update", "messaging:host-set-whatsapp-sender-read-only"),
        ],
    ),
    feature(
        "whatsapp-status-reactions-v1",
        &[
            (STATUS_REACTIONS, "messaging:host-get-whatsapp-overview"),
            ("/v1/admin/connectors/whatsapp/status-reactions/update", "messaging:host-set-whatsapp-status-reactions"),
        ],
    ),
    feature(
        "whatsapp-working-message-v1",
        &[
            (WORKING_MESSAGE, "messaging:host-get-whatsapp-overview"),
            ("/v1/admin/connectors/whatsapp/working-message/update", "messaging:host-set-whatsapp-working-message"),
        ],
    ),
    feature(
        BITWARDEN,
        &[
            ("/v1/admin/connectors/bitwarden/status", "bitwarden-connector:host-status"),
            ("/v1/admin/connectors/bitwarden/connect", "bitwarden-connector:host-connect"),
            ("/v1/admin/connectors/bitwarden/disconnect", "bitwarden-connector:host-disconnect"),
        ],
    ),
    feature(
        ONEPASSWORD,
        &[
            ("/v1/admin/connectors/onepassword/status", "onepassword-connector:app.status"),
            ("/v1/admin/connectors/onepassword/connect", "onepassword-connector:host-connect-with-token"),
            ("/v1/admin/connectors/onepassword/disconnect", "onepassword-connector:host-disconnect"),
        ],
    ),
    feature(
        PASSWORD_MANAGERS,
        &[
            ("/v1/admin/password-managers/list", "password-managers:host-list"),
            ("/v1/admin/password-managers/connect", "password-managers:host-connect"),
            ("/v1/admin/password-managers/cancel", "password-managers:host-cancel"),
            ("/v1/admin/password-managers/disconnect", "password-managers:host-disconnect"),
        ],
    ),
];

const READ_ONLY: &str = "/v1/admin/connectors/whatsapp/read-only";
const STATUS_REACTIONS: &str = "/v1/admin/connectors/whatsapp/status-reactions";
const WORKING_MESSAGE: &str = "/v1/admin/connectors/whatsapp/working-message";

/// What the other computer gets of an answer of the app.
pub(super) fn wire(capability: &str, path: &str, answer: Value) -> Value {
    match (capability, answer) {
        (BITWARDEN, status) => bitwarden(&status),
        (ONEPASSWORD, status) => onepassword(&status),
        (PASSWORD_MANAGERS, Value::Array(managers)) => {
            json!({ "managers": managers.into_iter().map(password_manager).collect::<Vec<_>>() })
        }
        (PASSWORD_MANAGERS, status) => password_manager(status),
        (_, overview) if path == READ_ONLY => numbers(&overview, "readOnly", read_only),
        (_, overview) if path == STATUS_REACTIONS => numbers(&overview, "statusReactions", |number| is_on(number, "statusReactions")),
        (_, overview) if path == WORKING_MESSAGE => numbers(&overview, "workingMessage", |number| is_on(number, "workingMessage")),
        (_, answer) => answer,
    }
}

/// The reason of a failed sign-in can have the text of a program of this computer.
fn reason(status: &Value) -> Value {
    status["error"].as_str().map_or(Value::Null, |text| json!(js_slice(&redact_text(text), ERROR_LIMIT)))
}

fn vault_names(status: &Value) -> Vec<String> {
    let names = status["vaultNames"].as_array().into_iter().flatten().filter_map(Value::as_str);
    names.take(VAULT_LIMIT).map(|name| js_slice(name, VAULT_NAME_LIMIT)).collect()
}

fn bitwarden(status: &Value) -> Value {
    let state = if status["connecting"] == true {
        "connecting"
    } else if status["connected"] == true {
        "connected"
    } else {
        "disconnected"
    };
    let server_url = status["serverUrl"].as_str().map(|url| js_slice(url, SERVER_URL_LIMIT));
    json!({ "state": state, "serverUrl": server_url, "error": reason(status) })
}

/// The accounts and the setup of 1Password stay on this computer.
fn onepassword(status: &Value) -> Value {
    let state = status["state"].as_str().filter(|state| *state != "choose-account").unwrap_or("disconnected");
    let connected = state == "connected";
    json!({
        "state": state,
        "vaultNames": if connected { vault_names(status) } else { Vec::new() },
        "loginCount": if connected { &status["loginCount"] } else { &Value::Null },
        "error": reason(status),
    })
}

fn password_manager(mut status: Value) -> Value {
    if status["signInUrl"].as_str().is_some_and(|url| url.encode_utf16().count() > SIGN_IN_URL_LIMIT) {
        status["signInUrl"] = Value::Null;
    }
    status["vaultNames"] = json!(vault_names(&status));
    status["error"] = reason(&status);
    status
}

fn numbers(overview: &Value, field: &str, value: impl Fn(&Value) -> Value) -> Value {
    let number = |account: &Value| {
        Map::from_iter([("workspaceId".to_owned(), account["workspaceId"].clone()), (field.to_owned(), value(account))])
    };
    json!({ "numbers": overview["accounts"].as_array().into_iter().flatten().map(number).collect::<Vec<_>>() })
}

fn read_only(account: &Value) -> Value {
    let senders = account["allowedSenders"].as_array().into_iter().flatten();
    senders.filter(|sender| sender["readOnly"] == true).map(|sender| sender["id"].clone()).collect()
}

/// A setting that is on until a person switches it off.
fn is_on(account: &Value, field: &str) -> Value {
    json!(account[field] != false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_manager_shows_its_state_and_no_account_of_this_computer() {
        let status = json!({
            "state": "choose-account", "accounts": [{ "email": "ann@example.invalid" }], "setup": { "cli": "ready" },
            "vaultNames": ["Private"], "loginCount": 3, "error": null,
        });
        let shown = json!({ "state": "disconnected", "vaultNames": [], "loginCount": null, "error": null });
        assert_eq!(wire(ONEPASSWORD, "", status), shown);
        let long = "x".repeat(VAULT_NAME_LIMIT + 5);
        let names: Vec<&str> = std::iter::repeat_n(long.as_str(), VAULT_LIMIT + 1).collect();
        let connected = wire(ONEPASSWORD, "", json!({ "state": "connected", "vaultNames": names, "loginCount": 3 }));
        assert_eq!((&connected["state"], &connected["loginCount"]), (&json!("connected"), &json!(3)));
        assert_eq!(connected["vaultNames"].as_array().map(Vec::len), Some(VAULT_LIMIT));
        assert_eq!(connected["vaultNames"][0].as_str().map(str::len), Some(VAULT_NAME_LIMIT));

        let bitwarden = |status: Value| wire(BITWARDEN, "", status);
        let base = json!({ "connected": true, "connecting": true, "serverUrl": "https://vault.example", "error": null });
        assert_eq!(bitwarden(base)["state"], "connecting");
        assert_eq!(bitwarden(json!({ "connected": true, "connecting": false }))["state"], "connected");
        assert_eq!(bitwarden(json!({})), json!({ "state": "disconnected", "serverUrl": null, "error": null }));

        let page = "https://account.example/".to_owned() + &"x".repeat(SIGN_IN_URL_LIMIT);
        let list = json!([{ "manager": "protonpass", "signInUrl": page, "vaultNames": [], "error": "x".repeat(3_000) }]);
        let shown = &wire(PASSWORD_MANAGERS, "", list)["managers"][0];
        assert_eq!((&shown["manager"], &shown["signInUrl"]), (&json!("protonpass"), &Value::Null));
        assert_eq!(shown["error"].as_str().map(str::len), Some(ERROR_LIMIT));
    }

    #[test]
    fn a_setting_of_a_whatsapp_number_is_on_until_a_person_switches_it_off() {
        let overview = json!({ "connections": [], "accounts": [
            { "workspaceId": "one", "allowedSenders": [{ "id": "a", "readOnly": true }, { "id": "b" }], "statusReactions": false },
            { "workspaceId": "two", "allowedSenders": [] },
        ] });
        let list = |path: &str| wire("whatsapp", path, overview.clone())["numbers"].clone();
        assert_eq!(list(READ_ONLY), json!([{ "workspaceId": "one", "readOnly": ["a"] }, { "workspaceId": "two", "readOnly": [] }]));
        assert_eq!(
            list(STATUS_REACTIONS),
            json!([{ "workspaceId": "one", "statusReactions": false }, { "workspaceId": "two", "statusReactions": true }])
        );
        assert_eq!(list(WORKING_MESSAGE)[0], json!({ "workspaceId": "one", "workingMessage": true }));
        assert_eq!(wire("whatsapp", "/v1/admin/connectors/whatsapp/overview", overview.clone()), overview);
    }
}
