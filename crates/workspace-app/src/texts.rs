//! The English texts of these channels, as the Electron app shows them (`sourceText(key)` of `packages/i18n` and the
//! literal texts of the handlers). A test compares each with its catalog line or its TypeScript source.

/// `error.app.notReady`.
pub const NOT_READY: &str = "CodeBot is not ready.";
/// `error.team.folderUnavailable`: a browse of this computer's folders from this computer.
/// W-17: a path that the main side did not hand out.
pub const NOT_GRANTED: &str = "File not granted. Drop or choose the file again.";
pub const FOLDER_UNAVAILABLE: &str = "This folder is not available on the host computer.";
/// `error.team.folderCreateUnsupported`.
pub const FOLDER_CREATE_UNSUPPORTED: &str = "This server cannot create folders. Update CodeBot on the host computer.";
/// `error.team.folderNameInvalid`.
pub const FOLDER_NAME_INVALID: &str =
    "Use a different folder name. It cannot start or end with a dot, and it cannot contain quotation marks or / \\ : * ? < > |";
/// `error.team.folderNameTaken`.
pub const FOLDER_NAME_TAKEN: &str = "A folder or file with this name is already here. Use a different name.";
/// `error.team.folderCreateRefused`.
pub const FOLDER_CREATE_REFUSED: &str = "CodeBot cannot create a folder here. Choose a different folder.";
/// `error.team.agentFoldersUnsupported`.
pub const AGENT_FOLDERS_UNSUPPORTED: &str = "The agent folders are not supported by this connection.";
/// `error.team.channelFoldersUnsupported`.
pub const CHANNEL_FOLDERS_UNSUPPORTED: &str = "The channel folders are not supported by this connection.";
/// `error.backend.channelNotFound` (`ChannelStore.get`).
pub const CHANNEL_NOT_FOUND: &str = "Channel not found.";
/// `dialog.chooseAgentFolder`.
pub const DIALOG_CHOOSE_AGENT_FOLDER: &str = "Choose a folder for {agent}";
/// `dialog.chooseChannelFolder`.
pub const DIALOG_CHOOSE_CHANNEL_FOLDER: &str = "Choose a folder for {channel}";
/// `dialog.chooseAgentExclusion`.
pub const DIALOG_CHOOSE_AGENT_EXCLUSION: &str = "Choose a folder that {agent} must not change";

/// `requireAgent` of `agent-folders.ts`.
pub const UNKNOWN_AGENT: &str = "Unknown agent.";
/// `parseMacAutomationTargets`.
pub const UNKNOWN_APPLE_APP: &str = "Unknown Apple app.";
/// The agent folder parsers of `ipc-agent-folders.ts`.
pub const INVALID_AGENT_FOLDER_INPUT: &str = "Invalid agent folder input.";
/// The channel folder parsers of `ipc-channel-folders.ts`.
pub const INVALID_CHANNEL_FOLDER_INPUT: &str = "Invalid channel folder input.";
/// `parseAgentRequest` of `agent-inputs.ts`.
pub const INVALID_AGENT_REQUEST: &str = "Invalid agent request.";

/// `interpolate` of `packages/i18n/src/message.ts`: each `{name}` (word characters) with a value gets the value; a
/// placeholder without a value stays.
pub fn interpolate(text: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count();
        if name_len > 0 && after.as_bytes().get(name_len) == Some(&b'}') {
            let name = &after[..name_len];
            match values.iter().find(|(key, _)| *key == name) {
                Some((_, value)) => out.push_str(value),
                None => out.push_str(&rest[open..open + name_len + 2]),
            }
            rest = &after[name_len + 1..];
        } else {
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(relative: &str) -> String {
        std::fs::read_to_string(format!("{}/../../{relative}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn the_catalog_texts_are_those_of_the_app() {
        let errors = |file: &str| read(&format!("packages/i18n/src/messages/en/error/{file}"));
        for (catalog, key, text) in [
            (errors("app.ts"), "error.app.notReady", NOT_READY),
            (errors("team.ts"), "error.team.folderUnavailable", FOLDER_UNAVAILABLE),
            (errors("team.ts"), "error.team.folderCreateUnsupported", FOLDER_CREATE_UNSUPPORTED),
            (errors("team.ts"), "error.team.folderNameTaken", FOLDER_NAME_TAKEN),
            (errors("team.ts"), "error.team.folderCreateRefused", FOLDER_CREATE_REFUSED),
            (errors("team.ts"), "error.team.agentFoldersUnsupported", AGENT_FOLDERS_UNSUPPORTED),
            (errors("team.ts"), "error.team.channelFoldersUnsupported", CHANNEL_FOLDERS_UNSUPPORTED),
            (errors("backend.ts"), "error.backend.channelNotFound", CHANNEL_NOT_FOUND),
            (read("packages/i18n/src/messages/en/dialog.ts"), "dialog.chooseAgentFolder", DIALOG_CHOOSE_AGENT_FOLDER),
            (
                read("packages/i18n/src/messages/en/dialog.ts"),
                "dialog.chooseChannelFolder",
                DIALOG_CHOOSE_CHANNEL_FOLDER,
            ),
            (
                read("packages/i18n/src/messages/en/dialog.ts"),
                "dialog.chooseAgentExclusion",
                DIALOG_CHOOSE_AGENT_EXCLUSION,
            ),
        ] {
            assert!(catalog.contains(&format!("\"{key}\": \"{text}\"")), "{key}");
        }
    }

    #[test]
    fn the_literal_texts_are_those_of_the_handlers() {
        let folders = read("packages/contracts/src/ipc-agent-folders.ts");
        assert!(folders.contains(&format!("throw new Error(\"{INVALID_AGENT_FOLDER_INPUT}\")")));
        let channels = read("packages/contracts/src/ipc-channel-folders.ts");
        assert!(channels.contains(&format!("throw new Error(\"{INVALID_CHANNEL_FOLDER_INPUT}\")")));
        assert!(read("src/main/agent-folders.ts").contains(&format!("throw new Error(\"{UNKNOWN_AGENT}\")")));
        assert!(read("src/main/ipc/app-inputs.ts").contains(&format!("throw new Error(\"{UNKNOWN_APPLE_APP}\")")));
        let inputs = read("src/main/ipc/agent-inputs.ts");
        assert!(inputs.contains(&format!("if (!isObject(value)) throw new Error(\"{INVALID_AGENT_REQUEST}\")")));
    }

    #[test]
    fn interpolation_keeps_unknown_placeholders() {
        assert_eq!(interpolate(DIALOG_CHOOSE_AGENT_FOLDER, &[("agent", "Ada")]), "Choose a folder for Ada");
        assert_eq!(interpolate("{a} {b} {} {a-b} {", &[("a", "1")]), "1 {b} {} {a-b} {");
        assert_eq!(interpolate("{agent}", &[("agent", "{agent}")]), "{agent}");
    }
}
