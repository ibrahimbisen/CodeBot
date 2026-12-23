//! How long the commands of an agent may run.
//!
//! A background command has no time limit: it runs until it ends, until the agent or the user stops it, or until the
//! app or the computer stops. A foreground command keeps its limits (2 minutes, at most 10), so that a chat cannot hang.
//!
//! Claude Code stops a background command of an SDK application after 30 minutes (at most 2 hours) since CLI 2.1.285.
//! It has no "no limit" value, and the only variables that raise the limit (`BASH_DEFAULT_TIMEOUT_MS`,
//! `BASH_MAX_TIMEOUT_MS`) raise the foreground limits too. So the app raises both to [`NO_LIMIT_MS`], and a PreToolUse
//! hook puts the foreground limits back on each foreground command. The hook also runs for the commands of subagents.
use serde_json::{Map, Value, json};

/// About 23 days. A JavaScript timer above 2147483647 ms fires at once, and the CLI may add to the time of a command,
/// so the value stays well below that.
pub(crate) const NO_LIMIT_MS: u64 = 2_000_000_000;
const LARGEST_TIMER_MS: u64 = 2_147_483_647;
const FOREGROUND_DEFAULT_MS: u64 = 120_000;
const FOREGROUND_MAX_MS: u64 = 600_000;

pub(crate) const HOOK: &str = "codebot_command_time";
pub(crate) const HOOK_MATCHER: &str = "Bash|PowerShell";

const DEFAULT_VARIABLE: &str = "BASH_DEFAULT_TIMEOUT_MS";
const MAX_VARIABLE: &str = "BASH_MAX_TIMEOUT_MS";
/// Without it the CLI stops the background commands of an idle chat when the computer is low on memory.
const NO_REAP_VARIABLE: &str = "CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP";

/// The addition to the instructions of an agent. The CLI's own tool text shows the raised values as the foreground
/// limits too, which is not true.
pub(crate) const INSTRUCTIONS: &str = "Command time limits in this app (they replace the numbers in the Bash and PowerShell tool text): a foreground command stops or moves to the background after 2 minutes by default, and you can ask for at most 10 minutes. A command with run_in_background has no time limit: do not give it a timeout, and stop it when you no longer need it. A background command that a foreground subagent started still ends when that subagent ends.";

/// The times of one chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub foreground_default: u64,
    pub foreground_max: u64,
    pub background: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { foreground_default: FOREGROUND_DEFAULT_MS, foreground_max: FOREGROUND_MAX_MS, background: NO_LIMIT_MS }
    }
}

fn milliseconds(value: Option<&str>) -> Option<u64> {
    value?.trim().parse::<u64>().ok().filter(|ms| *ms > 0).map(|ms| ms.min(LARGEST_TIMER_MS))
}

impl Limits {
    /// `environment` is what the CLI inherits; `settings` are the Claude settings files of the chat, the strongest
    /// last. A value that the user set wins when it is higher than the one of the app.
    pub(crate) fn of(environment: &[(String, String)], settings: &[Map<String, Value>]) -> Limits {
        let user = |name: &str| {
            let inherited = environment.iter().find(|(key, _)| name_matches(key, name)).map(|(_, value)| value.as_str());
            let set = settings.iter().rev().find_map(|file| file.get("env")?.get(name)?.as_str());
            milliseconds(set).max(milliseconds(inherited))
        };
        let (default, max) = (user(DEFAULT_VARIABLE), user(MAX_VARIABLE));
        // A lower value of the user stays the foreground default.
        let foreground_default = default.unwrap_or(FOREGROUND_DEFAULT_MS);
        Limits {
            foreground_default,
            foreground_max: max.unwrap_or(0).max(foreground_default).max(FOREGROUND_MAX_MS),
            background: default.unwrap_or(0).max(max.unwrap_or(0)).max(NO_LIMIT_MS),
        }
    }

    /// The variables for the CLI process and for the `env` of its flag settings, which wins over project settings.
    pub(crate) fn environment(&self) -> [(&'static str, String); 3] {
        [
            (DEFAULT_VARIABLE, self.background.to_string()),
            (MAX_VARIABLE, self.background.to_string()),
            (NO_REAP_VARIABLE, "1".to_string()),
        ]
    }

    /// The answer of the PreToolUse hook: the input of the command with its time, `{}` when it stays as it is. It
    /// makes no permission decision.
    pub(crate) fn hook(&self, input: &Value) -> Value {
        if input.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
            return json!({});
        }
        let Some(command) = input.get("tool_input").and_then(Value::as_object) else { return json!({}) };
        let mut updated = command.clone();
        if command.get("run_in_background").is_some_and(is_true) {
            // Without a time the CLI uses the default, which is "no limit".
            updated.remove("timeout");
        } else {
            let asked = command.get("timeout").and_then(number).filter(|ms| *ms > 0);
            updated.insert("timeout".into(), json!(asked.unwrap_or(self.foreground_default).min(self.foreground_max)));
        }
        if updated == *command {
            return json!({});
        }
        json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": updated } })
    }
}

/// Windows reads environment names without case.
fn name_matches(key: &str, name: &str) -> bool {
    if cfg!(windows) { key.eq_ignore_ascii_case(name) } else { key == name }
}

fn is_true(value: &Value) -> bool {
    value.as_bool() == Some(true) || value.as_str() == Some("true")
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_f64().map(|ms| ms as u64)).or_else(|| value.as_str()?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn file(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn run(limits: Limits, tool_input: Value) -> Value {
        limits.hook(&json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": tool_input }))["hookSpecificOutput"]["updatedInput"].clone()
    }

    #[test]
    fn the_cli_gets_no_limit_for_background_commands() {
        let limits = Limits::of(&[], &[]);
        assert_eq!(limits, Limits::default());
        assert_eq!(
            limits.environment(),
            [
                ("BASH_DEFAULT_TIMEOUT_MS", "2000000000".to_string()),
                ("BASH_MAX_TIMEOUT_MS", "2000000000".to_string()),
                ("CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP", "1".to_string()),
            ]
        );
        assert!(NO_LIMIT_MS < LARGEST_TIMER_MS);
    }

    #[test]
    fn a_higher_value_of_the_user_wins_and_a_timer_never_overflows() {
        let limits = Limits::of(&env(&[("BASH_MAX_TIMEOUT_MS", "900000")]), &[]);
        assert_eq!((limits.foreground_default, limits.foreground_max, limits.background), (120_000, 900_000, NO_LIMIT_MS));
        let settings = [file(json!({ "env": { "BASH_DEFAULT_TIMEOUT_MS": "1200000" } })), file(json!({ "env": { "BASH_MAX_TIMEOUT_MS": "2100000000" } }))];
        let limits = Limits::of(&env(&[("BASH_DEFAULT_TIMEOUT_MS", "300000")]), &settings);
        assert_eq!((limits.foreground_default, limits.foreground_max, limits.background), (1_200_000, 2_100_000_000, 2_100_000_000));
        let limits = Limits::of(&env(&[("BASH_MAX_TIMEOUT_MS", "9999999999")]), &[]);
        assert_eq!(limits.background, LARGEST_TIMER_MS);
        // Lower or unreadable values change nothing of the background time.
        let limits = Limits::of(&env(&[("BASH_DEFAULT_TIMEOUT_MS", "60000"), ("BASH_MAX_TIMEOUT_MS", "soon")]), &[]);
        assert_eq!((limits.foreground_default, limits.foreground_max, limits.background), (60_000, 600_000, NO_LIMIT_MS));
    }

    #[test]
    fn variable_names_follow_the_rules_of_the_system() {
        let limits = Limits::of(&env(&[("Bash_Max_Timeout_Ms", "900000")]), &[]);
        assert_eq!(limits.foreground_max, if cfg!(windows) { 900_000 } else { 600_000 });
        assert!(name_matches("BASH_MAX_TIMEOUT_MS", MAX_VARIABLE));
    }

    #[test]
    fn a_foreground_command_keeps_its_limits() {
        let limits = Limits::default();
        assert_eq!(run(limits, json!({ "command": "ls" })), json!({ "command": "ls", "timeout": 120_000 }));
        assert_eq!(run(limits, json!({ "command": "ls", "timeout": 3_600_000 })), json!({ "command": "ls", "timeout": 600_000 }));
        assert_eq!(run(limits, json!({ "command": "ls", "timeout": "900000", "run_in_background": false }))["timeout"], json!(600_000));
        assert_eq!(run(limits, json!({ "command": "ls", "timeout": 0 }))["timeout"], json!(120_000));
        assert_eq!(run(limits, json!({ "command": "ls", "timeout": 5000 })), Value::Null);
    }

    #[test]
    fn a_background_command_gets_no_time() {
        let limits = Limits::default();
        assert_eq!(
            run(limits, json!({ "command": "sleep 9", "run_in_background": true, "timeout": 600_000 })),
            json!({ "command": "sleep 9", "run_in_background": true })
        );
        assert_eq!(run(limits, json!({ "command": "sleep 9", "run_in_background": true })), Value::Null);
        assert_eq!(limits.hook(&json!({ "hook_event_name": "PostToolUse", "tool_input": {} })), json!({}));
    }
}
