//! The switches that are on by default in the packaged release build only.
//!
//! The Rust app ships with these on, so that users need no environment variables: the move of the Electron data
//! folder, the live pages, the app's `codebot-*://` schemes, the team WebRTC transport and (when the release carries
//! the velmd sidecar) Velm. The overlay windows are on in every build already (`overlays::enabled_from`).
//!
//! "Packaged" is the shell's own signal, [`crate::features::packaged`] (the same one the updater uses): a bundle of
//! the Tauri CLI, not `cargo run`, a test or the e2e harness (`CODEBOT_SHELL_TEST=1`). A variable that is set (to `0`
//! too) is never changed, so `CODEBOT_TAURI_MIGRATE=0` still turns a switch off.

/// The switches that a release turns on.
pub const RELEASE_ON: &[&str] = &[
    "CODEBOT_TAURI_MIGRATE",
    "CODEBOT_TAURI_LIVE_PAGES",
    "CODEBOT_TAURI_PROTOCOLS",
    "CODEBOT_RUST_TEAM_WEBRTC",
];
/// Velm: on in a release only when the build carries velmd.
pub const VELM_ENV: &str = "CODEBOT_VELM";

/// The variables to set to `1`: none outside a packaged release or in test mode; else every switch that is not set.
pub fn defaults(
    packaged: bool,
    test_mode: bool,
    velmd_staged: bool,
    is_set: &dyn Fn(&str) -> bool,
) -> Vec<&'static str> {
    if !packaged || test_mode {
        return Vec::new();
    }
    let mut names: Vec<&'static str> = RELEASE_ON.to_vec();
    if velmd_staged {
        names.push(VELM_ENV);
    }
    names.retain(|name| !is_set(name));
    names
}

/// True when the velmd sidecar is beside the executable (`bundle.externalBin`, `tauri.velm.conf.json`).
fn velmd_beside_executable() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let Some(folder) = exe.parent() else { return false };
    folder.join(codebot_velm_host::locate::velmd_file_name(std::env::consts::OS)).is_file()
}

/// Sets the release defaults. Call first in `main`, while the process has one thread (it sets variables), before
/// anything reads a switch.
#[allow(unsafe_code)]
pub fn apply() {
    let packaged = crate::features::packaged();
    let test_mode = crate::shell::test_mode();
    let velmd = packaged && !test_mode && velmd_beside_executable();
    for name in defaults(packaged, test_mode, velmd, &|name| std::env::var_os(name).is_some()) {
        // SAFETY: `main` calls this while the process has one thread.
        unsafe { std::env::set_var(name, "1") };
    }
    if crate::shell::TEST_BUILD
        && let Some(mode) = page_mode(packaged, test_mode, std::env::var_os(PAGE_MODE_ENV).is_some())
    {
        // SAFETY: as above.
        unsafe { std::env::set_var(PAGE_MODE_ENV, mode) };
    }
}

/// The page entry mode (`shell::render_mode`). Its development default is the mock playground; a packaged test build
/// opens the real app, and a release knows no other page.
const PAGE_MODE_ENV: &str = "SPIKE_MODE";

fn page_mode(packaged: bool, test_mode: bool, set: bool) -> Option<&'static str> {
    (packaged && !test_mode && !set).then_some("app")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_of_an_agent_gets_none_of_these_variables() {
        let own = codebot_bridge::process::OWN_VARIABLES;
        let set_here = RELEASE_ON.iter().copied().chain([VELM_ENV, PAGE_MODE_ENV]);
        let elsewhere = [crate::migration::USER_DATA_ENV, crate::features::lifecycle::RELAUNCHED_ENV];
        for name in set_here.chain(elsewhere) {
            assert!(own.contains(&name), "add {name} to OWN_VARIABLES");
        }
    }

    fn unset(_: &str) -> bool {
        false
    }

    #[test]
    fn a_release_turns_the_switches_on() {
        let names = defaults(true, false, false, &unset);
        assert_eq!(names, RELEASE_ON);
    }

    #[test]
    fn a_release_opens_the_real_app_page() {
        assert_eq!(page_mode(true, false, false), Some("app"));
        assert_eq!(page_mode(true, false, true), None, "a set SPIKE_MODE wins");
        assert_eq!(page_mode(false, false, false), None, "development keeps the mock playground");
        assert_eq!(page_mode(true, true, false), None, "test mode keeps its own mode");
    }

    #[test]
    fn velm_is_on_only_when_velmd_is_staged() {
        assert!(!defaults(true, false, false, &unset).contains(&VELM_ENV));
        assert!(defaults(true, false, true, &unset).contains(&VELM_ENV));
    }

    #[test]
    fn development_and_tests_keep_the_old_defaults() {
        assert!(defaults(false, false, true, &unset).is_empty());
        assert!(defaults(true, true, true, &unset).is_empty());
    }

    #[test]
    fn a_set_variable_wins_and_zero_turns_a_switch_off() {
        let names = defaults(true, false, true, &|name| name == "CODEBOT_TAURI_MIGRATE" || name == VELM_ENV);
        assert!(!names.contains(&"CODEBOT_TAURI_MIGRATE"));
        assert!(!names.contains(&VELM_ENV));
        assert!(names.contains(&"CODEBOT_TAURI_PROTOCOLS"));
    }
}
