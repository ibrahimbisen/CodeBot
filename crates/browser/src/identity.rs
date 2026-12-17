//! Browser identity: user agent, client hints and languages. Port of `backend/browser-identity.ts` and the language
//! helpers of `browser-policy.ts`, plus the mapping to CDP (`Emulation.setUserAgentOverride`).
//!
//! What cannot map 1:1 (Electron only):
//! - Electron rewrites request headers in `webRequest.onBeforeSendHeaders` and tracks `Accept-CH` itself
//!   (`BrowserHintRequests`). A separate Chromium sends `Sec-CH-UA*` itself from the user agent metadata, and honours
//!   `Accept-CH` natively, so the host only sets the metadata (all hints TS can send are in it) and does not rewrite
//!   headers. `BrowserHintRequests` is ported for completeness and is not used by the host.
//! - `browser_request_user_agent` adds ` Electron/<version>` for `accounts.google.com` (Google refuses an embedded
//!   browser that looks like plain Chrome). Chrome for Testing has no Electron version, so the function is ported
//!   (golden-tested) but the host never calls it.
//! - Chrome for Testing in headless mode says `HeadlessChrome/<v>`; `headless_to_chrome` turns that into `Chrome/<v>`
//!   before the same reduction TS does (`Chrome/<major>.0.0.0`).
//! - On Windows TS sends no `Sec-CH-UA-Platform-Version`; CDP wants a value, so the metadata says `10.0.0`.

use crate::{Res, text::is_js_space};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};

/// `\s(?:Electron|CodeBot)\/[^\s]+` removed everywhere, then `(\sChrome\/\d+)\.[\d.]+` -> `$1.0.0.0` (first match).
pub fn session_browser_user_agent(user_agent: &str) -> String {
    let c: Vec<char> = user_agent.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if is_js_space(c[i])
            && let Some(end) = product_end(&c, i + 1)
        {
            i = end;
            continue;
        }
        out.push(c[i]);
        i += 1;
    }
    reduce_chrome_version(&out)
}

/// After a whitespace at `start - 1`: `Electron/` or `CodeBot/` plus at least one non-space; returns the end.
fn product_end(c: &[char], start: usize) -> Option<usize> {
    for name in ["Electron/", "CodeBot/"] {
        let n: Vec<char> = name.chars().collect();
        if c.len() >= start + n.len() && c[start..start + n.len()] == n[..] {
            let mut end = start + n.len();
            while end < c.len() && !is_js_space(c[end]) {
                end += 1;
            }
            if end > start + n.len() {
                return Some(end);
            }
        }
    }
    None
}

fn reduce_chrome_version(ua: &str) -> String {
    let c: Vec<char> = ua.chars().collect();
    let key: Vec<char> = "Chrome/".chars().collect();
    let mut i = 0;
    while i + 1 + key.len() <= c.len() {
        if is_js_space(c[i]) && c[i + 1..i + 1 + key.len()] == key[..] {
            let d = i + 1 + key.len();
            let mut m = d;
            while m < c.len() && c[m].is_ascii_digit() {
                m += 1;
            }
            if m > d && m < c.len() && c[m] == '.' {
                let mut e = m + 1;
                while e < c.len() && (c[e].is_ascii_digit() || c[e] == '.') {
                    e += 1;
                }
                if e > m + 1 {
                    let mut out: String = c[..m].iter().collect();
                    out.push_str(".0.0.0");
                    out.extend(&c[e..]);
                    return out;
                }
            }
        }
        i += 1;
    }
    ua.to_string()
}

/// Headless Chrome announces itself; a normal browser does not.
pub fn headless_to_chrome(user_agent: &str) -> String {
    user_agent.replace("HeadlessChrome/", "Chrome/")
}

/// TS `browserRequestUserAgent` (kept for the golden test; see the module note).
pub fn browser_request_user_agent(url: &str, user_agent: &str, electron_version: &str) -> String {
    let clean = session_browser_user_agent(user_agent);
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(|h| h.trim_end_matches('.').to_string()));
    if host.as_deref() != Some("accounts.google.com") {
        return clean;
    }
    // `(Chrome\/[^\s]+)` -> `$1 Electron/<v>`, first match.
    let c: Vec<char> = clean.chars().collect();
    let key: Vec<char> = "Chrome/".chars().collect();
    for i in 0..c.len() {
        if c[i..].starts_with(&key) {
            let mut e = i + key.len();
            while e < c.len() && !is_js_space(c[e]) {
                e += 1;
            }
            if e > i + key.len() {
                let mut out: String = c[..e].iter().collect();
                out.push_str(&format!(" Electron/{electron_version}"));
                out.extend(&c[e..]);
                return out;
            }
        }
    }
    clean
}

const GREASE_CHARACTERS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];

/// `parseInt(version, 10)`: leading digits, else 0.
fn major(chrome_version: &str) -> usize {
    let d: String = chrome_version.trim_start().chars().take_while(char::is_ascii_digit).collect();
    d.parse().unwrap_or(0)
}

/// The two brands in the order TS sends them: `(brand, version)`.
pub fn brand_list(chrome_version: &str, full: bool) -> Vec<(String, String)> {
    let m = major(chrome_version);
    let grease_version = GREASE_VERSIONS[m % GREASE_VERSIONS.len()];
    let grease = (
        format!("Not{}A{}Brand", GREASE_CHARACTERS[m % GREASE_CHARACTERS.len()], GREASE_CHARACTERS[(m + 1) % GREASE_CHARACTERS.len()]),
        if full { format!("{grease_version}.0.0.0") } else { grease_version.to_string() },
    );
    let chromium = ("Chromium".to_string(), if full { chrome_version.to_string() } else { m.to_string() });
    if m.is_multiple_of(2) { vec![grease, chromium] } else { vec![chromium, grease] }
}

fn brand_header(chrome_version: &str, full: bool) -> String {
    brand_list(chrome_version, full).iter().map(|(b, v)| format!("\"{b}\";v=\"{v}\"")).collect::<Vec<_>>().join(", ")
}

fn platform_name(platform: &str) -> &'static str {
    match platform {
        "darwin" => "macOS",
        "win32" => "Windows",
        _ => "Linux",
    }
}

/// `process.platform` names for the build target.
pub fn node_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else {
        "linux"
    }
}

/// `process.arch` names for the build target.
pub fn node_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else if cfg!(target_arch = "x86_64") {
        "x64"
    } else {
        std::env::consts::ARCH
    }
}

pub fn client_hints(chrome_version: &str, platform: &str) -> Vec<(String, String)> {
    vec![
        ("Sec-CH-UA".into(), brand_header(chrome_version, false)),
        ("Sec-CH-UA-Mobile".into(), "?0".into()),
        ("Sec-CH-UA-Platform".into(), format!("\"{}\"", platform_name(platform))),
    ]
}

pub struct HintSystem<'a> {
    pub chrome_version: &'a str,
    pub platform: &'a str,
    pub arch: &'a str,
    pub system_version: &'a str,
}

/// `^(\d+)(?:\.(\d+))?(?:\.(\d+))?` of the system version, missing groups are 0.
fn version_numbers(v: &str) -> Option<(String, String, String)> {
    let digits = |s: &str| s.chars().take_while(char::is_ascii_digit).collect::<String>();
    let a = digits(v);
    if a.is_empty() {
        return None;
    }
    let mut rest = &v[a.len()..];
    let mut next = || {
        let r = rest.strip_prefix('.')?;
        let d = digits(r);
        if d.is_empty() {
            return None;
        }
        rest = &r[d.len()..];
        Some(d)
    };
    let b = next();
    let c = if b.is_some() { next() } else { None };
    Some((a, b.unwrap_or_else(|| "0".into()), c.unwrap_or_else(|| "0".into())))
}

pub fn high_entropy_client_hints(s: &HintSystem) -> Vec<(String, String)> {
    let mut hints = vec![
        ("Sec-CH-UA-Full-Version-List".to_string(), brand_header(s.chrome_version, true)),
        ("Sec-CH-UA-Full-Version".into(), format!("\"{}\"", s.chrome_version)),
        ("Sec-CH-UA-Model".into(), "\"\"".into()),
        ("Sec-CH-UA-WoW64".into(), "?0".into()),
        ("Sec-CH-UA-Form-Factors".into(), "\"Desktop\"".into()),
    ];
    let arch = match s.arch {
        "arm64" => Some("arm"),
        "x64" => Some("x86"),
        _ => None,
    };
    if let Some(a) = arch {
        hints.push(("Sec-CH-UA-Arch".into(), format!("\"{a}\"")));
        hints.push(("Sec-CH-UA-Bitness".into(), "\"64\"".into()));
    }
    if s.platform == "linux" {
        hints.push(("Sec-CH-UA-Platform-Version".into(), "\"\"".into()));
    } else if s.platform == "darwin"
        && let Some((a, b, c)) = version_numbers(s.system_version)
    {
        hints.push(("Sec-CH-UA-Platform-Version".into(), format!("\"{a}.{b}.{c}\"")));
    }
    hints
}

const HINT_ORIGIN_LIMIT: usize = 500;

/// `BrowserHintRequests`: which high-entropy hints an origin asked for with `Accept-CH` (insertion ordered).
#[derive(Default)]
pub struct HintRequests {
    order: VecDeque<String>,
    origins: HashMap<String, HashSet<String>>,
}

fn origin_of(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    matches!(u.scheme(), "http" | "https").then(|| u.origin().ascii_serialization())
}

impl HintRequests {
    pub fn note(&mut self, url: &str, accept_ch: Option<&[String]>) {
        let (Some(origin), Some(values)) = (origin_of(url), accept_ch) else { return };
        let names: HashSet<String> = values.iter().flat_map(|v| v.split(',')).map(|n| n.trim().to_lowercase()).filter(|n| !n.is_empty()).collect();
        self.origins.remove(&origin);
        self.order.retain(|o| *o != origin);
        if names.is_empty() {
            return;
        }
        self.origins.insert(origin.clone(), names);
        self.order.push_back(origin);
        if self.origins.len() > HINT_ORIGIN_LIMIT
            && let Some(oldest) = self.order.pop_front()
        {
            self.origins.remove(&oldest);
        }
    }

    pub fn requested(&self, url: &str, page_url: &str) -> Option<&HashSet<String>> {
        let origin = origin_of(url)?;
        if origin_of(page_url)? != origin {
            return None;
        }
        self.origins.get(&origin)
    }
}

/// `validLanguageTags` (BCP 47 shape check; TS asks `Intl.getCanonicalLocales`) with canonical casing.
fn canonical_tag(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.split('-').collect();
    let lang = parts[0];
    if !(2..=3).contains(&lang.len()) || !lang.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = lang.to_ascii_lowercase();
    for p in &parts[1..] {
        if p.is_empty() || p.len() > 8 || !p.chars().all(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        out.push('-');
        out.push_str(&match p.len() {
            4 if p.chars().all(|c| c.is_ascii_alphabetic()) => format!("{}{}", p[..1].to_ascii_uppercase(), p[1..].to_ascii_lowercase()),
            2 if p.chars().all(|c| c.is_ascii_alphabetic()) => p.to_ascii_uppercase(),
            _ => p.to_ascii_lowercase(),
        });
    }
    Some(out)
}

/// `preferredBrowserLanguageCodes` over a list of system languages (`app.getPreferredSystemLanguages()`), with
/// `fallback` (`app.getLocale()`) when none is valid. A tag with a region also adds its base language unless the next
/// language already has the same base.
pub fn preferred_language_codes(languages: &[String], fallback: &str) -> String {
    let valid: Vec<String> = languages.iter().filter_map(|l| canonical_tag(l)).collect();
    let codes = if valid.is_empty() { vec![fallback.to_string()] } else { valid };
    let base = |c: &str| c.split('-').next().unwrap_or(c).to_string();
    let mut expanded: Vec<String> = vec![];
    for (i, code) in codes.iter().enumerate() {
        if !expanded.contains(code) {
            expanded.push(code.clone());
        }
        let next = codes.get(i + 1);
        if code.contains('-') && next.is_none_or(|n| base(n) != base(code)) && !expanded.contains(&base(code)) {
            expanded.push(base(code));
        }
    }
    expanded.join(",")
}

/// System languages from the usual POSIX variables (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG`), `en_US.UTF-8` -> `en-US`.
pub fn system_languages() -> Vec<String> {
    let mut out = vec![];
    for var in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(v) = std::env::var(var) else { continue };
        for part in v.split(':') {
            let tag = part.split(['.', '@']).next().unwrap_or("").replace('_', "-");
            if !tag.is_empty() && tag != "C" && tag != "POSIX" && !out.contains(&tag) {
                out.push(tag);
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// Everything the host sets on each tab. Built from `Browser.getVersion` (`product`, `userAgent`).
#[derive(Clone, Debug, PartialEq)]
pub struct Identity {
    pub user_agent: String,
    pub accept_language: String,
    pub chrome_version: String,
    pub platform: String,
    pub arch: String,
    pub system_version: String,
}

impl Identity {
    /// `version` is the reply of `Browser.getVersion`. `system_version` is e.g. `15.2.0` (macOS); `languages` empty = from the environment.
    pub fn from_version(version: &Value, system_version: &str, languages: &[String]) -> Res<Identity> {
        let product = version["product"].as_str().unwrap_or("");
        let chrome_version = product.rsplit('/').next().unwrap_or("").to_string();
        let ua = version["userAgent"].as_str().unwrap_or("");
        if chrome_version.is_empty() || ua.is_empty() {
            return crate::err("The browser did not report its version.");
        }
        let env;
        let languages = if languages.is_empty() {
            env = system_languages();
            &env[..]
        } else {
            languages
        };
        Ok(Identity {
            user_agent: session_browser_user_agent(&headless_to_chrome(ua)),
            accept_language: preferred_language_codes(languages, "en-US"),
            chrome_version,
            platform: node_platform().into(),
            arch: node_arch().into(),
            system_version: system_version.into(),
        })
    }

    /// Parameters of `Emulation.setUserAgentOverride`.
    pub fn override_params(&self) -> Value {
        let hints = high_entropy_client_hints(&HintSystem { chrome_version: &self.chrome_version, platform: &self.platform, arch: &self.arch, system_version: &self.system_version });
        let hint = |name: &str| hints.iter().find(|(n, _)| n == name).map(|(_, v)| v.trim_matches('"').to_string());
        let brands = |full| brand_list(&self.chrome_version, full).into_iter().map(|(brand, version)| json!({"brand": brand, "version": version})).collect::<Vec<_>>();
        let platform_version = match self.platform.as_str() {
            "win32" => "10.0.0".to_string(),
            _ => hint("Sec-CH-UA-Platform-Version").unwrap_or_default(),
        };
        let mut meta = json!({
            "brands": brands(false), "fullVersionList": brands(true), "fullVersion": self.chrome_version,
            "platform": platform_name(&self.platform), "platformVersion": platform_version,
            "architecture": hint("Sec-CH-UA-Arch").unwrap_or_default(), "model": "", "mobile": false,
            "bitness": hint("Sec-CH-UA-Bitness").unwrap_or_default(), "wow64": false, "formFactors": ["Desktop"],
        });
        if meta["architecture"] == json!("") {
            meta.as_object_mut().map(|m| m.remove("architecture"));
        }
        json!({"userAgent": self.user_agent, "acceptLanguage": self.accept_language, "userAgentMetadata": meta})
    }
}

/// `sw_vers -productVersion` on macOS (`15.2` or `15.2.1`), empty elsewhere (not needed there).
pub fn detect_system_version() -> String {
    if !cfg!(target_os = "macos") {
        return String::new();
    }
    // No console flag: macOS only.
    std::process::Command::new("sw_vers").arg("-productVersion").output().ok().and_then(|o| String::from_utf8(o.stdout).ok()).map(|s| s.trim().to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_agent_cases() {
        let a = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) CodeBot/1.2.3 Chrome/158.0.8127.107 Electron/40.1.0 Safari/537.36";
        assert_eq!(session_browser_user_agent(a), "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36");
        assert_eq!(session_browser_user_agent("x Chrome/9. y"), "x Chrome/9. y");
        assert_eq!(headless_to_chrome("a HeadlessChrome/1.2.3.4 b"), "a Chrome/1.2.3.4 b");
    }

    #[test]
    fn language_codes() {
        let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(preferred_language_codes(&l(&["en-US", "de-DE"]), "xx"), "en-US,en,de-DE,de");
        assert_eq!(preferred_language_codes(&l(&["en-US", "en-GB"]), "xx"), "en-US,en-GB,en");
        assert_eq!(preferred_language_codes(&l(&["bad_tag"]), "fr-FR"), "fr-FR,fr");
    }

    #[test]
    fn hint_requests_limit() {
        let mut h = HintRequests::default();
        for i in 0..=HINT_ORIGIN_LIMIT {
            h.note(&format!("https://h{i}.test/x"), Some(&["Sec-CH-UA-Arch, Sec-CH-UA-Model".to_string()]));
        }
        assert!(h.requested("https://h0.test/a", "https://h0.test/").is_none());
        let got = h.requested("https://h1.test/a", "https://h1.test/").unwrap();
        assert!(got.contains("sec-ch-ua-arch") && got.contains("sec-ch-ua-model"));
        assert!(h.requested("https://h1.test/a", "https://other.test/").is_none());
        h.note("https://h1.test/", Some(&[]));
        assert!(h.requested("https://h1.test/a", "https://h1.test/").is_none());
    }
}
