//! The web permissions of the app pages: port of `canRequestRendererPermission` (`src/main/renderer-permissions.ts`),
//! the session permission handler of the Electron app.
//!
//! An app page (the app's own URL, [`trusted_app_url`]) gets the microphone (`media` with audio only), the location and
//! full screen; the clipboard write of Electron (`clipboard-sanitized-write`) needs no permission in WebKit. Everything
//! else is refused: the camera, screen capture, notifications from the page (the app shows them itself), clipboard
//! reads, MIDI, sensors and the rest. A page from elsewhere gets nothing.
//!
//! Tauri gives the permission handler the web view, not the frame: a subframe of an app page asks with the page's URL.
//! The Electron app refuses subframes except Velm's local network access, which WebKit does not ask for.
use tauri::webview::{PermissionKind, PermissionResponse};

/// `isTrustedRendererUrl` for the Tauri shell: the app's own pages (`tauri://localhost` on macOS and Linux,
/// `http(s)://tauri.localhost` on Windows) and, in a development run, the local web server.
pub fn trusted_app_url(url: &tauri::Url) -> bool {
    match url.scheme() {
        "tauri" => url.host_str() == Some("localhost"),
        "http" | "https" => {
            url.host_str() == Some("tauri.localhost")
                || (cfg!(debug_assertions) && matches!(url.host_str(), Some("localhost" | "127.0.0.1")))
        }
        _ => false,
    }
}

/// The answer to a permission request of a page at `url`.
pub fn decide(kind: &PermissionKind, url: Option<&tauri::Url>) -> PermissionResponse {
    if !url.is_some_and(trusted_app_url) {
        return PermissionResponse::Deny;
    }
    match kind {
        PermissionKind::Microphone | PermissionKind::Geolocation => PermissionResponse::Allow,
        _ => PermissionResponse::Deny,
    }
}

/// `Builder::on_permission_request`.
pub fn on_permission_request<R: tauri::Runtime>(webview: tauri::Webview<R>, kind: PermissionKind) -> PermissionResponse {
    let url = webview.url().ok();
    let answer = decide(&kind, url.as_ref());
    tracing::debug!(?kind, label = webview.label(), allowed = matches!(answer, PermissionResponse::Allow), "web permission");
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> tauri::Url {
        tauri::Url::parse(text).unwrap()
    }

    #[test]
    fn app_pages_get_the_microphone_and_the_location_only() {
        let page = url("tauri://localhost/index.html?mode=mock");
        assert!(matches!(decide(&PermissionKind::Microphone, Some(&page)), PermissionResponse::Allow));
        assert!(matches!(decide(&PermissionKind::Geolocation, Some(&page)), PermissionResponse::Allow));
        for refused in [
            PermissionKind::Camera,
            PermissionKind::DisplayCapture,
            PermissionKind::Notifications,
            PermissionKind::ClipboardRead,
            PermissionKind::Midi,
            PermissionKind::Sensors,
            PermissionKind::LocalFonts,
            PermissionKind::WindowManagement,
            PermissionKind::PointerLock,
            PermissionKind::FileSystemAccess,
            PermissionKind::Other,
        ] {
            assert!(matches!(decide(&refused, Some(&page)), PermissionResponse::Deny), "{refused:?}");
        }
        let windows = url("http://tauri.localhost/index.html");
        assert!(matches!(decide(&PermissionKind::Microphone, Some(&windows)), PermissionResponse::Allow));
    }

    #[test]
    fn other_pages_get_nothing() {
        for other in ["https://example.com/", "tauri://evil/index.html", "file:///tmp/a.html", "http://tauri.localhost.evil.com/"] {
            assert!(matches!(decide(&PermissionKind::Microphone, Some(&url(other))), PermissionResponse::Deny), "{other}");
        }
        assert!(matches!(decide(&PermissionKind::Microphone, None), PermissionResponse::Deny));
    }

    #[test]
    fn the_electron_rules_are_the_ported_ones() {
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/renderer-permissions.ts")).unwrap();
        assert!(source.contains("permission === \"clipboard-sanitized-write\" || permission === \"geolocation\" || permission === \"fullscreen\""));
        assert!(source.contains("return permission === \"media\" && mediaTypes.length > 0 && mediaTypes.every((mediaType) => mediaType === \"audio\");"));
    }

    /// The system's permission prompts (microphone, screen, Automation, calendars, location) show the texts of the
    /// Electron app (`mac.extendInfo` of electron-builder.yml), but not the one about sound: the Tauri app sends no
    /// sound. The Tauri app has the same entitlements less the two that V8's JIT needs (WebKit's JIT runs in WebKit's
    /// own process), and one for the contacts (`contacts.rs`).
    #[test]
    fn the_permission_prompts_and_entitlements_match_electron() {
        let read = |path: &str| std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let builder = read("../../electron-builder.yml");
        let plist = read("Info.plist");
        let extend = builder.split("  extendInfo:\n").nth(1).unwrap();
        let mut checked = 0;
        for line in extend.lines().take_while(|line| line.starts_with("    ")) {
            let (key, text) = line.trim().split_once(": ").unwrap();
            if key == "CFBundleDisplayName" {
                continue;
            }
            let same = plist.contains(&format!("<key>{key}</key>\n    <string>{text}</string>"));
            assert!(same != (key == "NSAudioCaptureUsageDescription") && plist.contains(&format!("<key>{key}</key>")), "{key}");
            checked += 1;
        }
        assert_eq!(checked, 17);
        let keys = |text: &str| -> Vec<String> {
            text.lines().filter_map(|line| line.trim().strip_prefix("<key>")?.strip_suffix("</key>").map(str::to_owned)).collect()
        };
        let electron: Vec<String> = keys(&read("../../build/entitlements.mac.plist"))
            .into_iter()
            .filter(|key| !matches!(key.as_str(), "com.apple.security.cs.allow-jit" | "com.apple.security.cs.allow-unsigned-executable-memory"))
            .collect();
        let contacts = "com.apple.security.personal-information.addressbook";
        let (added, shared): (Vec<String>, Vec<String>) = keys(&read("entitlements.plist")).into_iter().partition(|key| key == contacts);
        assert_eq!(added, [contacts]);
        assert_eq!(shared, electron);
    }
}
