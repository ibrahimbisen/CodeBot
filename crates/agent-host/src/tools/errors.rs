//! The wording of tool failures for the model: `profileToolErrorMessage`, `profileAgentToolErrorMessage`
//! (`profile-tools.ts`) and `channelAgentToolErrorMessage` (`channel-agent-tools.ts`).
//!
//! A zod error carries its input only when the schema was parsed with `{ reportInput: true }`; then a string that is
//! too long has its own wording. The router keeps that difference in the issues: [`invalid`] drops the too-long detail
//! of a parse without `reportInput`.
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::zod::{Code, Issue, Seg};

const CREATE_AGENT_FIELDS: &[&str] =
    &["name", "title", "description", "avatarSeed", "avatarHue", "initialMessage", "provider", "model", "reasoningEffort"];
const UPDATE_PROFILE_FIELDS: &[&str] = &[
    "agentId",
    "name",
    "title",
    "description",
    "avatarSeed",
    "avatarHue",
    "avatarPath",
    "provider",
    "model",
    "reasoningEffort",
    "providerAccountId",
    "backupModels",
    "access",
    "computerUse",
    "notifications",
];
const UPDATE_AGENTS_FIELDS: &[&str] =
    &["agentIds", "provider", "model", "reasoningEffort", "access", "computerUse", "notifications"];
const BACKUP_MODELS_FIELDS: &str = "automatic, order";
const BACKUP_MODEL_FIELDS: &str = "provider, model, providerAccountId";

const CREATE_CHANNEL_FIELDS: &[&str] =
    &["name", "title", "instructions", "memberAgentIds", "leadAgentId", "isolated", "icon", "imagePath"];
const UPDATE_CHANNEL_FIELDS: &[&str] = &[
    "channelId",
    "name",
    "title",
    "instructions",
    "addMemberAgentIds",
    "removeMemberAgentIds",
    "leadAgentId",
    "isolated",
    "icon",
    "imagePath",
    "archived",
];
const ICON_FIELDS: &[&str] = &["name", "hue"];

/// A `ZodError` of a parse; `report_input` is `{ reportInput: true }`.
pub fn invalid(mut issues: Vec<Issue>, report_input: bool) -> ToolError {
    if !report_input {
        for issue in &mut issues {
            issue.string_too_big = None;
        }
    }
    ToolError::Invalid(issues)
}

/// `profileToolErrorMessage(error, takes)`: `takes` words the fields that the object at a path does take.
pub fn profile_tool_error_message(error: &ToolError, takes: &dyn Fn(&[Seg]) -> Option<String>) -> String {
    let issues = match error {
        ToolError::Failed(message) | ToolError::Other(message) => return message.clone(),
        ToolError::Invalid(issues) => issues,
    };
    let details: Vec<String> = issues
        .iter()
        .map(|issue| {
            if issue.code == Code::UnrecognizedKeys {
                let fields = issue.unsupported_fields();
                return takes(&issue.path).map_or_else(|| fields.clone(), |takes| format!("{fields} {takes}"));
            }
            let path = issue.path_text();
            let field = if path.is_empty() { "arguments".to_string() } else { path };
            match issue.string_too_big {
                Some((maximum, length)) => {
                    format!("{field} must have at most {maximum} characters; received {length}. Shorten it and retry.")
                }
                None => format!("{field}: {}", issue.message),
            }
        })
        .collect();
    format!("{} Correct the arguments and retry.", details.join(" "))
}

/// `profileToolErrorMessage(error)`.
pub fn profile_error_message(error: &ToolError) -> String {
    profile_tool_error_message(error, &|_| None)
}

/// `profileAgentToolErrorMessage(tool, error)`.
pub fn profile_agent_tool_error_message(tool: &str, error: &ToolError) -> String {
    profile_tool_error_message(error, &|path| {
        let tool_fields = if path.is_empty() {
            match tool {
                "create_agent" => Some(CREATE_AGENT_FIELDS),
                "update_profile" => Some(UPDATE_PROFILE_FIELDS),
                "update_agents" => Some(UPDATE_AGENTS_FIELDS),
                _ => None,
            }
        } else {
            None
        };
        if let Some(fields) = tool_fields {
            return Some(format!("{tool} takes only: {}.", fields.join(", ")));
        }
        if tool != "update_profile" || path.first() != Some(&Seg::Key("backupModels".into())) {
            return None;
        }
        let entry_fields = format!("Each backupModels.order entry takes only: {BACKUP_MODEL_FIELDS}.");
        if path.len() == 1 {
            return Some(format!("backupModels takes only: {BACKUP_MODELS_FIELDS}. {entry_fields}"));
        }
        (path.len() == 3 && path[1] == Seg::Key("order".into()) && matches!(path[2], Seg::Idx(_))).then_some(entry_fields)
    })
}

/// `channelAgentToolErrorMessage(tool, error)`.
pub fn channel_agent_tool_error_message(tool: &str, error: &ToolError) -> String {
    profile_tool_error_message(error, &|path| {
        if path.is_empty() {
            let fields = if tool == "create_channel" { CREATE_CHANNEL_FIELDS } else { UPDATE_CHANNEL_FIELDS };
            return Some(format!("{tool} takes only: {}.", fields.join(", ")));
        }
        (path.len() == 1 && path[0] == Seg::Key("icon".into())).then(|| format!("icon takes only: {}.", ICON_FIELDS.join(", ")))
    })
}

/// `${z.prettifyError(error)}\nCorrect the arguments and retry.` (the `safeParse` refusals of the router).
pub fn prettified_refusal(issues: &[Issue]) -> String {
    format!("{}\nCorrect the arguments and retry.", codebot_runtime::tools::zod::prettify(issues))
}
