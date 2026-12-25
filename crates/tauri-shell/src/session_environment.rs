//! The variables that the app does not take from the program that starts it: the ones of another agent session
//! (`removeClaudeCodeSessionEnvironment`, `removeOrcaPaneEnvironment`), and in a release the ones that open the pages
//! of the app to another program ([`PAGE_CONTROL`]).
//!
//! An agent or a terminal that starts the app (also with `open -a`) gives it all its variables, and a restart of the
//! app keeps them. Each agent process would get them: an agent with Claude then runs as a part of the other session,
//! with its id and its messaging token, and Orca shows the answers of the agents in its own pane.

/// `CLAUDE_CODE_SESSION_VARIABLES`.
const CLAUDE_CODE_SESSION: [&str; 18] = [
    "CLAUDECODE",
    "CLAUDE_CODE_BRIDGE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHROME_MCP_ORG_DENIED",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EVAL_INTERVIEW_SESSION",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_KIND",
    "CLAUDE_CODE_SESSION_NAME",
    "CLAUDE_CODE_SESSION_ORIGIN",
    "CLAUDE_CODE_SSE_PORT",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
];
const CLAUDE_CODE_SESSION_PREFIXES: [&str; 2] = ["CLAUDE_CODE_HOST_", "CLAUDE_BG_"];
/// They give the sign-in of the provider to a new session too, so they stay.
const CLAUDE_CODE_HOST_AUTH: [&str; 3] =
    ["CLAUDE_CODE_HOST_AUTH_ENV_VAR", "CLAUDE_CODE_HOST_AUTH_REFRESH_TIMEOUT_MS", "CLAUDE_CODE_HOST_CREDS_FILE"];
/// CodeBot marks the processes of its own agents with it (`background_processes::AGENT_PROCESS_VARIABLE`).
const AGENT_PROCESS_VARIABLE: &str = "CODEBOT_AGENT_PROCESS";
/// `ORCA_PANE_VARIABLES`.
const ORCA_PANE: [&str; 15] = [
    "ORCA_PANE_KEY",
    "ORCA_TAB_ID",
    "ORCA_WORKTREE_ID",
    "ORCA_AGENT_LAUNCH_TOKEN",
    "ORCA_AGENT_PANE",
    "ORCA_AGENT_LAUNCH",
    "ORCA_AGENT_HOOK_PORT",
    "ORCA_AGENT_HOOK_TOKEN",
    "ORCA_AGENT_HOOK_ENV",
    "ORCA_AGENT_HOOK_VERSION",
    "ORCA_AGENT_HOOK_TRANSPORT",
    "ORCA_AGENT_HOOK_ENDPOINT",
    "ORCA_CLAUDE_AGENT_STATUS_SETTINGS",
    "ORCA_AGENT_SESSION_ID",
    "ORCA_STRUCTURED_SESSION",
];

/// The web views read these: a port for a debugger or an inspector, arguments of the browser process, another browser
/// program. With them another program runs its own code in the pages of the app, past the rule of the pages
/// (`page_rule.rs`). A test build keeps them.
const PAGE_CONTROL: [&str; 7] = [
    "WEBKIT_INSPECTOR_HTTP_SERVER",
    "WEBKIT_INSPECTOR_SERVER",
    "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
    "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER",
    "WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER",
    "WEBVIEW2_USER_DATA_FOLDER",
    "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER",
];

fn controls_pages(name: &str) -> bool {
    PAGE_CONTROL.iter().any(|variable| variable.eq_ignore_ascii_case(name))
}

fn of_other_session(name: &str, value: &str) -> bool {
    if CLAUDE_CODE_HOST_AUTH.contains(&name) {
        return false;
    }
    CLAUDE_CODE_SESSION.contains(&name)
        || CLAUDE_CODE_SESSION_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || (name == "AI_AGENT" && value.starts_with("claude-code"))
        || name == AGENT_PROCESS_VARIABLE
        || ORCA_PANE.iter().any(|variable| variable.eq_ignore_ascii_case(name))
}

/// Call first in `main`: before the app starts a child process, and while the process has one thread.
#[allow(unsafe_code)]
pub fn remove() {
    for (name, value) in std::env::vars_os() {
        let goes = |name: &str| {
            of_other_session(name, &value.to_string_lossy()) || (!crate::shell::TEST_BUILD && controls_pages(name))
        };
        if name.to_str().is_some_and(goes) {
            // SAFETY: `main` calls this while the process has one thread.
            unsafe { std::env::remove_var(&name) };
        }
    }
    for (name, left) in codebot_bridge::app_image::changes_for_the_app() {
        match left {
            Some(left) => unsafe { std::env::set_var(name, left) },
            None => unsafe { std::env::remove_var(name) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{controls_pages, of_other_session};

    #[test]
    fn the_variables_that_control_the_pages_are_known() {
        for name in ["WEBKIT_INSPECTOR_SERVER", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", "WebView2_Browser_Executable_Folder"] {
            assert!(controls_pages(name), "{name}");
        }
        for name in ["WEBKIT_DISABLE_COMPOSITING_MODE", "WEBKIT_DISABLE_DMABUF_RENDERER", "PATH"] {
            assert!(!controls_pages(name), "{name}");
        }
    }

    #[test]
    fn only_the_variables_of_the_other_session_go() {
        for (name, value) in [
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_SESSION_ID", "a"),
            ("CLAUDE_CODE_MESSAGING_TOKEN", "a"),
            ("CLAUDE_CODE_HOST_PLATFORM", "a"),
            ("CLAUDE_BG_TASK", "a"),
            ("AI_AGENT", "claude-code/2.1"),
            ("CODEBOT_AGENT_PROCESS", "1"),
            ("ORCA_PANE_KEY", "a"),
            ("Orca_Agent_Hook_Port", "a"),
        ] {
            assert!(of_other_session(name, value), "{name}");
        }
        for (name, value) in [
            ("CLAUDE_CODE_OAUTH_TOKEN", "a"),
            ("CLAUDE_CODE_USE_BEDROCK", "1"),
            ("CLAUDE_CONFIG_DIR", "/a"),
            ("CLAUDE_CODE_HOST_AUTH_ENV_VAR", "a"),
            ("CLAUDE_CODE_HOST_CREDS_FILE", "/a"),
            ("AI_AGENT", "other"),
            ("ORCA_HOME", "/a"),
            ("CODEBOT_USER_DATA", "/a"),
            ("PATH", "/bin"),
        ] {
            assert!(!of_other_session(name, value), "{name}");
        }
    }
}
