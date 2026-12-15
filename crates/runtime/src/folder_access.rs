//! The check that a provider's working folder can be read, before CodeBot starts a provider (Claude Code, Codex, ...)
//! in it, and the texts of a refused folder.
//!
//! On macOS the privacy control (TCC) can refuse the app a folder (Desktop, Documents, a cloud folder of a File Provider
//! such as `~/Library/CloudStorage/...`). A provider CLI that starts in such a folder stops at once ("Can't read the
//! current directory (EPERM)"). The app then must not start the CLI, must not continue the turn again and again, and
//! must tell the user how to allow the folder.
use std::io;
use std::path::{Path, PathBuf};

/// Why a folder can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderBlock {
    /// The system refused access (EPERM / EACCES: macOS privacy, file permissions).
    Blocked,
    /// The folder does not exist, or it is not a folder.
    Missing,
}

/// The start of the text of a refused folder (the renderer finds it with the same text).
pub const BLOCKED_PREFIX: &str = "CodeBot can't open this folder.";
/// The start of the text of a missing folder.
pub const MISSING_PREFIX: &str = "CodeBot can't find this folder:";
/// The macOS privacy page "Full Disk Access".
pub const FULL_DISK_ACCESS_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
/// The macOS privacy page "Files and Folders".
pub const FILES_AND_FOLDERS_URL: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders";

/// The block of an I/O error of a folder, `None` for another error (the caller then lets the provider try).
pub fn io_block(error: &io::Error) -> Option<FolderBlock> {
    match error.kind() {
        io::ErrorKind::PermissionDenied => Some(FolderBlock::Blocked),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Some(FolderBlock::Missing),
        _ => match error.raw_os_error() {
            // EPERM, EACCES (the same numbers on macOS and Linux).
            Some(1 | 13) => Some(FolderBlock::Blocked),
            _ => None,
        },
    }
}

/// Opens the folder for reading, as the provider CLI does at its start. `Ok` also for an error that is not a block.
pub fn check_folder(path: &Path) -> Result<(), FolderBlock> {
    match std::fs::read_dir(path) {
        Ok(_) => Ok(()),
        Err(error) => io_block(&error).map_or(Ok(()), Err),
    }
}

/// The user's home folder (`HOME`, else `USERPROFILE`).
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).filter(|home| !home.is_empty()).map(PathBuf::from)
}

/// The path as the user reads it: the home folder as `~`.
pub fn display_path(path: &str, home: Option<&Path>) -> String {
    if let Some(home) = home.and_then(Path::to_str).map(|home| home.trim_end_matches(['/', '\\'])).filter(|home| !home.is_empty()) {
        if path == home {
            return "~".to_string();
        }
        if let Some(rest) = path.strip_prefix(home).filter(|rest| rest.starts_with(['/', '\\'])) {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// A folder of a cloud service (a File Provider folder or iCloud Drive), for which macOS asks separately.
pub fn is_cloud_folder(path: &str) -> bool {
    path.contains("/Library/CloudStorage/") || path.ends_with("/Library/CloudStorage") || path.contains("/Library/Mobile Documents/")
}

/// The macOS privacy page for the folder: "Files and Folders" for Desktop, Documents, Downloads and removable or
/// network volumes, else "Full Disk Access".
pub fn privacy_settings_url(path: &str, home: Option<&Path>) -> &'static str {
    let shown = display_path(path, home);
    let standard = ["~/Desktop", "~/Documents", "~/Downloads"].iter().any(|top| shown == *top || shown.starts_with(&format!("{top}/")));
    if standard || path.starts_with("/Volumes/") { FILES_AND_FOLDERS_URL } else { FULL_DISK_ACCESS_URL }
}

/// The text that the chat shows for the folder. It names the path (the home folder as `~`, so that the renderer does
/// not hide it as technical output) and the fix.
pub fn folder_message(path: &str, block: FolderBlock, home: Option<&Path>) -> String {
    let shown = display_path(path, home);
    match block {
        FolderBlock::Missing => format!("{MISSING_PREFIX} {shown}. Choose another folder for the agent, or make the folder again, then try again."),
        FolderBlock::Blocked if cfg!(target_os = "macos") => {
            let cloud = if is_cloud_folder(path) { " macOS must also allow CodeBot to use this cloud folder." } else { "" };
            format!("{BLOCKED_PREFIX} macOS blocked it: {shown}. Open Privacy settings and allow CodeBot (Full Disk Access or Files and Folders), then try again.{cloud}")
        }
        FolderBlock::Blocked => format!("{BLOCKED_PREFIX} The system refused access: {shown}. Give CodeBot permission to read this folder, then try again."),
    }
}

/// [`check_folder`] with the text of [`folder_message`].
pub fn check_working_folder(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Ok(());
    }
    check_folder(Path::new(path)).map_err(|block| folder_message(path, block, home_dir().as_deref()))
}

/// Whether a provider failure is a refused working folder: the text of [`folder_message`], or what a CLI writes when it
/// can't read the folder that it started in (Claude Code: "Can't read the current directory (EPERM)"; Node:
/// "EPERM: operation not permitted, uv_cwd").
pub fn is_blocked_folder_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    text.contains(BLOCKED_PREFIX)
        || text.contains(MISSING_PREFIX)
        || lower.contains("can't read the current directory")
        || lower.contains("cannot read the current directory")
        || (lower.contains("uv_cwd") && (lower.contains("eperm") || lower.contains("eacces") || lower.contains("enoent")))
}

/// The block that a CLI failure text names: `Missing` for ENOENT, else `Blocked`. `None` when it is not a folder failure.
pub fn text_block(text: &str) -> Option<FolderBlock> {
    if !is_blocked_folder_text(text) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    Some(if text.contains(MISSING_PREFIX) || lower.contains("(enoent") || lower.contains("enoent:") { FolderBlock::Missing } else { FolderBlock::Blocked })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("codebot-folder-access-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_readable_folder_passes_and_a_missing_one_is_missing() {
        let dir = scratch("missing");
        assert_eq!(check_folder(&dir), Ok(()));
        assert_eq!(check_folder(&dir.join("gone")), Err(FolderBlock::Missing));
        let file = dir.join("file.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(check_folder(&file), Err(FolderBlock::Missing));
        assert!(check_working_folder("").is_ok());
        assert!(check_working_folder(&dir.join("gone").to_string_lossy()).unwrap_err().starts_with(MISSING_PREFIX));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_without_read_permission_is_blocked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("locked");
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let result = check_folder(&locked);
        let root = std::fs::read_dir(&locked).is_ok();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        // root can read any folder, so only a normal user sees the block.
        if !root {
            assert_eq!(result, Err(FolderBlock::Blocked));
        }
    }

    #[test]
    fn io_errors_map_to_blocks() {
        assert_eq!(io_block(&io::Error::from_raw_os_error(1)), Some(FolderBlock::Blocked));
        assert_eq!(io_block(&io::Error::from_raw_os_error(13)), Some(FolderBlock::Blocked));
        assert_eq!(io_block(&io::Error::from(io::ErrorKind::PermissionDenied)), Some(FolderBlock::Blocked));
        assert_eq!(io_block(&io::Error::from(io::ErrorKind::NotFound)), Some(FolderBlock::Missing));
        assert_eq!(io_block(&io::Error::from(io::ErrorKind::TimedOut)), None);
    }

    #[test]
    fn the_message_names_the_folder_with_the_home_as_tilde() {
        let home = Path::new("/Users/me");
        let cloud = "/Users/me/Library/CloudStorage/CloudSync-CloudSync/Applications/Project";
        let text = folder_message(cloud, FolderBlock::Blocked, Some(home));
        assert!(text.starts_with(BLOCKED_PREFIX), "{text}");
        assert!(text.contains("~/Library/CloudStorage/CloudSync-CloudSync/Applications/Project"), "{text}");
        assert!(!text.contains("/Users/"), "{text}");
        if cfg!(target_os = "macos") {
            assert!(text.contains("macOS blocked it"), "{text}");
            assert!(text.contains("cloud folder"), "{text}");
        }
        assert!(is_blocked_folder_text(&text));
        assert_eq!(text_block(&text), Some(FolderBlock::Blocked));
        assert_eq!(display_path("/Users/me", Some(home)), "~");
        assert_eq!(display_path("/Users/meme/x", Some(home)), "/Users/meme/x");
        assert_eq!(display_path("/Volumes/Disk", Some(home)), "/Volumes/Disk");
    }

    #[test]
    fn the_privacy_page_follows_the_folder() {
        let home = Path::new("/Users/me");
        assert_eq!(privacy_settings_url("/Users/me/Desktop/app", Some(home)), FILES_AND_FOLDERS_URL);
        assert_eq!(privacy_settings_url("/Users/me/Documents", Some(home)), FILES_AND_FOLDERS_URL);
        assert_eq!(privacy_settings_url("/Volumes/USB/app", Some(home)), FILES_AND_FOLDERS_URL);
        assert_eq!(privacy_settings_url("/Users/me/Library/CloudStorage/X/app", Some(home)), FULL_DISK_ACCESS_URL);
        assert_eq!(privacy_settings_url("/Users/me/DesktopCopy", Some(home)), FULL_DISK_ACCESS_URL);
    }

    #[test]
    fn cli_failures_of_the_working_folder_are_found() {
        let claude = "Claude Code process exited with code 1. stderr: Can't read the current directory (EPERM). Start Claude Code from a different directory.";
        assert!(is_blocked_folder_text(claude));
        assert_eq!(text_block(claude), Some(FolderBlock::Blocked));
        assert!(is_blocked_folder_text("Error: EPERM: operation not permitted, uv_cwd"));
        assert_eq!(text_block("Error: ENOENT: no such file or directory, uv_cwd"), Some(FolderBlock::Missing));
        assert!(!is_blocked_folder_text("Claude Code process exited with code 1"));
        assert!(!is_blocked_folder_text("EPERM: operation not permitted, open '/tmp/x'"));
        assert_eq!(text_block("rate limit"), None);
    }

    #[test]
    fn a_refused_folder_is_a_permission_failure_not_a_provider_exit() {
        use crate::provider_errors::classify_failure_text;
        let claude = "Claude Code process exited with code 1. stderr: Can't read the current directory (EPERM). Start Claude Code from a different directory.";
        assert_eq!(classify_failure_text(claude), "permission");
        let home = Path::new("/Users/me");
        assert_eq!(classify_failure_text(&folder_message("/Users/me/Desktop/x", FolderBlock::Blocked, Some(home))), "permission");
        assert_eq!(classify_failure_text(&folder_message("/Users/me/gone", FolderBlock::Missing, Some(home))), "not_found");
        assert_eq!(classify_failure_text("Claude Code process exited with code 1"), "unknown");
    }
}
