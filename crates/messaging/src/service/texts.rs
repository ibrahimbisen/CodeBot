//! The English source texts (`status.messaging.*` of `packages/i18n/src/messages/en/status/messaging.ts`) the
//! service posts, and the fixed texts it gives agents. `tests/service_loop.rs` checks them against `sourceText` of
//! the recorded TypeScript.
use super::outcome::{TEXT_FAILED, TEXT_NO_ANSWER, TEXT_STOPPED};

pub const WORKING: &str = "Working on it…";
pub const QUEUED: &str = "Waiting for an earlier request to finish. The answer comes here.";
pub const BUSY: &str = "Too many requests are waiting. Try again later.";
pub const NOT_TAKEN: &str = "I could not take this message. Send it again.";
pub const FAILED: &str = TEXT_FAILED;
pub const NO_ANSWER: &str = TEXT_NO_ANSWER;
pub const STOPPED: &str = TEXT_STOPPED;
pub const STOP: &str = "Stop";
pub const NO_AGENT: &str =
    "No agent can answer here yet. Add the Slack Orchestrator in CodeBot.";
pub const DISCORD_NO_AGENT: &str =
    "No agent can answer here yet. Add the Discord Orchestrator in CodeBot.";
pub const TELEGRAM_NO_AGENT: &str = "No agent can answer here yet. In CodeBot, open Marketplace > Apps > Telegram and click Add agent.";
pub const WHATSAPP_NO_AGENT: &str =
    "No agent can answer here yet. Add the WhatsApp Orchestrator in CodeBot.";
pub const APPROVAL_TITLE: &str = "CodeBot asks for approval to continue.";
const APPROVAL_TITLE_TEAMMATE: &str = "Teammate {agent} asks for approval to continue.";
pub const APPROVAL_COMMAND: &str = "Run a command";
pub const APPROVAL_FILE_CHANGE: &str = "Change files";
pub const APPROVAL_PERMISSIONS: &str = "Get more permissions";
pub const APPROVE: &str = "Approve";
pub const DENY: &str = "Deny";
/// The line of an approval that only the owner can answer, in the app (a chat app has no buttons for it).
pub const APPROVE_IN_APP: &str = "Approve this in the CodeBot app";
const APPROVED_BY: &str = "Approved by {user}.";
const DENIED_BY: &str = "Denied by {user}.";
pub const ANSWERED_ON_HOST: &str = "Answered on the CodeBot host.";
pub const REQUEST_INACTIVE: &str = "This request is no longer active.";
const ONLY_REQUESTER: &str = "Only {user} can do this. The CodeBot host can also answer.";
pub const HOST_ONLY: &str = "Only the CodeBot host can answer this request.";
const FILES_SKIPPED: &str = "Some files were not sent: {names}.";
pub const WHATSAPP_NOT_DELIVERED: &str =
    "WhatsApp did not accept this answer, so the person did not get it.";
pub const WHATSAPP_NOT_CONFIRMED: &str =
    "WhatsApp did not confirm this answer. It can be in the chat already: check the chat.";
pub const WHATSAPP_PARTLY_DELIVERED: &str =
    "WhatsApp did not accept all of this answer, so the person got only a part of it.";

/// `MESSAGING_NOT_RUNNING` of messaging-threads.ts.
pub const NOT_RUNNING: &str = "This connection does not run now.";

/// `sourceText` with values: each `{name}` becomes its value.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in values {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

pub fn approval_title_teammate(agent: &str) -> String {
    fill(APPROVAL_TITLE_TEAMMATE, &[("agent", agent)])
}

pub fn approved_by(user: &str) -> String {
    fill(APPROVED_BY, &[("user", user)])
}

pub fn denied_by(user: &str) -> String {
    fill(DENIED_BY, &[("user", user)])
}

pub fn only_requester(user: &str) -> String {
    fill(ONLY_REQUESTER, &[("user", user)])
}

pub fn files_skipped(names: &str) -> String {
    fill(FILES_SKIPPED, &[("names", names)])
}

/// Every text with its `sourceText` key and the values the check fills in.
pub fn catalogue() -> Vec<(&'static str, String)> {
    vec![
        ("status.messaging.working", WORKING.into()),
        ("status.messaging.queued", QUEUED.into()),
        ("status.messaging.busy", BUSY.into()),
        ("status.messaging.failed", FAILED.into()),
        ("status.messaging.noAnswer", NO_ANSWER.into()),
        ("status.messaging.stopped", STOPPED.into()),
        ("status.messaging.stop", STOP.into()),
        ("status.messaging.noAgent", NO_AGENT.into()),
        ("status.messaging.discordNoAgent", DISCORD_NO_AGENT.into()),
        ("status.messaging.telegramNoAgent", TELEGRAM_NO_AGENT.into()),
        ("status.messaging.whatsappNoAgent", WHATSAPP_NO_AGENT.into()),
        ("status.messaging.approvalTitle", APPROVAL_TITLE.into()),
        (
            "status.messaging.approvalTitleTeammate",
            approval_title_teammate("Ada"),
        ),
        ("status.messaging.approvalCommand", APPROVAL_COMMAND.into()),
        (
            "status.messaging.approvalFileChange",
            APPROVAL_FILE_CHANGE.into(),
        ),
        (
            "status.messaging.approvalPermissions",
            APPROVAL_PERMISSIONS.into(),
        ),
        ("status.messaging.approve", APPROVE.into()),
        ("status.messaging.deny", DENY.into()),
        ("status.messaging.approvedBy", approved_by("@U1")),
        ("status.messaging.deniedBy", denied_by("@U1")),
        ("status.messaging.answeredOnHost", ANSWERED_ON_HOST.into()),
        ("status.messaging.requestInactive", REQUEST_INACTIVE.into()),
        ("status.messaging.onlyRequester", only_requester("@U1")),
        ("status.messaging.hostOnly", HOST_ONLY.into()),
        (
            "status.messaging.filesSkipped",
            files_skipped("a.txt, b.txt"),
        ),
        (
            "status.messaging.whatsappNotDelivered",
            WHATSAPP_NOT_DELIVERED.into(),
        ),
        (
            "status.messaging.whatsappPartlyDelivered",
            WHATSAPP_PARTLY_DELIVERED.into(),
        ),
    ]
}
