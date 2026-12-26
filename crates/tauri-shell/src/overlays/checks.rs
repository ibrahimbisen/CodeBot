//! The input checks of `packages/contracts` that the overlay channels share, and the full presentation checks of the
//! Dynamic Island (`isDynamicIslandPresentation`) and the agent dock (`isAgentDockPresentation`). `contract.rs` reads
//! the fields the controllers use after these checks have passed; `browser_dock.rs` has the browser dock's own checks.
//!
//! A missing field is `None` (JavaScript `undefined`), so that `x === undefined || ...` and `x === null || ...` stay
//! apart. Text lengths are UTF-16 lengths (`js_len`), as JavaScript counts them. The test compares every check with
//! the verdicts of the TypeScript checks over about 100 000 changed samples (`tools/record-overlay-checks.ts`,
//! `fixtures/overlay-checks.json`).
use serde_json::{Map, Value};
use url::Url;

use super::contract::js_len;

pub(super) type Field<'a> = Option<&'a Value>;

pub(super) const IDENTIFIER: usize = 128;
pub(super) const MESSAGE_TEXT: usize = 100_000;
pub(super) const AGENT_NAME: usize = 80;
pub(super) const AGENT_TITLE: usize = 120;
pub(super) const AGENT_DESCRIPTION: usize = 2_000;
pub(super) const AVATAR_URL: usize = 2_048;
pub(super) const AGENTS: usize = 100;
pub(super) const PROMPT_QUESTIONS: usize = 32;
pub(super) const SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const DIRECT_MESSAGE_TEXT: usize = 20_000;
const ACCOUNT_NAME: usize = 120;
const AGENT_TASK_TITLE: usize = 120;
pub(super) const ATTACHMENTS: usize = 10;
const ATTACHMENT_NAME: usize = 255;
const MIME_TYPE: usize = 255;
const PATH: usize = 4_096;
const PROMPT_OPTIONS: usize = 5;
const PROMPT_HEADER: usize = 120;
const PROMPT_QUESTION: usize = 2_000;
const PROMPT_OPTION_LABEL: usize = 120;
const PROMPT_OPTION_DESCRIPTION: usize = 2_000;
const SECRET_ORIGIN: usize = 2_048;

pub(super) const AGENT_PROVIDERS: [&str; 18] = [
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "pi",
    "muse",
    "inception",
    "deepseek",
    "openrouter",
    "hermes",
    "acp",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];
const AVATAR_HUES: [f64; 10] = [0.0, 30.0, 55.0, 100.0, 150.0, 185.0, 215.0, 245.0, 280.0, 320.0];
const VAULT_SKIP_REASONS: [&str; 5] = ["agent-script", "field-kind", "login-choice", "no-secret", "vault-unreadable"];

// Values.

pub(super) fn record(value: Field<'_>) -> Option<&Map<String, Value>> {
    value?.as_object()
}

pub(super) fn string(value: Field<'_>) -> Option<&str> {
    value?.as_str()
}

pub(super) fn number(value: Field<'_>) -> Option<f64> {
    value?.as_f64()
}

pub(super) fn is_null(value: Field<'_>) -> bool {
    matches!(value, Some(Value::Null))
}

pub(super) fn boolean(value: Field<'_>) -> bool {
    value.is_some_and(Value::is_boolean)
}

pub(super) fn optional_boolean(value: Field<'_>) -> bool {
    value.is_none() || boolean(value)
}

/// `x === undefined || check(x)`.
pub(super) fn optional(value: Field<'_>, check: impl Fn(Field<'_>) -> bool) -> bool {
    value.is_none() || check(value)
}

/// `x === null || check(x)`.
pub(super) fn nullable(value: Field<'_>, check: impl Fn(Field<'_>) -> bool) -> bool {
    is_null(value) || check(value)
}

/// `isBoundedString`.
pub(super) fn bounded(value: Field<'_>, maximum: usize) -> bool {
    string(value).is_some_and(|text| js_len(text) <= maximum)
}

/// A bounded string that is not empty (`isShortString` of the island, `isBoundedString && length > 0`).
pub(super) fn short(value: Field<'_>, maximum: usize) -> bool {
    string(value).is_some_and(|text| !text.is_empty() && js_len(text) <= maximum)
}

/// `isNullableBoundedString`.
pub(super) fn nullable_bounded(value: Field<'_>, maximum: usize) -> bool {
    is_null(value) || bounded(value, maximum)
}

/// `isIdentifier`.
pub(super) fn identifier(value: Field<'_>) -> bool {
    short(value, IDENTIFIER)
}

/// `isRequestId`.
pub(super) fn request_id(value: Field<'_>) -> bool {
    value.is_some_and(Value::is_number) || identifier(value)
}

/// `integerInRange`.
pub(super) fn integer_in_range(value: Field<'_>, minimum: f64, maximum: f64) -> bool {
    number(value).is_some_and(|number| number.fract() == 0.0 && number >= minimum && number <= maximum)
}

pub(super) fn one_of(value: Field<'_>, values: &[&str]) -> bool {
    string(value).is_some_and(|text| values.contains(&text))
}

/// `isList`: an array of at most `maximum` items that all pass.
pub(super) fn list(value: Field<'_>, maximum: usize, item: impl Fn(Field<'_>) -> bool) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.len() <= maximum && items.iter().all(|entry| item(Some(entry))))
}

/// A non-empty `list`.
fn filled_list(value: Field<'_>, maximum: usize, item: impl Fn(Field<'_>) -> bool) -> bool {
    value.and_then(Value::as_array).is_some_and(|items| !items.is_empty()) && list(value, maximum, item)
}

/// `^[a-z][a-z0-9-]{0,n}$`.
fn lower_name(text: &str, maximum: usize) -> bool {
    let bytes = text.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_lowercase)
        && bytes.len() <= maximum
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

// Shared contract checks.

/// `isAgentProvider`.
pub(super) fn known_provider(value: Field<'_>) -> bool {
    one_of(value, &AGENT_PROVIDERS)
}

/// `isAgentProviderRef`: a known provider or `PROVIDER_ID_PATTERN` (`/^[a-z][a-z0-9-]{0,63}$/u`).
pub(super) fn provider_ref(value: Field<'_>) -> bool {
    known_provider(value) || string(value).is_some_and(|text| lower_name(text, 64))
}

/// `isAvatarHue`.
pub(super) fn avatar_hue(value: Field<'_>) -> bool {
    number(value).is_some_and(|hue| AVATAR_HUES.contains(&hue))
}

/// `isAvatarColor` (`/^#[0-9a-f]{6}$/`).
fn avatar_color(value: Field<'_>) -> bool {
    string(value).is_some_and(|text| {
        text.len() == 7
            && text.starts_with('#')
            && text.bytes().skip(1).all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// `isAttachmentSummary`.
pub(super) fn attachment(value: Field<'_>) -> bool {
    let Some(attachment) = record(value) else { return false };
    identifier(attachment.get("id"))
        && bounded(attachment.get("name"), ATTACHMENT_NAME)
        && number(attachment.get("size")).is_some_and(|size| size >= 0.0)
        && one_of(attachment.get("kind"), &["image", "file"])
        && bounded(attachment.get("mimeType"), MIME_TYPE)
        && one_of(attachment.get("previewKind"), &["image", "pdf", "text", "none"])
        && nullable_bounded(attachment.get("previewUrl"), AVATAR_URL)
}

/// `isAgentPromptQuestion`.
pub(super) fn prompt_question(value: Field<'_>) -> bool {
    let Some(question) = record(value) else { return false };
    let option = |option: Field<'_>| {
        record(option).is_some_and(|option| {
            bounded(option.get("label"), PROMPT_OPTION_LABEL)
                && bounded(option.get("description"), PROMPT_OPTION_DESCRIPTION)
        })
    };
    bounded(question.get("id"), IDENTIFIER)
        && bounded(question.get("header"), PROMPT_HEADER)
        && bounded(question.get("question"), PROMPT_QUESTION)
        && optional(question.get("detail"), |detail| bounded(detail, PROMPT_QUESTION))
        && boolean(question.get("isSecret"))
        && optional_boolean(question.get("multiSelect"))
        && nullable(question.get("options"), |options| list(options, PROMPT_OPTIONS, option))
}

fn path_list(value: Field<'_>) -> bool {
    list(value, AGENTS, |path| bounded(path, PATH))
}

/// `isAgentApproval`.
pub(super) fn approval(value: Field<'_>) -> bool {
    let Some(approval) = record(value) else { return false };
    let permissions = |permissions: Field<'_>| {
        record(permissions).is_some_and(|permissions| {
            record(permissions.get("fileSystem"))
                .is_some_and(|files| path_list(files.get("read")) && path_list(files.get("write")))
                && boolean(permissions.get("network"))
        })
    };
    request_id(approval.get("requestId"))
        && identifier(approval.get("agentId"))
        && identifier(approval.get("threadId"))
        && identifier(approval.get("turnId"))
        && one_of(approval.get("kind"), &["command", "file-change", "permissions"])
        && nullable_bounded(approval.get("command"), MESSAGE_TEXT)
        && nullable_bounded(approval.get("cwd"), PATH)
        && nullable_bounded(approval.get("reason"), MESSAGE_TEXT)
        && nullable_bounded(approval.get("grantRoot"), PATH)
        && nullable(approval.get("permissions"), permissions)
}

/// `isBrowserSecretRequest`: the origin is an https origin, written as its own origin.
fn secret_request(value: Field<'_>) -> bool {
    let Some(secret) = record(value) else { return false };
    if secret.get("requiresReload").is_some_and(|reload| reload != &Value::Bool(true))
        || !one_of(secret.get("method"), &["password", "otp", "authenticator"])
        || !integer_in_range(secret.get("digits"), 4.0, 12.0)
    {
        return false;
    }
    let Some(origin) = string(secret.get("origin")).filter(|origin| js_len(origin) <= SECRET_ORIGIN) else {
        return false;
    };
    Url::parse(origin).is_ok_and(|url| url.scheme() == "https" && url.origin().ascii_serialization() == origin)
}

/// `isBrowserTakeoverRequest`.
pub(super) fn takeover(value: Field<'_>) -> bool {
    let Some(request) = record(value) else { return false };
    request_id(request.get("requestId"))
        && identifier(request.get("agentId"))
        && identifier(request.get("threadId"))
        && identifier(request.get("turnId"))
        && identifier(request.get("tabId"))
        && optional(request.get("secret"), secret_request)
        && optional(request.get("reason"), |reason| one_of(reason, &["sign-in-blocked"]))
        && optional(request.get("vaultSkip"), |skip| one_of(skip, &VAULT_SKIP_REASONS))
}

// The Dynamic Island (`ipc-dynamic-island.ts`).

const ISLAND_TEXT: usize = 160;
const ISLAND_MAX_COUNT: f64 = 10_000.0;
const ISLAND_BOARD_LIMIT: usize = 100;
const ISLAND_FINISHED_LIMIT: usize = 3;
const ISLAND_WORKING_LIMIT: usize = 3;
const ISLAND_NAME: usize = 80;
const ISLAND_SERVERS: usize = 256;
const SERVER_SHAPES: [&str; 10] = [
    "squircle",
    "cercle",
    "galet",
    "capsule",
    "carre",
    "losange",
    "triangle",
    "pentagone",
    "hexagone",
    "nuage",
];

fn nullable_short(value: Field<'_>, maximum: usize) -> bool {
    is_null(value) || short(value, maximum)
}

/// `isSafeCount`.
fn safe_count(value: Field<'_>) -> bool {
    integer_in_range(value, 0.0, ISLAND_MAX_COUNT)
}

/// `isDynamicIslandRequestId`: a short text or a safe integer.
pub(super) fn island_request_id(value: Field<'_>) -> bool {
    short(value, ISLAND_TEXT) || integer_in_range(value, -SAFE_INTEGER, SAFE_INTEGER)
}

/// `isAgentIdentity`.
fn identity(value: Field<'_>) -> bool {
    let Some(agent) = record(value) else { return false };
    short(agent.get("id"), ISLAND_TEXT)
        && short(agent.get("name"), 120)
        && short(agent.get("avatarSeed"), ISLAND_TEXT)
        && nullable(agent.get("avatarHue"), avatar_hue)
        && optional(agent.get("avatarColor"), |color| nullable(color, avatar_color))
        && nullable_short(agent.get("avatarUrl"), AVATAR_URL)
        && optional(agent.get("project"), |project| short(project, ISLAND_NAME))
}

fn server_appearance(value: Field<'_>) -> bool {
    let hex = |color: Field<'_>| {
        string(color).and_then(|color| color.strip_prefix('#')).is_some_and(|digits| {
            digits.len() == 6 && digits.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    };
    record(value).is_some_and(|appearance| {
        one_of(appearance.get("shape"), &SERVER_SHAPES) && nullable(appearance.get("color"), hex)
    })
}

fn server_names(value: Field<'_>) -> bool {
    let server = |value: Field<'_>| {
        record(value).is_some_and(|server| {
            short(server.get("id"), ISLAND_TEXT)
                && short(server.get("name"), ISLAND_NAME)
                && nullable_short(server.get("logoUrl"), AVATAR_URL)
                && nullable(server.get("appearance"), server_appearance)
        })
    };
    record(value).is_some_and(|names| {
        one_of(names.get("show"), &["all", "requests"]) && list(names.get("servers"), ISLAND_SERVERS, server)
    })
}

fn working_item(value: Field<'_>) -> bool {
    record(value).is_some_and(|item| {
        identity(item.get("agent")) && short(item.get("task"), 240) && nullable_short(item.get("turnId"), ISLAND_TEXT)
    })
}

fn message_item(value: Field<'_>) -> bool {
    record(value).is_some_and(|item| {
        identity(item.get("agent"))
            && short(item.get("messageId"), ISLAND_TEXT)
            && short(item.get("text"), 600)
            && short(item.get("createdAt"), 80)
    })
}

/// `requestId`, `agent`, `title` and `detail` of the prompt, approval and takeover items.
fn attention_head(item: &Map<String, Value>) -> bool {
    island_request_id(item.get("requestId"))
        && identity(item.get("agent"))
        && short(item.get("title"), 180)
        && nullable_short(item.get("detail"), 600)
}

fn question_item(value: Field<'_>) -> bool {
    let Some(question) = record(value) else { return false };
    let option = |option: Field<'_>| {
        record(option).is_some_and(|option| {
            short(option.get("label"), PROMPT_OPTION_LABEL) && short(option.get("description"), PROMPT_OPTION_DESCRIPTION)
        })
    };
    short(question.get("id"), IDENTIFIER)
        && short(question.get("header"), PROMPT_HEADER)
        && short(question.get("question"), PROMPT_QUESTION)
        && optional(question.get("detail"), |detail| short(detail, PROMPT_QUESTION))
        && boolean(question.get("isSecret"))
        && nullable(question.get("options"), |options| list(options, PROMPT_OPTIONS, option))
}

fn prompt_item(value: Field<'_>) -> bool {
    record(value).is_some_and(|item| {
        attention_head(item) && list(item.get("questions"), PROMPT_QUESTIONS, question_item)
    })
}

fn island_approval(value: Field<'_>) -> bool {
    let Some(approval) = record(value) else { return false };
    let short_list = |value: Field<'_>| list(value, 3, |item| short(item, 600));
    one_of(approval.get("kind"), &["command", "file-change", "permissions"])
        && ["command", "cwd", "reason", "grantRoot"].iter().all(|key| nullable_short(approval.get(*key), 600))
        && nullable(approval.get("permissions"), |permissions| {
            record(permissions).is_some_and(|permissions| {
                record(permissions.get("fileSystem")).is_some_and(|files| {
                    boolean(permissions.get("network")) && short_list(files.get("read")) && short_list(files.get("write"))
                })
            })
        })
}

fn approval_item(value: Field<'_>) -> bool {
    record(value).is_some_and(|item| {
        attention_head(item) && boolean(item.get("truncated")) && island_approval(item.get("approval"))
    })
}

fn takeover_item(value: Field<'_>) -> bool {
    record(value).is_some_and(attention_head)
}

fn failure_item(value: Field<'_>) -> bool {
    record(value).is_some_and(|item| {
        short(item.get("turnId"), ISLAND_TEXT)
            && identity(item.get("agent"))
            && short(item.get("title"), 180)
            && nullable_short(item.get("detail"), 600)
    })
}

fn attention_entry(value: Field<'_>) -> bool {
    let Some(entry) = record(value) else { return false };
    if !short(entry.get("serverId"), ISLAND_TEXT) || !nullable_short(entry.get("since"), 80) {
        return false;
    }
    let item = entry.get("item");
    match entry.get("mode").and_then(Value::as_str) {
        Some("question") => prompt_item(item),
        Some("approval") => approval_item(item),
        Some("takeover") => takeover_item(item),
        Some("failed") => failure_item(item),
        _ => false,
    }
}

fn board(value: Field<'_>) -> bool {
    let Some(board) = record(value) else { return false };
    let board_working = |value: Field<'_>| {
        working_item(value)
            && record(value).is_some_and(|item| {
                short(item.get("serverId"), ISLAND_TEXT)
                    && nullable_short(item.get("startedAt"), 80)
                    && safe_count(item.get("subagents"))
                    && safe_count(item.get("background"))
            })
    };
    let board_reply = |value: Field<'_>| {
        message_item(value)
            && record(value)
                .is_some_and(|item| short(item.get("serverId"), ISLAND_TEXT) && safe_count(item.get("unreadCount")))
    };
    let finished = |value: Field<'_>| {
        record(value).is_some_and(|item| {
            short(item.get("serverId"), ISLAND_TEXT)
                && identity(item.get("agent"))
                && short(item.get("finishedAt"), 80)
        })
    };
    list(board.get("attention"), ISLAND_BOARD_LIMIT, attention_entry)
        && list(board.get("working"), ISLAND_BOARD_LIMIT, board_working)
        && list(board.get("replies"), ISLAND_BOARD_LIMIT, board_reply)
        && list(board.get("finished"), ISLAND_FINISHED_LIMIT, finished)
}

/// `isDynamicIslandPresentation`.
pub fn island_presentation(value: Field<'_>) -> bool {
    let Some(presentation) = record(value) else { return false };
    let field = |key: &str| presentation.get(key);
    if !short(field("serverId"), ISLAND_TEXT)
        || !optional(field("board"), board)
        || !optional(field("serverNames"), server_names)
    {
        return false;
    }
    match field("mode").and_then(Value::as_str) {
        Some("idle") => true,
        Some("working") => list(field("working"), ISLAND_WORKING_LIMIT, working_item),
        Some("message") => safe_count(field("unreadCount")) && message_item(field("message")),
        Some("question") => prompt_item(field("item")) && safe_count(field("remainingCount")),
        Some("approval") => approval_item(field("item")) && safe_count(field("remainingCount")),
        Some("takeover") => takeover_item(field("item")),
        Some("failed") => failure_item(field("item")),
        _ => false,
    }
}

// The agent dock (`ipc-agent-dock.ts`).

const DOCK_SEATS: usize = 24;
pub(super) const DOCK_SAVED_SEATS: usize = 200;
const DOCK_OWN_SENDERS: usize = 8;
const DOCK_MESSAGES: usize = 60;
const DOCK_COUNT: f64 = 10_000.0;
const DOCK_DISPLAYS: usize = 16;
const DOCK_RESULTS: usize = 24;
const DOCK_RESULT_LABEL: usize = 200;
const DOCK_CHANNELS: usize = 100;
const DOCK_CHANNEL_IMAGE_URL: usize = 2_048;
const DOCK_INPUT_EXTENT: f64 = 100_000.0;
const DOCK_BACKUP_MODELS: usize = 64;
const DOCK_BACKUP_MODEL_KEY: usize = 400;
const DOCK_BACKUP_MODEL_LABEL: usize = 200;
const DOCK_PAGE_TITLE: usize = 500;
const DOCK_PAGE_ORIGIN: usize = 2_048;
const DOCK_THREADS: usize = 50;
const DOCK_THREAD_TIME: usize = 64;
const DOCK_MODEL_NAME: usize = 200;
const DOCK_SIZE_MIN: f64 = 70.0;
const DOCK_SIZE_MAX: f64 = 140.0;
const DOCK_MOODS: [&str; 7] = ["idle", "working", "waiting", "failed", "responded", "connecting", "asleep"];
const DOCK_WAIT_REASONS: [&str; 3] = ["question", "approval", "takeover"];
const DOCK_THREAD_STATES: [&str; 5] = ["idle", "working", "queued", "awaiting", "failed"];

/// `isCount` of the dock.
fn dock_count(value: Field<'_>) -> bool {
    integer_in_range(value, 0.0, DOCK_COUNT)
}

fn display_id(value: Field<'_>) -> bool {
    integer_in_range(value, 0.0, SAFE_INTEGER)
}

/// `isAgentDockDisplay`.
fn dock_display(value: Field<'_>) -> bool {
    let Some(display) = record(value) else { return false };
    match display.get("kind").and_then(Value::as_str) {
        Some("window" | "primary" | "all") => true,
        Some("display") => display_id(display.get("id")),
        _ => false,
    }
}

/// `isAgentDockOffset`.
fn dock_offset(value: Field<'_>) -> bool {
    let Some(offset) = record(value) else { return false };
    let bounds = |bounds: Field<'_>| {
        record(bounds).is_some_and(|bounds| {
            integer_in_range(bounds.get("x"), -DOCK_INPUT_EXTENT, DOCK_INPUT_EXTENT)
                && integer_in_range(bounds.get("y"), -DOCK_INPUT_EXTENT, DOCK_INPUT_EXTENT)
                && integer_in_range(bounds.get("width"), 1.0, DOCK_INPUT_EXTENT)
                && integer_in_range(bounds.get("height"), 1.0, DOCK_INPUT_EXTENT)
        })
    };
    display_id(offset.get("displayId"))
        && number(offset.get("offset")).is_some_and(|offset| (0.0..=1.0).contains(&offset))
        && optional(offset.get("bounds"), bounds)
}

/// `isAgent` of the dock.
fn dock_agent(value: Field<'_>) -> bool {
    let Some(agent) = record(value) else { return false };
    identifier(agent.get("id"))
        && bounded(agent.get("name"), AGENT_NAME)
        && bounded(agent.get("title"), AGENT_TITLE)
        && bounded(agent.get("description"), AGENT_DESCRIPTION)
        && bounded(agent.get("avatarSeed"), IDENTIFIER)
        && nullable(agent.get("avatarHue"), avatar_hue)
        && nullable(agent.get("avatarColor"), avatar_color)
        && nullable_bounded(agent.get("avatarUrl"), AVATAR_URL)
        && optional(agent.get("chatColor"), avatar_color)
        && optional(agent.get("confirmModel"), |model| bounded(model, DOCK_MODEL_NAME))
}

/// `isChannelIcon`: a name like `rocket` and an integer hue in [0, 360).
fn channel_icon(value: Field<'_>) -> bool {
    record(value).is_some_and(|icon| {
        string(icon.get("name")).is_some_and(|name| lower_name(name, 40))
            && number(icon.get("hue")).is_some_and(|hue| hue.fract() == 0.0 && (0.0..360.0).contains(&hue))
    })
}

/// `isChannel` of the dock.
fn dock_channel(value: Field<'_>) -> bool {
    let Some(channel) = record(value) else { return false };
    identifier(channel.get("id"))
        && bounded(channel.get("name"), AGENT_NAME)
        && bounded(channel.get("title"), AGENT_TITLE)
        && list(channel.get("members"), AGENTS, identifier)
        && nullable(channel.get("icon"), channel_icon)
        && nullable_bounded(channel.get("imageUrl"), DOCK_CHANNEL_IMAGE_URL)
}

/// `isSeatRef`.
fn seat_ref(value: Field<'_>) -> bool {
    record(value).is_some_and(|seat| one_of(seat.get("kind"), &["agent", "channel"]) && identifier(seat.get("id")))
}

/// `isSeatState`.
fn seat_state(value: Field<'_>) -> bool {
    let Some(state) = record(value) else { return false };
    match state.get("kind").and_then(Value::as_str) {
        Some("waiting") => {
            one_of(state.get("reason"), &DOCK_WAIT_REASONS)
                && nullable_bounded(state.get("detail"), DIRECT_MESSAGE_TEXT)
        }
        Some("working" | "responded") => true,
        Some("unread") => dock_count(state.get("count")),
        Some("routine") => {
            one_of(state.get("phase"), &["running", "queued", "failed"]) && dock_count(state.get("count"))
        }
        Some("limited") => nullable(state.get("resetsAt"), |at| integer_in_range(at, 0.0, SAFE_INTEGER)),
        _ => false,
    }
}

/// `isSeat`.
fn seat(value: Field<'_>) -> bool {
    let Some(seat) = record(value) else { return false };
    if !nullable(seat.get("state"), seat_state) || !boolean(seat.get("temporary")) {
        return false;
    }
    match seat.get("kind").and_then(Value::as_str) {
        Some("agent") => dock_agent(seat.get("agent")) && one_of(seat.get("mood"), &DOCK_MOODS),
        Some("channel") => dock_channel(seat.get("channel")),
        _ => false,
    }
}

fn thread(value: Field<'_>) -> bool {
    record(value)
        .is_some_and(|thread| identifier(thread.get("taskId")) && short(thread.get("title"), AGENT_TASK_TITLE))
}

fn thread_choices(value: Field<'_>) -> bool {
    let choice = |value: Field<'_>| {
        record(value).is_some_and(|choice| {
            let status = record(choice.get("status")).is_some_and(|status| {
                if status.get("kind").and_then(Value::as_str) == Some("waiting") {
                    one_of(status.get("reason"), &DOCK_WAIT_REASONS)
                } else {
                    one_of(status.get("kind"), &DOCK_THREAD_STATES)
                }
            });
            identifier(choice.get("id"))
                && bounded(choice.get("title"), AGENT_TASK_TITLE)
                && bounded(choice.get("updatedAt"), DOCK_THREAD_TIME)
                && status
                && dock_count(choice.get("unread"))
        })
    };
    record(value).is_some_and(|choices| {
        identifier(choices.get("activeId")) && list(choices.get("threads"), DOCK_THREADS, choice)
    })
}

/// `isMessage` of the dock.
fn dock_message(value: Field<'_>) -> bool {
    let Some(message) = record(value) else { return false };
    let member = |member: Field<'_>| {
        record(member).is_some_and(|member| identifier(member.get("id")) && bounded(member.get("name"), ACCOUNT_NAME))
    };
    identifier(message.get("id"))
        && one_of(message.get("author"), &["you", "agent"])
        && nullable(message.get("senderAgentId"), identifier)
        && nullable(message.get("senderMember"), member)
        && one_of(message.get("kind"), &["text", "error", "context-reset"])
        && bounded(message.get("body"), MESSAGE_TEXT)
        && list(message.get("attachments"), ATTACHMENTS, attachment)
        && optional_boolean(message.get("visual"))
}

fn dock_prompt(value: Field<'_>) -> bool {
    let Some(prompt) = record(value) else { return false };
    request_id(prompt.get("requestId"))
        && identifier(prompt.get("agentId"))
        && nullable(prompt.get("threadId"), identifier)
        && identifier(prompt.get("turnId"))
        && filled_list(prompt.get("questions"), PROMPT_QUESTIONS, prompt_question)
        && dock_count(prompt.get("attempt"))
}

fn dock_takeover(value: Field<'_>) -> bool {
    let Some(takeover_state) = record(value) else { return false };
    let page = |page: Field<'_>| {
        record(page).is_some_and(|page| {
            bounded(page.get("title"), DOCK_PAGE_TITLE) && bounded(page.get("origin"), DOCK_PAGE_ORIGIN)
        })
    };
    let vault = |vault: Field<'_>| {
        record(vault).is_some_and(|vault| {
            nullable_bounded(vault.get("server"), AGENT_NAME)
                && optional(vault.get("blocked"), |blocked| one_of(blocked, &["role", "version"]))
        })
    };
    takeover(takeover_state.get("request"))
        && nullable(takeover_state.get("page"), page)
        && bounded(takeover_state.get("agentName"), AGENT_NAME)
        && nullable(takeover_state.get("vault"), vault)
        && dock_count(takeover_state.get("attempt"))
}

/// `isAgentModel` (`/^[A-Za-z0-9][A-Za-z0-9._:/[\],=-]*$/`, at most 160).
fn agent_model(value: Field<'_>) -> bool {
    string(value).is_some_and(|model| {
        let bytes = model.as_bytes();
        bytes.len() <= 160
            && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
            && bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || b"._:/[],=-".contains(byte))
    })
}

/// `isProviderAccountId` (`/^(?:default|a[0-9a-f]{16})$/u`).
fn provider_account_id(value: Field<'_>) -> bool {
    string(value).is_some_and(|id| {
        id == "default"
            || (id.len() == 17
                && id.starts_with('a')
                && id.bytes().skip(1).all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    })
}

fn usage_limit(value: Field<'_>) -> bool {
    let Some(limit) = record(value) else { return false };
    let backup = |value: Field<'_>| {
        record(value).is_some_and(|backup| {
            let choice = record(backup.get("choice")).is_some_and(|choice| {
                known_provider(choice.get("provider"))
                    && agent_model(choice.get("model"))
                    && optional(choice.get("providerAccountId"), provider_account_id)
            });
            short(backup.get("key"), DOCK_BACKUP_MODEL_KEY)
                && choice
                && bounded(backup.get("model"), DOCK_BACKUP_MODEL_LABEL)
                && nullable_bounded(backup.get("account"), DOCK_BACKUP_MODEL_LABEL)
                && one_of(backup.get("state"), &["ready", "limit", "unavailable"])
        })
    };
    identifier(limit.get("agentId"))
        && known_provider(limit.get("provider"))
        && nullable_bounded(limit.get("model"), DOCK_BACKUP_MODEL_LABEL)
        && nullable_bounded(limit.get("agentName"), AGENT_NAME)
        && nullable(limit.get("resetsAt"), |at| integer_in_range(at, 0.0, SAFE_INTEGER))
        && filled_list(limit.get("options"), DOCK_BACKUP_MODELS, backup)
        && boolean(limit.get("rememberable"))
        && dock_count(limit.get("attempt"))
}

/// `isChat`.
fn chat(value: Field<'_>) -> bool {
    let Some(chat) = record(value) else { return false };
    let approval_state = |value: Field<'_>| {
        record(value).is_some_and(|state| {
            approval(state.get("approval")) && dock_count(state.get("attempt")) && boolean(state.get("cut"))
        })
    };
    seat_ref(chat.get("seat"))
        && optional(chat.get("thread"), |value| nullable(value, thread))
        && optional(chat.get("threads"), |value| nullable(value, thread_choices))
        && list(chat.get("messages"), DOCK_MESSAGES, dock_message)
        && boolean(chat.get("working"))
        && nullable(chat.get("wait"), |wait| one_of(wait, &DOCK_WAIT_REASONS))
        && nullable(chat.get("approval"), approval_state)
        && nullable(chat.get("prompt"), dock_prompt)
        && nullable(chat.get("takeover"), dock_takeover)
        && nullable(chat.get("usageLimit"), usage_limit)
}

/// `isResult`.
fn dock_result(value: Field<'_>) -> bool {
    record(value).is_some_and(|result| {
        identifier(result.get("id"))
            && identifier(result.get("agentId"))
            && one_of(result.get("kind"), &["file", "message"])
            && short(result.get("label"), DOCK_RESULT_LABEL)
            && integer_in_range(result.get("at"), 0.0, SAFE_INTEGER)
    })
}

/// `isAgentDockPresentation`.
pub fn dock_presentation(value: Field<'_>) -> bool {
    let Some(presentation) = record(value) else { return false };
    let field = |key: &str| presentation.get(key);
    identifier(field("serverId"))
        && dock_display(field("display"))
        && one_of(field("edge"), &["left", "right"])
        && boolean(field("autoHide"))
        && boolean(field("edgeStrip"))
        && integer_in_range(field("sizePercent"), DOCK_SIZE_MIN, DOCK_SIZE_MAX)
        && list(field("offsets"), DOCK_DISPLAYS, dock_offset)
        && list(field("seats"), DOCK_SEATS, seat)
        && list(field("available"), AGENTS, dock_agent)
        && list(field("availableChannels"), DOCK_CHANNELS, dock_channel)
        && list(field("agents"), AGENTS, dock_agent)
        && list(field("chats"), DOCK_SEATS, chat)
        && list(field("results"), DOCK_RESULTS, dock_result)
        && optional(field("saved"), |saved| nullable(saved, |saved| list(saved, DOCK_SAVED_SEATS, seat_ref)))
        && optional(field("ownSenderIds"), |ids| list(ids, DOCK_OWN_SENDERS, identifier))
}

/// The recorded verdicts of the TypeScript checks (`tools/record-overlay-checks.ts`).
#[cfg(test)]
pub(super) mod recorded {
    use std::sync::OnceLock;

    use serde_json::{Value, json};

    pub fn fixture() -> &'static Value {
        static FIXTURE: OnceLock<Value> = OnceLock::new();
        FIXTURE.get_or_init(|| serde_json::from_str(include_str!("fixtures/overlay-checks.json")).expect("fixture"))
    }

    /// A valid sample of a check.
    pub fn sample(check: &str, index: usize) -> Value {
        fixture()["samples"][check][index].clone()
    }

    #[derive(Debug)]
    enum Change {
        Delete,
        Set(Value),
        Text(String, usize),
        Fill(usize),
        Extra,
    }

    /// `operations` of the recorder, in its order.
    fn changes(value: &Value, root: bool) -> Vec<Change> {
        let constants = &fixture()["constants"];
        let items = |key: &str| constants[key].as_array().cloned().unwrap_or_default();
        let mut out = Vec::new();
        if !root {
            out.push(Change::Delete);
        }
        out.extend(items("scalars").into_iter().map(Change::Set));
        match value {
            Value::String(_) => {
                for case in items("textCases") {
                    let unit = case[0].as_str().unwrap_or_default().to_owned();
                    out.push(Change::Text(unit, case[1].as_u64().unwrap_or(0) as usize));
                }
                out.extend(items("specialTexts").into_iter().map(Change::Set));
            }
            Value::Number(_) => out.extend(items("numbers").into_iter().map(Change::Set)),
            Value::Array(list) if !list.is_empty() => {
                out.extend(items("fillSizes").iter().map(|size| Change::Fill(size.as_u64().unwrap_or(0) as usize)));
            }
            Value::Object(_) => out.push(Change::Extra),
            _ => {}
        }
        out
    }

    fn child<'a>(value: &'a mut Value, key: &Value) -> &'a mut Value {
        match key {
            Value::Number(index) => &mut value[index.as_u64().unwrap_or(0) as usize],
            _ => &mut value[key.as_str().unwrap_or_default()],
        }
    }

    fn apply(base: &Value, path: &[Value], change: &Change) -> Value {
        if path.is_empty()
            && let Change::Set(value) = change
        {
            return value.clone();
        }
        let mut root = base.clone();
        let target = match path.split_last() {
            None => &mut root,
            Some((last, parents)) => {
                let parent = parents.iter().fold(&mut root, child);
                if let Change::Delete = change {
                    match parent {
                        Value::Array(items) => {
                            items.remove(last.as_u64().unwrap_or(0) as usize);
                        }
                        Value::Object(record) => {
                            record.remove(last.as_str().unwrap_or_default());
                        }
                        _ => {}
                    }
                    return root;
                }
                child(parent, last)
            }
        };
        match change {
            Change::Set(value) => *target = value.clone(),
            Change::Text(unit, size) => *target = Value::String(unit.repeat(*size)),
            Change::Fill(size) => *target = Value::Array(vec![target[0].clone(); *size]),
            Change::Extra => {
                if let Some(record) = target.as_object_mut() {
                    record.insert("extraKey".into(), json!(1));
                }
            }
            Change::Delete => {}
        }
        root
    }

    /// Runs `check` over every recorded change of the samples of `name` and returns the cases that differ.
    pub fn verify(name: &str, check: impl Fn(&Value) -> bool) {
        let fixture = fixture();
        let mut failures = Vec::new();
        let mut cases = 0;
        for entry in fixture["entries"].as_array().expect("entries").iter().filter(|entry| entry["check"] == name) {
            let base = &fixture["samples"][name][entry["base"].as_u64().expect("base") as usize];
            let path = entry["path"].as_array().expect("path");
            let node = path.iter().fold(base, |value, key| match key {
                Value::Number(index) => &value[index.as_u64().unwrap_or(0) as usize],
                _ => &value[key.as_str().unwrap_or_default()],
            });
            let verdicts = entry["verdicts"].as_str().expect("verdicts").as_bytes();
            let changes = changes(node, path.is_empty());
            assert_eq!(changes.len(), verdicts.len(), "{name} {} {path:?}", entry["base"]);
            for (change, verdict) in changes.iter().zip(verdicts) {
                cases += 1;
                let expected = *verdict == b'1';
                if check(&apply(base, path, change)) != expected && failures.len() < 25 {
                    let shown = format!("{change:?}");
                    failures.push(format!("[{}] {path:?} {:.60}: want {expected}", entry["base"], shown));
                }
            }
        }
        assert!(cases > 100, "{name}: {cases} cases");
        assert!(failures.is_empty(), "{name}:\n{}", failures.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::super::contract;
    use super::recorded::verify;
    use super::*;

    #[test]
    fn the_island_presentation_check_is_the_contract_check() {
        verify("island-presentation", |value| island_presentation(Some(value)));
        verify("island-presentation", |value| contract::island_presentation(value).is_ok());
    }

    #[test]
    fn the_dock_presentation_check_is_the_contract_check() {
        verify("dock-presentation", |value| dock_presentation(Some(value)));
        verify("dock-presentation", |value| !value.is_null() && contract::dock_presentation(value).is_ok());
    }

    #[test]
    fn the_island_and_dock_action_checks_are_the_contract_checks() {
        verify("island-action", |value| contract::island_action(value).is_ok());
        verify("dock-action", |value| contract::dock_action(value).is_ok());
    }
}
