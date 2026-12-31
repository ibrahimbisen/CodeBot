//! The English texts (`sourceText(key)`, packages/i18n/src/messages/en) and the fixed texts that the hostAdmin
//! handlers send. A test compares each catalog text with the catalog and each fixed text with the TypeScript source.
pub const HOST_UPDATE_UNSUPPORTED: &str = "Host updates are not supported by this connection.";
pub const HOST_RESTART_UNSUPPORTED: &str = "Restarting the server is not supported by this connection.";
pub const HOST_TIMEZONE_UNSUPPORTED: &str = "The server timezone is not supported by this connection.";
pub const HOST_SIGNAL_HOME_UNSUPPORTED: &str = "The Signal server choice is not supported by this connection.";
pub const HOST_VOICE_MODEL_UNSUPPORTED: &str =
    "The speech recognition model of the server is not supported by this connection.";
pub const HOST_TURN_LIMITS_UNSUPPORTED: &str = "This connection cannot show or change the thread limits of the server.";
pub const AGENT_MEMORY_LIMIT_UNSUPPORTED: &str = "The agent memory limit is not supported by this connection.";
pub const MEMORY_REVIEW_UNSUPPORTED: &str = "The memory review is not supported by this connection.";
pub const SKILL_LEARNING_UNSUPPORTED: &str = "Skill learning is not supported by this connection.";
pub const BROWSING_MEMORY_UNSUPPORTED: &str = "Learning from browsing is not supported by this connection.";
pub const MACHINE_RESOURCES_UNSUPPORTED: &str = "Machine use is not supported by this connection.";
pub const PROMPT_CACHE_TTL_UNSUPPORTED: &str = "The prompt cache time is not supported by this connection.";
pub const CLAUDE_USER_SETUP_UNSUPPORTED: &str = "This connection does not support the Claude Code setup switch.";
pub const CLAUDE_CHROME_UNSUPPORTED: &str = "This connection does not support the Claude in Chrome switch.";
pub const CACHE_EXPIRY_COMPACTION_UNSUPPORTED: &str =
    "This connection does not support compaction before the cache expires.";
pub const PROJECT_SCAFFOLD_UNSUPPORTED: &str = "This connection does not support the project file settings.";
pub const CLAUDE_COMPACT_WINDOW_UNSUPPORTED: &str = "This connection does not support the Claude compaction size.";
pub const PROVIDER_ENVIRONMENT_UNSUPPORTED: &str = "This connection does not support provider variables.";
pub const PROVIDER_INSTANCES_UNSUPPORTED: &str = "This connection does not support provider instances.";
pub const MODEL_VISIBILITY_UNSUPPORTED: &str = "The model list is not supported by this connection.";
pub const MODEL_NAMES_UNSUPPORTED: &str = "This connection does not support model names.";
pub const AGENT_ACCESS_UNSUPPORTED: &str = "Roles are not supported by this connection.";
pub const AGENT_ACCESS_UNREADABLE: &str = "CodeBot cannot read who may use the agents of this server, so nothing was saved. Restore the file codebot-agent-access-v1.json from a backup, or restart CodeBot and try again.";
pub const AGENT_ACCESS_STALE: &str = "Someone changed the roles. Open them again and make your change.";
pub const SERVER_AUDIT_UNSUPPORTED: &str = "The audit log is not supported by this connection.";
pub const HOST_PERSONALITY_UNSUPPORTED: &str = "The server personality is not supported by this connection.";
pub const HOST_KEY_ROTATION_UNSUPPORTED: &str = "Server key changes are not supported by this connection.";
pub const HOST_IDENTITY_UNSUPPORTED: &str = "Server identity changes are not supported by this connection.";
pub const MACHINE_ALERT_MEMBER_INVALID: &str = "Only an owner or admin of this server can get machine alerts.";
pub const LOGO_INVALID: &str = "Choose a valid PNG, JPEG, or WebP image up to 512 KB.";
pub const BROWSER_UNSUPPORTED: &str = "This server does not support the browser switch. Update the server.";
pub const BROWSER_TAB_LIMIT_UNSUPPORTED: &str =
    "This server does not support the browser tab limit. Update the server.";
pub const ADVANCED_UNSUPPORTED: &str = "This server does not support the advanced features switches. Update the server.";
pub const HOST_NO_SERVER: &str = "This computer has no server to change.";
pub const IDENTITY_LOCAL_ONLY: &str =
    "The server name and logo can only be changed on the computer that runs it.";
pub const TIMEZONE_INVALID: &str = "This timezone is not known.";
pub const PERSONALITY_INVALID: &str = "This response style is not known.";
pub const SIGNAL_HOME_UNKNOWN: &str = "This Signal server is not available.";
pub const UNSAFE_DATA: &str = "The host returned data that this app could not safely use.";
pub const NOT_READY: &str = "CodeBot is not ready.";
pub const ENV_NAME_INVALID: &str =
    "{name} is not a valid variable name. Use letters, digits and _, and do not start with a digit.";
pub const ENV_NAME_RESERVED: &str = "CodeBot sets {name} for this provider. Remove this variable.";
pub const ENV_NAME_DUPLICATE: &str = "{name} is in the list more than one time.";
pub const ENV_VALUE_TOO_LONG: &str = "The value of {name} is too long.";
pub const ENV_TOO_MANY: &str = "A provider can have at most {limit} variables.";
pub const ENV_SECRETS_TOO_LARGE: &str =
    "The sensitive values are too long together. Save shorter values or fewer of them.";
pub const ENV_VALUE_MISSING: &str = "Enter a value for {name}.";
pub const ACCOUNT_NOT_FOUND: &str = "This {provider} account is not on this computer. Refresh and try again.";
pub const INSTANCE_CLI_PATH_INVALID: &str = "{path} is not a program file. Enter the full path of the CLI.";
pub const INSTANCE_ARGUMENTS_UNSUPPORTED: &str = "{provider} does not take launch arguments.";
pub const INSTANCE_ARGUMENTS_TOO_MANY: &str = "An instance can have at most {limit} launch arguments.";
pub const INSTANCE_ARGUMENTS_INVALID: &str =
    "The launch arguments are not valid. Use flags that start with --, like --flag value or --flag=value.";

/// `sourceText(key, values)` of a template: each `{name}` with a value is replaced, in one pass (a value is not read
/// again), as `interpolate` of packages/i18n/src/message.ts does.
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut text = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        text.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_end = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
        let name = &after[..name_end];
        let value = values.iter().find(|(key, _)| *key == name).map(|(_, value)| *value);
        match value {
            Some(value) if !name.is_empty() && after[name_end..].starts_with('}') => {
                text.push_str(value);
                rest = &after[name_end + 1..];
            }
            _ => {
                text.push('{');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text
}

/// `(key, text)` of every catalog text above.
pub const CATALOG: &[(&str, &str)] = &[
    ("error.team.hostUpdateUnsupported", HOST_UPDATE_UNSUPPORTED),
    ("error.team.hostRestartUnsupported", HOST_RESTART_UNSUPPORTED),
    ("error.team.hostTimezoneUnsupported", HOST_TIMEZONE_UNSUPPORTED),
    ("error.team.hostSignalHomeUnsupported", HOST_SIGNAL_HOME_UNSUPPORTED),
    ("error.team.hostVoiceModelUnsupported", HOST_VOICE_MODEL_UNSUPPORTED),
    ("error.team.hostTurnLimitsUnsupported", HOST_TURN_LIMITS_UNSUPPORTED),
    ("error.team.agentMemoryLimitUnsupported", AGENT_MEMORY_LIMIT_UNSUPPORTED),
    ("error.team.memoryReviewUnsupported", MEMORY_REVIEW_UNSUPPORTED),
    ("error.team.skillLearningUnsupported", SKILL_LEARNING_UNSUPPORTED),
    ("error.team.browsingMemoryUnsupported", BROWSING_MEMORY_UNSUPPORTED),
    ("error.team.machineResourcesUnsupported", MACHINE_RESOURCES_UNSUPPORTED),
    ("error.team.promptCacheTtlUnsupported", PROMPT_CACHE_TTL_UNSUPPORTED),
    ("error.team.claudeUserSetupUnsupported", CLAUDE_USER_SETUP_UNSUPPORTED),
    ("error.team.claudeChromeUnsupported", CLAUDE_CHROME_UNSUPPORTED),
    ("error.team.cacheExpiryCompactionUnsupported", CACHE_EXPIRY_COMPACTION_UNSUPPORTED),
    ("error.team.projectScaffoldUnsupported", PROJECT_SCAFFOLD_UNSUPPORTED),
    ("error.team.projectTemplateFolderInvalid", codebot_workflows::scaffold::TEMPLATE_FOLDER_INVALID),
    ("error.team.claudeCompactWindowUnsupported", CLAUDE_COMPACT_WINDOW_UNSUPPORTED),
    ("error.team.providerEnvironmentUnsupported", PROVIDER_ENVIRONMENT_UNSUPPORTED),
    ("error.team.providerInstancesUnsupported", PROVIDER_INSTANCES_UNSUPPORTED),
    ("error.team.modelVisibilityUnsupported", MODEL_VISIBILITY_UNSUPPORTED),
    ("error.team.modelNamesUnsupported", MODEL_NAMES_UNSUPPORTED),
    ("error.team.agentAccessUnsupported", AGENT_ACCESS_UNSUPPORTED),
    ("error.team.agentAccessStale", AGENT_ACCESS_STALE),
    ("error.team.agentAccessUnreadable", AGENT_ACCESS_UNREADABLE),
    ("error.team.serverAuditUnsupported", SERVER_AUDIT_UNSUPPORTED),
    ("error.team.hostPersonalityUnsupported", HOST_PERSONALITY_UNSUPPORTED),
    ("error.team.hostKeyRotationUnsupported", HOST_KEY_ROTATION_UNSUPPORTED),
    ("error.team.hostIdentityUnsupported", HOST_IDENTITY_UNSUPPORTED),
    ("error.team.machineAlertMemberInvalid", MACHINE_ALERT_MEMBER_INVALID),
    ("error.team.logoInvalid", LOGO_INVALID),
    ("error.advanced.browserUnsupported", BROWSER_UNSUPPORTED),
    ("error.advanced.browserTabLimitUnsupported", BROWSER_TAB_LIMIT_UNSUPPORTED),
    ("error.advanced.unsupported", ADVANCED_UNSUPPORTED),
    ("error.host.noServer", HOST_NO_SERVER),
    ("error.host.identityLocalOnly", IDENTITY_LOCAL_ONLY),
    ("error.host.timezoneInvalid", TIMEZONE_INVALID),
    ("error.host.personalityInvalid", PERSONALITY_INVALID),
    ("error.host.signalHomeUnknown", SIGNAL_HOME_UNKNOWN),
    ("error.remote.unsafeData", UNSAFE_DATA),
    ("error.app.notReady", NOT_READY),
    ("error.provider.environmentNameInvalid", ENV_NAME_INVALID),
    ("error.provider.environmentNameReserved", ENV_NAME_RESERVED),
    ("error.provider.environmentNameDuplicate", ENV_NAME_DUPLICATE),
    ("error.provider.environmentValueTooLong", ENV_VALUE_TOO_LONG),
    ("error.provider.environmentTooMany", ENV_TOO_MANY),
    ("error.provider.environmentSecretsTooLarge", ENV_SECRETS_TOO_LARGE),
    ("error.provider.customAgentEnvValueMissing", ENV_VALUE_MISSING),
    ("error.provider.accountNotFound", ACCOUNT_NOT_FOUND),
    ("error.provider.instanceCliPathInvalid", INSTANCE_CLI_PATH_INVALID),
    ("error.provider.instanceArgumentsUnsupported", INSTANCE_ARGUMENTS_UNSUPPORTED),
    ("error.provider.instanceArgumentsTooMany", INSTANCE_ARGUMENTS_TOO_MANY),
    ("error.provider.instanceArgumentsInvalid", INSTANCE_ARGUMENTS_INVALID),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;

    fn unquote(text: &str) -> Option<String> {
        let text = text.trim().trim_end_matches(',');
        let inner = text.strip_prefix('"')?.strip_suffix('"')?;
        Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"))
    }

    /// Every `"key": "text"` entry of the English catalog, also those that break after the colon.
    pub(crate) fn catalog() -> HashMap<String, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let mut entries = HashMap::new();
        let mut folders = vec![root];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let lines: Vec<&str> = text.lines().collect();
                for (index, line) in lines.iter().enumerate() {
                    let line = line.trim();
                    let Some(rest) = line.strip_prefix('"') else { continue };
                    let Some((key, value)) = rest.split_once("\":") else { continue };
                    let value = if value.trim().is_empty() { lines.get(index + 1).copied().unwrap_or("") } else { value };
                    if let Some(value) = unquote(value) {
                        entries.insert(key.to_owned(), value);
                    }
                }
            }
        }
        entries
    }

    #[test]
    fn the_texts_are_those_of_the_catalog() {
        let catalog = catalog();
        for (key, text) in CATALOG {
            assert_eq!(catalog.get(*key).map(String::as_str), Some(*text), "{key}");
        }
    }

    #[test]
    fn fill_is_one_pass() {
        assert_eq!(fill(ENV_VALUE_MISSING, &[("name", "{name}")]), "Enter a value for {name}.");
        assert_eq!(fill("{a}{b} {c} {", &[("a", "1"), ("b", "$&")]), "1$& {c} {");
        assert_eq!(fill(ENV_TOO_MANY, &[("limit", "32")]), "A provider can have at most 32 variables.");
    }

    #[test]
    fn the_handler_uses_these_keys() {
        let source = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/main/ipc/host-admin-handlers.ts"),
        )
        .unwrap();
        let mut used = Vec::new();
        for part in source.split("sourceText(\"").skip(1) {
            used.push(part.split('"').next().unwrap().to_owned());
        }
        for key in used {
            assert!(CATALOG.iter().any(|(ours, _)| *ours == key), "{key} is not here");
        }
    }
}
