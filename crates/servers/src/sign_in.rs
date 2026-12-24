//! The sign-in of a site on this computer for a tab of a joined server (`browser-sign-in-page.ts`, the cookies and the
//! local storage of `local-sign-in-window.ts`): which pages and cookies belong to the site, and what goes to the host.
use codebot_team::js::utf16_len;
use serde_json::{Value, json};
use std::sync::OnceLock;

/// `BROWSER_SIGN_IN_CAPABILITY`.
pub const SIGN_IN: &str = "browser-sign-in";
/// `BROWSER_SIGN_IN_STORAGE_CAPABILITY`.
pub const SIGN_IN_STORAGE: &str = "browser-sign-in-storage-v1";

const COOKIE_LIMIT: usize = 150;
const COOKIE_TEXT_LIMIT: usize = 4_096;
const COOKIE_DOMAIN_LIMIT: usize = 253;
const COOKIE_PATH_LIMIT: usize = 1_024;
const STORAGE_ENTRY_LIMIT: usize = 1_000;
const STORAGE_TEXT_LIMIT: usize = 256 * 1_024;

/// What a sign-in on this computer brought for the site `host`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SignIn {
    pub host: String,
    /// The cookies of [`site_cookies`].
    pub cookies: Vec<Value>,
    /// The local storage of [`site_storage`].
    pub storage: Option<Value>,
    /// The page that the window here shows.
    pub page: Option<String>,
}

impl SignIn {
    /// Nothing to send: the site kept no sign-in here.
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty() && self.storage.as_ref().is_none_or(|storage| storage["entries"] == json!([]))
    }
}

fn web_url(url: &str) -> Option<url::Url> {
    url::Url::parse(url).ok().filter(|url| matches!(url.scheme(), "http" | "https"))
}

/// `browserSignInCookieFitsHost(cookieDomain, host)`.
pub fn cookie_fits_host(cookie_domain: &str, host: &str) -> bool {
    let domain = cookie_domain.strip_prefix('.').unwrap_or(cookie_domain).to_lowercase();
    let page = host.to_lowercase();
    let label = |label: &str| !label.is_empty() && label.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if page.is_empty() || !domain.split('.').all(label) {
        return false;
    }
    domain == page || (domain.contains('.') && page.ends_with(&format!(".{domain}"))) || domain.ends_with(&format!(".{page}"))
}

/// `isBrowserSignInAddress(url)`: the address of a sign-in page.
pub fn is_sign_in_address(url: &str) -> bool {
    static WORD: OnceLock<regex::Regex> = OnceLock::new();
    let word = WORD.get_or_init(|| {
        let words = "log-?in|sign-?in|sign-?up|auth[a-z0-9_]*|flow|challenge|verify|verification|2fa|mfa|otp|password|register|reset|recover[a-z0-9_]*|forgot|checkpoint|access|sso|session";
        regex::Regex::new(&format!("(?i)(?:^|[^a-z])(?:{words})(?:$|[^a-z])")).unwrap_or_else(|_| unreachable!())
    });
    web_url(url).is_some_and(|url| word.is_match(url.path()) || url.query().is_some_and(|query| word.is_match(query)))
}

/// `isBrowserSignInSite(url, host)`: a page of the site, or of another host of its domain.
pub fn is_sign_in_site(url: &str, host: &str) -> bool {
    let Some(page) = web_url(url).and_then(|url| url.host_str().map(str::to_lowercase)) else { return false };
    let site = psl::domain_str(host).map(str::to_lowercase);
    cookie_fits_host(&page, host) || (site.is_some() && site.as_deref() == psl::domain_str(&page))
}

/// `isBrowserSignedInPage(url, host)`.
pub fn is_signed_in_page(url: &str, host: &str) -> bool {
    is_sign_in_site(url, host) && !is_sign_in_address(url)
}

/// `collect()`: the cookies of the site (`{ name, value, domain, path, secure, httpOnly, sameSite, expirationDate }`), without
/// the ones that are bound to the address of this computer.
pub fn site_cookies(cookies: &[Value], host: &str) -> Vec<Value> {
    let text = |cookie: &Value, key: &str| cookie[key].as_str().unwrap_or_default().to_string();
    let fits = |cookie: &&Value| {
        let (name, value, domain, path) = (text(cookie, "name"), text(cookie, "value"), text(cookie, "domain"), text(cookie, "path"));
        cookie_fits_host(&domain, host)
            && !name.starts_with("__cf")
            && !name.starts_with("cf_")
            && utf16_len(&name) + utf16_len(&value) <= COOKIE_TEXT_LIMIT
            && utf16_len(&domain) <= COOKIE_DOMAIN_LIMIT
            && utf16_len(&path) <= COOKIE_PATH_LIMIT
    };
    cookies.iter().filter(fits).take(COOKIE_LIMIT).cloned().collect()
}

/// `signInStorage(value)`: `{ origin, entries: [{ name, value }] }` of the page, as much of it as the host takes.
pub fn site_storage(value: &Value, host: &str) -> Option<Value> {
    let origin = value["origin"].as_str()?;
    let page = web_url(origin)?;
    if page.host_str() != Some(host) || page.origin().ascii_serialization() != origin {
        return None;
    }
    let mut entries = Vec::new();
    let mut size = 0;
    for entry in value["entries"].as_array()? {
        let (Some(name), Some(stored)) = (entry["name"].as_str(), entry["value"].as_str()) else { continue };
        let length = entry["name"].to_string().len() + entry["value"].to_string().len();
        if entries.len() < STORAGE_ENTRY_LIMIT && size + length <= STORAGE_TEXT_LIMIT {
            size += length;
            entries.push(json!({ "name": name, "value": stored }));
        }
    }
    Some(json!({ "origin": origin, "entries": entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_belongs_to_its_host_and_to_the_domains_above_and_below_it() {
        for (domain, host) in [
            ("a.test", "a.test"),
            (".a.test", "www.a.test"),
            ("accounts.a.test", "a.test"),
            ("localhost", "localhost"),
            ("A.TEST", "a.test"),
        ] {
            assert!(cookie_fits_host(domain, host), "{domain} {host}");
        }
        for (domain, host) in [("b.test", "a.test"), ("test", "a.test"), ("xa.test", "a.test"), ("", "a.test"), ("a.test", ""), ("a..test", "a.test")] {
            assert!(!cookie_fits_host(domain, host), "{domain} {host}");
        }
    }

    #[test]
    fn a_sign_in_page_is_known_by_its_address() {
        for url in [
            "https://a.test/login",
            "https://a.test/log-in?next=1",
            "https://a.test/oauth2/authorize",
            "https://a.test/?flow=x",
            "https://a.test/v2/challenge/pwd",
            "https://a.test/account/recovery",
        ] {
            assert!(is_sign_in_address(url), "{url}");
        }
        for url in ["https://a.test/", "https://a.test/inbox", "https://login.a.test/", "https://a.test/blogins", "ftp://a.test/login", "about:blank"] {
            assert!(!is_sign_in_address(url), "{url}");
        }
    }

    #[test]
    fn a_site_is_its_registrable_domain() {
        assert!(is_sign_in_site("https://accounts.google.com/x", "mail.google.com"));
        assert!(is_sign_in_site("http://localhost:8080/", "localhost"));
        assert!(!is_sign_in_site("https://ann.github.io/", "bob.github.io"), "two sites of one hosting service");
        assert!(!is_sign_in_site("https://google.com.evil.test/", "google.com"));
        assert!(!is_sign_in_site("about:blank", "google.com"));
        assert!(is_signed_in_page("https://mail.google.com/mail/u/0", "mail.google.com"));
        assert!(!is_signed_in_page("https://accounts.google.com/signin/v2", "mail.google.com"));
    }

    #[test]
    fn only_the_cookies_of_the_site_go_to_the_host() {
        let cookie = |name: &str, value: &str, domain: &str| json!({ "name": name, "value": value, "domain": domain, "path": "/" });
        let all = [
            cookie("sid", "1", ".a.test"),
            cookie("other", "1", "b.test"),
            cookie("__cf_bm", "1", ".a.test"),
            cookie("cf_clearance", "1", ".a.test"),
            cookie("big", &"x".repeat(4_096), "a.test"),
        ];
        assert_eq!(site_cookies(&all, "www.a.test"), [all[0].clone()]);
        let many: Vec<Value> = (0..200).map(|n| cookie(&format!("c{n}"), "1", "a.test")).collect();
        assert_eq!(site_cookies(&many, "a.test").len(), COOKIE_LIMIT);
    }

    #[test]
    fn the_storage_is_the_one_of_the_page_and_not_larger_than_the_host_takes() {
        let read = json!({ "origin": "https://a.test", "entries": [{ "name": "token", "value": "x", "more": 1 }, { "name": 1 }, { "name": "big", "value": "x".repeat(STORAGE_TEXT_LIMIT) }] });
        let kept = json!({ "origin": "https://a.test", "entries": [{ "name": "token", "value": "x" }] });
        assert_eq!(site_storage(&read, "a.test"), Some(kept));
        assert_eq!(site_storage(&read, "b.test"), None);
        for origin in [json!("https://a.test/path"), json!("null"), Value::Null] {
            assert_eq!(site_storage(&json!({ "origin": origin, "entries": [] }), "a.test"), None);
        }
    }

    #[test]
    fn a_sign_in_without_cookies_and_entries_is_empty() {
        let storage = |entries: Value| Some(json!({ "origin": "https://a.test", "entries": entries }));
        assert!(SignIn::default().is_empty());
        assert!(SignIn { storage: storage(json!([])), ..SignIn::default() }.is_empty());
        assert!(!SignIn { storage: storage(json!([{ "name": "a", "value": "b" }])), ..SignIn::default() }.is_empty());
        assert!(!SignIn { cookies: vec![json!({})], ..SignIn::default() }.is_empty());
    }
}
