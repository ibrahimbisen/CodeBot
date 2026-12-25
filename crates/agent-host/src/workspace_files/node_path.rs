//! Node's `path.posix` functions that `workspace-paths.ts` calls (`join`, `normalize`, `resolve`, `relative`,
//! `dirname`, `basename`, `isAbsolute`), and `encodeURIComponent` / `decodeURIComponent`, with Node's exact results.
//!
//! `normalize_string`, `normalize`, `join`, `resolve` and `dirname` are the port of `codebot_workspace_app::node_path`
//! (checked against a recording of Node there); `relative` and `basename` follow Node's `lib/path.js`. Node reads UTF-16
//! code units, but only looks at `/` and `.`, so working on UTF-8 bytes gives the same text.
//!
//! On Windows each function follows `path.win32` (`codebot_bridge::node_path` and `codebot_bridge::paths`), with drive
//! letters, `\` and `\\?\` paths.
use codebot_bridge::{node_path as node, paths};

/// `path.sep`.
pub const SEP: &str = if cfg!(windows) { "\\" } else { "/" };

/// `normalizeString(path, allowAboveRoot, "/", isPosixPathSeparator)`.
fn normalize_string(path: &str, allow_above_root: bool) -> String {
    let bytes = path.as_bytes();
    let mut res = String::new();
    let mut last_segment_length: usize = 0;
    let mut last_slash: Option<usize> = None;
    let mut dots: i32 = 0;
    let mut code: u8 = 0;
    for i in 0..=bytes.len() {
        if i < bytes.len() {
            code = bytes[i];
        } else if code == b'/' {
            break;
        } else {
            code = b'/';
        }
        if code != b'/' {
            dots = if code == b'.' && dots != -1 { dots + 1 } else { -1 };
            continue;
        }
        let start = last_slash.map_or(0, |at| at + 1);
        let noop = start == i || dots == 1;
        if !noop && dots == 2 {
            let ends_with_dots = res.len() >= 2 && last_segment_length == 2 && res.ends_with("..");
            if !ends_with_dots && !res.is_empty() {
                match res.len().checked_sub(last_segment_length + 1).filter(|_| res.len() > 2) {
                    Some(index) => {
                        res.truncate(index);
                        last_segment_length = res.rfind('/').map_or(res.len(), |at| res.len() - 1 - at);
                    }
                    None => {
                        res.clear();
                        last_segment_length = 0;
                    }
                }
            } else if allow_above_root {
                if !res.is_empty() {
                    res.push('/');
                }
                res.push_str("..");
                last_segment_length = 2;
            }
        } else if !noop {
            if !res.is_empty() {
                res.push('/');
            }
            res.push_str(&path[start..i]);
            last_segment_length = i - start;
        }
        last_slash = Some(i);
        dots = 0;
    }
    res
}

/// `path.isAbsolute(path)`.
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || (cfg!(windows) && (path.starts_with('\\') || windows_drive(path)))
}

fn windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'/' | b'\\')
}

/// `path.normalize(path)`.
pub fn normalize(path: &str) -> String {
    if cfg!(windows) {
        return node::win32_normalize(&paths::plain(path));
    }
    if path.is_empty() {
        return ".".to_owned();
    }
    let absolute = is_absolute(path);
    let trailing = path.ends_with('/');
    let mut normalized = normalize_string(path, !absolute);
    if normalized.is_empty() {
        if absolute {
            return "/".to_owned();
        }
        return if trailing { "./".to_owned() } else { ".".to_owned() };
    }
    if trailing {
        normalized.push('/');
    }
    if absolute { format!("/{normalized}") } else { normalized }
}

/// `path.join(...parts)`.
pub fn join(parts: &[&str]) -> String {
    if cfg!(windows) {
        return node::win32_join(parts);
    }
    let kept: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
    if kept.is_empty() {
        return ".".to_owned();
    }
    normalize(&kept.join("/"))
}

/// `process.cwd()`.
fn cwd() -> String {
    std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_else(|_| "/".to_owned())
}

/// `path.resolve(path)`, in the current folder of the process.
pub fn resolve(path: &str) -> String {
    if cfg!(windows) {
        return node::resolve(path);
    }
    resolve_in(&cwd(), path)
}

/// `path.resolve(path)` with `cwd` as `process.cwd()` (absolute).
fn resolve_in(cwd: &str, path: &str) -> String {
    let mut resolved = String::new();
    let mut absolute = false;
    for part in [path, cwd] {
        if absolute {
            break;
        }
        if part.is_empty() {
            continue;
        }
        resolved = format!("{part}/{resolved}");
        absolute = is_absolute(part);
    }
    let normalized = normalize_string(&resolved, !absolute);
    if absolute {
        format!("/{normalized}")
    } else if normalized.is_empty() {
        ".".to_owned()
    } else {
        normalized
    }
}

/// `path.relative(from, to)`.
pub fn relative(from: &str, to: &str) -> String {
    if cfg!(windows) {
        return paths::win32_relative(from, to);
    }
    relative_in(&cwd(), from, to)
}

fn relative_in(cwd: &str, from: &str, to: &str) -> String {
    if from == to {
        return String::new();
    }
    let from = resolve_in(cwd, from);
    let to = resolve_in(cwd, to);
    if from == to {
        return String::new();
    }
    let (from_bytes, to_bytes) = (from.as_bytes(), to.as_bytes());
    let from_start = 1;
    let from_end = from_bytes.len();
    let from_len = from_end - from_start;
    let to_start = 1;
    let to_len = to_bytes.len() - to_start;
    let length = from_len.min(to_len);
    let mut last_common_sep: isize = -1;
    let mut i = 0;
    while i < length {
        let code = from_bytes[from_start + i];
        if code != to_bytes[to_start + i] {
            break;
        }
        if code == b'/' {
            last_common_sep = i as isize;
        }
        i += 1;
    }
    if i == length {
        if to_len > length {
            if to_bytes[to_start + i] == b'/' {
                return to[to_start + i + 1..].to_owned();
            }
            if i == 0 {
                return to[to_start + i..].to_owned();
            }
        } else if from_len > length {
            if from_bytes[from_start + i] == b'/' {
                last_common_sep = i as isize;
            } else if i == 0 {
                last_common_sep = 0;
            }
        }
    }
    let mut out = String::new();
    let mut index = (from_start as isize + last_common_sep + 1) as usize;
    while index <= from_end {
        if index == from_end || from_bytes[index] == b'/' {
            out.push_str(if out.is_empty() { ".." } else { "/.." });
        }
        index += 1;
    }
    let rest_start = (to_start as isize + last_common_sep) as usize;
    format!("{out}{}", &to[rest_start..])
}

/// `path.dirname(path)`.
pub fn dirname(path: &str) -> String {
    if cfg!(windows) {
        return node::win32_dirname(path);
    }
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return ".".to_owned();
    }
    let has_root = bytes[0] == b'/';
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    for i in (1..bytes.len()).rev() {
        if bytes[i] == b'/' {
            if !matched_slash {
                end = Some(i);
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    match end {
        None => if has_root { "/" } else { "." }.to_owned(),
        Some(1) if has_root => "//".to_owned(),
        Some(end) => path[..end].to_owned(),
    }
}

/// `path.basename(path)`.
pub fn basename(path: &str) -> String {
    if cfg!(windows) {
        let trimmed = path.trim_end_matches(['/', '\\']);
        return trimmed.rsplit(['/', '\\', ':']).next().unwrap_or_default().to_owned();
    }
    let bytes = path.as_bytes();
    let mut start = 0;
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    for i in (0..bytes.len()).rev() {
        if bytes[i] == b'/' {
            if !matched_slash {
                start = i + 1;
                break;
            }
        } else if end.is_none() {
            matched_slash = false;
            end = Some(i + 1);
        }
    }
    end.map_or_else(String::new, |end| path[start..end].to_owned())
}

/// `encodeURIComponent(text)`: every UTF-8 byte but `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as `%XX`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `decodeURIComponent(text)`; `None` where it throws a `URIError` (a `%` without two hex digits, or escapes that are
/// not UTF-8). Text outside the escapes is whole characters, so the bytes are UTF-8 exactly when every escaped
/// sequence is.
pub fn decode_uri_component(text: &str) -> Option<String> {
    if !text.contains('%') {
        return Some(text.to_owned());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = char::from(*bytes.get(index + 1)?).to_digit(16)?;
            let low = char::from(*bytes.get(index + 2)?).to_digit(16)?;
            out.push((high * 16 + low) as u8);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_matches_node() {
        assert_eq!(relative_in("/", "/a/b", "/a/b/c/d"), "c/d");
        assert_eq!(relative_in("/", "/a/b/c", "/a/b"), "..");
        assert_eq!(relative_in("/", "/a/b", "/a/c"), "../c");
        assert_eq!(relative_in("/", "/a", "/b"), "../b");
        assert_eq!(relative_in("/", "/", "/a"), "a");
        assert_eq!(relative_in("/", "/a", "/"), "..");
        assert_eq!(relative_in("/", "/a/bc", "/a/b"), "../b");
        assert_eq!(relative_in("/", "/a/b", "/a/bc"), "../bc");
        assert_eq!(relative_in("/", "/a/b/", "/a/b"), "");
        assert_eq!(relative_in("/w", "x", "/w/x/y"), "y");
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn names_and_folders() {
        assert_eq!(basename("/a/b/"), "b");
        assert_eq!(basename("/"), "");
        assert_eq!(basename("a"), "a");
        assert_eq!(dirname("/a/b/"), "/a");
        assert_eq!(dirname("/a"), "/");
        assert_eq!(join(&["/a", "../b", "c/"]), "/b/c/");
        assert_eq!(join(&["/a", ""]), "/a");
        assert_eq!(normalize("../../a/./b"), "../../a/b");
        assert_eq!(normalize(""), ".");
        assert_eq!(resolve_in("/w", "/x/../y/"), "/y");
    }

    #[test]
    fn uri_components() {
        assert_eq!(encode_uri_component("a b/é~*'()!"), "a%20b%2F%C3%A9~*'()!");
        assert_eq!(decode_uri_component("a%20b%2F%C3%A9").as_deref(), Some("a b/é"));
        assert_eq!(decode_uri_component("100%"), None);
        assert_eq!(decode_uri_component("%zz"), None);
        assert_eq!(decode_uri_component("%C3"), None);
        assert_eq!(decode_uri_component("%C3é"), None);
        assert_eq!(decode_uri_component("%ED%A0%80"), None);
        assert_eq!(decode_uri_component("plain é").as_deref(), Some("plain é"));
    }
}
