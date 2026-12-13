use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const PROMPTS_METHOD: &str = "codebot/slashCommands/custom";
pub const SKILLS_METHOD: &str = "skills/list";
pub const PROMPT_PREFIX: &str = "prompts:";
const PROMPT_FILE_LIMIT: u64 = 256 * 1024;
const PROMPT_LIMIT: usize = 500;

pub struct Builtin {
    pub name: &'static str,
    pub description: &'static str,
    pub aliases: &'static [&'static str],
    pub terminal_only: bool,
}

pub const BUILTINS: &[Builtin] = &[
    Builtin { name: "model", description: "choose what model and reasoning effort to use", aliases: &[], terminal_only: false },
    Builtin { name: "new", description: "start a new chat during a conversation", aliases: &["clear"], terminal_only: false },
    Builtin { name: "compact", description: "summarize conversation to prevent hitting the context limit", aliases: &[], terminal_only: false },
    Builtin { name: "init", description: "create an AGENTS.md file with instructions for Codex", aliases: &[], terminal_only: false },
    Builtin { name: "review", description: "review my current changes and find issues", aliases: &[], terminal_only: false },
    Builtin { name: "resume", description: "resume a saved chat", aliases: &[], terminal_only: true },
    Builtin { name: "fork", description: "fork the current chat", aliases: &[], terminal_only: true },
    Builtin { name: "approvals", description: "choose what Codex can do without approval", aliases: &["permissions"], terminal_only: true },
    Builtin { name: "diff", description: "show git diff (including untracked files)", aliases: &[], terminal_only: true },
    Builtin { name: "mention", description: "mention a file", aliases: &[], terminal_only: true },
    Builtin { name: "status", description: "show current session configuration and token usage", aliases: &[], terminal_only: true },
    Builtin { name: "mcp", description: "list configured MCP tools", aliases: &[], terminal_only: true },
    Builtin { name: "skills", description: "use skills to improve how Codex performs specific tasks", aliases: &[], terminal_only: true },
    Builtin { name: "undo", description: "ask Codex to undo a turn", aliases: &[], terminal_only: true },
    Builtin { name: "feedback", description: "send logs to maintainers", aliases: &[], terminal_only: true },
    Builtin { name: "logout", description: "log out of Codex", aliases: &[], terminal_only: true },
    Builtin { name: "quit", description: "exit Codex", aliases: &["exit"], terminal_only: true },
];

const INIT_PROMPT: &str = "Generate a file named AGENTS.md that serves as a contributor guide for this repository.
Your goal is to produce a clear, concise, and well-structured document with descriptive headings and actionable explanations for each section.
Follow the outline below, but adapt as needed: add sections if relevant, and omit those that do not apply to this project.

Document Requirements

- Title the document \"Repository Guidelines\".
- Use Markdown headings (#, ##, etc.) for structure.
- Keep the document concise. 200-400 words is optimal.
- Keep explanations short, direct, and specific to this repository.
- Provide examples where helpful (commands, directory paths, naming patterns).
- Maintain a professional, instructional tone.

Recommended Sections

Project Structure & Module Organization
- Outline the project structure, including where the source code, tests, and assets are located.

Build, Test, and Development Commands
- List key commands for building, testing, and running locally, and briefly explain what each command does.

Coding Style & Naming Conventions
- Specify indentation rules, language-specific style preferences, and naming patterns.
- Include any formatting or linting tools used.

Testing Guidelines
- Identify testing frameworks and coverage requirements.
- State test naming conventions and how to run tests.

Commit & Pull Request Guidelines
- Summarize commit message conventions found in the project's Git history.
- Outline pull request requirements (descriptions, linked issues, screenshots, etc.).

(Optional) Add other sections if relevant, such as Security & Configuration Tips, Architecture Overview, or Agent-Specific Instructions.";

const REVIEW_PROMPT: &str = "Review the current code changes (staged, unstaged, and untracked files) and provide prioritized findings.
For each finding, give the file and line, explain the problem and why it matters, and suggest a fix.
List the most severe problems first. Do not change any files.";

#[derive(Debug, Clone, PartialEq)]
pub struct Prompt {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
    pub body: String,
    pub source: &'static str,
}

pub fn codex_home(environment: &[(String, String)]) -> PathBuf {
    environment
        .iter()
        .rev()
        .find(|(key, _)| key == "CODEX_HOME")
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(codebot_providers::cli_env::process_codex_home_directory)
}

fn front_matter(text: &str) -> (Vec<(String, String)>, String) {
    let normalized = text.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return (Vec::new(), normalized);
    };
    let Some(end) = rest.find("\n---") else {
        return (Vec::new(), normalized);
    };
    let fields = rest[..end]
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
            Some((key.trim().to_ascii_lowercase(), value))
        })
        .collect();
    let body = rest[end + 4..].trim_start_matches(|c| c != '\n').trim_start_matches('\n').to_string();
    (fields, body)
}

fn valid_prompt_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 100
        && name.chars().all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != ':')
}

fn read_folder(folder: &Path, source: &'static str, prompts: &mut Vec<Prompt>) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("md"))
        .collect();
    files.sort();
    for path in files {
        if prompts.len() >= PROMPT_LIMIT {
            return;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string) else {
            continue;
        };
        if !valid_prompt_name(&name) || prompts.iter().any(|prompt| prompt.name == name) {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&path) else { continue };
        if !metadata.is_file() || metadata.len() > PROMPT_FILE_LIMIT {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let (fields, body) = front_matter(&text);
        let field = |key: &str| fields.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone());
        prompts.push(Prompt {
            description: field("description").unwrap_or_default(),
            argument_hint: field("argument-hint").or_else(|| field("argument_hint")).unwrap_or_default(),
            name,
            body,
            source,
        });
    }
}

pub fn prompts(home: &Path, cwd: Option<&str>) -> Vec<Prompt> {
    let mut prompts = Vec::new();
    if let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) {
        read_folder(&Path::new(cwd).join(".codex").join("prompts"), "project", &mut prompts);
    }
    read_folder(&home.join("prompts"), "user", &mut prompts);
    prompts
}

pub fn prompt_rows(home: &Path, cwd: Option<&str>) -> Value {
    Value::Array(
        prompts(home, cwd)
            .into_iter()
            .map(|prompt| {
                json!({
                    "name": prompt.name, "description": prompt.description,
                    "argumentHint": prompt.argument_hint, "source": prompt.source,
                })
            })
            .collect(),
    )
}

pub fn skill_rows(answer: &Value) -> Vec<(String, String, &'static str)> {
    let mut rows: Vec<(String, String, &'static str)> = Vec::new();
    for entry in answer.get("data").and_then(Value::as_array).into_iter().flatten() {
        for skill in entry.get("skills").and_then(Value::as_array).into_iter().flatten() {
            if skill.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let Some(name) = skill.get("name").and_then(Value::as_str).filter(|name| valid_prompt_name(name)) else {
                continue;
            };
            if rows.iter().any(|(known, _, _)| known == name) {
                continue;
            }
            let description = skill
                .get("shortDescription")
                .or_else(|| skill.get("description"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let source = match skill.get("scope").and_then(Value::as_str) {
                Some("repo") => "project",
                Some("user") => "user",
                _ => "builtin",
            };
            rows.push((name.to_string(), description, source));
        }
    }
    rows
}

fn split_arguments(text: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for character in text.chars() {
        match quote {
            Some(open) if character == open => quote = None,
            Some(_) => current.push(character),
            None if character == '"' || character == '\'' => {
                quote = Some(character);
                started = true;
            }
            None if character.is_whitespace() => {
                if started {
                    arguments.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => {
                current.push(character);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}

static PLACEHOLDER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\$(\$|[1-9]|[A-Z][A-Z0-9_]*)").expect("placeholder pattern"));

pub fn expand(body: &str, argument_text: &str) -> String {
    let arguments = split_arguments(argument_text);
    let named: Vec<(String, String)> = arguments
        .iter()
        .filter_map(|argument| {
            let (key, value) = argument.split_once('=')?;
            Some((key.to_string(), value.to_string()))
        })
        .collect();
    let mut used = false;
    let expanded = PLACEHOLDER.replace_all(body, |found: &regex::Captures<'_>| {
        let key = &found[1];
        if key == "$" {
            return "$".to_string();
        }
        used = true;
        if key == "ARGUMENTS" {
            return arguments.join(" ");
        }
        if let Ok(index) = key.parse::<usize>() {
            return arguments.get(index - 1).cloned().unwrap_or_default();
        }
        named.iter().find(|(name, _)| name == key).map(|(_, value)| value.clone()).unwrap_or_default()
    });
    let mut expanded = expanded.into_owned();
    let extra = argument_text.trim();
    if !used && !extra.is_empty() {
        expanded = format!("{}\n\n{extra}", expanded.trim_end());
    }
    expanded
}

pub enum Invocation {
    Text(String),
    Skill(String),
}

pub fn command_at(text: &str) -> Option<(usize, String, String)> {
    let mut start = 0;
    loop {
        let line = &text[start..];
        if let Some(rest) = line.strip_prefix('/') {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let name = &rest[..end];
            if !name.is_empty() && !name.contains('/') {
                return Some((start, name.to_string(), rest[end..].trim().to_string()));
            }
        }
        let next = line.find('\n')?;
        start += next + 1;
    }
}

pub fn invocation(name: &str, argument_text: &str, prompts: &[Prompt], skills: &[String]) -> Option<Invocation> {
    let bare = name.strip_prefix(PROMPT_PREFIX);
    let builtin = BUILTINS.iter().any(|builtin| builtin.name == name || builtin.aliases.contains(&name));
    let prompt = prompts.iter().find(|prompt| Some(prompt.name.as_str()) == bare)
        .or_else(|| (!builtin).then(|| prompts.iter().find(|prompt| prompt.name == name)).flatten());
    if let Some(prompt) = prompt {
        return Some(Invocation::Text(expand(&prompt.body, argument_text)));
    }
    match name {
        "init" => return Some(Invocation::Text(INIT_PROMPT.to_string())),
        "review" if argument_text.is_empty() => return Some(Invocation::Text(REVIEW_PROMPT.to_string())),
        "review" => return Some(Invocation::Text(format!("{REVIEW_PROMPT}\n\nFocus: {argument_text}"))),
        _ => {}
    }
    (!builtin && skills.iter().any(|skill| skill == name)).then(|| Invocation::Skill(name.to_string()))
}

pub fn needs_skills(name: &str, prompts: &[Prompt]) -> bool {
    !name.starts_with(PROMPT_PREFIX)
        && !BUILTINS.iter().any(|builtin| builtin.name == name || builtin.aliases.contains(&name))
        && !prompts.iter().any(|prompt| prompt.name == name)
}

pub fn rewrite_input(input: &mut Value, prompts: &[Prompt], skills: &[String]) -> bool {
    let Some(items) = input.as_array_mut() else { return false };
    for item in items.iter_mut() {
        if item.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = item.get("text").and_then(Value::as_str).map(str::to_string) else { continue };
        let Some((start, name, argument_text)) = command_at(&text) else { continue };
        let replacement = match invocation(&name, &argument_text, prompts, skills) {
            Some(Invocation::Text(body)) => body,
            Some(Invocation::Skill(skill)) if argument_text.is_empty() => format!("${skill}"),
            Some(Invocation::Skill(skill)) => format!("${skill} {argument_text}"),
            None => continue,
        };
        item["text"] = Value::String(format!("{}{replacement}", &text[..start]));
        return true;
    }
    false
}

pub fn first_command(input: &Value) -> Option<String> {
    input
        .as_array()?
        .iter()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|item| item.get("text").and_then(Value::as_str))
        .find_map(|text| command_at(text).map(|(_, name, _)| name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_expand_their_arguments() {
        assert_eq!(expand("Fix $1 in $2. $$5", "bug \"src/a b.rs\""), "Fix bug in src/a b.rs. $5");
        assert_eq!(expand("All: $ARGUMENTS", "a b"), "All: a b");
        assert_eq!(expand("Name $FILE", "FILE=x.rs"), "Name x.rs");
        assert_eq!(expand("Plain", "extra words"), "Plain\n\nextra words");
        let (fields, body) = front_matter("---\ndescription: Hi\nargument-hint: [x]\n---\nBody $1\n");
        assert_eq!(fields[0], ("description".to_string(), "Hi".to_string()));
        assert_eq!(body, "Body $1\n");
    }

    #[test]
    fn the_command_line_is_rewritten() {
        let prompts = vec![Prompt {
            name: "fix".into(), description: String::new(), argument_hint: String::new(),
            body: "Fix $1".into(), source: "user",
        }];
        let mut input = json!([{ "type": "text", "text": "<codebot_turn_style>\nx\n</codebot_turn_style>\n/prompts:fix it" }]);
        assert!(rewrite_input(&mut input, &prompts, &[]));
        assert_eq!(input[0]["text"], "<codebot_turn_style>\nx\n</codebot_turn_style>\nFix it");
        let mut skill = json!([{ "type": "text", "text": "/deploy now" }]);
        assert!(rewrite_input(&mut skill, &prompts, &["deploy".to_string()]));
        assert_eq!(skill[0]["text"], "$deploy now");
        let mut path = json!([{ "type": "text", "text": "/Users/me/file" }]);
        assert!(!rewrite_input(&mut path, &prompts, &[]));
    }
}
