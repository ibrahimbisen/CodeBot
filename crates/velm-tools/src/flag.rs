//! The feature switch. Off by default: the tools are advertised and run only where Velm itself runs, that is when
//! `CODEBOT_VELM` is `1`, `true`, `on` or `yes` (case and surrounding spaces ignored, the reading of every
//! `CODEBOT_*` switch: `src/main/rust-bridge/flags.ts`, `codebot_velm_host::settings::flag_on`) and the system is
//! macOS or Windows (`codebot_velm_host::settings::os_supported`; Linux comes later). A test pins both readings to
//! velm-host's, so the tools are never on where velmd cannot start, or off where it runs.

pub const FLAG: &str = "CODEBOT_VELM";

/// The answer of every tool while the switch is off.
pub const OFF: &str = "The Velm tools are turned off. They need CODEBOT_VELM=1 in CodeBot's environment.";
/// The answer of every tool on a system Velm does not run on yet.
pub const UNSUPPORTED: &str =
    "Velm does not run on this system yet (only on macOS and Windows), so its boards cannot be reached.";

/// Whether a switch value turns Velm on.
pub fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// Whether Velm runs on this operating system (a `std::env::consts::OS` name).
pub fn os_supported(os: &str) -> bool {
    matches!(os, "macos" | "windows")
}

/// Why the tools are off in this process, or `None` when they are on.
pub fn off_reason() -> Option<&'static str> {
    if !is_on(std::env::var(FLAG).ok().as_deref()) {
        return Some(OFF);
    }
    if !os_supported(std::env::consts::OS) {
        return Some(UNSUPPORTED);
    }
    None
}

/// Whether the tools are on in this process.
pub fn enabled() -> bool {
    off_reason().is_none()
}

#[cfg(test)]
mod tests {
    use super::{is_on, os_supported};

    #[test]
    fn the_switch_reads_like_every_codebot_switch() {
        for on in ["1", "true", "on", "yes", " TRUE ", "On", "YES"] {
            assert!(is_on(Some(on)), "{on}");
        }
        for off in ["", "0", "false", "off", "no", "2", "enabled"] {
            assert!(!is_on(Some(off)), "{off}");
        }
        assert!(!is_on(None));
    }

    /// The host that starts velmd and these tools must agree, or an agent would see tools that cannot work.
    #[test]
    fn the_tools_are_on_exactly_where_velm_host_runs_velmd() {
        for value in ["1", "true", "on", "yes", " Yes ", "", "0", "false", "off", "no", "2"] {
            assert_eq!(is_on(Some(value)), codebot_velm_host::settings::flag_on(Some(value)), "{value:?}");
        }
        assert_eq!(is_on(None), codebot_velm_host::settings::flag_on(None));
        for os in ["macos", "windows", "linux", "freebsd", "ios", "android"] {
            assert_eq!(os_supported(os), codebot_velm_host::settings::os_supported(os), "{os}");
        }
    }
}
