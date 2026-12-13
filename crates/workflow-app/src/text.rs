//! `sourceText(key, values)` for the keys these channels use: the English catalog (`packages/i18n/src/messages/en`), the
//! only one the app has. A test compares every text here with the catalog.

const TEXTS: &[(&str, &str)] = &[
    ("error.project.notFound", "This project no longer exists."),
    ("error.project.archived", "This project is archived. Restore it first."),
    ("error.project.nameRequired", "Give the project a name."),
    ("error.project.limit", "You have the maximum number of projects ({limit}). Delete a project first."),
    ("error.project.agentLimit", "A project can have at most {limit} agents."),
    ("error.project.agentRequired", "A project needs at least one agent."),
    ("error.project.agentNotFound", "This agent is not part of the project."),
    ("error.project.agentNameRequired", "Give the agent a name."),
    (
        "error.project.runtimeProviderMismatch",
        "A chat can use another model of the provider of its agent. For another provider, start the chat with an agent of that provider.",
    ),
    ("error.project.chatNotFound", "This chat no longer exists."),
    ("error.project.cursorInvalid", "This part of the chat list is no longer valid. Load the chats again."),
    ("error.project.folderMissing", "This folder does not exist."),
    ("error.project.folderProtected", "CodeBot cannot use this folder. Choose a different folder."),
    (
        "error.project.workspaceOutside",
        "The workspace of a project agent must be a project folder or a folder in one. Choose a different folder.",
    ),
    (
        "error.project.mainFolderMissing",
        "The main folder of this project is missing: {path}. Restore the folder or choose a new main folder.",
    ),
    (
        "error.project.providerOff",
        "{provider} is off in the project {project}. Turn it on in the project settings, or give the agent a model of a provider that is on.",
    ),
    (
        "error.project.accountOff",
        "The {provider} account of this agent is off in the project {project}. Turn it on in the project settings, or choose another account.",
    ),
    (
        "error.project.providerUseInvalid",
        "These project provider settings are not valid. Open the project settings again.",
    ),
    ("error.agent.searchQueryRequired", "A search query is required."),
    ("error.agent.messageTooLong", "Message is too long."),
    ("error.agent.messageOrAttachmentRequired", "A message or attachment is required."),
    ("error.agent.instructionsSaveFailed", "Could not save the instructions file."),
    ("error.agent.selectedGone", "The selected agent no longer exists."),
    ("error.app.notReady", "CodeBot is not ready."),
    ("project.dialog.chooseMainFolder", "Choose the main folder of the project"),
    ("project.dialog.addFolder", "Add a folder to {project}"),
    ("error.backend.channelNotFound", "Channel not found."),
    ("error.project.serverTooOld", "This server does not support projects. Update CodeBot on the computer that runs it."),
    ("error.team.routineResultsUnsupported", "Routine destinations are not supported by this connection."),
    ("error.backend.routineGone", "This routine no longer exists."),
    ("error.backend.routineResultConnectionOff", "This messaging connection is off or removed. Choose another place."),
    ("error.backend.routineResultNoDelivery", "This run has no answer to send again."),
    ("routine.feed.calendarName", "CodeBot routines"),
    ("routine.feed.eventAgent", "Agent: {name}"),
    ("routine.feed.eventChannel", "Channel: {name}"),
    ("routine.feed.eventTimezone", "Time zone: {timezone}"),
];

/// The catalog text of `key` (the key itself when it is not in the table, as `sourceText` does for a missing key).
pub fn text(key: &str) -> String {
    TEXTS.iter().find(|(name, _)| *name == key).map_or_else(|| key.to_owned(), |(_, text)| (*text).to_owned())
}

/// The catalog text with `{name}` placeholders filled (`String(value)`); unknown placeholders stay.
pub fn text_with(key: &str, values: &[(&str, &str)]) -> String {
    let source = text(key);
    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let name_len = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').map(char::len_utf8).sum::<usize>();
        if name_len > 0 && after[name_len..].starts_with('}') {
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
pub(crate) fn catalog_text(key: &str) -> Option<String> {
    use std::path::Path;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en");
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(source) = std::fs::read_to_string(&path) else { continue };
            let marker = format!("\"{key}\":");
            let Some(at) = source.find(&marker) else { continue };
            return parse_js_string(source[at + marker.len()..].trim_start());
        }
    }
    None
}

#[cfg(test)]
fn parse_js_string(source: &str) -> Option<String> {
    let mut chars = source.chars();
    let quote = chars.next().filter(|c| *c == '"' || *c == '\'')?;
    let mut out = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'u' => {
                    let code: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&code, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c if c == quote => return Some(out),
            c => out.push(c),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_is_the_catalog_text() {
        for (key, value) in TEXTS {
            assert_eq!(catalog_text(key).as_deref(), Some(*value), "{key}");
        }
    }

    #[test]
    fn placeholders_are_filled_like_source_text() {
        assert_eq!(
            text_with("error.project.limit", &[("limit", "100")]),
            "You have the maximum number of projects (100). Delete a project first."
        );
        assert_eq!(text_with("project.dialog.addFolder", &[]), "Add a folder to {project}");
        assert_eq!(text("no.such.key"), "no.such.key");
    }
}
