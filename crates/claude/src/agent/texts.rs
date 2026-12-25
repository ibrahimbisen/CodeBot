pub const SOURCE_TEXTS: &[(&str, &str)] = &[
    ("error.provider.claudeCloudFiles", "Claude needs {files} from the cloud before it can start, and the download did not finish. Check your internet connection, then try again. Your message is saved in this chat. Files: {names}"),
    ("status.provider.claudeBackgroundWorkStopped", "Claude was restarted, so this background work stopped: {names}"),
    ("status.provider.claudeCloudFilesDownloading", "Downloading {files} from the cloud. Claude starts after the download."),
    ("status.provider.claudeCloudFilesSkipped", "Claude started without {files} from the cloud, because the download did not finish. The download continues for a later message. Files: {names}"),
    ("error.provider.acpNoAnswer", "{provider} ended the turn with no answer. Send the message again, or start a new chat."),
    ("error.agent.turnStalled", "{provider} stopped responding, so CodeBot ended this turn. Send the message again, or choose another model."),
    ("error.provider.claudeTurnActive", "Wait for the active Claude turn before refreshing its context."),
    ("error.provider.usageLimitReached", "The account reached its usage limit."),
    ("status.provider.retryUnreachable", "{provider} cannot connect to its server. Retry {attempt} of {maxAttempts}."),
    ("status.provider.retryServerError", "The {provider} server is busy or has an error. Retry {attempt} of {maxAttempts}."),
    ("status.provider.retryRecovered", "{provider} gets answers from its server again."),
    ("error.agent.claudeSandboxBlocked", "Workspace only needs the Claude sandbox, which Claude cannot start on this computer, so the agent's commands fail. Choose Full access or another provider in the agent settings."),
    ("error.provider.claudeCustomEndpointBilling", "Claude Code sends requests to {host}, not to Anthropic: the Claude Code settings or the environment variables set this API address. {host} refused the request because of the account's balance, not because of your Claude plan. Add funds to your {host} account, or select a different model in the agent's model menu.\n{detail}"),
    ("error.provider.claudeApiKeyNoCredit", "The credit balance of the Anthropic API key is too low. A Claude plan does not pay for requests with an API key. Add credit in the Anthropic Console, or sign in to Claude in Settings and select the Claude account in the agent's model menu."),
    ("error.provider.claudeAccountNoCredit", "Your Claude account's credit balance is too low. Some requests, such as fast mode, use usage credits also when your Claude plan has usage left. Add usage credits in your Claude account, or select a different model in the agent's model menu."),
    ("error.provider.claudeServiceBlocked", "Claude's service blocked this request. This is usually a short problem on Claude's side, not a problem with your account. Send the message again in a few minutes."),
    ("error.provider.signInExpired", "Your {provider} sign-in expired. Sign in again to continue."),
    ("error.agent.claudeNoSandbox", "Claude cannot use a sandbox on this computer, so Workspace only does not work for it. Choose Full access or another provider in the agent settings."),
    ("error.backend.steerTurnChanged", "The active turn changed before this message could be steered."),
    ("status.provider.claudeFastModeNeedsUsageCredits", "Claude answered at the standard speed. Fast mode with a Claude subscription uses usage credits. Turn them on in your Claude account."),
    ("status.provider.claudeFastModeNotOnPlan", "Claude answered at the standard speed. Your Claude plan does not include fast mode."),
    ("status.provider.claudeFastModeNotFirstParty", "Claude answered at the standard speed. Fast mode works only with an Anthropic API key or a Claude subscription, not with Bedrock, Vertex, Foundry or a gateway."),
    ("status.provider.claudeFastModeModelNotAllowed", "Claude answered at the standard speed. This model cannot use fast mode on your account."),
    ("status.provider.claudeFastModeTurnedOff", "Claude answered at the standard speed. Fast mode is turned off in the Claude Code settings or by your organization."),
    ("status.provider.claudeFastModeUnavailable", "Claude answered at the standard speed. Claude Code could not use fast mode for this turn."),
    ("status.agent.claudeWriteOutside", "Write {path}, outside the agent's workspace, the shared folder and the temporary folders."),
    ("error.lock.commandAsk", "The OS sandbox is not available for this agent, so this command needs your approval."),
    ("error.lock.hookTimedOut", "CodeBot did not finish its check of this tool call in time. The tool did not run. Try again."),
    ("error.lock.containerMissing", "Strict with a container needs Docker or Podman, which CodeBot did not find. Install one of them, or choose Normal in the project settings."),
    ("error.lock.claudeStrictNoSandbox", "Strict needs the Claude sandbox, which Claude cannot start on this computer: {reason}. Choose Normal or Open in the project settings, or choose another provider."),
    ("error.lock.containerFailed", "The container for this project did not start: {reason}. Choose Normal in the project settings, or fix the container tool."),
    ("error.workflow.modelImageType", "A model step can read only PNG, JPEG, GIF and WebP pictures. Connect a picture of one of these types."),
    ("status.messaging.approve", "Approve"),
    ("status.agent.planStop", "Stop planning"),
    ("status.agent.planApprovalHeader", "Plan approval"),
    ("status.agent.planApprovalEmpty", "The agent did not write a plan."),
    ("status.agent.planApprovalDetail", "Approve the plan to let the agent build it. To change it, write what to change."),
    ("status.agent.planApproveDetail", "The agent starts to build the plan."),
    ("status.agent.planStopDetail", "Plan mode turns off, and the agent waits for your next message."),
];

pub fn source_text(key: &str, params: &[(&str, String)]) -> String {
    let Some(template) = SOURCE_TEXTS.iter().find(|(name, _)| *name == key).map(|(_, text)| *text) else {
        return key.to_string();
    };
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let value = after.find('}').and_then(|close| {
            params.iter().find(|(name, _)| *name == &after[..close]).map(|(_, value)| (close, value))
        });
        match value {
            Some((close, value)) => {
                out.push_str(value);
                rest = &after[close + 1..];
            }
            None => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}
