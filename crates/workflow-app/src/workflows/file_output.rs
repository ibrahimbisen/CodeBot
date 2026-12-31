//! The File output of a workflow: the text a step gives is written to a file on this computer.
//!
//! The `path` field of the output is an absolute path or a path that starts with `~/`. A path that ends with a slash,
//! or that is a folder, gets a new file for each run (`<workflow>-<time>.txt`). The path is not a template: text from
//! a trigger must never choose where a file goes. A path with `..`, a dot-name, an app bundle, a path outside home (except
//! external disks, iCloud Drive and the cloud sync folders) and a path in the data folder of the app are refused. On
//! Windows, `AppData` and the PowerShell folders are refused too.
use std::path::{Component, Path, PathBuf};

const MAX_NUMBERED_FILES: usize = 1_000;

/// Why a path was refused: the key of the error text.
#[derive(Debug, PartialEq, Eq)]
pub enum PathProblem {
    Missing,
    Invalid,
}

impl PathProblem {
    pub fn key(&self) -> &'static str {
        match self {
            Self::Missing => "error.workflow.outputPathMissing",
            Self::Invalid => "error.workflow.outputPathInvalid",
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// The characters of a workflow title that can be in a file name.
fn file_stem(title: &str) -> String {
    let stem: String = title
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ') { c } else { '-' })
        .collect();
    let stem = stem.trim().trim_matches('-').to_owned();
    if stem.is_empty() { "workflow".to_owned() } else { stem.chars().take(60).collect() }
}

/// The path with its symbolic links followed: the deepest part that exists is resolved, the rest is added as it is.
fn resolved(path: &Path) -> PathBuf {
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    let mut base = path.to_path_buf();
    loop {
        if let Ok(real) = base.canonicalize() {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (base.file_name().map(ToOwned::to_owned), base.parent().map(Path::to_path_buf)) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                base = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The names of the parts of a path below a place, refused when one is a dot-name or an app bundle.
fn clean_below(parts: &[String]) -> bool {
    parts.iter().all(|name| !name.starts_with('.') && !name.ends_with(".app"))
}

fn part_name(name: &str) -> String {
    let name = if cfg!(windows) { name.trim_end_matches(['.', ' ']) } else { name };
    name.to_lowercase()
}

fn runs_by_itself(parts: &[String]) -> bool {
    parts.first().is_some_and(|first| first == "appdata")
        || parts.iter().any(|part| part == "powershell" || part == "windowspowershell")
}

/// A file may be written only inside the home folder of the person, after symbolic links are followed. Dot-files and
/// dot-folders (`.zshrc`, `.ssh`), `Library`, app bundles and the data folder of the app are refused. Three places are
/// allowed on purpose: external disks (`/Volumes/<disk>/...`), iCloud Drive (`~/Library/Mobile Documents/com~apple~CloudDocs`)
/// and the folders of cloud sync apps (`~/Library/CloudStorage/<app>/...`). The dot and app rules hold there too.
fn allowed_place(path: &Path, home: Option<&Path>, data_folder: &Path) -> Result<(), PathProblem> {
    let (real, real_data) = (resolved(path), resolved(data_folder));
    if real.starts_with(&real_data) {
        return Err(PathProblem::Invalid);
    }
    let names = |inside: &Path| -> Option<Vec<String>> {
        inside
            .components()
            .map(|part| match part {
                Component::Normal(name) => Some(part_name(&name.to_string_lossy())),
                _ => None,
            })
            .collect()
    };
    // An external disk: `/Volumes/<disk>/<file>`. The disk name and the path are read after links are followed, so the
    // start disk (`/Volumes/Macintosh HD` is a link to `/`) does not open the whole system.
    if let Ok(inside) = real.strip_prefix(resolved(Path::new("/Volumes"))) {
        let parts = names(inside).ok_or(PathProblem::Invalid)?;
        return if parts.len() >= 2 && clean_below(&parts) { Ok(()) } else { Err(PathProblem::Invalid) };
    }
    let home = home.ok_or(PathProblem::Invalid)?;
    let inside = real.strip_prefix(resolved(home)).map_err(|_| PathProblem::Invalid)?;
    let parts = names(inside).ok_or(PathProblem::Invalid)?;
    if parts.is_empty() || (cfg!(windows) && runs_by_itself(&parts)) {
        return Err(PathProblem::Invalid);
    }
    let below = match parts.as_slice() {
        [library, rest @ ..] if library == "library" => match rest {
            [documents, icloud, below @ ..] if documents == "mobile documents" && icloud == "com~apple~clouddocs" && !below.is_empty() => below,
            [storage, _app, below @ ..] if storage == "cloudstorage" && !below.is_empty() => below,
            _ => return Err(PathProblem::Invalid),
        },
        all => all,
    };
    if clean_below(below) { Ok(()) } else { Err(PathProblem::Invalid) }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Place {
    pub file: PathBuf,
    pub automatic: bool,
}

/// The file to write: `raw` as the person typed it, the folder the app keeps its data in, the workflow title and the
/// time of the write (ISO, from `js::iso`).
pub fn target(raw: &str, home: Option<&Path>, data_folder: &Path, title: &str, iso_time: &str) -> Result<Place, PathProblem> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(PathProblem::Missing);
    }
    let is_folder_name = raw.ends_with('/') || raw.ends_with('\\');
    let expanded = match raw.strip_prefix('~') {
        Some("") => home.map(Path::to_path_buf),
        Some(rest) if rest.starts_with('/') || rest.starts_with('\\') => {
            home.map(|home| home.join(rest.trim_start_matches(['/', '\\'])))
        }
        Some(_) => None,
        None => Some(PathBuf::from(raw)),
    }
    .ok_or(PathProblem::Invalid)?;
    if !expanded.is_absolute() || expanded.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(PathProblem::Invalid);
    }
    if expanded.starts_with(data_folder) {
        return Err(PathProblem::Invalid);
    }
    let automatic = is_folder_name || expanded.is_dir();
    let file = if automatic {
        let time: String = iso_time.chars().take_while(|c| *c != '.').map(|c| if c == ':' { '-' } else { c }).collect();
        expanded.join(format!("{}-{time}.txt", file_stem(title)))
    } else if expanded.file_name().is_none() {
        return Err(PathProblem::Invalid);
    } else {
        expanded
    };
    // The place is checked for the file itself, so a new file in the root of a disk or a sync folder is fine.
    allowed_place(&file, home, data_folder)?;
    Ok(Place { file, automatic })
}

/// The target for the app: `~` is the home folder of the person.
pub fn target_here(raw: &str, data_folder: &Path, title: &str, iso_time: &str) -> Result<Place, PathProblem> {
    target(raw, home().as_deref(), data_folder, title, iso_time)
}

fn numbered(path: &Path, number: usize) -> PathBuf {
    let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let ending = path.extension().map(|ending| format!(".{}", ending.to_string_lossy())).unwrap_or_default();
    path.with_file_name(format!("{stem} ({number}){ending}"))
}

fn reserve_free_name(path: &Path) -> std::io::Result<PathBuf> {
    let mut candidate = path.to_path_buf();
    for number in 2..=MAX_NUMBERED_FILES {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => candidate = numbered(path, number),
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
}

pub fn write(place: &Place, text: &str) -> std::io::Result<PathBuf> {
    let path = place.file.as_path();
    let folder = path.parent().ok_or_else(|| std::io::Error::other("The path has no folder."))?;
    std::fs::create_dir_all(folder)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = folder.join(format!(".{name}.codebot-{}.tmp", uuid::Uuid::new_v4()));
    let body = if text.ends_with('\n') { text.to_owned() } else { format!("{text}\n") };
    let remove_temporary = |_: &std::io::Error| {
        let _ = std::fs::remove_file(&temporary);
    };
    std::fs::write(&temporary, body).inspect_err(remove_temporary)?;
    let file = if place.automatic { reserve_free_name(path).inspect_err(remove_temporary)? } else { path.to_path_buf() };
    std::fs::rename(&temporary, &file).inspect_err(|error| {
        remove_temporary(error);
        if place.automatic {
            let _ = std::fs::remove_file(&file);
        }
    })?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: &str = "2026-12-16T10:20:30.123Z";

    fn go(raw: &str) -> Result<PathBuf, PathProblem> {
        target(raw, Some(Path::new("/home/me")), Path::new("/home/me/data"), "Morning brief!", TIME).map(|place| place.file)
    }

    #[cfg(unix)]
    #[test]
    fn a_file_path_is_kept_and_a_home_path_is_opened() {
        assert_eq!(go("~/notes/out.md"), Ok(PathBuf::from("/home/me/notes/out.md")));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_path_gets_a_new_file_name() {
        assert_eq!(go("~/notes/"), Ok(PathBuf::from("/home/me/notes/Morning brief-2026-12-16T10-20-30.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn a_wrong_path_is_refused() {
        assert_eq!(go("  "), Err(PathProblem::Missing));
        assert_eq!(go("out.txt"), Err(PathProblem::Invalid));
        assert_eq!(go("/tmp/../etc/passwd"), Err(PathProblem::Invalid));
        assert_eq!(go("~other/x"), Err(PathProblem::Invalid));
        assert_eq!(go("/home/me/data/x.txt"), Err(PathProblem::Invalid));
    }

    #[cfg(unix)]
    #[test]
    fn a_path_outside_home_is_refused() {
        assert_eq!(go("/tmp/out.txt"), Err(PathProblem::Invalid));
        assert_eq!(go("/etc/hosts"), Err(PathProblem::Invalid));
        assert_eq!(go("/private/tmp/out.txt"), Err(PathProblem::Invalid));
    }

    #[cfg(unix)]
    #[test]
    fn dot_files_and_system_places_are_refused() {
        for raw in ["~/.zshrc", "~/.ssh/authorized_keys", "~/notes/.hidden", "~/Library/LaunchAgents/x.plist", "~/library/x", "~/Apps/My.app/x"] {
            assert_eq!(go(raw), Err(PathProblem::Invalid), "{raw}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn disks_and_cloud_folders_are_allowed_but_not_their_dot_files() {
        assert!(go("~/Library/CloudStorage/Dropbox/").is_ok());
        assert!(go("/Volumes/Backup/").is_ok());
        for raw in [
            "~/Library/Mobile Documents/com~apple~CloudDocs/out.txt",
            "~/Library/CloudStorage/Dropbox/notes/out.txt",
            "~/Library/CloudStorage/CloudSync-Work/out.txt",
        ] {
            assert_eq!(go(raw), Ok(PathBuf::from(raw.replacen('~', "/home/me", 1))), "{raw}");
        }
        for raw in [
            "~/Library/Mobile Documents/com~apple~CloudDocs",
            "~/Library/Mobile Documents/com~apple~CloudDocs/.hidden",
            "~/Library/Mobile Documents/com~apple~Notes/x.txt",
            "~/Library/CloudStorage/Dropbox",
            "~/Library/CloudStorage/Dropbox/.config/x",
            "~/Library/CloudStorage/Dropbox/My.app/x",
            "~/Library/Preferences/x.plist",
            "/Volumes/Disk/.ssh/x",
            "/Volumes/Disk",
            "/Volumes/Disk/My.app/x",
        ] {
            assert_eq!(go(raw), Err(PathProblem::Invalid), "{raw}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_stay_in_home_and_out_of_places_that_run_by_themselves() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("me");
        let data = home.join("data");
        std::fs::create_dir_all(home.join("notes")).unwrap();
        std::fs::create_dir_all(home.join("AppData\\Roaming")).unwrap();
        let go = |raw: &str| target(raw, Some(&home), &data, "Morning brief", TIME).map(|place| place.file);
        assert_eq!(go("~\\notes\\out.md"), Ok(home.join("notes\\out.md")));
        assert!(go("~/notes/").is_ok());
        assert!(go(&format!("{}\\notes\\out.md", home.display())).is_ok());
        for raw in [
            "~\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\x.bat",
            "~\\appdata.\\x.txt",
            "~\\Documents\\PowerShell\\profile.ps1",
            "~\\Documents\\WindowsPowerShell.\\profile.ps1",
            "~\\OneDrive\\Documents\\PowerShell\\x.ps1",
            "~\\.ssh\\authorized_keys",
            "~\\data\\x.txt",
            "C:\\Windows\\x.txt",
            "\\x.txt",
        ] {
            assert_eq!(go(raw), Err(PathProblem::Invalid), "{raw}");
        }
    }

    #[test]
    fn a_link_that_leaves_home_or_reaches_a_dot_folder_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (home, outside) = (root.path().join("home"), root.path().join("outside"));
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, home.join("out")).unwrap();
            std::os::unix::fs::symlink(home.join(".config"), home.join("cfg")).unwrap();
            let run = |raw: &str| target(raw, Some(&home), &home.join("data"), "t", TIME);
            assert_eq!(run("~/out/x.txt"), Err(PathProblem::Invalid));
            assert_eq!(run("~/cfg/x.txt"), Err(PathProblem::Invalid));
            assert!(run("~/fine/x.txt").is_ok());
        }
    }

    #[test]
    fn the_text_is_written_with_a_new_line_and_the_folders_are_made() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a").join("b.txt");
        let place = Place { file: path.clone(), automatic: false };
        write(&place, "one").unwrap();
        write(&place, "two\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn two_results_with_the_same_automatic_name_are_both_kept() {
        let folder = tempfile::tempdir().unwrap();
        let place = Place { file: folder.path().join("Brief-2026-12-16T10-20-30.txt"), automatic: true };
        let first = write(&place, "one").unwrap();
        let second = write(&place, "two").unwrap();
        assert_eq!(first, place.file);
        assert_eq!(second, folder.path().join("Brief-2026-12-16T10-20-30 (2).txt"));
        assert_eq!(std::fs::read_to_string(first).unwrap(), "one\n");
        assert_eq!(std::fs::read_to_string(second).unwrap(), "two\n");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    }
}
