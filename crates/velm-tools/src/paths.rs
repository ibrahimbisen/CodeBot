//! Where a tool may write a file (`velm_export_board`'s `save_to`): a new file in a folder that exists, and never in a
//! folder Velm keeps its boards in. That is velmd's data folder (CodeBot's own boards, `<app data>/velm`, which
//! velmd reads as boards and pictures) and the native Velm app's data folder (`<base>/Vellum`, the rule of
//! `codebot_velm_host::settings::check_data_dir`). Both the path as given and the path with its folders' links
//! resolved are checked, so a link cannot lead into them.

use std::path::{Component, Path, PathBuf};

use crate::answer::{Failure, Outcome};

/// The bases the native app keeps `Vellum` in (vellum-app `editor.rs::data_directory`): macOS
/// `~/Library/Application Support`, Windows `%APPDATA%` (`AppData\Roaming`), Linux `~/.local/share`.
const NATIVE_BASES: &[&[&str]] = &[&["application support"], &["appdata", "roaming"], &[".local", "share"]];

/// The path's folders and name, lower case (macOS and Windows ignore case), with both separators read as one, so a
/// Windows path reads the same on every system (tests).
fn parts(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .to_lowercase()
        .replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .map(str::to_owned)
        .collect()
}

/// True when `path` is, or is inside, the native Velm app's data folder.
pub fn in_native_app_folder(path: &Path) -> bool {
    let parts = parts(path);
    parts.iter().enumerate().any(|(at, part)| {
        part == "vellum"
            && NATIVE_BASES.iter().any(|base| at >= base.len() && parts[at - base.len()..at].iter().eq(base.iter()))
    })
}

/// True when `path` is `folder` or inside it (case ignored).
pub fn inside(path: &Path, folder: &Path) -> bool {
    let (path, folder) = (parts(path), parts(folder));
    !folder.is_empty() && path.len() >= folder.len() && path[..folder.len()] == folder[..]
}

/// The folder a file may not be written in, or `None`.
fn protected(path: &Path, data_dir: Option<&Path>) -> Option<&'static str> {
    if in_native_app_folder(path) {
        return Some("the native Velm app's data folder");
    }
    data_dir.filter(|dir| inside(path, dir)).map(|_| "the folder Velm keeps CodeBot's boards in")
}

/// Checks that `text` names a new file the tools may write, and answers it with its folder's links resolved.
/// `data_dir` is velmd's data folder (from the locator).
pub fn new_file(text: &str, field: &str, data_dir: Option<&Path>) -> Outcome<PathBuf> {
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(Failure::new(format!("{field} must be an absolute path.")));
    }
    if path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(Failure::new(format!("{field} must not contain \"..\". Give the folder's own path.")));
    }
    let Some(name) = path.file_name() else {
        return Err(Failure::new(format!("{field} must end in a file name.")));
    };
    // A link (even one that leads nowhere) counts as being there: the file is never written through it.
    if path.symlink_metadata().is_ok() {
        return Err(Failure::new(format!("{field}: {} already exists. Choose a new file name.", path.display())));
    }
    let Some(folder) = path.parent().filter(|folder| folder.is_dir()) else {
        return Err(Failure::new(format!("{field}: the folder of {} does not exist.", path.display())));
    };
    let real = folder
        .canonicalize()
        .map_err(|e| Failure::new(format!("{field}: the folder of {} cannot be read ({e}).", path.display())))?
        .join(name);
    let data_real = data_dir.and_then(|dir| dir.canonicalize().ok());
    for candidate in [&path, &real] {
        for dir in [data_dir, data_real.as_deref()] {
            if let Some(place) = protected(candidate, dir) {
                return Err(Failure::new(format!(
                    "{field}: {} is in {place}, where CodeBot writes no files. Choose another folder.",
                    path.display()
                )));
            }
        }
    }
    Ok(real)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_apps_folders_are_recognised_on_every_system() {
        for yes in [
            "/Users/me/Library/Application Support/Vellum",
            "/Users/me/Library/Application Support/vellum/boards/plan.vellum",
            r"C:\Users\me\AppData\Roaming\Vellum\x.png",
            "/home/me/.local/share/Vellum/blobs/a",
        ] {
            assert!(in_native_app_folder(Path::new(yes)), "{yes}");
        }
        for no in [
            "/Users/me/Library/Application Support/Vellum Notes/x.png",
            "/Users/me/Vellum/x.png",
            "/Users/me/Desktop/x.png",
            r"C:\Users\me\AppData\Local\Vellum\x.png",
        ] {
            assert!(!in_native_app_folder(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn a_new_file_in_an_ordinary_folder_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("board.png");
        let path = new_file(wanted.to_str().unwrap(), "save_to", None).unwrap();
        assert_eq!(path, dir.path().canonicalize().unwrap().join("board.png"));
    }

    #[test]
    fn relative_existing_and_folderless_paths_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("taken.png");
        std::fs::write(&taken, b"x").unwrap();
        let error = |text: &str| new_file(text, "save_to", None).unwrap_err().message;
        assert!(error("board.png").contains("absolute path"));
        assert!(error(taken.to_str().unwrap()).contains("already exists"));
        assert!(error(dir.path().join("no/such/folder.png").to_str().unwrap()).contains("does not exist"));
        assert!(error(dir.path().join("a/../b.png").to_str().unwrap()).contains(".."));
    }

    #[test]
    fn velmds_data_folder_is_refused_also_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("velm");
        std::fs::create_dir_all(data.join("boards")).unwrap();
        let inside_data = data.join("boards").join("export.vellum");
        let refused = new_file(inside_data.to_str().unwrap(), "save_to", Some(&data)).unwrap_err().message;
        assert!(refused.contains("keeps CodeBot's boards"), "{refused}");
        #[cfg(unix)]
        {
            let link = dir.path().join("elsewhere");
            std::os::unix::fs::symlink(data.join("boards"), &link).unwrap();
            let through = link.join("export.png");
            assert!(new_file(through.to_str().unwrap(), "save_to", Some(&data)).is_err());
            let dangling = dir.path().join("dangling.png");
            std::os::unix::fs::symlink(dir.path().join("nothing"), &dangling).unwrap();
            assert!(new_file(dangling.to_str().unwrap(), "save_to", None).unwrap_err().message.contains("already exists"));
        }
        assert!(new_file(dir.path().join("out.png").to_str().unwrap(), "save_to", Some(&data)).is_ok());
    }
}
