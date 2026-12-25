//! Request lines written by the TypeScript side with `JSON.stringify`.
//!
//! A JS string can hold a lone UTF-16 surrogate (text cut inside an emoji with `.slice`). `JSON.stringify` writes it as
//! a `\udXXX` escape, which serde_json refuses ("lone leading surrogate in hex escape"). The TypeScript paths store such
//! a string with U+FFFD in its place (`node:sqlite` binds strings as UTF-8), so a refused line is read again with
//! `�` instead of each lone surrogate escape. A line that is still not JSON is answered with an error that carries
//! the request id when one can be found, so the caller never waits for a reply that does not come.
use serde_json::Value;

/// The JSON value of `line`, with lone surrogate escapes read as U+FFFD. Err: the line is not JSON even then; the
/// request id found in it (`Value::Null` when there is none) and a message for the reply.
pub fn parse_request(line: &str) -> Result<Value, (Value, String)> {
    match serde_json::from_str::<Value>(line) {
        Ok(value) => Ok(value),
        Err(first) => {
            if let Some(fixed) = replace_lone_surrogates(line)
                && let Ok(value) = serde_json::from_str::<Value>(&fixed)
            {
                return Ok(value);
            }
            Err((find_id(line), format!("The request is not valid JSON: {first}")))
        }
    }
}

/// Stored JSON as `JSON.parse` reads it: older versions wrote text that was cut inside an emoji as a lone surrogate.
pub fn parse_stored(text: &str) -> crate::schema::Result<Value> {
    let failed = |error: serde_json::Error| crate::schema::DbError::Message(error.to_string());
    serde_json::from_str(text)
        .or_else(|first| replace_lone_surrogates(text).and_then(|fixed| serde_json::from_str(&fixed).ok()).ok_or(first))
        .map_err(failed)
}

fn hex4(bytes: &[u8], at: usize) -> Option<u32> {
    let digits = bytes.get(at..at + 4)?;
    let mut unit = 0;
    for &b in digits {
        unit = unit * 16 + (b as char).to_digit(16)?;
    }
    Some(unit)
}

/// `line` with every `\uD800`..`\uDFFF` escape that is not half of a surrogate pair replaced by `�` (what a JS
/// string with that surrogate becomes in UTF-8). None when the line has no lone surrogate escape.
pub fn replace_lone_surrogates(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut out = String::new();
    let (mut at, mut copied) = (0, 0);
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        // Every escape is skipped as a whole, so `\\ud83d` (an escaped backslash, then text) is left alone.
        if bytes.get(at + 1) != Some(&b'u') {
            at += 2;
            continue;
        }
        let Some(unit) = hex4(bytes, at + 2) else {
            at += 2;
            continue;
        };
        let lone = match unit {
            0xD800..=0xDBFF => {
                let low = bytes.get(at + 6) == Some(&b'\\')
                    && bytes.get(at + 7) == Some(&b'u')
                    && hex4(bytes, at + 8).is_some_and(|next| (0xDC00..=0xDFFF).contains(&next));
                if low {
                    at += 12;
                    continue;
                }
                true
            }
            0xDC00..=0xDFFF => true,
            _ => false,
        };
        if lone {
            // `at` is on a `\` (ASCII), so both slice ends are on char boundaries.
            out.push_str(&line[copied..at]);
            out.push_str("\\uFFFD");
            copied = at + 6;
        }
        at += 6;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&line[copied..]);
    Some(out)
}

/// The number after the first `"id":` of a line that is not JSON (requests from TS carry numeric ids).
pub fn find_id(line: &str) -> Value {
    let Some(start) = line.find("\"id\"") else { return Value::Null };
    let rest = line[start + 4..].trim_start();
    let Some(rest) = rest.strip_prefix(':') else { return Value::Null };
    let rest = rest.trim_start();
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(rest.len());
    rest[..end].parse::<i64>().map(Value::from).unwrap_or(Value::Null)
}

/// One line of input as text: bytes that are not UTF-8 become U+FFFD (they never come from `JSON.stringify`, and a
/// reader that stopped at them would end the helper). The line ending is removed.
pub fn line_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    let end = bytes.len() - usize::from(bytes.ends_with(b"\n")) - usize::from(bytes.ends_with(b"\r\n"));
    String::from_utf8_lossy(&bytes[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lone_surrogates_become_the_replacement_character() {
        // What `JSON.stringify({ id: 7, name: "Cut emoji \uD83D" })` writes.
        let line = r#"{"id":7,"params":{"name":"Cut emoji \ud83d"}}"#;
        assert_eq!(parse_request(line).unwrap(), json!({"id": 7, "params": {"name": "Cut emoji \u{FFFD}"}}));
        // A lone low half, two lone halves in a row (high then high), and one at the very end of a string.
        assert_eq!(parse_request(r#"{"a":"\udc00x"}"#).unwrap(), json!({"a": "\u{FFFD}x"}));
        assert_eq!(parse_request(r#"{"a":"\ud83d😀"}"#).unwrap(), json!({"a": "\u{FFFD}😀"}));
        assert_eq!(parse_request(r#"{"a":"x\uDBFF"}"#).unwrap(), json!({"a": "x\u{FFFD}"}));
    }

    #[test]
    fn pairs_escaped_backslashes_and_other_escapes_are_kept() {
        assert_eq!(replace_lone_surrogates(r#"{"a":"😀"}"#), None);
        // `\\ud83d` is a backslash followed by the text "ud83d", not an escape.
        assert_eq!(replace_lone_surrogates(r#"{"a":"\\ud83d"}"#), None);
        assert_eq!(parse_request(r#"{"a":"\\ud83d \n é"}"#).unwrap(), json!({"a": "\\ud83d \n é"}));
        // Text around a fixed escape is copied unchanged (multi-byte characters included).
        assert_eq!(replace_lone_surrogates(r#"{"a":"é\ud800ü"}"#).as_deref(), Some(r#"{"a":"é\uFFFDü"}"#));
    }

    #[test]
    fn a_line_that_is_still_not_json_keeps_its_id() {
        let (id, message) = parse_request(r#"{"id":12,"method":"x","params":{"#).unwrap_err();
        assert_eq!(id, json!(12));
        assert!(message.starts_with("The request is not valid JSON"), "{message}");
        assert_eq!(parse_request("not json").unwrap_err().0, Value::Null);
        assert_eq!(find_id(r#"{ "id" : -3 ,"#), json!(-3));
        assert_eq!(find_id(r#"{"id":"text"}"#), Value::Null);
    }

    #[test]
    fn line_text_drops_the_ending_and_replaces_bad_bytes() {
        assert_eq!(line_text(b"{\"a\":1}\n"), "{\"a\":1}");
        assert_eq!(line_text(b"{\"a\":1}\r\n"), "{\"a\":1}");
        assert_eq!(line_text(b"x\xffy"), "x\u{FFFD}y");
        assert_eq!(line_text(b""), "");
    }
}
