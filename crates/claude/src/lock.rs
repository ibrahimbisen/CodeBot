//! Sandbox settings of the folder lock. Port of `claudeWorkspaceSandbox` (src/backend/claude-workspace-sandbox.ts),
//! `claudeLockSandbox` (src/backend/lock/claude-lock.ts), `workspaceTemporaryPaths` and the personal folder
//! detection of src/backend/lock/personal-folders.ts. The result is the `sandbox` object of the Claude settings
//! (`--settings`), merged by `spawn_plan`.
//!
//! The PreToolUse lock hooks stay in TypeScript on purpose: they are callbacks, and the host forwards
//! `hook_callback` requests to the app (see `host.rs`), so the verdict code exists once.
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Darwin,
    Linux,
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Darwin
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }
    /// Names as in Node's `process.platform`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "darwin" => Some(Platform::Darwin),
            "linux" => Some(Platform::Linux),
            "win32" => Some(Platform::Windows),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Edit,
    Normal,
    Strict,
}

#[derive(Clone, Debug, Default)]
pub struct FolderLock {
    pub level: Option<Level>,
    pub allowed_folders: Vec<String>,
    pub excluded_folders: Vec<String>,
    pub read_only_folders: Vec<String>,
    /// `projectId`: the project of the lock (the name of its container).
    pub project_id: Option<String>,
    pub private_temporary_folder: Option<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

impl FolderLock {
    pub fn from_json(value: &Value) -> Option<Self> {
        let level = match value.get("level").and_then(Value::as_str)? {
            "edit" => Level::Edit,
            "normal" => Level::Normal,
            "strict" => Level::Strict,
            _ => return None,
        };
        Some(Self {
            level: Some(level),
            allowed_folders: strings(value.get("allowedFolders")),
            excluded_folders: strings(value.get("excludedFolders")),
            read_only_folders: strings(value.get("readOnlyFolders")),
            project_id: value.get("projectId").and_then(Value::as_str).map(str::to_string),
            private_temporary_folder: value.get("privateTemporaryFolder").and_then(Value::as_str).map(str::to_string),
        })
    }
}

/// `workspaceTemporaryPaths(platform)`.
pub fn temporary_paths(platform: Platform, tmpdir: &str) -> Vec<String> {
    let mut paths = if platform == Platform::Windows { vec![] } else { vec!["/tmp".to_string()] };
    let tmp = if tmpdir.len() > 1 { tmpdir.trim_end_matches(['/', '\\']) } else { tmpdir };
    paths.push(tmp.to_string());
    unique(paths)
}

pub fn shared_temporary_folders(platform: Platform, tmpdir: &str) -> Vec<String> {
    let mut paths = temporary_paths(platform, tmpdir);
    paths.extend(temporary_paths(platform, &default_tmpdir()));
    if platform == Platform::Darwin {
        paths.push("/var/folders".into());
    }
    let real = |path: String| std::fs::canonicalize(&path).map_or(path, |real| real.to_string_lossy().into_owned());
    unique(paths.into_iter().map(real).collect())
}

fn own_command_folder(platform: Platform) -> Option<String> {
    #[cfg(unix)]
    if platform == Platform::Darwin {
        use std::os::unix::fs::MetadataExt;
        let home = std::env::home_dir()?;
        let user = std::fs::metadata(home).ok()?.uid();
        return Some(format!("/private/tmp/claude-{user}"));
    }
    let _ = platform;
    None
}

pub fn default_tmpdir() -> String {
    std::env::temp_dir().to_string_lossy().into_owned()
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

/// `claudeWorkspaceSandbox(roots, excluded)`.
pub fn workspace_sandbox(roots: &[String], excluded: &[String], platform: Platform, tmpdir: &str) -> Value {
    let mut allow_write: Vec<String> = roots.to_vec();
    allow_write.extend(temporary_paths(platform, tmpdir));
    let mut filesystem = Map::new();
    filesystem.insert("allowWrite".into(), json!(allow_write));
    if !excluded.is_empty() {
        filesystem.insert("denyWrite".into(), json!(excluded));
    }
    json!({
        "enabled": true,
        "failIfUnavailable": true,
        "autoAllowBashIfSandboxed": true,
        "allowUnsandboxedCommands": false,
        "filesystem": Value::Object(filesystem),
    })
}

/// Lexical `path.resolve` for an absolute or relative POSIX-style path (no symlinks, no disk access).
pub fn resolve(path: &str) -> String {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let p = Path::new(path);
    let joined = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// `isPathInside(root, target)` for already resolved paths.
pub fn is_path_inside(root: &str, target: &str) -> bool {
    Path::new(target).starts_with(Path::new(root))
}

pub struct Facts<'a> {
    pub platform: Platform,
    pub env: &'a [(String, String)],
    pub home: &'a str,
}

impl Facts<'_> {
    fn var(&self, name: &str) -> Option<&str> {
        self.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

const MACOS_FOLDERS: [&str; 8] = [
    "Desktop",
    "Documents",
    "Downloads",
    "Pictures",
    "Music",
    "Movies",
    "Library/Mobile Documents",
    "Library/CloudStorage",
];
const WINDOWS_FOLDERS: [&str; 6] = ["Desktop", "Documents", "Downloads", "Pictures", "Music", "Videos"];
const XDG_FOLDERS: [(&str, &str); 6] = [
    ("XDG_DESKTOP_DIR", "Desktop"),
    ("XDG_DOCUMENTS_DIR", "Documents"),
    ("XDG_DOWNLOAD_DIR", "Downloads"),
    ("XDG_PICTURES_DIR", "Pictures"),
    ("XDG_MUSIC_DIR", "Music"),
    ("XDG_VIDEOS_DIR", "Videos"),
];
const CLOUD_PREFIXES: [&str; 22] = [
    "onedrive",
    "dropbox",
    "googledrive",
    "google drive",
    "my drive",
    "icloud drive",
    "iclouddrive",
    "icloud photos",
    "icloudphotos",
    "box",
    "nextcloud",
    "owncloud",
    "pcloud drive",
    "pclouddrive",
    "mega",
    "megasync",
    "seafile",
    "proton drive",
    "protondrive",
    "tresorit",
    "yandex.disk",
    "synologydrive",
];

/// The `CLOUD_FOLDER` regex of personal-folders.ts: a known name, then the end or one of ` ._(-`.
fn is_cloud_folder(name: &str) -> bool {
    let lower = name.to_lowercase();
    let mut names: Vec<&str> = CLOUD_PREFIXES.to_vec();
    names.extend(["yandexdisk", "koofr", "box sync"]);
    names.iter().any(|prefix| {
        lower.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '.', '_', '(', '-']))
    })
}

fn join(home: &str, rest: &str, platform: Platform) -> String {
    let sep = if platform == Platform::Windows { '\\' } else { '/' };
    let rest = rest.replace('/', &sep.to_string());
    format!("{}{}{}", home.trim_end_matches(['/', '\\']), sep, rest)
}

fn cloud_folders(home: &str, platform: Platform) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home) else { return vec![] };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_cloud_folder(n))
        .collect();
    names.sort();
    names.into_iter().map(|n| join(home, &n, platform)).collect()
}

fn xdg_folders(facts: &Facts<'_>) -> Vec<String> {
    let config = facts.var("XDG_CONFIG_HOME").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| join(facts.home, ".config", facts.platform));
    let text = std::fs::read_to_string(join(&config, "user-dirs.dirs", facts.platform)).unwrap_or_default();
    let mut configured: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some((name, value)) = line.trim().split_once('=') else { continue };
        let name = name.trim();
        if !XDG_FOLDERS.iter().any(|(n, _)| *n == name) {
            continue;
        }
        let value = value.trim().trim_matches('"');
        let value = if value == "$HOME" || value == "${HOME}" {
            facts.home.to_string()
        } else if let Some(rest) = value.strip_prefix("$HOME/").or_else(|| value.strip_prefix("${HOME}/")) {
            format!("{}/{}", facts.home, rest)
        } else {
            value.to_string()
        };
        configured.retain(|(n, _)| n != name);
        configured.push((name.to_string(), value));
    }
    XDG_FOLDERS
        .iter()
        .map(|(name, fallback)| {
            configured.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()).unwrap_or_else(|| join(facts.home, fallback, facts.platform))
        })
        .collect()
}

fn windows_folders(facts: &Facts<'_>) -> Vec<String> {
    let mut out: Vec<String> = WINDOWS_FOLDERS.iter().map(|n| join(facts.home, n, Platform::Windows)).collect();
    for name in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(v) = facts.var(name).map(str::trim).filter(|v| !v.is_empty()) {
            out.push(v.to_string());
        }
    }
    out.extend(windows_shell_folders(facts));
    out
}

fn windows_shell_folders(facts: &Facts<'_>) -> Vec<String> {
    if !cfg!(windows) {
        return vec![];
    }
    let root = facts.var("SystemRoot").unwrap_or("C:\\Windows");
    let Ok(output) = codebot_bridge::process::hide_console(&mut std::process::Command::new(format!("{root}\\System32\\reg.exe")))
        .args(["query", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\User Shell Folders"])
        .output()
    else {
        return vec![];
    };
    let known = ["desktop", "personal", "my pictures", "my music", "my video", "{374de290-123f-4565-9164-39c4925e467b}"];
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (name, rest) = line.split_once("    REG_")?;
            let value = rest.split_once("    ")?.1.trim();
            known.contains(&name.trim().to_lowercase().as_str()).then(|| {
                let mut text = value.to_string();
                for (k, v) in facts.env {
                    text = text.replace(&format!("%{k}%"), v);
                }
                text
            })
        })
        .collect()
}

/// `personalFolders(platform, env, home)` (without the 60 s cache and the injected source).
pub fn personal_folders(facts: &Facts<'_>) -> Vec<String> {
    let found = match facts.platform {
        Platform::Windows => {
            let mut v = windows_folders(facts);
            v.extend(cloud_folders(facts.home, facts.platform));
            v
        }
        Platform::Darwin => {
            let mut v: Vec<String> = MACOS_FOLDERS.iter().map(|n| join(facts.home, n, facts.platform)).collect();
            v.extend(cloud_folders(facts.home, facts.platform));
            v
        }
        Platform::Linux => {
            let mut v = xdg_folders(facts);
            v.extend(cloud_folders(facts.home, facts.platform));
            v
        }
    };
    usable(found, facts.home)
}

fn usable(folders: Vec<String>, home: &str) -> Vec<String> {
    let home_root = resolve(home);
    unique(
        folders
            .into_iter()
            .map(|f| f.trim().to_string())
            .filter(|f| !f.is_empty() && Path::new(f).is_absolute())
            .map(|f| resolve(&f))
            .filter(|f| !is_path_inside(f, &home_root))
            .collect(),
    )
}

/// `strictHiddenFolders(platform, env, home)`.
pub fn strict_hidden_folders(facts: &Facts<'_>) -> Vec<String> {
    let parent = Path::new(facts.home).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let base = Path::new(&parent).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    let home_area = if base == "home" || base == "users" { parent } else { facts.home.to_string() };
    let mut out = vec![home_area];
    out.extend(match facts.platform {
        Platform::Darwin => vec!["/Volumes".to_string()],
        Platform::Linux => vec!["/mnt".into(), "/media".into(), "/run/media".into()],
        Platform::Windows => {
            let system = facts.var("SystemDrive").and_then(|d| d.chars().next()).map(|c| c.to_ascii_uppercase()).unwrap_or('C');
            ('A'..='Z').filter(|l| *l != system && Path::new(&format!("{l}:\\")).exists()).map(|l| format!("{l}:\\")).collect()
        }
    });
    unique(out)
}

pub struct LockSandboxInput<'a> {
    pub config_directory: &'a str,
    pub engine_folder: Option<&'a str>,
    pub skill_folders: &'a [String],
}

/// `claudeLockSandbox(lock, input, platform, home)`.
pub fn lock_sandbox(lock: &FolderLock, input: &LockSandboxInput<'_>, facts: &Facts<'_>, tmpdir: &str) -> Value {
    let mut base = workspace_sandbox(&lock.allowed_folders, &lock.excluded_folders, facts.platform, tmpdir);
    let own_folder = own_command_folder(facts.platform);
    if let Some(private) = &lock.private_temporary_folder {
        let mut allow_write = lock.allowed_folders.clone();
        allow_write.push(private.clone());
        allow_write.extend(own_folder.iter().cloned());
        base["filesystem"]["allowWrite"] = json!(allow_write);
    }
    let level = lock.level.unwrap_or(Level::Normal);
    if level == Level::Edit {
        return base;
    }
    let hidden = if level == Level::Strict { strict_hidden_folders(facts) } else { personal_folders(facts) };
    let mut deny_read: Vec<String> =
        hidden.into_iter().filter(|h| !lock.allowed_folders.iter().any(|allowed| is_path_inside(allowed, h))).collect();
    if lock.private_temporary_folder.is_some() && facts.platform == Platform::Darwin {
        deny_read.extend(shared_temporary_folders(facts.platform, tmpdir));
        deny_read.extend(own_folder.iter().map(|folder| format!("{folder}/-*")));
    }
    if deny_read.is_empty() {
        return base;
    }
    let mut allow_read: Vec<String> = strings(base.pointer("/filesystem/allowWrite"));
    allow_read.extend(lock.read_only_folders.iter().cloned());
    if lock.private_temporary_folder.is_none() {
        allow_read.extend(input.skill_folders.iter().cloned());
    }
    if level == Level::Strict {
        allow_read.push(join(input.config_directory, "shell-snapshots", facts.platform));
        if let Some(engine) = input.engine_folder {
            allow_read.push(engine.to_string());
        }
    }
    let allow_read = unique(allow_read);
    let mut out = base;
    if let Some(fs) = out.get_mut("filesystem").and_then(Value::as_object_mut) {
        fs.insert("denyRead".into(), json!(deny_read));
        fs.insert("allowRead".into(), json!(allow_read));
    }
    out
}

/// Entry for the host endpoint `claude:lockSandbox`.
/// Params: `{lock?, workspace?: {roots, excluded}, configDirectory, engineFolder, skillFolders, platform?, home?, env?, tmpdir?}`.
pub fn sandbox_json(params: &Value) -> Result<Value, String> {
    let platform = params.get("platform").and_then(Value::as_str).map_or(Some(Platform::current()), Platform::parse).ok_or("unknown platform")?;
    let tmpdir = params.get("tmpdir").and_then(Value::as_str).map_or_else(default_tmpdir, str::to_string);
    if let Some(ws) = params.get("workspace").filter(|w| w.is_object()) {
        return Ok(workspace_sandbox(&strings(ws.get("roots")), &strings(ws.get("excluded")), platform, &tmpdir));
    }
    let lock = params.get("lock").and_then(FolderLock::from_json).ok_or("lock is missing or open")?;
    let home = params.get("home").and_then(Value::as_str).map_or_else(|| std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default(), str::to_string);
    let env: Vec<(String, String)> = match params.get("env").and_then(Value::as_object) {
        Some(o) => o.iter().filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string()))).collect(),
        None => codebot_bridge::process::environment().collect(),
    };
    let skills = strings(params.get("skillFolders"));
    Ok(lock_sandbox(
        &lock,
        &LockSandboxInput {
            config_directory: params.get("configDirectory").and_then(Value::as_str).unwrap_or(""),
            engine_folder: params.get("engineFolder").and_then(Value::as_str),
            skill_folders: &skills,
        },
        &Facts { platform, env: &env, home: &home },
        &tmpdir,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_sandbox_lists_roots_and_temp() {
        let v = workspace_sandbox(&["/w".into()], &["/w/x".into()], Platform::Linux, "/var/tmp/");
        assert_eq!(v["filesystem"]["allowWrite"], json!(["/w", "/tmp", "/var/tmp"]));
        assert_eq!(v["filesystem"]["denyWrite"], json!(["/w/x"]));
        assert_eq!(v["failIfUnavailable"], json!(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_private_temporary_folder_replaces_the_shared_ones() {
        let facts = Facts { platform: Platform::Darwin, env: &[], home: "/Users/ann" };
        let input = LockSandboxInput { config_directory: "/Users/ann/.claude", engine_folder: None, skill_folders: &["/Users/ann/.claude/skills".into()] };
        let lock = |private: Option<&str>| {
            FolderLock::from_json(&json!({ "level": "strict", "allowedFolders": ["/Users/ann/a"], "excludedFolders": [], "readOnlyFolders": [], "privateTemporaryFolder": private })).unwrap()
        };
        let locked = lock_sandbox(&lock(Some("/Users/ann/private")), &input, &facts, "/private/var/folders/x/T/");
        let has = |key: &str, path: &str| strings(locked.pointer(key)).iter().any(|one| one == path);
        assert!(has("/filesystem/allowWrite", "/Users/ann/private") && !has("/filesystem/allowWrite", "/tmp"));
        assert!(has("/filesystem/denyRead", "/Users") && has("/filesystem/denyRead", "/private/tmp"));
        assert!(!has("/filesystem/allowRead", "/Users/ann/.claude/skills"));
        let open = lock_sandbox(&lock(None), &input, &facts, "/private/var/folders/x/T/");
        assert!(strings(open.pointer("/filesystem/allowWrite")).contains(&"/tmp".to_string()));
        assert!(strings(open.pointer("/filesystem/allowRead")).contains(&"/Users/ann/.claude/skills".to_string()));
    }

    #[test]
    fn strict_hides_the_home_area_on_linux() {
        let facts = Facts { platform: Platform::Linux, env: &[], home: "/home/ann" };
        assert_eq!(strict_hidden_folders(&facts), ["/home", "/mnt", "/media", "/run/media"]);
    }

    #[cfg(windows)]
    #[test]
    fn normal_hides_the_personal_folders_of_windows() {
        let facts = Facts { platform: Platform::Windows, env: &[], home: "C:\\Users\\ann" };
        let hidden = personal_folders(&facts);
        for name in ["Desktop", "Documents", "Downloads"] {
            assert!(hidden.contains(&format!("C:\\Users\\ann\\{name}")), "{name}: {hidden:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn normal_hides_personal_folders_outside_the_allowed_ones() {
        let h = "/Users/ann";
        let facts = Facts { platform: Platform::Darwin, env: &[], home: h };
        let hidden = personal_folders(&facts);
        assert_eq!(hidden[0], "/Users/ann/Desktop");
        let lock = FolderLock {
            level: Some(Level::Normal),
            allowed_folders: vec!["/Users/ann/Documents/proj".into()],
            read_only_folders: vec!["/shared/Transfers".into()],
            ..Default::default()
        };
        let skills = vec!["/skills".to_string()];
        let v = lock_sandbox(&lock, &LockSandboxInput { config_directory: "/c", engine_folder: None, skill_folders: &skills }, &facts, "/tmp");
        let deny = v["filesystem"]["denyRead"].as_array().expect("denyRead");
        assert!(deny.contains(&json!("/Users/ann/Desktop")));
        assert!(deny.contains(&json!("/Users/ann/Documents")), "a folder that only contains the project stays hidden");
        assert_eq!(v["filesystem"]["allowRead"], json!(["/Users/ann/Documents/proj", "/tmp", "/shared/Transfers", "/skills"]));
    }

    #[test]
    fn cloud_folder_names() {
        assert!(is_cloud_folder("OneDrive - Acme"));
        assert!(is_cloud_folder("Dropbox"));
        assert!(!is_cloud_folder("Dropboxes"));
        assert!(!is_cloud_folder("work"));
    }
}
