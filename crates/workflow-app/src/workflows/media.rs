//! The media step's model and specs (`workflowMediaKind`, `workflowMediaModel`, `workflowMediaSpecs`,
//! `workflowCatalogSource`, `workflowCatalogMediaModel` of packages/contracts/src/ipc-workflows.ts, and
//! `usedMediaSettings` of src/backend/workflows/workflow-walk.ts). Models are `WorkflowMediaModel` JSON values.
use serde_json::{Map, Value, json};

/// `WORKFLOW_MEDIA_CATALOG_V1_ASPECTS` (the image aspects).
const IMAGE_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16", "4:5", "5:4"];
/// `WORKFLOW_VIDEO_ASPECTS`.
const VIDEO_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16"];
/// `WORKFLOW_VIDEO_DURATIONS`.
const VIDEO_DURATIONS: &[f64] = &[6.0, 10.0];
/// `WORKFLOW_VIDEO_RESOLUTIONS`.
const VIDEO_RESOLUTIONS: &[&str] = &["480p", "720p"];
/// `WORKFLOW_MEDIA_CUSTOM_ASPECT`.
const CUSTOM_ASPECT: &str = "custom";
/// `WORKFLOW_CREDIT_MODEL_PREFIX`.
const CREDIT_MODEL_PREFIX: &str = "codebot-";

/// `workflowMediaKind(fields)`.
pub fn media_kind(fields: &Map<String, Value>) -> &'static str {
    if fields.get("media").and_then(Value::as_str) == Some("video") { "video" } else { "image" }
}

/// `workflowCatalogSource(id)`.
pub fn catalog_source(id: &str) -> Option<&'static str> {
    if id.starts_with(CREDIT_MODEL_PREFIX) {
        Some("codebot")
    } else if id.starts_with("sunra-") {
        Some("sunra")
    } else if id.starts_with("higgsfield-") {
        Some("higgsfield")
    } else {
        None
    }
}

/// `paysWithCredits(provider)`.
pub fn pays_with_credits(provider: &str) -> bool {
    provider == "sunra" || provider == "higgsfield"
}

fn sunra(id: &str, name: &str, maker: &str, kind: &str, specs: Value) -> Value {
    let mut model = json!({
        "id": format!("sunra-{id}"), "provider": "sunra", "providerModel": id, "name": name, "maker": maker,
        "subscription": "Sunra", "credits": true, "kinds": [kind], "voices": false,
    });
    extend(&mut model, specs);
    model
}

fn higgsfield(id: &str, name: &str, maker: &str, kind: &str, specs: Value) -> Value {
    let mut model = json!({
        "id": format!("higgsfield-{id}"), "provider": "higgsfield", "providerModel": id, "name": name, "maker": maker,
        "subscription": "Higgsfield", "credits": true, "kinds": [kind], "voices": false,
    });
    extend(&mut model, specs);
    model
}

fn extend(model: &mut Value, specs: Value) {
    if let (Some(model), Value::Object(specs)) = (model.as_object_mut(), specs) {
        model.extend(specs);
    }
}

/// `WORKFLOW_MEDIA_MODELS`.
pub fn fixed_models() -> Vec<Value> {
    let sunra_image = json!(["1K", "2K", "4K"]);
    let sunra_video = json!(["720p", "1080p"]);
    let higgs_image = json!(["1K", "2K", "4K"]);
    let higgs_video = json!(["720p", "1080p"]);
    let higgs_durations = json!([5, 10, 15]);
    vec![
        json!({
            "id": "gpt-image", "provider": "codex", "name": "GPT Image", "maker": "OpenAI", "subscription": "ChatGPT",
            "kinds": ["image"], "voices": false, "transparent": true,
        }),
        json!({
            "id": "grok-imagine", "provider": "grok", "name": "Grok Imagine", "maker": "xAI", "subscription": "Grok",
            "kinds": ["image", "video"], "voices": true, "transparent": true,
        }),
        sunra("nano-banana-pro", "Nano Banana Pro", "Google", "image", json!({ "resolutions": sunra_image })),
        sunra("gpt-image-2", "GPT Image 2", "OpenAI", "image", json!({ "resolutions": sunra_image })),
        sunra("seedream-5-pro", "Seedream 5.0 Pro", "ByteDance", "image", json!({ "resolutions": ["2K", "1K"] })),
        sunra("flux-3-image", "FLUX 3", "Black Forest Labs", "image", json!({ "resolutions": sunra_image })),
        sunra(
            "seedance-2.0",
            "Seedance 2.0",
            "ByteDance",
            "video",
            json!({ "durations": [5, 10, 15], "resolutions": sunra_video }),
        ),
        sunra(
            "kling-v4",
            "Kling 4.0",
            "Kuaishou",
            "video",
            json!({ "aspects": ["1:1", "16:9", "9:16"], "durations": [5, 10, 15], "resolutions": sunra_video }),
        ),
        sunra(
            "veo-3.1",
            "Veo 3.1",
            "Google",
            "video",
            json!({ "aspects": ["16:9", "9:16"], "durations": [4, 6, 8], "resolutions": sunra_video }),
        ),
        higgsfield(
            "gpt_image_2_6",
            "GPT Image 2.6",
            "OpenAI",
            "image",
            json!({ "resolutions": higgs_image, "transparent": true }),
        ),
        higgsfield("nano_banana_pro", "Nano Banana Pro", "Google", "image", json!({ "resolutions": higgs_image })),
        higgsfield(
            "seedream_v5_pro",
            "Seedream 5.0 Pro",
            "ByteDance",
            "image",
            json!({ "resolutions": ["2K", "1K"], "transparent": true }),
        ),
        higgsfield("flux_3_image", "FLUX 3", "Black Forest Labs", "image", json!({ "resolutions": higgs_image })),
        higgsfield(
            "seedance_2_0",
            "Seedance 2.0",
            "ByteDance",
            "video",
            json!({ "durations": higgs_durations, "resolutions": higgs_video }),
        ),
        higgsfield(
            "kling4_0",
            "Kling 4.0",
            "Kuaishou",
            "video",
            json!({ "aspects": ["1:1", "16:9", "9:16"], "durations": higgs_durations, "resolutions": higgs_video }),
        ),
        higgsfield(
            "wan2_7",
            "Wan 2.7",
            "Alibaba",
            "video",
            json!({ "durations": higgs_durations, "resolutions": higgs_video }),
        ),
    ]
}

/// `WORKFLOW_CATALOG_SOURCE_NAMES`.
fn source_name(provider: &str) -> &'static str {
    match provider {
        "sunra" => "Sunra",
        "higgsfield" => "Higgsfield",
        _ => "CodeBot",
    }
}

fn non_empty_list(value: &Value) -> bool {
    value.as_array().is_some_and(|items| !items.is_empty())
}

/// `workflowCatalogMediaModel(entry)`: a model of a service catalog as a media model, or none when it has no kind,
/// no aspect, or (a video) no duration.
pub fn catalog_media_model(entry: &Value) -> Option<Value> {
    let kind = entry["kinds"].as_array()?.first()?.as_str()?.to_owned();
    if !non_empty_list(&entry["aspects"]) {
        return None;
    }
    let video = kind == "video";
    if video && !non_empty_list(&entry["durations"]) {
        return None;
    }
    let mut model = json!({
        "id": entry["id"],
        "provider": entry["provider"],
        "providerModel": entry["providerModel"],
        "name": entry["name"],
        "maker": entry["maker"],
        "subscription": source_name(entry["provider"].as_str().unwrap_or_default()),
        "credits": true,
        "kinds": [kind],
        "voices": false,
        "aspects": entry["aspects"],
    });
    let out = model.as_object_mut()?;
    if video {
        out.insert("durations".into(), entry["durations"].clone());
        let default = &entry["defaultDuration"];
        if !default.is_null()
            && entry.get("defaultDuration").is_some()
            && entry["durations"].as_array().is_some_and(|durations| durations.contains(default))
        {
            out.insert("defaultDuration".into(), default.clone());
        }
    }
    out.insert("resolutions".into(), entry["resolutions"].clone());
    out.insert("transparent".into(), json!(kind == "image" && entry["transparent"] == Value::Bool(true)));
    if non_empty_list(&entry["options"]) {
        out.insert("options".into(), entry["options"].clone());
    }
    if video && entry.get("inputs").is_some_and(|inputs| !inputs.is_null()) {
        out.insert("inputs".into(), entry["inputs"].clone());
    }
    if video && entry.get("frameCount").is_some_and(|count| !count.is_null()) {
        out.insert("frameCount".into(), entry["frameCount"].clone());
    }
    if video && non_empty_list(&entry["modes"]) {
        out.insert("modes".into(), entry["modes"].clone());
    }
    Some(model)
}

/// `workflowFixedCatalogModel(model, provider)`: a built-in model as an entry of a service's catalog.
fn fixed_catalog_model(model: &Value, provider: &str) -> Value {
    let kind = model["kinds"][0].as_str().unwrap_or("image");
    let video = kind == "video";
    let or = |key: &str, otherwise: Value| if model[key].is_null() { otherwise } else { model[key].clone() };
    let aspects = if video { VIDEO_ASPECTS } else { IMAGE_ASPECTS };
    json!({
        "id": model["id"], "provider": provider, "providerModel": model["providerModel"], "name": model["name"],
        "maker": model["maker"], "kinds": [kind], "aspects": or("aspects", json!(aspects)),
        "durations": if video { or("durations", json!([6, 10])) } else { json!([]) },
        "resolutions": or("resolutions", if video { json!(VIDEO_RESOLUTIONS) } else { json!([]) }),
        "transparent": !video && model["transparent"] == true,
    })
}

/// The media service's answer as a `WorkflowMediaCatalog`: a signed-in service whose list could not be read (named in
/// `fallback`) shows the built-in models.
pub fn with_fixed_models(answer: Value) -> Value {
    let mut models = answer["models"].as_array().cloned().unwrap_or_default();
    for provider in answer["fallback"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let fixed = fixed_models();
        models.extend(fixed.iter().filter(|model| model["provider"] == provider).map(|model| fixed_catalog_model(model, provider)));
    }
    json!({ "models": models })
}

/// What a price of a `WorkflowMediaPriceRequest` is asked for: the model of the catalog and the specs the step would
/// run with. None when the catalog does not have the model.
pub fn price_request(request: &Value, catalog: &Value) -> Option<Value> {
    let model = catalog["models"]
        .as_array()?
        .iter()
        .filter_map(catalog_media_model)
        .find(|model| model["id"] == request["model"] && model["kinds"][0] == request["kind"])?;
    let mut fields = Map::new();
    for (field, key) in [("media", "kind"), ("aspect", "aspect"), ("duration", "duration"), ("resolution", "resolution")] {
        if !request[key].is_null() {
            fields.insert(field.into(), request[key].clone());
        }
    }
    let background = if request["transparent"] == true { "transparent" } else { "solid" };
    fields.insert("background".into(), json!(background));
    let chosen: Map<String, Value> = request["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| Some((option["name"].as_str()?.to_owned(), option["value"].clone())))
        .collect();
    if !chosen.is_empty() {
        fields.insert("options".into(), json!(Value::Object(chosen).to_string()));
    }
    let specs = media_specs(&fields, request["kind"].as_str()?, Some(&model));
    let provider_model = if model["providerModel"].is_null() { &model["id"] } else { &model["providerModel"] };
    Some(json!({ "model": model["id"], "providerModel": provider_model, "kind": request["kind"], "specs": specs.to_value() }))
}

/// `workflowMediaModel(fields, catalog)`: the chosen model of the live catalog, else of the fixed list, when it makes
/// this kind.
pub fn media_model(fields: &Map<String, Value>, catalog: &[Value]) -> Option<Value> {
    let kind = media_kind(fields);
    let id = fields.get("model").and_then(Value::as_str).filter(|id| !id.is_empty());
    let fits = |model: &&Value| {
        id.is_none_or(|id| model["id"] == id)
            && model["kinds"].as_array().is_some_and(|kinds| kinds.iter().any(|candidate| candidate == kind))
    };
    let live = if id.is_none() { None } else { catalog.iter().find(fits).cloned() };
    live.or_else(|| fixed_models().iter().find(fits).cloned())
}

/// `WorkflowMediaSpecs`.
#[derive(Debug, Clone, PartialEq)]
pub struct Specs {
    pub aspect: String,
    pub duration: f64,
    pub resolution: Option<String>,
    pub transparent: bool,
    pub size: Option<(f64, f64)>,
    pub options: Vec<Value>,
}

impl Specs {
    pub fn to_value(&self) -> Value {
        json!({
            "aspect": self.aspect,
            "duration": codebot_workflows::answers::js_number_value(self.duration),
            "resolution": self.resolution,
            "transparent": self.transparent,
            "size": self.size.map(|(width, height)| json!({
                "width": codebot_workflows::answers::js_number_value(width),
                "height": codebot_workflows::answers::js_number_value(height),
            })),
            "options": self.options,
        })
    }

    /// The specs as `mediaStepPrompt` reads them.
    pub fn prompt_specs(&self) -> codebot_workflows::graph::MediaSpecs {
        codebot_workflows::graph::MediaSpecs {
            aspect: self.aspect.clone(),
            duration: self.duration,
            resolution: self.resolution.clone(),
            transparent: self.transparent,
        }
    }
}

fn strings(value: &Value) -> Option<Vec<String>> {
    value.as_array().map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}

/// `isWorkflowMediaSide`.
fn is_side(value: Option<&Value>) -> Option<f64> {
    let side = value?.as_f64()?;
    (side.fract() == 0.0 && (64.0..=4096.0).contains(&side)).then_some(side)
}

/// `workflowMediaSize(fields, kind)`.
fn media_size(fields: &Map<String, Value>, kind: &str) -> Option<(f64, f64)> {
    if kind != "image" || fields.get("aspect").and_then(Value::as_str) != Some(CUSTOM_ASPECT) {
        return None;
    }
    Some((is_side(fields.get("width"))?, is_side(fields.get("height"))?))
}

/// `nearestAspect(aspects, size)`.
fn nearest_aspect(aspects: &[String], (width, height): (f64, f64)) -> String {
    let wanted = (width / height).ln();
    let distance = |aspect: &str| {
        let mut parts = aspect.split(':').map(|part| part.parse::<f64>().unwrap_or(f64::NAN));
        let width = parts.next().unwrap_or(1.0);
        let height = parts.next().unwrap_or(1.0);
        ((width / height).ln() - wanted).abs()
    };
    let first = aspects.first().cloned().unwrap_or_else(|| "1:1".to_owned());
    aspects.iter().fold(first, |best, aspect| if distance(aspect) < distance(&best) { aspect.clone() } else { best })
}

/// `resolutionPixels(resolution)`: `/^(\d+)K$/i`.
fn resolution_pixels(resolution: &str) -> Option<f64> {
    let digits = resolution.strip_suffix('K').or_else(|| resolution.strip_suffix('k'))?;
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then(|| digits.parse::<f64>().ok()).flatten().map(|n| n * 1024.0)
}

/// `resolutionForSize(resolutions, size)`.
fn resolution_for_size(resolutions: &[String], (width, height): (f64, f64)) -> Option<String> {
    let long = width.max(height);
    let mut sized: Vec<(&String, f64)> =
        resolutions.iter().filter_map(|value| resolution_pixels(value).map(|pixels| (value, pixels))).collect();
    if sized.is_empty() {
        return resolutions.first().cloned();
    }
    sized.sort_by(|left, right| left.1.total_cmp(&right.1));
    sized.iter().find(|entry| entry.1 >= long).or_else(|| sized.last()).map(|entry| entry.0.clone())
}

/// `workflowMediaOptions(fields, model)`.
fn media_options(fields: &Map<String, Value>, model: Option<&Value>) -> Vec<Value> {
    let Some(options) = model.and_then(|model| model["options"].as_array()).filter(|options| !options.is_empty()) else {
        return Vec::new();
    };
    let Some(text) = fields.get("options").and_then(Value::as_str).filter(|text| !text.is_empty()) else {
        return Vec::new();
    };
    let Ok(Value::Object(chosen)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    options
        .iter()
        .filter_map(|option| {
            let name = option["name"].as_str()?;
            let value = chosen.get(name)?.as_str()?;
            let allowed = option["values"].as_array().is_some_and(|values| values.iter().any(|known| known == value));
            allowed.then(|| json!({ "name": name, "value": value }))
        })
        .collect()
}

/// `workflowMediaSpecs(fields, kind, model)`.
pub fn media_specs(fields: &Map<String, Value>, kind: &str, model: Option<&Value>) -> Specs {
    let defaults = |list: &[&str]| list.iter().map(|item| (*item).to_owned()).collect::<Vec<_>>();
    let aspects = model.and_then(|model| strings(&model["aspects"])).unwrap_or_else(|| {
        defaults(if kind == "video" { VIDEO_ASPECTS } else { IMAGE_ASPECTS })
    });
    let size = media_size(fields, kind);
    let aspect = match size {
        Some(size) => nearest_aspect(&aspects, size),
        None => {
            let asked = fields.get("aspect").and_then(Value::as_str);
            aspects
                .iter()
                .find(|value| Some(value.as_str()) == asked)
                .or_else(|| aspects.first())
                .cloned()
                .unwrap_or_else(|| "1:1".to_owned())
        }
    };
    let durations: Vec<f64> = model
        .and_then(|model| model["durations"].as_array())
        .map(|items| items.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_else(|| VIDEO_DURATIONS.to_vec());
    let asked = match fields.get("duration").and_then(Value::as_f64) {
        Some(duration) => duration,
        None => model.and_then(|model| model["defaultDuration"].as_f64()).unwrap_or(VIDEO_DURATIONS[0]),
    };
    let first = durations.first().copied().unwrap_or(VIDEO_DURATIONS[0]);
    let duration =
        durations.iter().fold(first, |best, value| if (value - asked).abs() < (best - asked).abs() { *value } else { best });
    let resolutions = model.and_then(|model| strings(&model["resolutions"])).unwrap_or_else(|| {
        if kind == "video" { defaults(VIDEO_RESOLUTIONS) } else { Vec::new() }
    });
    let preferred = fields.get("resolution").and_then(Value::as_str).unwrap_or("720p").to_lowercase();
    let resolution = match size {
        Some(size) => resolution_for_size(&resolutions, size),
        None => resolutions
            .iter()
            .find(|value| value.to_lowercase() == preferred)
            .or_else(|| resolutions.first())
            .cloned(),
    };
    let transparent = kind == "image"
        && model.is_some_and(|model| model["transparent"] == Value::Bool(true))
        && fields.get("background").and_then(Value::as_str) == Some("transparent");
    Specs { aspect, duration, resolution, transparent, size, options: media_options(fields, model) }
}

/// `usedMediaSettings(kind, model, specs)`: the settings a media step ran with.
pub fn used_media_settings(kind: &str, model: &Value, specs: &Specs) -> Map<String, Value> {
    let mut used = Map::new();
    used.insert("model".into(), model["id"].clone());
    if specs.size.is_none() {
        used.insert("aspect".into(), json!(specs.aspect));
    }
    let transparent_model = match &model["transparent"] {
        Value::Bool(flag) => *flag,
        Value::Null => false,
        _ => true,
    };
    if kind == "image" && transparent_model {
        used.insert("background".into(), json!(if specs.transparent { "transparent" } else { "solid" }));
    }
    if let Some(resolution) = specs.resolution.as_ref().filter(|resolution| !resolution.is_empty()) {
        used.insert("resolution".into(), json!(resolution));
    }
    if kind == "video" {
        used.insert("duration".into(), codebot_workflows::answers::js_number_value(specs.duration));
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn the_fixed_models_and_specs_follow_the_fields() {
        let video = fields(json!({ "media": "video", "model": "sunra-veo-3.1", "duration": 7, "aspect": "1:1" }));
        let model = media_model(&video, &[]).expect("a model");
        assert_eq!(model["provider"], "sunra");
        let specs = media_specs(&video, "video", Some(&model));
        assert_eq!((specs.aspect.as_str(), specs.duration, specs.resolution.as_deref()), ("16:9", 6.0, Some("720p")));
        let used = used_media_settings("video", &model, &specs);
        assert_eq!(Value::Object(used), json!({ "model": "sunra-veo-3.1", "aspect": "16:9", "resolution": "720p", "duration": 6 }));
        let custom = fields(json!({ "aspect": "custom", "width": 1600, "height": 900, "background": "transparent" }));
        let image = media_model(&custom, &[]).expect("the first image model");
        assert_eq!(image["id"], "gpt-image");
        let specs = media_specs(&custom, "image", Some(&image));
        assert_eq!((specs.aspect.as_str(), specs.transparent, specs.size), ("16:9", true, Some((1600.0, 900.0))));
        assert_eq!(media_model(&fields(json!({ "model": "nope" })), &[]), None);
    }

    #[test]
    fn a_catalog_model_needs_aspects_and_video_durations() {
        let entry = json!({
            "id": "codebot-x", "provider": "codebot", "providerModel": "x", "name": "X", "maker": "M",
            "kinds": ["video"], "aspects": ["16:9"], "durations": [5], "defaultDuration": 5, "resolutions": [],
            "transparent": true,
        });
        let model = catalog_media_model(&entry).expect("a model");
        assert_eq!(model["subscription"], "CodeBot");
        assert_eq!(model["transparent"], false);
        assert_eq!(model["defaultDuration"], 5);
        assert!(catalog_media_model(&json!({ "kinds": ["video"], "aspects": ["1:1"], "durations": [] })).is_none());
        assert_eq!(catalog_source("codebot-x"), Some("codebot"));
        assert_eq!(resolution_for_size(&["2K".into(), "1K".into()], (1500.0, 800.0)).as_deref(), Some("2K"));
    }

    #[test]
    fn a_service_without_a_list_shows_the_built_in_models_and_prices_them() {
        let catalog = with_fixed_models(json!({ "models": [], "fallback": ["sunra"] }));
        let models = catalog["models"].as_array().unwrap();
        assert!(!models.is_empty() && models.iter().all(|model| model["provider"] == "sunra"), "{catalog}");
        assert!(models.iter().all(|model| catalog_media_model(model).is_some()), "{catalog}");
        let request = json!({ "model": "sunra-veo-3.1", "kind": "video", "aspect": "1:1", "duration": 7, "resolution": null,
            "transparent": false });
        let asked = price_request(&request, &catalog).unwrap();
        assert_eq!(asked["providerModel"], "veo-3.1");
        // The model has no square video and no 7 seconds: the price is of what the step would run with.
        assert_eq!((&asked["specs"]["aspect"], &asked["specs"]["duration"]), (&json!("16:9"), &json!(6)));
        assert!(price_request(&json!({ "model": "sunra-none", "kind": "video" }), &catalog).is_none());
    }
}
