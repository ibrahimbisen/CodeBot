//! What the messaging service posts when a turn ends, and the texts it gives an agent for a refused call
//! (`finalPost`, `isQuietAnswer`, `roleName`, `refusal`, `tooLarge` of messaging-service.ts).
//! `tests/service_golden.rs` replays the cases recorded from the TypeScript.
use crate::js::{js_trim, prefix_utf16, utf16_len};
use crate::types::AdapterError;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// `QUIET_ANSWER` of messaging-prompt.ts: the answer that means "post nothing".
pub const QUIET_ANSWER: &str = "NO_REPLY";
/// `MESSAGING_LIMITS.roleName` (UTF-16 units).
pub const ROLE_NAME_LIMIT: usize = 100;

/// Source texts (`status.messaging.*`) the final post uses.
pub const TEXT_STOPPED: &str = "Stopped.";
pub const TEXT_FAILED: &str =
    "CodeBot could not finish this request. The CodeBot host has the details.";
pub const TEXT_DELEGATED: &str = "A teammate is working on it. The answer comes here.";
pub const TEXT_NO_ANSWER: &str = "CodeBot finished without a written answer.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FinalReaction {
    Done,
    Stopped,
    Failed,
}

/// `PendingFinal` of messaging-status-posts.ts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingFinal {
    pub answer: bool,
    pub text: String,
    #[serde(deserialize_with = "super::required_nullable")]
    pub reaction: Option<FinalReaction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_answer: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatus {
    Completed,
    Failed,
    Interrupted,
}

/// The end of a turn (`MessagingActivity` of type `finished` or `cancelled`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEnd {
    Cancelled,
    Finished {
        status: TurnStatus,
        follow_up: bool,
        teammate_request: bool,
        answer: Option<String>,
        /// How many answer files the turn made.
        files: usize,
        reason: Option<String>,
    },
}

/// The flags `finalPost` takes besides the activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FinalContext {
    pub awaits_teammate: bool,
    /// The place posts as the owner (WhatsApp own number): no status texts.
    pub quiet: bool,
    /// The connection posts only answers (no status post).
    pub answer_only: bool,
    /// The connection is live, so the answer files are sent.
    pub sends_files: bool,
}

/// `RESULT_REPORT`: a teammate's report that starts with "Status: done|partial|blocked".
static RESULT_REPORT: LazyLock<regex::Regex> = LazyLock::new(|| {
    let ws = crate::rx::WS;
    regex::Regex::new(&format!(
        r"^[{ws}]*[*_]*(?i-u:status):?[*_]*:?[{ws}]*(?i-u:done|partial|blocked)(?-u:\b)"
    ))
    .expect("valid pattern")
});

/// `isQuietAnswer`: the answer is `NO_REPLY`, maybe in quotes, backticks or emphasis.
pub fn is_quiet_answer(answer: &str) -> bool {
    let trimmed = js_trim(answer);
    let start = trimmed.trim_start_matches(['`', '*', '_', '"', '\'']);
    let core = start.trim_end_matches(['`', '*', '_', '"', '\'', '.']);
    core == QUIET_ANSWER
}

/// `finalPost`. `redact` is `redactPostText` of `@codebot/logging` (secrets out of the posted answer).
pub fn final_post(
    end: &TurnEnd,
    context: FinalContext,
    redact: impl Fn(&str) -> String,
) -> PendingFinal {
    let pending = |answer: bool, text: String, reaction: Option<FinalReaction>| PendingFinal {
        answer,
        text,
        reaction,
        replaces_answer: None,
    };
    let TurnEnd::Finished {
        status,
        follow_up,
        teammate_request,
        answer,
        files,
        reason,
    } = end
    else {
        let text = if context.quiet || context.answer_only {
            String::new()
        } else {
            TEXT_STOPPED.to_string()
        };
        return pending(false, text, Some(FinalReaction::Stopped));
    };
    let reacts = !follow_up;
    let react = |reaction: FinalReaction| reacts.then_some(reaction);
    match status {
        TurnStatus::Interrupted => {
            let text = if context.quiet || context.answer_only {
                String::new()
            } else {
                TEXT_STOPPED.to_string()
            };
            return pending(false, text, react(FinalReaction::Stopped));
        }
        TurnStatus::Failed => {
            let text = if context.quiet {
                String::new()
            } else {
                reason.clone().unwrap_or_else(|| TEXT_FAILED.to_string())
            };
            return pending(false, text, react(FinalReaction::Failed));
        }
        TurnStatus::Completed => {}
    }
    let reaction = react(FinalReaction::Done);
    let answer = answer.as_deref().filter(|a| !a.is_empty());
    if let Some(answer) = answer {
        if is_quiet_answer(answer) || (*teammate_request && RESULT_REPORT.is_match(answer)) {
            return pending(false, String::new(), reaction);
        }
        return pending(true, redact(answer), reaction);
    }
    if context.answer_only || *teammate_request {
        return pending(false, String::new(), reaction);
    }
    if !follow_up && context.awaits_teammate {
        return pending(false, TEXT_DELEGATED.to_string(), reaction);
    }
    if context.sends_files && *files > 0 {
        return pending(false, String::new(), reaction);
    }
    pending(false, TEXT_NO_ANSWER.to_string(), reaction)
}

/// `roleName`: a Discord role name cut to the limit without splitting a character.
pub fn role_name(name: &str) -> String {
    if utf16_len(name) <= ROLE_NAME_LIMIT {
        name.to_string()
    } else {
        prefix_utf16(name, ROLE_NAME_LIMIT)
    }
}

/// `tooLarge`: the download failed because the file is too large. `code` is the error's `code` property.
pub fn too_large(code: Option<&str>, message: &str) -> bool {
    code == Some("too_large") || message == "file_too_large" || message.ends_with("file is too big")
}

/// `tooLarge` for an adapter error of this crate.
pub fn adapter_too_large(error: &AdapterError) -> bool {
    match error {
        AdapterError::Telegram { description, .. } => too_large(None, description),
        AdapterError::Other(message) => too_large(None, message),
        other => too_large(None, &other.to_string()),
    }
}

/// What `refusal` reads of a failed call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalCause {
    Telegram {
        error_code: i64,
        description: String,
    },
    Discord {
        code: String,
    },
    Slack {
        code: String,
    },
    /// `WhatsAppRefusedError` (its `code` is `whatsapp_<code>`).
    WhatsAppRefused {
        code: String,
    },
    /// A plain error with this message.
    Message(String),
    /// Not an error object.
    Unknown,
}

impl From<&AdapterError> for RefusalCause {
    fn from(error: &AdapterError) -> Self {
        match error {
            AdapterError::Telegram {
                error_code,
                description,
                ..
            } => RefusalCause::Telegram {
                error_code: *error_code,
                description: description.clone(),
            },
            AdapterError::Discord { code, .. } => RefusalCause::Discord { code: code.clone() },
            AdapterError::Slack { code, .. } => RefusalCause::Slack { code: code.clone() },
            AdapterError::Connection(_) | AdapterError::WhatsAppPartlySent(_) => {
                RefusalCause::Message(error.to_string())
            }
            AdapterError::WhatsAppRefused { code } => {
                RefusalCause::WhatsAppRefused { code: code.clone() }
            }
            AdapterError::Other(message) => RefusalCause::Message(message.clone()),
        }
    }
}

const WHATSAPP_NOT_CONNECTED: &str = "WhatsApp is not connected on this number now. Tell the user to open Marketplace, then Apps, then WhatsApp, and to use Reconnect or Link again for this number.";

fn whatsapp_local_refusal(message: &str) -> Option<&'static str> {
    Some(match message {
        "place_not_allowed" => {
            "CodeBot sent nothing: the user did not allow this WhatsApp chat. Tell the user to open Marketplace, then Apps, then WhatsApp, and to use Add contact or Add group for this chat. Then the post can go to it."
        }
        "place_read_only" => {
            "CodeBot sent nothing: the user made this WhatsApp chat read only. CodeBot reads it but never posts in it. Do not post it again: give the result in the conversation that you answer."
        }
        "no_account" => {
            "CodeBot sent nothing: WhatsApp has no account for the number of this contact. Tell the user to open Marketplace, then Apps, then WhatsApp, and to check the number of this contact. This number has no WhatsApp account. Type it with its country code, such as +44 7700 900123. When the number is not correct, the user must remove the contact and add it again."
        }
        "not_connected" | "not_linked" => WHATSAPP_NOT_CONNECTED,
        "not_confirmed" => {
            "The WhatsApp connection dropped before WhatsApp confirmed the message, also after CodeBot sent it again. It can be in the chat already. Do not post it again only because of this error: tell the user to check the chat."
        }
        _ => return None,
    })
}

const DISCORD_NOT_LINKED: &str = "This Discord server is not linked to this CodeBot server now. Another CodeBot server of the user may answer there. Tell the user to open Marketplace, then Apps, then Discord, and to select Reconnect for this Discord server if this server must answer there.";

const TELEGRAM_RELAY_DOWN: &str = "CodeBot on this computer is not connected to the CodeBot service now. Telegram calls go through that service, so Telegram did not refuse this call, and the connection and place ids are not the cause. CodeBot connects again by itself. When a Telegram call fails again in a few minutes, tell the user that CodeBot on this computer cannot connect to its service, and that the computer must be online and signed in to CodeBot.";
const TELEGRAM_RELAY_TIMEOUT: &str = "The CodeBot service did not answer this Telegram call in time. Telegram did not refuse it, and the connection and place ids are not the cause.";

/// `refusal`: the text an agent gets when a platform call of its post or read failed.
pub fn refusal(cause: &RefusalCause) -> String {
    if let RefusalCause::WhatsAppRefused { code } = cause {
        return format!(
            "WhatsApp refused the message: whatsapp_{code}. It was not delivered. Do not post it again: tell the user that WhatsApp did not deliver it."
        );
    }
    let message = match cause {
        RefusalCause::Telegram { description, .. } => Some(description.as_str()),
        RefusalCause::Message(message) => Some(message.as_str()),
        RefusalCause::Discord { .. } | RefusalCause::Slack { .. } => None,
        RefusalCause::WhatsAppRefused { .. } | RefusalCause::Unknown => None,
    };
    if let Some(local) = message.and_then(whatsapp_local_refusal) {
        return local.to_string();
    }
    let code = match cause {
        RefusalCause::Discord { code } if code == "unknown_guild" => {
            return DISCORD_NOT_LINKED.to_string();
        }
        RefusalCause::Telegram {
            error_code,
            description,
        } => {
            match (*error_code, description.as_str()) {
                (503, "relay_unavailable") => return TELEGRAM_RELAY_DOWN.to_string(),
                (504, "timeout") => return TELEGRAM_RELAY_TIMEOUT.to_string(),
                _ => {}
            }
            format!("telegram_{error_code}")
        }
        RefusalCause::Discord { code } | RefusalCause::Slack { code } => code.clone(),
        _ => "no_answer".to_string(),
    };
    format!(
        "The platform refused the call: {code}. Check the connection and place ids with codebot.messaging_list_places."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_reports_follow_javascript_rules() {
        assert!(RESULT_REPORT.is_match("**Status:** done"));
        assert!(RESULT_REPORT.is_match("\u{00A0}STATUS blocked"));
        assert!(
            RESULT_REPORT.is_match("Status: doneé"),
            "JavaScript \\b is ASCII"
        );
        assert!(!RESULT_REPORT.is_match("Status: donex"));
        assert!(
            !RESULT_REPORT.is_match("ſtatus: done"),
            "no Unicode case folding without the u flag"
        );
    }

    #[test]
    fn quiet_answers() {
        assert!(is_quiet_answer("  `NO_REPLY`. "));
        assert!(is_quiet_answer("**NO_REPLY**"));
        assert!(!is_quiet_answer(".NO_REPLY"));
        assert!(!is_quiet_answer("no_reply"));
    }
}
