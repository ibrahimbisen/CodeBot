//! Port of `src/backend/agent/thread-file-history.ts`: the paths and folders a thread's shell steps touched
//! (`shellReadPaths`, `shellWorkFolders`) and the per-thread history (`ThreadFileHistory`). Paths follow the platform
//! the process runs on (`isAbsolute`, `join`, `homedir` of Node), so the Windows branch accepts drive and UNC paths.
use super::util::{ga, gs};
use crate::js_text::{is_js_space, js_regex};
use crate::thread_registry::OrderedMap;
use fancy_regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

const FILE_LIMIT: usize = 200;
const FOLDER_LIMIT: usize = 50;
const FOLDER_COMMANDS: [&str; 11] = ["cd", "pushd", "ls", "dir", "find", "fd", "tree", "grep", "rg", "Set-Location", "Get-ChildItem"];
const DOUBLE_QUOTE_ESCAPES: [char; 5] = ['$', '`', '"', '\\', '\n'];

fn cached(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| js_regex(pattern, true, false))
}

fn glob(path: &str) -> bool {
    path.chars().any(|c| matches!(c, '*' | '?' | '['))
}

/// `COMMAND_SEPARATOR` of skill-loads.ts: `/&&|\|\||[;|\n]/u`.
pub fn split_commands(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let width = match c {
            '&' if chars.peek().map(|(_, n)| *n) == Some('&') => 2,
            '|' if chars.peek().map(|(_, n)| *n) == Some('|') => 2,
            ';' | '|' | '\n' => 1,
            _ => 0,
        };
        if width > 0 {
            parts.push(&line[start..i]);
            if width == 2 {
                chars.next();
            }
            start = i + width;
        }
    }
    parts.push(&line[start..]);
    parts
}

/// `shownFileCommands(line)`.
pub fn shown_file_commands(line: &str) -> Vec<String> {
    static READ: OnceLock<Regex> = OnceLock::new();
    static SED: OnceLock<Regex> = OnceLock::new();
    let read = cached(&READ, r#"(?:^|[\s;&|('"])(?:cat|sed|head|tail|nl|bat|less|more|awk|type|Get-Content|gc)\s"#);
    let sed = cached(&SED, r#"(?:^|[\s;&|('"])sed\s(?:.*\s)?-(?:[A-Za-z]*i|-in-place)"#);
    split_commands(line)
        .into_iter()
        .filter(|command| read.is_match(command).unwrap_or(false) && !sed.is_match(command).unwrap_or(false))
        .map(|command| command.split('>').next().unwrap_or("").to_string())
        .collect()
}

pub fn is_absolute(path: &str) -> bool {
    if cfg!(windows) {
        let b = path.as_bytes();
        path.starts_with('/') || path.starts_with('\\') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'))
    } else {
        path.starts_with('/')
    }
}

/// `path.join(base, rest)` with the normalisation of Node (`.` and `..` segments, repeated separators).
pub fn join(base: &str, rest: &str) -> String {
    let sep = if cfg!(windows) { '\\' } else { '/' };
    let joined = format!("{base}{sep}{rest}");
    let absolute = joined.starts_with('/') || joined.starts_with('\\');
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split(['/', '\\']).filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            if parts.last().is_some_and(|p| *p != "..") {
                parts.pop();
            } else if !absolute {
                parts.push("..");
            }
        } else {
            parts.push(part);
        }
    }
    let body = parts.join(&sep.to_string());
    if absolute { format!("{sep}{body}") } else if body.is_empty() { ".".into() } else { body }
}

fn expand_home(path: &str, home: &str) -> String {
    for prefix in ["~", "$HOME", "${HOME}"] {
        if let Some(rest) = path.strip_prefix(prefix)
            && rest.starts_with('/') {
                return format!("{home}{rest}");
            }
    }
    path.to_string()
}

fn local_paths(words: &[String], home: &str) -> Vec<String> {
    words.iter().map(|w| expand_home(w, home)).filter(|p| is_absolute(p) && !glob(p)).collect()
}

fn action_paths(item: &Value, types: &[&str], home: &str) -> Vec<String> {
    let cwd = gs(item, "cwd");
    ga(item, "commandActions")
        .iter()
        .filter_map(|action| {
            let kind = gs(action, "type")?;
            if !types.contains(&kind) {
                return None;
            }
            let path = gs(action, "path").filter(|p| !p.is_empty())?;
            let expanded = expand_home(path, home);
            Some(match cwd {
                Some(cwd) if !is_absolute(&expanded) => join(cwd, &expanded),
                _ => expanded,
            })
        })
        .collect()
}

/// `shellWords(command)`.
pub fn shell_words(command: &str) -> Vec<String> {
    let chars: Vec<char> = command.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' && chars.get(index + 1).is_some_and(|n| DOUBLE_QUOTE_ESCAPES.contains(n)) {
                index += 1;
                word.push(chars[index]);
            } else {
                word.push(c);
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            started = true;
        } else if c == '\\' && index + 1 < chars.len() {
            index += 1;
            word.push(chars[index]);
            started = true;
        } else if is_js_space(c) {
            if started || !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            started = false;
        } else {
            word.push(c);
        }
        index += 1;
    }
    if started || !word.is_empty() {
        words.push(word);
    }
    words
}

fn remote(line: &str) -> bool {
    static REMOTE: OnceLock<Regex> = OnceLock::new();
    cached(&REMOTE, r#"(?:^|[\s;&|('"])(?:ssh|docker|podman|kubectl)\s"#).is_match(line).unwrap_or(false)
}

/// `shellReadPaths(item)`.
pub fn shell_read_paths(item: &Value, home: &str) -> Vec<String> {
    if !item.is_object() || gs(item, "status") != Some("completed") {
        return vec![];
    }
    if gs(item, "type") == Some("commandExecution") {
        return action_paths(item, &["read"], home);
    }
    if gs(item, "type") != Some("toolCall") || gs(item, "name") != Some("Bash") {
        return vec![];
    }
    let line = gs(item, "command").unwrap_or("");
    if remote(line) {
        return vec![];
    }
    local_paths(&shown_file_commands(line).iter().flat_map(|c| shell_words(c)).collect::<Vec<_>>(), home)
}

/// `shellWorkFolders(item)`.
pub fn shell_work_folders(item: &Value, home: &str) -> Vec<String> {
    if !item.is_object() || gs(item, "status") != Some("completed") {
        return vec![];
    }
    if gs(item, "type") == Some("commandExecution") {
        let mut folders: Vec<String> = gs(item, "cwd").filter(|c| !c.is_empty()).map(str::to_string).into_iter().collect();
        folders.extend(action_paths(item, &["listFiles", "search"], home));
        return folders.into_iter().filter(|p| is_absolute(p)).collect();
    }
    if gs(item, "type") != Some("toolCall") || gs(item, "name") != Some("Bash") {
        return vec![];
    }
    let line = gs(item, "command").unwrap_or("");
    if remote(line) {
        return vec![];
    }
    let words: Vec<String> = split_commands(line)
        .into_iter()
        .flat_map(|command| {
            let words = shell_words(crate::js_text::js_trim(command));
            match words.split_first() {
                Some((name, operands)) if FOLDER_COMMANDS.contains(&name.as_str()) => operands.iter().filter(|o| !o.starts_with('-')).cloned().collect::<Vec<_>>(),
                _ => vec![],
            }
        })
        .collect();
    local_paths(&words, home)
}

#[derive(Default, Clone)]
struct History {
    agent_id: String,
    paths: Vec<String>,
    folders: Vec<String>,
}

fn append(list: &mut Vec<String>, paths: &[Value], limit: usize) -> bool {
    let mut recorded = false;
    for path in paths {
        let Some(path) = path.as_str() else { continue };
        if !is_absolute(path) {
            continue;
        }
        if let Some(previous) = list.iter().position(|p| p == path) {
            list.remove(previous);
        }
        list.push(path.to_string());
        if list.len() > limit {
            list.remove(0);
        }
        recorded = true;
    }
    recorded
}

/// `ThreadFileHistory`.
#[derive(Default, Clone)]
pub struct ThreadFileHistory {
    threads: OrderedMap<History>,
}

impl ThreadFileHistory {
    pub fn record(&mut self, agent_id: &str, thread_id: &str, paths: &[Value], folders: &[Value]) {
        let mut history = self.threads.get(thread_id).cloned().unwrap_or_else(|| History { agent_id: agent_id.to_string(), ..History::default() });
        let recorded_paths = append(&mut history.paths, paths, FILE_LIMIT);
        let recorded_folders = append(&mut history.folders, folders, FOLDER_LIMIT);
        if !recorded_paths && !recorded_folders {
            return;
        }
        self.threads.delete(thread_id);
        self.threads.set(thread_id, history);
    }

    fn entries(&self, agent_id: &str, thread_id: Option<&str>, folders: bool) -> Vec<String> {
        let pick = |h: &History| if folders { h.folders.clone() } else { h.paths.clone() };
        let preferred = thread_id.and_then(|t| self.threads.get(t));
        let mut out: Vec<String> = self.threads.iter().filter(|(id, h)| Some(*id) != thread_id && h.agent_id == agent_id).flat_map(|(_, h)| pick(h)).collect();
        if let Some(p) = preferred.filter(|p| p.agent_id == agent_id) {
            out.extend(pick(p));
        }
        out
    }

    pub fn paths(&self, agent_id: &str, thread_id: Option<&str>) -> Vec<String> {
        self.entries(agent_id, thread_id, false)
    }

    pub fn folders(&self, agent_id: &str, thread_id: Option<&str>) -> Vec<String> {
        self.entries(agent_id, thread_id, true)
    }

    pub fn forget_thread(&mut self, thread_id: &str) {
        self.threads.delete(thread_id);
    }

    pub fn forget_agent(&mut self, agent_id: &str) {
        let doomed: Vec<String> = self.threads.iter().filter(|(_, h)| h.agent_id == agent_id).map(|(id, _)| id.to_string()).collect();
        for id in doomed {
            self.threads.delete(&id);
        }
    }

    pub fn clear(&mut self) {
        self.threads.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn splits_like_the_ts_regex() {
        assert_eq!(split_commands("a && b || c; d | e\nf"), vec!["a ", " b ", " c", " d ", " e", "f"]);
    }

    #[test]
    fn words_follow_shell_quotes() {
        assert_eq!(shell_words(r#"cat "a b" 'c d' e\ f"#), vec!["cat", "a b", "c d", "e f"]);
        assert_eq!(shell_words("x ''"), vec!["x", ""]);
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn read_paths_of_a_command_item() {
        let item = json!({"type": "commandExecution", "status": "completed", "cwd": "/work", "commandActions": [{"type": "read", "path": "src/a.ts"}]});
        assert_eq!(shell_read_paths(&item, "/home/x"), vec!["/work/src/a.ts"]);
        assert_eq!(shell_work_folders(&item, "/home/x"), vec!["/work"]);
    }

    #[test]
    fn history_keeps_newest_last_and_bounds() {
        let mut h = ThreadFileHistory::default();
        h.record("a", "t", &[json!("/a"), json!("/b"), json!("rel")], &[json!("/f")]);
        h.record("a", "t", &[json!("/a")], &[]);
        assert_eq!(h.paths("a", Some("t")), vec!["/b", "/a"]);
        assert_eq!(h.folders("a", Some("t")), vec!["/f"]);
        assert!(h.paths("b", Some("t")).is_empty());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillLoad {
    pub skill: String,
    pub path: Option<String>,
}

/// `skillLoads(item, filePaths)` of skill-loads.ts: the skills that a shell command or a read tool call opened.
pub fn skill_loads(item: &Value, file_paths: &[Value]) -> Vec<SkillLoad> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static PLUGIN_NAME: OnceLock<Regex> = OnceLock::new();
    static PLUGINS: OnceLock<Regex> = OnceLock::new();
    static PATH: OnceLock<Regex> = OnceLock::new();
    static IN_COMMAND: OnceLock<Regex> = OnceLock::new();
    let skill_name = cached(&NAME, r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$");
    let plugin_name = cached(&PLUGIN_NAME, r"^(?=.{1,128}$)[A-Za-z0-9][A-Za-z0-9._-]*:[A-Za-z0-9][A-Za-z0-9._-]*$");
    if !item.is_object() {
        return vec![];
    }
    if matches!(gs(item, "status"), Some("failed" | "declined")) {
        return vec![];
    }
    let name = if gs(item, "type") == Some("toolCall") { gs(item, "name") } else { None };
    if name == Some("Skill") {
        let raw = gs(item, "skill").unwrap_or("");
        let skill = cached(&PLUGINS, r"^(?:codebot|agents):").replace(raw, "").to_string();
        let ok = skill_name.is_match(&skill).unwrap_or(false) || plugin_name.is_match(&skill).unwrap_or(false);
        return if ok { vec![SkillLoad { skill, path: None }] } else { vec![] };
    }
    let mut loads: Vec<SkillLoad> = Vec::new();
    let mut add = |skill: &str, path: &str| {
        if skill_name.is_match(skill).unwrap_or(false) && !loads.iter().any(|l| l.skill == skill) {
            loads.push(SkillLoad { skill: skill.to_string(), path: Some(path.to_string()) });
        }
    };
    if gs(item, "type") == Some("commandExecution") || name == Some("Bash") {
        let found = cached(&IN_COMMAND, r#"(?<![^\s'"`;|&<>()=])(?:[^\s'"`;|&<>()]*[\\/])?skills[\\/]([^\\/\s'"`;|&<>()]+)[\\/]SKILL\.md(?![\w.])"#);
        for command in shown_file_commands(gs(item, "command").unwrap_or("")) {
            for captures in found.captures_iter(&command).flatten() {
                add(captures.get(1).map_or("", |m| m.as_str()), captures.get(0).map_or("", |m| m.as_str()));
            }
        }
    } else if name == Some("Read") || (gs(item, "type") == Some("toolCall") && gs(item, "toolKind") == Some("read")) {
        let path_re = cached(&PATH, r"^(?:.*[\\/])?skills[\\/]([^\\/]+)[\\/]SKILL\.md$");
        let mut paths: Vec<&Value> = file_paths.iter().collect();
        if let Some(arguments) = item.get("arguments").and_then(Value::as_object) {
            paths.extend(arguments.values());
        }
        for path in paths.into_iter().filter_map(Value::as_str) {
            if let Ok(Some(captures)) = path_re.captures(path) {
                add(captures.get(1).map_or("", |m| m.as_str()), path);
            }
        }
    }
    loads
}

#[cfg(test)]
mod skill_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_skill_files_in_read_commands() {
        let item = json!({"type": "commandExecution", "command": "cat ~/.claude/skills/pdf/SKILL.md && ls"});
        assert_eq!(skill_loads(&item, &[]).iter().map(|l| l.skill.as_str()).collect::<Vec<_>>(), vec!["pdf"]);
        assert!(skill_loads(&json!({"type": "commandExecution", "command": "ls skills"}), &[]).is_empty());
        let read = json!({"type": "toolCall", "name": "Read", "arguments": {"file_path": "/x/skills/abc/SKILL.md"}});
        assert_eq!(skill_loads(&read, &[]).len(), 1);
        assert_eq!(skill_loads(&json!({"type": "toolCall", "name": "Skill", "skill": "agents:foo"}), &[])[0].skill, "foo");
    }
}
