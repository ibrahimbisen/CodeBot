//! The update server URL: port of `src/main/app-update/update-feed.ts`, `update-feed-service.ts`,
//! `release-repository.ts` and the `app-update:*` channels (`src/main/ipc/app-update-handlers.ts`).
//!
//! The feed is the first valid URL of: the URL saved in Settings > Updates (`codebot-update-feed-v1.json` in the data
//! folder), `CODEBOT_UPDATE_URL`, the URL of the build. The build URL exists only in a packaged app (Electron reads
//! `app-update.yml`): the `CODEBOT_UPDATE_URL` of the build (`option_env!`), else the app's GitHub releases
//! (`https://github.com/ibrahimbisen/CodeBot/releases/latest/download/`, as `scripts/codebot/electron-builder.ts`).
//! A URL is valid when it is https (http only for a computer on the own network), has no user name or password and
//! is at most 2048 characters; it always ends with `/` and has no fragment.
//!
//! The Tauri updater (`update.rs`) reads [`current`] at each check and asks for `tauri-latest.json` in that folder
//! ([`file_url`], query kept, as `updateFeedFileUrl`).
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

pub const GET_CHANNEL: &str = "app-update:get-feed";
pub const SET_CHANNEL: &str = "app-update:set-feed-url";
/// `UPDATE_FEED_FILE`.
pub const UPDATE_FEED_FILE: &str = "codebot-update-feed-v1.json";
/// `UPDATE_URL_ENVIRONMENT_VARIABLE`.
pub const ENVIRONMENT_VARIABLE: &str = "CODEBOT_UPDATE_URL";
/// `RELEASE_FEED_URL` (`RELEASE_REPOSITORY` of `packages/contracts/src/release-repository.ts`).
pub const RELEASE_FEED_URL: &str = "https://github.com/ibrahimbisen/CodeBot/releases/latest/download/";
/// The update manifest of the Tauri updater in the feed folder.
pub const TAURI_MANIFEST: &str = "tauri-latest.json";
/// `APP_UPDATE_FEED_URL_MAX_LENGTH` and `URL_MAX_LENGTH`.
pub const URL_MAX_LENGTH: usize = 2_048;
const PRIVATE_NAME_SUFFIXES: [&str; 7] = [".localhost", ".local", ".lan", ".home", ".home.arpa", ".internal", ".localdomain"];

/// The texts of `error.appUpdate.*` (English catalog).
pub const URL_INVALID: &str = "The update server URL is not valid. Use a URL that starts with https://.";
pub const URL_CREDENTIALS: &str = "Remove the user name and the password from the update server URL.";
pub const URL_INSECURE: &str = "Use https:// for the update server URL. http:// is permitted only for a computer on your own network.";
pub const URL_NOT_SAVED: &str = "CodeBot could not save the update server URL. Try again.";
/// `error.appUpdate.noServer`: the updater's check without a feed.
#[cfg_attr(not(feature = "updater"), allow(dead_code))]
pub const NO_SERVER: &str = "No update server is set. Enter the update server URL in Settings > Updates.";
const URL_REQUIRED: &str = "The update server URL is required.";
const URL_TOO_LONG: &str = "The update server URL is too long.";

/// `UpdateFeedUrlProblem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Empty,
    Invalid,
    Credentials,
    Insecure,
}

impl Problem {
    /// `updateFeedUrlProblemMessage`.
    pub fn message(self) -> &'static str {
        match self {
            Self::Empty | Self::Invalid => URL_INVALID,
            Self::Credentials => URL_CREDENTIALS,
            Self::Insecure => URL_INSECURE,
        }
    }
}

/// `parseUpdateFeedUrl`.
pub fn parse(input: &str) -> Result<String, Problem> {
    let text = input.trim();
    if text.is_empty() {
        return Err(Problem::Empty);
    }
    if text.chars().count() > URL_MAX_LENGTH {
        return Err(Problem::Invalid);
    }
    let mut url = url::Url::parse(text).map_err(|_| Problem::Invalid)?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none_or(str::is_empty) {
        return Err(Problem::Invalid);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Problem::Credentials);
    }
    if url.scheme() == "http" && !private_network_host(url.host_str().unwrap_or_default()) {
        return Err(Problem::Insecure);
    }
    url.set_fragment(None);
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url.to_string())
}

/// `validUpdateFeedUrl`.
pub fn valid(input: Option<&str>) -> Option<String> {
    parse(input?).ok()
}

/// `isPrivateNetworkHost` (the host as the URL has it: IPv6 in brackets).
fn private_network_host(hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    if let Some(inner) = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().is_ok_and(private_ipv6);
    }
    if let Some(octets) = ipv4_octets(host) {
        return private_ipv4(octets);
    }
    if host == "localhost" || !host.contains('.') {
        return !host.is_empty();
    }
    PRIVATE_NAME_SUFFIXES.iter().any(|suffix| host.ends_with(suffix))
}

fn ipv4_octets(host: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 || parts.iter().any(|part| part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let mut octets = [0u8; 4];
    for (slot, part) in octets.iter_mut().zip(parts) {
        *slot = part.parse().ok()?;
    }
    Some(octets)
}

fn private_ipv4([first, second, ..]: [u8; 4]) -> bool {
    first == 127
        || first == 10
        || (first == 172 && (16..=31).contains(&second))
        || (first == 192 && second == 168)
        || (first == 169 && second == 254)
        || (first == 100 && (64..=127).contains(&second))
}

fn private_ipv6(address: Ipv6Addr) -> bool {
    if address == Ipv6Addr::LOCALHOST {
        return true;
    }
    if let Some(mapped) = address.to_ipv4_mapped() {
        return private_ipv4(Ipv4Addr::octets(&mapped));
    }
    let first = address.segments()[0];
    (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
}

/// `AppUpdateFeed`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feed {
    pub url: Option<String>,
    pub source: Option<&'static str>,
    pub saved_url: Option<String>,
}

impl Feed {
    pub fn to_json(&self) -> Value {
        json!({ "url": self.url, "source": self.source, "savedUrl": self.saved_url })
    }
}

/// `resolveUpdateFeed`.
pub fn resolve(saved: Option<&str>, environment: Option<&str>, build: Option<&str>) -> Feed {
    let saved_url = valid(saved);
    let ordered = [("settings", saved_url.clone()), ("environment", valid(environment)), ("build", valid(build))];
    let selected = ordered.into_iter().find(|(_, url)| url.is_some());
    Feed { url: selected.as_ref().and_then(|(_, url)| url.clone()), source: selected.map(|(source, _)| source), saved_url }
}

/// `updateFeedFileUrl`: a file of the feed folder, with the folder's query.
pub fn file_url(feed: &str, name: &str) -> Option<url::Url> {
    let base = url::Url::parse(feed).ok()?;
    let mut file = base.join(name).ok()?;
    file.set_query(base.query());
    Some(file)
}

/// The build's feed (`readBuildUpdateUrl` of `app-update.yml`): packaged apps only.
pub fn build_url(packaged: bool) -> Option<String> {
    if !packaged {
        return None;
    }
    match option_env!("CODEBOT_UPDATE_URL") {
        Some(url) if url.trim().is_empty() => None,
        Some(url) => valid(Some(url)),
        None => Some(RELEASE_FEED_URL.to_owned()),
    }
}

/// `savedUpdateFeedUrl` of the file's JSON.
fn saved_of(value: &Value) -> Option<String> {
    valid(value.get("url").and_then(Value::as_str))
}

/// `UpdateFeedService`.
pub struct UpdateFeed {
    path: PathBuf,
    environment: Option<String>,
    build: Option<String>,
    saved: Mutex<Option<String>>,
}

impl UpdateFeed {
    /// The service with its saved URL read (`load`).
    pub fn load(path: PathBuf, environment: Option<String>, build: Option<String>) -> Self {
        if environment.as_deref().is_some_and(|url| !url.trim().is_empty() && valid(Some(url)).is_none()) {
            tracing::info!("CODEBOT_UPDATE_URL is not a valid update server URL. CodeBot does not use it.");
        }
        let saved = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) if value.is_object() => saved_of(&value),
                Ok(_) => None,
                Err(error) => {
                    tracing::info!("The saved update server URL could not be read: {error}");
                    None
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::info!("The saved update server URL could not be read: {error}");
                None
            }
        };
        let feed = Self { path, environment, build, saved: Mutex::new(saved) };
        feed.log_source();
        feed
    }

    fn log_source(&self) {
        match self.current() {
            Feed { url: None, .. } => tracing::info!("No update server URL is set."),
            Feed { source: Some(source), .. } => tracing::info!("The update server URL comes from {source}."),
            Feed { .. } => {}
        }
    }

    /// `current()`.
    pub fn current(&self) -> Feed {
        let saved = self.saved.lock().unwrap_or_else(|e| e.into_inner()).clone();
        resolve(saved.as_deref(), self.environment.as_deref(), self.build.as_deref())
    }

    /// `setSavedUrl`: `None` or blank removes the saved URL.
    pub fn set_saved(&self, input: Option<&str>) -> Result<Feed, String> {
        let url = match input {
            Some(text) if !text.trim().is_empty() => Some(parse(text).map_err(|problem| problem.message().to_owned())?),
            _ => None,
        };
        let before = self.current();
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder).map_err(|_| URL_NOT_SAVED.to_owned())?;
        }
        crate::prefs::write_json_atomically(&self.path, &json!({ "version": 1, "url": url })).map_err(|_| URL_NOT_SAVED.to_owned())?;
        *self.saved.lock().unwrap_or_else(|e| e.into_inner()) = url;
        let feed = self.current();
        if feed.url != before.url {
            self.log_source();
        }
        Ok(feed)
    }
}

/// `parseSetAppUpdateFeedInput`.
pub fn parse_set_input(input: &Value) -> Result<Option<String>, String> {
    let url = input.as_object().and_then(|object| object.get("url")).ok_or(URL_REQUIRED)?;
    match url {
        Value::Null => Ok(None),
        Value::String(text) if text.encode_utf16().count() > URL_MAX_LENGTH => Err(URL_TOO_LONG.into()),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(URL_REQUIRED.into()),
    }
}

/// The service of the app (data folder, environment, build).
pub fn for_app(user_data: &Path, packaged: bool) -> UpdateFeed {
    UpdateFeed::load(user_data.join(UPDATE_FEED_FILE), std::env::var(ENVIRONMENT_VARIABLE).ok(), build_url(packaged))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_checked_as_in_electron() {
        assert_eq!(parse("https://example.com/updates"), Ok("https://example.com/updates/".into()));
        assert_eq!(parse("  https://example.com/u/?k=1#x "), Ok("https://example.com/u/?k=1".into()));
        assert_eq!(parse(""), Err(Problem::Empty));
        assert_eq!(parse("ftp://example.com/"), Err(Problem::Invalid));
        assert_eq!(parse("not a url"), Err(Problem::Invalid));
        assert_eq!(parse("https://user:pw@example.com/"), Err(Problem::Credentials));
        assert_eq!(parse("http://example.com/"), Err(Problem::Insecure));
        for private in [
            "http://localhost:8080/",
            "http://nas/",
            "http://box.local/",
            "http://box.home.arpa/",
            "http://10.0.0.2/",
            "http://172.16.1.1/",
            "http://192.168.1.10/",
            "http://169.254.0.1/",
            "http://100.64.0.1/",
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[::ffff:192.168.0.1]/",
        ] {
            assert!(parse(private).is_ok(), "{private}");
        }
        for public in ["http://172.32.0.1/", "http://8.8.8.8/", "http://[2001:db8::1]/", "http://example.lan.com/"] {
            assert_eq!(parse(public), Err(Problem::Insecure), "{public}");
        }
        assert_eq!(parse(&format!("https://example.com/{}", "a".repeat(URL_MAX_LENGTH))), Err(Problem::Invalid));
    }

    #[test]
    fn the_feed_comes_from_settings_then_environment_then_build() {
        let feed = resolve(Some("https://a.test/x"), Some("https://b.test/"), Some(RELEASE_FEED_URL));
        assert_eq!(feed, Feed { url: Some("https://a.test/x/".into()), source: Some("settings"), saved_url: Some("https://a.test/x/".into()) });
        let feed = resolve(Some("http://public.example/"), Some("bad"), Some(RELEASE_FEED_URL));
        assert_eq!((feed.url.as_deref(), feed.source, feed.saved_url), (Some(RELEASE_FEED_URL), Some("build"), None));
        assert_eq!(resolve(None, None, None).to_json(), json!({ "url": null, "source": null, "savedUrl": null }));
        assert_eq!(build_url(false), None);
        assert_eq!(build_url(true).as_deref(), Some(RELEASE_FEED_URL));
        assert_eq!(file_url(RELEASE_FEED_URL, TAURI_MANIFEST).unwrap().as_str(), "https://github.com/ibrahimbisen/CodeBot/releases/latest/download/tauri-latest.json");
        assert_eq!(file_url("https://u.test/f/?t=1", TAURI_MANIFEST).unwrap().as_str(), "https://u.test/f/tauri-latest.json?t=1");
    }

    #[test]
    fn the_saved_url_is_kept_in_its_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(UPDATE_FEED_FILE);
        let feed = UpdateFeed::load(path.clone(), None, Some(RELEASE_FEED_URL.into()));
        assert_eq!(feed.current().source, Some("build"));
        assert_eq!(feed.set_saved(Some("http://example.com/")), Err(URL_INSECURE.into()));
        let changed = feed.set_saved(Some("https://mirror.test/codebot")).unwrap();
        assert_eq!((changed.url.as_deref(), changed.source), (Some("https://mirror.test/codebot/"), Some("settings")));
        let stored: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(stored, json!({ "version": 1, "url": "https://mirror.test/codebot/" }));
        let again = UpdateFeed::load(path.clone(), None, None);
        assert_eq!(again.current().saved_url.as_deref(), Some("https://mirror.test/codebot/"));
        assert_eq!(again.set_saved(Some("  ")).unwrap().url, None);
        assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(), json!({ "version": 1, "url": null }));
        assert_eq!(parse_set_input(&json!({ "url": null })), Ok(None));
        assert_eq!(parse_set_input(&json!({})), Err(URL_REQUIRED.into()));
        assert_eq!(parse_set_input(&json!({ "url": 3 })), Err(URL_REQUIRED.into()));
        assert_eq!(parse_set_input(&json!({ "url": "a".repeat(URL_MAX_LENGTH + 1) })), Err(URL_TOO_LONG.into()));
    }

    #[test]
    fn the_updater_config_names_the_release_feed() {
        let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.updater.conf.json")).unwrap();
        let config: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(config["bundle"]["createUpdaterArtifacts"], json!(true));
        let updater = &config["plugins"]["updater"];
        let release = file_url(RELEASE_FEED_URL, TAURI_MANIFEST).unwrap();
        assert_eq!(updater["endpoints"], json!([release.as_str()]));
        // The release feed is https: the plugin must refuse http (no insecure transport in a release).
        assert!(updater.get("dangerousInsecureTransportProtocol").is_none());
        // `quitAndInstall(false, true)`: the installer shows its progress and starts the app again.
        assert_eq!(updater["windows"]["installMode"], json!("passive"));
    }

    #[test]
    fn the_release_config_never_uses_the_spike_identifier() {
        for file in ["tauri.release.conf.json", "tauri.updater.conf.json", "tauri.velm.conf.json"] {
            let text = std::fs::read_to_string(format!("{}/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            assert!(!text.contains("tauri-spike"), "{file}");
        }
        let release = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.release.conf.json")).unwrap();
        let release: Value = serde_json::from_str(&release).unwrap();
        assert_eq!(release["identifier"], json!("app.codebot.desktop"));
    }

    #[test]
    fn the_electron_sources_are_the_ported_ones() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let read = |path: &str| std::fs::read_to_string(format!("{root}/{path}")).unwrap();
        let feed = read("src/main/app-update/update-feed.ts");
        assert!(feed.contains("export const UPDATE_FEED_FILE = \"codebot-update-feed-v1.json\";"));
        assert!(feed.contains("const URL_MAX_LENGTH = 2_048;"));
        assert!(feed.contains("[\".localhost\", \".local\", \".lan\", \".home\", \".home.arpa\", \".internal\", \".localdomain\"]"));
        assert!(read("packages/contracts/src/release-repository.ts").contains("export const RELEASE_REPOSITORY = \"ibrahimbisen/CodeBot\";"));
        assert!(read("scripts/codebot/electron-builder.ts").contains("if (value === undefined) return RELEASE_FEED_URL;"));
        let texts = read("packages/i18n/src/messages/en/error/appUpdate.ts");
        for text in [URL_INVALID, URL_CREDENTIALS, URL_NOT_SAVED, NO_SERVER] {
            assert!(texts.contains(&serde_json::to_string(text).unwrap()), "{text}");
        }
        assert!(texts.contains(&format!("\"error.appUpdate.urlInsecure\":\n    {}", serde_json::to_string(URL_INSECURE).unwrap())));
        let handlers = read("src/main/ipc/app-update-handlers.ts");
        assert!(handlers.contains(&format!("throw new Error(\"{URL_REQUIRED}\");")) && handlers.contains(&format!("throw new Error(\"{URL_TOO_LONG}\");")));
    }
}
