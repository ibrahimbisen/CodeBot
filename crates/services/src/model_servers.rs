//! Local model servers (Ollama, LM Studio, vLLM and other OpenAI-compatible servers): the readings the monitor shows
//! (`src/main/local-model-servers/*`, `model-server-probe.ts` parsing). HTTP stays behind the `ServerReader` trait.
//! The HTTP reader of the app is `model_server_http::HttpServerReader`; tests pass a script. Not ported: the monitor
//! timers and watches (`monitor.ts` scheduling) and the saved-server settings store. Dates in `expires_at` use a strict
//! ISO 8601 reader (JavaScript `Date.parse` accepts more shapes).
use crate::js_len;
use codebot_catalog::skills::js_trim;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use url::Url;

pub const LIMIT_GPUS: usize = 32;
pub const LIMIT_LOADED_MODELS: usize = 64;
pub const LIMIT_TEXT: usize = 400;
pub const LIMIT_NAME: usize = 160;
pub const LIMIT_HOST: usize = 255;
pub const LIMIT_CANDIDATES: usize = 8;
pub const MODEL_LIMIT: usize = 256;
const IDENTIFIER_LIMIT: usize = 128;
const SAMPLE_LIMIT: usize = 8_192;
const MAX_GPU_INDEX: i64 = 4_096;
const MEBIBYTE: f64 = 1024.0 * 1024.0;
pub const JSON_BODY_LIMIT: usize = 1024 * 1024;
pub const METRICS_BODY_LIMIT: usize = 4 * 1024 * 1024;
pub const METRICS_ACCEPT: &str = "text/plain, application/json";
/// `LOCAL_MODEL_SERVER_PORTS` in contract order.
pub const SERVER_PORTS: [u16; 3] = [11_434, 1_234, 8_000];

fn slice_units(text: &str, max: usize) -> String {
    // `String.prototype.slice(0, max)` counts UTF-16 units; a cut in a surrogate pair keeps the lone half in JS,
    // here the whole character is dropped.
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        used += ch.len_utf16();
        if used > max {
            break;
        }
        out.push(ch);
    }
    out
}

// ---- Prometheus text ------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Sample {
    pub fn label(&self, name: &str) -> Option<&str> {
        self.labels.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

fn is_metric_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':'
}

fn take_while(line: &[char], from: usize, accept: impl Fn(char) -> bool) -> usize {
    let mut end = from;
    while end < line.len() && accept(line[end]) {
        end += 1;
    }
    end
}

fn read_labels(line: &[char], start: usize) -> Option<(Vec<(String, String)>, usize)> {
    let mut labels: Vec<(String, String)> = Vec::new();
    let mut position = start;
    loop {
        while matches!(line.get(position), Some(' ' | ',')) {
            position += 1;
        }
        if line.get(position) == Some(&'}') {
            return Some((labels, position + 1));
        }
        if !line.get(position).is_some_and(|c| c.is_ascii_alphabetic() || *c == '_') {
            return None;
        }
        let end = take_while(line, position, |c| c.is_ascii_alphanumeric() || c == '_');
        let name: String = line[position..end].iter().collect();
        position = end;
        while line.get(position) == Some(&' ') {
            position += 1;
        }
        if line.get(position) != Some(&'=') {
            return None;
        }
        position += 1;
        while line.get(position) == Some(&' ') {
            position += 1;
        }
        if line.get(position) != Some(&'"') {
            return None;
        }
        position += 1;
        let mut value = String::new();
        loop {
            let c = *line.get(position)?;
            if c == '"' {
                break;
            }
            if c == '\\' {
                let escaped = *line.get(position + 1)?;
                value.push(if escaped == 'n' { '\n' } else { escaped });
                position += 2;
                continue;
            }
            value.push(c);
            position += 1;
        }
        position += 1;
        if let Some(slot) = labels.iter_mut().find(|(k, _)| *k == name) {
            slot.1 = value;
        } else {
            labels.push((name, value));
        }
    }
}

/// JavaScript `Number(token)` for the tokens a metric line holds (decimal, exponent, Infinity, NaN, hex).
fn js_number(token: &str) -> Option<f64> {
    if token.is_empty() {
        return None;
    }
    let value = match token {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ => {
            if let Some(hex) = token.strip_prefix("0x").or_else(|| token.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()? as f64
            } else if let Some(bin) = token.strip_prefix("0b").or_else(|| token.strip_prefix("0B")) {
                u64::from_str_radix(bin, 2).ok()? as f64
            } else if let Some(oct) = token.strip_prefix("0o").or_else(|| token.strip_prefix("0O")) {
                u64::from_str_radix(oct, 8).ok()? as f64
            } else if token.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E')) {
                token.parse::<f64>().ok()?
            } else {
                return None;
            }
        }
    };
    value.is_finite().then_some(value)
}

/// `parsePrometheusText(text, wanted)`.
pub fn parse_prometheus_text(text: &str, wanted: &dyn Fn(&str) -> bool) -> Vec<Sample> {
    let mut samples = Vec::new();
    for raw in text.split('\n') {
        if samples.len() >= SAMPLE_LIMIT {
            break;
        }
        let line = js_trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        if !is_metric_start(chars[0]) {
            continue;
        }
        let end = take_while(&chars, 0, |c| c.is_ascii_alphanumeric() || c == '_' || c == ':');
        let name: String = chars[..end].iter().collect();
        if !wanted(&name) {
            continue;
        }
        let mut rest = end;
        let mut labels = Vec::new();
        if chars.get(rest) == Some(&'{') {
            let Some((read, after)) = read_labels(&chars, rest + 1) else { continue };
            labels = read;
            rest = after;
        }
        let tail: String = chars[rest..].iter().collect();
        let Some(token) = js_trim(&tail).split_whitespace().next() else { continue };
        let Some(value) = js_number(token) else { continue };
        samples.push(Sample { name, labels, value });
    }
    samples
}

/// `hasPrometheusSeries(text, prefix)`.
pub fn has_prometheus_series(text: &str, prefix: &str) -> bool {
    text.split('\n').any(|raw| raw.trim_start().starts_with(prefix))
}

// ---- GPU status ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    pub index: i64,
    pub name: Option<String>,
    pub utilization_percent: Option<f64>,
    pub memory_used_bytes: Option<f64>,
    pub memory_total_bytes: Option<f64>,
}

impl Gpu {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index, "name": self.name, "utilizationPercent": num(self.utilization_percent),
            "memoryUsedBytes": num(self.memory_used_bytes), "memoryTotalBytes": num(self.memory_total_bytes),
        })
    }
}

/// A JS number to JSON: integers print without a fraction.
fn num(value: Option<f64>) -> Value {
    match value {
        None => Value::Null,
        Some(v) if v.fract() == 0.0 && v.abs() < 9.0e15 => json!(v as i64),
        Some(v) => json!(v),
    }
}

fn percent(value: f64) -> Option<f64> {
    (value.is_finite() && (0.0..=100.0).contains(&value)).then(|| js_round(value * 10.0) / 10.0)
}

/// `Math.round`: halves go up.
pub(crate) fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn bytes(value: f64, unit: f64) -> Option<f64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let size = js_round(value * unit);
    (size <= 9_007_199_254_740_991.0).then_some(size)
}

fn gpu_name(value: Option<&str>) -> Option<String> {
    let name = slice_units(js_trim(value?), LIMIT_NAME);
    (!name.is_empty()).then_some(name)
}

fn gpu_index(value: Option<&Value>, fallback: i64) -> i64 {
    let number = match value {
        Some(Value::String(s)) if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) => s.parse::<f64>().ok(),
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    };
    match number {
        Some(n) if n.fract() == 0.0 && (0.0..=MAX_GPU_INDEX as f64).contains(&n) => n as i64,
        _ => fallback,
    }
}

fn ordered(mut gpus: Vec<Gpu>) -> Vec<Gpu> {
    gpus.sort_by_key(|g| g.index);
    gpus.truncate(LIMIT_GPUS);
    gpus
}

fn parse_json_record(body: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(body).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn json_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

fn gpus_from_json(body: &str) -> Option<(String, Vec<Gpu>)> {
    let record = parse_json_record(body)?;
    let list = record.get("gpus")?.as_array()?;
    let gpus = list
        .iter()
        .enumerate()
        .filter_map(|(position, entry)| {
            let e = entry.as_object()?;
            Some(Gpu {
                index: gpu_index(e.get("index"), position as i64),
                name: gpu_name(e.get("name").and_then(Value::as_str)),
                utilization_percent: json_number(e.get("utilization")).and_then(percent),
                memory_used_bytes: json_number(e.get("memoryUsedMb")).and_then(|v| bytes(v, MEBIBYTE)),
                memory_total_bytes: json_number(e.get("memoryTotalMb")).and_then(|v| bytes(v, MEBIBYTE)),
            })
        })
        .collect();
    Some(("json".to_owned(), ordered(gpus)))
}

#[derive(Default, Clone)]
struct Draft {
    index: Option<i64>,
    name: Option<String>,
    utilization: Option<f64>,
    used: Option<f64>,
    free: Option<f64>,
    reserved: Option<f64>,
    total: Option<f64>,
}

struct Drafts {
    keys: Vec<String>,
    drafts: Vec<Draft>,
}

impl Drafts {
    fn slot(&mut self, key: String) -> &mut Draft {
        if let Some(i) = self.keys.iter().position(|k| *k == key) {
            return &mut self.drafts[i];
        }
        self.keys.push(key);
        self.drafts.push(Draft::default());
        self.drafts.last_mut().expect("just pushed")
    }
    fn finish(self) -> Vec<Gpu> {
        ordered(
            self.drafts
                .into_iter()
                .enumerate()
                .map(|(position, d)| Gpu {
                    index: d.index.unwrap_or(position as i64),
                    name: d.name,
                    utilization_percent: d.utilization,
                    memory_used_bytes: d.used,
                    memory_total_bytes: d.total.or(match (d.used, d.free) {
                        (Some(u), Some(f)) => Some(u + f + d.reserved.unwrap_or(0.0)),
                        _ => None,
                    }),
                })
                .collect(),
        )
    }
}

const NVIDIA_SERIES: [&str; 5] = [
    "nvidia_smi_utilization_gpu_ratio",
    "nvidia_smi_memory_used_bytes",
    "nvidia_smi_memory_total_bytes",
    "nvidia_smi_index",
    "nvidia_smi_gpu_info",
];
const NVIDIA_VALUES: [&str; 3] = ["nvidia_smi_utilization_gpu_ratio", "nvidia_smi_memory_used_bytes", "nvidia_smi_memory_total_bytes"];
const DCGM_SERIES: [&str; 5] = ["DCGM_FI_DEV_GPU_UTIL", "DCGM_FI_DEV_FB_USED", "DCGM_FI_DEV_FB_FREE", "DCGM_FI_DEV_FB_RESERVED", "DCGM_FI_DEV_FB_TOTAL"];

fn gpus_from_prometheus(body: &str) -> Option<(String, Vec<Gpu>)> {
    let samples = parse_prometheus_text(body, &|n| NVIDIA_SERIES.contains(&n) || DCGM_SERIES.contains(&n));
    let nvidia: Vec<&Sample> = samples.iter().filter(|s| NVIDIA_SERIES.contains(&s.name.as_str())).collect();
    if nvidia.iter().any(|s| NVIDIA_VALUES.contains(&s.name.as_str())) {
        let mut drafts = Drafts { keys: Vec::new(), drafts: Vec::new() };
        for s in nvidia {
            let key = s.label("uuid").or_else(|| s.label("gpu")).or_else(|| s.label("index")).unwrap_or("0").to_owned();
            let d = drafts.slot(key);
            match s.name.as_str() {
                "nvidia_smi_utilization_gpu_ratio" => d.utilization = percent(s.value * 100.0),
                "nvidia_smi_memory_used_bytes" => d.used = bytes(s.value, 1.0),
                "nvidia_smi_memory_total_bytes" => d.total = bytes(s.value, 1.0),
                "nvidia_smi_index" => d.index = Some(gpu_index(Some(&json!(s.value)), 0)),
                "nvidia_smi_gpu_info" => d.name = gpu_name(s.label("name")),
                _ => {}
            }
        }
        return Some(("nvidia-smi".to_owned(), drafts.finish()));
    }
    let dcgm: Vec<&Sample> = samples.iter().filter(|s| DCGM_SERIES.contains(&s.name.as_str())).collect();
    if dcgm.is_empty() {
        return None;
    }
    let mut drafts = Drafts { keys: Vec::new(), drafts: Vec::new() };
    for s in dcgm {
        let key = s.label("gpu").or_else(|| s.label("UUID")).unwrap_or("0").to_owned();
        let d = drafts.slot(key);
        if d.index.is_none() {
            d.index = s.label("gpu").map(|g| gpu_index(Some(&Value::String(g.to_owned())), 0));
        }
        if d.name.is_none() {
            d.name = gpu_name(s.label("modelName"));
        }
        match s.name.as_str() {
            "DCGM_FI_DEV_GPU_UTIL" => d.utilization = percent(s.value),
            "DCGM_FI_DEV_FB_USED" => d.used = bytes(s.value, MEBIBYTE),
            "DCGM_FI_DEV_FB_FREE" => d.free = bytes(s.value, MEBIBYTE),
            "DCGM_FI_DEV_FB_RESERVED" => d.reserved = bytes(s.value, MEBIBYTE),
            "DCGM_FI_DEV_FB_TOTAL" => d.total = bytes(s.value, MEBIBYTE),
            _ => {}
        }
    }
    Some(("dcgm".to_owned(), drafts.finish()))
}

/// `parseGpuStatus(body)`: `{format, gpus}` or None.
pub fn parse_gpu_status(body: &str) -> Option<Value> {
    let parsed = if body.trim_start().starts_with('{') { gpus_from_json(body) } else { gpus_from_prometheus(body) }?;
    Some(json!({ "format": parsed.0, "gpus": parsed.1.iter().map(Gpu::to_json).collect::<Vec<_>>() }))
}

// ---- model list -------------------------------------------------------------------------------------------

const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

fn safe_int(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn context_window(value: Option<&Value>) -> Option<i64> {
    safe_int(value).filter(|n| (1_024..=100_000_000).contains(n))
}

fn max_output(value: Option<&Value>) -> Option<i64> {
    safe_int(value).filter(|n| (256..=1_000_000).contains(n))
}

fn model_details(entry: &Map<String, Value>) -> Map<String, Value> {
    let empty = Map::new();
    let limit = entry.get("limit").and_then(Value::as_object).unwrap_or(&empty);
    let top = entry.get("top_provider").and_then(Value::as_object).unwrap_or(&empty);
    let window = [limit.get("context"), entry.get("context_length"), entry.get("max_model_len")].into_iter().find_map(context_window);
    let output = [limit.get("output"), top.get("max_completion_tokens")].into_iter().find_map(max_output);
    let listed = [
        entry.get("modalities").and_then(Value::as_object).and_then(|m| m.get("input")),
        entry.get("architecture").and_then(Value::as_object).and_then(|m| m.get("input_modalities")),
    ]
    .into_iter()
    .flatten()
    .find(|v| v.is_array());
    let reasoning = entry.get("reasoning").and_then(Value::as_object).unwrap_or(&empty);
    let efforts_listed = [reasoning.get("supported_efforts"), entry.get("reasoning_efforts")].into_iter().flatten().find(|v| v.is_array());
    let mut out = Map::new();
    if let Some(list) = listed.and_then(Value::as_array) {
        let kind_of = |name: &str| match name {
            "image" => Some("image"),
            "pdf" | "file" => Some("pdf"),
            _ => None,
        };
        let inputs: Vec<&str> =
            ["image", "pdf"].into_iter().filter(|kind| list.iter().any(|n| n.as_str().and_then(kind_of) == Some(*kind))).collect();
        out.insert("inputs".into(), json!(inputs));
    }
    let efforts: Vec<&str> = efforts_listed
        .and_then(Value::as_array)
        .map(|list| EFFORTS.into_iter().filter(|e| list.iter().any(|v| v.as_str() == Some(*e))).collect())
        .unwrap_or_default();
    if !efforts.is_empty() {
        out.insert("reasoningEfforts".into(), json!(efforts));
    }
    if let Some(w) = window {
        out.insert("contextWindow".into(), json!(w));
        if let Some(o) = output.filter(|o| *o < w) {
            out.insert("maxOutput".into(), json!(o));
        }
    }
    out
}

/// `parseModelList(entries)`: unique trimmed ids (max 256) and what the entry says about its limits.
pub fn parse_model_list(entries: &[Value]) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for entry in entries {
        if models.len() >= MODEL_LIMIT {
            break;
        }
        let Some(object) = entry.as_object() else { continue };
        let Some(id) = object.get("id").and_then(Value::as_str) else { continue };
        let id = js_trim(id);
        if id.is_empty() || js_len(id) > IDENTIFIER_LIMIT || !seen.insert(id.to_owned()) {
            continue;
        }
        let mut model = Map::new();
        model.insert("id".into(), Value::String(id.to_owned()));
        model.extend(model_details(object));
        models.push(Value::Object(model));
    }
    models
}

// ---- per-server parsing -----------------------------------------------------------------------------------

fn text_of(value: Option<&Value>) -> Option<String> {
    let trimmed = slice_units(js_trim(value?.as_str()?), LIMIT_TEXT);
    (!trimmed.is_empty()).then_some(trimmed)
}

fn model_name(value: Option<&Value>) -> Option<String> {
    let name = slice_units(js_trim(value?.as_str()?), LIMIT_NAME);
    (!name.is_empty()).then_some(name)
}

fn count(value: Option<&Value>) -> Option<i64> {
    safe_int(value).filter(|n| *n >= 0)
}

/// Days from civil date (Howard Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// ISO 8601 date-time to milliseconds since the epoch: `YYYY-MM-DD`, optional `THH:MM[:SS[.fraction]]`, optional `Z` or offset.
pub fn parse_iso_millis(value: &str) -> Option<i64> {
    let re = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d+))?)?(Z|[+-]\d{2}:\d{2})?)?$").ok()?;
    let c = re.captures(value)?;
    let num = |i: usize| c.get(i).map_or(0, |m| m.as_str().parse::<i64>().unwrap_or(0));
    let (y, mo, d, h, mi, s) = (num(1), num(2), num(3), num(4), num(5), num(6));
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 24 || mi > 59 || s > 59 {
        return None;
    }
    let ms = c.get(7).map_or(0, |m| {
        let digits: String = m.as_str().chars().chain("00".chars()).take(3).collect();
        digits.parse::<i64>().unwrap_or(0)
    });
    let offset = match c.get(8).map(|m| m.as_str()) {
        Some(o) if o != "Z" => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            let (oh, om) = (o[1..3].parse::<i64>().ok()?, o[4..6].parse::<i64>().ok()?);
            sign * (oh * 60 + om)
        }
        _ => 0,
    };
    Some(((days_from_civil(y, mo, d) * 24 + h) * 60 + mi - offset) * 60_000 + s * 1000 + ms)
}

fn time_of(value: Option<&Value>) -> Option<i64> {
    parse_iso_millis(value?.as_str()?)
}

fn loaded(name: String, size: Option<i64>, vram: Option<i64>, expires: Option<i64>) -> Value {
    json!({ "name": name, "sizeBytes": size, "vramBytes": vram, "expiresAt": expires })
}

/// `ollamaLoaded(body)` for `/api/ps`.
pub fn ollama_loaded(body: &str) -> Option<Vec<Value>> {
    let record = parse_json_record(body)?;
    let list = record.get("models")?.as_array()?;
    let mut out: Vec<Value> = list
        .iter()
        .filter_map(|entry| {
            let e = entry.as_object()?;
            let name = model_name(e.get("name")).or_else(|| model_name(e.get("model")))?;
            Some(loaded(name, count(e.get("size")), count(e.get("size_vram")), time_of(e.get("expires_at"))))
        })
        .collect();
    out.truncate(LIMIT_LOADED_MODELS);
    Some(out)
}

/// `lmStudioModels(body)` for `/api/v0/models`: `(available, loaded)`.
pub fn lm_studio_models(body: &str) -> Option<(usize, Vec<Value>)> {
    let record = parse_json_record(body)?;
    let list = record.get("data")?.as_array()?;
    let entries: Vec<&Map<String, Value>> = list.iter().filter_map(Value::as_object).collect();
    if !entries.is_empty() && !entries.iter().any(|e| e.get("state").is_some_and(Value::is_string)) {
        return None;
    }
    let mut out: Vec<Value> = entries
        .iter()
        .filter_map(|e| {
            let name = model_name(e.get("id"))?;
            (e.get("state").and_then(Value::as_str) == Some("loaded")).then(|| loaded(name, None, None, None))
        })
        .collect();
    out.truncate(LIMIT_LOADED_MODELS);
    Some((entries.len(), out))
}

const VLLM_SERIES: [(&str, &[&str]); 3] = [
    ("kvCacheUsage", &["vllm:kv_cache_usage_perc", "vllm:gpu_cache_usage_perc"]),
    ("requestsRunning", &["vllm:num_requests_running"]),
    ("requestsWaiting", &["vllm:num_requests_waiting"]),
];

/// `vllmMetrics(body)`.
pub fn vllm_metrics(body: &str) -> Vec<Value> {
    let samples = parse_prometheus_text(body, &|n| VLLM_SERIES.iter().any(|(_, names)| names.contains(&n)));
    let mut metrics = Vec::new();
    for (id, names) in VLLM_SERIES {
        let Some(source) = names.iter().find(|n| samples.iter().any(|s| s.name == **n)) else { continue };
        let values: Vec<f64> = samples.iter().filter(|s| s.name == *source).map(|s| s.value).collect();
        let value = if id == "kvCacheUsage" {
            let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            js_round(max.clamp(0.0, 1.0) * 1000.0) / 10.0
        } else {
            values.iter().map(|v| v.max(0.0)).sum()
        };
        metrics.push(json!({ "id": id, "source": source, "value": num(Some(value)) }));
    }
    metrics
}

/// `versionOf(body)`.
pub fn version_of(body: &str) -> Option<String> {
    text_of(parse_json_record(body)?.get("version"))
}

// ---- reading a server -------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Credentials {
    pub origin: String,
    pub api_key: Option<String>,
    pub headers: Vec<(String, String)>,
}

/// `serverCredentials(baseUrl, apiKey, headers)`.
pub fn server_credentials(base_url: &str, api_key: Option<&str>, headers: &[(String, String)]) -> Option<Credentials> {
    if api_key.is_none_or(str::is_empty) && headers.is_empty() {
        return None;
    }
    let url = Url::parse(base_url).ok()?;
    Some(Credentials { origin: origin_of(&url), api_key: api_key.filter(|k| !k.is_empty()).map(str::to_owned), headers: headers.to_vec() })
}

fn origin_of(url: &Url) -> String {
    url.origin().ascii_serialization()
}

/// The request headers: `Accept`, plus the saved headers and key only when the origin is the saved one.
pub fn request_headers(url: &Url, credentials: Option<&Credentials>, accept: &str) -> Vec<(String, String)> {
    let mut headers = vec![("Accept".to_owned(), accept.to_owned())];
    let Some(c) = credentials.filter(|c| c.origin == origin_of(url)) else { return headers };
    for (name, value) in &c.headers {
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case(name));
        headers.push((name.clone(), value.clone()));
    }
    if let Some(key) = &c.api_key {
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case("authorization"));
        headers.push(("Authorization".to_owned(), format!("Bearer {key}")));
    }
    headers
}

#[derive(Debug, Clone, PartialEq)]
pub enum ReadFailure {
    Refused,
    NotFound,
    Timeout,
    Unreachable,
    Redirect,
    Unauthorized(u16),
    Http(u16),
    Invalid,
    TooLarge,
}

impl ReadFailure {
    pub fn parse(reason: &str, status: Option<u16>) -> Self {
        match reason {
            "refused" => Self::Refused,
            "not-found" => Self::NotFound,
            "timeout" => Self::Timeout,
            "redirect" => Self::Redirect,
            "unauthorized" => Self::Unauthorized(status.unwrap_or(0)),
            "http" => Self::Http(status.unwrap_or(0)),
            "invalid" => Self::Invalid,
            "too-large" => Self::TooLarge,
            _ => Self::Unreachable,
        }
    }
    fn status(&self) -> u16 {
        match self {
            Self::Unauthorized(s) | Self::Http(s) => *s,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Answer {
    pub body: String,
    pub content_type: Option<String>,
    pub ms: u64,
}

pub struct ReadRequest<'a> {
    pub url: &'a Url,
    pub credentials: Option<&'a Credentials>,
    pub timeout_ms: u64,
    pub body_limit: usize,
    pub accept: &'a str,
}

/// How the host reads a URL: GET, no redirects, body limit, timeout (the TypeScript `readServer`). A measurement reads
/// several URLs at the same time, like the TypeScript code, so a reader must be usable from many threads.
pub trait ServerReader: Sync {
    fn read(&self, request: &ReadRequest) -> Result<Answer, ReadFailure>;
}

fn seconds(timeout_ms: u64) -> String {
    let tenths = js_round(timeout_ms as f64 / 100.0) / 10.0;
    if tenths.fract() == 0.0 { format!("{}", tenths as i64) } else { format!("{tenths}") }
}

/// `serverFailureText`.
pub fn server_failure_text(failure: &ReadFailure, host: &str, timeout_ms: u64, key_sent: bool) -> String {
    match failure {
        ReadFailure::Refused => format!("The model server at {host} refused the connection. Start the model server on that machine."),
        ReadFailure::NotFound => format!("The address {host} was not found. Check the name of the machine."),
        ReadFailure::Timeout => format!("The model server at {host} gave no answer in {} seconds.", seconds(timeout_ms)),
        ReadFailure::Redirect => format!("The model server at {host} sent a redirect. CodeBot does not follow a redirect, to keep the API key safe."),
        ReadFailure::Unauthorized(_) if key_sent => format!("The model server at {host} refused the API key. Check the key of this machine."),
        ReadFailure::Unauthorized(_) => format!("The model server at {host} needs an API key. Add the key of this machine."),
        ReadFailure::Http(_) => format!("The model server at {host} answered with the HTTP status {}.", failure.status()),
        ReadFailure::Invalid => format!("The model server at {host} sent no OpenAI-compatible model list."),
        ReadFailure::TooLarge => format!("The answer of the model server at {host} is too large."),
        ReadFailure::Unreachable => unreachable_text(host),
    }
}

fn unreachable_text(host: &str) -> String {
    format!("The model server at {host} is not reachable. Make sure that the machine is on and on your network.")
}

/// `gpuFailureText`.
pub fn gpu_failure_text(failure: &ReadFailure, host: &str, timeout_ms: u64) -> String {
    match failure {
        ReadFailure::Timeout => format!("The GPU status address {host} gave no answer in {} seconds.", seconds(timeout_ms)),
        ReadFailure::Redirect => format!("The GPU status address {host} sent a redirect. CodeBot does not follow a redirect."),
        ReadFailure::Unauthorized(_) | ReadFailure::Http(_) => {
            format!("The GPU status address {host} answered with the HTTP status {}.", failure.status())
        }
        ReadFailure::Invalid => gpu_invalid_text(host),
        ReadFailure::TooLarge => format!("The answer of the GPU status address {host} is too large."),
        _ => format!("The GPU status address {host} is not reachable."),
    }
}

fn gpu_invalid_text(host: &str) -> String {
    format!("The GPU status address {host} sent no GPU values that CodeBot can read.")
}

pub const GPU_URL_INVALID: &str = "The GPU status URL must be an http or https address with no user name and no password.";

#[derive(Debug, Clone, Default)]
pub struct MeasureTarget {
    pub base_url: String,
    pub credentials: Option<Credentials>,
    pub gpu_status_url: Option<String>,
    pub gpu_credentials: Option<Credentials>,
}

#[derive(Debug, Clone, Default)]
pub struct MeasureOptions {
    pub timeout_ms: u64,
    pub known_kind: Option<String>,
    pub known_version: Option<String>,
}

struct ServerUrls {
    host: String,
    models: Url,
    root: Url,
}

fn host_of(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    }
}

fn trim_end_slashes(path: &str) -> &str {
    path.trim_end_matches('/')
}

fn server_urls(base_url: &str) -> Option<ServerUrls> {
    let base = Url::parse(base_url).ok()?;
    if !matches!(base.scheme(), "http" | "https") {
        return None;
    }
    let path = trim_end_slashes(base.path()).to_owned();
    let mut models = base.clone();
    models.set_path(&format!("{path}/models"));
    let mut root = base.clone();
    root.set_path(path.strip_suffix("/v1").unwrap_or(&path));
    Some(ServerUrls { host: host_of(&base), models, root })
}

fn under(root: &Url, path: &str) -> Url {
    let mut url = root.clone();
    url.set_path(&format!("{}{path}", trim_end_slashes(root.path())));
    url
}

struct Kind {
    kind: &'static str,
    version: Option<String>,
    loaded: Option<Vec<Value>>,
    available: Option<usize>,
    memory: Option<i64>,
    metrics: Vec<Value>,
}

fn generic(available: usize) -> Kind {
    Kind { kind: "openai", version: None, loaded: None, available: Some(available), memory: None, metrics: Vec::new() }
}

fn memory_of(loaded: &[Value]) -> Option<i64> {
    let sizes: Vec<i64> = loaded.iter().filter_map(|m| m["vramBytes"].as_i64()).collect();
    (!sizes.is_empty()).then(|| sizes.iter().sum())
}

/// The reading of the models endpoint and the kind probes. JSON with `online`, `unauthorized`, `models`, `kind`, ...
fn measure_models(target: &MeasureTarget, options: &MeasureOptions, reader: &dyn ServerReader) -> Value {
    let offline = |error: String, unauthorized: bool| {
        json!({
            "online": false, "unauthorized": unauthorized, "models": [], "kind": options.known_kind, "version": options.known_version,
            "error": error, "responseMs": null, "availableModels": null, "loadedModels": null, "modelMemoryBytes": null, "metrics": [],
        })
    };
    let Some(urls) = server_urls(&target.base_url) else { return offline(unreachable_text(&target.base_url), false) };
    let timeout = options.timeout_ms;
    let read = |url: &Url, limit: usize, accept: &str| {
        reader.read(&ReadRequest { url, credentials: target.credentials.as_ref(), timeout_ms: timeout, body_limit: limit, accept })
    };
    let key_sent = target.credentials.as_ref().is_some_and(|c| c.origin == origin_of(&urls.models));
    let main = match read(&urls.models, JSON_BODY_LIMIT, "application/json") {
        Ok(answer) => answer,
        Err(failure) => {
            return offline(server_failure_text(&failure, &urls.host, timeout, key_sent), matches!(failure, ReadFailure::Unauthorized(_)));
        }
    };
    let invalid = || offline(format!("The model server at {} sent no OpenAI-compatible model list.", urls.host), false);
    let Some(list) = parse_json_record(&main.body) else { return invalid() };
    let Some(data) = list.get("data").and_then(Value::as_array) else { return invalid() };
    let models = parse_model_list(data);
    let json_read = |path: &str| read(&under(&urls.root, path), JSON_BODY_LIMIT, "application/json").ok();

    let ollama = |version: Option<String>| -> Option<Kind> {
        let loaded = ollama_loaded(&json_read("/api/ps")?.body)?;
        let memory = memory_of(&loaded);
        Some(Kind { kind: "ollama", version, loaded: Some(loaded), available: Some(models.len()), memory, metrics: Vec::new() })
    };
    let lm_studio = || -> Option<Kind> {
        let (available, loaded) = lm_studio_models(&json_read("/api/v0/models")?.body)?;
        Some(Kind { kind: "lmstudio", version: None, loaded: Some(loaded), available: Some(available), memory: None, metrics: Vec::new() })
    };
    let vllm = |version: Option<String>| -> Option<Kind> {
        let exported = read(&under(&urls.root, "/metrics"), METRICS_BODY_LIMIT, METRICS_ACCEPT).ok()?;
        if !has_prometheus_series(&exported.body, "vllm:") {
            return None;
        }
        let served: Vec<Value> = models.iter().take(LIMIT_LOADED_MODELS).map(|m| loaded(m["id"].as_str().unwrap_or_default().to_owned(), None, None, None)).collect();
        Some(Kind { kind: "vllm", version, loaded: Some(served), available: Some(models.len()), memory: None, metrics: vllm_metrics(&exported.body) })
    };
    let detect = || -> Kind {
        // The four probes run at the same time (`Effect.all` with unbounded concurrency).
        let (ollama_version, ollama_tags, lm, vllm_version) = std::thread::scope(|scope| {
            let ollama_version = scope.spawn(|| json_read("/api/version"));
            let ollama_tags = scope.spawn(|| json_read("/api/tags"));
            let lm = scope.spawn(lm_studio);
            let vllm_version = json_read("/version");
            (joined(ollama_version), joined(ollama_tags), joined(lm), vllm_version)
        });
        let version_text = ollama_version.as_ref().and_then(|a| version_of(&a.body));
        let is_ollama = version_text.is_some()
            || ollama_tags.as_ref().is_some_and(|a| parse_json_record(&a.body).is_some_and(|r| r.get("models").is_some_and(Value::is_array)));
        if is_ollama {
            return ollama(version_text.clone()).unwrap_or(Kind { kind: "ollama", version: version_text, ..generic(models.len()) });
        }
        if let Some(reading) = lm {
            return reading;
        }
        vllm(vllm_version.as_ref().and_then(|a| version_of(&a.body))).unwrap_or_else(|| generic(models.len()))
    };
    let known = options.known_kind.as_deref().and_then(|kind| match kind {
        "ollama" => ollama(options.known_version.clone()),
        "lmstudio" => lm_studio(),
        "vllm" => vllm(options.known_version.clone()),
        _ => Some(generic(models.len())),
    });
    let reading = known.unwrap_or_else(detect);
    json!({
        "online": true, "unauthorized": false, "models": models, "kind": reading.kind, "version": reading.version, "error": null,
        "responseMs": main.ms, "availableModels": reading.available, "loadedModels": reading.loaded,
        "modelMemoryBytes": reading.memory, "metrics": reading.metrics,
    })
}

fn read_gpu_status(target: &MeasureTarget, timeout_ms: u64, reader: &dyn ServerReader) -> Value {
    let none = |error: Option<String>| json!({ "gpus": null, "gpuFormat": null, "gpuError": error });
    let Some(raw) = target.gpu_status_url.as_deref().filter(|u| !u.is_empty()) else { return none(None) };
    let Ok(url) = Url::parse(raw) else { return none(Some(GPU_URL_INVALID.to_owned())) };
    let host = host_of(&url);
    let answer = reader.read(&ReadRequest {
        url: &url,
        credentials: target.gpu_credentials.as_ref(),
        timeout_ms,
        body_limit: METRICS_BODY_LIMIT,
        accept: METRICS_ACCEPT,
    });
    match answer {
        Err(failure) => none(Some(gpu_failure_text(&failure, &host, timeout_ms))),
        Ok(answer) => match parse_gpu_status(&answer.body) {
            None => none(Some(gpu_invalid_text(&host))),
            Some(parsed) => json!({ "gpus": parsed["gpus"], "gpuFormat": parsed["format"], "gpuError": null }),
        },
    }
}

/// The result of a scoped thread; a panic in it goes on in the caller.
fn joined<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    handle.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// `measureServer(target, options)`: the models reading plus the GPU reading, read at the same time.
pub fn measure_server(target: &MeasureTarget, options: &MeasureOptions, reader: &dyn ServerReader) -> Value {
    let (mut server, gpu) = std::thread::scope(|scope| {
        let gpu = scope.spawn(|| read_gpu_status(target, options.timeout_ms, reader));
        let server = measure_models(target, options, reader);
        (server, joined(gpu))
    });
    if let (Some(a), Some(b)) = (server.as_object_mut(), gpu.as_object()) {
        a.extend(b.clone());
    }
    server
}

/// `recognizeServerKind(baseUrl, timeoutMs)`.
pub fn recognize_server_kind(base_url: &str, timeout_ms: u64, reader: &dyn ServerReader) -> Option<String> {
    let reading = measure_models(
        &MeasureTarget { base_url: base_url.to_owned(), ..MeasureTarget::default() },
        &MeasureOptions { timeout_ms, known_kind: None, known_version: None },
        reader,
    );
    (reading["online"] == true).then(|| reading["kind"].as_str().unwrap_or_default().to_owned())
}

// ---- host scan ----------------------------------------------------------------------------------------------

fn endpoint_key(base_url: &str) -> Option<String> {
    let url = Url::parse(js_trim(base_url)).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let hostname = url.host_str().unwrap_or_default().to_lowercase();
    let host = if matches!(hostname.as_str(), "localhost" | "127.0.0.1" | "[::1]") { "127.0.0.1".to_owned() } else { hostname };
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{host}{port}{}", url.scheme(), trim_end_slashes(url.path())))
}

/// `hostScanTargets(input)`: the base URLs to try for a host the user typed, or None when the input is not a host.
pub fn host_scan_targets(input: &str) -> Option<Vec<String>> {
    let typed = js_trim(input);
    if typed.is_empty() || js_len(typed) > LIMIT_HOST || typed.chars().any(char::is_whitespace) {
        return None;
    }
    let explicit = regex::Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").ok()?.is_match(typed);
    let url = Url::parse(&if explicit { typed.to_owned() } else { format!("http://{typed}") }).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() || url.host_str().is_none_or(str::is_empty) {
        return None;
    }
    let path = trim_end_slashes(url.path()).to_owned();
    let mut targets: Vec<String> = Vec::new();
    let mut keys = BTreeSet::new();
    let mut add = |base: String| {
        let Some(key) = endpoint_key(&base) else { return };
        if keys.insert(key) {
            targets.push(base);
        }
    };
    let scheme = url.scheme();
    if url.port().is_some() || !path.is_empty() || scheme == "https" {
        add(format!("{scheme}://{}{}", host_of(&url), if path.is_empty() { "/v1" } else { path.as_str() }));
    }
    for port in SERVER_PORTS {
        add(format!("{scheme}://{}:{port}/v1", url.host_str().unwrap_or_default()));
    }
    targets.truncate(LIMIT_CANDIDATES);
    Some(targets)
}
