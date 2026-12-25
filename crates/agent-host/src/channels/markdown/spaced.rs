use super::re::Re;
use codebot_runtime::js_text::js_trim;
use std::sync::OnceLock;

const LABEL_LIMIT: usize = 1_000;
const TARGET_LIMIT: usize = 1_024;

pub struct SpacedLink<'t> {
    pub raw: &'t str,
    pub written: String,
}

fn title_rule() -> &'static Re {
    static RE: OnceLock<Re> = OnceLock::new();
    RE.get_or_init(|| Re::new(r#"[ \t]("[^"]*")$"#, "u"))
}

fn absolute_rule() -> &'static Re {
    static RE: OnceLock<Re> = OnceLock::new();
    RE.get_or_init(|| Re::new(r"^(?:~[/\\]|[/\\](?![/\\])|[A-Za-z]:[/\\]|file:\/\/)", "u"))
}

fn relative_rule() -> &'static Re {
    static RE: OnceLock<Re> = OnceLock::new();
    RE.get_or_init(|| {
        Re::new(
            r"^(?![A-Za-z][A-Za-z\d+.-]*:|#|[/\\])[^,;=]*(?:\.[A-Za-z][A-Za-z\d]{0,9}(?:(?::\d+){1,2}|#L\d[\dCL-]*)?|[/\\])$",
            "u",
        )
    })
}

fn closing_index(source: &str, start: usize, pair: (char, char), refused: &[char], limit: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut units = 0;
    let mut chars = source.get(start..)?.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if units >= limit || refused.contains(&c) {
            return None;
        }
        units += c.len_utf16();
        if c == '\\' {
            if let Some((_, next)) = chars.next_if(|(_, next)| !refused.contains(next)) {
                units += next.len_utf16();
            }
        } else if c == pair.0 {
            depth += 1;
        } else if c == pair.1 {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(start + at);
            }
        }
    }
    None
}

pub fn spaced_file_link(source: &str) -> Option<SpacedLink<'_>> {
    let label_start = usize::from(source.starts_with('!'));
    if !source.get(label_start..)?.starts_with('[') {
        return None;
    }
    let label_end = closing_index(source, label_start, ('[', ']'), &['\r', '\n'], LABEL_LIMIT)?;
    if !source.get(label_end + 1..)?.starts_with('(') {
        return None;
    }
    let target_end = closing_index(source, label_end + 1, ('(', ')'), &['\r', '\n', '<', '>'], TARGET_LIMIT)?;
    let inside = js_trim(&source[label_end + 2..target_end]);
    let title = title_rule().exec(inside);
    let target = title.as_ref().map_or(inside, |caps| js_trim(&inside[..caps.start()]));
    if !target.contains([' ', '\t']) || target.contains('"') {
        return None;
    }
    if !absolute_rule().is_match(target) && !relative_rule().is_match(target) {
        return None;
    }
    let title = title.as_ref().and_then(|caps| caps.get(1)).map(|title| format!(" {title}")).unwrap_or_default();
    Some(SpacedLink {
        raw: &source[..=target_end],
        written: format!("{}(<{target}>{title})", &source[..=label_end]),
    })
}
