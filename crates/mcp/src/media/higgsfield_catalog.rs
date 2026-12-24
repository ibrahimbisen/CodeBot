//! What a Higgsfield model takes, from the service's own description of it (`higgsfield-catalog.ts`).
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const ASPECTS: [&str; 8] = ["1:1", "4:3", "16:9", "9:16", "4:5", "5:4", "21:9", "3:4"];
const INPUTS: [&str; 4] = ["frames", "references", "videos", "audios"];
const DURATIONS_MAX: usize = 64;
const OPTIONS_MAX: usize = 16;
const OPTION_VALUES_MAX: usize = 16;
const OPTION_TEXT_MAX: usize = 64;
const DEFAULT_CLIPS: usize = 3;
const DEFAULT_REFERENCES: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Mode {
    pub text: String,
    pub frames: Option<String>,
    pub references: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Background {
    pub remove_bg: bool,
    pub opaque: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Plan {
    pub reference_role: Option<String>,
    pub references: usize,
    pub start: bool,
    pub end: bool,
    pub total: Option<usize>,
    pub exclusive: bool,
    pub end_needs_start: bool,
    pub mode: Option<Mode>,
    /// The modes a person can choose, each with the inputs it takes.
    pub modes: Vec<(String, Vec<String>)>,
    pub videos: Option<(String, usize)>,
    pub audios: Option<(String, usize)>,
    /// The parameter's name and its values by the shown name.
    pub resolution: Option<(String, Vec<(String, String)>)>,
    pub background: Option<Background>,
    pub options: BTreeMap<String, BTreeMap<String, Value>>,
    pub defaults: BTreeMap<String, String>,
}

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn records(value: &Value) -> Vec<&Value> {
    value.as_array().into_iter().flatten().filter(|item| item.is_object()).collect()
}

pub(super) fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

pub(super) fn positive_integers(value: &Value) -> Vec<u64> {
    value.as_array().into_iter().flatten().filter_map(whole).collect()
}

fn whole(value: &Value) -> Option<u64> {
    value.as_f64().filter(|number| number.fract() == 0.0 && *number > 0.0).map(|number| number as u64)
}

pub(super) fn canvas_aspects(value: &Value) -> Vec<&'static str> {
    let listed = strings(value);
    ASPECTS.into_iter().filter(|aspect| listed.iter().any(|known| known == aspect)).collect()
}

pub(super) fn catalog_durations(mut all: Vec<u64>) -> Vec<u64> {
    all.sort_unstable();
    all.dedup();
    if all.len() <= DURATIONS_MAX {
        return all;
    }
    let step = (all.len() - 1) as f64 / (DURATIONS_MAX - 1) as f64;
    let kept: std::collections::HashSet<usize> = (0..DURATIONS_MAX).map(|place| (place as f64 * step).round() as usize).collect();
    all.into_iter().enumerate().filter(|(index, _)| kept.contains(index)).map(|(_, value)| value).collect()
}

/// The `{role}` to its text in `"Media roles: a — ... | b — ..."`.
fn role_texts(description: &str) -> Vec<(String, String)> {
    let description = description.get(..12).filter(|head| head.eq_ignore_ascii_case("media roles:")).map_or(description, |_| &description[12..]);
    description
        .split(" | ")
        .filter_map(|part| {
            let (role, text) = part.trim_start().split_once('—')?;
            let role = role.trim_end();
            (!role.is_empty() && role.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'))
                .then(|| (role.to_owned(), text.trim_start().to_owned()))
        })
        .collect()
}

fn pattern(source: &str) -> regex::Regex {
    regex::Regex::new(source).expect("a fixed pattern")
}

/// `max 3`, `at most 3`, `up to 3`.
fn text_limit(value: Option<&str>) -> Option<usize> {
    pattern(r"(?i)(?:max|at most|up to)\s+(\d+)").captures(value?)?.get(1)?.as_str().parse().ok()
}

/// A model that needs one of its inputs ("exactly one ...", but not only for edit or extend).
fn needs_input(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower.match_indices("exactly one").any(|(at, found)| {
        let rest = &lower[at + found.len()..];
        let sentence = rest.split(['.', '|']).next().unwrap_or_default();
        !pattern(r"\bfor (?:edit|extend)\b").is_match(sentence)
    })
}

fn range(min: u64, max: u64) -> Vec<u64> {
    if max >= min && max - min <= 120 { (min..=max).collect() } else { Vec::new() }
}

fn video_durations(item: &Value, duration: Option<&&Value>) -> Vec<u64> {
    if let Some(duration) = duration {
        let options = positive_integers(&duration["options"]);
        if !options.is_empty() {
            return options;
        }
        let span = pattern(r"\((\d+)\s*-\s*(\d+)\)").captures(text(&duration["description"]));
        let bound = |index: usize| span.as_ref().and_then(|span| span.get(index)?.as_str().parse::<u64>().ok());
        let min = whole(&duration["min"]).or_else(|| bound(1));
        let max = whole(&duration["max"]).or_else(|| bound(2)).or_else(|| whole(&duration["default"]));
        if let (Some(min), Some(max)) = (min, max) {
            return range(min, max);
        }
    }
    let listed = positive_integers(&item["durations"]);
    if !listed.is_empty() {
        return listed;
    }
    match (whole(&item["duration_range"]["min"]), whole(&item["duration_range"]["max"])) {
        (Some(min), Some(max)) => range(min, max),
        _ => Vec::new(),
    }
}

const RESERVED_OPTIONS: [&str; 22] = [
    "model", "prompt", "count", "use_unlim", "get_cost", "medias", "aspect_ratio", "duration", "resolution", "quality",
    "background", "remove_bg", "is_inpaint", "multi_shots", "multi_shot_mode", "batch_size", "seed", "extension_mode",
    "draft_job_id", "output_format", "prompt_language", "folder_id",
];

fn option_value(value: &str) -> bool {
    !value.is_empty() && value.chars().count() <= OPTION_TEXT_MAX
}

struct Choice {
    option: Value,
    sent: BTreeMap<String, Value>,
    default: String,
}

fn switch(name: &str, default: bool, off: Value, on: Value) -> Choice {
    let default = if default { "on" } else { "off" }.to_owned();
    Choice {
        option: json!({ "name": name, "kind": "switch", "values": ["off", "on"], "default": default }),
        sent: BTreeMap::from([("off".to_owned(), off), ("on".to_owned(), on)]),
        default,
    }
}

fn choice_of(name: &str, values: Vec<String>, default: String, sent: &[String]) -> Choice {
    Choice {
        option: json!({ "name": name, "kind": "choice", "values": values, "default": default }),
        sent: sent.iter().map(|value| (value.clone(), json!(value))).collect(),
        default,
    }
}

fn option_choice(parameter: &Value) -> Option<Choice> {
    let name = text(&parameter["name"]);
    let values = parameter["options"].as_array().cloned().unwrap_or_default();
    let flags = !values.is_empty() && values.iter().all(Value::is_boolean);
    if parameter["type"] == "boolean" || parameter["default"].is_boolean() || flags {
        return Some(switch(name, parameter["default"] == true, json!(false), json!(true)));
    }
    let mut listed: Vec<String> = Vec::new();
    for value in strings(&parameter["options"]) {
        if !listed.contains(&value) {
            listed.push(value);
        }
    }
    if listed.len() != values.len() {
        return None;
    }
    let options: Vec<String> = listed.into_iter().filter(|value| value != "custom" && value != "user").collect();
    if options.len() < 2 {
        return None;
    }
    let has = |value: &str| options.iter().any(|option| option == value);
    let fallback = text(&parameter["default"]);
    if options.len() == 2 && has("on") && has("off") {
        return Some(switch(name, fallback == "on", json!("off"), json!("on")));
    }
    let fits = |shown: usize| shown <= OPTION_VALUES_MAX && options.iter().all(|value| option_value(value));
    if name == "bitrate_mode" && has("high") {
        return fits(options.len()).then(|| choice_of(name, options.clone(), "high".into(), &options));
    }
    let chosen = if has(fallback) { fallback } else { "auto" }.to_owned();
    let shown: Vec<String> =
        if has(&chosen) { options.clone() } else { std::iter::once("auto".to_owned()).chain(options.iter().cloned()).collect() };
    fits(shown.len()).then(|| choice_of(name, shown, chosen, &options))
}

fn id_name(id: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for word in id.split(['_', '-']).filter(|word| !word.is_empty()) {
        let number = word.bytes().all(|byte| byte.is_ascii_digit());
        match words.last_mut() {
            Some(last) if number && last.ends_with(|c: char| c.is_ascii_digit()) => {
                last.push('.');
                last.push_str(word);
            }
            _ => {
                let mut chars = word.chars();
                words.push(chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default());
            }
        }
    }
    if words.is_empty() { id.to_owned() } else { words.join(" ") }
}

fn size_option(value: &str) -> bool {
    pattern(r"(?i)^\d+(?:\.\d+)?k$|^\d+p$").is_match(value)
}

fn resolution_choice(parameters: &[&Value]) -> Option<(String, Vec<(String, String)>)> {
    for name in ["resolution", "quality"] {
        let Some(parameter) = parameters.iter().find(|entry| entry["name"] == name) else { continue };
        let options: Vec<String> = strings(&parameter["options"]).into_iter().filter(|option| size_option(option)).collect();
        if options.is_empty() {
            continue;
        }
        let fallback = text(&parameter["default"]);
        let ordered: Vec<&String> = options.iter().filter(|option| *option == fallback).chain(options.iter().filter(|option| *option != fallback)).collect();
        let shown = |option: &str| option.strip_suffix('k').map_or_else(|| option.to_owned(), |head| format!("{head}K"));
        return Some((name.to_owned(), ordered.into_iter().map(|option| (shown(option), option.clone())).collect()));
    }
    None
}

fn mode_choice(parameter: Option<&&Value>) -> Option<Mode> {
    let options = strings(&parameter?["options"]);
    let has = |value: &str| options.iter().any(|option| option == value).then(|| value.to_owned());
    if has("text-to-video").is_some() {
        return Some(Mode { text: "text-to-video".into(), frames: has("image-to-video"), references: has("reference-to-video") });
    }
    has("t2v").map(|text| Mode { text, frames: has("omni_reference"), references: has("omni_reference") })
}

fn mode_inputs(value: &str, takes: &[&str]) -> Option<Vec<String>> {
    let name = value.to_lowercase();
    let wanted: &[&str] = if pattern(r"^(?:t2v|text[-_]?to[-_]?video)$").is_match(&name) {
        &[]
    } else if pattern(r"^(?:i2v|image[-_]?to[-_]?video)$|frame").is_match(&name) {
        &["frames"]
    } else if pattern(r"^(?:r2v|reference[-_]?to[-_]?video)$").is_match(&name) {
        &["references", "videos", "audios"]
    } else if pattern(r"omni|reference").is_match(&name) {
        &INPUTS
    } else {
        return None;
    };
    Some(wanted.iter().filter(|input| takes.contains(input)).map(|input| (*input).to_owned()).collect())
}

fn chosen_modes(parameter: Option<&&Value>, takes: &[&str]) -> Vec<(String, Vec<String>)> {
    let mut modes: Vec<(String, Vec<String>)> = Vec::new();
    for value in parameter.map(|parameter| strings(&parameter["options"])).unwrap_or_default() {
        if modes.iter().any(|(known, _)| *known == value) || !option_value(&value) || modes.len() >= OPTION_VALUES_MAX {
            continue;
        }
        if let Some(inputs) = mode_inputs(&value, takes) {
            modes.push((value, inputs));
        }
    }
    if modes.len() >= 2 { modes } else { Vec::new() }
}

/// `(references, total, videos, audios)` of the models whose description does not give them.
fn known_limits(id: &str) -> (Option<usize>, Option<usize>, Option<usize>, Option<usize>) {
    match id {
        "gpt_image_2_6" => (Some(16), None, None, None),
        "nano_banana_pro" => (Some(14), None, None, None),
        "seedream_v5_pro" | "flux_3_image" => (Some(10), None, None, None),
        "seedance_2_0" => (Some(9), Some(9), Some(3), Some(3)),
        "seedance_2_0_mini" => (None, None, Some(3), Some(3)),
        "kling4_0" => (Some(10), Some(10), None, None),
        _ => (None, None, None, None),
    }
}

/// `higgsfieldCatalogEntry`: the `WorkflowMediaCatalogModel` of one listed model and how to ask for it.
pub(super) fn catalog_entry(item: &Value) -> Option<(Value, Plan)> {
    let id = text(&item["id"]);
    let video = match item["output_type"].as_str() {
        Some("image") => false,
        Some("video") => true,
        _ => return None,
    };
    if id.is_empty() || id.len() > 117 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte)) {
        return None;
    }
    let aspects = canvas_aspects(&item["aspect_ratios"]);
    if aspects.is_empty() {
        return None;
    }
    let parameters = records(&item["parameters"]);
    let named = |name: &str| parameters.iter().find(|entry| entry["name"] == name);
    let mode = mode_choice(named("mode"));
    if parameters.iter().any(|entry| entry["required"] == "required" && !(entry["name"] == "mode" && mode.is_some())) {
        return None;
    }
    let medias = records(&item["medias"]);
    if medias.iter().any(|media| media["required"] == true) {
        return None;
    }
    let roles: Vec<String> = medias.iter().flat_map(|media| strings(&media["roles"])).collect();
    let has = |role: &str| roles.iter().any(|known| known == role);
    let texts: BTreeMap<String, String> = medias.iter().flat_map(|media| role_texts(text(&media["description"]))).collect();
    if !roles.is_empty() && !["start_image", "end_image", "image_references", "image"].iter().any(|role| has(role)) {
        return None;
    }
    if texts.values().any(|value| needs_input(value)) {
        return None;
    }
    let durations = if video { catalog_durations(video_durations(item, named("duration"))) } else { Vec::new() };
    if video && durations.is_empty() {
        return None;
    }
    let (known_references, known_total, known_videos, known_audios) = known_limits(id);
    let reference_role = ["image_references", "image"].into_iter().find(|role| has(role));
    let reference_text = reference_role.and_then(|role| texts.get(role));
    let listed_max = reference_role.and_then(|role| {
        medias.iter().filter(|media| strings(&media["roles"]).iter().any(|known| known == role)).find_map(|media| whole(&media["max"]))
    });
    let references = reference_role.map_or(0, |_| {
        known_references
            .or(listed_max.map(|max| max as usize))
            .or_else(|| text_limit(reference_text.map(String::as_str)))
            .unwrap_or(DEFAULT_REFERENCES)
    });
    let total = known_total.or_else(|| {
        let value = reference_text?;
        value.to_lowercase().contains("across").then(|| text_limit(Some(value))).flatten()
    });
    let clips = |candidates: [&str; 2], limit: Option<usize>| {
        let role = candidates.into_iter().find(|role| video && has(role))?;
        let max = limit.or_else(|| text_limit(texts.get(role).map(String::as_str))).unwrap_or(DEFAULT_CLIPS);
        Some((role.to_owned(), max))
    };
    let videos = clips(["video_references", "video"], known_videos);
    let audios = clips(["audio_references", "audio"], known_audios);
    let takes: Vec<&str> = [
        ("frames", has("start_image") || has("end_image")),
        ("references", reference_role.is_some()),
        ("videos", videos.is_some()),
        ("audios", audios.is_some()),
    ]
    .into_iter()
    .filter_map(|(input, taken)| taken.then_some(input))
    .collect();
    let modes = if mode.is_some() { chosen_modes(named("mode"), &takes) } else { Vec::new() };
    let start_text = texts.get("start_image").map(|value| value.to_lowercase()).unwrap_or_default();
    let end_text = texts.get("end_image").map(|value| value.to_lowercase()).unwrap_or_default();
    let resolution = resolution_choice(&parameters);
    let background = named("background");
    let background_options = background.map(|parameter| strings(&parameter["options"])).unwrap_or_default();
    let removes = parameters.iter().any(|entry| entry["name"] == "remove_bg");
    let transparent_option = background_options.iter().any(|option| option == "transparent");
    let transparent = !video && (transparent_option || removes);

    // The settings a person can choose, the mode first.
    let mut options: Vec<Value> = Vec::new();
    let mut sent: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
    let mut defaults = BTreeMap::new();
    if !modes.is_empty() {
        let values: Vec<&String> = modes.iter().map(|(value, _)| value).collect();
        let default = mode
            .as_ref()
            .filter(|mode| values.iter().any(|value| **value == mode.text))
            .map_or_else(|| values[0].clone(), |mode| mode.text.clone());
        options.push(json!({ "name": "mode", "kind": "choice", "values": values, "default": default }));
        sent.insert("mode".into(), values.iter().map(|value| ((*value).clone(), json!(value))).collect());
    }
    for parameter in parameters.iter().filter(|entry| entry["required"] != "required") {
        if options.len() >= OPTIONS_MAX {
            break;
        }
        let name = text(&parameter["name"]);
        if !pattern(r"(?i)^[a-z][a-z0-9_]{0,63}$").is_match(name)
            || RESERVED_OPTIONS.contains(&name)
            || (name == "mode" && mode.is_some())
            || resolution.as_ref().is_some_and(|(param, _)| param == name)
            || sent.contains_key(name)
        {
            continue;
        }
        let Some(choice) = option_choice(parameter) else { continue };
        options.push(choice.option);
        sent.insert(name.to_owned(), choice.sent);
        if name == "bitrate_mode" && choice.default == "high" {
            defaults.insert(name.to_owned(), choice.default);
        }
    }

    let no_references = mode.as_ref().is_some_and(|mode| mode.references.is_none());
    let exclusive = start_text.contains("cannot be combined with reference")
        || (mode.as_ref().is_some_and(|mode| mode.text == "text-to-video")
            && reference_text.is_some_and(|value| !value.to_lowercase().contains("image-to-video")));
    let framed = mode.as_ref().is_none_or(|mode| mode.frames.is_some());
    let plan = Plan {
        reference_role: reference_role
            .filter(|_| !mode.as_ref().is_some_and(|mode| mode.references.is_none() && mode.frames.is_none()))
            .map(str::to_owned),
        references: if no_references { 0 } else { references },
        start: has("start_image") && framed,
        end: has("end_image") && framed,
        total,
        exclusive,
        end_needs_start: end_text.contains("requires start_image"),
        mode,
        modes: modes.clone(),
        videos,
        audios,
        resolution: resolution.clone(),
        background: transparent.then(|| Background {
            remove_bg: !(background.is_some() && transparent_option),
            opaque: background_options.iter().any(|option| option == "opaque"),
        }),
        options: sent,
        defaults,
    };
    let name: String = text(&item["name"]).trim().chars().take(160).collect();
    let maker: String = text(&item["provider_name"]).trim().chars().take(120).collect();
    let resolutions: Vec<&String> = resolution.iter().flat_map(|(_, values)| values.iter().map(|(shown, _)| shown)).take(16).collect();
    let mut model = Map::new();
    let fields = json!({
        "id": format!("higgsfield-{id}"), "provider": "higgsfield", "providerModel": id,
        "name": if name.is_empty() { id_name(id) } else { name },
        "maker": if maker.is_empty() { "Higgsfield".to_owned() } else { maker },
        "kinds": [if video { "video" } else { "image" }],
        "aspects": aspects, "durations": durations, "resolutions": resolutions, "transparent": transparent,
    });
    model.extend(fields.as_object().cloned().unwrap_or_default());
    if !options.is_empty() {
        model.insert("options".into(), json!(options));
    }
    if video {
        let inputs: Vec<&str> = INPUTS.into_iter().filter(|input| takes.contains(input)).collect();
        model.insert("inputs".into(), json!(inputs));
        if takes.contains(&"frames") {
            model.insert("frameCount".into(), json!(if has("end_image") { 2 } else { 1 }));
        }
    }
    if !modes.is_empty() {
        let listed: Vec<Value> = modes.iter().map(|(value, inputs)| json!({ "value": value, "inputs": inputs })).collect();
        model.insert("modes".into(), json!(listed));
    }
    Some((Value::Object(model), plan))
}

/// The plan of a model of the built-in list, when the service's list could not be read.
pub(super) fn fixed_plan(model: &str, video: bool) -> Plan {
    let references = |count: usize| Plan { reference_role: Some("image_references".into()), references: count, ..Plan::default() };
    match model {
        "gpt_image_2_6" => Plan { background: Some(Background { remove_bg: false, opaque: true }), ..references(16) },
        "nano_banana_pro" => references(14),
        "seedream_v5_pro" => Plan { background: Some(Background { remove_bg: true, opaque: false }), ..references(10) },
        "flux_3_image" => references(10),
        "seedance_2_0" => Plan {
            start: true,
            end: true,
            total: Some(9),
            videos: Some(("video_references".into(), 3)),
            audios: Some(("audio_references".into(), 3)),
            ..references(9)
        },
        "kling4_0" => Plan {
            start: true,
            end: true,
            total: Some(10),
            mode: Some(Mode {
                text: "text-to-video".into(),
                frames: Some("image-to-video".into()),
                references: Some("reference-to-video".into()),
            }),
            ..references(10)
        },
        "wan2_7" => Plan { start: true, end: true, ..Plan::default() },
        _ => Plan { start: video, end: video, ..Plan::default() },
    }
}
