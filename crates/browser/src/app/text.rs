//! Texts, errors and address rules of the renderer side of the browser (the TS `BrowserHost` and its IPC handlers).
//!
//! Errors: in Electron a handler throws an `Error`; `withReference` (`src/main/trusted-ipc.ts`) gives it the reference
//! of `errorReference` (`packages/user-errors/src/reference.ts`) when it has one. The browser errors are plain `Error`s,
//! so only the message rules apply ([`message_reference`]). A `TypeError` (`new URL` of a bad address) gets no
//! reference and keeps its name in the text.
use regex::Regex;
use std::sync::OnceLock;

/// The English source texts (`packages/i18n/src/messages/en/error/*.ts`, `browser.ts`) that this module uses. A test
/// compares them with the catalog.
pub const SOURCE_TEXTS: &[(&str, &str)] = &[
    ("error.advanced.browserOff", "The browser is off. The user can turn it on in Settings > General > Browser."),
    ("error.backend.browserUrlRequired", "A browser URL is required."),
    ("error.backend.browserProfileMissing", "The browser profile of this agent no longer exists. Choose another profile in the agent settings."),
    ("error.backend.browserSessionInUse", "A tab still uses this browser session. Try again."),
    ("error.backend.browserUrlTooLong", "The browser URL is too long."),
    ("error.backend.browserUrlProtocol", "Only HTTP(S) browser URLs are allowed."),
    ("error.backend.browserTabLimit", "The browser can have up to {limit} open tabs."),
    ("error.backend.browserOpenFailed", "Unable to open {url}: {reason}"),
    ("error.backend.browserProxyUnreachable", "The proxy {name} does not answer, so the page did not open."),
    ("error.backend.browserProxySignInRefused", "The proxy {name} refused the sign-in, so the page did not open."),
    ("error.backend.browserSystemProxyFailed", "The proxy in the settings of the computer that runs CodeBot does not answer or refused the connection, so the page did not open. Check the proxy settings of that computer."),
    ("error.backend.browserProfileProxyOrSiteClosed", "The site or the proxy of this browser profile closed the connection with no answer, so the page did not open. If no site opens, check the proxy of the profile."),
    ("error.backend.browserProxyComputerUnreachable", "The computer that this profile uses does not answer, so the page did not open."),
    ("error.backend.browserProxyComputerLocalAddress", "The computer that this profile uses opens only public sites. It does not open addresses on a local network, so the page did not open."),
    ("error.backend.browserCertificateUntrusted", "The security certificate of this site is not trusted, so the page did not open."),
    ("error.backend.browserSignInUnsupported", "This remote host cannot take a sign-in from this computer."),
    ("error.backend.browserSignInOpenFailed", "CodeBot could not open the sign-in window."),
    ("error.backend.browserSignInLoadFailed", "CodeBot could not load the page in the sign-in window. Check the internet connection, then open the sign-in window again."),
    ("error.backend.browserSignInReadFailed", "CodeBot could not read the sign-in from the window."),
    ("error.backend.browserHttpSignInInactive", "This site no longer asks for a sign-in. Reload the page to try again."),
    ("error.backend.browserLocationFailed", "Could not set the location for the page."),
    ("error.backend.browserTabNotFound", "Browser tab not found."),
    ("error.backend.browserUserControlBusy", "This browser tab waits for a secret. Answer the secret request first."),
    ("error.backend.browserTeachBusy", "Another person controls this browser tab. Try again when they finish."),
    ("error.backend.browserTeachUnavailable", "This browser tab has no agent that can learn a task."),
    ("error.backend.browserViewProtected", "Browser view is protected during authentication."),
    ("error.backend.browserPreviewPageChanged", "The browser page changed during the preview. Try again."),
    ("error.backend.browserViewFailed", "The live view of this page failed."),
    ("error.backend.browserDropFailed", "Reload the page, then drop the files again."),
    ("error.backend.browserDropOtherComputer", "The page is on another computer. Attach the files to a message and ask the agent to put them on the page."),
    ("error.backend.browserViewHidden", "This page can show a password or a card number that CodeBot entered. The live view comes back when the page changes."),
    ("error.backend.popupSecureInput", "Popups are blocked during secure input. Finish or cancel secure input, then retry from the page."),
    ("error.backend.popupUnsupportedAddress", "This popup uses an unsupported address. Use an HTTP or HTTPS sign-in option on the page."),
    ("error.backend.popupTabLimit", "The browser tab limit was reached. Close a tab, then retry from the page."),
    ("browser.panel.label", "Browser"),
];

/// `sourceText(key, params)`: the English text with `{name}` placeholders filled.
pub fn source_text(key: &str, params: &[(&str, &str)]) -> String {
    let text = SOURCE_TEXTS.iter().find(|(k, _)| *k == key).map(|(_, t)| *t).unwrap_or(key);
    let mut out = text.to_string();
    for (name, value) in params {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// `INPUT_LIMITS` (`packages/contracts/src/input-limits.ts`).
pub const IDENTIFIER_LIMIT: usize = 128;
pub const BROWSER_URL_LIMIT: usize = 8_192;
pub const BROWSER_TABS_LIMIT: usize = 25;
pub const BROWSER_COORDINATE_LIMIT: f64 = 100_000.0;
pub const BROWSER_DIMENSION_LIMIT: f64 = 16_384.0;

/// The error of one browser channel call: Electron's message, and the reference that `withReference` gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct AppError {
    pub message: String,
    pub reference: Option<String>,
}

impl AppError {
    /// `new Error(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        let message = message.into();
        let reference = message_reference(&message);
        Self { message, reference }
    }

    /// `new Error(sourceText(key, params))`.
    pub fn text(key: &str, params: &[(&str, &str)]) -> Self {
        Self::new(source_text(key, params))
    }

    /// A `TypeError` (`new URL` of a bad address): no reference, and the renderer reads `TypeError: <message>`.
    pub fn type_error(message: &str) -> Self {
        Self { message: format!("TypeError: {message}"), reference: None }
    }

    /// `String(error)` of the error as `browserOpenFailed` puts it in its text.
    pub fn as_reason(&self) -> String {
        if self.message.starts_with("TypeError: ") { self.message.clone() } else { format!("Error: {}", self.message) }
    }
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for AppError {}

impl From<Box<dyn std::error::Error + Send + Sync>> for AppError {
    fn from(error: Box<dyn std::error::Error + Send + Sync>) -> Self {
        Self::new(error.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid pattern"))
}

/// `safeReference`.
pub fn safe_reference(value: &str) -> bool {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    (3..=64).contains(&value.chars().count())
        && regex(&PATTERN, r"^[a-z][a-z0-9_-]{0,15}(?:/[A-Za-z0-9_.-]{1,40}){1,3}$").is_match(value)
}

fn reference_from(parts: &[&str]) -> Option<String> {
    static PART: OnceLock<Regex> = OnceLock::new();
    let safe: Vec<&str> = parts.iter().copied().filter(|p| regex(&PART, r"^[A-Za-z0-9_.-]{1,40}$").is_match(p)).collect();
    if safe.is_empty() {
        return None;
    }
    let joined = safe.join("/");
    safe_reference(&joined).then_some(joined)
}

fn code_reference(code: &str) -> Option<String> {
    static SQLITE: OnceLock<Regex> = OnceLock::new();
    static ERRNO: OnceLock<Regex> = OnceLock::new();
    if regex(&SQLITE, r"^SQLITE_[A-Z_]+$").is_match(code) {
        return reference_from(&["sqlite", code]);
    }
    if regex(&ERRNO, r"^(?:E[A-Z_]+|ERR_[A-Z_]+)$").is_match(code) {
        return reference_from(&["errno", code]);
    }
    reference_from(&["code", code])
}

/// `normalizeMessage`: the text without `Error invoking remote method '...':` and `<Name>Error[ref]:` prefixes (but
/// not `TypeError:`, `SyntaxError:`, `ReferenceError:`, `RangeError:`).
fn normalize_message(message: &str) -> String {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    let mut rest = message.trim();
    loop {
        let before = rest;
        if let Some(after) = rest.strip_prefix("Error invoking remote method '")
            && let Some(close) = after.find("':")
            && close > 0
            && !after[..close].contains('\'')
        {
            rest = after[close + 2..].trim_start();
        }
        let runtime = ["TypeError:", "SyntaxError:", "ReferenceError:", "RangeError:"].iter().any(|p| rest.starts_with(p));
        if !runtime && let Some(found) = regex(&PREFIX, r"^(?:[A-Z][A-Za-z0-9_]*)?Error(?:\[ref:[^\]\s]*\])?:\s*").find(rest) {
            rest = &rest[found.end()..];
        }
        if rest == before {
            return rest.to_string();
        }
    }
}

fn errno_code(message: &str) -> Option<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let captures = regex(&PATTERN, r"^(?:[a-z]+\s+)?(E[A-Z_]+)").captures(message)?;
    let code = captures.get(1)?;
    match message[code.end()..].chars().next() {
        None | Some(':') => Some(code.as_str().to_string()),
        Some(c) if c.is_whitespace() => Some(code.as_str().to_string()),
        _ => None,
    }
}

/// The rules of `errorReference` for an `Error` named `Error` with no `reference`, `status`, `code` or `_tag`: a carried
/// reference, an errno, SQLite or `ERR_` token, an HTTP status, a network failure.
pub fn message_reference(raw: &str) -> Option<String> {
    static CARRIER: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    static HTTP: OnceLock<Regex> = OnceLock::new();
    static NETWORK: OnceLock<Regex> = OnceLock::new();
    if let Some(captures) = regex(&CARRIER, r"(?:^|\s)(?:[A-Z][A-Za-z0-9_]*)?Error\[ref:([^\]\s]{1,64})\]:").captures(raw) {
        let carried = captures.get(1).map(|m| m.as_str()).unwrap_or_default();
        if safe_reference(carried) {
            return Some(carried.to_string());
        }
    }
    let message = normalize_message(raw);
    let token = errno_code(&message).or_else(|| {
        regex(&TOKEN, r"(?-u:\b)(SQLITE_[A-Z_]+|ERR_[A-Z_]+|E(?:CONN|NOT|AI_|TIMEDOUT)[A-Z_]*)(?-u:\b)")
            .captures(&message)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
    });
    if let Some(token) = token {
        return code_reference(&token);
    }
    if let Some(captures) = regex(&HTTP, r"^(?:HTTP )?([1-5][0-9][0-9])(?:(?-u:\b)|:)").captures(&message) {
        return reference_from(&["http", captures.get(1).map(|m| m.as_str()).unwrap_or_default()]);
    }
    let network = regex(
        &NETWORK,
        r"(?i)^(?:TypeError: )?(?:Failed to fetch|fetch failed|Network request failed|Load failed|NetworkError when attempting to fetch resource\.)$",
    );
    network.is_match(&message).then(|| "network/fetch".to_string())
}

/// JavaScript's `String.prototype.trim` (white space and line ends, with U+FEFF).
pub fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// `string.length` of JavaScript (UTF-16 code units).
pub fn js_len(value: &str) -> usize {
    value.encode_utf16().count()
}

/// `string.slice(0, units)` of JavaScript (a split surrogate pair becomes U+FFFD, as `TextDecoder` would show it).
pub fn js_slice(value: &str, units: usize) -> String {
    let code: Vec<u16> = value.encode_utf16().take(units).collect();
    String::from_utf16_lossy(&code)
}

/// `normalizeBrowserUrl` (`src/backend/browser-policy.ts`).
pub fn normalize_browser_url(input: &str) -> AppResult<String> {
    static SCHEME: OnceLock<Regex> = OnceLock::new();
    let value = js_trim(input);
    if value.is_empty() {
        return Err(AppError::text("error.backend.browserUrlRequired", &[]));
    }
    if js_len(value) > BROWSER_URL_LIMIT {
        return Err(AppError::text("error.backend.browserUrlTooLong", &[]));
    }
    let with_protocol = if regex(&SCHEME, r"(?i)^[a-z][a-z0-9+.-]*:").is_match(value) { value.to_string() } else { format!("https://{value}") };
    let url = url::Url::parse(&with_protocol).map_err(|_| AppError::type_error("Invalid URL"))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(AppError::text("error.backend.browserUrlProtocol", &[]));
    }
    Ok(url.to_string())
}

/// `isPersistableBrowserUrl`.
pub fn is_persistable_browser_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| u.scheme() == "http" || u.scheme() == "https")
}

/// `persistentBrowserUrl` (`src/backend/browser-state.ts`).
pub fn persistent_browser_url(value: &str, popup: bool) -> String {
    let Ok(mut url) = url::Url::parse(value) else { return value.to_string() };
    if matches!(url.host_str(), Some("x.com" | "www.x.com")) && url.path() == "/i/jf/onboarding/web" {
        return "https://x.com/".to_string();
    }
    if popup {
        let _ = url.set_username("");
        let _ = url.set_password(None);
        const KEYS: [&str; 7] = ["code", "state", "access_token", "id_token", "refresh_token", "oauth_token", "oauth_verifier"];
        let kept: Vec<(String, String)> = url.query_pairs().filter(|(k, _)| !KEYS.contains(&k.as_ref())).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
        if kept.is_empty() {
            url.set_query(None);
        } else {
            url.query_pairs_mut().clear().extend_pairs(kept);
        }
        if let Some(fragment) = url.fragment().map(String::from) {
            let pairs: Vec<(String, String)> = url::form_urlencoded::parse(fragment.as_bytes()).into_owned().collect();
            if pairs.iter().any(|(k, _)| KEYS.contains(&k.as_str())) {
                let kept: Vec<(String, String)> = pairs.into_iter().filter(|(k, _)| !KEYS.contains(&k.as_str())).collect();
                let text = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(kept).finish();
                url.set_fragment(if text.is_empty() { None } else { Some(&text) });
            }
        }
    }
    url.to_string()
}

/// `USER_BROWSING_TEXT_CHARACTERS` and the path limit of `user-browsing-log.ts`.
const STEP_TEXT_CHARACTERS: usize = 80;
const STEP_PATH_CHARACTERS: usize = 120;

/// `stepText`: one line, at most `limit` UTF-16 units (the last one an ellipsis when cut).
pub fn step_text(text: &str, limit: Option<usize>) -> String {
    let limit = limit.unwrap_or(STEP_TEXT_CHARACTERS);
    let line = js_trim(&text.split(|c: char| c.is_whitespace() || c == '\u{feff}').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")).to_string();
    if js_len(&line) > limit { format!("{}…", js_slice(&line, limit - 1)) } else { line }
}

fn is_code_segment(segment: &str) -> bool {
    static HEX: OnceLock<Regex> = OnceLock::new();
    if js_len(segment) >= 32 {
        return true;
    }
    if !segment.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    regex(&HEX, r"(?i)^[0-9a-f-]{8,}$").is_match(segment)
        || (js_len(segment) >= 16 && segment.chars().any(|c| c.is_ascii_alphabetic()) && !segment.contains(['-', '.']))
}

/// `stepPlace`: host and path of an http(s) address, with code-like path parts as `:id`.
pub fn step_place(address: &str) -> Option<(String, String)> {
    let url = url::Url::parse(address).ok()?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return None;
    }
    let host = url.host_str().filter(|h| !h.is_empty())?;
    let path = url.path().split('/').map(|s| if is_code_segment(s) { ":id" } else { s }).collect::<Vec<_>>().join("/");
    Some((step_text(host, Some(STEP_PATH_CHARACTERS)), step_text(&path, Some(STEP_PATH_CHARACTERS))))
}

/// `new URL(value).hostname`, or `None`.
pub fn hostname(value: &str) -> Option<String> {
    url::Url::parse(value).ok().and_then(|u| u.host_str().map(|h| h.to_string())).filter(|h| !h.is_empty())
}

/// A random UUID v4 (`randomUUID`).
pub fn random_uuid() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_match_the_catalog() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let mut catalog = String::new();
        for file in ["error/advanced.ts", "error/backend.ts", "browser.ts"] {
            catalog.push_str(&std::fs::read_to_string(root.join(file)).expect("catalog file"));
        }
        let flat: String = catalog.split_whitespace().collect::<Vec<_>>().join(" ");
        for (key, text) in SOURCE_TEXTS {
            let quoted = serde_json::to_string(text).unwrap();
            assert!(flat.contains(&format!("\"{key}\": {quoted}")), "{key}");
        }
    }

    #[test]
    fn addresses_are_normalized_as_in_typescript() {
        assert_eq!(normalize_browser_url(" example.com ").unwrap(), "https://example.com/");
        assert_eq!(normalize_browser_url("http://127.0.0.1:8080/a?b=1").unwrap(), "http://127.0.0.1:8080/a?b=1");
        assert_eq!(normalize_browser_url("").unwrap_err().message, "A browser URL is required.");
        assert_eq!(normalize_browser_url("file:///etc").unwrap_err().message, "Only HTTP(S) browser URLs are allowed.");
        assert_eq!(normalize_browser_url("https://exa mple.com").unwrap_err(), AppError { message: "TypeError: Invalid URL".into(), reference: None });
        assert_eq!(normalize_browser_url(&"a".repeat(8_193)).unwrap_err().message, "The browser URL is too long.");
    }

    #[test]
    fn references_follow_the_message_rules() {
        assert_eq!(AppError::new("Unable to open https://a/: Error: net::ERR_NAME_NOT_RESOLVED").reference.as_deref(), Some("errno/ERR_NAME_NOT_RESOLVED"));
        assert_eq!(AppError::new("Unknown browser tab: x").reference, None);
        assert_eq!(AppError::new("ENOENT: no such file").reference.as_deref(), Some("errno/ENOENT"));
        assert_eq!(AppError::new("HTTP 503: down").reference.as_deref(), Some("http/503"));
    }

    #[test]
    fn steps_shorten_like_the_user_browsing_log() {
        assert_eq!(step_place("https://shop.example.com/orders/1234567890abcdef1234/items").unwrap(), ("shop.example.com".into(), "/orders/:id/items".into()));
        assert_eq!(step_place("https://a.com/u/550e8400-e29b-41d4-a716-446655440000").unwrap().1, "/u/:id");
        assert_eq!(step_place("about:blank"), None);
        assert_eq!(step_text("  a \n b  ", None), "a b");
        let long = "x".repeat(100);
        assert_eq!(js_len(&step_text(&long, None)), 80);
        assert!(step_text(&long, None).ends_with('…'));
    }

    #[test]
    fn popup_addresses_lose_their_secrets() {
        assert_eq!(persistent_browser_url("https://u:p@a.com/cb?code=1&x=2#state=3&y=4", true), "https://a.com/cb?x=2#y=4");
        assert_eq!(persistent_browser_url("https://a.com/cb?code=1", true), "https://a.com/cb");
        assert_eq!(persistent_browser_url("https://x.com/i/jf/onboarding/web", false), "https://x.com/");
        assert_eq!(persistent_browser_url("https://a.com/?code=1", false), "https://a.com/?code=1");
    }

    #[test]
    fn uuids_are_version_4() {
        let id = random_uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
    }
}
