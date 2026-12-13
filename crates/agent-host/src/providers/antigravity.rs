//! The Antigravity (Gemini) provider's own start-up: the TS `antigravityArgv`, `antigravityKeyOptions` and
//! `importAntigravityToken` (`src/backend/provider-drivers.ts`, `antigravity-token-import.ts`) and the account email
//! of `readAntigravityEmail` (`antigravity-usage.ts`). The ACP session itself runs on the Rust facade with the
//! `antigravity` flavor ([`codebot_providers::acp_flavor::Flavor::Antigravity`]); see `acp_client::facade_spec`.
//!
//! Not here: the quota read (`readRateLimits`), the verification link read, the private temp folder, and key redaction
//! in the CLI output.
use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const TOKEN_FILE: &str = "antigravity-oauth-token";
pub const APP_DATA_DIR: &str = "antigravity-acp";
pub const GEMINI_API_KEY_METHOD: &str = "gemini-api-key";
const LEGACY_TOKEN_FILE: &str = "acp_token.json";
const IMPORTED_MARKER: &str = "codebot-token-imported";
const GOOGLE_SIGN_IN: &str = "oauth-personal";

/// `ANTIGRAVITY_ENV`: `{ WSL_DISTRO_NAME: "CodeBot", ...ANTIGRAVITY_UPDATE_ENV }`.
pub const PROCESS_ENV: [(&str, &str); 2] = [("WSL_DISTRO_NAME", "CodeBot"), ("AGY_CLI_DISABLE_AUTO_UPDATE", "true")];

/// `antigravityGeminiHome(env)`: `GEMINI_HOME`, or `~/.gemini`.
pub fn gemini_home(var: Option<&str>, home: &Path) -> PathBuf {
    match var.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => home.join(".gemini"),
    }
}

/// `GEMINI_DIR_FLAG`.
const GEMINI_DIR_FLAG: &str = "--gemini-dir=";

/// `antigravityOwnMcpServerNames(cwd, argv)`: the MCP servers of the Gemini home and of the workspace that the agent
/// loads itself, so that the app's servers do not take their names.
pub fn own_mcp_server_names(cwd: &str, argv: &[String]) -> Vec<String> {
    let home = argv.iter().find_map(|arg| arg.strip_prefix(GEMINI_DIR_FLAG)).filter(|home| !home.is_empty());
    let mut files: Vec<PathBuf> = home.map(|home| Path::new(home).join("config").join("mcp_config.json")).into_iter().collect();
    files.push(Path::new(cwd).join(".agents").join("mcp_config.json"));
    files
        .iter()
        .flat_map(|file| {
            let servers = fs::read_to_string(file)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .and_then(|value| value.get("mcpServers").and_then(Value::as_object).map(|servers| servers.keys().cloned().collect::<Vec<_>>()));
            servers.unwrap_or_default()
        })
        .collect()
}

/// `antigravityArgv(env)`.
pub fn argv(gemini_home: &Path) -> Vec<String> {
    vec![
        "acp".into(),
        format!("--gemini-dir={}", gemini_home.display()),
        format!("--app-data-dir={APP_DATA_DIR}"),
    ]
}

/// `readAntigravityEmail`: `id_token_email` of the token file, `None` when it is missing, unreadable or empty.
pub fn read_email(token_file: &Path) -> Option<String> {
    let value: Value = serde_json::from_str(&fs::read_to_string(token_file).ok()?).ok()?;
    let email = value.get("id_token_email")?.as_str()?.trim();
    (!email.is_empty()).then(|| email.to_string())
}

/// `importAntigravityToken(appDataDir)`: the refresh token of the old CodeBot CLI (`acp_token.json`) becomes a token
/// file of the new CLI, once.
pub fn import_token(app_data_dir: &Path) {
    let _ = try_import_token(app_data_dir);
}

fn write_exclusive(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

fn try_import_token(dir: &Path) -> std::io::Result<()> {
    let marker = dir.join(IMPORTED_MARKER);
    if marker.exists() {
        return Ok(());
    }
    let target = dir.join(TOKEN_FILE);
    if target.exists() {
        return fs::write(&marker, "");
    }
    let Some(refresh_token) = legacy_refresh_token(dir) else { return Ok(()) };
    let token = json!({
        "token": {"access_token": "", "token_type": "Bearer", "refresh_token": refresh_token, "expiry": "2000-01-01T00:00:00Z"},
        "auth_method": "consumer",
        "id_token_email": "",
    });
    write_exclusive(&target, &token.to_string())?;
    let cache = dir.join("cache");
    fs::create_dir_all(&cache)?;
    let state = cache.join("acp-auth-state.json");
    if !state.exists() {
        write_exclusive(&state, &json!({"methodId": GOOGLE_SIGN_IN}).to_string())?;
    }
    fs::write(&marker, "")
}

fn read_json(path: PathBuf) -> Option<Value> {
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn legacy_refresh_token(dir: &Path) -> Option<String> {
    let settings = read_json(dir.join("settings.json"));
    let method = settings.as_ref().and_then(|s| s.get("auth")?.get("type")?.as_str().map(str::to_string));
    if method.is_some_and(|method| method != GOOGLE_SIGN_IN) {
        return None;
    }
    let token = read_json(dir.join(LEGACY_TOKEN_FILE))?;
    token.get("refresh_token")?.as_str().filter(|token| !token.is_empty()).map(str::to_string)
}

/// The saved Gemini API key that goes to the CLI (`antigravityKeyOptions.key`): none when the user set a gateway or
/// a key of their own in the provider variables.
pub fn saved_key(key: Option<String>, variables: &[(String, String)]) -> Option<String> {
    let own = variables.iter().any(|(name, _)| name == "AGY_LLM_GATEWAY_URL" || name == "GEMINI_API_KEY");
    if own { None } else { key.filter(|key| !key.is_empty()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_names_the_state_folders() {
        assert_eq!(
            argv(Path::new("/h/.gemini")),
            ["acp", "--gemini-dir=/h/.gemini", "--app-data-dir=antigravity-acp"]
        );
        assert_eq!(gemini_home(Some(" /x "), Path::new("/h")), PathBuf::from("/x"));
        assert_eq!(gemini_home(Some(" "), Path::new("/h")), PathBuf::from("/h/.gemini"));
    }

    #[test]
    fn email_comes_from_the_token_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(TOKEN_FILE);
        assert_eq!(read_email(&file), None);
        fs::write(&file, r#"{"id_token_email":" a@b.c "}"#).unwrap();
        assert_eq!(read_email(&file).as_deref(), Some("a@b.c"));
        fs::write(&file, r#"{"id_token_email":""}"#).unwrap();
        assert_eq!(read_email(&file), None);
    }

    #[test]
    fn the_old_token_is_imported_once() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(LEGACY_TOKEN_FILE), r#"{"refresh_token":"r1"}"#).unwrap();
        import_token(dir.path());
        let token: Value = serde_json::from_str(&fs::read_to_string(dir.path().join(TOKEN_FILE)).unwrap()).unwrap();
        assert_eq!(token["token"]["refresh_token"], "r1");
        assert!(dir.path().join("cache/acp-auth-state.json").exists());
        assert!(dir.path().join(IMPORTED_MARKER).exists());
        fs::write(dir.path().join(LEGACY_TOKEN_FILE), r#"{"refresh_token":"r2"}"#).unwrap();
        fs::remove_file(dir.path().join(TOKEN_FILE)).unwrap();
        import_token(dir.path());
        assert!(!dir.path().join(TOKEN_FILE).exists());
    }

    #[test]
    fn another_sign_in_method_is_not_imported() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), r#"{"auth":{"type":"api-key"}}"#).unwrap();
        fs::write(dir.path().join(LEGACY_TOKEN_FILE), r#"{"refresh_token":"r1"}"#).unwrap();
        import_token(dir.path());
        assert!(!dir.path().join(TOKEN_FILE).exists());
    }

    #[test]
    fn the_saved_key_yields_to_the_users_own_variables() {
        assert_eq!(saved_key(Some("k".into()), &[]).as_deref(), Some("k"));
        assert_eq!(saved_key(Some("k".into()), &[("GEMINI_API_KEY".into(), "x".into())]), None);
        assert_eq!(saved_key(None, &[]), None);
    }
}
