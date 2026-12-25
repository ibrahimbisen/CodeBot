//! The `node:path` calls of the agent store (`join`, `relative`, `resolve`, `isPathInside`, `split(/[\\/]+/)`).
use codebot_runtime::thread_lifecycle::ctx;
use std::path::{Component, Path, PathBuf};

/// `path.split(/[\\/]+/)`: the parts between runs of separators, with the empty first and last parts JS keeps.
pub fn split_parts(path: &str) -> Vec<&str> {
    let bytes = path.as_bytes();
    let separator = |byte: u8| byte == b'/' || byte == b'\\';
    let mut parts = Vec::new();
    let (mut start, mut index) = (0, 0);
    while index < bytes.len() {
        if separator(bytes[index]) {
            parts.push(&path[start..index]);
            while index < bytes.len() && separator(bytes[index]) {
                index += 1;
            }
            start = index;
        } else {
            index += 1;
        }
    }
    parts.push(&path[start..]);
    parts
}

/// `path.resolve(path)`: against the working folder, `.` and `..` resolved, no trailing separator.
pub fn absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(path) };
    let mut normal = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other.as_os_str()),
        }
    }
    normal
}

fn same_component(left: &Component, right: &Component) -> bool {
    if cfg!(windows) {
        left.as_os_str().to_string_lossy().to_lowercase() == right.as_os_str().to_string_lossy().to_lowercase()
    } else {
        left == right
    }
}

/// `path.relative(from, to)` (an empty path for the same folder).
pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let from = absolute(from);
    let to = absolute(to);
    let from: Vec<Component> = from.components().collect();
    let to: Vec<Component> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(left, right)| same_component(left, right)).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for component in &to[common..] {
        out.push(component.as_os_str());
    }
    out
}

/// `isPathInside(root, target)` (`src/backend/path-containment.ts`): `target` is `root` or under it.
pub fn is_path_inside(root: &Path, target: &Path) -> bool {
    let between = relative(root, target);
    !between.is_absolute() && !matches!(between.components().next(), Some(Component::ParentDir))
}

/// `path.join(base, ...parts)`, normalized as Node does.
pub fn join(base: &Path, parts: &[&str]) -> String {
    let base = base.display().to_string();
    let mut all = vec![base.as_str()];
    all.extend_from_slice(parts);
    ctx::join(cfg!(windows), &all)
}

/// `path.join(base, path.relative(from, to))`.
pub fn join_relative(base: &Path, from: &Path, to: &Path) -> String {
    let between = relative(from, to).display().to_string();
    join(base, &[between.as_str()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn node_paths() {
        assert_eq!(split_parts("/a//b\\c/"), vec!["", "a", "b", "c", ""]);
        assert_eq!(split_parts(""), vec![""]);
        assert!(is_path_inside(Path::new("/a/b"), Path::new("/a/b/c/../d")));
        assert!(is_path_inside(Path::new("/a/b"), Path::new("/a/b/")));
        assert!(!is_path_inside(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!is_path_inside(Path::new("/a/b"), Path::new("/a")));
        assert_eq!(relative(Path::new("/a/b/c"), Path::new("/a/d")), PathBuf::from("../../d"));
        assert_eq!(relative(Path::new("/a"), Path::new("/a/")), PathBuf::new());
        assert_eq!(join_relative(Path::new("/w"), Path::new("/s"), Path::new("/s")), "/w");
        assert_eq!(join_relative(Path::new("/w"), Path::new("/s"), Path::new("/s/x/y")), "/w/x/y");
        assert_eq!(join(Path::new("/w"), &["a", "", "b/"]), "/w/a/b/");
    }
}
