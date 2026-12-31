//! The English texts (`sourceText(key)`, packages/i18n/src/messages/en) that the handlers of this module send. A test
//! compares each one with the catalog.
pub const AGENT_NOT_FOUND: &str = "Agent not found.";
pub const NOT_READY: &str = "CodeBot is not ready.";
pub const WORKING_STYLE_INVALID: &str = "The working style must be a text of at most 8,000 characters.";
pub const THREAD_OPENING_INVALID: &str = "Choose when agents may open threads.";
pub const AGENT_SETTINGS_UNSUPPORTED: &str = "Agent settings are not supported by this connection.";
pub const AGENT_SETTINGS_LOCAL_ONLY: &str = "Agent settings can only be changed on the computer that runs the agent.";
pub const SKILLS_LOCAL_ONLY: &str = "Skills can only be changed on the computer that runs the agent.";
pub const GITHUB_HOST_TOO_OLD: &str = "Update this server to add skills from GitHub.";
pub const ADD_LOCAL_ONLY: &str = "Agents can only be added on the computer that runs them.";
pub const JOINED_SERVER_UPDATE: &str = "An agent on a joined server cannot be updated from here.";
pub const AGENT_PUBLISH_UNSUPPORTED: &str = "Publishing agents is not supported by this connection.";
pub const AGENT_INSTRUCTIONS_UNSUPPORTED: &str = "Editing agent instructions is not supported by this connection.";
pub const AGENT_GONE: &str = "This agent no longer exists.";
pub const INSTRUCTIONS_TOO_LARGE: &str =
    "The instructions file is too large to open here. Shorten it in a text editor.";
pub const INSTRUCTIONS_OUTSIDE: &str =
    "The instructions file links to a place outside the agent's workspace, so CodeBot does not open it.";
pub const INSTRUCTIONS_CHANGED: &str =
    "The agent changed the instructions file. Your last change was not saved. Make it again.";
pub const INSTRUCTIONS_READ_FAILED: &str = "Could not read the instructions file.";
pub const INSTRUCTIONS_SAVE_FAILED: &str = "Could not save the instructions file.";
pub const APPROVAL_WHILE_DELETING: &str = "Cannot grant approval while the agent is being deleted.";
pub const BROWSER_PROFILE_NOT_FOUND: &str = "This browser profile no longer exists.";
pub const BROWSER_PROFILE_NAME_TAKEN: &str = "A browser profile with this name already exists.";
pub const BROWSER_PROXY_NOT_FOUND: &str = "This proxy no longer exists.";
pub const BROWSER_PROXY_ADDRESS_INVALID: &str =
    "Type a proxy address such as socks5://host:1080 or http://user:password@host:3128.";
pub const BROWSER_PROXY_TAKEN: &str = "A proxy with this address already exists.";
pub const BROWSER_PROXY_CHANGED: &str = "This proxy changed after you opened it. Look at it again, then try again.";
pub const SECRET_STORAGE_UNAVAILABLE: &str = "System secret storage is unavailable.";

/// `error.backend.browserProfileLimit` with `{limit}`.
pub fn browser_profile_limit(limit: usize) -> String {
    format!("You can have up to {limit} browser profiles.")
}

/// `error.backend.browserProxyLimit` with `{limit}`.
pub fn browser_proxy_limit(limit: usize) -> String {
    format!("You can have up to {limit} proxies.")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Every `"key": "text"` entry of the English catalog, also those that break after the colon.
    pub(crate) fn catalog() -> HashMap<String, String> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let mut entries = HashMap::new();
        let mut folders = vec![root];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                let mut rest = source.as_str();
                while let Some(start) = rest.find("  \"") {
                    rest = &rest[start + 3..];
                    let Some(end) = rest.find('"') else { break };
                    let key = rest[..end].to_owned();
                    let after = rest[end + 1..].trim_start();
                    let Some(value) = after.strip_prefix(':').map(str::trim_start) else { continue };
                    let Some(value) = value.strip_prefix('"') else { continue };
                    let Some(close) = value.find("\",").or_else(|| value.find("\"\n")) else { continue };
                    entries.insert(key, value[..close].replace("\\\"", "\""));
                }
            }
        }
        entries
    }

    #[test]
    fn the_texts_are_the_catalog_texts() {
        let catalog = catalog();
        let text = |key: &str| catalog.get(key).unwrap_or_else(|| panic!("{key} is not in the catalog")).clone();
        assert_eq!(text("error.team.agentNotFound"), AGENT_NOT_FOUND);
        assert_eq!(text("error.app.notReady"), NOT_READY);
        assert_eq!(text("error.project.workingStyleInvalid"), WORKING_STYLE_INVALID);
        assert_eq!(text("error.project.threadOpeningInvalid"), THREAD_OPENING_INVALID);
        assert_eq!(text("error.team.agentSettingsUnsupported"), AGENT_SETTINGS_UNSUPPORTED);
        assert_eq!(text("error.agent.gone"), AGENT_GONE);
        assert_eq!(text("error.agent.settingsLocalOnly"), AGENT_SETTINGS_LOCAL_ONLY);
        assert_eq!(text("error.team.agentInstructionsUnsupported"), AGENT_INSTRUCTIONS_UNSUPPORTED);
        assert_eq!(text("error.agent.skillsLocalOnly"), SKILLS_LOCAL_ONLY);
        assert_eq!(text("error.agent.addLocalOnly"), ADD_LOCAL_ONLY);
        assert_eq!(text("error.agent.joinedServerUpdate"), JOINED_SERVER_UPDATE);
        assert_eq!(text("error.team.agentPublishUnsupported"), AGENT_PUBLISH_UNSUPPORTED);
        assert_eq!(text("error.skill.githubHostTooOld"), GITHUB_HOST_TOO_OLD);
        assert_eq!(text("error.agent.instructionsTooLarge"), INSTRUCTIONS_TOO_LARGE);
        assert_eq!(text("error.agent.instructionsOutside"), INSTRUCTIONS_OUTSIDE);
        assert_eq!(text("error.agent.instructionsChanged"), INSTRUCTIONS_CHANGED);
        assert_eq!(text("error.agent.instructionsReadFailed"), INSTRUCTIONS_READ_FAILED);
        assert_eq!(text("error.agent.instructionsSaveFailed"), INSTRUCTIONS_SAVE_FAILED);
        assert_eq!(text("error.agent.approvalWhileDeleting"), APPROVAL_WHILE_DELETING);
        assert_eq!(text("error.backend.browserProfileNotFound"), BROWSER_PROFILE_NOT_FOUND);
        assert_eq!(text("error.backend.browserProfileNameTaken"), BROWSER_PROFILE_NAME_TAKEN);
        assert_eq!(text("error.backend.browserProxyNotFound"), BROWSER_PROXY_NOT_FOUND);
        assert_eq!(text("error.backend.browserProxyAddressInvalid"), BROWSER_PROXY_ADDRESS_INVALID);
        assert_eq!(text("error.backend.browserProxyTaken"), BROWSER_PROXY_TAKEN);
        assert_eq!(text("error.backend.browserProxyChanged"), BROWSER_PROXY_CHANGED);
        assert_eq!(text("error.app.secretStorageUnavailable"), SECRET_STORAGE_UNAVAILABLE);
        assert_eq!(text("error.backend.browserProfileLimit").replace("{limit}", "100"), browser_profile_limit(100));
        assert_eq!(text("error.backend.browserProxyLimit").replace("{limit}", "50"), browser_proxy_limit(50));
    }
}
