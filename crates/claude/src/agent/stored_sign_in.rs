//! `readClaudeStoredSignIn` (`src/backend/claude-stored-sign-in.ts`): Claude's own sign-in read from the files and the
//! credential store of the machine, without starting the CLI. Same items, same order as TS:
//! 1. an auth override in the environment, or an `apiKeyHelper` / auth `env` in `settings.json`: no stored sign-in;
//! 2. Windows with the `tengu_windows_credman` flag: the Credential Manager entry (a miss falls through);
//! 3. macOS: the Keychain item `Claude Code-credentials<suffix>` of the account (`security find-generic-password`,
//!    3 s): found = used; "item not found" (exit 44) falls through; any other failure = no sign-in;
//! 4. the file `<config dir>/.credentials.json`.
//!
//! The check of the account asks here before it starts the CLI ([`super::probe`]): `claude auth status` can refresh the
//! sign-in and end before it saved the new one, and then the next Claude process signs the user out. The Keychain is
//! behind [`CredentialStore`]; tests use a fake, and a process without the permission of
//! `codebot_os::system_key_store` finds nothing in the real one.

use crate::lock::Platform;
use codebot_os::system_key_store::system_key_store_allowed;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

const KEYCHAIN_ITEM_NOT_FOUND: i32 = 44;
const CREDENTIAL_MANAGER_FALLBACK_ACCOUNT: &str = "claude-code-user";

const AUTH_OVERRIDE_VARIABLES: [&str; 21] = [
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_HOST_CREDS_FILE",
    "CLAUDE_CODE_HOST_AUTH_ENV_VAR",
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "CLAUDE_CODE_FORCE_WINDOWS_CREDMAN",
    "USE_STAGING_OAUTH",
    "USE_LOCAL_OAUTH",
    "CLAUDE_CODE_CUSTOM_OAUTH_URL",
];

/// What the `security` call answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeychainRead {
    /// Exit 0: the standard output.
    Found(String),
    /// Exit code 44: no such item.
    NotFound,
    /// Any other failure (timeout, locked, denied, no `security`).
    Failed,
}

/// The seam to the credential stores of the OS.
pub trait CredentialStore: Send + Sync {
    /// `security find-generic-password -a <account> -w -s <service>` (3 s limit); macOS only.
    fn macos_keychain(&self, service: &str, account: &str) -> KeychainRead;
    /// `readCredentialManager(service, ...)`: the text of the Credential Manager entry; `None` when absent. Windows only.
    fn windows_credential(&self, service: &str) -> Option<String>;
}

/// The stores of this computer: the macOS Keychain through `/usr/bin/security`, the program that made the item (another
/// program would ask the user), and the Windows Credential Manager.
pub struct SystemCredentialStore;

impl CredentialStore for SystemCredentialStore {
    fn macos_keychain(&self, service: &str, account: &str) -> KeychainRead {
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        if !system_key_store_allowed() {
            return KeychainRead::NotFound;
        }
        let Ok(mut child) = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-a", account, "-w", "-s", service])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return KeychainRead::Failed;
        };
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if status.code() == Some(KEYCHAIN_ITEM_NOT_FOUND) {
                        return KeychainRead::NotFound;
                    }
                    if !status.success() {
                        return KeychainRead::Failed;
                    }
                    let mut text = String::new();
                    if let Some(mut out) = child.stdout.take() {
                        let _ = std::io::Read::read_to_string(&mut out, &mut text);
                    }
                    return KeychainRead::Found(text);
                }
                Ok(None) if start.elapsed() < Duration::from_secs(3) => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return KeychainRead::Failed;
                }
            }
        }
    }

    #[cfg(windows)]
    fn windows_credential(&self, service: &str) -> Option<String> {
        codebot_os::secrets::credential_manager_text(service, |target| {
            codebot_os::windows::credential_read(target).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        })
    }

    #[cfg(not(windows))]
    fn windows_credential(&self, _service: &str) -> Option<String> {
        None
    }
}

/// `userInfo().username`, for the account of the Keychain item.
pub fn os_user() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        use nix::unistd::{Uid, User};
        User::from_uid(Uid::effective()).ok().flatten().map(|user| user.name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The inputs of one read (`environment`, `homedir()`, `userInfo().username`, `platform()`, `Date.now()`).
pub struct Machine<'a> {
    pub env: &'a HashMap<String, String>,
    pub home: &'a Path,
    pub os_user: Option<&'a str>,
    pub platform: Platform,
    pub now_ms: f64,
}

fn truthy_env(env: &HashMap<String, String>, name: &str) -> bool {
    env.get(name).is_some_and(|value| !value.is_empty())
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(_) => true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnreadableSignIn;

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn parse(text: &str) -> Option<Value> {
    serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}

fn keychain_account(machine: &Machine<'_>) -> String {
    let name = machine
        .env
        .get("USER")
        .filter(|user| !user.is_empty())
        .map(String::as_str)
        .or(machine.os_user)
        .unwrap_or(CREDENTIAL_MANAGER_FALLBACK_ACCOUNT);
    let valid = !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if valid { name.to_owned() } else { CREDENTIAL_MANAGER_FALLBACK_ACCOUNT.to_owned() }
}

/// `settingsSignIn`: the settings file brings its own way to sign in.
fn settings_sign_in(config_directory: &Path) -> bool {
    let Some(Value::Object(settings)) = read_text(&config_directory.join("settings.json")).as_deref().and_then(parse) else {
        return false;
    };
    if settings.get("apiKeyHelper").and_then(Value::as_str).is_some_and(|helper| !helper.is_empty()) {
        return true;
    }
    match settings.get("env") {
        Some(Value::Object(env)) => AUTH_OVERRIDE_VARIABLES.iter().any(|name| truthy(env.get(*name))),
        _ => false,
    }
}

struct Settings {
    account: Option<Map<String, Value>>,
    credential_manager: bool,
}

/// `StoredAccount`: every present field of `oauthAccount` is a string or null, else the account is dropped.
fn stored_account(settings: &Value) -> Option<Map<String, Value>> {
    let Value::Object(settings) = settings else { return None };
    match settings.get("oauthAccount") {
        None | Some(Value::Null) => None,
        Some(Value::Object(account)) => {
            for key in ["emailAddress", "organizationUuid", "organizationName"] {
                if !matches!(account.get(key), None | Some(Value::Null) | Some(Value::String(_))) {
                    return None;
                }
            }
            Some(account.clone())
        }
        Some(_) => None,
    }
}

fn read_settings(machine: &Machine<'_>, config_directory: &Path) -> Settings {
    let legacy = read_text(&config_directory.join(".config.json"));
    let text = match legacy {
        Some(text) if !text.is_empty() => Some(text),
        _ => {
            let base = machine.env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).map_or_else(|| machine.home.to_owned(), Into::into);
            read_text(&base.join(".claude.json"))
        }
    };
    let Some(settings) = text.as_deref().and_then(parse) else { return Settings { account: None, credential_manager: false } };
    let credential_manager = settings
        .get("cachedGrowthBookFeatures")
        .and_then(Value::as_object)
        .is_some_and(|flags| flags.get("tengu_windows_credman") == Some(&Value::Bool(true)));
    Settings { account: stored_account(&settings), credential_manager }
}

/// `readCredentialText`: the text of the stored credential, `None` when there is none to read.
fn read_credential_text(
    machine: &Machine<'_>,
    store: &dyn CredentialStore,
    config_directory: &Path,
    custom_config_directory: bool,
    credential_manager: bool,
) -> Result<Option<String>, UnreadableSignIn> {
    let suffix = if custom_config_directory {
        let digest = Sha256::digest(config_directory.to_string_lossy().as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("-{}", &hex[..8])
    } else {
        String::new()
    };
    let service = format!("Claude Code-credentials{suffix}");
    if machine.platform == Platform::Windows && credential_manager {
        if let Some(stored) = store.windows_credential(&service) {
            return Ok(Some(stored));
        }
    }
    if machine.platform == Platform::Darwin {
        match store.macos_keychain(&service, &keychain_account(machine)) {
            KeychainRead::Found(output) => {
                let text = output.trim();
                return Ok(Some(decode_hex_text(text)));
            }
            KeychainRead::NotFound => {}
            KeychainRead::Failed => return Err(UnreadableSignIn),
        }
    }
    match std::fs::read_to_string(config_directory.join(".credentials.json")) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(UnreadableSignIn),
    }
}

/// `/^(?:[0-9a-f]{2})+$/iu` then `Buffer.from(text, "hex").toString("utf8")`.
fn decode_hex_text(text: &str) -> String {
    let hex = !text.is_empty() && text.len() % 2 == 0 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !hex {
        return text.to_owned();
    }
    let bytes: Vec<u8> = (0..text.len()).step_by(2).filter_map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok()).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn read_claude_stored_sign_in(machine: &Machine<'_>, store: &dyn CredentialStore) -> Result<Option<Map<String, Value>>, UnreadableSignIn> {
    if AUTH_OVERRIDE_VARIABLES.iter().any(|name| truthy_env(machine.env, name)) {
        return Ok(None);
    }
    let custom = truthy_env(machine.env, "CLAUDE_CONFIG_DIR");
    let configured = machine.env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()).cloned();
    let directory: String = configured.unwrap_or_else(|| machine.home.join(".claude").to_string_lossy().into_owned()).nfc().collect();
    let config_directory = Path::new(&directory);
    if settings_sign_in(config_directory) {
        return Ok(None);
    }
    let settings = read_settings(machine, config_directory);
    let Some(text) = read_credential_text(machine, store, config_directory, custom, settings.credential_manager)? else {
        return Ok(None);
    };
    let credential = parse(&text).ok_or(UnreadableSignIn)?;
    Ok(signed_in_record(&credential, &settings, machine.now_ms))
}

fn signed_in_record(credential: &Value, settings: &Settings, now_ms: f64) -> Option<Map<String, Value>> {
    let oauth = credential.get("claudeAiOauth")?.as_object()?;
    let refresh_token = oauth.get("refreshToken")?.as_str()?;
    let subscription = match oauth.get("subscriptionType") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(kind)) => Value::String(kind.clone()),
        Some(_) => return None,
    };
    let expires_at = match oauth.get("refreshTokenExpiresAt") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => Some(number.as_f64()?),
        Some(_) => return None,
    };
    if refresh_token.is_empty() || expires_at.is_some_and(|at| at <= now_ms) {
        return None;
    }
    let field = |key: &str| settings.account.as_ref().and_then(|account| account.get(key)).cloned().filter(Value::is_string).unwrap_or(Value::Null);
    let mut record = Map::new();
    record.insert("loggedIn".into(), Value::Bool(true));
    record.insert("authMethod".into(), Value::String("claude.ai".into()));
    record.insert("email".into(), field("emailAddress"));
    record.insert("orgId".into(), field("organizationUuid"));
    record.insert("orgName".into(), field("organizationName"));
    record.insert("subscriptionType".into(), subscription);
    Some(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    /// A fake Keychain: it records every call and never touches the real one.
    struct Fake {
        keychain: KeychainRead,
        calls: Mutex<Vec<(String, String)>>,
        credman: Option<String>,
    }

    impl Fake {
        fn new(keychain: KeychainRead) -> Self {
            Self { keychain, calls: Mutex::new(Vec::new()), credman: None }
        }
    }

    impl CredentialStore for Fake {
        fn macos_keychain(&self, service: &str, account: &str) -> KeychainRead {
            self.calls.lock().unwrap().push((service.to_owned(), account.to_owned()));
            self.keychain.clone()
        }
        fn windows_credential(&self, service: &str) -> Option<String> {
            self.calls.lock().unwrap().push((service.to_owned(), String::new()));
            self.credman.clone()
        }
    }

    const NOW: f64 = 1_000.0;

    fn credential(extra: Value) -> String {
        let mut oauth = json!({ "refreshToken": "r", "subscriptionType": "max" });
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            oauth[key] = value;
        }
        json!({ "claudeAiOauth": oauth }).to_string()
    }

    fn run(platform: Platform, env: &[(&str, &str)], home: &Path, store: &Fake) -> Option<Map<String, Value>> {
        let env: HashMap<String, String> = env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
        read_claude_stored_sign_in(&Machine { env: &env, home, os_user: Some("osuser"), platform, now_ms: NOW }, store).ok().flatten()
    }

    #[test]
    fn the_keychain_item_is_read_first_and_its_hex_is_decoded() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(home.path().join(".claude.json"), json!({ "oauthAccount": { "emailAddress": "a@b.c", "organizationUuid": "o", "organizationName": null } }).to_string()).unwrap();
        std::fs::write(home.path().join(".claude/.credentials.json"), credential(json!({ "subscriptionType": "from-file" }))).unwrap();
        let hex: String = credential(json!({})).bytes().map(|byte| format!("{byte:02x}")).collect();
        let store = Fake::new(KeychainRead::Found(format!("{hex}\n")));
        let record = run(Platform::Darwin, &[("USER", "me")], home.path(), &store).unwrap();
        assert_eq!(
            Value::Object(record),
            json!({ "loggedIn": true, "authMethod": "claude.ai", "email": "a@b.c", "orgId": "o", "orgName": null, "subscriptionType": "max" })
        );
        assert_eq!(*store.calls.lock().unwrap(), vec![("Claude Code-credentials".to_owned(), "me".to_owned())]);
    }

    #[test]
    fn a_missing_item_falls_back_to_the_file_and_another_failure_does_not() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".claude")).unwrap();
        std::fs::write(home.path().join(".claude/.credentials.json"), credential(json!({}))).unwrap();
        let missing = Fake::new(KeychainRead::NotFound);
        assert!(run(Platform::Darwin, &[], home.path(), &missing).is_some());
        assert_eq!(missing.calls.lock().unwrap()[0].1, "osuser", "no USER: the account of the OS user");
        let locked = Fake::new(KeychainRead::Failed);
        assert!(run(Platform::Darwin, &[], home.path(), &locked).is_none());
        let other = Fake::new(KeychainRead::Failed);
        assert!(run(Platform::Linux, &[], home.path(), &other).is_some(), "Linux reads the file and never the Keychain");
        assert!(other.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn a_locked_store_and_a_half_written_file_are_unreadable_and_no_file_is_not() {
        let home = tempfile::tempdir().unwrap();
        let env = HashMap::new();
        let machine = Machine { env: &env, home: home.path(), os_user: Some("osuser"), platform: Platform::Darwin, now_ms: NOW };
        assert_eq!(read_claude_stored_sign_in(&machine, &Fake::new(KeychainRead::NotFound)), Ok(None));
        assert_eq!(read_claude_stored_sign_in(&machine, &Fake::new(KeychainRead::Failed)), Err(UnreadableSignIn));
        let half = Fake::new(KeychainRead::Found("{\"claudeAiOauth\":".into()));
        assert_eq!(read_claude_stored_sign_in(&machine, &half), Err(UnreadableSignIn));
    }

    #[test]
    fn a_custom_config_dir_adds_the_hash_suffix_and_a_bad_user_name_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("cfg");
        std::fs::create_dir_all(&dir).unwrap();
        let store = Fake::new(KeychainRead::NotFound);
        assert!(run(Platform::Darwin, &[("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()), ("USER", "bad name")], home.path(), &store).is_none());
        let digest = Sha256::digest(dir.to_string_lossy().as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(*store.calls.lock().unwrap(), vec![(format!("Claude Code-credentials-{}", &hex[..8]), "claude-code-user".to_owned())]);
    }

    #[test]
    fn an_override_a_settings_sign_in_or_an_expired_token_means_no_stored_sign_in() {
        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(claude.join(".credentials.json"), credential(json!({}))).unwrap();
        let store = Fake::new(KeychainRead::NotFound);
        assert!(run(Platform::Linux, &[("ANTHROPIC_API_KEY", "k")], home.path(), &store).is_none());
        assert!(run(Platform::Linux, &[("ANTHROPIC_API_KEY", "")], home.path(), &store).is_some());
        std::fs::write(claude.join("settings.json"), json!({ "env": { "CLAUDE_CODE_USE_BEDROCK": "1" } }).to_string()).unwrap();
        assert!(run(Platform::Linux, &[], home.path(), &store).is_none());
        std::fs::write(claude.join("settings.json"), json!({ "apiKeyHelper": "x.sh" }).to_string()).unwrap();
        assert!(run(Platform::Linux, &[], home.path(), &store).is_none());
        std::fs::write(claude.join("settings.json"), json!({ "env": { "CLAUDE_CODE_USE_BEDROCK": "" } }).to_string()).unwrap();
        assert!(run(Platform::Linux, &[], home.path(), &store).is_some());
        for (extra, signed_in) in [(json!({ "refreshTokenExpiresAt": 999 }), false), (json!({ "refreshTokenExpiresAt": 1001 }), true), (json!({ "refreshToken": "" }), false)] {
            std::fs::write(claude.join(".credentials.json"), credential(extra)).unwrap();
            assert_eq!(run(Platform::Linux, &[], home.path(), &store).is_some(), signed_in);
        }
    }

    #[test]
    fn windows_reads_the_credential_manager_only_with_the_flag_and_falls_back_to_the_file() {
        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join(".claude");
        std::fs::create_dir_all(&claude).unwrap();
        std::fs::write(home.path().join(".claude.json"), json!({ "cachedGrowthBookFeatures": { "tengu_windows_credman": true } }).to_string()).unwrap();
        let mut store = Fake::new(KeychainRead::Failed);
        store.credman = Some(credential(json!({ "subscriptionType": "team" })));
        let record = run(Platform::Windows, &[], home.path(), &store).unwrap();
        assert_eq!(record["subscriptionType"], "team");
        store.credman = None;
        assert!(run(Platform::Windows, &[], home.path(), &store).is_none(), "a miss reads the file, which is not there");
        std::fs::write(claude.join(".credentials.json"), credential(json!({}))).unwrap();
        assert!(run(Platform::Windows, &[], home.path(), &store).is_some());
    }
}
