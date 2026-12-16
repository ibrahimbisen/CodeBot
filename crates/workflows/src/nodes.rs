//! The workflow node field registry. Port of `packages/contracts/src/ipc-workflow-nodes.ts` with the value lists of
//! `ipc-workflows.ts`, `ipc-workflow-github.ts` (and discord, telegram, slack). Field order is the TS object order.
use serde_json::{Map, Value};

pub const NODE_KINDS: [&str; 12] =
    ["text", "prompt", "asset", "llm", "agent", "image", "trigger", "condition", "approval", "output", "note", "shape"];

const REASONING_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const TRIGGER_TYPES: &[&str] = &["manual", "schedule", "webhook", "message", "github", "discord", "telegram", "slack"];
const OUTPUT_TARGETS: &[&str] = &["notify", "channel", "file", "github", "discord", "telegram", "slack", "chat-channel"];
const GITHUB_EVENTS: &[&str] = &[
    "issue.opened", "issue.closed", "issue.labeled", "pr.opened", "pr.updated", "pr.reviewRequested",
    "pr.reviewSubmitted", "pr.checksFailed", "pr.merged", "comment", "mention", "assigned",
];
const GITHUB_FILTERS: &[&str] = &["notBot", "firstTime", "title", "branch"];
const GITHUB_ACTIONS: &[&str] = &[
    "comment", "label.add", "label.remove", "assign", "review.request", "review.approve", "review.changes", "close",
    "reopen", "issue.create",
];
const GITHUB_CLOSE_REASONS: &[&str] = &["completed", "notPlanned"];
const CHAT_EVENTS: &[&str] = &["mention"];
const CHAT_ACTIONS: &[&str] = &["reply", "post", "react"];
const DISCORD_EMOJI: &[&str] = &["✅", "👀", "🎉", "❌"];
const TELEGRAM_EMOJI: &[&str] = &["👍", "👀", "🎉", "👌"];
const SLACK_EMOJI: &[&str] = &["✅", "👀", "🎉", "❌"];
const MEDIA_KINDS: &[&str] = &["image", "video"];
const MEDIA_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16", "4:5", "5:4", "21:9", "3:4", "custom"];
const VIDEO_VOICES: &[&str] = &["ara", "eve", "leo", "rex"];
const CHAT_APPS: &[&str] = &["github", "discord", "telegram", "slack"];
const OUTPUT_ADMIN: &[&str] = &["file", "github", "discord", "telegram", "slack", "chat-channel"];
const FROM_TRIGGER: &str = "trigger";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdKind {
    Agent,
    Channel,
    Connection,
    Place,
    File,
    Account,
}

impl IdKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Channel => "channel",
            Self::Connection => "connection",
            Self::Place => "place",
            Self::File => "file",
            Self::Account => "account",
        }
    }
    /// `TRIGGER_LINKED`: ids that may say "use the one from the trigger".
    fn trigger_linked(self) -> bool {
        matches!(self, Self::Connection | Self::Place)
    }
}

#[derive(Debug, Clone, Default)]
pub struct FieldSpec {
    pub runtime: bool,
    pub template: bool,
    pub values: Option<Vec<&'static str>>,
    pub list: bool,
    pub admin: Option<&'static [&'static str]>,
    pub id: Option<IdKind>,
    pub step: bool,
}

/// `known(...)`: the union, first occurrence order.
fn known(lists: &[&[&'static str]]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for list in lists {
        for item in *list {
            if !out.contains(item) {
                out.push(item);
            }
        }
    }
    out
}

fn runtime() -> FieldSpec {
    FieldSpec { runtime: true, ..FieldSpec::default() }
}
fn template() -> FieldSpec {
    FieldSpec { runtime: true, template: true, ..FieldSpec::default() }
}
fn one_of(values: Vec<&'static str>) -> FieldSpec {
    FieldSpec { runtime: true, values: Some(values), ..FieldSpec::default() }
}
fn effort() -> FieldSpec {
    one_of(REASONING_EFFORTS.to_vec())
}
fn id(kind: IdKind) -> FieldSpec {
    FieldSpec { runtime: true, id: Some(kind), ..FieldSpec::default() }
}
fn step() -> FieldSpec {
    FieldSpec { runtime: true, step: true, ..FieldSpec::default() }
}

/// The fields of one node kind, in registry order. Unknown kinds have none.
pub fn registry(kind: &str) -> Vec<(&'static str, FieldSpec)> {
    match kind {
        "trigger" => vec![
            ("trigger", FieldSpec { admin: Some(CHAT_APPS), ..one_of(TRIGGER_TYPES.to_vec()) }),
            ("timezone", runtime()),
            ("repositories", runtime()),
            ("event", one_of(known(&[GITHUB_EVENTS, CHAT_EVENTS, CHAT_EVENTS, CHAT_EVENTS]))),
            ("filters", FieldSpec { list: true, ..one_of(GITHUB_FILTERS.to_vec()) }),
            ("labels", runtime()),
            ("titleText", runtime()),
            ("branch", runtime()),
            ("connectionId", id(IdKind::Connection)),
            ("placeId", id(IdKind::Place)),
            ("agentId", id(IdKind::Agent)),
            ("channelId", id(IdKind::Channel)),
            ("roles", runtime()),
            ("text", runtime()),
            ("answer", runtime()),
        ],
        "agent" => vec![("agentId", id(IdKind::Agent)), ("task", template()), ("answer", runtime())],
        "llm" => vec![
            ("provider", runtime()),
            ("model", runtime()),
            ("effort", effort()),
            ("prompt", template()),
            ("system", template()),
            ("answer", runtime()),
        ],
        "condition" => vec![
            ("rule", runtime()),
            ("provider", runtime()),
            ("model", runtime()),
            ("effort", effort()),
            ("check", runtime()),
        ],
        "approval" => vec![("question", template())],
        "output" => vec![
            ("target", FieldSpec { admin: Some(OUTPUT_ADMIN), ..one_of(OUTPUT_TARGETS.to_vec()) }),
            ("connectionId", id(IdKind::Connection)),
            ("placeId", id(IdKind::Place)),
            ("channelId", id(IdKind::Channel)),
            ("repository", runtime()),
            ("item", one_of(vec!["event", "input"])),
            ("action", one_of(known(&[GITHUB_ACTIONS, CHAT_ACTIONS, CHAT_ACTIONS, CHAT_ACTIONS]))),
            ("labels", template()),
            ("labelsFrom", one_of(vec!["agent", "list"])),
            ("person", template()),
            ("reason", one_of(GITHUB_CLOSE_REASONS.to_vec())),
            ("title", template()),
            ("path", runtime()),
            ("message", template()),
            ("emoji", one_of(known(&[DISCORD_EMOJI, TELEGRAM_EMOJI, SLACK_EMOJI]))),
        ],
        "prompt" | "text" | "note" | "shape" => vec![("text", runtime())],
        "asset" => vec![("fileId", id(IdKind::File))],
        "image" => vec![
            ("media", one_of(MEDIA_KINDS.to_vec())),
            ("model", runtime()),
            ("account", id(IdKind::Account)),
            ("prompt", runtime()),
            ("aspect", one_of(MEDIA_ASPECTS.to_vec())),
            ("width", runtime()),
            ("height", runtime()),
            ("background", one_of(vec!["solid", "transparent"])),
            ("duration", runtime()),
            ("resolution", runtime()),
            ("firstFrame", step()),
            ("lastFrame", step()),
            ("voice", one_of(VIDEO_VOICES.to_vec())),
            ("options", runtime()),
        ],
        _ => Vec::new(),
    }
}

fn names(kind: &str, has: impl Fn(&FieldSpec) -> bool) -> Vec<&'static str> {
    registry(kind).into_iter().filter(|(_, spec)| has(spec)).map(|(name, _)| name).collect()
}

/// `WORKFLOW_RUNTIME_FIELDS[kind]`.
pub fn runtime_fields(kind: &str) -> Vec<&'static str> {
    names(kind, |s| s.runtime)
}

/// `WORKFLOW_TEMPLATE_FIELDS[kind]`: empty when the kind has none (TS leaves the key out).
pub fn template_fields(kind: &str) -> Vec<&'static str> {
    names(kind, |s| s.template)
}

/// `workflowStepFields`.
pub fn step_fields(kind: &str) -> Vec<&'static str> {
    names(kind, |s| s.step)
}

/// `workflowIdFields`.
pub fn id_fields(kind: &str) -> Vec<(&'static str, IdKind)> {
    registry(kind).into_iter().filter_map(|(name, spec)| spec.id.map(|id| (name, id))).collect()
}

/// `workflowIdFollowsTrigger`.
pub fn id_follows_trigger(kind: IdKind, value: &Value) -> bool {
    value.as_str() == Some(FROM_TRIGGER) && kind.trigger_linked()
}

/// `workflowFieldsWithoutIds`: clears ids that point at things of this install, keeps "use the trigger's".
pub fn fields_without_ids(kind: &str, fields: &Map<String, Value>) -> Map<String, Value> {
    let mut kept = fields.clone();
    for (name, id) in id_fields(kind) {
        if let Some(value) = fields.get(name)
            && value.as_str().is_some_and(|s| !s.is_empty())
            && !id_follows_trigger(id, value)
        {
            kept.insert(name.to_owned(), Value::String(String::new()));
        }
    }
    kept
}

/// `workflowListField`: one item per non-empty trimmed line.
pub fn list_field(value: &Value) -> Vec<String> {
    let Some(text) = value.as_str() else { return Vec::new() };
    text.split('\n')
        .map(crate::graph::js_trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn known_value(spec: &FieldSpec, value: Option<&Value>) -> bool {
    let (Some(values), Some(Value::String(text))) = (&spec.values, value) else { return true };
    if text.is_empty() {
        return true;
    }
    if spec.list {
        return list_field(value.unwrap_or(&Value::Null)).iter().all(|item| values.contains(&item.as_str()));
    }
    values.contains(&text.as_str())
}

/// `workflowUnknownFields`: the fields whose value is not in the allowed list, with that list.
pub fn unknown_fields(kind: &str, fields: &Map<String, Value>) -> Vec<(&'static str, Vec<&'static str>)> {
    registry(kind)
        .into_iter()
        .filter(|(name, spec)| !known_value(spec, fields.get(*name)))
        .map(|(name, spec)| (name, spec.values.unwrap_or_default()))
        .collect()
}

/// `workflowNodeHasUnknownValue` on an untyped node.
pub fn node_has_unknown_value(node: &Value) -> bool {
    let Some(kind) = node.get("kind").and_then(Value::as_str) else { return false };
    if !NODE_KINDS.contains(&kind) {
        return false;
    }
    let empty = Map::new();
    let fields = node.get("fields").and_then(Value::as_object).unwrap_or(&empty);
    registry(kind).iter().any(|(name, spec)| !known_value(spec, fields.get(*name)))
}

/// `workflowNeedsAdmin`: the node posts to a chat app or channel, or has a value the app does not know.
pub fn needs_admin(kind: &str, fields: &Map<String, Value>) -> bool {
    registry(kind).iter().any(|(name, spec)| {
        let value = fields.get(*name);
        let Some(admin) = spec.admin else { return false };
        let Some(Value::String(text)) = value else { return false };
        admin.contains(&text.as_str()) || !known_value(spec, value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn unknown_values_and_admin() {
        let fields = map(json!({"trigger": "github", "event": "pr.opened", "filters": "notBot\ntitle"}));
        assert!(unknown_fields("trigger", &fields).is_empty());
        assert!(needs_admin("trigger", &fields));
        let bad = map(json!({"filters": "notBot\nnope", "event": "zzz"}));
        let names: Vec<_> = unknown_fields("trigger", &bad).iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["event", "filters"]);
        assert!(!needs_admin("trigger", &map(json!({"trigger": "manual"}))));
    }

    #[test]
    fn a_file_output_needs_admin() {
        assert!(needs_admin("output", &map(json!({"target": "file", "path": "~/.zshrc"}))));
        assert!(!needs_admin("output", &map(json!({"target": "notify"}))));
    }

    #[test]
    fn ids_are_cleared_except_trigger_links() {
        let fields = map(json!({"connectionId": "trigger", "placeId": "p1", "channelId": "trigger", "target": "github"}));
        let kept = fields_without_ids("output", &fields);
        assert_eq!(kept["connectionId"], "trigger");
        assert_eq!(kept["placeId"], "");
        assert_eq!(kept["channelId"], ""); // "channel" ids never follow the trigger
    }
}
