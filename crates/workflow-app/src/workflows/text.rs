//! `sourceText(key, values)` for the keys of the workflow channels: the English catalog
//! (`packages/i18n/src/messages/en`). A test compares every text here with the catalog.

const TEXTS: &[(&str, &str)] = &[
    ("error.app.notReady", "CodeBot is not ready."),
    ("error.backend.attachLimit", "Attach at most {limit} files."),
    ("error.backend.libraryFolderGone", "The folder does not exist or is already deleted."),
    ("error.backend.libraryFolderName", "A folder name must have 1 to {limit} characters."),
    ("error.backend.workflowFolderLimit", "A server can have up to {limit} workflow folders."),
    ("error.backend.workflowFolderPlacementLimit", "Too many workflows are in folders."),
    ("error.backend.channelArchived", "Restore this channel before sending messages or changing tasks."),
    ("error.backend.channelNotFound", "Channel not found."),
    ("error.workflow.agentMissing", "Choose an agent for this step."),
    ("error.workflow.agentStepEnded", "The agent's message for this step was removed before it answered."),
    ("error.workflow.agentStepStopped", "The agent stopped before it answered this step. Run the step again."),
    (
        "error.workflow.agentAnswerUnread",
        "CodeBot could not read the agent's answer to this step. Look in the chat of the agent before you run the step again.",
    ),
    (
        "error.workflow.answerInvalid",
        "The answer did not have the fields that this step asks for: {fields}. Run the step again.",
    ),
    (
        "error.workflow.answerSetup",
        "The answer fields of this workflow have a problem here: {fields}. Correct the workflow, then run the step again.",
    ),
    (
        "error.workflow.answerSourceEnded",
        "These fields have no value, because the step that gives them did not finish: {fields}. Run that step again first.",
    ),
    ("error.workflow.annotation", "Text, notes and shapes cannot have connections."),
    ("error.workflow.branch", "Only a condition can have yes and no connections."),
    ("error.workflow.checkInvalid", "The check of this step is not valid. Correct it, then run the step again."),
    ("error.workflow.conditionBranch", "Each connection from a condition must be yes or no."),
    ("error.workflow.conditionUnclear", "The model did not answer yes or no."),
    ("error.workflow.duplicateEdge", "These two steps already have this connection."),
    ("error.workflow.githubChoseNothing", "The model chose no label or person of this repository."),
    ("error.workflow.githubActionMissing", "Choose what this output does on GitHub."),
    ("error.workflow.githubChoiceMissing", "Choose the labels or the person for this output."),
    (
        "error.workflow.githubEventText",
        "This output cannot send the raw event of the trigger. Put an agent between the trigger and this output.",
    ),
    (
        "error.workflow.githubItemMissing",
        "This output has no issue or pull request. Start the run from a GitHub event, or put the number in its input.",
    ),
    ("error.workflow.githubPullRequestOnly", "This action works only on pull requests."),
    ("error.workflow.githubRepositoryMissing", "Choose a repository for this output."),
    ("error.workflow.githubTextMissing", "This output has no text to send. Connect a step that writes it."),
    (
        "error.workflow.discordNoMessage",
        "This output acts on the Discord message that started the run. Start the run from a Discord mention, or choose Post in channel.",
    ),
    (
        "error.workflow.slackNoMessage",
        "This output acts on the Slack message that started the run. Start the run from a Slack mention, or choose Post in channel.",
    ),
    (
        "error.workflow.telegramNoMessage",
        "This output acts on the Telegram message that started the run. Start the run from a Telegram mention, or choose Post in chat.",
    ),
    ("error.workflow.githubLocked", "This conversation is locked on GitHub."),
    ("error.workflow.githubNoAccess", "The CodeBot GitHub App cannot see this repository or item. Open GitHub and give it access."),
    ("error.workflow.githubNoWrite", "The CodeBot GitHub App cannot change this repository. Open GitHub and give it access."),
    ("error.workflow.githubRefused", "GitHub refused the change: {detail}"),
    ("error.workflow.githubUnreachable", "CodeBot could not reach GitHub. Run the step again."),
    ("error.workflow.githubNoEvent", "GitHub has no issue or pull request that this trigger starts on."),
    ("error.workflow.githubNotConnected", "Connect GitHub on the computer that runs this workflow."),
    (
        "error.workflow.githubUncertain",
        "The change stopped on its way. It can be on GitHub. Look there before you run the step again.",
    ),
    ("error.workflow.handoffFailed", "CodeBot could not send this step to its agent."),
    ("error.workflow.interrupted", "CodeBot stopped while this step ran. Run it again."),
    (
        "error.workflow.mediaEmptyRequest",
        "Write a description, or run the steps before this one so that a text or a picture comes in.",
    ),
    ("error.workflow.mediaFailed", "The model could not make the image or video. Run the step again."),
    ("error.workflow.mediaInputMissing", "A picture from a step before this one is not available. Run that step again."),
    ("error.workflow.missing", "This workflow no longer exists."),
    ("error.workflow.modelFailed", "The model could not answer. Run the step again."),
    (
        "error.workflow.modelImageType",
        "A model step can read only PNG, JPEG, GIF and WebP pictures. Connect a picture of one of these types.",
    ),
    ("error.workflow.modelUnavailable", "The model of this step is not available. Choose a different model for this step."),
    ("error.workflow.newerSteps", "This workflow has steps from a newer CodeBot. Update CodeBot to change it."),
    ("error.workflow.noDecision", "This step does not wait for a decision."),
    ("error.workflow.nodeMissing", "This step is not in the workflow."),
    ("error.workflow.nodeUnsupported", "This version of CodeBot cannot run image, file and message steps yet."),
    ("error.workflow.notRetryable", "Only a step that failed or stopped can run again."),
    ("error.workflow.outputChannelFailed", "CodeBot could not post the result in the channel. Run the step again."),
    ("error.workflow.outputChannelMissing", "Choose a channel for this output."),
    (
        "error.workflow.outputConnectionOff",
        "The messaging connection of this output is off or removed. Choose a place again.",
    ),
    ("error.workflow.outputNotRunning", "The messaging connection does not run now. Try again when it runs."),
    ("error.workflow.outputPathMissing", "Type the path of the file for this output."),
    (
        "error.workflow.outputPathInvalid",
        "This path is not allowed. Use a full path, or a path that starts with ~/, in your home folder, on an external disk (/Volumes), in iCloud Drive or in a cloud sync folder. It cannot have .. in it, start a name with a dot, be in a Library folder (other than those two), be in an app, be in /tmp, or be in the CodeBot data folder.",
    ),
    ("error.workflow.outputFileFailed", "CodeBot could not write the file. Check the path and the permissions of the folder."),
    ("error.workflow.outputPlaceMissing", "Choose a messaging place for this output."),
    ("error.workflow.outputRefused", "The place refused the post. Make sure that CodeBot can post there."),
    (
        "error.workflow.outputUncertain",
        "The post stopped on its way. Part of it can be in the place. Look there before you try again.",
    ),
    ("error.workflow.pictureMissing", "The picture is no longer on the server. Send it again."),
    ("error.workflow.pictureType", "Use a PNG, JPEG or WebP picture."),
    ("error.workflow.port", "A step cannot take this type of input."),
    (
        "error.workflow.runInputInvalid",
        "The run input does not fit the answer fields of the trigger: {fields}. Send one JSON object with these fields.",
    ),
    ("error.workflow.runMissing", "This run no longer exists."),
    (
        "error.workflow.serverTooOld",
        "This server does not support workflows. Update CodeBot on the computer that runs it.",
    ),
    (
        "error.workflow.sourceNotDone",
        "A step before this one failed or stopped the last time it ran. Run that step again first.",
    ),
    (
        "error.workflow.serverTooOld",
        "This server does not support workflows. Update CodeBot on the computer that runs it.",
    ),
    ("error.workflow.stepMissing", "This step no longer exists."),
    ("error.workflow.tooLarge", "This workflow is too large to save. Remove some drawings or long texts, then try again."),
    (
        "error.workflow.unknownValue",
        "This CodeBot does not know a setting of a step. Update CodeBot, then try again.",
    ),
    ("error.workflow.versionMissing", "This version of the workflow no longer exists."),
    ("error.workflow.webhookMissing", "This step is not a webhook trigger. Save the workflow, then try again."),
    ("error.team.workflowFoldersUnsupported", "Workflow folders are not supported by this connection."),
    ("dialog.saveWorkflow", "Save the workflow file"),
    ("dialog.filter.workflow", "CodeBot workflow files"),
];

/// The catalog text of `key` (the key itself when it is not in the table, as `sourceText` does for a missing key).
pub fn text(key: &str) -> String {
    TEXTS.iter().find(|(name, _)| *name == key).map_or_else(|| key.to_owned(), |(_, text)| (*text).to_owned())
}

/// The catalog text with `{name}` placeholders filled.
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
mod tests {
    use super::*;

    #[test]
    fn every_text_is_the_catalog_text() {
        for (key, value) in TEXTS {
            assert_eq!(crate::text::catalog_text(key).as_deref(), Some(*value), "{key}");
        }
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(text_with("error.backend.attachLimit", &[("limit", "10")]), "Attach at most 10 files.");
    }
}
