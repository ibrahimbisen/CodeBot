use super::json::{self, Json, Number};
use icu_collator::options::CollatorOptions;
use icu_collator::preferences::CollationNumericOrdering;
use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};
use indexmap::IndexMap;
use regex::Regex;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

pub type Storage = IndexMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Contents {
    Page,
    App { html: String, storage: Storage },
    Unreadable { html: String },
}

pub const LIVE_STORAGE_MAX_BYTES: usize = 8_000_000;

const COMMENT: &str = "<!-- CloudSync Live App 1 -->";
const MARKER: &str = "\n<!-- CloudSync Live App 1 -->\n<script type=\"application/json\" id=\"cloudsync-live-app\">";
const DOC_MARKER: &str = "id=\"cloudsync-live-state\"";
const WHITE_SPACE: &str = r"\t\n\x0B\x0C\r \x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}";

static SCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<script").expect("script tag"));
static WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[\p{Alphabetic}\p{M}\p{Nd}\p{Pc}\p{Cf}\p{Grapheme_Extend}]").expect("word character")
});
static ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)[{WHITE_SPACE}]id[{WHITE_SPACE}]*=[{WHITE_SPACE}]*(?:"cloudsync-live-app"|'cloudsync-live-app'|cloudsync-live-app)"#
    ))
    .expect("id attribute")
});
static AFTER_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^[{WHITE_SPACE}/>]")).expect("after id"));
static CLOSE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i)</script[{WHITE_SPACE}]*>")).expect("close tag"));
static WHITE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^[{WHITE_SPACE}]")).expect("white space"));
static EDGES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"^[{WHITE_SPACE}\x{{200B}}]+|[{WHITE_SPACE}\x{{200B}}]+$")).expect("json block edges")
});
static KEYS: LazyLock<Option<CollatorBorrowed<'static>>> = LazyLock::new(|| {
    let locale: icu_locale_core::Locale = "en".parse().ok()?;
    let mut preferences = CollatorPreferences::from(&locale);
    preferences.numeric_ordering = Some(CollationNumericOrdering::True);
    Collator::try_new(preferences, CollatorOptions::default()).ok()
});

fn is_white(character: char) -> bool {
    let mut buffer = [0u8; 4];
    WHITE.is_match(character.encode_utf8(&mut buffer))
}

fn starts_with_white(text: &str) -> bool {
    text.chars().next().is_some_and(is_white)
}

struct Block {
    page_end: usize,
    json: String,
    rest: usize,
}

fn open_tag_at(text: &str, start: usize) -> Option<usize> {
    let after = start + SCRIPT.find_at(text, start).filter(|found| found.start() == start)?.len();
    if text[after..].chars().next().is_some_and(|next| {
        let mut buffer = [0u8; 4];
        WORD.is_match(next.encode_utf8(&mut buffer))
    }) {
        return None;
    }
    let close = after + text[after..].find('>')?;
    let mut from = after;
    while let Some(found) = ID.find_at(&text[..=close], from) {
        if AFTER_ID.is_match(&text[found.end()..=close]) {
            return Some(close + 1);
        }
        from = found.start() + text[found.start()..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

fn locate(text: &str) -> Option<Block> {
    let mut last: Option<(usize, usize)> = None;
    let mut from = 0;
    while let Some(found) = SCRIPT.find_at(text, from) {
        match open_tag_at(text, found.start()) {
            Some(end) => {
                last = Some((found.start(), end));
                from = end;
            }
            None => from = found.start() + 1,
        }
        if from > text.len() {
            break;
        }
    }
    let (start, end) = last?;
    let mut page_end = start;
    let mut comment_end = start;
    while let Some(previous) = text[..comment_end].chars().next_back().filter(|previous| is_white(*previous)) {
        comment_end -= previous.len_utf8();
    }
    if text[..comment_end].ends_with(COMMENT) {
        page_end = comment_end - COMMENT.len();
    }
    if text[..page_end].ends_with('\n') {
        page_end -= 1;
    }
    if text[..page_end].ends_with('\r') {
        page_end -= 1;
    }
    let after = &text[end..];
    match CLOSE_TAG.find(after) {
        None => Some(Block { page_end, json: after.to_owned(), rest: text.len() }),
        Some(close) => Some(Block { page_end, json: after[..close.start()].to_owned(), rest: end + close.end() }),
    }
}

fn utf16_offset_char_start(text: &str, at: usize, units_back: usize) -> usize {
    let mut start = at;
    let mut units = 0;
    for character in text[..at].chars().rev() {
        let size = character.len_utf16();
        if units + size > units_back {
            break;
        }
        units += size;
        start -= character.len_utf8();
    }
    start
}

fn utf16_offset_char_end(text: &str, at: usize, units_forward: usize) -> usize {
    let mut end = at;
    let mut units = 0;
    for character in text[at..].chars() {
        let size = character.len_utf16();
        if units + size > units_forward {
            break;
        }
        units += size;
        end += character.len_utf8();
    }
    end
}

fn is_grapheme_edge(text: &str, at: usize) -> bool {
    if at == 0 || at == text.len() {
        return true;
    }
    let start = utf16_offset_char_start(text, at, 2);
    let end = utf16_offset_char_end(text, at, 2);
    let window = &text[start..end];
    let mut cursor = GraphemeCursor::new(at - start, window.len(), true);
    cursor.is_boundary(window, 0).unwrap_or(true)
}

fn is_blank(text: &str) -> bool {
    text.graphemes(true).all(starts_with_white)
}

pub fn is_live_app(text: &str) -> bool {
    locate(text).is_some()
}

/// A `.live` file that is a plain HTML page without the data block (an agent or a person wrote or copied the HTML
/// into it). It opens and draws as a live app with empty storage; its first save adds the data block (Cloud Sync's
/// "Make Live from HTML"). A live doc or an empty file is not one.
pub fn is_live_html(text: &str) -> bool {
    if is_live_app(text) || is_live_doc(text) {
        return false;
    }
    let head = text.chars().take(1024).collect::<String>().to_ascii_lowercase();
    head.contains("<!doctype html") || head.contains("<html")
}

pub fn is_live_doc(text: &str) -> bool {
    let mut from = 0;
    while let Some(found) = text[from..].find(DOC_MARKER).map(|found| found + from) {
        if is_grapheme_edge(text, found) && is_grapheme_edge(text, found + DOC_MARKER.len()) {
            return true;
        }
        from = found + 1;
    }
    false
}

pub fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

fn without_leading_zeros(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'0' && (index == 0 || !bytes[index - 1].is_ascii_digit()) {
            let mut end = index;
            while bytes.get(end) == Some(&b'0') {
                end += 1;
            }
            if bytes.get(end).is_some_and(u8::is_ascii_digit) {
                index = end;
                continue;
            }
            out.push_str(&text[index..end]);
            index = end;
            continue;
        }
        let character = text[index..].chars().next().unwrap_or_default();
        out.push(character);
        index += character.len_utf8().max(1);
    }
    out
}

fn units_order(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

pub fn compare_keys(left: &str, right: &str) -> Ordering {
    let order = KEYS.as_ref().map_or_else(|| units_order(left, right), |collator| collator.compare(left, right));
    if order != Ordering::Equal || left == right {
        return order;
    }
    let (left_units, right_units) = (left.encode_utf16().count(), right.encode_utf16().count());
    if without_leading_zeros(left) == without_leading_zeros(right) && left_units != right_units {
        return left_units.cmp(&right_units);
    }
    if units_order(left, right) == Ordering::Less { Ordering::Less } else { Ordering::Greater }
}

pub fn canonical(text: &str) -> String {
    if text.bytes().all(|byte| (b' '..=b'~').contains(&byte)) { text.to_owned() } else { text.nfc().collect() }
}

fn same_text(left: &str, right: &str) -> bool {
    left == right || canonical(left) == canonical(right)
}

pub fn encode_live_app(html: &str, storage: &Storage) -> String {
    let mut entries: Vec<(&String, &String)> = storage.iter().collect();
    entries.sort_by(|(left, _), (right, _)| compare_keys(left, right));
    let entries: Vec<String> = entries.iter().map(|(key, value)| format!("{}:{}", quote(key), quote(value))).collect();
    let json = format!("{{\"storage\":{{{}}},\"v\":1}}", entries.join(",")).replace('/', "\\/").replace('<', "\\u003c");
    format!("{html}{MARKER}{json}</script>\n")
}

fn is_readable_version(version: &Json) -> bool {
    match version {
        Json::Bool(_) => true,
        Json::Number(number) => json::as_int64(number).is_some_and(|value| value <= 1),
        _ => false,
    }
}

pub fn parse_live_app(text: &str) -> Contents {
    let Some(block) = locate(text) else { return Contents::Page };
    let tail = &text[block.rest..];
    let tail = tail.strip_prefix("\r\n").or_else(|| tail.strip_prefix('\n')).unwrap_or(tail);
    let html = format!("{}{}", &text[..block.page_end], if is_blank(tail) { "" } else { tail });
    let Some(Json::Object(root)) = json::parse(&EDGES.replace_all(&block.json, "")) else {
        return Contents::Unreadable { html };
    };
    if let Some(version) = root.get("v")
        && !is_readable_version(version)
    {
        return Contents::Unreadable { html };
    }
    let Some(Json::Object(saved)) = root.get("storage") else { return Contents::Unreadable { html } };
    let mut storage = Storage::new();
    for (key, value) in saved {
        let text = match value {
            Json::String(text) => text.clone(),
            other => json_text(other),
        };
        storage.insert(key.clone(), text);
    }
    Contents::App { html, storage }
}

pub fn live_storage_size(storage: &Storage) -> usize {
    storage.iter().map(|(key, value)| key.len() + value.len()).sum()
}

pub fn same_live_storage(left: &Storage, right: &Storage) -> bool {
    same_entries(left, right, |a, b| json_equal(a, b))
}

pub fn merge_live_storage(base: &Storage, local: &Storage, remote: &Storage) -> Storage {
    merge_entries(base, local, remote, merge_text)
}

fn without_order(value: Json) -> Json {
    match value {
        Json::Array(values) => {
            let mut values: Vec<Json> = values.into_iter().map(without_order).collect();
            values.sort_by_cached_key(canonical_json);
            Json::Array(values)
        }
        Json::Object(map) => Json::Object(map.into_iter().map(|(key, entry)| (key, without_order(entry))).collect()),
        other => other,
    }
}

pub fn same_but_for_order(left: &Storage, right: &Storage) -> bool {
    same_entries(left, right, |a, b| {
        same_text(a, b)
            || match (json::parse(a), json::parse(b)) {
                (Some(x), Some(y)) => deep_equal(&without_order(x), &without_order(y)),
                _ => false,
            }
    })
}

fn key_identity<T>(maps: &[&IndexMap<String, T>]) -> fn(&str) -> String {
    for map in maps {
        let keys: HashSet<String> = map.keys().map(|key| canonical(key)).collect();
        if keys.len() != map.len() {
            return |key| key.to_owned();
        }
    }
    canonical
}

fn by_identity<T: Clone>(map: &IndexMap<String, T>, identity: fn(&str) -> String) -> IndexMap<String, T> {
    let mut out = IndexMap::new();
    for (key, value) in map {
        out.insert(identity(key), value.clone());
    }
    out
}

fn same_entries<T: Clone>(left: &IndexMap<String, T>, right: &IndexMap<String, T>, equal: impl Fn(&T, &T) -> bool) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let identity = key_identity(&[left, right]);
    let others = by_identity(right, identity);
    left.iter().all(|(key, value)| others.get(&identity(key)).is_some_and(|other| equal(value, other)))
}

fn merge_entries<T: Clone>(
    base: &IndexMap<String, T>,
    local: &IndexMap<String, T>,
    remote: &IndexMap<String, T>,
    merge: impl Fn(Option<&T>, Option<&T>, Option<&T>) -> Option<T>,
) -> IndexMap<String, T> {
    let identity = key_identity(&[base, local, remote]);
    let mut names: IndexMap<String, String> = IndexMap::new();
    for key in base.keys().chain(local.keys()).chain(remote.keys()) {
        names.entry(identity(key)).or_insert_with(|| key.clone());
    }
    let (b, l, r) = (by_identity(base, identity), by_identity(local, identity), by_identity(remote, identity));
    let mut merged = IndexMap::new();
    for (id, key) in names {
        if let Some(value) = merge(b.get(&id), l.get(&id), r.get(&id)) {
            merged.insert(key, value);
        }
    }
    merged
}

fn same_optional<T: ?Sized>(left: Option<&T>, right: Option<&T>, equal: impl Fn(&T, &T) -> bool) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => equal(left, right),
        (None, None) => true,
        _ => false,
    }
}

fn merge_text(base: Option<&String>, local: Option<&String>, remote: Option<&String>) -> Option<String> {
    let same = |a: &String, b: &String| same_text(a, b);
    if same_optional(local, base, same) {
        return remote.cloned();
    }
    if same_optional(remote, base, same) || same_optional(local, remote, same) {
        return local.cloned();
    }
    let (Some(local), Some(remote)) = (local, remote) else { return local.or(remote).cloned() };
    let Some(merged) = merge_json_text(base, local, remote) else { return Some(local.clone()) };
    if json_equal(&merged, local) {
        return Some(local.clone());
    }
    Some(if json_equal(&merged, remote) { remote.clone() } else { merged })
}

fn merge_json_text(base: Option<&String>, local: &str, remote: &str) -> Option<String> {
    let l = json::parse(local);
    let r = json::parse(remote);
    let b = base.and_then(|base| json::parse(base));
    merge_containers(b.as_ref(), l.as_ref(), r.as_ref()).map(|merged| json_text(&merged))
}

fn json_equal(left: &str, right: &str) -> bool {
    if same_text(left, right) {
        return true;
    }
    let Some(x) = json::parse(left) else { return false };
    json::parse(right).is_some_and(|y| deep_equal(&x, &y))
}

fn deep_equal(left: &Json, right: &Json) -> bool {
    match (left, right) {
        (Json::String(a), b) => matches!(b, Json::String(b) if same_text(a, b)),
        (Json::Null, b) => matches!(b, Json::Null),
        (Json::Bool(a), b) => matches!(b, Json::Bool(b) if a == b),
        (Json::Object(a), b) => matches!(b, Json::Object(b) if same_entries(a, b, deep_equal)),
        (Json::Array(a), b) => {
            matches!(b, Json::Array(b) if a.len() == b.len() && a.iter().zip(b).all(|(x, y)| deep_equal(x, y)))
        }
        (Json::Number(a), b) => matches!(b, Json::Number(b) if json::numbers_equal(a, b)),
    }
}

fn merge_value(base: Option<&Json>, local: Option<&Json>, remote: Option<&Json>) -> Option<Json> {
    if same_optional(local, base, deep_equal) {
        return remote.cloned();
    }
    if same_optional(remote, base, deep_equal) || same_optional(local, remote, deep_equal) {
        return local.cloned();
    }
    merge_containers(base, local, remote).or_else(|| if local.is_none() { remote.cloned() } else { local.cloned() })
}

fn merge_containers(base: Option<&Json>, local: Option<&Json>, remote: Option<&Json>) -> Option<Json> {
    match (local, remote) {
        (Some(Json::Object(local)), Some(Json::Object(remote))) => {
            let empty = IndexMap::new();
            let base = match base {
                Some(Json::Object(base)) => base,
                _ => &empty,
            };
            Some(Json::Object(merge_entries(base, local, remote, merge_value)))
        }
        (Some(Json::Array(local)), Some(Json::Array(remote))) => {
            let empty = Vec::new();
            let base = match base {
                Some(Json::Array(base)) => base,
                _ => &empty,
            };
            Some(Json::Array(merge_arrays(base, local, remote)))
        }
        _ => None,
    }
}

const ID_FIELDS: [&str; 4] = ["id", "_id", "uuid", "key"];

type Keyed = (IndexMap<String, Json>, IndexMap<String, Json>, IndexMap<String, Json>);

fn merge_arrays(base: &[Json], local: &[Json], remote: &[Json]) -> Vec<Json> {
    for field in ID_FIELDS {
        if let Some(keyed) = key_arrays(base, local, remote, |element| element_id(element, field)) {
            return merge_keyed(&keyed, merge_value);
        }
    }
    let Some(keyed) = key_arrays(base, local, remote, |element| Some(canonical_json(element))) else {
        return local.to_vec();
    };
    merge_keyed(&keyed, |b, l, r| {
        let unchanged_locally = l.is_some() == b.is_some();
        let chosen = if unchanged_locally { r } else { l };
        chosen?;
        Some(l.or(r).cloned().unwrap_or(Json::Null))
    })
}

fn key_arrays(base: &[Json], local: &[Json], remote: &[Json], key: impl Fn(&Json) -> Option<String>) -> Option<Keyed> {
    let b = key_array(base, &key)?;
    let l = key_array(local, &key)?;
    let r = key_array(remote, &key)?;
    Some((b, l, r))
}

fn key_array(array: &[Json], key: &impl Fn(&Json) -> Option<String>) -> Option<IndexMap<String, Json>> {
    let mut keyed = IndexMap::new();
    for element in array {
        let identity = canonical(&key(element)?);
        if keyed.contains_key(&identity) {
            return None;
        }
        keyed.insert(identity, element.clone());
    }
    Some(keyed)
}

fn merge_keyed(
    (base, local, remote): &Keyed,
    merge: impl Fn(Option<&Json>, Option<&Json>, Option<&Json>) -> Option<Json>,
) -> Vec<Json> {
    let mut values: IndexMap<String, Json> = IndexMap::new();
    for id in local.keys().chain(remote.keys()) {
        if values.contains_key(id) {
            continue;
        }
        if let Some(value) = merge(base.get(id), local.get(id), remote.get(id)) {
            values.insert(id.clone(), value);
        }
    }
    let mut order: Vec<String> = local.keys().filter(|id| values.contains_key(*id)).cloned().collect();
    let mut placed: HashSet<String> = order.iter().cloned().collect();
    let mut previous: Option<String> = None;
    for id in remote.keys() {
        if !placed.contains(id) {
            if !values.contains_key(id) {
                continue;
            }
            let at = match &previous {
                None => 0,
                Some(previous) => order.iter().position(|known| known == previous).map_or(0, |index| index + 1),
            };
            order.insert(at, id.clone());
            placed.insert(id.clone());
        }
        previous = Some(id.clone());
    }
    order.iter().map(|id| values.get(id).cloned().unwrap_or(Json::Null)).collect()
}

fn element_id(element: &Json, field: &str) -> Option<String> {
    let Json::Object(element) = element else { return None };
    match element.get(field)? {
        Json::String(value) => Some(format!("s:{value}")),
        Json::Number(value) => Some(format!("n:{}", json::number_text(value, 16))),
        _ => None,
    }
}

fn canonical_json(value: &Json) -> String {
    match value {
        Json::Object(map) => {
            let mut entries: Vec<(String, String)> =
                map.iter().map(|(key, entry)| (canonical(key), canonical_json(entry))).collect();
            entries.sort_by(|(a, _), (b, _)| units_order(a, b));
            let parts: Vec<String> = entries.iter().map(|(key, text)| format!("{}:{text}", quote(key))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Json::Array(values) => format!("[{}]", values.iter().map(canonical_json).collect::<Vec<_>>().join(",")),
        Json::String(text) => quote(&canonical(text)),
        Json::Number(number) => json::number_text(number, 17),
        Json::Bool(flag) => flag.to_string(),
        Json::Null => "null".into(),
    }
}

pub fn json_text(value: &Json) -> String {
    match value {
        Json::Object(map) => {
            let mut entries: Vec<(&String, &Json)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| compare_keys(a, b));
            let parts: Vec<String> = entries.iter().map(|(key, entry)| format!("{}:{}", quote(key), json_text(entry))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Json::Array(values) => format!("[{}]", values.iter().map(json_text).collect::<Vec<_>>().join(",")),
        Json::String(text) => quote(text),
        Json::Number(Number { source, .. }) => source.clone(),
        Json::Bool(flag) => flag.to_string(),
        Json::Null => "null".into(),
    }
}
