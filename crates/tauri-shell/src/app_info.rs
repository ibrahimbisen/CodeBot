//! `app:get-info` (`getAppInfo` in `src/main/ipc/app-handlers.ts`): the app's name, version, platform and variant,
//! and the facts of this computer that change what the renderer shows: drawing without the GPU, the hour cycle that
//! macOS forces, the support of the windows above other apps (Linux), and whether the Dynamic Island can show.
//!
//! - `name`: the visible product name. The Electron app keeps `app.setName("OpenBot Code")` (`src/main/index.ts`), because
//!   that name also names its Keychain item.
//! - `version`: the app version, `version` of package.json (`tauri.conf.json` reads it from there).
//! - `platform`: Node's `process.platform` names.
//! - `variant`: `readAppVariant` (`features::app_variant`).
//! - `softwareRendering`: Electron sets it when Chromium composites without the GPU. WebKit on macOS and WebView2
//!   always use the GPU; WebKitGTK does not when `WEBKIT_DISABLE_COMPOSITING_MODE` or `LIBGL_ALWAYS_SOFTWARE` is set.
//! - `hourCycle` (macOS): `AppleICUForce24HourTime` gives `h23`, else `AppleICUForce12HourTime` gives `h12`
//!   (`systemHourCycle`).
//! - `aboveAppsSupport` (Linux): `aboveAppsScreenSupport` (`overlays::above_apps_support`): `no-compositor` for X11
//!   without a compositing manager, `restart` or `unsupported` for Wayland windows.
//! - `dynamicIslandUnavailable`: the island windows are turned off with `CODEBOT_TAURI_OVERLAYS=0` or the system has
//!   no window kind above other apps.
//! - `tallWindowButtons` (macOS 26 and later): the system draws the window buttons in a taller frame, 4 points higher
//!   than the top row of the app, and does not take a custom place for them. The renderer moves its top row up.
use serde_json::{Value, json};
use tauri::AppHandle;

pub const CHANNEL: &str = "app:get-info";
/// The visible product name.
pub const NAME: &str = "CodeBot";

/// The facts of one answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub version: String,
    pub platform: &'static str,
    pub variant: String,
    pub software_rendering: bool,
    pub hour_cycle: Option<&'static str>,
    pub above_apps_support: Option<&'static str>,
    pub dynamic_island_available: bool,
    pub tall_window_buttons: bool,
}

/// The answer, with the optional fields only when they are set (as the spread objects of `getAppInfo`).
pub fn info(facts: &Facts) -> Value {
    let mut info = json!({
        "name": NAME,
        "version": facts.version,
        "platform": facts.platform,
        "variant": facts.variant,
    });
    if facts.software_rendering {
        info["softwareRendering"] = Value::Bool(true);
    }
    if let Some(cycle) = facts.hour_cycle {
        info["hourCycle"] = json!(cycle);
    }
    if let Some(support) = facts.above_apps_support {
        info["aboveAppsSupport"] = json!(support);
    }
    if !facts.dynamic_island_available {
        info["dynamicIslandUnavailable"] = Value::Bool(true);
    }
    if facts.tall_window_buttons {
        info["tallWindowButtons"] = Value::Bool(true);
    }
    info
}

/// `process.platform` of this system (`getAppInfo` throws for another one).
pub fn platform() -> Result<&'static str, String> {
    node_platform(std::env::consts::OS).ok_or_else(|| format!("Unsupported desktop platform: {}", std::env::consts::OS))
}

pub fn node_platform(os: &str) -> Option<&'static str> {
    match os {
        "macos" => Some("darwin"),
        "windows" => Some("win32"),
        "linux" => Some("linux"),
        _ => None,
    }
}

/// `systemHourCycle` for the two user defaults.
pub fn hour_cycle(force_24: bool, force_12: bool) -> Option<&'static str> {
    if force_24 {
        Some("h23")
    } else if force_12 {
        Some("h12")
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn system_hour_cycle() -> Option<&'static str> {
    use objc2_foundation::{NSUserDefaults, ns_string};
    let defaults = NSUserDefaults::standardUserDefaults();
    hour_cycle(
        defaults.boolForKey(ns_string!("AppleICUForce24HourTime")),
        defaults.boolForKey(ns_string!("AppleICUForce12HourTime")),
    )
}

#[cfg(not(target_os = "macos"))]
fn system_hour_cycle() -> Option<&'static str> {
    None
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn tall_window_buttons_on(macos_major: isize) -> bool {
    macos_major >= 26
}

#[cfg(target_os = "macos")]
fn tall_window_buttons() -> bool {
    tall_window_buttons_on(objc2_foundation::NSProcessInfo::processInfo().operatingSystemVersion().majorVersion)
}

#[cfg(not(target_os = "macos"))]
fn tall_window_buttons() -> bool {
    false
}

/// WebKitGTK draws without the GPU (Linux).
pub fn software_rendering(os: &str, variable: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| variable(name).is_some_and(|value| !value.is_empty() && value != "0");
    os == "linux" && (set("WEBKIT_DISABLE_COMPOSITING_MODE") || set("LIBGL_ALWAYS_SOFTWARE"))
}

pub const DRAWS_ON_CPU_SCRIPT: &str = "window.__CODEBOT_DRAWS_ON_CPU__ = true;";

pub fn draws_on_cpu() -> bool {
    static ANSWER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ANSWER.get_or_init(|| {
        software_rendering(std::env::consts::OS, |name| std::env::var(name).ok())
            || (cfg!(target_os = "linux") && !gpu_node_opens(std::path::Path::new("/dev/dri")))
    })
}

fn gpu_node_opens(folder: &std::path::Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
            .any(|entry| std::fs::OpenOptions::new().read(true).write(true).open(entry.path()).is_ok())
    })
}

/// The facts of this app and system now.
pub fn facts(app: &AppHandle) -> Result<Facts, String> {
    Ok(Facts {
        version: app.package_info().version.to_string(),
        platform: platform()?,
        variant: crate::features::app_variant(),
        software_rendering: draws_on_cpu(),
        hour_cycle: system_hour_cycle(),
        above_apps_support: crate::overlays::above_apps_support(),
        dynamic_island_available: crate::overlays::island_available(),
        tall_window_buttons: tall_window_buttons(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts {
            version: "0.80.0".into(),
            platform: "darwin",
            variant: "production".into(),
            software_rendering: false,
            hour_cycle: None,
            above_apps_support: None,
            dynamic_island_available: true,
            tall_window_buttons: false,
        }
    }

    #[test]
    fn only_an_openable_render_node_is_a_gpu() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!gpu_node_opens(&folder.path().join("missing")));
        std::fs::write(folder.path().join("card0"), b"").unwrap();
        assert!(!gpu_node_opens(folder.path()));
        std::fs::write(folder.path().join("renderD128"), b"").unwrap();
        assert!(gpu_node_opens(folder.path()));
    }

    #[test]
    fn the_optional_fields_come_only_when_set() {
        assert_eq!(
            info(&facts()),
            json!({ "name": "CodeBot", "version": "0.80.0", "platform": "darwin", "variant": "production" })
        );
        let all = Facts {
            software_rendering: true,
            hour_cycle: Some("h23"),
            above_apps_support: Some("restart"),
            dynamic_island_available: false,
            tall_window_buttons: true,
            ..facts()
        };
        assert_eq!(
            info(&all),
            json!({
                "name": "CodeBot", "version": "0.80.0", "platform": "darwin", "variant": "production",
                "softwareRendering": true, "hourCycle": "h23", "aboveAppsSupport": "restart",
                "dynamicIslandUnavailable": true, "tallWindowButtons": true
            })
        );
    }

    #[test]
    fn the_rules_follow_the_electron_app() {
        assert_eq!(node_platform("macos"), Some("darwin"));
        assert_eq!(node_platform("windows"), Some("win32"));
        assert_eq!(node_platform("linux"), Some("linux"));
        assert_eq!(node_platform("freebsd"), None);
        assert_eq!(hour_cycle(true, true), Some("h23"), "24 hours comes first");
        assert_eq!(hour_cycle(false, true), Some("h12"));
        assert_eq!(hour_cycle(false, false), None);
        assert!(!tall_window_buttons_on(15));
        assert!(tall_window_buttons_on(26));
        assert!(tall_window_buttons_on(27));
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned())
        };
        assert!(software_rendering("linux", env(&[("WEBKIT_DISABLE_COMPOSITING_MODE", "1")])));
        assert!(software_rendering("linux", env(&[("LIBGL_ALWAYS_SOFTWARE", "true")])));
        assert!(!software_rendering("linux", env(&[("WEBKIT_DISABLE_COMPOSITING_MODE", "0")])));
        assert!(!software_rendering("macos", env(&[("LIBGL_ALWAYS_SOFTWARE", "1")])));
        let main = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/index.ts")).unwrap();
        assert!(main.contains("app.setName(\"OpenBot Code\");"));
        let cycle =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/system-hour-cycle.ts"))
                .unwrap();
        assert!(cycle.contains(r#"getUserDefault("AppleICUForce24HourTime", "boolean")) return "h23";"#));
        assert!(cycle.contains(r#"getUserDefault("AppleICUForce12HourTime", "boolean")) return "h12";"#));
    }

    #[test]
    fn the_version_is_that_of_package_json() {
        let config: Value = serde_json::from_str(
            &std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(config["version"], "../../package.json");
    }
}
