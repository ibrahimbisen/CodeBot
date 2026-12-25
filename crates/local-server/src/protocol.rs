//! The lines between the desktop app and its local server child (`src/main/local-server-child.ts`), byte for byte.
//!
//! Child to desktop app (the child's stdout, one line each, `\n` at the end):
//! - `CODEBOT_LOCAL_SERVER_READY {serverId, serverName, apiUrl, fingerprint, publicKey, ownerMemberId}` once the Team API
//!   listens ([`format_ready`]);
//! - `CODEBOT_LOCAL_SERVER_WORKING [AgentSummary, ...]` when the working agents change ([`format_working`]);
//! - `CODEBOT_LOCAL_SERVER_REQUEST members` ([`format_members_request`]);
//! - `CODEBOT_LOCAL_SERVER_REQUEST marketplace {id, method, path, download, body?}` ([`format_marketplace_request`]).
//!
//! Desktop app to child (the control input: stdin, or descriptor 3 on Windows; JSON per line, [`parse_command`]):
//! `publish` (with the machine token and, not in the TypeScript app, the address of the page that the app lends for the
//! connections: `pages`), `unpublish`, `members` (the account directory), `members-unavailable` and `marketplace` (the
//! answer to one request, by id).
//!
//! JSON text is written as `JSON.stringify` writes it (`codebot_team::js::stringify`: key order, numbers, escapes) and
//! read as `JSON.parse` reads it (`codebot_line_json`: a lone surrogate escape becomes U+FFFD).
use codebot_team::js::{js_trim, stringify};
use codebot_team_webrtc::relay::RelayAddress;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// `LOCAL_SERVER_OWNER_USERNAME`: the user name of the owner of a server on this computer.
pub const OWNER_USERNAME: &str = "owner";
/// `LOCAL_SERVER_READY_PREFIX`.
pub const READY_PREFIX: &str = "CODEBOT_LOCAL_SERVER_READY ";
/// `LOCAL_SERVER_MEMBERS_REQUEST`.
pub const MEMBERS_REQUEST: &str = "CODEBOT_LOCAL_SERVER_REQUEST members";
/// `LOCAL_SERVER_WORKING_PREFIX`.
pub const WORKING_PREFIX: &str = "CODEBOT_LOCAL_SERVER_WORKING ";
/// `LOCAL_SERVER_MARKETPLACE_REQUEST_PREFIX`.
pub const MARKETPLACE_REQUEST_PREFIX: &str = "CODEBOT_LOCAL_SERVER_REQUEST marketplace ";
/// `LOCAL_SERVER_WORKING_DELAY_MS`: the working agents are read this long after the first agent event.
pub const WORKING_DELAY: Duration = Duration::from_millis(100);
/// `LOCAL_SERVER_MEMBERS_TIMEOUT_MS`.
pub const MEMBERS_TIMEOUT: Duration = Duration::from_millis(30_000);
/// `LOCAL_SERVER_MARKETPLACE_TIMEOUT_MS`.
pub const MARKETPLACE_TIMEOUT: Duration = Duration::from_millis(60_000);
/// `LOCAL_SERVER_CONTROL_FD`: the control input on Windows.
pub const CONTROL_FD: i32 = 3;
/// `error.team.requestFailed` (packages/i18n/src/messages/en/error/team.ts).
pub const TEXT_REQUEST_FAILED: &str = "Request failed.";
/// `membersUnavailable()`.
pub const TEXT_MEMBERS_UNAVAILABLE: &str = "The desktop app did not read the account directory.";
/// The start fails without these (`startLocalServerChild`).
pub const TEXT_NO_IDENTITY: &str = "The local server has no identity or API address.";
/// `error.app.remoteIdentityUnavailable` (packages/i18n/src/messages/en/error/app.ts): publish without an identity.
pub const TEXT_IDENTITY_UNAVAILABLE: &str = "The remote host identity is unavailable.";

/// `LOCAL_SERVER_ENVIRONMENT`: the variables the desktop app gives its child.
pub mod env {
    pub const CHILD: &str = "CODEBOT_LOCAL_SERVER_CHILD";
    pub const AGENT_ROOT: &str = "CODEBOT_LOCAL_SERVER_ROOT";
    pub const NAME: &str = "CODEBOT_LOCAL_SERVER_NAME";
    pub const SECRET: &str = "CODEBOT_LOCAL_SERVER_SECRET";
    pub const RUNTIME_ROOT: &str = "CODEBOT_LOCAL_SERVER_RUNTIMES";
    /// `Object.values(LOCAL_SERVER_ENVIRONMENT)`, in that order.
    pub const ALL: [&str; 5] = [CHILD, AGENT_ROOT, NAME, SECRET, RUNTIME_ROOT];
}

/// The values of the five variables as the process had them (before they are removed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildVariables {
    pub child: Option<String>,
    pub agent_root: Option<String>,
    pub name: Option<String>,
    pub secret: Option<String>,
    pub runtime_root: Option<String>,
}

impl ChildVariables {
    /// Reads the five variables with `read` (a missing variable is `None`).
    pub fn read(read: impl Fn(&str) -> Option<String>) -> Self {
        Self {
            child: read(env::CHILD),
            agent_root: read(env::AGENT_ROOT),
            name: read(env::NAME),
            secret: read(env::SECRET),
            runtime_root: read(env::RUNTIME_ROOT),
        }
    }
}

/// `LocalServerChildEnvironment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildEnvironment {
    pub agent_root: String,
    pub server_name: String,
    pub owner_secret: String,
    pub runtime_root: Option<String>,
}

/// The decision of `takeLocalServerChildEnvironment(environment, userDataDirectory)` (the caller removes the five
/// variables in every case): a child needs `CODEBOT_LOCAL_SERVER_CHILD=1`, a data folder, an absolute agent root, a
/// name and a secret (root, name and runtime root are trimmed, the secret is not). `windows`: the path rules of
/// Node's `path.isAbsolute` on Windows.
pub fn child_environment(variables: &ChildVariables, user_data: &str, windows: bool) -> Option<ChildEnvironment> {
    let trimmed = |value: &Option<String>| value.as_deref().map(js_trim).unwrap_or_default().to_owned();
    let agent_root = trimmed(&variables.agent_root);
    let server_name = trimmed(&variables.name);
    let owner_secret = variables.secret.clone().unwrap_or_default();
    let runtime_root = trimmed(&variables.runtime_root);
    if variables.child.as_deref() != Some("1")
        || user_data.is_empty()
        || !is_absolute(&agent_root, windows)
        || server_name.is_empty()
        || owner_secret.is_empty()
    {
        return None;
    }
    let runtime_root = is_absolute(&runtime_root, windows).then_some(runtime_root);
    Some(ChildEnvironment { agent_root, server_name, owner_secret, runtime_root })
}

/// Node's `path.isAbsolute` (`path.posix` or `path.win32`).
pub fn is_absolute(path: &str, windows: bool) -> bool {
    let bytes = path.as_bytes();
    if !windows {
        return bytes.first() == Some(&b'/');
    }
    let separator = |byte: Option<&u8>| matches!(byte, Some(b'/' | b'\\'));
    separator(bytes.first())
        || (bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && separator(bytes.get(2)))
}

/// `app.commandLine.getSwitchValue("user-data-dir").trim()`: Chromium's switch rules. Switches start with `--` or `-`
/// (and `/` on Windows, where names are compared without case); the value follows `=` (none: empty); the last one
/// counts; a bare `--` ends the switches. `args` are the arguments after the program.
pub fn user_data_switch(args: impl IntoIterator<Item = String>, windows: bool) -> String {
    let mut value = String::new();
    for arg in args {
        if arg == "--" {
            break;
        }
        let prefix = if arg.starts_with("--") {
            2
        } else if arg.starts_with('-') || (windows && arg.starts_with('/')) {
            1
        } else {
            continue;
        };
        if arg.len() <= prefix {
            continue;
        }
        let rest = &arg[prefix..];
        let (name, switch_value) = rest.split_once('=').unwrap_or((rest, ""));
        let matches = if windows { name.eq_ignore_ascii_case("user-data-dir") } else { name == "user-data-dir" };
        if matches {
            value = switch_value.to_owned();
        }
    }
    js_trim(&value).to_owned()
}

/// `LocalServerReady`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub server_id: String,
    pub server_name: String,
    pub api_url: String,
    pub fingerprint: String,
    pub public_key: String,
    pub owner_member_id: String,
}

/// `formatLocalServerReady(ready)`.
pub fn format_ready(ready: &Ready) -> String {
    let value = json!({
        "serverId": ready.server_id,
        "serverName": ready.server_name,
        "apiUrl": ready.api_url,
        "fingerprint": ready.fingerprint,
        "publicKey": ready.public_key,
        "ownerMemberId": ready.owner_member_id,
    });
    format!("{READY_PREFIX}{}\n", stringify(&value))
}

/// `formatLocalServerMembersRequest()`.
pub fn format_members_request() -> String {
    format!("{MEMBERS_REQUEST}\n")
}

/// The WORKING line of `reportLocalServerWorkingAgents` (`AgentSummary[]` as JSON).
pub fn format_working(agents: &[Value]) -> String {
    format!("{WORKING_PREFIX}{}\n", stringify(&Value::Array(agents.to_vec())))
}

/// `formatLocalServerCommand(command)`: the desktop app's side, for its tests and the Rust desktop app.
pub fn format_command(command: &Value) -> String {
    format!("{}\n", stringify(command))
}

/// The `marketplace` command: the answer to one marketplace request.
#[derive(Debug, Clone, PartialEq)]
pub struct MarketplaceAnswer {
    pub id: String,
    /// `value` (absent: `None`; JSON `null` is `Some(Value::Null)`).
    pub value: Option<Value>,
    /// `bytes` (base64) of a download.
    pub bytes: Option<String>,
    /// `error`: the desktop app's error text.
    pub error: Option<String>,
}

/// One control line, after `localServerCommandSchema` and (for `members`) `decodeRemoteMembers`.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Publish { machine_token: String, pages: Option<RelayAddress> },
    Unpublish,
    /// The members as `decodeRemoteMembers` gives them (`RemoteMemberRecord[]`).
    Members(Vec<Value>),
    MembersUnavailable,
    Marketplace(MarketplaceAnswer),
}

impl Command {
    /// `command.type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Publish { .. } => "publish",
            Self::Unpublish => "unpublish",
            Self::Members(_) => "members",
            Self::MembersUnavailable => "members-unavailable",
            Self::Marketplace(_) => "marketplace",
        }
    }
}

/// An optional string field of a schema struct: absent is fine, any present value must be a string.
fn optional_string(object: &Map<String, Value>, name: &str) -> Result<Option<String>, ()> {
    match object.get(name) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

/// `parseLocalServerCommand(line)`: `None` for a line that is not JSON or does not match the schema (the child ignores
/// it). Extra keys are ignored.
pub fn parse_command(line: &str) -> Option<Command> {
    let value = codebot_line_json::parse_value(line.as_bytes()).ok()?;
    let object = value.as_object()?;
    match object.get("type")?.as_str()? {
        "publish" => match object.get("machineToken")? {
            Value::String(token) => {
                let pages = object.get("pages").and_then(RelayAddress::from_value);
                Some(Command::Publish { machine_token: token.clone(), pages })
            }
            _ => None,
        },
        "unpublish" => Some(Command::Unpublish),
        "members" => {
            object.get("members")?;
            codebot_account::remote_records::decode_remote_members(&value).ok().map(Command::Members)
        }
        "members-unavailable" => Some(Command::MembersUnavailable),
        "marketplace" => {
            let Value::String(id) = object.get("id")? else { return None };
            let bytes = optional_string(object, "bytes").ok()?;
            let error = optional_string(object, "error").ok()?;
            Some(Command::Marketplace(MarketplaceAnswer {
                id: id.clone(),
                value: object.get("value").cloned(),
                bytes,
                error,
            }))
        }
        _ => None,
    }
}

/// `LocalServerMarketplaceRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketplaceRequest {
    pub id: String,
    /// `GET` or `POST`.
    pub method: String,
    pub path: String,
    pub download: bool,
    pub body: Option<String>,
}

/// The request line of `LocalServerMarketplace.#ask`.
pub fn format_marketplace_request(request: &MarketplaceRequest) -> String {
    let mut value = json!({
        "id": request.id,
        "method": request.method,
        "path": request.path,
        "download": request.download,
    });
    if let (Some(body), Some(object)) = (&request.body, value.as_object_mut()) {
        object.insert("body".to_owned(), Value::String(body.clone()));
    }
    format!("{MARKETPLACE_REQUEST_PREFIX}{}\n", stringify(&value))
}

/// `parseLocalServerMarketplaceRequest(line)`: the desktop app's side.
pub fn parse_marketplace_request(line: &str) -> Option<MarketplaceRequest> {
    let rest = line.strip_prefix(MARKETPLACE_REQUEST_PREFIX)?;
    let value = codebot_line_json::parse_value(rest.as_bytes()).ok()?;
    let object = value.as_object()?;
    let Value::String(id) = object.get("id")? else { return None };
    let method = object.get("method")?.as_str().filter(|method| matches!(*method, "GET" | "POST"))?;
    let Value::String(path) = object.get("path")? else { return None };
    let Value::Bool(download) = object.get("download")? else { return None };
    let body = optional_string(object, "body").ok()?;
    Some(MarketplaceRequest { id: id.clone(), method: method.to_owned(), path: path.clone(), download: *download, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_and_names_are_those_of_the_typescript_child() {
        let child = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/local-server-child.ts"))
            .unwrap();
        for needle in [
            r#"export const LOCAL_SERVER_OWNER_USERNAME = "owner";"#,
            r#"export const LOCAL_SERVER_READY_PREFIX = "CODEBOT_LOCAL_SERVER_READY ";"#,
            r#"export const LOCAL_SERVER_MEMBERS_REQUEST = "CODEBOT_LOCAL_SERVER_REQUEST members";"#,
            r#"export const LOCAL_SERVER_WORKING_PREFIX = "CODEBOT_LOCAL_SERVER_WORKING ";"#,
            "const LOCAL_SERVER_WORKING_DELAY_MS = 100;",
            "const LOCAL_SERVER_MEMBERS_TIMEOUT_MS = 30_000;",
            r#"const LOCAL_SERVER_MARKETPLACE_REQUEST_PREFIX = "CODEBOT_LOCAL_SERVER_REQUEST marketplace ";"#,
            "const LOCAL_SERVER_MARKETPLACE_TIMEOUT_MS = 60_000;",
            "export const LOCAL_SERVER_CONTROL_FD = 3;",
            r#"child: "CODEBOT_LOCAL_SERVER_CHILD","#,
            r#"agentRoot: "CODEBOT_LOCAL_SERVER_ROOT","#,
            r#"name: "CODEBOT_LOCAL_SERVER_NAME","#,
            r#"secret: "CODEBOT_LOCAL_SERVER_SECRET","#,
            r#"runtimeRoot: "CODEBOT_LOCAL_SERVER_RUNTIMES","#,
            r#"new Error("The desktop app did not read the account directory.")"#,
            r#"new Error("The local server has no identity or API address.")"#,
        ] {
            assert!(child.contains(needle), "{needle}");
        }
        let text = |file: &str| {
            std::fs::read_to_string(format!(
                "{}/../../packages/i18n/src/messages/en/error/{file}",
                env!("CARGO_MANIFEST_DIR")
            ))
            .unwrap()
        };
        assert!(text("team.ts").contains(&format!(r#""error.team.requestFailed": "{TEXT_REQUEST_FAILED}","#)));
        assert!(
            text("app.ts").contains(&format!(r#""error.app.remoteIdentityUnavailable": "{TEXT_IDENTITY_UNAVAILABLE}","#))
        );
    }

    #[test]
    fn the_publish_line_can_name_the_page_of_the_app() {
        let pages = RelayAddress { port: 4555, secret: "s".into() };
        let publish = |pages: Option<RelayAddress>| Some(Command::Publish { machine_token: "t".into(), pages });
        let line = |pages: Value| format_command(&json!({ "type": "publish", "machineToken": "t", "pages": pages }));
        assert_eq!(parse_command(line(pages.to_value()).trim_end()), publish(Some(pages.clone())));
        assert_eq!(parse_command(r#"{"type":"publish","machineToken":"t"}"#), publish(None));
        for bad in [json!(null), json!({}), json!({ "port": 70_000, "secret": "s" }), json!({ "port": 1, "secret": "" })] {
            assert_eq!(parse_command(line(bad).trim_end()), publish(None));
        }
        assert_eq!(format!("{pages:?}"), "RelayAddress(4555)", "the secret is in no log");
    }

    #[test]
    fn node_absolute_paths() {
        for (path, posix, windows) in [
            ("/srv/a", true, true),
            ("\\srv\\a", false, true),
            ("C:\\a", false, true),
            ("c:/a", false, true),
            ("C:", false, false),
            ("C:a", false, false),
            ("1:\\a", false, false),
            ("relative", false, false),
            ("", false, false),
            ("\\\\server\\share", false, true),
        ] {
            assert_eq!(is_absolute(path, false), posix, "{path}");
            assert_eq!(is_absolute(path, true), windows, "{path}");
        }
    }

    #[test]
    fn the_user_data_switch_follows_chromium() {
        let args = |list: &[&str]| list.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        assert_eq!(user_data_switch(args(&["--user-data-dir=/a"]), false), "/a");
        assert_eq!(user_data_switch(args(&["--user-data-dir=/a", "-user-data-dir=  /b "]), false), "/b");
        assert_eq!(user_data_switch(args(&["--user-data-dir", "/a"]), false), "");
        assert_eq!(user_data_switch(args(&["--", "--user-data-dir=/a"]), false), "");
        assert_eq!(user_data_switch(args(&["--User-Data-Dir=/a"]), false), "");
        assert_eq!(user_data_switch(args(&["--User-Data-Dir=C:\\a"]), true), "C:\\a");
        assert_eq!(user_data_switch(args(&["/user-data-dir=C:\\a"]), true), "C:\\a");
        assert_eq!(user_data_switch(args(&["/user-data-dir=C:\\a"]), false), "");
        assert_eq!(user_data_switch(args(&["--user-data-dir=/a=b"]), false), "/a=b");
    }

    #[test]
    fn the_ready_and_request_lines() {
        let ready = Ready {
            server_id: "s1".into(),
            server_name: "Home \u{2028} \"lab\"".into(),
            api_url: "http://localhost:4555".into(),
            fingerprint: "f".into(),
            public_key: "-----BEGIN PUBLIC KEY-----\nk\n-----END PUBLIC KEY-----\n".into(),
            owner_member_id: "m".into(),
        };
        assert_eq!(
            format_ready(&ready),
            "CODEBOT_LOCAL_SERVER_READY {\"serverId\":\"s1\",\"serverName\":\"Home \u{2028} \\\"lab\\\"\",\"apiUrl\":\"http://localhost:4555\",\"fingerprint\":\"f\",\"publicKey\":\"-----BEGIN PUBLIC KEY-----\\nk\\n-----END PUBLIC KEY-----\\n\",\"ownerMemberId\":\"m\"}\n"
        );
        assert_eq!(format_members_request(), "CODEBOT_LOCAL_SERVER_REQUEST members\n");
        let request = MarketplaceRequest {
            id: "i".into(),
            method: "POST".into(),
            path: "/v1/skills/s/install".into(),
            download: false,
            body: Some("{\"receiptId\":\"r\"}".into()),
        };
        let line = format_marketplace_request(&request);
        assert_eq!(
            line,
            "CODEBOT_LOCAL_SERVER_REQUEST marketplace {\"id\":\"i\",\"method\":\"POST\",\"path\":\"/v1/skills/s/install\",\"download\":false,\"body\":\"{\\\"receiptId\\\":\\\"r\\\"}\"}\n"
        );
        assert_eq!(parse_marketplace_request(line.trim_end_matches('\n')), Some(request));
        assert_eq!(format_working(&[json!({ "id": "a", "n": 1.0 })]), "CODEBOT_LOCAL_SERVER_WORKING [{\"id\":\"a\",\"n\":1}]\n");
    }
}
