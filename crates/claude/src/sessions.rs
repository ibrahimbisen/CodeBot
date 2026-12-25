
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{SystemTime, UNIX_EPOCH},
};
use unicode_normalization::UnicodeNormalization;

use crate::slash::js_trim;

const EDGE_BYTES: usize = 65_536;
const LONG_NAME: usize = 200;
const PARENT_MARK: &[u8] = b"\"parentUuid\":";
const CONTINUED: &str = "\"type\":\"continued-in\"";
const SCAN_CHUNK: usize = 1_048_576;
const SCAN_LIMIT: u64 = 16_777_216;
const TITLE_CODE_POINTS: usize = 200;
const PROMPT_UNITS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub session_id: String,
    pub summary: String,
    pub last_modified: i64,
    pub file_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionPlace {
    pub projects: PathBuf,
    pub folder_name: Option<String>,
}

impl SessionPlace {
    pub fn new(config_dir: Option<&str>, home: &str, project_dir_name: Option<&str>) -> Self {
        let config: String = match config_dir {
            Some(dir) => dir.nfc().collect(),
            None => Path::new(home).join(".claude").to_string_lossy().nfc().collect(),
        };
        let folder_name = config_dir
            .filter(|dir| !dir.is_empty())
            .and(project_dir_name)
            .filter(|name| valid_folder_name(name))
            .map(str::to_string);
        Self { projects: Path::new(&config).join("projects"), folder_name }
    }

    pub fn from_env() -> Self {
        let config = std::env::var("CLAUDE_CONFIG_DIR").ok();
        let name = std::env::var("CLAUDE_CODE_PROJECT_DIR_NAME").ok();
        Self::new(config.as_deref(), &home_dir(), name.as_deref())
    }

    fn own_folder(&self, project: &str) -> String {
        self.folder_name.clone().unwrap_or_else(|| project_dir_name(project))
    }
}

pub fn home_dir() -> String {
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var(name).unwrap_or_default()
}

fn valid_folder_name(name: &str) -> bool {
    static RESERVED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(?:con|prn|aux|nul|com[0-9]|lpt[0-9])$").unwrap());
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !RESERVED.is_match(name)
}

pub fn sanitize_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            for _ in 0..c.len_utf16() {
                out.push('-');
            }
        }
    }
    out
}

pub fn project_dir_name(path: &str) -> String {
    let name = sanitize_path(path);
    if name.len() <= LONG_NAME {
        return name;
    }
    format!("{}-{}", &name[..LONG_NAME], base36(i64::from(js_hash(path)).unsigned_abs()))
}

fn js_hash(text: &str) -> i32 {
    text.encode_utf16().fold(0i32, |hash, unit| hash.wrapping_shl(5).wrapping_sub(hash).wrapping_add(i32::from(unit)))
}

fn base36(mut value: u64) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(char::from_digit((value % 36) as u32, 36).unwrap_or('0'));
        value /= 36;
    }
    digits.iter().rev().collect()
}

fn on_mac_nfc(text: String) -> String {
    if cfg!(target_os = "macos") { text.nfc().collect() } else { text }
}

fn folds_case() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

fn real_path(path: &Path) -> Option<String> {
    let real = fs::canonicalize(path).ok()?.to_string_lossy().into_owned();
    if cfg!(windows) {
        if let Some(rest) = real.strip_prefix(r"\\?\UNC\") {
            return Some(format!(r"\\{rest}"));
        }
        if let Some(rest) = real.strip_prefix(r"\\?\") {
            return Some(rest.to_string());
        }
    }
    Some(real)
}

pub(crate) fn project_path(dir: &str) -> String {
    on_mac_nfc(real_path(Path::new(dir)).unwrap_or_else(|| dir.to_string()))
}

fn is_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn epoch_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_millis() as i64,
        Err(before) => -(before.duration().as_millis() as i64),
    }
}

fn sorted_names(folder: &Path) -> Option<Vec<(String, Option<fs::FileType>)>> {
    let read = fs::read_dir(folder).ok()?;
    let mut names: Vec<(String, Option<fs::FileType>)> =
        read.flatten().map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.file_type().ok())).collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    Some(names)
}

pub fn list_sessions(place: &SessionPlace, dir: &str, limit: usize, offset: usize) -> Vec<SessionInfo> {
    let paged = limit > 0 || offset > 0;
    let project = project_path(dir);
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for project_path in drive_forms(dir, &project) {
        for folder in project_folders(place, &project_path) {
            let key = folder.to_string_lossy().into_owned();
            if seen.insert(if cfg!(windows) { key.to_lowercase() } else { key }) {
                candidates.extend(session_files(&folder, paged, &project_path));
            }
        }
    }
    if paged { page(candidates, limit, offset) } else { every(candidates) }
}

fn drive_forms(dir: &str, real: &str) -> Vec<String> {
    if !cfg!(windows) {
        return vec![real.to_string()];
    }
    static DRIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^([A-Za-z]):[\\/]+(.*)$").unwrap());
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\\/]+").unwrap());
    let Some(found) = DRIVE.captures(dir) else { return vec![real.to_string()] };
    let letter = &found[1];
    let rest = found[2].trim_end_matches(['\\', '/']);
    let wanted: Vec<&str> = if rest.is_empty() { Vec::new() } else { SEPARATORS.split(rest).collect() };
    let parts: Vec<&str> = SEPARATORS.split(real.trim_end_matches(['\\', '/'])).collect();
    let same = |a: &str, b: &str| a.encode_utf16().count() == b.encode_utf16().count() && a.to_lowercase() == b.to_lowercase();
    let lead = parts.len() as isize - wanted.len() as isize;
    if lead < 1
        || !wanted.iter().enumerate().all(|(i, part)| same(part, parts[lead as usize + i]))
        || (lead == 1 && same(parts[0], &format!("{letter}:")))
    {
        return vec![real.to_string()];
    }
    vec![real.to_string(), format!("{letter}:\\{}", wanted.join("\\"))]
}

fn project_folders(place: &SessionPlace, project: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let hashed = project_dir_name(project);
    let own = place.own_folder(project);
    let primary = place.projects.join(&own);
    if fs::read_dir(&primary).is_ok() {
        out.push(primary.clone());
    }
    if hashed != own {
        let other = place.projects.join(&hashed);
        if fs::read_dir(&other).is_ok() {
            out.push(other);
        }
        return out;
    }
    if hashed.len() <= LONG_NAME {
        return out;
    }
    let windows = cfg!(windows);
    let fold = |text: &str| if windows { text.to_lowercase() } else { text.to_string() };
    let prefix = fold(&format!("{}-", &hashed[..LONG_NAME]));
    let own_path = fold(&primary.to_string_lossy());
    for (name, kind) in sorted_names(&place.projects).unwrap_or_default() {
        if !kind.is_some_and(|kind| kind.is_dir()) || !fold(&name).starts_with(&prefix) {
            continue;
        }
        let folder = place.projects.join(&name);
        if fold(&folder.to_string_lossy()) != own_path && holds_project(&folder, project, windows) {
            out.push(folder);
        }
    }
    out
}

fn holds_project(folder: &Path, project: &str, fold: bool) -> bool {
    let wanted = sanitize_path(project);
    for (name, kind) in sorted_names(folder).unwrap_or_default() {
        if !kind.is_some_and(|kind| kind.is_file()) || !name.ends_with(".jsonl") {
            continue;
        }
        let Some(edges) = read_edges(&folder.join(&name)) else { continue };
        let Some(cwd) = relocated_cwd(&edges.tail).or_else(|| first_json_field(&edges.head, "cwd")) else { continue };
        let name = sanitize_path(&on_mac_nfc(cwd));
        if if fold { name.to_lowercase() == wanted.to_lowercase() } else { name == wanted } {
            return true;
        }
    }
    false
}

struct Candidate {
    session_id: String,
    path: PathBuf,
    mtime: i64,
    project: String,
}

fn session_files(folder: &Path, stat: bool, project: &str) -> Vec<Candidate> {
    let Some(names) = sorted_names(folder) else { return Vec::new() };
    names
        .into_iter()
        .filter_map(|(name, _)| {
            let id = name.strip_suffix(".jsonl")?;
            if !is_uuid(id) {
                return None;
            }
            let path = folder.join(&name);
            let mtime = if stat { epoch_ms(fs::metadata(&path).ok()?.modified().ok()?) } else { 0 };
            Some(Candidate { session_id: id.to_string(), path, mtime, project: project.to_string() })
        })
        .collect()
}

fn page(mut candidates: Vec<Candidate>, limit: usize, offset: usize) -> Vec<SessionInfo> {
    candidates.sort_by(|a, b| b.mtime.cmp(&a.mtime).then_with(|| b.session_id.cmp(&a.session_id)));
    let cap = if limit > 0 { limit } else { usize::MAX };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut skipped = 0;
    for candidate in &candidates {
        if out.len() >= cap {
            break;
        }
        let Some(info) = read_session(candidate) else { continue };
        if !seen.insert(info.session_id.clone()) {
            continue;
        }
        if skipped < offset {
            skipped += 1;
            continue;
        }
        out.push(info);
    }
    out
}

fn every(candidates: Vec<Candidate>) -> Vec<SessionInfo> {
    let mut rows: Vec<SessionInfo> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for candidate in &candidates {
        let Some(info) = read_session(candidate) else { continue };
        match index.get(&info.session_id) {
            Some(&at) => {
                if info.last_modified > rows[at].last_modified {
                    rows[at] = info;
                }
            }
            None => {
                index.insert(info.session_id.clone(), rows.len());
                rows.push(info);
            }
        }
    }
    rows.sort_by(|a, b| b.last_modified.cmp(&a.last_modified).then_with(|| b.session_id.cmp(&a.session_id)));
    rows
}

fn read_session(candidate: &Candidate) -> Option<SessionInfo> {
    let edges = read_edges(&candidate.path)?;
    if let Some(next) = continued_in(&edges.tail)
        && continuation_exists(&candidate.path, &next)
    {
        return None;
    }
    let file_title = if last_field(&edges.tail, "customTitle").is_none() { title_file(&candidate.path, &candidate.session_id) } else { None };
    let mut info = session_info(&candidate.session_id, &edges, Some(&candidate.project), file_title)?;
    if let Some(cwd) = relocated_cwd(&edges.tail).or_else(|| first_json_field(&edges.head, "cwd"))
        && moved_elsewhere(&cwd, &candidate.project)
    {
        return None;
    }
    if candidate.mtime != 0 {
        info.last_modified = candidate.mtime;
    }
    Some(info)
}

struct Edges {
    mtime: i64,
    size: u64,
    head: String,
    tail: String,
}

fn read_up_to(file: &mut fs::File, buffer: &mut [u8], at: u64) -> Option<usize> {
    file.seek(SeekFrom::Start(at)).ok()?;
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    Some(filled)
}

fn read_edges(path: &Path) -> Option<Edges> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut file = fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut buffer = vec![0u8; EDGE_BYTES];
    let read = read_up_to(&mut file, &mut buffer, 0)?;
    if read == 0 {
        return None;
    }
    let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
    let start = meta.len().saturating_sub(EDGE_BYTES as u64);
    let tail = if start > 0 {
        let read = read_up_to(&mut file, &mut buffer, start)?;
        String::from_utf8_lossy(&buffer[..read]).into_owned()
    } else {
        head.clone()
    };
    Some(Edges { mtime: epoch_ms(meta.modified().ok()?), size: meta.len(), head, tail })
}

fn continued_in(tail: &str) -> Option<String> {
    if !tail.contains(CONTINUED) {
        return None;
    }
    let mut end = tail.len();
    while end > 0 {
        let start = tail[..end].rfind('\n');
        let line = &tail[start.map_or(0, |at| at + 1)..end];
        let marked = line.contains(CONTINUED);
        let turn = line.contains("\"type\":\"user\"") || line.contains("\"type\":\"assistant\"");
        if (marked || turn)
            && let Ok(value) = json_line(line)
        {
            if marked
                && let Some(object) = value.as_object()
                && object.get("type").and_then(Value::as_str) == Some("continued-in")
                && let Some(id) = object.get("continuedInSessionId").and_then(Value::as_str)
            {
                return is_uuid(id).then(|| id.to_string());
            }
            if turn && real_turn(&value) {
                return None;
            }
        }
        match start {
            Some(at) => end = at,
            None => break,
        }
    }
    None
}

fn real_turn(value: &Value) -> bool {
    if let Some(finished) = finished_answer(value) {
        return finished;
    }
    value.is_object() && user_prompt(value, &mut String::new()).is_some()
}

fn finished_answer(value: &Value) -> Option<bool> {
    let object = value.as_object()?;
    if object.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let api_error = match object.get("isApiErrorMessage") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return None,
    };
    let stop_reason = match object.get("message") {
        None => None,
        Some(Value::Object(message)) => match message.get("stop_reason") {
            None | Some(Value::Null) => None,
            Some(Value::String(reason)) => Some(reason),
            Some(_) => return None,
        },
        Some(_) => return None,
    };
    Some(!api_error && stop_reason.is_some())
}

fn continuation_exists(file: &Path, id: &str) -> bool {
    let target = file.parent().unwrap_or(Path::new("")).join(format!("{id}.jsonl"));
    let Some(edges) = read_edges(&target) else { return false };
    has_parent_mark(&target, &edges)
}

fn has_parent_mark(path: &Path, edges: &Edges) -> bool {
    let mark = std::str::from_utf8(PARENT_MARK).unwrap_or_default();
    if edges.head.contains(mark) || edges.tail.contains(mark) {
        return true;
    }
    if edges.size <= EDGE_BYTES as u64 {
        return false;
    }
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(mut file) = fs::File::open(path) else { return false };
    if !file.metadata().is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let mut buffer = vec![0u8; SCAN_CHUNK + PARENT_MARK.len()];
    let (mut carried, mut offset) = (0usize, 0u64);
    while offset < SCAN_LIMIT {
        let Some(read) = read_up_to(&mut file, &mut buffer[carried..carried + SCAN_CHUNK], offset) else { return false };
        if read == 0 {
            return false;
        }
        let end = carried + read;
        if buffer[..end].windows(PARENT_MARK.len()).any(|window| window == PARENT_MARK) {
            return true;
        }
        carried = PARENT_MARK.len().min(end);
        buffer.copy_within(end - carried..end, 0);
        offset += read as u64;
    }
    true
}

fn title_file(file: &Path, id: &str) -> Option<String> {
    let path = file.parent()?.join(id).join("custom-title.json");
    let bytes = fs::read(path).ok()?;
    let value: Value = codebot_bridge::line_json::parse_value(&bytes).ok()?;
    let title = clean_title(value.as_object()?.get("customTitle")?.as_str()?);
    (!title.is_empty()).then_some(title)
}

fn clean_title(title: &str) -> String {
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\u{2028}\u{2029}]+").unwrap());
    let spaced = FORMAT.replace_all(js_trim(title), " ");
    let kept: String = spaced
        .chars()
        .filter(|&c| !matches!(c, '\u{00}'..='\u{1F}' | '\u{7F}'..='\u{9F}'))
        .take(TITLE_CODE_POINTS)
        .collect();
    js_trim(&kept).to_string()
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.is_empty())
}

fn session_info(id: &str, edges: &Edges, project: Option<&str>, file_title: Option<String>) -> Option<SessionInfo> {
    let first_line = edges.head.split('\n').next().unwrap_or_default();
    if first_line.contains("\"isSidechain\":true") || first_line.contains("\"isSidechain\": true") {
        return None;
    }
    let (head, tail) = (edges.head.as_str(), edges.tail.as_str());
    let custom_title = non_empty(last_field(tail, "customTitle"))
        .or_else(|| non_empty(file_title))
        .or_else(|| non_empty(last_field(head, "customTitle")))
        .or_else(|| non_empty(last_field(tail, "aiTitle")))
        .or_else(|| non_empty(last_field(head, "aiTitle")));
    let first_prompt = non_empty(Some(first_prompt(head)));
    let created_at = non_empty(first_field(head, "timestamp")).and_then(|time| parse_iso_ms(&time));
    let summary = custom_title
        .clone()
        .or_else(|| non_empty(last_field(tail, "lastPrompt")))
        .or_else(|| non_empty(last_field(tail, "summary")))
        .or_else(|| first_prompt.clone())
        .or_else(|| non_empty(Some(media_summary(head))))?;
    let git_branch = non_empty(last_field(tail, "gitBranch")).or_else(|| non_empty(first_field(head, "gitBranch")));
    let cwd = non_empty(relocated_cwd(tail))
        .or_else(|| non_empty(first_field(head, "cwd")))
        .or_else(|| non_empty(project.map(str::to_string)));
    let tag = tail
        .split('\n')
        .rfind(|line| line.contains("\"type\":\"tag\"") && line.contains("\"tag\":\""))
        .and_then(|line| non_empty(last_field(line, "tag")));
    Some(SessionInfo {
        session_id: id.to_string(),
        summary,
        last_modified: edges.mtime,
        file_size: edges.size,
        custom_title,
        first_prompt,
        git_branch,
        cwd,
        tag,
        created_at,
    })
}

fn field_patterns(key: &str) -> [String; 2] {
    [format!("\"{key}\":\""), format!("\"{key}\": \"")]
}

fn string_end(bytes: &[u8], start: usize) -> (Option<usize>, usize) {
    let mut at = start;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return (Some(at), at),
            _ => at += 1,
        }
    }
    (None, at)
}

fn last_field(text: &str, key: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut best: Option<(usize, String)> = None;
    for pattern in field_patterns(key) {
        let mut from = 0;
        while let Some(found) = text.get(from..).and_then(|rest| rest.find(&pattern)) {
            let at = from + found;
            let start = at + pattern.len();
            let (end, stop) = string_end(bytes, start);
            if let Some(end) = end
                && best.as_ref().is_none_or(|(known, _)| at > *known)
            {
                best = Some((at, unescape(&text[start..end])));
            }
            from = stop + 1;
        }
    }
    best.map(|(_, value)| value)
}

fn first_field(text: &str, key: &str) -> Option<String> {
    for pattern in field_patterns(key) {
        let Some(at) = text.find(&pattern) else { continue };
        let start = at + pattern.len();
        if let (Some(end), _) = string_end(text.as_bytes(), start) {
            return Some(unescape(&text[start..end]));
        }
    }
    None
}

fn unescape(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    decode_json_string(raw).unwrap_or_else(|| raw.to_string())
}

fn decode_json_string(raw: &str) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let unit = match chars.next()? {
                    '"' => 0x22,
                    '\\' => 0x5C,
                    '/' => 0x2F,
                    'b' => 0x08,
                    'f' => 0x0C,
                    'n' => 0x0A,
                    'r' => 0x0D,
                    't' => 0x09,
                    'u' => {
                        let hex: String = chars.by_ref().take(4).collect();
                        if hex.len() != 4 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            return None;
                        }
                        u16::from_str_radix(&hex, 16).ok()?
                    }
                    _ => return None,
                };
                units.push(unit);
            }
            '"' => return None,
            c if (c as u32) < 0x20 => return None,
            c => {
                let mut buffer = [0u16; 2];
                units.extend_from_slice(c.encode_utf16(&mut buffer));
            }
        }
    }
    Some(String::from_utf16_lossy(&units))
}

/// One transcript line as `JSON.parse` reads it: Claude Code writes a lone surrogate escape for text cut inside an
/// emoji, which is read as U+FFFD (serde_json alone refuses the whole line).
pub(crate) fn json_line(line: &str) -> Result<Value, serde_json::Error> {
    codebot_bridge::line_json::parse_value(line.as_bytes())
}

fn relocated_cwd(tail: &str) -> Option<String> {
    let mut end = tail.len();
    while end > 0 {
        let start = tail[..end].rfind('\n');
        let line = &tail[start.map_or(0, |at| at + 1)..end];
        if line.contains("\"relocatedCwd\":")
            && line.contains("\"type\":\"relocated\"")
            && let Ok(Value::Object(object)) = json_line(line)
            && object.get("type").and_then(Value::as_str) == Some("relocated")
            && let Some(cwd) = object.get("relocatedCwd").and_then(Value::as_str)
        {
            return Some(cwd.to_string());
        }
        match start {
            Some(at) => end = at,
            None => break,
        }
    }
    None
}

fn first_json_field(head: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\":");
    head.split('\n').filter(|line| line.contains(&pattern)).find_map(|line| match json_line(line) {
        Ok(Value::Object(object)) => object.get(key).and_then(Value::as_str).map(str::to_string),
        _ => None,
    })
}

fn user_line(line: &str) -> bool {
    (line.contains("\"type\":\"user\"") || line.contains("\"type\": \"user\""))
        && !line.contains("\"tool_result\"")
        && !line.contains("\"isMeta\":true")
        && !line.contains("\"isMeta\": true")
}

fn first_prompt(head: &str) -> String {
    let mut fallback = String::new();
    for line in head.split('\n') {
        if !user_line(line) || line.contains("\"isCompactSummary\":true") || line.contains("\"isCompactSummary\": true") {
            continue;
        }
        let Ok(value) = json_line(line) else { continue };
        if let Some(prompt) = user_prompt(&value, &mut fallback) {
            return prompt;
        }
    }
    fallback
}

fn falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64().is_none_or(|n| n == 0.0 || n.is_nan()),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

fn user_prompt(value: &Value, fallback: &mut String) -> Option<String> {
    static COMMAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<command-name>([^\n\r\u{2028}\u{2029}]*?)</command-name>").unwrap());
    static BASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<bash-input>(.*?)</bash-input>").unwrap());
    static NOT_TYPED: LazyLock<Regex> = LazyLock::new(|| {
        let space = r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";
        Regex::new(&format!(r"^(?:[{space}]*<[a-z][A-Za-z0-9_-]*[{space}>]|\[Request interrupted by user[^\]]*\])")).unwrap()
    });
    if value.get("type").and_then(Value::as_str) != Some("user")
        || value.get("isMeta") == Some(&Value::Bool(true))
        || value.get("isCompactSummary") == Some(&Value::Bool(true))
    {
        return None;
    }
    let message = value.get("message").filter(|message| !falsy(message))?;
    let mut texts: Vec<&str> = Vec::new();
    match message.get("content") {
        Some(Value::String(text)) => texts.push(text),
        Some(Value::Array(parts)) => {
            for part in parts {
                if falsy(part) || !(part.is_object() || part.is_array()) {
                    continue;
                }
                match part.get("type").and_then(Value::as_str) {
                    Some("tool_result") => return None,
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            texts.push(text);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    for text in texts {
        let flat = pasted_bodies(text).replace('\n', " ");
        let shown = js_trim(&flat);
        if shown.is_empty() {
            continue;
        }
        if let Some(found) = COMMAND.captures(shown) {
            if fallback.is_empty() {
                *fallback = found[1].to_string();
            }
            continue;
        }
        if let Some(found) = BASH.captures(shown) {
            return Some(format!("! {}", js_trim(&found[1])));
        }
        if NOT_TYPED.is_match(shown) {
            continue;
        }
        if shown.encode_utf16().count() > PROMPT_UNITS {
            return Some(format!("{}…", js_trim(&utf16_cut(shown, PROMPT_UNITS))));
        }
        return Some(shown.to_string());
    }
    None
}

fn utf16_cut(text: &str, units: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for c in text.chars() {
        used += c.len_utf16();
        if used > units {
            break;
        }
        out.push(c);
    }
    out
}

fn pasted_bodies(text: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    let bytes = text.as_bytes();
    let mut parts: Vec<(bool, &str)> = Vec::new();
    let (mut done, mut from) = (0usize, 0usize);
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(OPEN)) {
        let open = from + found;
        let id_at = open + OPEN.len();
        let id = text.get(id_at..id_at + 4).filter(|id| id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        let Some(id) = id.filter(|_| bytes.get(id_at + 4..id_at + 7) == Some(b"\">\n".as_slice())) else {
            from = id_at;
            continue;
        };
        let body = id_at + 7;
        let close = format!("</pasted_content id=\"{id}\">");
        let Some(close_at) = text.get(body - 1..).and_then(|rest| rest.find(&format!("\n{close}"))).map(|at| body + at) else {
            break;
        };
        let mut before = open;
        for _ in 0..2 {
            if before > done && bytes[before - 1] == b'\n' {
                before -= 1;
            } else {
                break;
            }
        }
        if before > done {
            parts.push((true, &text[done..before]));
        }
        done = close_at + close.len();
        for _ in 0..2 {
            if bytes.get(done) == Some(&b'\n') {
                done += 1;
            }
        }
        parts.push((false, if close_at - 1 > body { &text[body..close_at - 1] } else { "" }));
        from = done;
    }
    if done < text.len() {
        parts.push((true, &text[done..]));
    }
    if parts.len() == 1 && parts[0].0 {
        return text.to_string();
    }
    parts.into_iter().map(|(_, part)| part).collect()
}

fn media_summary(head: &str) -> String {
    for line in head.split('\n').filter(|line| user_line(line)) {
        if line.contains("\"type\":\"image\"") || line.contains("\"type\": \"image\"") {
            return "Image".into();
        }
        if line.contains("\"type\":\"document\"") || line.contains("\"type\": \"document\"") {
            return "Document".into();
        }
    }
    String::new()
}

fn moved_elsewhere(cwd: &str, project: &str) -> bool {
    let fold = folds_case();
    if !other_path_same_name(cwd, project, fold) || special_path(cwd) || special_path(project) || unsafe_text(cwd) || unsafe_text(project) {
        return false;
    }
    let Some(real_cwd) = real_path(Path::new(cwd)).map(on_mac_nfc) else { return false };
    let real_project = real_path(Path::new(project)).map_or_else(|| on_mac_nfc(project.to_string()), on_mac_nfc);
    if network_path(&real_cwd) || network_path(&real_project) {
        return false;
    }
    other_path_same_name(&real_cwd, &real_project, fold)
}

fn other_path_same_name(left: &str, right: &str, fold: bool) -> bool {
    let (left, right) = (on_mac_nfc(left.to_string()), on_mac_nfc(right.to_string()));
    let folded = |text: String| if fold { text.to_lowercase() } else { text };
    if folded(sanitize_path(&left)) != folded(sanitize_path(&right)) {
        return false;
    }
    folded(left.replace('\\', "/")) != folded(right.replace('\\', "/"))
}

fn segment_fold(segment: &str) -> String {
    segment
        .chars()
        .filter(|c| !matches!(c, '\u{200C}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{206A}'..='\u{206F}' | '\u{FEFF}'))
        .collect::<String>()
        .to_uppercase()
        .to_lowercase()
}

fn walk_segments<'a>(path: &'a str, mut stop: impl FnMut(&[&'a str]) -> bool) -> (Vec<&'a str>, bool) {
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => continue,
            ".." => {
                kept.pop();
                continue;
            }
            _ => kept.push(segment),
        }
        if stop(&kept) {
            return (kept, true);
        }
    }
    (kept, false)
}

fn starts_two_separators(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && matches!(bytes[0], b'\\' | b'/') && matches!(bytes[1], b'\\' | b'/')
}

fn question_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 4 && matches!(bytes[0], b'\\' | b'/') && &bytes[1..3] == b"??" && matches!(bytes[3], b'\\' | b'/')
}

fn nt_object_path(path: &str) -> bool {
    if question_root(path) {
        return true;
    }
    if !path.contains("??") || starts_two_separators(path) || !path.starts_with(['\\', '/']) {
        return false;
    }
    let mut kept: Vec<&str> = Vec::new();
    for segment in path.split(['\\', '/']) {
        match segment {
            "" | "." => {}
            ".." => {
                kept.pop();
            }
            _ => kept.push(segment),
        }
    }
    kept.first() == Some(&"??") && (kept.len() > 1 || path.ends_with(['\\', '/']))
}

fn unc_path(path: &str) -> bool {
    static WSL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[\\/]{2}wsl(?:\$|\.localhost)[\\/]([^\\/]*)").unwrap());
    static DOTS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\.{0,2}[. ]*$").unwrap());
    if !(starts_two_separators(path) || nt_object_path(path)) {
        return false;
    }
    !WSL.captures(path).is_some_and(|found| !DOTS.is_match(found.get(1).map_or("", |m| m.as_str())))
}

fn automount_path(path: &str) -> bool {
    path.starts_with('/')
        && walk_segments(path, |kept| {
            (kept.len() == 2 && segment_fold(kept[0]) == "net")
                || (kept.len() == 3 && segment_fold(kept[0]) == "network" && segment_fold(kept[1]) == "servers")
        })
        .1
}

fn net_root(path: &str) -> bool {
    path.starts_with('/') && {
        let (kept, _) = walk_segments(path, |_| false);
        kept.len() == 1 && kept[0].to_lowercase() == "net"
    }
}

fn network_root(path: &str) -> bool {
    path.starts_with('/') && walk_segments(path, |kept| kept.len() == 1 && kept[0].to_lowercase() == "network").1
}

fn mac_special_root(path: &str) -> bool {
    static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)/\.(?:vol|file|nofollow|resolve)(?:/|$)").unwrap());
    static ROOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^\.(?:vol|file|nofollow|resolve)$").unwrap());
    MENTION.is_match(path) && path.starts_with('/') && walk_segments(path, |kept| kept.len() == 1 && ROOT.is_match(kept[0])).1
}

fn special_path(path: &str) -> bool {
    static DEVICE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[\\/](GLOBAL\?\?|GLOBALROOT|DosDevices|Device)[\\/]").unwrap());
    let bytes = path.as_bytes();
    let device_root = bytes.len() >= 4 && starts_two_separators(path) && matches!(bytes[2], b'?' | b'.') && matches!(bytes[3], b'\\' | b'/');
    unc_path(path)
        || automount_path(path)
        || net_root(path)
        || device_root
        || nt_object_path(path)
        || DEVICE.is_match(path)
        || mac_special_root(path)
        || network_root(path)
}

fn unsafe_text(path: &str) -> bool {
    static PARENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|[\\/])\.\.([\\/]|$)").unwrap());
    PARENT.is_match(path) || unc_path(path) || automount_path(path) || net_root(path)
}

fn network_path(path: &str) -> bool {
    unc_path(path) || automount_path(path) || net_root(path) || network_root(path) || mac_special_root(path)
}

pub fn parse_iso_ms(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    };
    let (year, rest) = match bytes.first() {
        Some(b'+' | b'-') => {
            let value = number(1..7)?;
            (if bytes[0] == b'-' { -value } else { value }, 7)
        }
        _ => (number(0..4)?, 4),
    };
    if bytes.get(rest) != Some(&b'-') || bytes.get(rest + 3) != Some(&b'-') {
        return None;
    }
    let (month, day) = (number(rest + 1..rest + 3)?, number(rest + 4..rest + 6)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut at = rest + 6;
    if at == bytes.len() {
        return Some(days * 86_400_000);
    }
    if !matches!(bytes[at], b'T' | b't' | b' ') {
        return None;
    }
    let hour = number(at + 1..at + 3)?;
    if bytes.get(at + 3) != Some(&b':') {
        return None;
    }
    let minute = number(at + 4..at + 6)?;
    at += 6;
    let (mut second, mut millis) = (0, 0);
    if bytes.get(at) == Some(&b':') {
        second = number(at + 1..at + 3)?;
        at += 3;
        if bytes.get(at) == Some(&b'.') {
            let digits = bytes[at + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == 0 {
                return None;
            }
            let fraction = &text[at + 1..at + 1 + digits.min(3)];
            millis = format!("{fraction:0<3}").parse().ok()?;
            at += 1 + digits;
        }
    }
    if hour > 24 || minute > 59 || second > 59 || (hour == 24 && (minute > 0 || second > 0 || millis > 0)) {
        return None;
    }
    let offset_minutes = match bytes.get(at) {
        Some(b'Z' | b'z') if at + 1 == bytes.len() => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let hours = number(at + 1..at + 3)?;
            let minutes = match bytes.get(at + 3) {
                Some(b':') if at + 6 == bytes.len() => number(at + 4..at + 6)?,
                Some(_) if at + 5 == bytes.len() => number(at + 3..at + 5)?,
                _ => return None,
            };
            let total = hours * 60 + minutes;
            if sign == b'+' { total } else { -total }
        }
        _ => return None,
    };
    Some(((days * 24 + hour) * 60 + minute - offset_minutes) * 60_000 + second * 1000 + millis)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

const SAVED_CHAT_TITLE_UNITS: usize = 400;

fn short_saved_text(value: Option<&str>) -> Option<String> {
    let text = value?.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    if text.encode_utf16().count() <= SAVED_CHAT_TITLE_UNITS {
        return Some(text);
    }
    let mut out = String::new();
    let mut units = 0;
    for character in text.chars() {
        units += character.len_utf16();
        if units > SAVED_CHAT_TITLE_UNITS - 1 {
            break;
        }
        out.push(character);
    }
    out.push('\u{2026}');
    Some(out)
}

pub fn saved_chats(config: &Path, home: &Path, cwd: &str, limit: usize) -> Value {
    let config = config.to_string_lossy().into_owned();
    let place = SessionPlace::new(Some(&config), &home.to_string_lossy(), None);
    let rows: Vec<Value> = list_sessions(&place, cwd, limit, 0)
        .into_iter()
        .filter_map(|info| {
            let first_prompt = short_saved_text(info.first_prompt.as_deref());
            let title = short_saved_text(info.custom_title.as_deref())
                .or_else(|| short_saved_text(Some(&info.summary)))
                .or_else(|| first_prompt.clone())?;
            Some(serde_json::json!({
                "sessionId": info.session_id,
                "title": title,
                "firstPrompt": first_prompt,
                "updatedAt": info.last_modified,
                "createdAt": info.created_at,
                "gitBranch": short_saved_text(info.git_branch.as_deref()),
            }))
        })
        .collect();
    Value::Array(rows)
}

pub fn saved_chat_history(config: &Path, cwd: &str, session_id: &str) -> Value {
    let Some(path) = crate::history_scan::find_transcript(session_id, Some(cwd), Some(config), None) else {
        return Value::Array(Vec::new());
    };
    let Ok(text) = fs::read_to_string(&path) else {
        return Value::Array(Vec::new());
    };
    let rows: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| {
            matches!(row.get("type").and_then(Value::as_str), Some("user" | "assistant"))
                && row.get("isSidechain") != Some(&Value::Bool(true))
                && row.get("isMeta") != Some(&Value::Bool(true))
                && row.get("message").is_some_and(Value::is_object)
                && row.get("uuid").and_then(Value::as_str).is_some()
        })
        .collect();
    let messages: Vec<crate::history::SessionMessage<'_>> = rows
        .iter()
        .map(|row| crate::history::SessionMessage {
            kind: row.get("type").and_then(Value::as_str).unwrap_or_default(),
            uuid: row.get("uuid").and_then(Value::as_str).unwrap_or_default(),
            message: &row["message"],
            timestamp: row.get("timestamp").and_then(Value::as_str),
        })
        .collect();
    Value::Array(crate::history::history_fragments(&messages, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_parse_like_javascript() {
        let cases = [
            ("2026-01-02T03:04:05.678Z", Some(1_767_323_045_678)),
            ("2026-01-02T03:04:05Z", Some(1_767_323_045_000)),
            ("2026-01-02T03:04:05.1Z", Some(1_767_323_045_100)),
            ("2026-01-02T03:04:05.123456Z", Some(1_767_323_045_123)),
            ("2026-01-02T03:04:05.678+02:00", Some(1_767_315_845_678)),
            ("2026-01-02T03:04:05.678-0130", Some(1_767_328_445_678)),
            ("2026-01-02", Some(1_767_312_000_000)),
            ("2026-01-02T03:04Z", Some(1_767_323_040_000)),
            ("2026-01-02 03:04:05Z", Some(1_767_323_045_000)),
            ("+002026-01-02T03:04:05Z", Some(1_767_323_045_000)),
            ("2026-02-30T00:00:00Z", Some(1_772_409_600_000)),
            ("2026-01-02T24:00:00Z", Some(1_767_398_400_000)),
            ("2026-01-02T03:04:05.678z", Some(1_767_323_045_678)),
            ("2026-1-2T03:04:05Z", None),
            ("2026-01-02T03:04:05", None),
            ("x", None),
        ];
        for (text, want) in cases {
            assert_eq!(parse_iso_ms(text), want, "{text}");
        }
    }

    /// Claude Code writes a prompt cut inside an emoji as a lone surrogate escape (`JSON.stringify`); `JSON.parse` reads
    /// the line, so the summary reads it too (with U+FFFD) instead of skipping it.
    #[test]
    fn transcript_lines_with_a_lone_surrogate_are_read() {
        let head = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Plan \\ud83c\"}}\n";
        assert_eq!(first_prompt(head), "Plan \u{FFFD}");
        let head = "{\"type\":\"summary\",\"cwd\":\"/x/\\udc00y\"}\n";
        assert_eq!(first_json_field(head, "cwd").as_deref(), Some("/x/\u{FFFD}y"));
        let tail = "{\"type\":\"relocated\",\"relocatedCwd\":\"/new \\ud83d\"}";
        assert_eq!(relocated_cwd(tail).as_deref(), Some("/new \u{FFFD}"));
    }

    #[test]
    fn folder_names_follow_the_cli() {
        assert_eq!(sanitize_path("/a b/c😀"), "-a-b-c--");
        let long = format!("/{}", "x".repeat(250));
        assert_eq!(project_dir_name(&long), format!("-{}-v734pd", "x".repeat(199)));
        assert_eq!(base36(0), "0");
        assert_eq!(base36(2_147_483_648), "zik0zk");
        assert_eq!(js_hash("abc"), 96_354);
    }

    #[test]
    fn pasted_blocks_show_their_bodies() {
        let text = "before\n\n<pasted_content id=\"ab12\">\nthe body\n</pasted_content id=\"ab12\">\n\nafter";
        assert_eq!(pasted_bodies(text), "beforethe bodyafter");
        assert_eq!(pasted_bodies("<pasted_content id=\"ab12\">\n\n</pasted_content id=\"ab12\">"), "");
        let upper = "<pasted_content id=\"XY12\">\nx\n</pasted_content id=\"XY12\">";
        assert_eq!(pasted_bodies(upper), upper);
        assert_eq!(pasted_bodies("plain"), "plain");
    }

    #[test]
    fn special_paths_are_known() {
        for path in ["//server/share", r"\\server\share", "/net/host/x", "/Network/Servers/x/y", "/net", "//?/C:/x", r"\??\C:\x", "/GLOBAL??/x", "/.vol/1/2", "/Network/x"] {
            assert!(special_path(path), "{path}");
        }
        for path in ["/Users/x/project", "/tmp/a", "//wsl$/Ubuntu/home", "/netx/y", "C:/x"] {
            assert!(!special_path(path), "{path}");
        }
        assert!(unsafe_text("/a/../b"));
        assert!(!unsafe_text("/a/b..c"));
    }
}
