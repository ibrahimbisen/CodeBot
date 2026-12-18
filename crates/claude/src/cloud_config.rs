//! Before Claude Code starts: the setup files that it loads (`.claude/`, `CLAUDE.md`, `.mcp.json`) of the working folder,
//! of its parent folders and of the added folders must be on this computer.
//!
//! On macOS a cloud folder (File Provider) can keep a file "online-only" (flag `SF_DATALESS`). Claude Code reads such a
//! file at its start, the read blocks while the cloud is out of reach, and `initialize` gets no answer (the user saw
//! "control request timed out" after 60 s). This check reads only metadata (a read is what blocks), asks for a
//! download with a helper process that it can kill, and fails at once with the folder name when a file stays online-only.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The time that the download of the online-only files may take.
pub const DOWNLOAD_LIMIT: Duration = Duration::from_secs(10);
const MAX_ENTRIES_PER_FOLDER: usize = 3000;
const MAX_DEPTH: usize = 6;
const MAX_IMPORT_DEPTH: usize = 3;
/// Helpers that read online-only files at the same time. A blocked file holds one slot; the others go on.
const SLOTS: usize = 8;
/// Folders of `.claude/` whose `*.md` files Claude Code reads at its start.
const MARKDOWN_FOLDERS: [&str; 3] = ["agents", "commands", "rules"];
const SETTINGS_FILES: [&str; 2] = ["settings.json", "settings.local.json"];
const MEMORY_FILES: [&str; 2] = ["CLAUDE.md", "CLAUDE.local.md"];

/// Whether the file is online-only (macOS `SF_DATALESS`).
pub fn is_online_only(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x4000_0000;
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.st_flags() & SF_DATALESS != 0)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        false
    }
}

/// The `*.md` files below `dir` (agents, commands, rules).
fn markdown_files(dir: &Path, depth: usize, budget: &mut usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if depth < MAX_DEPTH {
                markdown_files(&path, depth + 1, budget, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "md") {
            out.push(path);
        }
    }
}

/// `@path` imports of a memory file (only when the file itself is readable at once).
fn imports_of(file: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(file) else { return Vec::new() };
    let base = file.parent().unwrap_or(Path::new("."));
    text.split_whitespace()
        .filter_map(|word| word.strip_prefix('@'))
        .map(|rest| rest.trim_end_matches([',', '.', ';', ')']))
        .filter(|rest| !rest.is_empty())
        .filter_map(|rest| match rest.strip_prefix("~/") {
            Some(under_home) => home.map(|home| home.join(under_home)),
            None if rest.starts_with('/') => Some(PathBuf::from(rest)),
            None => Some(base.join(rest)),
        })
        .collect()
}

fn memory_with_imports(file: PathBuf, depth: usize, home: Option<&Path>, out: &mut Vec<PathBuf>) {
    if out.contains(&file) {
        return;
    }
    let readable = !is_online_only(&file) && file.is_file();
    out.push(file.clone());
    if readable && depth < MAX_IMPORT_DEPTH {
        for import in imports_of(&file, home) {
            memory_with_imports(import, depth + 1, home, out);
        }
    }
}

/// The files that Claude Code reads at its start, in `dir`: the memory files and their imports, `.mcp.json`, and in
/// `.claude/` the agents, commands, rules, skill files (`skills/*/SKILL.md`) and the settings. Other files (skill assets,
/// scripts, documents) are not read at the start, so they never block it.
fn start_files(dir: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for name in MEMORY_FILES {
        memory_with_imports(dir.join(name), 0, home, &mut out);
    }
    out.push(dir.join(".mcp.json"));
    let claude = dir.join(".claude");
    for name in SETTINGS_FILES {
        out.push(claude.join(name));
    }
    let mut budget = MAX_ENTRIES_PER_FOLDER;
    for name in MARKDOWN_FOLDERS {
        markdown_files(&claude.join(name), 0, &mut budget, &mut out);
    }
    if let Ok(skills) = std::fs::read_dir(claude.join("skills")) {
        for skill in skills.flatten().take(MAX_ENTRIES_PER_FOLDER) {
            out.push(skill.path().join("SKILL.md"));
        }
    }
    out
}

/// The online-only files that block the start, of the folders and of all their parent folders.
pub fn online_only_config(folders: &[PathBuf], probe: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let home = codebot_runtime::folder_access::home_dir();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut found: Vec<PathBuf> = Vec::new();
    for folder in folders {
        for dir in folder.ancestors() {
            if dir.as_os_str().is_empty() || seen.iter().any(|s| s == dir) {
                continue;
            }
            seen.push(dir.to_path_buf());
            for file in start_files(dir, home.as_deref()) {
                if probe(&file) && !found.contains(&file) {
                    found.push(file);
                }
            }
        }
    }
    found
}

/// Reads every file with a helper process; at most [`SLOTS`] helpers run together, all stop after `limit`.
/// A helper that blocks on one file holds one slot only.
pub fn run_helpers(files: &[PathBuf], limit: Duration, slots: usize, command: &dyn Fn(&Path) -> Command) {
    let start = Instant::now();
    let mut queue = files.iter();
    let mut running: Vec<std::process::Child> = Vec::new();
    loop {
        running.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        if start.elapsed() >= limit {
            break;
        }
        while running.len() < slots {
            let Some(file) = queue.next() else { break };
            if let Ok(child) = command(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                running.push(child);
            }
        }
        if running.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    for child in &mut running {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Asks the system to download the files (a helper reads each one).
pub fn download(files: &[PathBuf], limit: Duration) {
    run_helpers(files, limit, SLOTS, &|file| {
        let mut command = Command::new("/bin/cat");
        command.arg(file);
        command
    });
}

/// The text of a refused start.
pub fn message(files: &[PathBuf]) -> String {
    let home = codebot_runtime::folder_access::home_dir();
    let folder = files
        .first()
        .and_then(|file| file.ancestors().find(|a| a.file_name().is_some_and(|n| n == ".claude")).or_else(|| file.parent()))
        .map(|dir| codebot_runtime::folder_access::display_path(&dir.to_string_lossy(), home.as_deref()))
        .unwrap_or_default();
    format!(
        "Claude can't start: {} setup file(s) in {folder} are only in the cloud, and they did not download in time. Connect to the network, or keep this folder downloaded, then send the message again.",
        files.len()
    )
}

/// `Ok` when all setup files are local (or become local within `limit`), else the text for the user.
pub fn ensure_local(folders: &[PathBuf], probe: &dyn Fn(&Path) -> bool, fetch: &dyn Fn(&[PathBuf]), ) -> Result<(), String> {
    let missing = online_only_config(folders, probe);
    if missing.is_empty() {
        return Ok(());
    }
    fetch(&missing);
    let still: Vec<PathBuf> = missing.into_iter().filter(|file| probe(file)).collect();
    if still.is_empty() { Ok(()) } else { Err(message(&still)) }
}

/// [`ensure_local`] with the real probe and download.
pub fn ensure_local_real(folders: &[PathBuf]) -> Result<(), String> {
    ensure_local(folders, &is_online_only, &|files| download(files, DOWNLOAD_LIMIT))
}

/// The check for a start plan: its working folder and its added folders. Runs off the async threads, with a total limit.
pub async fn check_plan(plan: &crate::spawn_plan::SpawnPlan) -> Result<(), String> {
    let folders: Vec<PathBuf> = plan
        .cwd
        .iter()
        .cloned()
        .chain(plan.args.iter().filter_map(|arg| arg.strip_prefix("--add-dir=").map(str::to_string)))
        .map(PathBuf::from)
        .collect();
    let checked = tokio::task::spawn_blocking(move || ensure_local_real(&folders));
    match tokio::time::timeout(Duration::from_secs(20), checked).await {
        Ok(Ok(result)) => result,
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("Applications/Project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.path().join("Applications/.claude/agents")).unwrap();
        std::fs::write(root.path().join("Applications/.claude/agents/a.md"), "x").unwrap();
        (root, project)
    }

    #[test]
    fn a_parent_file_that_stays_online_only_fails_fast_with_the_folder() {
        let (root, project) = tree();
        let file = root.path().join("Applications/.claude/agents/a.md");
        let started = Instant::now();
        let error = ensure_local(&[project], &|p| p == file, &|_| {}).unwrap_err();
        assert!(error.contains(".claude") && error.contains("only in the cloud"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_file_that_downloads_in_time_lets_the_start_go_on() {
        let (root, project) = tree();
        let file = root.path().join("Applications/.claude/agents/a.md");
        let local = RefCell::new(HashSet::new());
        let probe = |p: &Path| p == file && !local.borrow().contains(p);
        ensure_local(&[project], &probe, &|files| local.borrow_mut().extend(files.iter().cloned())).unwrap();
    }

    #[test]
    fn a_local_project_asks_for_no_download() {
        let (_root, project) = tree();
        ensure_local(&[project], &|_| false, &|_| panic!("no download")).unwrap();
    }

    #[test]
    fn more_than_200_files_all_download() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..350).map(|i| dir.path().join(format!("f{i}"))).collect();
        run_helpers(&files, Duration::from_secs(20), SLOTS, &|file| {
            let mut c = Command::new("/usr/bin/touch");
            c.arg(format!("{}.done", file.display()));
            c
        });
        assert!(files.iter().all(|f| PathBuf::from(format!("{}.done", f.display())).exists()));
    }

    #[test]
    fn one_blocked_file_does_not_stop_the_others_and_ends_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = (0..40).map(|i| dir.path().join(format!("f{i}"))).collect();
        let started = Instant::now();
        run_helpers(&files, Duration::from_secs(2), SLOTS, &|file| {
            let mut c = Command::new("/bin/sh");
            if file.ends_with("f3") {
                c.args(["-c", "sleep 30"]);
            } else {
                c.arg("-c").arg(format!("touch '{}.done'", file.display()));
            }
            c
        });
        assert!(started.elapsed() < Duration::from_secs(4));
        for f in files.iter().filter(|f| !f.ends_with("f3")) {
            assert!(PathBuf::from(format!("{}.done", f.display())).exists(), "{f:?}");
        }
    }

    #[test]
    fn a_skill_asset_does_not_block_but_a_skill_file_does() {
        let (root, project) = tree();
        let skill = root.path().join("Applications/.claude/skills/x");
        std::fs::create_dir_all(skill.join("assets")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "x").unwrap();
        std::fs::write(skill.join("assets/big.bin"), "x").unwrap();
        let asset = skill.join("assets/big.bin");
        ensure_local(&[project.clone()], &|p| p == asset, &|_| panic!("asset must not block")).unwrap();
        let md = skill.join("SKILL.md");
        assert!(ensure_local(&[project], &|p| p == md, &|_| {}).is_err());
    }

    #[test]
    fn a_large_unrelated_folder_does_not_hide_a_blocking_file() {
        let (root, project) = tree();
        let other = root.path().join("Applications/.claude/projects");
        std::fs::create_dir_all(&other).unwrap();
        for i in 0..6000 {
            std::fs::write(other.join(format!("t{i}.jsonl")), "x").unwrap();
        }
        let file = root.path().join("Applications/.claude/agents/a.md");
        assert_eq!(online_only_config(&[project], &|p| p == file), vec![file]);
    }

    #[test]
    fn an_import_of_a_memory_file_blocks() {
        let (root, project) = tree();
        std::fs::write(project.join("CLAUDE.md"), "see @docs/rules.md please").unwrap();
        let imported = project.join("docs/rules.md");
        assert_eq!(online_only_config(&[project], &|p| p == imported), vec![imported]);
        let _ = root;
    }

    #[test]
    fn the_download_helper_is_killed_at_the_limit() {
        let started = Instant::now();
        // `/bin/cat` of a fifo blocks like a read of an online-only file.
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("f");
        assert!(Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        download(&[fifo], Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
