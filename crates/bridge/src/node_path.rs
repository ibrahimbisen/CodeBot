//! Node's `path` module (`path.posix` and `path.win32`): the functions the folder channels use (`resolve`, `join`,
//! `normalize`, `dirname`, `parse(...).root`), with Node's exact results.
//!
//! `normalize_string`, `normalize` and `join` are the port of `codebot_catalog::nodepath` (checked against Node there);
//! `resolve`, `dirname` and `root` are new here. `tests/node_path.rs` compares all of them with a recording of Node
//! (`tools/record-node-path.mjs`). Node reads UTF-16 code units, but only ever looks at ASCII separators, dots and
//! colons, so working on UTF-8 bytes gives the same text.
//!
//! The functions without a prefix use the rules of the platform this runs on (`process.platform === "win32"`).

const WINDOWS_RESERVED_NAMES: [&str; 28] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

fn is_posix_separator(byte: u8) -> bool {
    byte == b'/'
}

fn is_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn is_device_root(byte: u8) -> bool {
    byte.is_ascii_alphabetic()
}

/// `path.length === 1` (one UTF-16 code unit).
fn one_unit(path: &str) -> bool {
    path.encode_utf16().nth(1).is_none() && !path.is_empty()
}

fn is_reserved_name(path: &str, colon: Option<usize>) -> bool {
    let device = match colon {
        Some(index) => &path[..index],
        None => match path.chars().last() {
            None => "",
            Some(last) if last.len_utf16() == 2 => return false,
            Some(last) => &path[..path.len() - last.len_utf8()],
        },
    };
    let upper = device.to_uppercase();
    WINDOWS_RESERVED_NAMES.contains(&upper.as_str())
}

/// `normalizeString` of Node's `path` module.
fn normalize_string(path: &str, allow_above_root: bool, separator: char, is_sep: fn(u8) -> bool) -> String {
    let bytes = path.as_bytes();
    let mut res = String::new();
    let mut last_segment_length: usize = 0;
    let mut last_slash: Option<usize> = None;
    let mut dots: i32 = 0;
    let mut code: u8 = 0;
    for i in 0..=bytes.len() {
        if i < bytes.len() {
            code = bytes[i];
        } else if is_sep(code) {
            break;
        } else {
            code = b'/';
        }
        if !is_sep(code) {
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
                        last_segment_length = res.rfind(separator).map_or(res.len(), |at| res.len() - 1 - at);
                    }
                    None => {
                        res.clear();
                        last_segment_length = 0;
                    }
                }
            } else if allow_above_root {
                if !res.is_empty() {
                    res.push(separator);
                }
                res.push_str("..");
                last_segment_length = 2;
            }
        } else if !noop {
            if !res.is_empty() {
                res.push(separator);
            }
            res.push_str(&path[start..i]);
            last_segment_length = i - start;
        }
        last_slash = Some(i);
        dots = 0;
    }
    res
}

pub fn posix_normalize(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let absolute = path.starts_with('/');
    let trailing = path.ends_with('/');
    let mut normalized = normalize_string(path, !absolute, '/', is_posix_separator);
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

pub fn posix_join(parts: &[&str]) -> String {
    let kept: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
    if kept.is_empty() {
        return ".".to_owned();
    }
    posix_normalize(&kept.join("/"))
}

/// `path.posix.resolve(cwd, path)`: `cwd` is `process.cwd()` (absolute).
pub fn posix_resolve(cwd: &str, path: &str) -> String {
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
        absolute = part.starts_with('/');
    }
    let normalized = normalize_string(&resolved, !absolute, '/', is_posix_separator);
    if absolute {
        format!("/{normalized}")
    } else if normalized.is_empty() {
        ".".to_owned()
    } else {
        normalized
    }
}

pub fn posix_dirname(path: &str) -> String {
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

/// `path.posix.parse(path).root`.
pub fn posix_root(path: &str) -> String {
    if path.starts_with('/') { "/".to_owned() } else { String::new() }
}

/// The UNC root of `path` (`\\server\share`) as Node's win32 functions match it: `(first part, end of the share
/// name)`, or `None`. `Some((_, None))` means a server part was found but no share.
fn unc_parts(bytes: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let len = bytes.len();
    let mut j = 2;
    let mut last = j;
    while j < len && !is_separator(bytes[j]) {
        j += 1;
    }
    if !(j < len && j != last) {
        return None;
    }
    let first = (last, j);
    last = j;
    while j < len && is_separator(bytes[j]) {
        j += 1;
    }
    if !(j < len && j != last) {
        return None;
    }
    last = j;
    while j < len && !is_separator(bytes[j]) {
        j += 1;
    }
    Some((first.0, first.1, last, j))
}

pub fn win32_normalize(path: &str) -> String {
    let bytes = path.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return ".".to_owned();
    }
    if one_unit(path) {
        return if is_posix_separator(bytes[0]) { "\\".to_owned() } else { path.to_owned() };
    }
    let mut root_end = 0;
    let mut device: Option<String> = None;
    let mut absolute = false;
    if is_separator(bytes[0]) {
        absolute = true;
        if is_separator(bytes[1]) {
            if let Some((first_start, first_end, last, j)) = unc_parts(bytes)
                && (j == len || j != last)
            {
                let first_part = &path[first_start..first_end];
                if first_part == "." || first_part == "?" {
                    device = Some(format!("\\\\{first_part}"));
                    root_end = 4;
                    let end = path.find(':').map_or(0, |colon| colon + 1);
                    let possible = if end > 4 { &path[4..end] } else { "" };
                    if !possible.is_empty() && is_reserved_name(possible, Some(possible.len() - 1)) {
                        device = Some(format!("\\\\?\\{possible}"));
                        root_end = 4 + possible.len();
                    }
                } else if j == len {
                    return format!("\\\\{first_part}\\{}\\", &path[last..]);
                } else {
                    device = Some(format!("\\\\{first_part}\\{}", &path[last..j]));
                    root_end = j;
                }
            }
        } else {
            root_end = 1;
        }
    } else if let Some(colon) = path.find(':').filter(|colon| *colon > 0) {
        if is_device_root(bytes[0]) && colon == 1 {
            device = Some(path[..2].to_owned());
            root_end = 2;
            if len > 2 && is_separator(bytes[2]) {
                absolute = true;
                root_end = 3;
            }
        } else if is_reserved_name(path, Some(colon)) {
            device = Some(path[..=colon].to_owned());
            root_end = colon + 1;
        }
    }
    let mut tail =
        if root_end < len { normalize_string(&path[root_end..], !absolute, '\\', is_separator) } else { String::new() };
    if tail.is_empty() && !absolute {
        tail.push('.');
    }
    if !tail.is_empty() && is_separator(bytes[len - 1]) {
        tail.push('\\');
    }
    if !absolute && device.is_none() && path.contains(':') {
        let tail_bytes = tail.as_bytes();
        if tail_bytes.len() >= 2 && is_device_root(tail_bytes[0]) && tail_bytes[1] == b':' {
            return format!(".\\{tail}");
        }
        for (index, _) in path.match_indices(':') {
            if index == len - 1 || is_separator(bytes[index + 1]) {
                return format!(".\\{tail}");
            }
        }
    }
    if is_reserved_name(path, path.find(':')) {
        return format!(".\\{}{tail}", device.unwrap_or_default());
    }
    match (device, absolute) {
        (None, true) => format!("\\{tail}"),
        (None, false) => tail,
        (Some(device), true) => format!("{device}\\{tail}"),
        (Some(device), false) => format!("{device}{tail}"),
    }
}

pub fn win32_join(parts: &[&str]) -> String {
    let kept: Vec<&str> = parts.iter().copied().filter(|part| !part.is_empty()).collect();
    let Some(first) = kept.first().map(|part| part.as_bytes()) else {
        return ".".to_owned();
    };
    let mut joined = kept.join("\\");
    let unc_first = first.len() > 2 && is_separator(first[0]) && is_separator(first[1]) && !is_separator(first[2]);
    if !unc_first {
        let slashes = joined.bytes().take_while(|byte| is_separator(*byte)).count();
        if slashes >= 2 {
            joined = format!("\\{}", &joined[slashes..]);
        }
    }
    let reserved = joined
        .split('\\')
        .filter(|part| !part.is_empty())
        .any(|part| part.find(':').is_some_and(|colon| is_reserved_name(part, Some(colon))));
    if reserved {
        return joined.replace('/', "\\");
    }
    win32_normalize(&joined)
}

/// One argument of `win32.resolve`: its device, the end of its root and whether it is absolute.
fn win32_root_of(path: &str) -> (String, usize, bool) {
    let bytes = path.as_bytes();
    let len = bytes.len();
    let mut root_end = 0;
    let mut device = String::new();
    let mut absolute = false;
    if one_unit(path) {
        if is_separator(bytes[0]) {
            return (device, 1, true);
        }
        return (device, 0, false);
    }
    if is_separator(bytes[0]) {
        absolute = true;
        if is_separator(bytes[1]) {
            if let Some((first_start, first_end, last, j)) = unc_parts(bytes)
                && (j == len || j != last)
            {
                let first_part = &path[first_start..first_end];
                if first_part != "." && first_part != "?" {
                    device = format!("\\\\{first_part}\\{}", &path[last..j]);
                    root_end = j;
                } else {
                    device = format!("\\\\{first_part}");
                    root_end = 4;
                }
            }
        } else {
            root_end = 1;
        }
    } else if len > 1 && is_device_root(bytes[0]) && bytes[1] == b':' {
        device = path[..2].to_owned();
        root_end = 2;
        if len > 2 && is_separator(bytes[2]) {
            absolute = true;
            root_end = 3;
        }
    }
    (device, root_end, absolute)
}

/// `path.win32.resolve(path)` with `cwd` as `process.cwd()`. `drive_cwd(device)` is `process.env["=" + device]`
/// (Windows keeps the current folder of each drive there).
pub fn win32_resolve(cwd: &str, path: &str, drive_cwd: &dyn Fn(&str) -> Option<String>) -> String {
    let mut resolved_device = String::new();
    let mut resolved_tail = String::new();
    let mut resolved_absolute = false;
    // `args` is `[path]`; then the cwd (i == -1), maybe more than once for a drive-relative path.
    let mut step = 0;
    loop {
        let part: String = match step {
            0 => {
                step = 1;
                if path.is_empty() {
                    continue;
                }
                path.to_owned()
            }
            _ if resolved_device.is_empty() => {
                if (path.is_empty() || path == ".") && cwd.as_bytes().first().is_some_and(|byte| is_separator(*byte)) {
                    return cwd.replace('/', "\\");
                }
                cwd.to_owned()
            }
            _ => {
                let found = drive_cwd(&resolved_device).unwrap_or_else(|| cwd.to_owned());
                let same_drive = found.get(..2).is_some_and(|start| start.eq_ignore_ascii_case(&resolved_device));
                if !same_drive && found.as_bytes().get(2) == Some(&b'\\') {
                    format!("{resolved_device}\\")
                } else {
                    found
                }
            }
        };
        let (device, root_end, absolute) = win32_root_of(&part);
        let mut skip = false;
        if !device.is_empty() {
            if !resolved_device.is_empty() {
                if !device.eq_ignore_ascii_case(&resolved_device) {
                    skip = true;
                }
            } else {
                resolved_device = device;
            }
        }
        if !skip {
            if resolved_absolute {
                if !resolved_device.is_empty() {
                    break;
                }
            } else {
                resolved_tail = format!("{}\\{resolved_tail}", &part[root_end..]);
                resolved_absolute = absolute;
                if absolute && !resolved_device.is_empty() {
                    break;
                }
            }
        }
        // `i >= -1`: after the cwd only a drive-relative path asks again (for its drive).
        if step >= 2 {
            break;
        }
        if step == 1 {
            step = 2;
            if resolved_absolute && !resolved_device.is_empty() {
                break;
            }
            continue;
        }
    }
    let tail = normalize_string(&resolved_tail, !resolved_absolute, '\\', is_separator);
    if resolved_absolute {
        format!("{resolved_device}\\{tail}")
    } else {
        let joined = format!("{resolved_device}{tail}");
        if joined.is_empty() { ".".to_owned() } else { joined }
    }
}

pub fn win32_dirname(path: &str) -> String {
    let bytes = path.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return ".".to_owned();
    }
    if one_unit(path) {
        return if is_separator(bytes[0]) { path.to_owned() } else { ".".to_owned() };
    }
    let mut root_end: Option<usize> = None;
    let mut offset = 0;
    if is_separator(bytes[0]) {
        root_end = Some(1);
        offset = 1;
        if is_separator(bytes[1])
            && let Some((_, _, last, j)) = unc_parts(bytes)
        {
            if j == len {
                return path.to_owned();
            }
            if j != last {
                root_end = Some(j + 1);
                offset = j + 1;
            }
        }
    } else if is_device_root(bytes[0]) && bytes[1] == b':' {
        let end = if len > 2 && is_separator(bytes[2]) { 3 } else { 2 };
        root_end = Some(end);
        offset = end;
    }
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    let mut i = len;
    while i > offset {
        i -= 1;
        if is_separator(bytes[i]) {
            if !matched_slash {
                end = Some(i);
                break;
            }
        } else {
            matched_slash = false;
        }
    }
    match end.or(root_end) {
        None => ".".to_owned(),
        Some(end) => path[..end].to_owned(),
    }
}

/// `path.win32.parse(path).root`.
pub fn win32_root(path: &str) -> String {
    let bytes = path.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return String::new();
    }
    if one_unit(path) {
        return if is_separator(bytes[0]) { path.to_owned() } else { String::new() };
    }
    let mut root_end = 0;
    if is_separator(bytes[0]) {
        root_end = 1;
        if is_separator(bytes[1])
            && let Some((_, _, last, j)) = unc_parts(bytes)
        {
            if j == len {
                root_end = j;
            } else if j != last {
                root_end = j + 1;
            }
        }
    } else if is_device_root(bytes[0]) && bytes[1] == b':' {
        if len <= 2 {
            return path.to_owned();
        }
        root_end = 2;
        if is_separator(bytes[2]) {
            if len == 3 {
                return path.to_owned();
            }
            root_end = 3;
        }
    }
    path[..root_end].to_owned()
}

/// `path.join` of this platform.
pub fn join(parts: &[&str]) -> String {
    if cfg!(windows) { win32_join(parts) } else { posix_join(parts) }
}

/// `path.dirname` of this platform.
pub fn dirname(path: &str) -> String {
    if cfg!(windows) { win32_dirname(path) } else { posix_dirname(path) }
}

/// `path.parse(path).root` of this platform.
pub fn root(path: &str) -> String {
    if cfg!(windows) { win32_root(path) } else { posix_root(path) }
}

/// `path.resolve(path)` of this platform, in the current folder of the process.
pub fn resolve(path: &str) -> String {
    let cwd = std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
    if cfg!(windows) {
        win32_resolve(&cwd, path, &|device| std::env::var(format!("={device}")).ok())
    } else {
        posix_resolve(&cwd, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_examples() {
        assert_eq!(posix_resolve("/work/dir", "a/../b"), "/work/dir/b");
        assert_eq!(posix_resolve("/work/dir", "/x/y/"), "/x/y");
        assert_eq!(posix_resolve("/work/dir", ""), "/work/dir");
        assert_eq!(posix_dirname("/a/b/"), "/a");
        assert_eq!(posix_dirname("//a"), "//");
        assert_eq!(posix_dirname("a"), ".");
        assert_eq!(posix_root("/a"), "/");
        assert_eq!(posix_join(&["/a/b", ".."]), "/a");
    }

    #[test]
    fn win32_examples() {
        let none = |_: &str| None;
        assert_eq!(win32_resolve("C:\\work", "a\\..\\b", &none), "C:\\work\\b");
        assert_eq!(win32_resolve("C:\\work", "D:\\x\\", &none), "D:\\x");
        assert_eq!(win32_resolve("C:\\work", "\\\\srv\\share\\x", &none), "\\\\srv\\share\\x");
        assert_eq!(win32_resolve("C:\\work", "/top", &none), "C:\\top");
        assert_eq!(win32_dirname("C:\\a\\b"), "C:\\a");
        assert_eq!(win32_dirname("C:\\a"), "C:\\");
        assert_eq!(win32_dirname("\\\\srv\\share"), "\\\\srv\\share");
        assert_eq!(win32_root("C:\\"), "C:\\");
        assert_eq!(win32_root("C:\\a"), "C:\\");
        assert_eq!(win32_root("\\\\srv\\share\\a"), "\\\\srv\\share\\");
        assert_eq!(win32_join(&["C:\\a\\b", ".."]), "C:\\a");
    }
}
