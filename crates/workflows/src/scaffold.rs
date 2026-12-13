//! Project template and file map. Port of `src/backend/projects/project-scaffold.ts`,
//! `src/backend/projects/project-file-map.ts`, `src/main/project-scaffold-preference-store.ts` and
//! `packages/contracts/src/ipc-project-scaffold.ts` (codebot/main commit b5c922ff3).
//!
//! - `resources/project-template` (`CLAUDE.md` and `.claude/`) is copied into a project folder that has no `CLAUDE.md`
//!   and no `.claude`; a new agent folder outside a project gets only `.claude/`. The copy never replaces a file,
//!   skips links and stops at 5,000 files or 64 MB.
//! - `.claude/docs/file-map.md` is written in the folder; the app replaces only a map that it wrote.
//! - Both switches are on by default ([`ScaffoldSetting::default`]).
//!
//! The functions are blocking (std::fs): call them from `spawn_blocking` or a thread, as the TS code forks them.
//! The template files themselves live in `resources/project-template` and arrive with the merge of codebot/main.
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

pub const PROJECT_FILE_MAP_PATH: &str = ".claude/docs/file-map.md";
pub const PROJECT_TEMPLATE_FOLDER_MAX_LENGTH: usize = 4096;
/// The preference file in the user data folder (`PROJECT_SCAFFOLD_PREFERENCE_FILE`).
pub const PREFERENCE_FILE: &str = "codebot-project-scaffold-v1.json";
/// Folder name of the bundled template, beside the other Tauri resources.
pub const BUNDLED_TEMPLATE_DIR: &str = "project-template";

const TEMPLATE_INSTRUCTIONS_FILE: &str = "CLAUDE.md";
const TEMPLATE_FOLDER: &str = ".claude";
const TEMPLATE_FILE_LIMIT: usize = 5_000;
const TEMPLATE_BYTE_LIMIT: u64 = 64 * 1024 * 1024;

/// `ProjectScaffoldSetting`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldSetting {
    pub template_copy: bool,
    /// Empty: use the bundled template.
    pub template_folder: String,
    pub file_map: bool,
}

impl Default for ScaffoldSetting {
    /// `DEFAULT_PROJECT_SCAFFOLD`: both switches on.
    fn default() -> Self {
        Self { template_copy: true, template_folder: String::new(), file_map: true }
    }
}

impl ScaffoldSetting {
    /// `decodeProjectScaffoldSetting` (the folder is trimmed).
    pub fn decode(value: &Value) -> Result<Self, String> {
        let invalid = || "Invalid project scaffold setting.".to_owned();
        let object = value.as_object().ok_or_else(invalid)?;
        let template_copy = object.get("templateCopy").and_then(Value::as_bool).ok_or_else(invalid)?;
        let folder = object.get("templateFolder").and_then(Value::as_str).ok_or_else(invalid)?;
        let file_map = object.get("fileMap").and_then(Value::as_bool).ok_or_else(invalid)?;
        if crate::js_len(folder) > PROJECT_TEMPLATE_FOLDER_MAX_LENGTH {
            return Err(invalid());
        }
        Ok(Self { template_copy, template_folder: crate::graph::js_trim(folder).to_owned(), file_map })
    }

    pub fn to_value(&self) -> Value {
        json!({ "templateCopy": self.template_copy, "templateFolder": self.template_folder, "fileMap": self.file_map })
    }

    /// The saved file (`{ "version": 1, ... }`). A missing, unreadable or invalid file gives the defaults.
    pub fn load(path: &Path) -> Self {
        let parsed: Option<Value> = fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok());
        parsed
            .filter(|value| value.get("version") == Some(&json!(1)))
            .and_then(|value| Self::decode(&value).ok())
            .unwrap_or_default()
    }

    /// `projectScaffoldControl.set`: a changed template folder must be usable. Writes the file atomically.
    pub fn save(&self, path: &Path, current: &Self) -> Result<(), String> {
        if self.template_folder != current.template_folder {
            check_template_folder(&self.template_folder)?;
        }
        let mut value = self.to_value();
        value["version"] = json!(1);
        let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
        write_atomically(path, &text).map_err(|e| e.to_string())
    }
}

/// What a copy is for: a project folder gets `CLAUDE.md` and `.claude/`; an agent folder only `.claude/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Project,
    AgentFolder,
}

/// The result of one copy.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CopyReport {
    pub files: usize,
    pub bytes: u64,
    /// Files and folders that were already there and so left alone.
    pub kept: usize,
    pub capped: bool,
    pub entries: Vec<String>,
    /// Why nothing was copied, when so.
    pub skipped: Option<&'static str>,
}

fn write_atomically(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = fs::File::create(&temp).and_then(|mut file| file.write_all(text.as_bytes())).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn entry_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_folder(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_dir())
}

/// A real folder: a link to a folder does not count (`lstat`).
fn is_real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn home_folder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(fs::canonicalize(&home).unwrap_or_else(|_| PathBuf::from(home)))
}

fn clean(path: PathBuf) -> PathBuf {
    // Windows canonical paths start with `\\?\`; the comparison below needs plain ones on both sides.
    PathBuf::from(crate::project_service::strip_verbatim(&path.to_string_lossy()))
}

/// The path with the links of its longest existing part resolved (the rest may not exist yet), cleaned.
fn resolve_through_links(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(real) = fs::canonicalize(base) {
            return clean(rest.iter().rev().fold(real, |joined, part| joined.join(part)));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                base = parent;
            }
            _ => return clean(path.to_path_buf()),
        }
    }
}

/// `usableTemplateFolder`: an absolute folder that is not the home folder, a parent of it or a disk root, and that has
/// a `CLAUDE.md` or a `.claude` folder.
fn usable_template_folder_in(folder: &str, home: Option<&Path>) -> bool {
    let path = Path::new(folder);
    if !path.is_absolute() || !is_folder(path) {
        return false;
    }
    let Ok(real) = fs::canonicalize(path).map(clean) else { return false };
    if real.parent().is_none() {
        return false;
    }
    // `real` is the resolved path, so resolve home too (macOS temp and home folders sit behind symbolic links).
    if home.is_some_and(|home| resolve_through_links(home).starts_with(&real)) {
        return false;
    }
    fs::metadata(real.join(TEMPLATE_INSTRUCTIONS_FILE)).is_ok_and(|m| m.is_file()) || is_real_folder(&real.join(TEMPLATE_FOLDER))
}

/// `checkTemplateFolder`: empty means the bundled template.
pub fn check_template_folder(folder: &str) -> Result<(), String> {
    if folder.is_empty() || usable_template_folder_in(folder, home_folder().as_deref()) {
        return Ok(());
    }
    Err(TEMPLATE_FOLDER_INVALID.to_owned())
}

/// `error.team.projectTemplateFolderInvalid`.
pub const TEMPLATE_FOLDER_INVALID: &str = "Use the full path of a folder on the server that has CLAUDE.md or a .claude folder. The home folder and the disk root are not permitted.";

/// The bundled template inside the app resources (`<resource_dir>/project-template`), when it is there.
pub fn bundled_template(resource_dir: &Path) -> Option<PathBuf> {
    let folder = resource_dir.join(BUNDLED_TEMPLATE_DIR);
    is_folder(&folder).then_some(folder)
}

fn copy_new_file(from: &Path, to: &Path, copied: &mut CopyReport) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if copied.bytes + meta.len() > TEMPLATE_BYTE_LIMIT {
        copied.capped = true;
        return Ok(());
    }
    // `create_new` is COPYFILE_EXCL: a file that exists, or appears during the copy, is never replaced.
    let mut target = match fs::OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            copied.kept += 1;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let mut source = fs::File::open(from)?;
    io::copy(&mut source, &mut target)?;
    drop(target);
    let _ = fs::set_permissions(to, meta.permissions());
    copied.files += 1;
    copied.bytes += meta.len();
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, copied: &mut CopyReport) -> io::Result<()> {
    if entry_exists(to) && !is_real_folder(to) {
        copied.kept += 1;
        return Ok(());
    }
    fs::create_dir_all(to)?;
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(from)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if copied.files >= TEMPLATE_FILE_LIMIT || copied.capped {
            copied.capped = true;
            return Ok(());
        }
        let kind = entry.file_type()?; // does not follow links: links are skipped
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        if kind.is_dir() {
            copy_tree(&source, &target, copied)?;
        } else if kind.is_file() {
            copy_new_file(&source, &target, copied)?;
        }
    }
    Ok(())
}

fn template_folder(settings: &ScaffoldSetting, bundled: Option<&Path>) -> Option<PathBuf> {
    if settings.template_folder.is_empty() {
        return bundled.filter(|b| is_folder(b)).map(Path::to_path_buf);
    }
    usable_template_folder_in(&settings.template_folder, home_folder().as_deref()).then(|| PathBuf::from(&settings.template_folder))
}

static COPY_LOCK: Mutex<()> = Mutex::new(());

/// `copyProjectTemplate`: copies the template into `folder` when the switch is on, the template is usable and the folder
/// has no `CLAUDE.md` and no `.claude`. Never replaces a file. Copies are one at a time, so a second call for the same
/// folder finds the first one's files and stops. Errors are returned (the TS code logs them and goes on).
pub fn copy_project_template(folder: &Path, target: Target, settings: &ScaffoldSetting, bundled: Option<&Path>) -> io::Result<CopyReport> {
    let mut report = CopyReport::default();
    if !settings.template_copy {
        report.skipped = Some("the template switch is off");
        return Ok(report);
    }
    let Some(template) = template_folder(settings, bundled) else {
        report.skipped = Some("the template folder is missing or not usable");
        return Ok(report);
    };
    let _guard = COPY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !is_real_folder(folder) {
        report.skipped = Some("the folder is not a folder");
        return Ok(report);
    }
    if entry_exists(&folder.join(TEMPLATE_INSTRUCTIONS_FILE)) || entry_exists(&folder.join(TEMPLATE_FOLDER)) {
        report.skipped = Some("the folder already has a CLAUDE.md or .claude");
        return Ok(report);
    }
    let instructions = template.join(TEMPLATE_INSTRUCTIONS_FILE);
    if target == Target::Project && fs::symlink_metadata(&instructions).is_ok_and(|m| m.is_file()) {
        copy_new_file(&instructions, &folder.join(TEMPLATE_INSTRUCTIONS_FILE), &mut report)?;
        report.entries.push(TEMPLATE_INSTRUCTIONS_FILE.to_owned());
    }
    if is_real_folder(&template.join(TEMPLATE_FOLDER)) {
        copy_tree(&template.join(TEMPLATE_FOLDER), &folder.join(TEMPLATE_FOLDER), &mut report)?;
        report.entries.push(format!("{TEMPLATE_FOLDER}/"));
    }
    Ok(report)
}

const CODE_PROJECT_MARKERS: &[&str] = &[
    ".git", "package.json", "Cargo.toml", "go.mod", "pyproject.toml", "requirements.txt", "Gemfile", "pom.xml", "build.gradle",
    "build.gradle.kts", "composer.json", "CMakeLists.txt", "Makefile", "deno.json", "Package.swift", "mix.exs",
];

fn is_code_project(folder: &Path) -> bool {
    CODE_PROJECT_MARKERS.iter().any(|marker| entry_exists(&folder.join(marker)))
}

/// `prepareFileMap`: writes or refreshes the map. A project folder always gets one; an agent folder only when it holds
/// code. Returns true when a map written by the app is in the folder.
pub fn prepare_file_map(folder: &Path, target: Target, settings: &ScaffoldSetting) -> bool {
    if !settings.file_map || (target != Target::Project && !is_code_project(folder)) {
        return false;
    }
    refresh_file_map(folder)
}

/// `fileMapMentioned`: the folder's `CLAUDE.md` already tells where the map is.
pub fn file_map_mentioned(folder: &Path) -> bool {
    fs::read_to_string(folder.join(TEMPLATE_INSTRUCTIONS_FILE)).is_ok_and(|text| text.contains("file-map.md"))
}

/// `fileMapNote`: the line sent to the agent.
pub fn file_map_note(folder: &Path) -> String {
    format!(
        "A short file map of this folder is in {}. Read it first to find files. CodeBot rewrites it when files change, so do not edit it; it can be up to 10 minutes old.",
        folder.join(PROJECT_FILE_MAP_PATH).display()
    )
}

// ---- file map ----

const FILE_MAP_REFRESH: Duration = Duration::from_secs(10 * 60);
const MAP_CHARACTERS: usize = 16_000;
const SCAN_ENTRIES: usize = 20_000;
const SCAN_DEPTH: usize = 12;
const FILES_PER_FOLDER: usize = 12;
const HEAD_BYTES: usize = 4_096;
const DESCRIPTION_CHARACTERS: usize = 110;
const DESCRIBED_FILES: usize = 600;
const MAP_TITLE: &str = "# File map";
const MAP_OWNER_LINE: &str = "CodeBot writes this file. Do not edit it: the app replaces it when files change.";

const SKIPPED_FOLDERS: &[&str] = &[
    ".git", ".hg", ".svn", "node_modules", "dist", "build", "out", ".next", ".nuxt", ".turbo", ".cache", ".parcel-cache",
    ".codebot-build", "coverage", "target", "__pycache__", ".venv", "venv", ".tox", "Pods", "DerivedData", ".gradle", ".idea",
];
const SKIPPED_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];
const IMPORTANT_FILES: &[&str] = &[
    "README.md", "CLAUDE.md", "AGENTS.md", "package.json", "Cargo.toml", "go.mod", "pyproject.toml", "index.ts", "index.tsx",
    "index.js", "main.ts", "main.py", "main.go", "lib.rs", "main.rs", "mod.rs", "__init__.py", "app.ts", "app.tsx",
];
const CODE_EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".rs", ".go", ".rb", ".java", ".kt", ".swift", ".c", ".h", ".cc", ".cpp",
    ".hpp", ".cs", ".php", ".sh",
];

#[derive(Clone)]
struct IgnoreRule {
    base: String,
    pattern: Regex,
    negated: bool,
    folder_only: bool,
}

#[derive(Default)]
struct MapFolder {
    name: String,
    path: String,
    folders: Vec<MapFolder>,
    files: Vec<String>,
    total: usize,
    summarized: bool,
}

struct ScanState {
    entries: usize,
    stopped: bool,
}

/// `globSource`: a gitignore glob as regular expression text.
fn glob_source(glob: &str) -> String {
    let chars: Vec<char> = glob.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        match c {
            '*' if chars.get(index + 1) == Some(&'*') => {
                let slash = chars.get(index + 2) == Some(&'/');
                out.push_str(if slash { "(?:.*/)?" } else { ".*" });
                index += if slash { 2 } else { 1 };
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => match chars[index + 1..].iter().position(|&x| x == ']') {
                None => out.push_str("\\["),
                Some(offset) => {
                    let end = index + 1 + offset;
                    let inner: String = chars[index + 1..end].iter().collect();
                    let inner = inner.strip_prefix('!').map_or_else(|| inner.clone(), |rest| format!("^{rest}"));
                    out.push('[');
                    out.push_str(&inner.replace('\\', "\\\\"));
                    out.push(']');
                    index = end;
                }
            },
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
        index += 1;
    }
    out
}

fn ignore_rule(line: &str, base: &str) -> Option<IgnoreRule> {
    let stripped = line.trim_end();
    // A trailing space after a backslash is part of the name.
    let mut text = if stripped.ends_with('\\') && stripped.len() < line.len() { format!("{stripped} ") } else { stripped.to_owned() };
    if text.is_empty() || text.starts_with('#') {
        return None;
    }
    let negated = text.starts_with('!');
    if negated {
        text.remove(0);
    }
    let folder_only = text.ends_with('/');
    if folder_only {
        text = text.trim_end_matches('/').to_owned();
    }
    let anchored = text.contains('/');
    let text = text.strip_prefix('/').unwrap_or(&text);
    let mut unescaped = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        let next = if c == '\\' { chars.next() } else { None };
        unescaped.push(next.unwrap_or(c));
    }
    if unescaped.is_empty() {
        return None;
    }
    let body = glob_source(&unescaped);
    let pattern = Regex::new(&if anchored { format!("^{body}$") } else { format!("(?:^|/){body}$") }).ok()?;
    Some(IgnoreRule { base: base.to_owned(), pattern, negated, folder_only })
}

fn read_ignore_rules(folder: &Path, base: &str) -> Vec<IgnoreRule> {
    fs::read_to_string(folder.join(".gitignore"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| ignore_rule(line, base))
        .collect()
}

fn ignored(rules: &[IgnoreRule], path: &str, folder: bool) -> bool {
    let mut result = false;
    for rule in rules {
        if rule.folder_only && !folder {
            continue;
        }
        if !rule.base.is_empty() && !path.starts_with(&format!("{}/", rule.base)) {
            continue;
        }
        let local = if rule.base.is_empty() { path } else { &path[rule.base.len() + 1..] };
        if rule.pattern.is_match(local) {
            result = !rule.negated;
        }
    }
    result
}

/// `localeCompare` approximation: letters without case first, then lowercase before uppercase.
fn locale_order(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_lowercase().cmp(&right.to_lowercase()).then_with(|| right.cmp(left))
}

fn scan_folder(root: &Path, path: &str, name: &str, depth: usize, inherited: &[IgnoreRule], state: &mut ScanState) -> MapFolder {
    let mut node = MapFolder { name: name.to_owned(), path: path.to_owned(), ..MapFolder::default() };
    let absolute = if path.is_empty() { root.to_path_buf() } else { root.join(path) };
    let mut rules: Vec<IgnoreRule> = inherited.to_vec();
    rules.extend(read_ignore_rules(&absolute, path));
    let mut entries: Vec<(String, fs::FileType)> = fs::read_dir(&absolute)
        .map(|dir| dir.flatten().filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?))).collect())
        .unwrap_or_default();
    entries.sort_by(|a, b| locale_order(&a.0, &b.0));
    for (entry_name, kind) in entries {
        if state.entries >= SCAN_ENTRIES {
            state.stopped = true;
            break;
        }
        state.entries += 1;
        let child = if path.is_empty() { entry_name.clone() } else { format!("{path}/{entry_name}") };
        if kind.is_dir() {
            if SKIPPED_FOLDERS.contains(&entry_name.as_str()) || ignored(&rules, &child, true) {
                continue;
            }
            let hidden = entry_name.starts_with('.');
            let mut folder = if depth >= SCAN_DEPTH {
                MapFolder { name: entry_name.clone(), path: child.clone(), summarized: true, ..MapFolder::default() }
            } else {
                scan_folder(root, &child, &entry_name, depth + 1, &rules, state)
            };
            folder.summarized |= hidden;
            node.total += folder.total;
            node.folders.push(folder);
        } else if kind.is_file() {
            if SKIPPED_FILES.contains(&entry_name.as_str()) || ignored(&rules, &child, false) {
                continue;
            }
            node.files.push(entry_name);
            node.total += 1;
        }
    }
    node
}

fn importance(name: &str) -> usize {
    IMPORTANT_FILES.iter().position(|f| *f == name).unwrap_or(IMPORTANT_FILES.len())
}

fn short_text(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > DESCRIPTION_CHARACTERS {
        format!("{}…", flat.chars().take(DESCRIPTION_CHARACTERS - 1).collect::<String>())
    } else {
        flat
    }
}

fn pattern(cell: &'static OnceLock<Regex>, text: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(text).expect("valid pattern"))
}

fn comment_description(head: &str) -> Option<String> {
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static STAR: OnceLock<Regex> = OnceLock::new();
    static MARK: OnceLock<Regex> = OnceLock::new();
    static NOISE: OnceLock<Regex> = OnceLock::new();
    let lines: Vec<String> = if let Some(block) = pattern(&BLOCK, r"(?s)^\s*/\*\*?(.*?)\*/").captures(head) {
        let star = pattern(&STAR, r"^\s*\*\s?");
        block[1].split('\n').map(|line| star.replace(line, "").into_owned()).collect()
    } else {
        let mark = pattern(&MARK, r#"^(?://+|#+|""")\s?"#);
        head.split('\n')
            .take(12)
            .map(str::trim)
            .filter(|line| line.starts_with("//") || line.starts_with('#') || line.starts_with("\"\"\""))
            .map(|line| mark.replace(line, "").into_owned())
            .collect()
    };
    let noise = pattern(&NOISE, r"(?i)^(?:copyright|spdx|license|eslint|prettier|@ts-|biome-ignore|#!|-\*-|use strict|<reference)");
    let text = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && !line.starts_with('@') && !noise.is_match(line))
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then(|| short_text(&text))
}

fn exported_names(head: &str, extension: &str) -> Vec<String> {
    static PY: OnceLock<Regex> = OnceLock::new();
    static GO: OnceLock<Regex> = OnceLock::new();
    static RS: OnceLock<Regex> = OnceLock::new();
    static JS: OnceLock<Regex> = OnceLock::new();
    let regex = match extension {
        ".py" => pattern(&PY, r"(?m)^(?:async\s+)?(?:def|class)\s+([A-Za-z_]\w*)"),
        ".go" => pattern(&GO, r"(?m)^func\s+(?:\([^)]*\)\s*)?([A-Z]\w*)"),
        ".rs" => pattern(&RS, r"(?m)^pub\s+(?:async\s+)?(?:fn|struct|enum|trait|mod)\s+(\w+)"),
        _ => pattern(
            &JS,
            r"(?m)^export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:function\*?|class|const|let|interface|type|enum)\s+([A-Za-z_$][\w$]*)",
        ),
    };
    regex.captures_iter(head).map(|c| c[1].to_owned()).filter(|name| !name.starts_with('_')).collect()
}

fn read_head(path: &Path) -> io::Result<String> {
    let mut buffer = Vec::with_capacity(HEAD_BYTES);
    fs::File::open(path)?.take(HEAD_BYTES as u64).read_to_end(&mut buffer)?;
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

fn describe(path: &Path, name: &str) -> Option<String> {
    static HEADING: OnceLock<Regex> = OnceLock::new();
    let extension = Path::new(name).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default();
    if name == "package.json" {
        let parsed: Value = serde_json::from_str(&fs::read_to_string(path).unwrap_or_else(|_| "{}".to_owned())).ok()?;
        let object = parsed.as_object()?;
        let get = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
        let joined = [get("name"), get("description")].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ");
        let text = short_text(&joined);
        return (!text.is_empty()).then_some(text);
    }
    if extension == ".md" || extension == ".mdx" {
        let head = read_head(path).ok()?;
        return pattern(&HEADING, r"(?m)^#{1,3}\s+(.+)$").captures(&head).map(|c| short_text(&c[1]));
    }
    if !CODE_EXTENSIONS.contains(&extension.as_str()) {
        return None;
    }
    let head = read_head(path).ok()?;
    if let Some(comment) = comment_description(&head) {
        return Some(comment);
    }
    let mut names: Vec<String> = Vec::new();
    for name in exported_names(&head, &extension) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return None;
    }
    let more = if names.len() > 5 { ", …" } else { "" };
    Some(short_text(&format!("exports {}{more}", names.iter().take(5).cloned().collect::<Vec<_>>().join(", "))))
}

fn file_count(count: usize) -> String {
    if count == 1 { "1 file".to_owned() } else { format!("{count} files") }
}

struct MapWriter<'a> {
    root: &'a Path,
    descriptions: HashMap<String, Option<String>>,
}

struct Lines {
    lines: Vec<String>,
    size: usize,
    limit: usize,
}

impl Lines {
    fn add(&mut self, line: String) -> bool {
        let length = crate::js_len(&line);
        if self.size + length + 1 > self.limit {
            return false;
        }
        self.size += length + 1;
        self.lines.push(line);
        true
    }
}

impl MapWriter<'_> {
    fn description(&mut self, path: &str, name: &str) -> Option<String> {
        if let Some(known) = self.descriptions.get(path) {
            return known.clone();
        }
        let text = if self.descriptions.len() < DESCRIBED_FILES { describe(&self.root.join(path), name) } else { None };
        self.descriptions.insert(path.to_owned(), text.clone());
        text
    }

    fn walk(&mut self, folder: &MapFolder, depth: usize, depth_limit: usize, out: &mut Lines) -> bool {
        let indent = "  ".repeat(depth);
        for child in &folder.folders {
            if child.total == 0 {
                continue;
            }
            let expand = !child.summarized && depth + 1 < depth_limit;
            if !out.add(format!("{indent}- `{}/` ({})", child.name, file_count(child.total))) {
                return false;
            }
            if expand && !self.walk(child, depth + 1, depth_limit, out) {
                return false;
            }
        }
        let mut files: Vec<&String> = folder.files.iter().collect();
        files.sort_by(|a, b| importance(a).cmp(&importance(b)).then_with(|| locale_order(a, b)));
        for name in files.iter().take(FILES_PER_FOLDER) {
            let path = if folder.path.is_empty() { (*name).clone() } else { format!("{}/{name}", folder.path) };
            let text = self.description(&path, name).map(|d| format!(": {d}")).unwrap_or_default();
            if !out.add(format!("{indent}- `{name}`{text}")) {
                return false;
            }
        }
        if files.len() > FILES_PER_FOLDER && !out.add(format!("{indent}- … {} more", file_count(files.len() - FILES_PER_FOLDER))) {
            return false;
        }
        true
    }

    fn render(&mut self, tree: &MapFolder, depth_limit: usize, limit: usize) -> Vec<String> {
        let mut out = Lines { lines: Vec::new(), size: 0, limit };
        if !self.walk(tree, 0, depth_limit, &mut out) {
            out.lines.push("- … (the map stops here: size limit)".to_owned());
        }
        out.lines
    }
}

fn build_map(root: &Path) -> String {
    let mut state = ScanState { entries: 0, stopped: false };
    let tree = scan_folder(root, "", "", 0, &[], &mut state);
    let mut header = vec![
        MAP_TITLE.to_owned(),
        String::new(),
        MAP_OWNER_LINE.to_owned(),
        "Each folder shows its file count. Each file shows its first heading, doc comment or exports.".to_owned(),
        "Folders that start with a dot, and very deep folders, show only their file count.".to_owned(),
    ];
    if state.stopped {
        header.push(format!("The scan stopped after {SCAN_ENTRIES} entries, so some folders are missing."));
    }
    header.push(String::new());
    let budget = MAP_CHARACTERS.saturating_sub(crate::js_len(&header.join("\n")));
    let mut writer = MapWriter { root, descriptions: HashMap::new() };
    let mut body = Vec::new();
    for depth_limit in (1..=6).rev() {
        body = writer.render(&tree, depth_limit, budget);
        if !body.last().is_some_and(|line| line.starts_with("- … (the map stops here")) {
            break;
        }
    }
    header.extend(body);
    format!("{}\n", header.join("\n"))
}

fn written_by_app(text: &str) -> bool {
    text.starts_with(&format!("{MAP_TITLE}\n\n{MAP_OWNER_LINE}\n"))
}

fn read_map_head(path: &Path) -> Option<String> {
    read_head(path).ok()
}

fn rewrite_map(root: &Path) -> io::Result<()> {
    let path = root.join(PROJECT_FILE_MAP_PATH);
    let text = build_map(root);
    let current = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if current.as_deref() == Some(text.as_str()) || current.as_deref().is_some_and(|c| !written_by_app(c)) {
        return Ok(());
    }
    write_atomically(&path, &text)
}

type RefreshState = (HashMap<PathBuf, SystemTime>, HashSet<PathBuf>);

fn state() -> &'static Mutex<RefreshState> {
    static STATE: OnceLock<Mutex<RefreshState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new((HashMap::new(), HashSet::new())))
}

/// `startRefresh`: one rewrite at a time per folder; a caller that finds one running does not start another.
fn start_refresh(root: &Path) {
    {
        let mut guard = state().lock().unwrap_or_else(|p| p.into_inner());
        if !guard.1.insert(root.to_path_buf()) {
            return;
        }
        guard.0.insert(root.to_path_buf(), SystemTime::now());
    }
    let _ = rewrite_map(root); // the TS code logs a warning; the map is a help, never an error for the caller
    state().lock().unwrap_or_else(|p| p.into_inner()).1.remove(root);
}

/// `refreshFileMap`: writes the map when there is none (waits for it), and rewrites one the app wrote when it is older
/// than 10 minutes (in a thread, without waiting). A map the app did not write is never touched. Returns true when a
/// map written by the app is in the folder.
pub fn refresh_file_map(root: &Path) -> bool {
    let path = root.join(PROJECT_FILE_MAP_PATH);
    let Ok(written) = fs::metadata(&path) else {
        start_refresh(root);
        return read_map_head(&path).is_some_and(|head| written_by_app(&head));
    };
    if !read_map_head(&path).is_some_and(|head| written_by_app(&head)) {
        return false;
    }
    let modified = written.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let last = state().lock().unwrap_or_else(|p| p.into_inner()).0.get(root).copied().map_or(modified, |at| at.max(modified));
    if SystemTime::now().duration_since(last).unwrap_or_default() >= FILE_MAP_REFRESH {
        let root = root.to_path_buf();
        std::thread::spawn(move || start_refresh(&root));
    }
    true
}

// ---- the app's source (`setProjectScaffoldSource`) ----

struct Source {
    settings_path: PathBuf,
    bundled: Option<PathBuf>,
}

static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

/// `setProjectScaffoldSource`: the settings file of the app and the bundled template. Before it is called the
/// defaults apply and there is no bundled template, as in TypeScript.
pub fn set_source(settings_path: PathBuf, bundled: Option<PathBuf>) {
    *SOURCE.lock().unwrap_or_else(|p| p.into_inner()) = Some(Source { settings_path, bundled });
}

/// The settings now (the file is read at each call, so a change of the Server settings shows at once).
pub fn current_settings() -> ScaffoldSetting {
    match SOURCE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        Some(source) => ScaffoldSetting::load(&source.settings_path),
        None => ScaffoldSetting::default(),
    }
}

fn source_parts() -> (ScaffoldSetting, Option<PathBuf>) {
    let guard = SOURCE.lock().unwrap_or_else(|p| p.into_inner());
    match guard.as_ref() {
        Some(source) => (ScaffoldSetting::load(&source.settings_path), source.bundled.clone()),
        None => (ScaffoldSetting::default(), None),
    }
}

/// `copyProjectTemplate(folder, target)` with the source of the app.
pub fn copy_template(folder: &Path, target: Target) -> io::Result<CopyReport> {
    let (settings, bundled) = source_parts();
    copy_project_template(folder, target, &settings, bundled.as_deref())
}

/// `prepareFileMap(folder, target)` with the source of the app.
pub fn prepare_map(folder: &Path, target: Target) -> bool {
    prepare_file_map(folder, target, &current_settings())
}

/// What `#workingFolderParams` adds to the params of a thread (`{ fileMapNote?, configIsolatedRoots? }`): copies the
/// template into a project's main folder, writes the file map, and tells the agent of it unless the Claude CLI reads
/// the folder's `CLAUDE.md` that names it. `project_folder` is the main folder of the agent's project, if any (the
/// folder then is a project, else the agent's own folder); `cwd` is the working directory of the agent. `own_folder_hidden`
/// is `agentProjectContext(agent.id) !== null && cwd !== agent.workspacePath`.
pub struct WorkingFolder<'a> {
    pub workspace_path: &'a Path,
    pub cwd: &'a Path,
    pub project_main_folder: Option<&'a Path>,
    /// `client.provider === "claude" && !lockEnforced(agent)`.
    pub claude_reads_instructions: bool,
    /// `client.turnContext === true`.
    pub turn_context: bool,
}

pub struct WorkingFolderParams {
    pub file_map_note: Option<String>,
    pub config_isolated_roots: Option<Vec<String>>,
    pub error: Option<String>,
}

pub fn working_folder_params(input: &WorkingFolder) -> WorkingFolderParams {
    let (folder, target) = match input.project_main_folder {
        Some(main) => (main, Target::Project),
        None => (input.workspace_path, Target::AgentFolder),
    };
    let mut error = None;
    if target == Target::Project
        && let Err(failure) = copy_template(folder, target)
    {
        error = Some(failure.to_string());
    }
    let mapped = prepare_map(folder, target);
    let cli_reads = input.claude_reads_instructions && folder == input.cwd;
    let noted = mapped && input.turn_context && !(cli_reads && file_map_mentioned(folder));
    let own_folder_hidden = input.project_main_folder.is_some() && input.cwd != input.workspace_path;
    WorkingFolderParams {
        file_map_note: noted.then(|| file_map_note(folder)),
        config_isolated_roots: own_folder_hidden.then(|| vec![input.workspace_path.to_string_lossy().into_owned()]),
        error,
    }
}

/// `refreshAgentFileMap(agent)`: the file map of the agent's folder, before a turn starts.
pub fn refresh_agent_file_map(workspace_path: &Path, project_main_folder: Option<&Path>) {
    let (folder, target) = match project_main_folder {
        Some(main) => (main, Target::Project),
        None => (workspace_path, Target::AgentFolder),
    };
    prepare_map(folder, target);
}

/// True for a relative path without `..` parts (a helper for callers that join user text to a folder).
pub fn is_plain_relative(path: &Path) -> bool {
    path.components().all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the temp dir (run with TMPDIR=<OBC>/data/rf to keep tests inside the finish folder).
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("scaffold-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn template(root: &Path) -> PathBuf {
        let template = root.join("template");
        put(&template.join("CLAUDE.md"), "Read .claude/docs/file-map.md\n");
        put(&template.join(".claude/docs/overview.md"), "# Overview\n");
        put(&template.join(".claude/skills/a/SKILL.md"), "skill\n");
        template
    }

    #[test]
    fn defaults_are_on_and_decode_like_ts() {
        let setting = ScaffoldSetting::default();
        assert!(setting.template_copy && setting.file_map && setting.template_folder.is_empty());
        let decoded = ScaffoldSetting::decode(&json!({"templateCopy": false, "templateFolder": "  /x  ", "fileMap": true})).unwrap();
        assert_eq!(decoded, ScaffoldSetting { template_copy: false, template_folder: "/x".into(), file_map: true });
        assert!(ScaffoldSetting::decode(&json!({"templateCopy": 1})).is_err());
        let long = "a".repeat(PROJECT_TEMPLATE_FOLDER_MAX_LENGTH + 1);
        assert!(ScaffoldSetting::decode(&json!({"templateCopy": true, "templateFolder": long, "fileMap": true})).is_err());
        let root = scratch("prefs");
        assert_eq!(ScaffoldSetting::load(&root.join("none.json")), setting);
        let file = root.join(PREFERENCE_FILE);
        ScaffoldSetting { template_copy: false, ..setting.clone() }.save(&file, &setting).unwrap();
        assert!(!ScaffoldSetting::load(&file).template_copy);
    }

    #[test]
    fn project_copy_adds_files_and_never_replaces() {
        let root = scratch("copy");
        let template = template(&root);
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let settings = ScaffoldSetting::default();
        let report = copy_project_template(&project, Target::Project, &settings, Some(&template)).unwrap();
        assert_eq!(report.files, 3);
        assert_eq!(report.entries, ["CLAUDE.md", ".claude/"]);
        assert!(project.join(".claude/skills/a/SKILL.md").is_file());
        // a second run does nothing: the folder now has CLAUDE.md and .claude
        let again = copy_project_template(&project, Target::Project, &settings, Some(&template)).unwrap();
        assert_eq!(again.files, 0);
        assert!(again.skipped.is_some());
        // a folder with its own CLAUDE.md is left alone
        let own = root.join("own");
        put(&own.join("CLAUDE.md"), "mine");
        copy_project_template(&own, Target::Project, &settings, Some(&template)).unwrap();
        assert_eq!(fs::read_to_string(own.join("CLAUDE.md")).unwrap(), "mine");
        assert!(!own.join(".claude").exists());
        // an agent folder gets .claude only
        let agent = root.join("agent");
        fs::create_dir_all(&agent).unwrap();
        copy_project_template(&agent, Target::AgentFolder, &settings, Some(&template)).unwrap();
        assert!(!agent.join("CLAUDE.md").exists() && agent.join(".claude/docs/overview.md").is_file());
        // switch off: nothing
        let off = root.join("off");
        fs::create_dir_all(&off).unwrap();
        let none = copy_project_template(&off, Target::Project, &ScaffoldSetting { template_copy: false, ..settings }, Some(&template)).unwrap();
        assert_eq!(none.files, 0);
        assert!(!off.join(".claude").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_skips_links_and_keeps_existing_files() {
        let root = scratch("links");
        let template = template(&root);
        std::os::unix::fs::symlink("/etc/hosts", template.join(".claude/link.md")).unwrap();
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        copy_project_template(&project, Target::Project, &ScaffoldSetting::default(), Some(&template)).unwrap();
        assert!(!project.join(".claude/link.md").exists());
        // a file already there in a folder without CLAUDE.md/.claude is kept by copy_new_file
        let mut report = CopyReport::default();
        put(&root.join("exists.txt"), "old");
        put(&root.join("new.txt"), "new");
        copy_new_file(&root.join("new.txt"), &root.join("exists.txt"), &mut report).unwrap();
        assert_eq!((report.kept, fs::read_to_string(root.join("exists.txt")).unwrap().as_str()), (1, "old"));
    }

    #[test]
    fn template_folder_rules() {
        let root = scratch("rules");
        let template = template(&root);
        let template = template.to_string_lossy();
        assert!(usable_template_folder_in(&template, Some(&root.join("home"))));
        // home itself, a parent of home, and a relative path are refused
        assert!(!usable_template_folder_in(&template, Some(Path::new(&*template))));
        assert!(!usable_template_folder_in(&template, Some(&root.join("template/inner"))));
        assert!(!usable_template_folder_in("relative/folder", None));
        // a folder with neither CLAUDE.md nor .claude is refused
        let plain = root.join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(!usable_template_folder_in(&plain.to_string_lossy(), None));
        assert!(check_template_folder("").is_ok());
    }

    #[test]
    fn file_map_is_written_refreshed_and_never_replaces_a_foreign_file() {
        let root = scratch("map");
        put(&root.join("README.md"), "# My project\n");
        put(&root.join("src/main.rs"), "// The entry point.\nfn main() {}\n");
        put(&root.join("src/util.py"), "def helper():\n    pass\n");
        put(&root.join("package.json"), r#"{"name":"demo","description":"A demo"}"#);
        put(&root.join(".gitignore"), "ignored/\n*.log\n");
        put(&root.join("ignored/x.txt"), "x");
        put(&root.join("debug.log"), "x");
        put(&root.join("node_modules/pkg/index.js"), "x");
        let settings = ScaffoldSetting::default();
        assert!(prepare_file_map(&root, Target::Project, &settings));
        let map = fs::read_to_string(root.join(PROJECT_FILE_MAP_PATH)).unwrap();
        assert!(written_by_app(&map));
        assert!(map.contains("- `README.md`: My project"), "{map}");
        assert!(map.contains("- `package.json`: demo: A demo"), "{map}");
        assert!(map.contains("- `src/` (2 files)"), "{map}");
        assert!(map.contains("  - `main.rs`: The entry point."), "{map}");
        assert!(map.contains("  - `util.py`: exports helper"), "{map}");
        assert!(!map.contains("ignored") && !map.contains("debug.log") && !map.contains("node_modules"), "{map}");
        // a fresh map is not rewritten for 10 minutes, but is reported as present
        put(&root.join("later.md"), "# Later\n");
        assert!(refresh_file_map(&root));
        assert!(!fs::read_to_string(root.join(PROJECT_FILE_MAP_PATH)).unwrap().contains("later.md"));
        // a map the app did not write is never touched
        let foreign = scratch("foreign");
        put(&foreign.join(PROJECT_FILE_MAP_PATH), "my own notes");
        assert!(!refresh_file_map(&foreign));
        assert_eq!(fs::read_to_string(foreign.join(PROJECT_FILE_MAP_PATH)).unwrap(), "my own notes");
        // switch off, and an agent folder without code
        let plain = scratch("plain");
        assert!(!prepare_file_map(&plain, Target::AgentFolder, &settings));
        assert!(!prepare_file_map(&root, Target::Project, &ScaffoldSetting { file_map: false, ..settings }));
        assert!(file_map_note(&root).contains(".claude/docs/file-map.md"));
    }

    /// `#workingFolderParams`: the source of the app, the copy for a project, the map and the note.
    #[test]
    fn working_folder_params_follow_the_source_and_the_note_rules() {
        let root = scratch("working");
        let template = template(&root);
        set_source(root.join(PREFERENCE_FILE), Some(template));
        // agent folder with code: a map, a note, no copy
        let agent = scratch("working-agent");
        put(&agent.join("package.json"), "{}");
        let input = WorkingFolder { workspace_path: &agent, cwd: &agent, project_main_folder: None, claude_reads_instructions: false, turn_context: true };
        let out = working_folder_params(&input);
        assert!(out.file_map_note.is_some_and(|note| note.contains("file-map.md")) && out.config_isolated_roots.is_none(), "{:?}", out.error);
        assert!(!agent.join(".claude/skills").exists());
        // without turn context there is no note, but the map is written
        let quiet = working_folder_params(&WorkingFolder { turn_context: false, ..input });
        assert!(quiet.file_map_note.is_none() && agent.join(PROJECT_FILE_MAP_PATH).is_file());
        // a project: the template is copied, the CLI reads the CLAUDE.md that names the map, so no note
        let project = scratch("working-project");
        let own = scratch("working-own");
        let input = WorkingFolder { workspace_path: &own, cwd: &project, project_main_folder: Some(&project), claude_reads_instructions: true, turn_context: true };
        let out = working_folder_params(&input);
        assert!(project.join("CLAUDE.md").is_file() && project.join(".claude/skills/a/SKILL.md").is_file());
        assert!(out.file_map_note.is_none(), "the CLI reads CLAUDE.md, which names the map");
        assert_eq!(out.config_isolated_roots, Some(vec![own.to_string_lossy().into_owned()]));
        // the switch off: nothing is copied or written
        ScaffoldSetting { template_copy: false, file_map: false, ..ScaffoldSetting::default() }.save(&root.join(PREFERENCE_FILE), &ScaffoldSetting::default()).unwrap();
        let other = scratch("working-off");
        let out = working_folder_params(&WorkingFolder { workspace_path: &own, cwd: &other, project_main_folder: Some(&other), claude_reads_instructions: false, turn_context: true });
        assert!(out.file_map_note.is_none() && !other.join("CLAUDE.md").exists() && !other.join(PROJECT_FILE_MAP_PATH).exists());
        set_source(PathBuf::new(), None);
    }

    /// The real template of codebot/main, when `PROJECT_TEMPLATE_FIXTURE` points at a copy of resources/project-template.
    #[test]
    fn real_template_fixture() {
        let Some(fixture) = std::env::var_os("PROJECT_TEMPLATE_FIXTURE").map(PathBuf::from) else { return };
        let project = scratch("real");
        let report = copy_project_template(&project, Target::Project, &ScaffoldSetting::default(), Some(&fixture)).unwrap();
        assert!(!report.capped, "{report:?}");
        assert!(report.files > 100 && project.join("CLAUDE.md").is_file() && project.join(".claude").is_dir(), "{report:?}");
        assert!(prepare_file_map(&project, Target::Project, &ScaffoldSetting::default()));
        let map = fs::read_to_string(project.join(PROJECT_FILE_MAP_PATH)).unwrap();
        assert!(map.contains("`CLAUDE.md`") && map.len() <= MAP_CHARACTERS + 100, "{} chars", map.len());
    }
}
