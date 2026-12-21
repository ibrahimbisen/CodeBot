//! The agent contract validators of `packages/contracts` that the agent store and the agent channels use, with the
//! same answers for every JSON value: `isAgentModel`, `isReasoningEffort`, `isAgentAccess`, `isAgentBackupModels`,
//! `isAgentSummary`, `isSidebarLayoutSnapshot`, `decodeAgentProfileDraft`, the avatar rules, the agent ids of
//! `validation.ts` and the parts of the provider descriptors that the store reads.
//!
//! Owner: AGENT-STORE (public: AGENT-PROV and the other channel modules use them). A validator takes
//! `Option<&Value>`: `None` is JavaScript's `undefined` (a missing field).
use codebot_runtime::js_text::{js_trim, utf16_len};
use codebot_runtime::turn_lifecycle::util::date_parse;
use serde_json::{Map, Value};
use std::collections::HashSet;

// ---------- INPUT_LIMITS (packages/contracts/src/input-limits.ts) ----------

pub const IDENTIFIER_LIMIT: usize = 128;
pub const AGENT_NAME_LIMIT: usize = 80;
pub const AGENT_TITLE_LIMIT: usize = 120;
pub const AGENT_DESCRIPTION_LIMIT: usize = 2_000;
pub const AGENT_ROUTINES_LIMIT: usize = 64;
pub const MESSAGE_TEXT_LIMIT: usize = 100_000;
pub const PATH_LIMIT: usize = 4_096;
pub const AGENTS_LIMIT: usize = 100;
pub const AVATAR_URL_LIMIT: usize = 2_048;
/// `AVATAR_IMAGE_LIMITS.storedBytes`.
pub const AVATAR_STORED_BYTES: usize = 512 * 1024;

// ---------- runtime-values.ts ----------

/// `isDynamicRecord`: a plain object (not an array, not null).
pub fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

pub fn string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

pub fn is_string(value: Option<&Value>) -> bool {
    string(value).is_some()
}

pub fn is_boolean(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Bool(_)))
}

pub fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// `Number.isInteger`.
pub fn is_integer(value: Option<&Value>) -> bool {
    number(value).is_some_and(|n| n.is_finite() && n.trunc() == n)
}

/// `isOneOf(values, value)` for string lists.
pub fn one_of(values: &[&str], value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| values.contains(&text))
}

// ---------- ipc-bounded-values.ts ----------

/// `isBoundedString(value, maximum)`: a string of at most `maximum` UTF-16 units.
pub fn is_bounded_string(value: Option<&Value>, maximum: usize) -> bool {
    string(value).is_some_and(|text| utf16_len(text) <= maximum)
}

/// `isIdentifier`: a non-empty string of at most 128 UTF-16 units.
pub fn is_identifier(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| !text.is_empty() && utf16_len(text) <= IDENTIFIER_LIMIT)
}

/// `integerInRange(value, minimum, maximum)`.
pub fn integer_in_range(value: Option<&Value>, minimum: f64, maximum: f64) -> bool {
    is_integer(value) && number(value).is_some_and(|n| n >= minimum && n <= maximum)
}

fn nonempty(value: Option<&Value>, maximum: usize) -> bool {
    is_bounded_string(value, maximum) && string(value).is_some_and(|text| !text.is_empty())
}

fn nonempty_key(key: &str, maximum: usize) -> bool {
    !key.is_empty() && utf16_len(key) <= maximum
}

// ---------- agent-providers.ts ----------

/// `AGENT_PROVIDERS`, in their order.
pub const AGENT_PROVIDERS: &[&str] = &[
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

/// The fields of `AgentProviderDescriptor` that the store reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderModels {
    pub id: &'static str,
    pub default_model: &'static str,
    /// `newAgentModelFamily?.model`.
    pub new_agent_model: Option<&'static str>,
    pub legacy_model_prefix: Option<&'static str>,
}

/// `AGENT_PROVIDER_DESCRIPTORS` (the order of `AGENT_PROVIDERS`).
pub const PROVIDER_MODELS: &[ProviderModels] = &[
    ProviderModels { id: "codex", default_model: "gpt-6-luna", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels {
        id: "claude",
        default_model: "claude-haiku-5-5",
        new_agent_model: Some("claude-opus-5-6"),
        legacy_model_prefix: Some("claude-"),
    },
    ProviderModels { id: "grok", default_model: "grok-4.7", new_agent_model: None, legacy_model_prefix: Some("grok-") },
    ProviderModels { id: "opencode", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "antigravity", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "cursor", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "cline", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "pi", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "muse", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "inception", default_model: "mercury-3", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "deepseek", default_model: "deepseek-v4-pro", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels {
        id: "openrouter",
        default_model: "anthropic/claude-sonnet-5.5",
        new_agent_model: None,
        legacy_model_prefix: None,
    },
    ProviderModels { id: "hermes", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "acp", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "kimi", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "devin", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "copilot", default_model: "", new_agent_model: None, legacy_model_prefix: None },
    ProviderModels { id: "mistral", default_model: "", new_agent_model: None, legacy_model_prefix: None },
];

/// `isAgentProvider`.
pub fn is_agent_provider(value: Option<&Value>) -> bool {
    one_of(AGENT_PROVIDERS, value)
}

/// `agentProviderDescriptor(provider)` (the model fields). None for a name that is not a provider.
pub fn provider_models(provider: &str) -> Option<&'static ProviderModels> {
    PROVIDER_MODELS.iter().find(|descriptor| descriptor.id == provider)
}

/// `defaultProviderModel(provider)`.
pub fn default_provider_model(provider: &str) -> &'static str {
    provider_models(provider).map_or("", |descriptor| descriptor.default_model)
}

/// `providerForLegacyModel(model)`: the first provider whose legacy prefix starts the model, else `codex`.
pub fn provider_for_legacy_model(model: &str) -> &'static str {
    PROVIDER_MODELS
        .iter()
        .find(|descriptor| descriptor.legacy_model_prefix.is_some_and(|prefix| model.starts_with(prefix)))
        .map_or("codex", |descriptor| descriptor.id)
}

// ---------- ipc-agent-identity.ts ----------

pub const AGENT_REASONING_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
pub const AVATAR_HUES: [u32; 10] = [0, 30, 55, 100, 150, 185, 215, 245, 280, 320];

/// `isAgentModel`: 1 to 160 characters, `^[A-Za-z0-9][A-Za-z0-9._:/[\],=-]*$`.
pub fn is_agent_model(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| {
        let bytes = text.as_bytes();
        !bytes.is_empty()
            && utf16_len(text) <= 160
            && bytes[0].is_ascii_alphanumeric()
            && bytes.iter().all(|c| c.is_ascii_alphanumeric() || b"._:/[],=-".contains(c))
    })
}

/// `isReasoningEffort`.
pub fn is_reasoning_effort(value: Option<&Value>) -> bool {
    one_of(AGENT_REASONING_EFFORTS, value)
}

/// `isAvatarSeed`: `^[a-z0-9:-]{1,128}$`.
pub fn is_avatar_seed(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| {
        !text.is_empty()
            && text.len() <= 128
            && text.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b':' || c == b'-')
    })
}

/// `isAvatarHue`: one of [`AVATAR_HUES`] (`===`, so `30.0` is `30`).
pub fn is_avatar_hue(value: Option<&Value>) -> bool {
    number(value).is_some_and(|n| AVATAR_HUES.iter().any(|hue| f64::from(*hue) == n))
}

/// `isAvatarColor`: `^#[0-9a-f]{6}$`.
pub fn is_avatar_color(value: Option<&Value>) -> bool {
    string(value).is_some_and(is_avatar_color_text)
}

fn is_avatar_color_text(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text[1..].bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

const NEUTRAL_SATURATION: f64 = 0.15;

/// `nearestAvatarHue(color)`: the avatar hue nearest to the color's hue; None for a gray (saturation below 0.15).
/// `color` must be an avatar color.
pub fn nearest_avatar_hue(color: &str) -> Option<u32> {
    if !is_avatar_color_text(color) {
        return None;
    }
    let channel = |from: usize| f64::from(u8::from_str_radix(&color[from..from + 2], 16).unwrap_or(0)) / 255.0;
    let (red, green, blue) = (channel(1), channel(3), channel(5));
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let saturation = if delta == 0.0 { 0.0 } else { delta / (1.0 - (2.0 * lightness - 1.0).abs()) };
    if saturation < NEUTRAL_SATURATION {
        return None;
    }
    let sector = if max == red {
        ((green - blue) / delta + 6.0) % 6.0
    } else if max == green {
        (blue - red) / delta + 2.0
    } else {
        (red - green) / delta + 4.0
    };
    let angle = sector * 60.0;
    let mut nearest = AVATAR_HUES[0];
    let mut nearest_distance = f64::INFINITY;
    for hue in AVATAR_HUES {
        let hue_f = f64::from(hue);
        let distance = (angle - hue_f).abs().min(360.0 - (angle - hue_f).abs());
        if distance < nearest_distance {
            nearest = hue;
            nearest_distance = distance;
        }
    }
    Some(nearest)
}

// ---------- ipc-agents.ts ----------

pub const AGENT_ACCESS_MODES: &[&str] = &["full", "workspace"];
pub const DEFAULT_AGENT_ACCESS: &str = "full";
pub const AGENT_BACKUP_MODEL_LIMIT: usize = 8;

/// `isAgentAccess`.
pub fn is_agent_access(value: Option<&Value>) -> bool {
    one_of(AGENT_ACCESS_MODES, value)
}

/// `isAgentModelChoice`.
pub fn is_agent_model_choice(value: Option<&Value>) -> bool {
    record(value).is_some_and(|choice| {
        is_agent_provider(choice.get("provider"))
            && is_agent_model(choice.get("model"))
            && (choice.get("providerAccountId").is_none() || is_provider_account_id(choice.get("providerAccountId")))
    })
}

/// `isAgentUsageLimitReturn`.
pub fn is_agent_usage_limit_return(value: Option<&Value>) -> bool {
    is_agent_model_choice(value)
        && record(value).is_some_and(|choice| {
            is_reasoning_effort(choice.get("reasoningEffort"))
                && (choice.get("cause").is_none() || is_string(choice.get("cause")))
                && (choice.get("fastMode").is_none() || is_boolean(choice.get("fastMode")))
                && (choice.get("ultrafast").is_none() || is_boolean(choice.get("ultrafast")))
        })
}

/// `isAgentPendingRuntime`.
pub fn is_agent_pending_runtime(value: Option<&Value>) -> bool {
    is_agent_model_choice(value) && record(value).is_some_and(|choice| is_reasoning_effort(choice.get("reasoningEffort")))
}

/// `isAgentBackupModels`.
pub fn is_agent_backup_models(value: Option<&Value>) -> bool {
    record(value).is_some_and(|models| {
        is_boolean(models.get("automatic"))
            && models.get("order").and_then(Value::as_array).is_some_and(|order| {
                order.len() <= AGENT_BACKUP_MODEL_LIMIT && order.iter().all(|choice| is_agent_model_choice(Some(choice)))
            })
    })
}

/// `isAgentMarketplaceSource`.
pub fn is_agent_marketplace_source(value: Option<&Value>) -> bool {
    record(value).is_some_and(|source| {
        is_identifier(source.get("listingId"))
            && is_identifier(source.get("versionId"))
            && is_integer(source.get("version"))
            && source.get("skillIds").and_then(Value::as_array).is_some_and(|ids| {
                ids.len() <= AGENTS_LIMIT && ids.iter().all(|id| is_identifier(Some(id)))
            })
            && source.get("routineIds").and_then(Value::as_array).is_some_and(|ids| {
                ids.len() <= AGENT_ROUTINES_LIMIT && ids.iter().all(|id| is_identifier(Some(id)))
            })
    })
}

fn optional(value: Option<&Value>, test: impl FnOnce(Option<&Value>) -> bool) -> bool {
    value.is_none() || test(value)
}

/// `isAgentSummary` (`hasAgentSummaryFields` with a known provider).
pub fn is_agent_summary(value: Option<&Value>) -> bool {
    let Some(agent) = record(value) else { return false };
    let field = |key: &str| agent.get(key);
    is_agent_provider(field("provider"))
        && is_identifier(field("id"))
        && is_bounded_string(field("name"), AGENT_NAME_LIMIT)
        && is_bounded_string(field("title"), AGENT_TITLE_LIMIT)
        && is_bounded_string(field("description"), AGENT_DESCRIPTION_LIMIT)
        && is_boolean(field("notifications"))
        && is_agent_model(field("model"))
        && is_reasoning_effort(field("reasoningEffort"))
        && optional(field("sessionSettingOverrides"), is_agent_session_setting_overrides)
        && optional(field("sessionSettingResets"), is_agent_session_setting_resets)
        && optional(field("access"), is_agent_access)
        && optional(field("additionalFolders"), is_agent_additional_folders)
        && optional(field("excludedFolders"), is_agent_additional_folders)
        && optional(field("computerUse"), is_boolean)
        && optional(field("memory"), is_boolean)
        && optional(field("allowAutomation"), is_boolean)
        && optional(field("allowNewChat"), is_boolean)
        && optional(field("quickAcknowledgement"), is_boolean)
        && optional(field("ownBrowserSession"), is_boolean)
        && optional(field("browserProfileId"), is_browser_profile_id)
        && optional(field("fastMode"), is_boolean)
        && optional(field("ultrafast"), is_boolean)
        && optional(field("busyMessageMode"), is_busy_message_mode)
        && optional(field("taskLimit"), is_agent_task_limit)
        && optional(field("providerAccountId"), is_provider_account_id)
        && optional(field("backupModels"), is_agent_backup_models)
        && optional(field("usageLimitReturn"), is_agent_usage_limit_return)
        && optional(field("pendingRuntime"), is_agent_pending_runtime)
        && optional(field("pinnedAccountId"), is_provider_account_id)
        && optional(field("hiddenAt"), is_hidden_at)
        && optional(field("projectId"), is_identifier)
        && (field("threadId") == Some(&Value::Null) || is_identifier(field("threadId")))
        && is_bounded_string(field("workspacePath"), PATH_LIMIT)
        && is_bounded_string(field("preview"), MESSAGE_TEXT_LIMIT)
        && (field("updatedAt") == Some(&Value::Null) || is_bounded_string(field("updatedAt"), 160))
        && is_avatar_seed(field("avatarSeed"))
        && (field("avatarHue") == Some(&Value::Null) || is_avatar_hue(field("avatarHue")))
        && (matches!(field("avatarColor"), None | Some(Value::Null)) || is_avatar_color(field("avatarColor")))
        && optional(field("chatColor"), is_avatar_color)
        && (field("avatarUrl") == Some(&Value::Null) || is_bounded_string(field("avatarUrl"), AVATAR_URL_LIMIT))
        && optional(field("marketplaceSource"), is_agent_marketplace_source)
}

// ---------- ipc-agent-folders.ts ----------

pub const AGENT_FOLDER_LIMIT: usize = 32;

/// `isAgentAdditionalFolders`: at most 32 non-empty paths of at most 4096 UTF-16 units.
pub fn is_agent_additional_folders(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(|folders| {
        folders.len() <= AGENT_FOLDER_LIMIT && folders.iter().all(|path| nonempty(Some(path), PATH_LIMIT))
    })
}

// ---------- ipc-agent-session-settings.ts ----------

/// `isAgentSessionSettingOverrides`.
pub fn is_agent_session_setting_overrides(value: Option<&Value>) -> bool {
    record(value).is_some_and(|overrides| {
        overrides.len() <= 32
            && overrides.iter().all(|(identity, values)| {
                nonempty_key(identity, 160)
                    && values.as_object().is_some_and(|values| {
                        values.len() <= 64
                            && values.iter().all(|(key, entry)| {
                                nonempty_key(key, 256) && (entry.is_boolean() || is_bounded_string(Some(entry), 4096))
                            })
                    })
            })
    })
}

/// `isAgentSessionSettingResets`.
pub fn is_agent_session_setting_resets(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|resets| resets.len() <= 32 && resets.iter().all(|identity| nonempty(Some(identity), 160)))
}

// ---------- the other agent fields ----------

/// `isBrowserProfileId`: `^[0-9a-f]{32}$`.
pub fn is_browser_profile_id(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| text.len() == 32 && text.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
}

pub const BUSY_MESSAGE_MODES: &[&str] = &["queue", "steer"];

/// `isBusyMessageMode`.
pub fn is_busy_message_mode(value: Option<&Value>) -> bool {
    one_of(BUSY_MESSAGE_MODES, value)
}

/// `AGENT_TASK_LIMIT_MAX`.
pub const AGENT_TASK_LIMIT_MAX: f64 = 4.0;

/// `isAgentTaskLimit`: an integer from 1 to 4.
pub fn is_agent_task_limit(value: Option<&Value>) -> bool {
    integer_in_range(value, 1.0, AGENT_TASK_LIMIT_MAX)
}

pub const DEFAULT_PROVIDER_ACCOUNT_ID: &str = "default";

/// `isProviderAccountId`: `^(?:default|a[0-9a-f]{16})$`.
pub fn is_provider_account_id(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| {
        text == DEFAULT_PROVIDER_ACCOUNT_ID
            || (text.len() == 17
                && text.starts_with('a')
                && text[1..].bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    })
}

/// `isHiddenAt`: a non-empty string of at most 64 UTF-16 units that `Date.parse` reads.
pub fn is_hidden_at(value: Option<&Value>) -> bool {
    string(value).is_some_and(|text| !text.is_empty() && utf16_len(text) <= 64 && date_parse(text).is_some())
}

// ---------- ipc-sidebar-layout.ts ----------

pub const SIDEBAR_PEOPLE_SECTION_ID: &str = "people";
pub const SIDEBAR_UNASSIGNED_SECTION_ID: &str = "unassigned";

/// `isCompleteSectionOrder(order, sectionIds)`.
pub fn is_complete_section_order(order: &[Value], section_ids: &HashSet<&str>) -> bool {
    let mut expected: HashSet<&str> = section_ids.clone();
    expected.insert(SIDEBAR_PEOPLE_SECTION_ID);
    expected.insert(SIDEBAR_UNASSIGNED_SECTION_ID);
    let mut seen = HashSet::new();
    order.len() == expected.len()
        && order.iter().all(|id| id.as_str().is_some_and(|id| expected.contains(id)))
        && order.iter().all(|id| seen.insert(id.to_string()))
}

/// `isSidebarLayoutSnapshot`.
pub fn is_sidebar_layout_snapshot(value: Option<&Value>) -> bool {
    let Some(layout) = record(value) else { return false };
    if !is_integer(layout.get("revision")) || number(layout.get("revision")).is_none_or(|n| n < 0.0) {
        return false;
    }
    let (Some(sections), Some(order), Some(assignments), Some(agent_order)) = (
        layout.get("sections").and_then(Value::as_array),
        layout.get("order").and_then(Value::as_array),
        layout.get("agentAssignments").and_then(Value::as_object),
        layout.get("agentOrder").and_then(Value::as_array),
    ) else {
        return false;
    };
    let mut section_ids = HashSet::new();
    for section in sections {
        let Some(section) = section.as_object() else { return false };
        let (Some(id), true) = (section.get("id").and_then(Value::as_str), is_string(section.get("name"))) else {
            return false;
        };
        if section.get("parentId").is_some() && !is_string(section.get("parentId")) {
            return false;
        }
        if !section_ids.insert(id) {
            return false;
        }
    }
    let mut seen = HashSet::new();
    is_complete_section_order(order, &section_ids)
        && assignments.values().all(Value::is_string)
        && agent_order.iter().all(Value::is_string)
        && agent_order.iter().all(|id| seen.insert(id.as_str().unwrap_or_default()))
}

// ---------- ipc-agent-profile.ts ----------

fn is_bounded_profile_draft(value: Option<&Value>) -> bool {
    record(value).is_some_and(|draft| {
        is_bounded_string(draft.get("name"), AGENT_NAME_LIMIT)
            && is_bounded_string(draft.get("title"), AGENT_TITLE_LIMIT)
            && is_bounded_string(draft.get("description"), AGENT_DESCRIPTION_LIMIT)
            && is_avatar_seed(draft.get("avatarSeed"))
            && (draft.get("avatarHue") == Some(&Value::Null) || is_avatar_hue(draft.get("avatarHue")))
            && (draft.get("sectionId") == Some(&Value::Null) || is_identifier(draft.get("sectionId")))
    })
}

/// `isAgentProfileDraft`: a bounded draft with a name and a description that are not blank.
pub fn is_agent_profile_draft(value: Option<&Value>) -> bool {
    is_bounded_profile_draft(value)
        && record(value).is_some_and(|draft| {
            !js_trim(string(draft.get("name")).unwrap_or_default()).is_empty()
                && !js_trim(string(draft.get("description")).unwrap_or_default()).is_empty()
        })
}

/// `AgentProfileDraft`.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentProfileDraft {
    pub name: String,
    pub title: String,
    pub description: String,
    pub avatar_seed: String,
    /// A number of [`AVATAR_HUES`] (kept as the JSON value), or null.
    pub avatar_hue: Value,
    pub section_id: Option<String>,
}

pub const INVALID_PROFILE_DRAFT: &str = "The generated profile is invalid. Try revising your prompt.";

/// `decodeAgentProfileDraft`: the draft with trimmed texts, or the error text.
pub fn decode_agent_profile_draft(value: Option<&Value>) -> Result<AgentProfileDraft, &'static str> {
    if !is_agent_profile_draft(value) {
        return Err(INVALID_PROFILE_DRAFT);
    }
    let draft = record(value).ok_or(INVALID_PROFILE_DRAFT)?;
    let text = |key: &str| js_trim(string(draft.get(key)).unwrap_or_default()).to_string();
    Ok(AgentProfileDraft {
        name: text("name"),
        title: text("title"),
        description: text("description"),
        avatar_seed: string(draft.get("avatarSeed")).unwrap_or_default().to_string(),
        avatar_hue: draft.get("avatarHue").cloned().unwrap_or(Value::Null),
        section_id: string(draft.get("sectionId")).map(str::to_string),
    })
}

pub const INVALID_SAVED_PROFILE: &str = "Invalid saved agent profile.";

/// `decodeSaveAgentProfileResult`: `{ agent, layout }` (the same values), or the error text.
pub fn decode_save_agent_profile_result(value: Option<&Value>) -> Result<Value, &'static str> {
    let Some(result) = record(value) else { return Err(INVALID_SAVED_PROFILE) };
    if !is_agent_summary(result.get("agent")) || !is_sidebar_layout_snapshot(result.get("layout")) {
        return Err(INVALID_SAVED_PROFILE);
    }
    let mut decoded = Map::new();
    decoded.insert("agent".into(), result.get("agent").cloned().unwrap_or(Value::Null));
    decoded.insert("layout".into(), result.get("layout").cloned().unwrap_or(Value::Null));
    Ok(Value::Object(decoded))
}

// ---------- validation.ts ----------

/// `isUuidV4` (either case).
pub fn is_uuid_v4(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => *byte == b'-',
        14 => *byte == b'4',
        19 => matches!(byte.to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b'),
        _ => byte.is_ascii_hexdigit(),
    })
}

/// `isGeneratedAgentId`: `agent-<uuid v4>` or `bot-<uuid v4>`.
pub fn is_generated_agent_id(agent_id: &str) -> bool {
    agent_id.strip_prefix("agent-").or_else(|| agent_id.strip_prefix("bot-")).is_some_and(is_uuid_v4)
}

/// `legacyAgentId`: `agent-<uuid>` is `bot-<uuid>`; any other id is itself.
pub fn legacy_agent_id(agent_id: &str) -> String {
    match agent_id.strip_prefix("agent-") {
        Some(rest) if is_generated_agent_id(agent_id) => format!("bot-{rest}"),
        _ => agent_id.to_string(),
    }
}

// ---------- avatar-images.ts ----------

pub const AVATAR_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

/// `isAvatarMimeType`.
pub fn is_avatar_mime_type(value: &str) -> bool {
    AVATAR_MIME_TYPES.contains(&value)
}

/// `isValidAvatarImage(mimeType, bytes)`: a known type, 1 byte to 512 KB, with the type's signature.
pub fn is_valid_avatar_image(mime_type: &str, bytes: &[u8]) -> bool {
    if !is_avatar_mime_type(mime_type) || bytes.is_empty() || bytes.len() > AVATAR_STORED_BYTES {
        return false;
    }
    let has = |expected: &[u8], offset: usize| bytes.get(offset..offset + expected.len()) == Some(expected);
    match mime_type {
        "image/png" => has(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], 0),
        "image/jpeg" => has(&[0xff, 0xd8, 0xff], 0),
        _ => has(&[0x52, 0x49, 0x46, 0x46], 0) && has(&[0x57, 0x45, 0x42, 0x50], 8),
    }
}

/// `avatarFileExtension(mimeType)`.
pub fn avatar_file_extension(mime_type: &str) -> &'static str {
    match mime_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "webp",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn contract(file: &str) -> String {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/contracts/src").join(file);
        std::fs::read_to_string(path).expect("read contract source")
    }

    /// The table of `agent-providers.ts`: the order, `defaultModel`, `newAgentModelFamily.model` and
    /// `legacyModelPrefix` of each provider.
    #[test]
    fn provider_models_match_the_typescript_table() {
        let source = contract("agent-providers.ts");
        let list_start = source.find("export const AGENT_PROVIDERS = [").expect("list");
        let list_end = list_start + source[list_start..].find("] as const").expect("list end");
        let listed: Vec<&str> = source[list_start..list_end].split('"').skip(1).step_by(2).collect();
        assert_eq!(listed, AGENT_PROVIDERS);
        let table = &source[source.find("const AGENT_PROVIDER_DESCRIPTOR_TABLE").expect("table")..];
        for descriptor in PROVIDER_MODELS {
            let start = table.find(&format!("    id: \"{}\",", descriptor.id)).expect("descriptor");
            let block = &table[start..];
            let block = &block[..block[1..].find("    id: \"").map_or(block.len(), |end| end + 1)];
            let quoted = |key: &str| -> Option<String> {
                let at = block.find(&format!("{key}: "))? + key.len() + 2;
                let rest = &block[at..];
                if rest.starts_with("null") {
                    return None;
                }
                rest.strip_prefix('"').and_then(|rest| rest.split('"').next()).map(str::to_string)
            };
            assert_eq!(quoted("defaultModel").as_deref(), Some(descriptor.default_model), "{}", descriptor.id);
            assert_eq!(quoted("legacyModelPrefix").as_deref(), descriptor.legacy_model_prefix, "{}", descriptor.id);
            let family = block.find("newAgentModelFamily: { model: \"").map(|at| {
                let rest = &block[at + "newAgentModelFamily: { model: \"".len()..];
                rest.split('"').next().unwrap_or_default().to_string()
            });
            assert_eq!(family.as_deref(), descriptor.new_agent_model, "{}", descriptor.id);
        }
        assert_eq!(provider_for_legacy_model("claude-3"), "claude");
        assert_eq!(provider_for_legacy_model("grok-2"), "grok");
        assert_eq!(provider_for_legacy_model("gpt-5"), "codex");
    }

    #[test]
    fn identity_rules() {
        assert!(is_agent_model(Some(&json!("gpt-5.1-codex[1m]"))));
        assert!(!is_agent_model(Some(&json!("-gpt"))));
        assert!(!is_agent_model(Some(&json!(""))));
        assert!(!is_agent_model(Some(&json!("x".repeat(161)))));
        assert!(is_avatar_hue(Some(&json!(30.0))));
        assert!(!is_avatar_hue(Some(&json!(31))));
        assert!(is_avatar_seed(Some(&json!("agent-1:x"))));
        assert!(!is_avatar_seed(Some(&json!("Agent"))));
        assert!(is_avatar_color(Some(&json!("#a0b1c2"))));
        assert!(!is_avatar_color(Some(&json!("#A0B1C2"))));
        assert_eq!(nearest_avatar_hue("#ff0000"), Some(0));
        assert_eq!(nearest_avatar_hue("#00ff00"), Some(100));
        assert_eq!(nearest_avatar_hue("#0000ff"), Some(245));
        assert_eq!(nearest_avatar_hue("#808080"), None);
        assert_eq!(nearest_avatar_hue("#ff00aa"), Some(320));
    }

    #[test]
    fn agent_ids() {
        let id = "agent-0f8fad5b-d9cb-469f-a165-70867728950e";
        assert!(is_generated_agent_id(id));
        assert_eq!(legacy_agent_id(id), "bot-0f8fad5b-d9cb-469f-a165-70867728950e");
        assert_eq!(legacy_agent_id("helper"), "helper");
        assert!(!is_uuid_v4("0f8fad5b-d9cb-569f-a165-70867728950e"));
        assert!(is_uuid_v4("0F8FAD5B-D9CB-469F-A165-70867728950E"));
    }

    #[test]
    fn fields() {
        assert!(is_provider_account_id(Some(&json!("a0123456789abcdef"))));
        assert!(!is_provider_account_id(Some(&json!("a0123456789ABCDEF"))));
        assert!(is_hidden_at(Some(&json!("2026-12-10T01:00:00.000Z"))));
        assert!(!is_hidden_at(Some(&json!("soon"))));
        assert!(is_agent_task_limit(Some(&json!(4))));
        assert!(!is_agent_task_limit(Some(&json!(4.5))));
        assert!(is_agent_backup_models(Some(&json!({ "automatic": true, "order": [{ "provider": "claude", "model": "x" }] }))));
        assert!(!is_agent_backup_models(Some(&json!({ "automatic": true, "order": [{ "provider": "nope", "model": "x" }] }))));
        assert!(is_valid_avatar_image("image/webp", b"RIFF\0\0\0\0WEBP"));
        assert!(!is_valid_avatar_image("image/gif", b"GIF89a"));
        let layout = json!({ "revision": 1, "sections": [{ "id": "s1", "name": "A" }], "order": ["people", "s1", "unassigned"], "agentAssignments": { "a": "s1" }, "agentOrder": ["a"] });
        assert!(is_sidebar_layout_snapshot(Some(&layout)));
        assert!(!is_sidebar_layout_snapshot(Some(&json!({ "revision": 1, "sections": [], "order": ["people"], "agentAssignments": {}, "agentOrder": [] }))));
    }
}
