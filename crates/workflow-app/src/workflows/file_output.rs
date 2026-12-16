//! The File output of a workflow: the text a step gives is written to a file on this computer.
//!
//! The `path` field of the output is an absolute path or a path that starts with `~/`. A path that ends with a slash,
//! or that is a folder, gets a new file for each run (`<workflow>-<time>.txt`). The path is not a template: text from
//! a trigger must never choose where a file goes. A path with `..` and a path in the data folder of the app are refused.
use std::path::{Component, Path, PathBuf};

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

/// The file to write: `raw` as the person typed it, the folder the app keeps its data in, the workflow title and the
/// time of the write (ISO, from `js::iso`).
pub fn target(raw: &str, home: Option<&Path>, data_folder: &Path, title: &str, iso_time: &str) -> Result<PathBuf, PathProblem> {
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
    if is_folder_name || expanded.is_dir() {
        let time: String = iso_time.chars().take_while(|c| *c != '.').map(|c| if c == ':' { '-' } else { c }).collect();
        return Ok(expanded.join(format!("{}-{time}.txt", file_stem(title))));
    }
    if expanded.file_name().is_none() {
        return Err(PathProblem::Invalid);
    }
    Ok(expanded)
}

/// The target for the app: `~` is the home folder of the person.
pub fn target_here(raw: &str, data_folder: &Path, title: &str, iso_time: &str) -> Result<PathBuf, PathProblem> {
    target(raw, home().as_deref(), data_folder, title, iso_time)
}

/// Writes the text and a final new line. The file is written beside its place and then moved, so a reader never sees
/// half a file. The folders of the path are made when they are missing.
pub fn write(path: &Path, text: &str) -> std::io::Result<()> {
    let folder = path.parent().ok_or_else(|| std::io::Error::other("The path has no folder."))?;
    std::fs::create_dir_all(folder)?;
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let temporary = folder.join(format!(".{name}.codebot-{}.tmp", std::process::id()));
    let body = if text.ends_with('\n') { text.to_owned() } else { format!("{text}\n") };
    std::fs::write(&temporary, body)?;
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIME: &str = "2026-12-16T10:20:30.123Z";

    fn go(raw: &str) -> Result<PathBuf, PathProblem> {
        target(raw, Some(Path::new("/home/me")), Path::new("/home/me/data"), "Morning brief!", TIME)
    }

    #[test]
    fn a_file_path_is_kept_and_a_home_path_is_opened() {
        assert_eq!(go("/tmp/out.txt"), Ok(PathBuf::from("/tmp/out.txt")));
        assert_eq!(go("~/notes/out.md"), Ok(PathBuf::from("/home/me/notes/out.md")));
    }

    #[test]
    fn a_folder_path_gets_a_new_file_name() {
        assert_eq!(go("~/notes/"), Ok(PathBuf::from("/home/me/notes/Morning brief-2026-12-16T10-20-30.txt")));
    }

    #[test]
    fn a_wrong_path_is_refused() {
        assert_eq!(go("  "), Err(PathProblem::Missing));
        assert_eq!(go("out.txt"), Err(PathProblem::Invalid));
        assert_eq!(go("/tmp/../etc/passwd"), Err(PathProblem::Invalid));
        assert_eq!(go("~other/x"), Err(PathProblem::Invalid));
        assert_eq!(go("/home/me/data/x.txt"), Err(PathProblem::Invalid));
    }

    #[test]
    fn the_text_is_written_with_a_new_line_and_the_folders_are_made() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a").join("b.txt");
        write(&path, "one").unwrap();
        write(&path, "two\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }
}
