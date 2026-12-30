//! The English `sourceText` templates these channels show (packages/i18n/src/messages/en). A test reads the message
//! files and compares, so a changed text fails here first.

/// Every `sourceText` key the agent data channels use, with its English template.
pub const SOURCE_TEXTS: &[(&str, &str)] = &[
    ("error.agent.unknown", "Unknown agent: {id}"),
    ("error.backend.memoryGone", "This memory no longer exists."),
    ("error.backend.channelNotFound", "Channel not found."),
    ("error.backend.sharedDataUnavailable", "Shared data is unavailable."),
    ("error.backend.memoryTextRequired", "Memory text is required."),
    ("error.backend.memoryTextTooLong", "Memory text is too long."),
    ("error.backend.channelMemoryLimit", "A channel can have up to {limit} memories."),
    ("error.backend.agentMemoryLimit", "An agent can have up to {limit} memories."),
    // `mcpServers` (`mcp_servers`).
    ("error.team.mcpAccessStale", "Someone changed the access to this MCP server. Make your change again."),
    ("error.mcp.unsupported", "MCP servers are not supported by this server."),
    ("error.mcp.signInOnHost", "Sign-in to an MCP server works only in CodeBot on the host computer."),
    (
        "error.mcp.signInPageOnServer",
        "This sign-in page opens only on the server. Ask an owner or admin of the server to sign in.",
    ),
    (
        "error.mcp.signInPageOnServerSwitch",
        "This sign-in page opens only on the server. Switch to this server, then choose Sign in again.",
    ),
    ("error.mcp.signInAppUnsupported", "This server does not support sign-in apps. Update CodeBot on the host."),
    ("error.mcp.relayEnded", "This sign-in ended. Start it again."),
    ("error.mcp.signInLinkNotReady", "The sign-in page is not open yet. Try again in a moment."),
    (
        "error.mcp.relayAddressInvalid",
        "This is not the address at the end of this sign-in. Copy the full address from the browser.",
    ),    ("error.backend.sharedDataLocalOnly", "Shared data is managed on the computer that runs these agents."),
    ("error.team.routinesOnceUnsupported", "This connection cannot save routines that run once."),
    ("error.team.routineRunCommandUnsupported", "This connection cannot give the run command of a routine."),    ("dialog.filter.images", "Images"),
    ("dialog.filter.supportedFiles", "Supported files"),
    ("dialog.openLinkedFile.message", "Open “{name}”?"),
    (
        "dialog.openLinkedFile.detail",
        "An agent linked to {path}. It can run a program or install software. Open it only if you trust it.",
    ),
    ("dialog.openLinkedFile.open", "Open"),
    ("dialog.openLinkedFile.reveal", "Show in Finder"),
    ("dialog.openLinkedFile.revealInFolder", "Show in folder"),
    ("dialog.openLinkedFile.cancel", "Cancel"),
    ("error.team.workspaceDirectoryUnsupported", "Showing folders is not supported by this connection."),
    ("error.backend.attachmentNotRegularFile", "Only regular files can be attached: {name}"),
    ("error.attachment.fileTooLarge", "A file exceeds the 100 MB limit."),
    ("error.attachment.unavailable", "This file is no longer available."),
    ("error.attachment.notFound", "Attachment was not found."),
    ("error.attachment.noApp", "No app on this computer opened this file. Download it, then open it from your file manager."),
    ("dialog.filter.attachment", "Attachment"),
    ("error.attachment.totalTooLarge", "Attachments exceed the 250 MB total limit."),
    ("error.attachment.tooMany", "Choose at most {limit} files."),
    ("error.attachment.previewTooLarge", "The file exceeds the 100 MB limit."),
    (
        "error.attachment.mediaUnsupported",
        "This server does not support MP3 or MOV attachments. Update CodeBot on the host and retry.",
    ),
    (
        "error.attachment.emlUnsupported",
        "This server does not support EML attachments. Update CodeBot on the host and retry.",
    ),
    (
        "error.attachment.zipUnsupported",
        "This server does not support ZIP attachments. Update CodeBot on the host and retry.",
    ),
    (
        "error.attachment.mp4Unsupported",
        "This server does not support MP4 attachments. Update CodeBot on the host and retry.",
    ),
    (
        "error.attachment.svgUnsupported",
        "This server does not support SVG attachments. Update CodeBot on the host and retry.",
    ),
];

fn template(key: &str) -> &'static str {
    SOURCE_TEXTS.iter().find(|(name, _)| *name == key).map_or("", |(_, text)| text)
}

/// `sourceText(key, values)`: `{name}` placeholders replaced.
pub fn source_text(key: &str, values: &[(&str, &str)]) -> String {
    values.iter().fold(template(key).to_owned(), |text, (name, value)| text.replace(&format!("{{{name}}}"), value))
}

pub fn unknown_agent(id: &str) -> String {
    source_text("error.agent.unknown", &[("id", id)])
}

pub fn memory_gone() -> String {
    source_text("error.backend.memoryGone", &[])
}

pub fn channel_not_found() -> String {
    source_text("error.backend.channelNotFound", &[])
}

pub fn shared_data_unavailable() -> String {
    source_text("error.backend.sharedDataUnavailable", &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::path::Path;

    /// `"key": "text"` pairs of the English message files (a text may start on the next line).
    fn english_messages() -> HashMap<String, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
        let mut files = vec![root];
        let mut texts = HashMap::new();
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).expect("read the folder").map(|entry| entry.expect("entry").path()));
            } else if path.extension().is_some_and(|ext| ext == "ts") {
                let source = std::fs::read_to_string(&path).expect("read the file");
                for (key, text) in pairs(&source) {
                    texts.insert(key, text);
                }
            }
        }
        texts
    }

    /// The JSON string that starts at `at` (a `"`), and the index after it.
    fn json_string(source: &str, at: usize) -> Option<(String, usize)> {
        let mut escaped = false;
        for (offset, c) in source[at + 1..].char_indices() {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => {
                    let end = at + 1 + offset + 1;
                    return serde_json::from_str(&source[at..end]).ok().map(|text| (text, end));
                }
                _ => {}
            }
        }
        None
    }

    /// Every `"key": "text"` of a message file.
    fn pairs(source: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(found) = source[at..].find('"') {
            let start = at + found;
            let Some((key, after)) = json_string(source, start) else { break };
            at = after;
            let rest = source[after..].trim_start();
            if let Some(value) = rest.strip_prefix(':') {
                let value_start = source.len() - value.trim_start().len();
                if source[value_start..].starts_with('"')
                    && let Some((text, end)) = json_string(source, value_start)
                {
                    out.push((key, text));
                    at = end;
                }
            }
        }
        out
    }

    #[test]
    fn the_texts_are_those_of_the_english_messages() {
        let english = english_messages();
        for (key, text) in SOURCE_TEXTS {
            assert_eq!(english.get(*key).map(String::as_str), Some(*text), "{key}");
        }
        assert_eq!(unknown_agent("a1"), "Unknown agent: a1");
        // The db crate keeps its own copies of the memory texts.
        assert_eq!(codebot_db::channel_memory::MEMORY_GONE, memory_gone());
        assert_eq!(codebot_db::channel_memory::MEMORY_TEXT_REQUIRED, source_text("error.backend.memoryTextRequired", &[]));
        assert_eq!(codebot_db::channel_memory::MEMORY_TEXT_TOO_LONG, source_text("error.backend.memoryTextTooLong", &[]));
        assert_eq!(
            codebot_db::channel_memory::channel_memory_limit_message(32),
            source_text("error.backend.channelMemoryLimit", &[("limit", "32")])
        );
    }
}
