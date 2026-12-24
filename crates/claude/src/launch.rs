use crate::lock::Platform;
use crate::spawn_plan::SpawnPlan;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnTarget {
    pub command: String,
    pub args: Vec<String>,
    pub windows_verbatim: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ContainerPlan {
    pub tool: String,
    #[serde(default)]
    pub tool_args: Vec<String>,
    pub name: String,
    pub workdir: String,
    pub platform: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub mounts: Vec<ContainerMount>,
    #[serde(default)]
    pub user: Option<String>,
}

/// `ContainerMount`: a host folder in the lock container.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ContainerMount {
    pub host: String,
    pub read_only: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Launch {
    #[default]
    Direct,
    Container(ContainerPlan),
}

impl Launch {
    pub fn from_params(value: Option<&Value>) -> Result<Launch, String> {
        let Some(container) = value.and_then(|launch| launch.get("container")).filter(|c| !c.is_null()) else {
            return Ok(Launch::Direct);
        };
        serde_json::from_value(container.clone())
            .map(Launch::Container)
            .map_err(|error| format!("launch.container is invalid: {error}"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessCommand {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub windows_verbatim: bool,
    pub own_group: bool,
    pub tree_kill: bool,
    pub refuse_cloud_downloads: bool,
}

impl ProcessCommand {
    pub fn to_json(&self) -> Value {
        json!({
            "command": self.command,
            "args": self.args,
            "cwd": self.cwd,
            "env": crate::agent_env::env_to_json(&self.env),
            "windowsVerbatimArguments": self.windows_verbatim,
            "processGroup": self.own_group,
            "treeKill": self.tree_kill,
        })
    }
}

pub fn process_command(plan: &SpawnPlan, launch: &Launch, platform: Platform, comspec: Option<&str>) -> ProcessCommand {
    match launch {
        Launch::Direct => {
            let target = cli_spawn_target(&plan.command, &plan.args, platform, comspec);
            ProcessCommand {
                command: target.command,
                args: target.args,
                cwd: plan.cwd.clone(),
                env: plan.env.clone(),
                windows_verbatim: target.windows_verbatim,
                own_group: platform != Platform::Windows,
                tree_kill: platform == Platform::Windows,
                refuse_cloud_downloads: false,
            }
        }
        Launch::Container(container) => {
            let names: Vec<String> = plan.env.iter().map(|(name, _)| name.clone()).collect();
            let inner = SpawnTarget { command: plan.command.clone(), args: plan.args.clone(), windows_verbatim: false };
            let target = container_exec_target(container, &inner, plan.cwd.as_deref(), &names);
            ProcessCommand {
                command: target.command,
                args: target.args,
                cwd: None,
                env: plan.env.clone(),
                windows_verbatim: false,
                own_group: false,
                tree_kill: false,
                refuse_cloud_downloads: false,
            }
        }
    }
}

fn node_extname(path: &str) -> String {
    let chars: Vec<char> = path.chars().collect();
    let mut start = 0usize;
    let mut start_part = 0usize;
    if chars.len() >= 2 && chars[1] == ':' && chars[0].is_ascii_alphabetic() {
        start = 2;
        start_part = 2;
    }
    let mut start_dot: Option<usize> = None;
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    let mut pre_dot_state = 0i8;
    for i in (start..chars.len()).rev() {
        let c = chars[i];
        if c == '/' || c == '\\' {
            if !matched_slash {
                start_part = i + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(i + 1);
        }
        if c == '.' {
            if start_dot.is_none() {
                start_dot = Some(i);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }
    match (start_dot, end) {
        (Some(dot), Some(end))
            if pre_dot_state != 0 && !(pre_dot_state == 1 && dot + 1 == end && dot == start_part + 1) =>
        {
            chars[dot..end].iter().collect()
        }
        _ => String::new(),
    }
}

fn is_windows_launcher_script(executable: &str, platform: Platform) -> bool {
    platform == Platform::Windows && matches!(node_extname(executable).to_ascii_lowercase().as_str(), ".bat" | ".cmd")
}

pub fn cli_spawn_target(executable: &str, argv: &[String], platform: Platform, comspec: Option<&str>) -> SpawnTarget {
    if !is_windows_launcher_script(executable, platform) {
        return SpawnTarget { command: executable.to_string(), args: argv.to_vec(), windows_verbatim: false };
    }
    let mut parts = vec![format!("\"{}\"", executable.replace('%', "%%cd:~,%"))];
    parts.extend(argv.iter().map(|argument| batch_argument(argument)));
    SpawnTarget {
        command: comspec.map(str::trim).filter(|value| !value.is_empty()).unwrap_or("cmd.exe").to_string(),
        args: vec!["/d".into(), "/s".into(), "/c".into(), format!("\"{}\"", parts.join(" "))],
        windows_verbatim: true,
    }
}

fn is_plain_batch_argument(argument: &str) -> bool {
    !argument.is_empty() && argument.chars().all(|c| c.is_ascii_alphanumeric() || "_-.,/:=@+\\".contains(c))
}

pub fn batch_argument(argument: &str) -> String {
    if is_plain_batch_argument(argument) {
        return argument.to_string();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0usize;
    for character in argument.chars() {
        if character == '\\' {
            backslashes += 1;
        } else {
            if character == '"' {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push('"');
            }
            backslashes = 0;
        }
        if character == '%' {
            quoted.push_str("%%cd:~,%");
        } else {
            quoted.push(character);
        }
    }
    quoted.push_str(&"\\".repeat(backslashes));
    quoted.push('"');
    quoted
}

fn is_js_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

fn posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let mut joined = parts.join("/");
    if joined.is_empty() && !absolute {
        joined = ".".into();
    }
    if !joined.is_empty() && trailing {
        joined.push('/');
    }
    if absolute { format!("/{joined}") } else { joined }
}

fn posix_join(parts: &[&str]) -> String {
    let joined = parts.iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("/");
    if joined.is_empty() { ".".into() } else { posix_normalize(&joined) }
}

pub fn container_path(host: &str, platform: &str) -> String {
    if platform != "win32" {
        return host.to_string();
    }
    let mut chars = host.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic);
    let colon = chars.next() == Some(':');
    if let (Some(drive), true) = (drive, colon) {
        let rest = &host[2..];
        if !rest.chars().any(is_js_line_terminator) {
            let rest = rest.trim_start_matches('/').replace('\\', "/");
            return posix_join(&["/codebot", &drive.to_ascii_lowercase().to_string(), &rest]);
        }
    }
    format!("/codebot/host/{}", host.trim_start_matches('/').replace('\\', "/"))
}

fn is_environment_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn container_exec_target(plan: &ContainerPlan, target: &SpawnTarget, cwd: Option<&str>, env_names: &[String]) -> SpawnTarget {
    let mut args = plan.tool_args.clone();
    args.extend(["exec", "--interactive", "--workdir"].map(String::from));
    args.push(match cwd.filter(|cwd| !cwd.is_empty()) {
        Some(cwd) => container_path(cwd, &plan.platform),
        None => plan.workdir.clone(),
    });
    for name in env_names.iter().filter(|name| is_environment_name(name)) {
        args.push("--env".into());
        args.push(name.clone());
    }
    args.push(plan.name.clone());
    args.push(target.command.clone());
    args.extend(target.args.iter().cloned());
    SpawnTarget { command: plan.tool.clone(), args, windows_verbatim: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn launcher_scripts_go_through_cmd_on_windows_only() {
        let args = strings(&["--model=x y", "50%", "plain", ""]);
        let direct = cli_spawn_target("C:\\claude.exe", &args, Platform::Windows, None);
        assert!(!direct.windows_verbatim);
        let unix = cli_spawn_target("/bin/claude.cmd", &args, Platform::Darwin, None);
        assert_eq!(unix.command, "/bin/claude.cmd");
        let wrapped = cli_spawn_target("C:\\npm\\claude.CMD", &args, Platform::Windows, Some(" "));
        assert_eq!(wrapped.command, "cmd.exe");
        assert_eq!(wrapped.args[3], "\"\"C:\\npm\\claude.CMD\" \"--model=x y\" \"50%%cd:~,%\" plain \"\"\"");
        assert!(wrapped.windows_verbatim);
    }

    #[test]
    fn unicode_word_characters_are_quoted_like_js() {
        assert_eq!(batch_argument("café"), "\"café\"");
        assert_eq!(batch_argument("a\\b\"c\\"), "\"a\\b\"\"c\\\\\"");
    }

    #[test]
    fn extension_follows_node_extname() {
        assert_eq!(node_extname("C:\\dir.cmd\\claude"), "");
        assert_eq!(node_extname(".cmd"), "");
        assert_eq!(node_extname("..cmd"), ".cmd");
        assert_eq!(node_extname("x/claude.bat"), ".bat");
        assert_eq!(node_extname("C:\\npm\\claude.cmd\\"), ".cmd");
        assert_eq!(node_extname("a/.."), "");
    }

    #[test]
    fn windows_container_paths() {
        assert_eq!(container_path("C:\\Users\\a\\..\\b", "win32"), "/codebot/c/Users/b");
        assert_eq!(container_path("D:/", "win32"), "/codebot/d");
        assert_eq!(container_path("\\\\server\\share", "win32"), "/codebot/host///server/share");
        assert_eq!(container_path("/home/u", "linux"), "/home/u");
    }
}
