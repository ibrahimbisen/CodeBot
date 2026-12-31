//! Port of `CardValueScrub` (browser-cdp-snapshot.ts): hides a filled card number (keeps the last four
//! digits), its security code and typed password-like secrets in every string of a snapshot.
//!
//! The TS code builds lookbehind regexes. The `regex` crate has no lookaround, so the matching is
//! written by hand with the same rules and the same leftmost, non-overlapping replacement order.
use crate::snapshot::{self, Snapshot};
use crate::text::{is_js_space, utf16_len};
use serde_json::Value;
use std::sync::LazyLock;

pub const HIDDEN_VALUE: &str = "•••";
const MIN_PAGE_VALUE: usize = 3;
const MIN_PLAIN_PAGE_VALUE: usize = 8;
const MAX_PAGE_VALUES: usize = 200;

fn after_string(text: &[char], start: usize, quote: char) -> usize {
    let mut at = start;
    while at < text.len() {
        match text[at] {
            '\\' => at += 2,
            '\n' => return at + 1,
            c if c == quote => return at + 1,
            _ => at += 1,
        }
    }
    text.len()
}

fn after_comment(text: &[char], start: usize) -> usize {
    (start + 2..text.len()).find(|at| text[*at] == '*' && text.get(at + 1) == Some(&'/')).map_or(text.len(), |at| at + 2)
}

fn after_gap(text: &[char], start: usize) -> usize {
    let mut at = start;
    loop {
        match text.get(at) {
            Some(c) if c.is_whitespace() => at += 1,
            Some('/') if text.get(at + 1) == Some(&'*') => at = after_comment(text, at),
            _ => return at,
        }
    }
}

fn css_name(text: &[char], start: usize) -> (String, usize) {
    let (mut name, mut at) = (String::new(), start);
    while let Some(c) = text.get(at) {
        if *c == '\\' {
            let code: String = text[at + 1..].iter().take(6).take_while(|c| c.is_ascii_hexdigit()).collect();
            if code.is_empty() {
                name.extend(text.get(at + 1));
                at += 2;
                continue;
            }
            name.push(u32::from_str_radix(&code, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
            at += 1 + code.len();
            if text.get(at).is_some_and(|c| c.is_whitespace()) {
                at += 1;
            }
        } else if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '*') || !c.is_ascii() {
            if *c == '*' && text.get(at + 1) == Some(&'=') {
                break;
            }
            name.push(*c);
            at += 1;
        } else {
            break;
        }
    }
    (name, at)
}

fn compares_value(text: &[char], start: usize) -> bool {
    let (mut name, end) = css_name(text, after_gap(text, start));
    let mut at = after_gap(text, end);
    if text.get(at) == Some(&'|') && text.get(at + 1) != Some(&'=') {
        (name, at) = css_name(text, after_gap(text, at + 1));
        at = after_gap(text, at);
    }
    if matches!(text.get(at), Some('~' | '|' | '^' | '$' | '*')) {
        at += 1;
    }
    text.get(at) == Some(&'=') && name.to_ascii_lowercase().contains("value")
}

fn reads_value_attribute(selector: &str) -> bool {
    static LABEL: LazyLock<regex::Regex> = LazyLock::new(|| {
        let kind = r#"\[type=["']?(?:submit|button|reset|radio|checkbox)["']?\]"#;
        let value = r#"\[value=(?:"[^"]*"|'[^']*'|[\w-]+)\]"#;
        let named = r#"\[name=["']?[\w-]+["']?\]"#;
        let word = r#"\[value=(?:"[A-Za-z][A-Za-z _-]*"|'[A-Za-z][A-Za-z _-]*'|[A-Za-z][A-Za-z_-]*)\]"#;
        regex::Regex::new(&format!(r"^(?:(?:input)?(?:{kind}{value}|{value}{kind}|{named}{word}|{word}{named})|(?:button|option|li){value})$"))
            .unwrap_or_else(|_| unreachable!("a fixed pattern"))
    });
    if LABEL.is_match(selector.trim()) {
        return false;
    }
    let text: Vec<char> = selector.replace("\r\n", "\n").chars().collect();
    let mut at = 0;
    while at < text.len() {
        match text[at] {
            '\\' => at += 2,
            quote @ ('"' | '\'') => at = after_string(&text, at + 1, quote),
            '/' if text.get(at + 1) == Some(&'*') => at = after_comment(&text, at),
            '[' if compares_value(&text, at + 1) => return true,
            _ => at += 1,
        }
    }
    false
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct PageSecrets {
    pub values: Vec<String>,
    pub codes: Vec<String>,
    pub filled: bool,
    pub shown: bool,
}

impl PageSecrets {
    pub fn merge(&mut self, more: PageSecrets) {
        self.values.extend(more.values);
        self.codes.extend(more.codes);
        self.filled |= more.filled;
        self.shown |= more.shown;
    }
}

fn card_digits(value: &str) -> Option<Vec<char>> {
    let digits: Vec<char> = value.chars().filter(|c| !is_js_space(*c) && *c != '.' && *c != '-').collect();
    (digits.len() >= 12 && digits.iter().all(char::is_ascii_digit)).then_some(digits)
}

/// TS `[\p{L}\p{N}]`: a letter or a number by general category. Not `char::is_alphabetic`, which also counts the
/// Other_Alphabetic marks and symbols (U+24B6 Ⓐ is So, U+093F is Mc) that the TS lookarounds let through.
fn letter_or_number(c: char) -> bool {
    static LETTER_OR_NUMBER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^[\p{L}\p{N}]$").unwrap_or_else(|_| unreachable!("a fixed pattern")));
    if c.is_ascii() {
        return c.is_ascii_alphanumeric();
    }
    let mut buffer = [0u8; 4];
    LETTER_OR_NUMBER.is_match(c.encode_utf8(&mut buffer))
}

#[derive(Clone, Debug)]
enum Matcher {
    /// Card number: digits with `[\s.\-]*` between them, no digit before or after.
    Number(Vec<char>),
    /// Whole decimal number: no digit directly before or after.
    Digits(Vec<char>),
    /// Short text secret: no letter or number directly before or after.
    Word(Vec<char>),
    /// Any other secret: plain substring.
    Plain(Vec<char>),
}

impl Matcher {
    /// Length (in chars) of a match starting exactly at `at`.
    fn match_at(&self, t: &[char], at: usize) -> Option<usize> {
        let digit = |c: char| c.is_ascii_digit();
        let wordish = letter_or_number;
        match self {
            Matcher::Number(d) => {
                if at > 0 && digit(t[at - 1]) {
                    return None;
                }
                let mut i = at;
                for (n, want) in d.iter().enumerate() {
                    if n > 0 {
                        while i < t.len() && (is_js_space(t[i]) || t[i] == '.' || t[i] == '-') {
                            i += 1;
                        }
                    }
                    if i >= t.len() || t[i] != *want {
                        return None;
                    }
                    i += 1;
                }
                if i < t.len() && digit(t[i]) {
                    return None;
                }
                Some(i - at)
            }
            Matcher::Digits(v) | Matcher::Word(v) | Matcher::Plain(v) => {
                if t.len() < at + v.len() || t[at..at + v.len()] != v[..] {
                    return None;
                }
                let end = at + v.len();
                let ok = match self {
                    Matcher::Digits(_) => {
                        !(at > 0 && digit(t[at - 1])) && !(end < t.len() && digit(t[end]))
                    }
                    Matcher::Word(_) => {
                        !(at > 0 && wordish(t[at - 1])) && !(end < t.len() && wordish(t[end]))
                    }
                    _ => true,
                };
                ok.then_some(v.len())
            }
        }
    }

    fn cut_start(&self, t: &[char]) -> Option<usize> {
        let (Matcher::Number(value) | Matcher::Digits(value) | Matcher::Word(value) | Matcher::Plain(value)) = self;
        let spaced = matches!(self, Matcher::Number(_));
        let first = t.len().saturating_sub(if spaced { value.len() * 3 } else { value.len() });
        (first..t.len()).find(|start| {
            let mut rest = t[*start..].iter().filter(|c| !spaced || !(is_js_space(**c) || **c == '.' || **c == '-'));
            let mut wanted = value.iter();
            t[*start] == value[0] && rest.all(|c| wanted.next() == Some(c))
        })
    }

    fn replace(&self, text: &str, replacement: &str) -> String {
        let t: Vec<char> = text.chars().collect();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < t.len() {
            match self.match_at(&t, i) {
                Some(len) if len > 0 => {
                    out.push_str(replacement);
                    i += len;
                }
                _ => {
                    out.push(t[i]);
                    i += 1;
                }
            }
        }
        out
    }
}

/// `encodeURIComponent`
fn encode_uri_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `new URLSearchParams({v: s}).toString().slice(2)` (application/x-www-form-urlencoded).
fn form_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"*-._".contains(&b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Default, Clone)]
pub struct CardValueScrub {
    numbers: Vec<(String, Matcher, String)>,
    document_values: Vec<(String, Matcher)>,
    document_secret_shown: bool,
    page_values: Vec<(String, Matcher)>,
    page_codes: Vec<String>,
    page_filled: bool,
    page_shown: bool,
    shown_since: bool,
}

impl CardValueScrub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, number: &str, security_code: &str) {
        let digits: String = number.chars().filter(char::is_ascii_digit).collect();
        if digits.len() >= 12 && !self.numbers.iter().any(|n| n.0 == digits) {
            let last4 = &digits[digits.len() - 4..];
            self.numbers.push((
                digits.clone(),
                Matcher::Number(digits.chars().collect()),
                format!("•••• {last4}"),
            ));
        }
        let code_ok = (3..=4).contains(&security_code.len())
            && security_code.chars().all(|c| c.is_ascii_digit());
        if code_ok && !self.document_values.iter().any(|v| v.0 == security_code) {
            self.document_values.push((
                security_code.to_string(),
                Matcher::Digits(security_code.chars().collect()),
            ));
        }
    }

    pub fn add_document_secret(&mut self, secret: &str, shown: bool) {
        self.document_secret_shown |= shown;
        let forms = vec![
            secret.to_string(),
            encode_uri_component(secret),
            form_encode(secret),
        ];
        let mut seen: Vec<String> = vec![];
        for value in forms {
            if value.is_empty() || seen.contains(&value) {
                continue;
            }
            seen.push(value.clone());
            if self.document_values.iter().any(|v| v.0 == value) {
                continue;
            }
            let chars: Vec<char> = value.chars().collect();
            let m = if value.chars().all(|c| c.is_ascii_digit()) {
                Matcher::Digits(chars)
            } else if value.encode_utf16().count() < 4 {
                Matcher::Word(chars)
            } else {
                Matcher::Plain(chars)
            };
            self.document_values.push((value, m));
        }
    }

    /// The document went away: typed secrets and the security code are forgotten, card numbers stay hidden.
    pub fn end_document(&mut self) {
        self.document_values.clear();
        self.document_secret_shown = false;
        self.page_values.clear();
        self.page_codes.clear();
        self.page_filled = false;
        self.page_shown = false;
    }

    pub fn note_page_values(&mut self, found: &PageSecrets) {
        self.page_filled = found.filled;
        self.page_shown = found.shown;
        self.shown_since |= found.shown;
        for code in &found.codes {
            if utf16_len(code) >= MIN_PAGE_VALUE && !self.page_codes.contains(code) && self.page_codes.len() < MAX_PAGE_VALUES {
                self.page_codes.push(code.clone());
            }
        }
        for value in found.codes.iter().chain(&found.values) {
            let value = value.trim();
            let length = utf16_len(value);
            if length < MIN_PAGE_VALUE {
                continue;
            }
            for form in [value.to_string(), encode_uri_component(value), form_encode(value)] {
                if self.page_values.iter().any(|v| v.0 == form) || self.page_values.len() >= MAX_PAGE_VALUES {
                    continue;
                }
                let chars: Vec<char> = form.chars().collect();
                let matcher = if let Some(digits) = card_digits(&form) {
                    Matcher::Number(digits)
                } else if found.codes.contains(&form) && chars.iter().all(char::is_ascii_digit) {
                    Matcher::Number(chars)
                } else if chars.iter().all(char::is_ascii_digit) {
                    Matcher::Digits(chars)
                } else if length < MIN_PLAIN_PAGE_VALUE {
                    Matcher::Word(chars)
                } else {
                    Matcher::Plain(chars)
                };
                self.page_values.push((form, matcher));
            }
        }
        self.page_values.sort_by_key(|value| std::cmp::Reverse(value.0.len()));
    }

    pub fn page_shown(&self) -> bool {
        self.page_shown
    }

    pub fn page_filled(&self) -> bool {
        self.page_filled
    }

    pub fn watch_shown(&mut self) {
        self.shown_since = self.page_shown;
    }

    pub fn shown_since(&self) -> bool {
        self.shown_since
    }

    fn is_page_code(&self, parts: &[Value]) -> bool {
        let mut joined = String::new();
        for part in parts {
            match part {
                Value::String(text) => joined.push_str(text.trim()),
                Value::Number(number) => joined.push_str(&number.to_string()),
                Value::Null => {}
                _ => return false,
            }
        }
        self.page_codes.contains(&joined)
    }

    pub fn known_values(&self) -> Vec<&str> {
        self.numbers.iter().map(|v| v.0.as_str()).chain(self.document_values.iter().chain(&self.page_values).map(|v| v.0.as_str())).collect()
    }

    pub fn refuses_selector(&self, selector: &str) -> bool {
        self.reveals(selector) || ((self.page_filled || !self.document_values.is_empty()) && reads_value_attribute(selector))
    }

    pub fn document_secret_shown(&self) -> bool {
        self.document_secret_shown
    }

    pub fn active(&self) -> bool {
        !self.numbers.is_empty() || !self.document_values.is_empty() || !self.page_values.is_empty()
    }

    pub fn text(&self, value: &str) -> String {
        let mut r = value.to_string();
        for (_, m, rep) in &self.numbers {
            r = m.replace(&r, rep);
        }
        for (_, m) in self.document_values.iter().chain(&self.page_values) {
            r = m.replace(&r, HIDDEN_VALUE);
        }
        r
    }

    pub fn cut_text(&self, value: &str) -> String {
        let masked = self.text(value);
        let t: Vec<char> = masked.chars().collect();
        let matchers = self.numbers.iter().map(|n| &n.1).chain(self.document_values.iter().chain(&self.page_values).map(|v| &v.1));
        match matchers.filter_map(|m| m.cut_start(&t)).min() {
            Some(start) => t[..start].iter().collect::<String>() + HIDDEN_VALUE,
            None => masked,
        }
    }

    pub fn reveals(&self, value: &str) -> bool {
        self.active() && self.text(value) != value
    }

    /// Every string value of a JSON tree (keys stay as they are, like the TS reviver).
    pub fn value(&self, v: &mut Value) {
        match v {
            Value::String(s) => *s = self.text(s),
            Value::Array(a) if self.is_page_code(a) => a.iter_mut().for_each(|x| *x = Value::from(HIDDEN_VALUE)),
            Value::Array(a) => a.iter_mut().for_each(|x| self.value(x)),
            Value::Object(o) => o.values_mut().for_each(|x| self.value(x)),
            _ => {}
        }
    }

    /// Scrub the text and every element string, then re-bound the serialized size.
    pub fn snapshot(&self, snap: &Snapshot) -> crate::Res<Snapshot> {
        let mut out = snap.clone();
        if !self.active() {
            return Ok(out);
        }
        out.text = if out.truncated { self.cut_text(&out.text) } else { self.text(&out.text) };
        for e in &mut out.elements {
            for (key, limit) in [("name", snapshot::MAX_NAME), ("description", snapshot::MAX_NAME), ("value", snapshot::MAX_VALUE)] {
                if let Some(cut) = e[key].as_str().filter(|text| utf16_len(text) >= limit) {
                    e[key] = Value::from(self.cut_text(cut));
                }
            }
            self.value(e);
        }
        snapshot::bound_serialized(&mut out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NUMBER: &str = "4242424242424242";

    fn page(values: &[&str], shown: bool) -> PageSecrets {
        PageSecrets { values: values.iter().map(|value| value.to_string()).collect(), codes: vec![], filled: !values.is_empty(), shown }
    }

    fn filled() -> CardValueScrub {
        let mut s = CardValueScrub::new();
        s.add(NUMBER, "737");
        s
    }

    #[test]
    fn hides_grouped_number_and_keeps_last_four() {
        let s = filled();
        for shown in [
            NUMBER,
            "4242 4242 4242 4242",
            "4242-4242-4242-4242",
            "4242.4242.4242.4242",
        ] {
            assert_eq!(
                s.text(&format!("Card {shown} saved")),
                "Card •••• 4242 saved"
            );
        }
    }

    #[test]
    fn security_code_only_as_whole_number() {
        let s = filled();
        assert_eq!(s.text("CVC 737"), "CVC •••");
        let keep = "Order 17370, port 7370, code 1737";
        assert_eq!(s.text(keep), keep);
    }

    #[test]
    fn end_document_keeps_number_hidden() {
        let mut s = filled();
        s.end_document();
        assert_eq!(s.text(&format!("{NUMBER} 737")), "•••• 4242 737");
    }

    #[test]
    fn reveals() {
        let mut s = CardValueScrub::new();
        assert!(!s.reveals(NUMBER));
        s.add(NUMBER, "737");
        assert!(s.reveals("4242 4242 4242 4242"));
        assert!(s.reveals("737"));
        assert!(!s.reveals("Pay now"));
    }

    #[test]
    fn value_tree() {
        let s = filled();
        let mut v = json!({"a": ["x 737", {"b": NUMBER}], "n": 737});
        s.value(&mut v);
        assert_eq!(v, json!({"a": ["x •••", {"b": "•••• 4242"}], "n": 737}));
    }

    #[test]
    fn typed_password_and_encoded_forms() {
        let mut s = CardValueScrub::new();
        let p = "fixture pass+word/964301";
        s.add_document_secret(p, true);
        let url = format!("https://shop.test/verify?p={}", encode_uri_component(p));
        let out = s.text(&format!("Strength of {p} {url}"));
        assert!(!out.contains(p) && !out.contains(&encode_uri_component(p)));
        assert!(s.reveals(p));
        assert!(s.document_secret_shown());
        s.end_document();
        assert_eq!(s.text(p), p);
        assert!(!s.document_secret_shown());
    }

    #[test]
    fn form_encoded_and_numeric_secrets() {
        let mut s = CardValueScrub::new();
        s.add_document_secret("my pass!word", false);
        assert_eq!(s.text("/verify?p=my+pass%21word"), "/verify?p=•••");
        s.add_document_secret("4829", false);
        assert_eq!(
            s.text("Code 4829, order 1482903"),
            "Code •••, order 1482903"
        );
    }

    #[test]
    fn short_secret_stands_alone() {
        let mut s = CardValueScrub::new();
        s.add_document_secret("a1", false);
        assert_eq!(
            s.text("Key a1 is wrong, see a12 and ba1"),
            "Key ••• is wrong, see a12 and ba1"
        );
    }

    #[test]
    fn values_of_secret_fields_are_hidden_until_the_document_ends() {
        let mut s = CardValueScrub::new();
        s.note_page_values(&page(&["5555 5555 5555 4444", "sun-flower 9", "314", "x", "tiger"], true));
        assert_eq!(s.text("Card 5555-5555-5555-4444, code 314, box x"), "Card •••, code •••, box x");
        assert_eq!(s.text("Order 3140 for tigers and a tiger"), "Order 3140 for tigers and a •••");
        assert_eq!(s.text("You typed sun-flower 9 /a?p=sun-flower%209 /b?p=sun-flower+9"), "You typed ••• /a?p=••• /b?p=•••");
        assert!(s.page_shown() && s.reveals("314"));
        s.note_page_values(&PageSecrets::default());
        assert_eq!(s.text("code 314"), "code •••");
        assert!(!s.page_shown());
        s.end_document();
        assert_eq!(s.text("code 314"), "code 314");
    }

    #[test]
    fn a_code_in_single_boxes_is_hidden_as_one_value() {
        let mut s = CardValueScrub::new();
        s.note_page_values(&PageSecrets { values: vec!["4".into(), "8".into()], codes: vec!["482913".into()], filled: true, shown: true });
        assert_eq!(s.text("Code 482913 or 482 913, order 1482913"), "Code ••• or •••, order 1482913");
        let mut read = json!({ "boxes": ["4", "8", "2", "9", "1", "3"], "numbers": [4, 8, 2, 9, 1, 3], "other": ["4", "8"] });
        s.value(&mut read);
        assert_eq!(read, json!({ "boxes": vec![HIDDEN_VALUE; 6], "numbers": vec![HIDDEN_VALUE; 6], "other": ["4", "8"] }));
        s.end_document();
        let mut read = json!(["4", "8", "2", "9", "1", "3"]);
        s.value(&mut read);
        assert_eq!(read[0], "4");
    }

    #[test]
    fn a_value_that_showed_stays_known_until_the_next_watch() {
        let mut s = CardValueScrub::new();
        s.watch_shown();
        assert!(!s.shown_since() && !s.page_filled());
        s.note_page_values(&page(&["sun-flower 9"], true));
        s.note_page_values(&PageSecrets::default());
        s.end_document();
        assert!(s.shown_since());
        s.watch_shown();
        assert!(!s.shown_since());
    }

    #[test]
    fn a_cut_text_does_not_end_with_the_start_of_a_value() {
        let mut s = filled();
        s.note_page_values(&page(&["sun-flower 9"], false));
        assert_eq!(s.cut_text("Card 4242 4242 42"), "Card •••");
        assert_eq!(s.cut_text("Card 4242 4242 4242 4242 of sun-fl"), "Card •••• 4242 of •••");
        assert_eq!(s.cut_text("Nothing here"), "Nothing here");
        assert_eq!(s.text("Card 4242 4242 42"), "Card 4242 4242 42");
    }

    #[test]
    fn selectors_that_read_a_value_are_refused_while_a_secret_field_is_filled() {
        let mut s = CardValueScrub::new();
        assert!(!s.refuses_selector("input[value^='4']"));
        s.note_page_values(&page(&["7"], false));
        for selector in [
            "input[value^='4']",
            "#card[ value = '4' ]",
            "input[data-value*=\"4\"]",
            r"input[\76 alue^='4']",
            "input[v\\61\r\nlue^='4']",
            "input[/* a */value/* b */^='4']",
            "input[*|value^='4']",
            "input[|value|='4']",
            "input[name=plan][value='4']",
            "input:not([title=\"/*\"])[value^='4']:not([title=\"*/\"])",
        ] {
            assert!(s.refuses_selector(selector), "{selector}");
        }
        for selector in ["#value", "input[name=value]", "input[type=submit][value='Pay now']", "option[value='3']", "[value=\"yes\"][type=radio]", "input[name=plan][value=pro]", "input[type=submit][value=\"Sign in\"]", "[title='[value=4]']"] {
            assert!(!s.refuses_selector(selector), "{selector}");
        }
        s.end_document();
        assert!(!s.refuses_selector("input[value^='4']"));
    }

    #[test]
    fn inactive_is_identity() {
        let s = CardValueScrub::new();
        assert!(!s.active());
        assert_eq!(s.text(NUMBER), NUMBER);
    }
}
