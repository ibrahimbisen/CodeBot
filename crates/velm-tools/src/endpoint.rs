//! Where the running velmd is, and its token.
//!
//! In the app, `velm-host` (stream VC) supervises velmd in the same core process and knows the port and the token of
//! the current start; the core wires it in with [`set_locator`]. Without that, [`DefaultLocator`] looks in two places:
//! `<CODEBOT_USER_DATA>/velm/runtime.json` (`{"url", "token"}`, the file VC proposed for the native app; loopback URLs
//! only) and then the developer variables `CODEBOT_VELM_URL` and `CODEBOT_VELM_TOKEN`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// One running velmd: its base URL (`http://127.0.0.1:<port>`, no trailing slash) and the bearer token it wants.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub token: Option<String>,
}

impl Endpoint {
    pub fn new(url: impl Into<String>, token: Option<String>) -> Self {
        let url = url.into();
        Self { url: url.trim().trim_end_matches('/').to_owned(), token: token.filter(|t| !t.trim().is_empty()) }
    }
}

// The token never reaches a log line.
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// Finds the running velmd. `Err` is a sentence for the agent (why there is none and what to do).
pub trait Locate: Send + Sync {
    fn locate(&self) -> Result<Endpoint, String>;

    /// velmd's data folder, when the locator knows it: the tools never write a file into it.
    fn data_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Shows board `id` in the app's Velm tab. `Err` is a sentence for the agent. Only a locator
    /// that runs inside the app can do this (`rpc::register`, feature `host`).
    fn show_board(&self, _id: &str) -> Result<(), String> {
        Err(NO_APP.to_owned())
    }
}

impl<F> Locate for F
where
    F: Fn() -> Result<Endpoint, String> + Send + Sync,
{
    fn locate(&self) -> Result<Endpoint, String> {
        self()
    }
}

pub(crate) const NO_APP: &str =
    "These Velm tools run outside CodeBot's window, so they cannot show a board. Ask the user to open it in the Velm tab.";

pub(crate) const NOT_RUNNING: &str =
    "Velm is not running, so its boards cannot be reached. Open Velm in CodeBot, wait until it has loaded, then try again.";

pub const URL_VARIABLE: &str = "CODEBOT_VELM_URL";
pub const TOKEN_VARIABLE: &str = "CODEBOT_VELM_TOKEN";

/// `runtime.json`, then the two developer variables.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultLocator;

impl Locate for DefaultLocator {
    fn locate(&self) -> Result<Endpoint, String> {
        if let Some(found) = from_runtime_file() {
            return Ok(found);
        }
        developer_endpoint(std::env::var(URL_VARIABLE).ok(), std::env::var(TOKEN_VARIABLE).ok())
    }

    fn data_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("CODEBOT_VELM_DATA_DIR").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(dir));
        }
        let data = std::env::var_os("CODEBOT_USER_DATA").filter(|v| !v.is_empty())?;
        Some(PathBuf::from(data).join("velm"))
    }
}

/// The developer variables' velmd: [`URL_VARIABLE`] and [`TOKEN_VARIABLE`].
fn developer_endpoint(url: Option<String>, token: Option<String>) -> Result<Endpoint, String> {
    match url.filter(|v| !v.trim().is_empty()) {
        // The token goes wherever the URL says: only to this machine, like the runtime file.
        Some(url) if is_loopback_url(&url) => Ok(Endpoint::new(url, token)),
        Some(_) => Err(format!("{URL_VARIABLE} must be a velmd on this computer (http://127.0.0.1:<port>).")),
        None => Err(NOT_RUNNING.to_owned()),
    }
}

fn runtime_file() -> Option<PathBuf> {
    let data = std::env::var_os("CODEBOT_USER_DATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(data).join("velm").join("runtime.json"))
}

fn from_runtime_file() -> Option<Endpoint> {
    let text = std::fs::read_to_string(runtime_file()?).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let url = value.get("url")?.as_str()?;
    // The token goes wherever the URL says, so a file can only name this machine.
    if !is_loopback_url(url) {
        return None;
    }
    let token = value.get("token").and_then(|t| t.as_str()).map(str::to_owned);
    Some(Endpoint::new(url, token))
}

/// `http://127.0.0.1:<port>`, `http://localhost:<port>` or `http://[::1]:<port>`, with an optional trailing slash.
pub fn is_loopback_url(url: &str) -> bool {
    let Some(rest) = url.trim().strip_prefix("http://") else { return false };
    let host_port = rest.trim_end_matches('/');
    let Some((host, port)) = host_port.rsplit_once(':') else { return false };
    matches!(host, "127.0.0.1" | "localhost" | "[::1]") && !port.is_empty() && port.parse::<u16>().is_ok()
}

static INSTALLED: RwLock<Option<Arc<dyn Locate>>> = RwLock::new(None);

/// Installs the locator the tools use from now on (the core wires `velm-host` here). Replaces any earlier one.
pub fn set_locator(locator: Arc<dyn Locate>) {
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(locator);
}

/// Removes an installed locator, so [`DefaultLocator`] answers again.
pub fn clear_locator() {
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = None;
}

fn installed() -> Arc<dyn Locate> {
    INSTALLED.read().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| Arc::new(DefaultLocator))
}

/// The installed locator, or [`DefaultLocator`].
pub fn locate() -> Result<Endpoint, String> {
    installed().locate()
}

/// velmd's data folder as the installed locator knows it.
pub fn data_dir() -> Option<PathBuf> {
    installed().data_dir()
}

/// Shows a board in the app's Velm tab through the installed locator.
pub fn show_board(id: &str) -> Result<(), String> {
    installed().show_board(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_urls_count_as_this_machine() {
        for good in ["http://127.0.0.1:8787", "http://localhost:1/", "http://[::1]:65535"] {
            assert!(is_loopback_url(good), "{good}");
        }
        for bad in [
            "https://127.0.0.1:8787",
            "http://127.0.0.1",
            "http://example.com:80",
            "http://127.0.0.1:99999",
            "http://127.0.0.1.evil.com:80",
            "",
        ] {
            assert!(!is_loopback_url(bad), "{bad}");
        }
    }

    #[test]
    fn the_developer_url_names_this_computer_or_nothing() {
        let found = developer_endpoint(Some("http://127.0.0.1:8787/".into()), Some("k".repeat(32))).unwrap();
        assert_eq!((found.url.as_str(), found.token.as_deref()), ("http://127.0.0.1:8787", Some("k".repeat(32).as_str())));
        let error = developer_endpoint(Some("http://example.com:8787".into()), Some("secret".into())).unwrap_err();
        assert!(error.contains("must be a velmd on this computer") && !error.contains("secret"), "{error}");
        assert!(developer_endpoint(Some("https://127.0.0.1:8787".into()), None).is_err());
        assert_eq!(developer_endpoint(Some("  ".into()), Some("x".into())).unwrap_err(), NOT_RUNNING);
        assert_eq!(developer_endpoint(None, None).unwrap_err(), NOT_RUNNING);
    }

    #[test]
    fn an_endpoint_is_normalised_and_hides_its_token() {
        let endpoint = Endpoint::new(" http://127.0.0.1:9/ ", Some("secret".into()));
        assert_eq!(endpoint.url, "http://127.0.0.1:9");
        assert!(!format!("{endpoint:?}").contains("secret"));
        assert_eq!(Endpoint::new("http://x", Some("  ".into())).token, None);
    }
}
