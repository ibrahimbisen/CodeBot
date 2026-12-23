//! The one place for the path forms of Windows.
//!
//! `std::fs::canonicalize` answers `\\?\C:\...` on Windows. That form does not match the normal `C:\...` form of the
//! same folder, and `cmd.exe` cannot use it as its current folder. So a real path comes from [`real_path`], and "is this
//! file in that folder" is [`is_inside`] (or [`win32_relative`] for the ports of Node's `path.relative`).
use crate::node_path::win32_resolve;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

/// The path without the `\\?\` prefix: `\\?\C:\x` is `C:\x` and `\\?\UNC\server\share` is `\\server\share`. Other
/// forms (a volume or a device) stay.
pub fn plain(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => path.to_owned(),
    }
}

/// [`plain`] of a `Path`. A path that is not text stays.
pub fn simplified(path: &Path) -> PathBuf {
    match path.to_str() {
        Some(text) if cfg!(windows) => PathBuf::from(plain(text)),
        _ => path.to_path_buf(),
    }
}

/// `fs.realpath`: links followed, in the form that other programs and the user write.
pub fn real_path(path: impl AsRef<Path>) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(|real| simplified(&real))
}

/// True when `path` is `root` or below it, compared by parts (never by text), in any letter case on Windows. A path with
/// `..` is never inside. Links are not followed: give real paths.
pub fn is_inside(root: &Path, path: &Path) -> bool {
    let (root, path) = (simplified(root), simplified(path));
    let fold = |part: Component<'_>| {
        let text = part.as_os_str().to_string_lossy().into_owned();
        if cfg!(windows) { text.to_lowercase() } else { text }
    };
    if path.components().any(|part| part == Component::ParentDir) {
        return false;
    }
    let mut below = path.components();
    root.components().all(|part| below.next().map(fold) == Some(fold(part)))
}

/// Node's `path.win32.relative(from, to)` for absolute paths, `\\?\` forms included: the steps from `from` to `to`,
/// or `to` itself when it is on another drive or share. Letter case does not count.
pub fn win32_relative(from: &str, to: &str) -> String {
    let resolve = |path: &str| win32_resolve(r"C:\", &plain(path), &|_| None);
    let (from, to) = (resolve(from), resolve(to));
    let parts = |path: &str| path.split('\\').filter(|part| !part.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    let (from_parts, to_parts) = (parts(&from), parts(&to));
    let common = from_parts.iter().zip(&to_parts).take_while(|(a, b)| a.to_lowercase() == b.to_lowercase()).count();
    // A share is `\\server\share`: without both it is another root. A drive is one part.
    let root_parts = if from.starts_with(r"\\") || to.starts_with(r"\\") { 2 } else { 1 };
    if common < root_parts || from.starts_with(r"\\") != to.starts_with(r"\\") {
        return to;
    }
    let up = std::iter::repeat_n("..", from_parts.len() - common);
    up.chain(to_parts[common..].iter().map(String::as_str)).collect::<Vec<_>>().join(r"\")
}

/// A `PATH` value for a child process. `:` cannot join it on Windows (`C:\...`).
pub fn search_path(folders: &[String]) -> Option<String> {
    if folders.is_empty() {
        return None;
    }
    std::env::join_paths(folders).ok().map(|path| path.to_string_lossy().into_owned())
}

/// The path of a `file:` link: `file:///C:/x` leaves `/C:/x`, which Windows does not read as a full path.
pub fn file_link_path(path: &str) -> &str {
    let bytes = path.as_bytes();
    let drive = bytes.len() > 2 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':';
    if cfg!(windows) && drive { &path[1..] } else { path }
}

/// The shell that runs one command line in `folder`: `/bin/sh -c`, or `cmd.exe /d /s /c` on Windows (without a console
/// window), where `npm`, `pnpm` and other `.cmd` files work. `cmd.exe` cannot work in a network folder.
pub fn shell_command(line: &str, folder: &Path) -> std::io::Result<Command> {
    let folder = simplified(folder);
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt as _;
        if folder.to_string_lossy().starts_with(r"\\") {
            return Err(std::io::Error::other("cmd.exe cannot work in a network folder. Map the folder to a drive letter."));
        }
        let comspec = std::env::var_os("ComSpec").filter(|value| !value.is_empty()).unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(comspec);
        command.raw_arg("/d /s /c").raw_arg(format!("\"{line}\""));
        crate::process::hide_console(&mut command);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(line);
        command
    };
    command.current_dir(folder);
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verbatim_prefix_goes() {
        assert_eq!(plain(r"\\?\C:\Users\A b"), r"C:\Users\A b");
        assert_eq!(plain(r"\\?\UNC\nas\share\x"), r"\\nas\share\x");
        assert_eq!(plain(r"\\?\Volume{1}\x"), r"\\?\Volume{1}\x");
        assert_eq!(plain("/Users/a"), "/Users/a");
    }

    #[test]
    fn inside_is_by_parts() {
        assert!(is_inside(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(is_inside(Path::new("/a/b"), Path::new("/a/b")));
        assert!(!is_inside(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!is_inside(Path::new("/a/b"), Path::new("/a/b/../c")));
    }

    #[test]
    fn windows_path_forms() {
        let root = r"\\?\C:\Users\A\CodeBot\Shared";
        assert_eq!(win32_relative(root, r"\\?\C:\Users\A\CodeBot\Shared\a.png"), "a.png");
        assert_eq!(win32_relative(r"C:\Users\A\CodeBot\Shared", "c:/users/a/codebot/shared/x/a.png"), r"x\a.png");
        assert_eq!(win32_relative(root, r"C:\Users\A\CodeBot\Shared 2\a.png"), r"..\Shared 2\a.png");
        assert_eq!(win32_relative(root, r"C:\Users\A\CodeBot\Shared\..\secret"), r"..\secret");
        assert_eq!(win32_relative(root, r"D:\a.png"), r"D:\a.png");
        assert_eq!(win32_relative(r"\\nas\one\f", r"\\?\UNC\nas\one\f\a"), "a");
        assert_eq!(win32_relative(r"\\nas\one\f", r"\\nas\two\f\a"), r"\\nas\two\f\a");
        assert_eq!(win32_relative(r"C:\x", r"\\nas\one\a"), r"\\nas\one\a");
    }
}
