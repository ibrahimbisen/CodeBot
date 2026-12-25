
use std::sync::OnceLock;

use regex::Regex;

pub use codebot_runtime::prompts::turn_context::{MEMORY_OFF_UPDATE, NATURAL_TURN_REMINDER, TurnContext};
pub use codebot_runtime::redaction::Redactor;

/// `ACP_INSTRUCTIONS_REFRESH_PROMPTS`: prompts after which instructions go out again when the agent reports no context size.
pub const INSTRUCTIONS_REFRESH_PROMPTS: u32 = 10;

pub const SESSION_RELOAD_NOTE: &str = "<codebot_session_reload>\nCodeBot stopped the idle process of this session and loaded the session again. No server restarted. If a notice says that your subagents and background tasks stopped because of a server restart: CodeBot, your teammates and the tasks that you gave them with CodeBot tools still run, and their replies still come to you. Do not send those tasks again. Start again only your own background work that you still need and that no longer runs.\n</codebot_session_reload>";

/// `BACKGROUND_WAKE_NOTE`: the prompt for a command that ended after the last prompt.
pub const BACKGROUND_WAKE_NOTE: &str = "<codebot_background_wake>\nThe session changed while a command that you moved to the background ran. If the command finished, read its result and continue the task. If it still runs, end your turn.\n</codebot_background_wake>";

/// `SELF_WAKE_NOTE`: the same for a subagent or a timer.
pub const SELF_WAKE_NOTE: &str = "<codebot_background_wake>\nWork that you started in the background, such as a subagent or a timer, may have finished. The user did not see what you wrote after your last turn ended. If it finished, give its result and continue the task. If it still runs, or nothing changed since your last reply, end your turn without text.\n</codebot_background_wake>";

/// What the instruction block of the thread needs between prompts (`thread.developerInstructions`,
/// `instructionsSent`, `promptsSinceInstructions`).
#[derive(Debug, Default, Clone)]
pub struct Instructions {
    pub text: String,
    pub sent: Option<String>,
    pub prompts_since: u32,
}

impl Instructions {
    /// The block that carries the text.
    pub fn block(&self) -> String {
        format!("<codebot-developer-instructions>\n{}\n</codebot-developer-instructions>", self.text)
    }

    /// `instructionsSent = null`: after a failed turn or a compaction the text goes out again.
    pub fn forget_sent(&mut self) {
        self.sent = None;
    }
}

/// The slash command test of `#prepareTurn` (`SLASH_COMMAND`).
pub fn is_slash_command(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/[^\s/]+(?:\s|$)").unwrap()).is_match(text)
}

pub struct ThreadContext<'a> {
    pub context: &'a mut TurnContext,
    pub thread_id: &'a str,
    pub redactor: &'a Redactor,
}

/// The text blocks that go before the prompt (`#prepareTurn`), in order: instructions, session reload note, context.
/// `context_used` is the context size the agent last reported; `reload` is true after an idle stop.
pub fn prompt_prefix(instructions: &mut Instructions, thread: ThreadContext<'_>, command: bool, context_used: Option<f64>, reload: bool) -> Vec<String> {
    instructions.prompts_since += 1;
    let send = !command
        && !instructions.text.is_empty()
        && (instructions.sent.as_deref() != Some(instructions.text.as_str()) || (context_used.is_none() && instructions.prompts_since > INSTRUCTIONS_REFRESH_PROMPTS));
    if send {
        thread.context.resend(thread.thread_id);
    }
    let mut blocks = Vec::new();
    if send {
        blocks.push(instructions.block());
        instructions.sent = Some(instructions.text.clone());
        instructions.prompts_since = 1;
    }
    if !command && reload {
        blocks.push(SESSION_RELOAD_NOTE.to_string());
    }
    blocks.extend(thread.context.take(thread.thread_id, command, thread.redactor));
    blocks
}
