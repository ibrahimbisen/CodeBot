//! The minimum version of the update server: port of `src/main/required-update.ts`. The file
//! `codebot-minimum-version.json` next to the app updates, `{ "desktop": "1.2.3" }`, names the oldest version that may
//! still run. An older app shows "Update required", and the update installs when no work runs
//! ([`Updates::set_required_version`]). Without that file, or without an update server, nothing is required. A server
//! that does not answer changes nothing.
use std::sync::Arc;
use std::time::Duration;

use codebot_provider_admin::http::HttpClient;
use codebot_provider_admin::releases::read_update_file;
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::update_feed::{self, UpdateFeed};
use crate::update::{Backend, Updates};

/// `MINIMUM_VERSION_FILE`.
const MINIMUM_VERSION_FILE: &str = "codebot-minimum-version.json";
const INITIAL_DELAY: Duration = Duration::from_millis(15_000);
const INTERVAL: Duration = Duration::from_millis(60 * 60 * 1_000);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(10_000);
const MAX_FILE_BYTES: usize = 16_384;
/// `RequiredUpdateSurface` of this app.
const SURFACE: &str = "desktop";

/// `start()`: the first check after 15 s, then one each hour. `refresh`: the update server changed, so check now.
pub fn start<B: Backend>(feed: Arc<UpdateFeed>, updates: Updates<B>, refresh: Arc<Notify>) {
    tauri::async_runtime::spawn(async move {
        let mut wait = INITIAL_DELAY;
        loop {
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = refresh.notified() => {}
            }
            check(&feed, &updates).await;
            wait = INTERVAL;
        }
    });
}

/// `check()`.
pub(crate) async fn check<B: Backend>(feed: &UpdateFeed, updates: &Updates<B>) {
    let minimum = match feed.current().url.and_then(|folder| update_feed::file_url(&folder, MINIMUM_VERSION_FILE)) {
        None => None,
        Some(url) => {
            let (http, cancel) = (HttpClient::new(None), CancellationToken::new());
            match read_update_file(&http, &cancel, url.as_str(), REQUEST_TIMEOUT, MAX_FILE_BYTES).await {
                Ok(text) => text.as_deref().and_then(minimum_in),
                Err(error) => {
                    tracing::info!("The minimum version check failed: {error}");
                    return;
                }
            }
        }
    };
    let status = updates.status();
    let required = minimum.filter(|minimum| is_below(&status.current_version, minimum));
    if required == status.required_version {
        return;
    }
    match &required {
        Some(minimum) => tracing::info!("CodeBot {} is below the minimum version {minimum}.", status.current_version),
        None => tracing::info!("CodeBot is at or above the minimum version."),
    }
    updates.set_required_version(required);
}

/// `minimumVersionInFile`: `None` for a text that is no such file.
fn minimum_in(text: &str) -> Option<String> {
    let file: Value = serde_json::from_str(text).ok()?;
    file[SURFACE].as_str().filter(|minimum| is_below("0", minimum)).map(str::to_owned)
}

/// `isBelowMinimumVersion(current, minimum)`: false when one of them is not a plain version (a development build).
fn is_below(current: &str, minimum: &str) -> bool {
    parts(current).zip(parts(minimum)).is_some_and(|(current, minimum)| current < minimum)
}

/// `versionParts`: one to four numbers of at most six digits.
fn parts(version: &str) -> Option<[u32; 4]> {
    let mut parts = [0; 4];
    for (index, text) in version.split('.').enumerate() {
        let part = parts.get_mut(index)?;
        if text.is_empty() || text.len() > 6 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *part = text.parse().ok()?;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_in_the_old_app() {
        assert!(is_below("0.40.0", "0.58.0"));
        assert!(is_below("0.9.9", "0.10"));
        assert!(is_below("1.3.0", "1.3.0.1"));
        for (current, minimum) in
            [("0.58.0", "0.58.0"), ("0.58", "0.58.0.0"), ("1.0.0", "0.99.0"), ("dev", "0.58.0"), ("0.1.0", "0.2.0-beta.1")]
        {
            assert!(!is_below(current, minimum), "{current} {minimum}");
        }
    }

    #[test]
    fn a_file_without_a_plain_version_for_this_app_requires_nothing() {
        assert_eq!(minimum_in(r#"{ "desktop": "1.2.3", "host": "9.0.0" }"#).as_deref(), Some("1.2.3"));
        for text in [
            "",
            "<html></html>",
            "[]",
            "\"1.2.3\"",
            r#"{ "host": "1.2.3" }"#,
            r#"{ "desktop": 5 }"#,
            r#"{ "desktop": null }"#,
            r#"{ "desktop": "0.0.0" }"#,
            r#"{ "desktop": "1.2.3.4.5" }"#,
            r#"{ "desktop": "1234567.0" }"#,
            r#"{ "desktop": "not a version" }"#,
        ] {
            assert_eq!(minimum_in(text), None, "{text}");
        }
    }

    #[test]
    fn the_file_and_the_times_are_the_old_ones() {
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        let read = |path: &str| std::fs::read_to_string(format!("{root}/{path}")).unwrap();
        assert!(read("src/main/app-update/update-feed.ts").contains(&format!("\"{MINIMUM_VERSION_FILE}\"")));
        let old = read("src/main/required-update.ts");
        for line in [
            "const INITIAL_DELAY_MS = 15_000;",
            "const INTERVAL_MS = 60 * 60 * 1000;",
            "const REQUEST_TIMEOUT_MS = 10_000;",
            "const MAX_FILE_BYTES = 16_384;",
        ] {
            assert!(old.contains(line), "{line}");
        }
    }
}
