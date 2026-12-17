//! The file of an agent workspace that an owner or admin opens from another computer (`GET /v1/workspace-files`).
use std::path::{Path, PathBuf};

use codebot_workspace::error::{Error, Result};
use codebot_workspace::paths::{is_inside, real_path, resolve_inside, resolve_roots};

/// The real path of the file `path`, with the path checks of the explorer: it must be in a folder of the agent after each
/// link and `..`, and it must not be in the data of the app. The folder of the agents can be in that data (a test
/// profile), so `agents_folder` stays open.
pub fn readable_file(folders: &[String], user_data: &Path, agents_folder: Option<&Path>, path: &str) -> Result<PathBuf> {
    let real = resolve_inside(&resolve_roots(folders), path)?.real;
    let holds = |folder: &Path| real_path(folder).is_ok_and(|folder| is_inside(&folder, &real));
    let private = !agents_folder.is_some_and(|folder| is_inside(user_data, folder) && holds(folder));
    if private && holds(user_data) {
        return Err(Error::outside());
    }
    if std::fs::metadata(&real)?.is_file() { Ok(real) } else { Err(Error::not_file()) }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_link_a_parent_path_and_the_data_of_the_app_are_refused() {
        let folder = tempfile::tempdir().expect("a folder");
        let root = folder.path().canonicalize().expect("a path");
        let [work, outside, data] = ["work", "outside", "data"].map(|name| {
            std::fs::create_dir(root.join(name)).expect("a folder");
            std::fs::write(root.join(name).join("note.txt"), name).expect("a file");
            root.join(name)
        });
        let link = |target: &Path, name: &str| std::os::unix::fs::symlink(target, work.join(name)).expect("a link");
        link(&outside.join("note.txt"), "file-link");
        link(&outside, "folder-link");
        link(&work.join("note.txt"), "own-link");
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let open = |folders: &[&Path], path: PathBuf| {
            let folders: Vec<String> = folders.iter().map(|folder| text(folder)).collect();
            readable_file(&folders, &data, None, &text(&path))
        };
        let note = work.join("note.txt");
        for inside in ["note.txt", "own-link", "../work/note.txt"] {
            assert_eq!(open(&[&work], work.join(inside)).expect("a file"), note, "{inside}");
        }
        for refused in ["file-link", "folder-link/note.txt", "../outside/note.txt", "../data/note.txt", "gone.txt", "."] {
            assert!(open(&[&work], work.join(refused)).is_err(), "{refused}");
        }
        assert!(open(&[&root], outside.join("note.txt")).is_ok());
        assert!(open(&[&root], data.join("note.txt")).is_err(), "a folder that holds the data of the app");
        assert!(open(&[], note).is_err(), "an agent with no folder");
    }
}
