//! The test mode of the app (`CODEBOT_SHELL_TEST=1`). A test chooses there what a user chooses elsewhere: the key of
//! the secrets, the answers of the dialogs, the input and the scripts of the pages. So only a build for development or
//! tests has it: a debug build, or a build with the feature `test-mode`. A release has no part of it, and a release
//! that is asked for it does not start ([`refusal`]): a test must not go on with real windows and real keys.
//! `scripts/release/check-no-test-mode.sh` looks for its parts in the program of a release.

/// The switch of the test mode.
pub const SWITCH: &str = "CODEBOT_SHELL_TEST";

/// True in a build that has the test mode.
pub const BUILT_IN: bool = cfg!(any(debug_assertions, feature = "test-mode"));

/// The values that turn a switch on.
pub fn is_on(value: Option<&str>) -> bool {
    value.is_some_and(|value| ["1", "true", "on", "yes"].contains(&value.trim().to_ascii_lowercase().as_str()))
}

/// True in the test mode. Always inlined: a release then drops what stands behind the question.
#[inline(always)]
pub fn on() -> bool {
    BUILT_IN && is_on(std::env::var(SWITCH).ok().as_deref())
}

/// Why this program must not start: the switch is on and the build has no test mode.
pub fn refusal() -> Option<String> {
    refusal_of(BUILT_IN, std::env::var(SWITCH).ok().as_deref())
}

fn refusal_of(built_in: bool, value: Option<&str>) -> Option<String> {
    (!built_in && is_on(value)).then(|| {
        format!("{SWITCH} is on, but this is a release build and it has no test mode. Use a debug build, or a build with the feature test-mode.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_true_values_turn_a_switch_on() {
        for off in [None, Some(""), Some("0"), Some("false"), Some("off"), Some("no"), Some("2")] {
            assert!(!is_on(off), "{off:?}");
        }
        for on in ["1", "true", "TRUE", " on ", "yes"] {
            assert!(is_on(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn a_release_that_is_asked_for_the_test_mode_does_not_start() {
        assert!(refusal_of(false, Some("1")).is_some_and(|text| text.contains(SWITCH)));
        assert_eq!(refusal_of(false, None), None);
        assert_eq!(refusal_of(false, Some("0")), None);
        assert_eq!(refusal_of(true, Some("1")), None);
    }

    #[test]
    fn a_release_has_no_test_mode() {
        assert_eq!(BUILT_IN, cfg!(debug_assertions) || cfg!(feature = "test-mode"));
        if !BUILT_IN {
            assert!(!on());
        }
    }
}
