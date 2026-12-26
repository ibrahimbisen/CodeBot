//! Access before sign-in (docs/codebot/windows-lock-screen.md#before-sign-in): the rules of the second service, the
//! program that keeps the PC reachable while nobody is signed in, and the record that it reads.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::rules::{Console, ConsoleUser, valid_sid};

pub const PROGRAM: &str = "codebot-before-sign-in.exe";
pub const SERVICE_NAME: &str = "CodeBotBeforeSignIn";
/// The account of the service: Windows makes it with the service, and only this service runs as it.
pub const ACCOUNT: &str = r"NT SERVICE\CodeBotBeforeSignIn";
pub const FOLDER: &str = "before-sign-in";
pub const RECORD_FILE: &str = "record.json";
/// Beside the folder, readable by the user: [`Record::stamp`] of the installed record.
pub const STAMP_FILE: &str = "before-sign-in.stamp";
pub const RECORD_BYTES: usize = 64 * 1024;

/// What the program needs to be reachable for the owner: no password and no account session.
#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    pub server_id: String,
    /// The host credential of this server at the account service.
    pub machine_token: String,
    pub owner_user_id: String,
    /// The team file with this server only, the owner as its only member, no invitations and no sessions.
    pub team: Value,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record").field("server_id", &self.server_id).finish_non_exhaustive()
    }
}

fn plain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
}

/// The team file reduced to what the host needs to prove who it is. `None`: the server or its owner is not in it.
pub fn reduced_team(team_file: &Value, server_id: &str) -> Option<Value> {
    let host = team_file.get("hosts")?.as_array()?.iter().find(|host| host.get("serverId").and_then(Value::as_str) == Some(server_id))?;
    let owner = host.get("members")?.as_array()?.iter().find(|member| member.get("role").and_then(Value::as_str) == Some("owner"))?;
    let mut kept = serde_json::Map::new();
    for key in ["version", "serverId", "serverName", "enabledOnLaunch", "publicKey", "privateKey"] {
        kept.insert(key.to_string(), host.get(key)?.clone());
    }
    let mut owner = owner.as_object()?.clone();
    owner.remove("passwordSalt");
    owner.remove("passwordHash");
    let account = owner.get("accountId").cloned().unwrap_or(Value::Null);
    kept.insert("members".into(), json!([owner]));
    kept.insert("invites".into(), json!([]));
    kept.insert("sessions".into(), json!([]));
    Some(json!({ "version": 2, "activeAccountId": account, "hosts": [kept] }))
}

impl Record {
    pub fn to_json(&self) -> Value {
        json!({ "version": 1, "serverId": self.server_id, "machineToken": self.machine_token, "ownerUserId": self.owner_user_id, "team": self.team })
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > RECORD_BYTES {
            return None;
        }
        let value: Value = serde_json::from_slice(bytes).ok()?;
        if value.get("version").and_then(Value::as_u64) != Some(1) {
            return None;
        }
        let text = |name: &str| value.get(name).and_then(Value::as_str).filter(|text| plain(text)).map(str::to_string);
        let server_id = text("serverId")?;
        let team = reduced_team(value.get("team")?, &server_id)?;
        Some(Self { server_id, machine_token: text("machineToken")?, owner_user_id: text("ownerUserId")?, team })
    }
}

/// The program runs only while nobody uses the screen and the owner has no Windows session: with one, the app of
/// that session is the server, also while the screen shows the sign-in page (Switch user).
pub fn may_run(console: &Console, owner_has_session: bool) -> bool {
    console.session.is_some() && console.user == ConsoleUser::Nobody && !owner_has_session
}

/// The access list of the folder of the record: the system and administrators, and the program may read.
pub fn folder_access(program: &str) -> Option<String> {
    valid_sid(program).then(|| format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;{program})"))
}

impl Record {
    /// What the setting compares to see that the installed record is still the one of this server. It holds no
    /// secret: the credential has too much chance in it to be guessed from a hash.
    pub fn stamp(&self) -> String {
        let public_key = self.team.pointer("/hosts/0/publicKey").and_then(Value::as_str).unwrap_or_default();
        let text = json!([self.server_id, self.owner_user_id, self.machine_token, public_key]).to_string();
        Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn team() -> Value {
        json!({ "version": 2, "activeAccountId": "u1", "hosts": [
            { "version": 1, "serverId": "other", "serverName": "o", "publicKey": "p", "privateKey": "OTHER", "members": [], "invites": [], "sessions": [] },
            { "version": 1, "serverId": "h1", "serverName": "PC", "enabledOnLaunch": true, "publicKey": "P", "privateKey": "K",
              "members": [
                { "id": "m2", "username": "guest", "role": "member", "createdAt": "x" },
                { "id": "m1", "username": "me", "role": "owner", "createdAt": "x", "accountId": "u1", "passwordHash": "HASH", "passwordSalt": "SALT" }
              ],
              "invites": [{ "tokenHash": "INVITE" }], "sessions": [{ "tokenHash": "SESSION" }], "serverLogo": "LOGO" }
        ] })
    }

    #[test]
    fn the_record_keeps_only_the_server_and_its_owner() {
        let text = reduced_team(&team(), "h1").unwrap().to_string();
        for secret in ["OTHER", "HASH", "SALT", "INVITE", "SESSION", "LOGO", "guest"] {
            assert!(!text.contains(secret), "{secret}");
        }
        assert!(text.contains("\"privateKey\":\"K\""));
        assert!(reduced_team(&team(), "h2").is_none());
        assert!(reduced_team(&team(), "other").is_none(), "a server without an owner");
    }

    #[test]
    fn a_record_survives_its_file_and_wrong_files_are_refused() {
        let record = Record { server_id: "h1".into(), machine_token: "t".into(), owner_user_id: "u1".into(), team: reduced_team(&team(), "h1").unwrap() };
        let bytes = record.to_json().to_string().into_bytes();
        assert_eq!(Record::from_bytes(&bytes), Some(record.clone()));
        assert!(!format!("{record:?}").contains("\"t\""));
        for name in ["version", "serverId", "machineToken", "ownerUserId", "team"] {
            let mut value = record.to_json();
            value.as_object_mut().unwrap().remove(name);
            assert!(Record::from_bytes(value.to_string().as_bytes()).is_none(), "{name}");
        }
        assert!(Record::from_bytes(b"[]").is_none());
        assert!(Record::from_bytes(&vec![b' '; RECORD_BYTES + 1]).is_none());
    }

    #[test]
    fn it_runs_only_when_nobody_is_signed_in() {
        let console = |user| Console { session: Some(1), user };
        assert!(may_run(&console(ConsoleUser::Nobody), false));
        assert!(!may_run(&console(ConsoleUser::Nobody), true), "the owner switched users: the app serves");
        assert!(!may_run(&console(ConsoleUser::User("S-1-5-21-1".into())), false));
        assert!(!may_run(&console(ConsoleUser::Unknown), false));
        assert!(!may_run(&Console { session: None, user: ConsoleUser::Nobody }, false));
    }

    #[test]
    fn users_get_no_right_on_the_record() {
        let access = folder_access("S-1-5-80-1-2-3-4-5").unwrap();
        assert!(access.starts_with("D:P"), "nothing is inherited");
        assert!(!access.contains(";BU)") && !access.contains(";WD)") && !access.contains(";AU)"));
        assert!(folder_access("Everyone").is_none());
    }
}
