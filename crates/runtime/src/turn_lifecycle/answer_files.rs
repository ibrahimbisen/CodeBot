//! `answerFilePaths(text)` of `answer-file-paths.ts`: the files that an answer names and that may be attached to it.
use crate::js_text::{js_regex, js_trim};
use fancy_regex::Regex;
use std::sync::OnceLock;

const EXTENSIONS: [&str; 24] = [
    // IMAGE_ATTACHMENT_EXTENSIONS, MEDIA_ATTACHMENT_EXTENSIONS, MP4_ATTACHMENT_EXTENSIONS, ARCHIVE_ATTACHMENT_EXTENSIONS
    "png", "jpg", "jpeg", "gif", "webp", "avif", "mp3", "mov", "mp4", "zip", //
    "pdf", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "csv", "txt", "md",
];

/// `attachmentFileExtension(name)`.
fn file_extension(name: &str) -> Option<String> {
    let base = name.rsplit(['\\', '/']).next().unwrap_or("");
    let base = js_trim(base).to_lowercase();
    let dot = base.rfind('.')?;
    (dot < base.len() - 1).then(|| base[dot + 1..].to_string())
}

/// `decodeURIComponent`: `None` when the text is not valid.
fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn regexes() -> &'static (Regex, Regex, Regex, Regex) {
    static CELL: OnceLock<(Regex, Regex, Regex, Regex)> = OnceLock::new();
    CELL.get_or_init(|| {
        (
            js_regex(r#"(?:~/|/|[A-Za-z]:[\\/])[^\s"'`<>()\[\]]+"#, true, false),
            js_regex(r"`((?:~/|/|[A-Za-z]:[\\/])[^`\n]+)`", true, false),
            js_regex(r#"file://(/[^\s"'`<>()\[\]]+)"#, true, false),
            js_regex(r"[.,;:!?*]+$", true, false),
        )
    })
}

pub fn answer_file_paths(text: &str) -> Vec<String> {
    let (absolute, code_span, file_url, trailing) = regexes();
    let mut paths: Vec<String> = Vec::new();
    let mut add = |value: &str| {
        let trimmed = js_trim(value);
        let path = match trailing.find(trimmed) {
            Ok(Some(m)) => trimmed[..m.start()].to_string(),
            _ => trimmed.to_string(),
        };
        let extension = file_extension(&path).unwrap_or_default();
        if !extension.is_empty() && EXTENSIONS.contains(&extension.as_str()) && !paths.contains(&path) {
            paths.push(path);
        }
    };
    for m in file_url.captures_iter(text).flatten() {
        let path = m.get(1).map_or("", |g| g.as_str());
        match decode_uri_component(path) {
            Some(decoded) => add(codebot_bridge::paths::file_link_path(&decoded)),
            None => add(codebot_bridge::paths::file_link_path(path)),
        }
    }
    for m in code_span.captures_iter(text).flatten() {
        add(m.get(1).map_or("", |g| g.as_str()));
    }
    // `(?<=^|[\s"'`(<[*])` is checked by hand: the regex scan retries the next start when the character before fails.
    let mut at = 0;
    while at <= text.len() {
        let Ok(Some(m)) = absolute.find_from_pos(text, at) else { break };
        let before = text[..m.start()].chars().next_back();
        let allowed = match before {
            None => true,
            Some(c) => crate::js_text::is_js_space(c) || matches!(c, '"' | '\'' | '`' | '(' | '<' | '[' | '*'),
        };
        if allowed {
            add(m.as_str());
            at = m.end().max(at + 1);
        } else {
            at = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_attachable_files() {
        assert_eq!(answer_file_paths("Saved to /work/report.pdf."), vec!["/work/report.pdf"]);
        assert_eq!(answer_file_paths("see `~/notes/a.md` and file:///tmp/x%20y.png"), vec!["/tmp/x y.png", "~/notes/a.md"]);
        assert!(answer_file_paths("run /usr/bin/ls now").is_empty());
        assert!(answer_file_paths("a/b.pdf").is_empty());
        assert_eq!(answer_file_paths("C:\\Users\\me\\a.zip,"), vec!["C:\\Users\\me\\a.zip"]);
    }
}
