//! The page rule of the app's windows: the `Content-Security-Policy` in `web/index.html` and `web/stopped.html` lets a
//! window run only the app's own files, never code from a text, an address or another place. Pages of agents, Velm and
//! the hidden Team WebRTC page have rules of their own. The page tells what its rule stopped (`web/src/page-rule.ts`);
//! the log gets the part of the rule and the kind of address, never the address.

const NAME_LIMIT: usize = 40;

/// The start of `value` that is a plain name: `script-src`, `inline`, or the scheme of an address.
fn name(value: &str) -> String {
    let plain = |sign: &char| sign.is_ascii_alphanumeric() || matches!(sign, '-' | '+' | '.');
    value.chars().take_while(plain).take(NAME_LIMIT).collect()
}

#[tauri::command]
pub fn page_rule_blocked(webview: tauri::Webview, part: String, source: String) {
    let (window, part, source) = (webview.label(), name(&part), name(&source));
    tracing::warn!(window, part, source, "The page rule stopped a part of the page.");
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::features::protocols::SCHEMES;

    /// The rule of a page: each part with its sources. The rule comes before the first script.
    fn rule(page: &str) -> HashMap<String, Vec<String>> {
        let start = page.find("http-equiv=\"Content-Security-Policy\"").expect("a page rule");
        assert!(start < page.find("<script").unwrap_or(usize::MAX), "a script comes before the page rule");
        let content = page[start..].split_once("content=\"").unwrap().1.split_once('"').unwrap().0;
        let parts = content.split(';').map(str::split_whitespace);
        parts.filter_map(|mut part| Some((part.next()?.to_owned(), part.map(str::to_owned).collect()))).collect()
    }

    #[test]
    fn every_page_of_the_app_runs_only_files_of_the_app() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let pages = std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path());
        let mut names: Vec<String> = Vec::new();
        for path in pages.filter(|path| path.extension().is_some_and(|extension| extension == "html")) {
            let page = std::fs::read_to_string(&path).unwrap();
            let rule = rule(&page);
            assert_eq!(rule["script-src"], ["'self'"], "{}", path.display());
            assert!(matches!(rule["default-src"][0].as_str(), "'self'" | "'none'"), "{}", path.display());
            assert_eq!(page.matches("<script").count(), page.matches("<script type=\"module\" src=\"./src/").count());
            names.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
        names.sort();
        assert_eq!(names, ["index.html", "stopped.html", "team-webrtc.html"]);
    }

    #[test]
    fn the_rule_of_the_windows_knows_every_address_of_the_app() {
        let rule = rule(include_str!("../web/index.html"));
        for part in ["object-src", "base-uri"] {
            assert_eq!(rule[part], ["'none'"], "{part}");
        }
        assert_eq!(rule["worker-src"], ["'self'"]);
        for scheme in SCHEMES {
            let picture = if scheme.ends_with("-visual") { "frame-src" } else { "img-src" };
            assert!(rule[picture].contains(&format!("{scheme}:")), "{picture} {scheme}");
        }
        for scheme in SCHEMES.iter().filter(|scheme| scheme.ends_with("-visual") || scheme.ends_with("-attachment")) {
            assert!(rule["frame-src"].contains(&format!("{scheme}:")), "{scheme}");
            assert!(rule["frame-src"].contains(&format!("http://{scheme}.localhost")), "{scheme} on Windows");
        }
    }

    #[test]
    fn the_log_gets_no_address() {
        assert_eq!(name("script-src-elem"), "script-src-elem");
        assert_eq!(name("https://example.com/a?b=c d"), "https");
        assert_eq!(name(&"a".repeat(90)).len(), NAME_LIMIT);
    }
}
