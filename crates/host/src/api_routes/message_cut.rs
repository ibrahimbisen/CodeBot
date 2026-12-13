//! `messageTextCut(messages, excessBytes)` of `team-api/request-helpers.ts`: when one message of a page is too large
//! for a WebRTC frame, the largest texts are cut in the middle (with `status.remote.messageCut`) until the page fits.
use crate::texts::{Param, text_with};

/// `CUT_TEXT_BYTES`.
const CUT_TEXT_BYTES: usize = 256 * 1024;

/// `Buffer.byteLength(JSON.stringify(text))`.
fn json_bytes(text: &str) -> usize {
    codebot_team::js::stringify(&serde_json::Value::String(text.to_string())).len()
}

/// `messageTextCut(messages, excessBytes)` over the texts of the messages: for a text, its cut text, or `None` when it
/// stays.
pub fn text_cut(texts: &[String], excess: usize) -> impl Fn(&str) -> Option<String> + use<> {
    let mut ascending: Vec<usize> = texts.iter().map(|text| json_bytes(text)).collect();
    ascending.sort_unstable();
    let total: usize = ascending.iter().sum();
    let mut limit = None;
    if total > excess {
        let mut remaining = total - excess;
        let mut cap = usize::MAX;
        for (index, size) in ascending.iter().enumerate() {
            let left = ascending.len() - index;
            if size * left > remaining {
                cap = remaining / left;
                break;
            }
            remaining -= size;
        }
        limit = Some(cap.min(CUT_TEXT_BYTES));
    }
    move |text: &str| {
        let limit = limit?;
        (json_bytes(text) > limit).then(|| cut_text(text, limit))
    }
}

fn is_high(unit: Option<&u16>) -> bool {
    unit.is_some_and(|unit| (0xd800..=0xdbff).contains(unit))
}

fn is_low(unit: Option<&u16>) -> bool {
    unit.is_some_and(|unit| (0xdc00..=0xdfff).contains(unit))
}

/// `cutText(text, maxBytes)`: the head and the tail of the text around the cut note, at most `max_bytes` as JSON.
fn cut_text(text: &str, max_bytes: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let length = units.len();
    let text_bytes = text.len();
    let mut keep = length / 2;
    loop {
        let end = if keep > 0 && is_high(units.get(keep - 1)) { keep - 1 } else { keep };
        let start = if is_low(units.get(length - keep)) { length - keep + 1 } else { length - keep };
        let head = String::from_utf16_lossy(&units[..end]);
        let tail = String::from_utf16_lossy(&units[start.min(length)..]);
        let removed = text_bytes.saturating_sub(head.len() + tail.len()) as f64;
        let size = format!("{:.1}", (removed / 104_857.6).ceil() / 10.0);
        let note = text_with("status.remote.messageCut", &[("size", Param::Text(size))]);
        let cut = format!("{head}\n\n{note}\n\n{tail}");
        let bytes = json_bytes(&cut);
        if bytes <= max_bytes || keep == 0 {
            return cut;
        }
        let ratio = (max_bytes as f64 / bytes as f64).min(0.99);
        keep = (keep as f64 * ratio).floor() as usize;
    }
}
