//! Port of src/backend/projects/project-file-map.ts (from the current app): writes `.claude/docs/file-map.md`
//! for a project folder. It keeps the TypeScript ignore matcher on purpose (a small `.gitignore` subset,
//! not the full `ignore` crate rules) so the output is the same text.
use crate::files::{locale_compare, write_atomic};
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub const PROJECT_FILE_MAP_PATH: &str = ".claude/docs/file-map.md";
pub const FILE_MAP_REFRESH: Duration = Duration::from_secs(10 * 60);
const MAP_CHARACTERS: usize = 16_000;
const SCAN_ENTRIES: usize = 20_000;
const SCAN_DEPTH: usize = 12;
const FILES_PER_FOLDER: usize = 12;
const HEAD_BYTES: usize = 4_096;
const DESCRIPTION_CHARACTERS: usize = 110;
const DESCRIBED_FILES: usize = 600;

const SKIPPED_FOLDERS: [&str; 22] = [
    ".git", ".hg", ".svn", "node_modules", "dist", "build", "out", ".next", ".nuxt", ".turbo", ".cache", ".parcel-cache",
    ".codebot-build", "coverage", "target", "__pycache__", ".venv", "venv", ".tox", "Pods", "DerivedData", ".gradle",
];
const SKIPPED_FILES: [&str; 2] = [".DS_Store", "Thumbs.db"];
const IMPORTANT_FILES: [&str; 19] = [
    "README.md", "CLAUDE.md", "AGENTS.md", "package.json", "Cargo.toml", "go.mod", "pyproject.toml", "index.ts", "index.tsx",
    "index.js", "main.ts", "main.py", "main.go", "lib.rs", "main.rs", "mod.rs", "__init__.py", "app.ts", "app.tsx",
];
const CODE_EXTENSIONS: [&str; 21] = [
    ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py", ".rs", ".go", ".rb", ".java", ".kt", ".swift", ".c", ".h", ".cc",
    ".cpp", ".hpp", ".cs", ".php", ".sh",
];

struct IgnoreRule {
    base: String,
    pattern: Regex,
    negated: bool,
    folder_only: bool,
}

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

fn len16(text: &str) -> usize {
    text.encode_utf16().count()
}

fn glob_source(glob: &str) -> String {
    let chars: Vec<char> = glob.chars().collect();
    let mut source = String::new();
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '*' {
            if chars.get(index + 1) == Some(&'*') {
                let slash = chars.get(index + 2) == Some(&'/');
                source.push_str(if slash { "(?:.*/)?" } else { ".*" });
                index += if slash { 2 } else { 1 };
            } else {
                source.push_str("[^/]*");
            }
        } else if c == '?' {
            source.push_str("[^/]");
        } else if c == '[' {
            match chars[index + 1..].iter().position(|&x| x == ']') {
                None => source.push_str("\\["),
                Some(offset) => {
                    let end = index + 1 + offset;
                    let inner: String = chars[index + 1..end].iter().collect();
                    let inner = match inner.strip_prefix('!') {
                        Some(rest) => format!("^{rest}"),
                        None => inner,
                    };
                    source.push('[');
                    source.push_str(&inner.replace('\\', "\\\\"));
                    source.push(']');
                    index = end;
                }
            }
        } else if ".+^${}()|\\".contains(c) {
            source.push('\\');
            source.push(c);
        } else {
            source.push(c);
        }
        index += 1;
    }
    source
}

/// `line.replace(/(?<!\\)\s+$/, "")`.
fn trim_unescaped_end(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut start = chars.len();
    while start > 0 && chars[start - 1].is_whitespace() {
        start -= 1;
    }
    for i in start..chars.len() {
        if i == 0 || chars[i - 1] != '\\' {
            return chars[..i].iter().collect();
        }
    }
    line.to_owned()
}

fn ignore_rule(line: &str, base: &str) -> Option<IgnoreRule> {
    let mut text = trim_unescaped_end(line);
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
    if text.starts_with('/') {
        text.remove(0);
    }
    // replace(/\\(.)/g, "$1")
    let mut unescaped = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(next) => unescaped.push(next),
                None => unescaped.push('\\'),
            }
        } else {
            unescaped.push(c);
        }
    }
    if unescaped.is_empty() {
        return None;
    }
    let body = glob_source(&unescaped);
    let pattern = Regex::new(&if anchored { format!("^{body}$") } else { format!("(?:^|/){body}$") }).ok()?;
    Some(IgnoreRule { base: base.to_owned(), pattern, negated, folder_only })
}

fn read_ignore_rules(folder: &Path, base: &str) -> Vec<IgnoreRule> {
    let text = std::fs::read(folder.join(".gitignore")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).filter_map(|line| ignore_rule(line, base)).collect()
}

fn scan_folder(root: &Path, path: &str, name: &str, depth: usize, inherited: &[&IgnoreRule], state: &mut ScanState) -> MapFolder {
    let mut node = MapFolder { name: name.to_owned(), path: path.to_owned(), folders: vec![], files: vec![], total: 0, summarized: false };
    let absolute: PathBuf = if path.is_empty() { root.to_path_buf() } else { root.join(path) };
    let rules = read_ignore_rules(&absolute, path);
    // Inherited rules come first, then this folder's own.
    let combined: Vec<&IgnoreRule> = inherited.iter().copied().chain(rules.iter()).collect();
    let mut entries: Vec<(String, std::fs::FileType)> = std::fs::read_dir(&absolute)
        .map(|rd| rd.filter_map(|e| e.ok()).filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?))).collect())
        .unwrap_or_default();
    entries.sort_by(|a, b| locale_compare(&a.0, &b.0));
    for (entry_name, kind) in entries {
        if state.entries >= SCAN_ENTRIES {
            state.stopped = true;
            break;
        }
        state.entries += 1;
        let child = if path.is_empty() { entry_name.clone() } else { format!("{path}/{entry_name}") };
        if kind.is_dir() {
            if SKIPPED_FOLDERS.contains(&entry_name.as_str()) || ignored(&combined, &child, true) {
                continue;
            }
            let hidden = entry_name.starts_with('.');
            let mut folder = if depth >= SCAN_DEPTH {
                MapFolder { name: entry_name.clone(), path: child.clone(), folders: vec![], files: vec![], total: 0, summarized: true }
            } else {
                scan_folder(root, &child, &entry_name, depth + 1, &combined, state)
            };
            folder.summarized |= hidden;
            node.total += folder.total;
            node.folders.push(folder);
        } else if kind.is_file() {
            if SKIPPED_FILES.contains(&entry_name.as_str()) || ignored(&combined, &child, false) {
                continue;
            }
            node.files.push(entry_name);
            node.total += 1;
        }
    }
    node
}

fn ignored(rules: &[&IgnoreRule], path: &str, folder: bool) -> bool {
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

fn importance(name: &str) -> usize {
    IMPORTANT_FILES.iter().position(|f| *f == name).unwrap_or(IMPORTANT_FILES.len())
}

fn short_text(text: &str) -> String {
    let flat = text.split(char::is_whitespace).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    if len16(&flat) > DESCRIPTION_CHARACTERS {
        let kept: Vec<u16> = flat.encode_utf16().take(DESCRIPTION_CHARACTERS - 1).collect();
        format!("{}…", String::from_utf16_lossy(&kept))
    } else {
        flat
    }
}

const NOISE_PREFIXES: [&str; 11] = ["copyright", "spdx", "license", "eslint", "prettier", "@ts-", "biome-ignore", "#!", "-*-", "use strict", "<reference"];

fn is_noise(line: &str) -> bool {
    let lower = line.to_lowercase();
    NOISE_PREFIXES.iter().any(|p| lower.starts_with(p))
}

fn strip_comment_marker(line: &str) -> String {
    // replace(/^\s*\*\s?/, "")
    let trimmed = line.trim_start();
    match trimmed.strip_prefix('*') {
        Some(rest) => {
            let mut chars = rest.chars();
            match chars.next() {
                Some(c) if c.is_whitespace() => chars.as_str().to_owned(),
                _ => rest.to_owned(),
            }
        }
        None => line.to_owned(),
    }
}

fn comment_description(head: &str) -> Option<String> {
    let trimmed = head.trim_start();
    let block = trimmed.strip_prefix("/*").and_then(|rest| {
        if let Some(star) = rest.strip_prefix('*')
            && let Some(end) = star.find("*/")
        {
            return Some(&star[..end]);
        }
        rest.find("*/").map(|end| &rest[..end])
    });
    let lines: Vec<String> = match block {
        Some(body) => body.split('\n').map(strip_comment_marker).collect(),
        None => head
            .split('\n')
            .take(12)
            .map(str::trim)
            .filter(|l| l.starts_with("//") || l.starts_with('#') || l.starts_with("\"\"\""))
            .map(|l| {
                let rest = if let Some(r) = l.strip_prefix("\"\"\"") {
                    r
                } else if l.starts_with("//") {
                    l.trim_start_matches('/')
                } else {
                    l.trim_start_matches('#')
                };
                let mut chars = rest.chars();
                match chars.next() {
                    Some(c) if c.is_whitespace() => chars.as_str().to_owned(),
                    _ => rest.to_owned(),
                }
            })
            .collect(),
    };
    let text = lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('@') && !is_noise(l)).collect::<Vec<_>>().join(" ");
    if text.is_empty() { None } else { Some(short_text(&text)) }
}

fn exported_names(head: &str, extension: &str) -> Vec<String> {
    let pattern = match extension {
        ".py" => r"(?m)^(?:async\s+)?(?:def|class)\s+([A-Za-z_][A-Za-z0-9_]*)",
        ".go" => r"(?m)^func\s+(?:\([^)]*\)\s*)?([A-Z][A-Za-z0-9_]*)",
        ".rs" => r"(?m)^pub\s+(?:async\s+)?(?:fn|struct|enum|trait|mod)\s+([A-Za-z0-9_]+)",
        _ => r"(?m)^export\s+(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(?:function\*?|class|const|let|interface|type|enum)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
    };
    let regex = Regex::new(pattern).expect("static pattern");
    regex.captures_iter(head).filter_map(|c| c.get(1)).map(|m| m.as_str().to_owned()).filter(|n| !n.starts_with('_')).collect()
}

fn read_head(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(HEAD_BYTES as u64).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn extension_of(name: &str) -> String {
    match name.rfind('.') {
        Some(0) | None => String::new(),
        Some(i) if i == name.len() - 1 => String::new(),
        Some(i) => name[i..].to_lowercase(),
    }
}

fn heading(head: &str) -> Option<String> {
    for line in head.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if !(1..=3).contains(&hashes) {
            continue;
        }
        let rest = &line[hashes..];
        if !rest.starts_with(char::is_whitespace) {
            continue;
        }
        let title = rest.trim_start();
        if !title.is_empty() {
            return Some(title.to_owned());
        }
    }
    None
}

fn describe(path: &Path, name: &str) -> Option<String> {
    let extension = extension_of(name);
    if name == "package.json" {
        let text = std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_else(|_| "{}".to_owned());
        let parsed: Value = serde_json::from_str(&text).ok()?;
        let object = parsed.as_object()?;
        let description = object.get("description").and_then(Value::as_str).unwrap_or("");
        let package = object.get("name").and_then(Value::as_str).unwrap_or("");
        let joined = [package, description].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(": ");
        let short = short_text(&joined);
        return if short.is_empty() { None } else { Some(short) };
    }
    if extension == ".md" || extension == ".mdx" {
        let head = read_head(path).ok()?;
        return heading(&head).map(|h| short_text(&h));
    }
    if !CODE_EXTENSIONS.contains(&extension.as_str()) {
        return None;
    }
    let head = read_head(path).ok()?;
    if let Some(comment) = comment_description(&head) {
        return Some(comment);
    }
    let mut seen = HashSet::new();
    let names: Vec<String> = exported_names(&head, &extension).into_iter().filter(|n| seen.insert(n.clone())).collect();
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

impl MapWriter<'_> {
    fn description(&mut self, path: &str, name: &str) -> Option<String> {
        if let Some(found) = self.descriptions.get(path) {
            return found.clone();
        }
        let text = if self.descriptions.len() < DESCRIBED_FILES { describe(&self.root.join(path), name) } else { None };
        self.descriptions.insert(path.to_owned(), text.clone());
        text
    }

    fn render(&mut self, tree: &MapFolder, depth_limit: usize, limit: usize) -> Vec<String> {
        struct Out {
            lines: Vec<String>,
            size: usize,
            limit: usize,
        }
        impl Out {
            fn add(&mut self, line: String) -> bool {
                let n = len16(&line);
                if self.size + n + 1 > self.limit {
                    return false;
                }
                self.lines.push(line);
                self.size += n + 1;
                true
            }
        }
        fn walk(writer: &mut MapWriter<'_>, out: &mut Out, folder: &MapFolder, depth: usize, depth_limit: usize) -> bool {
            let indent = "  ".repeat(depth);
            for child in &folder.folders {
                if child.total == 0 {
                    continue;
                }
                let expand = !child.summarized && depth + 1 < depth_limit;
                if !out.add(format!("{indent}- `{}/` ({})", child.name, file_count(child.total))) {
                    return false;
                }
                if expand && !walk(writer, out, child, depth + 1, depth_limit) {
                    return false;
                }
            }
            let mut files: Vec<&String> = folder.files.iter().collect();
            files.sort_by(|a, b| importance(a).cmp(&importance(b)).then_with(|| locale_compare(a, b)));
            for name in files.iter().take(FILES_PER_FOLDER) {
                let path = if folder.path.is_empty() { (*name).clone() } else { format!("{}/{name}", folder.path) };
                let description = writer.description(&path, name);
                let line = match description {
                    Some(d) => format!("{indent}- `{name}`: {d}"),
                    None => format!("{indent}- `{name}`"),
                };
                if !out.add(line) {
                    return false;
                }
            }
            if files.len() > FILES_PER_FOLDER && !out.add(format!("{indent}- … {} more", file_count(files.len() - FILES_PER_FOLDER))) {
                return false;
            }
            true
        }
        let mut out = Out { lines: vec![], size: 0, limit };
        let complete = walk(self, &mut out, tree, 0, depth_limit);
        if !complete {
            out.lines.push("- … (the map stops here: size limit)".to_owned());
        }
        out.lines
    }
}

/// `buildMap(root)`: the text of the file map. Blocking.
pub fn build_map(root: &Path) -> String {
    let mut state = ScanState { entries: 0, stopped: false };
    let tree = scan_folder(root, "", "", 0, &[], &mut state);
    let mut header = vec![
        "# File map".to_owned(),
        String::new(),
        "CodeBot writes this file. Do not edit it: the app replaces it when files change.".to_owned(),
        "Each folder shows its file count. Each file shows its first heading, doc comment or exports.".to_owned(),
        "Folders that start with a dot, and very deep folders, show only their file count.".to_owned(),
    ];
    if state.stopped {
        header.push(format!("The scan stopped after {SCAN_ENTRIES} entries, so some folders are missing."));
    }
    header.push(String::new());
    let budget = MAP_CHARACTERS.saturating_sub(len16(&header.join("\n")));
    let mut writer = MapWriter { root, descriptions: HashMap::new() };
    let mut body = Vec::new();
    for depth_limit in (1..=6).rev() {
        body = writer.render(&tree, depth_limit, budget);
        if !body.last().is_some_and(|l| l.starts_with("- … (the map stops here")) {
            break;
        }
    }
    let mut lines = header;
    lines.extend(body);
    format!("{}\n", lines.join("\n"))
}

/// Writes the map when it changed. Returns whether it wrote. Blocking.
pub fn rewrite_map(root: &Path) -> std::io::Result<bool> {
    let path = root.join(PROJECT_FILE_MAP_PATH);
    let text = build_map(root);
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_atomic(&path, text.as_bytes(), None)?;
    Ok(true)
}

/// Refresh bookkeeping (`refreshFileMap` in TS): write when missing, refresh in the background when older than 10 minutes.
#[derive(Default)]
pub struct FileMapRefresher {
    last: Mutex<HashMap<String, Instant>>,
    running: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
}

impl FileMapRefresher {
    /// Returns whether the file exists afterwards.
    pub async fn refresh(&self, root: &str) -> bool {
        let path = Path::new(root).join(PROJECT_FILE_MAP_PATH);
        let written = tokio::fs::metadata(&path).await.ok();
        let Some(written) = written else {
            let owned = root.to_owned();
            self.last.lock().unwrap().insert(root.to_owned(), Instant::now());
            let _ = tokio::task::spawn_blocking(move || rewrite_map(Path::new(&owned))).await;
            return tokio::fs::metadata(&path).await.is_ok();
        };
        let age_of_file = written.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).unwrap_or(Duration::MAX);
        let age_of_run = self.last.lock().unwrap().get(root).map(|t| t.elapsed()).unwrap_or(Duration::MAX);
        if age_of_file.min(age_of_run) >= FILE_MAP_REFRESH {
            let mut running = self.running.lock().unwrap();
            running.retain(|_, handle| !handle.is_finished());
            if !running.contains_key(root) {
                self.last.lock().unwrap().insert(root.to_owned(), Instant::now());
                let owned = root.to_owned();
                running.insert(
                    root.to_owned(),
                    tokio::spawn(async move {
                        let _ = tokio::task::spawn_blocking(move || rewrite_map(Path::new(&owned))).await;
                    }),
                );
            }
        }
        true
    }

    pub fn close(&self) {
        for (_, handle) in self.running.lock().unwrap().drain() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules() {
        let owned: Vec<IgnoreRule> = ["*.log", "build-out/", "!keep.log", "/root-only.txt", "docs/**/gen", "# c"].iter().filter_map(|l| ignore_rule(l, "")).collect();
        let rules: Vec<&IgnoreRule> = owned.iter().collect();
        let check = |p: &str, f: bool| ignored(&rules, p, f);
        assert!(check("a/b.log", false));
        assert!(!check("keep.log", false));
        assert!(check("x/build-out", true));
        assert!(!check("x/build-out", false));
        assert!(check("root-only.txt", false));
        assert!(!check("a/root-only.txt", false));
        assert!(check("docs/a/b/gen", false));
        assert!(check("docs/gen", false));
    }

    #[test]
    fn trailing_space() {
        assert_eq!(trim_unescaped_end("a  "), "a");
        assert_eq!(trim_unescaped_end("a\\ "), "a\\ ");
        assert_eq!(trim_unescaped_end("a\\  "), "a\\ ");
    }

    #[test]
    fn descriptions() {
        assert_eq!(comment_description("/** Does things.\n * More.\n */\nexport const a = 1;").as_deref(), Some("Does things. More."));
        assert_eq!(comment_description("// Hello\n// world\ncode").as_deref(), Some("Hello world"));
        assert_eq!(comment_description("// eslint-disable\ncode"), None);
        assert_eq!(exported_names("export function a() {}\nexport default class B {}\nexport const _x = 1", ".ts"), vec!["a", "B"]);
        assert_eq!(heading("intro\n## Title here\n").as_deref(), Some("Title here"));
    }

    #[test]
    fn builds_a_map() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/deep")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/x")).unwrap();
        std::fs::write(root.join(".gitignore"), "secret.txt\n").unwrap();
        std::fs::write(root.join("secret.txt"), "x").unwrap();
        std::fs::write(root.join("README.md"), "# My project\n").unwrap();
        std::fs::write(root.join("src/main.rs"), "pub fn run() {}\n").unwrap();
        std::fs::write(root.join("src/deep/a.ts"), "// Helper\n").unwrap();
        std::fs::write(root.join("node_modules/x/i.js"), "x").unwrap();
        let map = build_map(root);
        assert!(map.starts_with("# File map\n\nCodeBot writes this file."));
        assert!(map.contains("- `src/` (2 files)\n  - `deep/` (1 file)\n    - `a.ts`: Helper\n  - `main.rs`: exports run\n"), "{map}");
        assert!(map.contains("- `README.md`: My project"));
        assert!(!map.contains("secret.txt") && !map.contains("node_modules"));
        assert!(rewrite_map(root).unwrap());
        // The map then lists its own folder, so it settles after one more write (same as the TS code).
        assert!(rewrite_map(root).unwrap());
        assert!(!rewrite_map(root).unwrap());
    }
}
