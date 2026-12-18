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
pub const DOWNLOAD_LIMIT: Duration = Duration::from_secs(5);
const MAX_ENTRIES: usize = 5000;
const MAX_DEPTH: usize = 4;
const LOOSE_FILES: [&str; 3] = ["CLAUDE.md", "CLAUDE.local.md", ".mcp.json"];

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

fn collect(dir: &Path, depth: usize, budget: &mut usize, probe: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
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
                collect(&path, depth + 1, budget, probe, out);
            }
        } else if probe(&path) {
            out.push(path);
        }
    }
}

/// The online-only setup files of the folders and of all their parent folders.
pub fn online_only_config(folders: &[PathBuf], probe: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut found = Vec::new();
    let mut budget = MAX_ENTRIES;
    for folder in folders {
        for dir in folder.ancestors() {
            if dir.as_os_str().is_empty() || seen.iter().any(|s| s == dir) {
                continue;
            }
            seen.push(dir.to_path_buf());
            collect(&dir.join(".claude"), 0, &mut budget, probe, &mut found);
            for name in LOOSE_FILES {
                let file = dir.join(name);
                if probe(&file) {
                    found.push(file);
                }
            }
        }
    }
    found
}

/// Asks the system to download the files: a helper process reads them, and is killed after `limit`.
pub fn download(files: &[PathBuf], limit: Duration) {
    let Ok(mut child) = Command::new("/bin/cat").args(files.iter().take(200)).stdout(Stdio::null()).stderr(Stdio::null()).spawn() else {
        return;
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if start.elapsed() >= limit => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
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
    match tokio::time::timeout(Duration::from_secs(15), checked).await {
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
