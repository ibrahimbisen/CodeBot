//! Port of `src/backend/agent/model-catalog.ts` and `provider-models.ts`: turns `model/list`
//! pages into the model options the app shows. The pure parts (decode, merge, sort, fallbacks)
//! are checked against `tests/fixtures/model-catalog.cases.json`, recorded from the TS catalog.
use std::collections::HashSet;
use std::future::Future;

use serde::{Deserialize, Serialize};
use serde_json::Value;

const MODEL_NAME_LIMIT: usize = 160;
const SERVICE_TIER_LIMIT: usize = 64;
const REASONING_EFFORTS: [&str; 8] = ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const RECOMMENDED_FREE: [&str; 3] = ["opencode/beam-free", "opencode/big-pickle", "opencode/glm-5.3-flash-free"];

/// Built-in provider ids in the order of `BUILT_IN_PROVIDER_DRIVERS`.
pub const PROVIDER_ORDER: [&str; 18] = [
    "pi", "inception", "deepseek", "openrouter", "muse", "codex", "claude", "grok", "opencode", "antigravity", "cursor",
    "cline", "kimi", "devin", "copilot", "mistral", "hermes", "acp",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub default_reasoning_effort: String,
    pub supported_reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_configurable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steers_turns: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_service_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ultrafast_service_tier: Option<String>,
}

/// One entry of a decoded `model/list` response (`decodeModelListResponse`).
#[derive(Debug, Clone, Default)]
pub struct ServerModel {
    pub model: Option<String>,
    pub display_name: Option<String>,
    pub default_reasoning_effort: Option<String>,
    pub supported_reasoning_efforts: Option<Vec<String>>,
    pub reasoning_effort_configurable: Option<bool>,
    pub hidden: Option<bool>,
    pub upgrade: Option<String>,
    pub service_tiers: Option<Vec<(String, Option<String>)>>,
    pub additional_speed_tiers: Option<Vec<String>>,
    pub steers_turns: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ModelListPage {
    pub next_cursor: Option<String>,
    pub steers_turns: bool,
    pub data: Vec<ServerModel>,
}

/// Port of `decodeModelListResponse`; `None` when `data` is not an array.
pub fn decode_model_list(value: &Value) -> Option<ModelListPage> {
    let data = value.get("data")?.as_array()?;
    let text = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
    let strings = |item: &Value, key: &str| -> Option<Vec<String>> {
        item.get(key)?.as_array().map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
    };
    Some(ModelListPage {
        next_cursor: text(value, "nextCursor").filter(|c| !c.is_empty()),
        steers_turns: value.get("steersTurns").and_then(Value::as_bool) == Some(true),
        data: data
            .iter()
            .filter(|item| item.is_object())
            .map(|item| ServerModel {
                model: text(item, "model"),
                display_name: text(item, "displayName"),
                default_reasoning_effort: text(item, "defaultReasoningEffort"),
                hidden: item.get("hidden").and_then(Value::as_bool),
                upgrade: text(item, "upgrade"),
                steers_turns: item.get("steersTurns").and_then(Value::as_bool) == Some(true),
                reasoning_effort_configurable: item.get("reasoningEffortConfigurable").and_then(Value::as_bool),
                service_tiers: item.get("serviceTiers").and_then(Value::as_array).map(|tiers| {
                    tiers
                        .iter()
                        .filter(|t| t.is_object())
                        .filter_map(|t| text(t, "id").map(|id| (id, text(t, "name"))))
                        .collect()
                }),
                additional_speed_tiers: strings(item, "additionalSpeedTiers"),
                supported_reasoning_efforts: item.get("supportedReasoningEfforts").and_then(Value::as_array).map(|list| {
                    list.iter()
                        .filter(|e| e.is_object())
                        .filter_map(|e| text(e, "reasoningEffort"))
                        .collect()
                }),
            })
            .collect(),
    })
}

/// Per-provider `catalog` options of the TS drivers (only the ones that change model listing).
#[derive(Debug, Clone, Copy, Default)]
pub struct CatalogSpec {
    pub paged: bool,
    pub slow_list: bool,
    pub own_order: bool,
    pub hidden_when_signed_out: bool,
    pub opencode_fallback: bool,
    pub steering: bool,
    pub claude_names: bool,
    pub service_tiers: bool,
}

pub fn catalog_spec(provider: &str) -> CatalogSpec {
    match provider {
        "codex" => CatalogSpec { paged: true, service_tiers: true, ..Default::default() },
        "claude" => CatalogSpec { claude_names: true, service_tiers: true, ..Default::default() },
        "opencode" => CatalogSpec {
            hidden_when_signed_out: true,
            steering: true,
            opencode_fallback: true,
            ..Default::default()
        },
        "acp" => CatalogSpec { slow_list: true, steering: true, ..Default::default() },
        "antigravity" => CatalogSpec { slow_list: true, own_order: true, ..Default::default() },
        _ => CatalogSpec::default(),
    }
}

pub fn provider_label(provider: &str) -> &'static str {
    match provider {
        "codex" => "ChatGPT",
        "claude" => "Claude",
        "grok" => "Grok",
        "opencode" => "OpenCode",
        "antigravity" => "Gemini",
        "cursor" => "Cursor",
        "cline" => "Cline",
        "kimi" => "Kimi",
        "devin" => "Devin",
        "copilot" => "GitHub Copilot",
        "mistral" => "Mistral",
        "pi" => "Pi",
        "muse" => "Muse",
        "inception" => "Inception",
        "deepseek" => "DeepSeek",
        "openrouter" => "OpenRouter",
        "hermes" => "Hermes",
        _ => "Custom agent",
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_utf16(text: &str, limit: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for ch in text.chars() {
        used += ch.len_utf16();
        if used > limit {
            break;
        }
        out.push(ch);
    }
    out
}

pub fn model_display_name(name: &str) -> String {
    truncate_utf16(name, MODEL_NAME_LIMIT)
}

/// `isAgentModel`: 1..=160 chars, `^[A-Za-z0-9][A-Za-z0-9._:/[\],=-]*$`.
pub fn is_agent_model(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else { return false };
    utf16_len(value) <= 160
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || "._:/[],=-".contains(c))
}

fn is_reasoning_effort(value: &str) -> bool {
    REASONING_EFFORTS.contains(&value)
}

fn is_free_opencode_model(id: &str, name: &str) -> bool {
    crate::acp_opencode::is_free_opencode_model(id, name)
}

fn opencode_rank(model: &ModelOption) -> usize {
    let recommended = RECOMMENDED_FREE.len();
    if is_free_opencode_model(&model.id, &model.name) {
        return RECOMMENDED_FREE.iter().position(|id| *id == model.id.to_lowercase()).unwrap_or(recommended);
    }
    let id = model.id.to_lowercase();
    if id.starts_with("opencode/") || id.starts_with("opencode-go/") { recommended + 1 } else { recommended + 2 }
}

/// `modelVersion`: first `\d+(\.\d+)*` not glued to other digits/dots or a trailing `b|k|m|t` unit.
fn model_version(name: &str) -> Option<Vec<u64>> {
    let bytes = name.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i < bytes.len() {
        let glued = i > 0 && (bytes[i - 1].is_ascii_digit() || bytes[i - 1] == b'.');
        if bytes[i].is_ascii_digit() && !glued {
            let mut end = i;
            loop {
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
                    end += 1;
                } else {
                    break;
                }
            }
            let next = bytes.get(end).copied();
            let unit = next.is_some_and(|b| matches!(b.to_ascii_lowercase(), b'b' | b'k' | b'm' | b't'))
                && !bytes.get(end + 1).copied().is_some_and(is_word);
            let bad = next.is_some_and(|b| b.is_ascii_digit() || b == b'.') || unit;
            if !bad {
                return Some(name[i..end].split('.').map(|p| p.parse().unwrap_or(u64::MAX)).collect());
            }
        }
        i += 1;
    }
    None
}

fn compare_versions(left: &ModelOption, right: &ModelOption) -> std::cmp::Ordering {
    let (a, b) = (model_version(&left.name), model_version(&right.name));
    let (Some(a), Some(b)) = (a, b) else {
        return i32::from(model_version(&left.name).is_none()).cmp(&i32::from(model_version(&right.name).is_none()));
    };
    for index in 0..a.len().max(b.len()) {
        let ord = b.get(index).copied().unwrap_or(0).cmp(&a.get(index).copied().unwrap_or(0));
        if ord.is_ne() {
            return ord;
        }
    }
    std::cmp::Ordering::Equal
}

/// `claudeModelName`.
pub fn claude_model_name(id: &str) -> Option<String> {
    let lower = id.trim().to_lowercase();
    let name_char = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let (base, variant) = match lower.strip_suffix(']').and_then(|s| s.rsplit_once('[')) {
        Some((base, variant)) => {
            if variant.is_empty() || !variant.chars().all(name_char) {
                return None;
            }
            (base, Some(variant))
        }
        None => (lower.as_str(), None),
    };
    if base.is_empty() || !base.chars().all(|c| name_char(c) || c == '-') {
        return None;
    }
    let mut parts = base.split('-');
    if parts.next() != Some("claude") {
        return None;
    }
    let family = parts.next()?;
    if family.is_empty() || !family.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let version: Vec<&str> = parts.filter(|p| !(p.len() == 8 && p.chars().all(|c| c.is_ascii_digit()))).collect();
    if version.is_empty() || version.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let mut family_chars = family.chars();
    let head = family_chars.next()?.to_ascii_uppercase();
    let name = format!("Claude {head}{} {}", family_chars.as_str(), version.join("."));
    Some(match variant {
        Some(v) => format!("{name} ({} context)", v.to_uppercase()),
        None => name,
    })
}

fn option(
    provider: &str,
    id: &str,
    name: &str,
    description: &str,
    default: &str,
    efforts: &[&str],
    configurable: bool,
) -> ModelOption {
    ModelOption {
        provider: provider.into(),
        id: id.into(),
        name: name.into(),
        description: description.into(),
        default_reasoning_effort: default.into(),
        supported_reasoning_efforts: efforts.iter().map(|e| (*e).to_owned()).collect(),
        reasoning_effort_configurable: if configurable { None } else { Some(false) },
        listing: None,
        steers_turns: None,
        fast_service_tier: None,
        ultrafast_service_tier: None,
    }
}

type FreeRow = (&'static str, &'static str, &'static str, &'static [&'static str], bool);
const OPENCODE_FREE: [FreeRow; 12] = [
    ("opencode/beam-free", "Beam Free", "medium", &["low", "medium", "high", "xhigh", "max"], true),
    ("opencode/big-pickle", "Big Pickle", "medium", &["medium"], false),
    ("opencode/glm-5.3-flash-free", "GLM-5.3-Flash Free", "low", &["low", "high", "max"], true),
    ("opencode/deepseek-v4.1-flash-free", "DeepSeek V4.1 Flash Free", "low", &["low", "high", "max"], true),
    ("opencode/flint-40b-free", "Flint 40B Free", "medium", &["low", "medium", "high", "xhigh", "max"], true),
    ("opencode/iceman-free", "Iceman Free", "medium", &["medium"], false),
    (
        "opencode/inkling-2-small-free",
        "Inkling 2 Small Free",
        "medium",
        &["none", "minimal", "low", "medium", "high", "max"],
        true,
    ),
    ("opencode/longcat-2.5-free", "LongCat 2.5 Free", "medium", &["medium"], false),
    ("opencode/mimo-v2.6-flash-free", "MiMo-V2.6-Flash Free", "medium", &["medium"], false),
    (
        "opencode/minimax-m3.1-flash-free",
        "MiniMax M3.1 Flash Free",
        "medium",
        &["low", "medium", "high", "xhigh", "max"],
        true,
    ),
    ("opencode/nemotron-3.5-lightning-free", "Nemotron 3.5 Lightning Free", "medium", &["medium"], false),
    (
        "opencode/nemotron-3.5-super-vl-free",
        "Nemotron 3.5 Super VL Free",
        "medium",
        &["none", "minimal", "low", "medium", "high", "xhigh"],
        true,
    ),
];

pub fn opencode_free_fallbacks() -> Vec<ModelOption> {
    OPENCODE_FREE.iter().map(|(id, name, d, e, c)| option("opencode", id, name, "Free OpenCode model.", d, e, *c)).collect()
}

/// `FALLBACK_MODELS`: the built-in list used before the CLIs answer.
pub fn fallback_models() -> Vec<ModelOption> {
    const ALL: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
    const ULTRA: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];
    vec![
        option("codex", "gpt-6-luna", "GPT-6 Luna", "Fast and efficient for everyday agent work.", "low", &ALL, true),
        option("codex", "gpt-5.6-luna", "GPT-5.6 Luna", "Older fast and efficient model.", "medium", &ALL, true),
        option("codex", "gpt-5.6-terra", "GPT-5.6 Terra", "Balanced speed and capability for involved tasks.", "medium", &ULTRA, true),
        option("codex", "gpt-5.6-sol", "GPT-5.6 Sol", "Most capable for complex, long-running work.", "medium", &ULTRA, true),
        option("claude", "claude-opus-5-5", "Claude Opus 5.5", "Most capable Claude model for complex work.", "high", &ULTRA, true),
        option("claude", "claude-haiku-5-5", "Claude Haiku 5.5", "", "medium", &["medium"], true),
        option("claude", "claude-fable-5", "Claude Fable 5", "Fast Claude model for everyday agent work.", "high", &ULTRA, true),
        option("claude", "claude-opus-5", "Claude Opus 5", "Most capable Claude model for complex work.", "high", &ULTRA, true),
        option("claude", "claude-sonnet-5", "Claude Sonnet 5", "Balanced Claude model for general agent work.", "high", &ULTRA, true),
    ]
}

/// The version of a Claude Opus id: `claude-opus-<major>[-<minor>][-<date>][[variant]]` gives
/// `(major, minor, plain)`, where `plain` is false for a `[variant]` id such as `[1m]`.
pub fn opus_version(id: &str) -> Option<(u32, u32, bool)> {
    let rest = id.strip_prefix("claude-opus-")?;
    let (base, plain) = match rest.split_once('[') {
        Some((base, _)) => (base, false),
        None => (rest, true),
    };
    let mut parts = base.split('-');
    let major_text = parts.next()?;
    if major_text.is_empty() || major_text.len() > 3 || !major_text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let major = major_text.parse().ok()?;
    // A short number is the minor version; a long one (a date such as `20250514`) is not.
    let minor = parts
        .next()
        .filter(|part| !part.is_empty() && part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|part| part.parse().ok())
        .unwrap_or(0);
    Some((major, minor, plain))
}

/// The index of the newest Claude Opus id (highest major, then minor; a plain id before its
/// `[variant]`; the first in the list on a tie), so a new Opus release leads by itself.
pub fn newest_opus_index<'a>(ids: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    let mut best: Option<(usize, (u32, u32, bool))> = None;
    for (index, id) in ids.into_iter().enumerate() {
        let Some(version) = opus_version(id) else { continue };
        if best.is_none_or(|(_, top)| version > top) {
            best = Some((index, version));
        }
    }
    best.map(|(index, _)| index)
}

/// `leadingModel`: only Claude has a "new agent" family: its newest Opus.
fn leading_index(provider: &str, models: &[ModelOption]) -> Option<usize> {
    if provider != "claude" {
        return None;
    }
    let own: Vec<usize> = models.iter().enumerate().filter(|(_, m)| m.provider == provider).map(|(i, _)| i).collect();
    newest_opus_index(own.iter().map(|&i| models[i].id.as_str())).map(|at| own[at])
}

fn service_tier_fields(server: &ServerModel) -> (Option<String>, Option<String>) {
    let named = |name: &str| {
        server
            .service_tiers
            .as_ref()
            .and_then(|tiers| tiers.iter().find(|(_, n)| n.as_ref().is_some_and(|n| n.trim().to_lowercase() == name)))
            .map(|(id, _)| id.clone())
    };
    let usable = |tier: &Option<String>| tier.as_ref().is_some_and(|t| utf16_len(t) <= SERVICE_TIER_LIMIT);
    let fast = named("fast").or_else(|| {
        server.additional_speed_tiers.as_ref().is_some_and(|t| t.iter().any(|s| s == "fast")).then(|| "fast".to_owned())
    });
    let ultrafast = named("ultrafast");
    if !usable(&fast) {
        return (None, None);
    }
    (fast, if usable(&ultrafast) { ultrafast } else { None })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReadResult {
    pub models: Vec<ModelOption>,
    pub listed: usize,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct ReadError {
    pub message: String,
    pub timeout: bool,
}

impl ReadError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), timeout: false }
    }
}

/// Merges decoded pages into model options (the body of `ModelCatalog.read` after paging).
pub fn build_models(provider: &str, spec: CatalogSpec, pages: &[ModelListPage]) -> ReadResult {
    let mut server: Vec<ServerModel> = Vec::new();
    for page in pages {
        for item in &page.data {
            let Some(id) = item.model.as_deref().map(str::trim).filter(|id| !id.is_empty()) else { continue };
            if !is_agent_model(id) {
                continue;
            }
            let mut merged = item.clone();
            merged.model = Some(id.to_owned());
            merged.steers_turns = merged.steers_turns || page.steers_turns;
            match server.iter().position(|s| s.model.as_deref() == Some(id)) {
                Some(at) => server[at] = merged,
                None => server.push(merged),
            }
        }
    }
    let fallbacks: Vec<ModelOption> = fallback_models().into_iter().chain(opencode_free_fallbacks()).collect();
    let older = |item: &ServerModel| -> bool {
        if item.hidden == Some(true) {
            return true;
        }
        let Some(upgrade) = item.upgrade.as_deref() else { return false };
        if Some(upgrade) == item.model.as_deref() {
            return false;
        }
        server.iter().find(|s| s.model.as_deref() == Some(upgrade)).is_some_and(|r| r.hidden != Some(true))
    };
    let mut models: Vec<ModelOption> = Vec::new();
    for item in &server {
        let Some(id) = item.model.clone() else { continue };
        let fallback = fallbacks.iter().find(|f| f.provider == provider && f.id == id);
        let efforts: Vec<String> = item
            .supported_reasoning_efforts
            .iter()
            .flatten()
            .filter(|e| is_reasoning_effort(e))
            .cloned()
            .collect();
        let preferred = if spec.claude_names { claude_model_name(&id) } else { None };
        let name = model_display_name(
            &preferred
                .filter(|n| !n.is_empty())
                .or_else(|| item.display_name.as_deref().map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned))
                .or_else(|| fallback.map(|f| f.name.clone()).filter(|n| !n.is_empty()))
                .unwrap_or_else(|| id.clone()),
        );
        let (fast, ultrafast) = if spec.service_tiers { service_tier_fields(item) } else { (None, None) };
        models.push(ModelOption {
            provider: provider.into(),
            description: fallback
                .map(|f| f.description.clone())
                .unwrap_or_else(|| format!("{} model discovered from the local CLI.", provider_label(provider))),
            default_reasoning_effort: item
                .default_reasoning_effort
                .clone()
                .filter(|e| is_reasoning_effort(e))
                .or_else(|| fallback.map(|f| f.default_reasoning_effort.clone()))
                .unwrap_or_else(|| "medium".into()),
            supported_reasoning_efforts: if efforts.is_empty() {
                fallback.map_or_else(|| vec!["medium".to_owned()], |f| f.supported_reasoning_efforts.clone())
            } else {
                efforts
            },
            reasoning_effort_configurable: (item.reasoning_effort_configurable == Some(false)).then_some(false),
            listing: older(item).then(|| "older".to_owned()),
            steers_turns: (spec.steering && item.steers_turns).then_some(true),
            fast_service_tier: fast,
            ultrafast_service_tier: ultrafast,
            id,
            name,
        });
    }
    let sorted = if spec.own_order {
        models
    } else {
        let rank = |m: &ModelOption| if provider == "opencode" { opencode_rank(m) } else { 0 };
        let mut sorted = models;
        sorted.sort_by(|l, r| rank(l).cmp(&rank(r)).then_with(|| compare_versions(l, r)));
        sorted
    };
    let ordered = match leading_index(provider, &sorted) {
        Some(at) => {
            let mut rest = sorted;
            let mut lead = rest.remove(at);
            // A new agent starts on the newest Opus at High effort.
            if lead.supported_reasoning_efforts.iter().any(|e| e == "high") {
                lead.default_reasoning_effort = "high".into();
            }
            std::iter::once(lead).chain(rest).collect()
        }
        None => sorted,
    };
    ReadResult { models: ordered, listed: server.len() }
}

/// `ModelCatalog.read`: pages `model/list` through `fetch(params)` and builds the options.
pub async fn read_models<F, Fut>(provider: &str, mut fetch: F) -> Result<ReadResult, ReadError>
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = Result<Value, ReadError>>,
{
    let spec = catalog_spec(provider);
    let mut pages = Vec::new();
    let mut cursors: HashSet<String> = HashSet::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut params = serde_json::json!({ "limit": 100, "includeHidden": true });
        if let Some(c) = &cursor {
            params["cursor"] = Value::String(c.clone());
        }
        let raw = fetch(params).await?;
        let page = decode_model_list(&raw).ok_or_else(|| ReadError::new("Model list response has no data array."))?;
        let next = if spec.paged { page.next_cursor.clone() } else { None };
        pages.push(page);
        match next {
            Some(c) if cursors.contains(&c) => {
                return Err(ReadError::new("Model discovery repeated a pagination cursor."));
            }
            Some(c) => {
                cursors.insert(c.clone());
                cursor = Some(c);
            }
            None => break,
        }
    }
    Ok(build_models(provider, spec, &pages))
}

#[derive(Debug, Clone, PartialEq)]
pub struct RefreshOutcome {
    pub models: Vec<ModelOption>,
    pub fresh: bool,
    pub timed_out: bool,
    pub failed: bool,
}

/// The per-provider decision of `ModelCatalog.refresh`: `read` is `None` when there is no client.
pub fn refresh_outcome(
    provider: &str,
    previous: Vec<ModelOption>,
    signed_out: bool,
    read: Option<Result<ReadResult, ReadError>>,
) -> RefreshOutcome {
    let spec = catalog_spec(provider);
    let done = |models, fresh, timed_out, failed| RefreshOutcome { models, fresh, timed_out, failed };
    let Some(read) = read else {
        if spec.hidden_when_signed_out && signed_out {
            return done(vec![], false, false, false);
        }
        return done(previous, false, false, false);
    };
    let fallback = |previous: Vec<ModelOption>| {
        if spec.opencode_fallback && previous.is_empty() { opencode_free_fallbacks() } else { previous }
    };
    match read {
        Ok(result) if spec.opencode_fallback && result.listed == 0 => done(fallback(previous), false, false, false),
        Ok(result) => done(result.models, true, false, false),
        Err(error) => {
            let timed_out = error.timeout && !spec.slow_list;
            done(fallback(previous), false, timed_out, !error.timeout)
        }
    }
}
