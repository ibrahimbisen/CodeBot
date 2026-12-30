//! Port of the secret redaction of `packages/logging/src/index.ts`: `redactText`, `redactSecrets`, `containsSecret`,
//! `redactPostText` and the value converters (`redactValue` / `toLogValue`, `toSecretSafeValue`) on JSON values, with the registry of
//! registered secrets and public values (`registerSecretValue(s)`, `registerPublicValues`).
//! The logger itself (levels, tees, line format) is not ported: only the redaction.
//! The free functions ([`redact_text`], [`register_secret_values`], ...) share one registry for the whole process, as
//! the module state of the TypeScript package (`registeredSecrets`, `publicValues`). A [`Redactor`] of its own (the turn
//! engine's, a test's) does not see that registry.
//! Differences from JS (not seen in the recorded cases): number text of re-serialized embedded JSON (`1e21`), integer-like object
//! keys come first in JS, and `\uD800`-style lone surrogates in JSON escapes become U+FFFD.
//! Replayed against cases recorded from the real functions (`tests/redaction.rs`).
use crate::js_text::{js_regex, utf16_len};
use fancy_regex::{Captures, Regex};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::sync::{OnceLock, PoisonError, RwLock, RwLockReadGuard};

const SECRET_LABEL: &str = r"[A-Za-z0-9_.-]{0,64}(?:password|passwd|passphrase|secret|token|credential|authorization|cookie|api[_-]?key|private[_-]?key|signing[_-]?key)[A-Za-z0-9_.-]{0,64}";
const MIN_REGISTERED_SECRET_LENGTH: usize = 8;
const MAX_EMBEDDED_SCANS: usize = 16;
const UNSCANNED: &str = "[redacted-unscanned]";
const VALUE_MARKER: &str = "__codebot_registered_value__";
const LABEL_MARKER: &str = "__codebot_registered_secret_authorization";
const MAX_CONVERSION_DEPTH: usize = 32;
const HOST: u8 = 1;
const HOST_SEPARATOR: u8 = 2;

struct Rules {
    bearer: Regex,
    auth_header: Regex,
    credential: Regex,
    known_prefixes: Regex,
    webhook: Regex,
    jwt: Regex,
    pem_begin: Regex,
    pem_end: Regex,
    pem_tail: Regex,
    cookie: Regex,
    query_secret: Regex,
    url_password: Regex,
    email: Regex,
    secret_key: Regex,
    json_bare_key: Regex,
    header_key: Regex,
    rule_word: Regex,
    url_host: Regex,
    json_only_shape: Regex,
    json_escape: Regex,
    markers: Regex,
    post_token_char: Regex,
    post_token_tail: Regex,
    sentence_dots: Regex,
    short_label: Regex,
    secret_flag: Regex,
    token_flag: Regex,
    user_flag: Regex,
    named_value: Regex,
}

fn rules() -> &'static Rules {
    static RULES: OnceLock<Rules> = OnceLock::new();
    RULES.get_or_init(|| {
        let iu = |p: &str| js_regex(p, true, true);
        let plain = |p: &str| js_regex(p, true, false);
        Rules {
            bearer: iu(r"Bearer\s+[A-Za-z0-9._~+/=-]{8,}"),
            auth_header: iu(r#"(authorization["']?\s*[=:]+\s*)[A-Za-z][A-Za-z0-9_-]{0,31}\s+[A-Za-z0-9._~+/=-]{8,}"#),
            credential: iu(&format!(r#"(["']?(?:{SECRET_LABEL})["']?\s*[=:]+\s*)(\[redacted\]|"[^"]*"|'[^']*'|[^\s,;)}}\]]+)"#)),
            known_prefixes: js_regex(
                r"(?<![A-Za-z0-9_-])(?:(?:sk-ant|sk-|sk_|xai-|ghp_|gho_|ghu_|ghr_|ghs_|github_pat_|AKIA|xox[abeoprs]-|xapp-|glpat-|rk_live_|rk_test_)[A-Za-z0-9._-]{8,}|whsec_[A-Za-z0-9+/=._-]{8,}|AIza[A-Za-z0-9_-]{30,}|(?:npm|hf|gsk)_[A-Za-z0-9]{30,}|ASIA[A-Z0-9]{16}(?![A-Za-z0-9])|ya29\.[A-Za-z0-9_-]{20,}|GOCSPX-[A-Za-z0-9_-]{20,}|SG\.[A-Za-z0-9_-]{16,}\.[A-Za-z0-9_-]{16,}|shp(?:at|ca|pa|ss)_[A-Fa-f0-9]{32}|do[opr]_v1_[a-f0-9]{64}|(?:bot)?\d{6,12}:[A-Za-z0-9_-]{35}(?![A-Za-z0-9_-]))",
                false,
                false,
            ),
            webhook: iu(r#"(https:\/\/(?:hooks\.slack\.com\/(?:services|workflows|triggers)\/|(?:(?:canary|ptb)\.)?discord(?:app)?\.com\/api\/(?:v\d+\/)?webhooks\/))(?!\[redacted\])[^\s"'<>?#)\]]+"#),
            jwt: js_regex(r"(?<![A-Za-z0-9_-])eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*", false, false),
            // PEM_PRIVATE_KEY is matched by hand (`replace_pem`): the repetition {0,16384} of a class does not compile as one regex.
            pem_begin: js_regex(r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----", true, false),
            pem_end: js_regex(r"-----END [A-Z0-9 ]{0,40}PRIVATE KEY-----", true, false),
            pem_tail: js_regex(r"^(?:\\[rn]|\s)*[A-Za-z0-9+/=]{16,}", true, false),
            cookie: iu(r#"(\bcookie["']?\s*:\s*["']?)[^\s=;,"'\\]{1,256}=(?:\\.|"[^"\r\n\\]{0,4096}"(?=;|[ \t]*(?:[\r\n]|$))|[^\r\n"'\\])*"#),
            query_secret: iu(r#"([?&](?:key|code|ticket|sig)=)(?!\[redacted\])(?=[^&#\s"'<>)\]]{0,256}\d)[^&#\s"'<>)\]]{8,}"#),
            url_password: iu(r#"(\b[a-z][a-z0-9+.-]{0,31}:\/\/[^\s:/?#@\[\]"'<>]{0,256}:)[^\s/?#@"'<>]{1,256}(?=@)"#),
            email: iu(r"[A-Z0-9._%+-]{1,64}@[A-Z0-9.-]{1,255}\.[A-Z]{2,24}"),
            secret_key: iu(&format!("^(?:{SECRET_LABEL}|keys?)$")),
            json_bare_key: iu(r#"("keys?"\s*:\s*)(\[redacted\]|"[^"]*"|'[^']*'|[^\s,;)}\]]+)"#),
            header_key: iu("^headers$"),
            rule_word: iu(r"password|passwd|passphrase|secret|token|credential|authorization|cookie|api[_-]?key|private[_-]?key|signing[_-]?key|bearer|basic|digest|headers|keys?"),
            url_host: iu(r"(?<![A-Za-z0-9+.-])(https?:\/\/(?:[^\s/?#@]*@)?)([\p{L}\p{N}.-]+)"),
            json_only_shape: iu(&format!(
                r#""headers"\s*:|"(?:name|key)"\s*:\s*"(?:{SECRET_LABEL}|keys?)"|(?<![A-Za-z0-9_.-])(?:["']?(?:{SECRET_LABEL})["']?|"keys?")\s*[=:]\s*[{{\[]"#
            )),
            json_escape: plain(r#"\\(?:u([0-9A-Fa-f]{4})|(["\\/bfnrt]))"#),
            markers: js_regex(&format!("{VALUE_MARKER}|{LABEL_MARKER}"), true, false),
            post_token_char: plain(r"^[\p{L}\p{N}._~+@%-]$"),
            post_token_tail: plain(r"^[\p{L}\p{N}._~+@-]*"),
            sentence_dots: plain(r"^\.*$"),
            short_label: plain(
                r#"((?<![A-Za-z0-9_$.-])(?:[A-Z0-9]{1,32}_(?:PASS|PWD)|(?:db|user|root|admin|smtp|ftp|mail|mysql|pg|postgres|redis)_(?:pass|pwd)|pwd|Pwd)["']?\s*[=:]\s*)(?!\[redacted\]|[$/~<])("[^"]*"|'[^']*'|[^\s,;)}\]]+)"#,
            ),
            secret_flag: plain(r#"((?<!\S)--(?:password|passwd|passphrase)\s+)(?!\[redacted\]|[-$<])("[^"]*"|'[^']*'|[^\s"']+)"#),
            token_flag: plain(
                r#"((?<!\S)--(?:token|api-key|secret|client-secret|access-token|auth-token)\s+)(?!\[redacted\]|[-$<])(?=["']?[^\s"']*\d)("[^"]{8,}"|'[^']{8,}'|[^\s"']{8,})"#,
            ),
            user_flag: plain(r#"(\bcurl\b[^\r\n|;]{0,512}?\s(?:-u|--user)[\s=]*["']?[^\s:"'$]{1,128}:)(?!\[redacted\])([^\s"'$][^\s"']{0,255})"#),
            named_value: iu(&format!(r#"("(?:name|key)"\s*:\s*"(?:{SECRET_LABEL}|keys?)"\s*,\s*"value"\s*:\s*)("(?:[^"\\]|\\.)*")"#)),
        }
    })
}

fn is_match(re: &Regex, s: &str) -> bool {
    re.is_match(s).unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Unscanned {
    Drop,
    KeepPastScanBound,
    Keep,
}

#[derive(Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
    pattern: Option<Regex>,
    public: HashSet<String>,
}

fn uri_encoded(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// `registerPublicValues`.
    pub fn register_public_values<'a>(&mut self, values: impl IntoIterator<Item = &'a str>) {
        for v in values {
            if !v.is_empty() {
                self.public.insert(v.to_string());
            }
        }
    }

    /// `registerSecretValue(s)`.
    pub fn register_secret_values<'a>(&mut self, values: impl IntoIterator<Item = &'a str>, allow_short: bool) {
        let size = self.secrets.len();
        for value in values {
            if value.is_empty() || (!allow_short && utf16_len(value) < MIN_REGISTERED_SECRET_LENGTH) {
                continue;
            }
            let json = serde_json::to_string(value).unwrap_or_default();
            for form in [value.to_string(), json[1..json.len() - 1].to_string(), uri_encoded(value)] {
                if !self.secrets.contains(&form) {
                    self.secrets.push(form);
                }
            }
        }
        if self.secrets.len() == size {
            return;
        }
        self.rebuild_pattern();
    }

    fn rebuild_pattern(&mut self) {
        let mut sorted: Vec<&String> = self.secrets.iter().collect();
        sorted.sort_by_key(|s| std::cmp::Reverse(utf16_len(s)));
        let alternatives: Vec<String> = sorted.iter().map(|s| fancy_regex::escape(s).into_owned()).collect();
        self.pattern = Some(js_regex(&alternatives.join("|"), true, false));
    }

    /// Takes the secrets (all their forms) and public values of `other` that this redactor does not have yet.
    pub fn absorb(&mut self, other: &Redactor) {
        for value in &other.public {
            if !self.public.contains(value) {
                self.public.insert(value.clone());
            }
        }
        let size = self.secrets.len();
        for form in &other.secrets {
            if !self.secrets.contains(form) {
                self.secrets.push(form.clone());
            }
        }
        if self.secrets.len() != size {
            self.rebuild_pattern();
        }
    }

    pub fn register_secret_value(&mut self, value: &str, allow_short: bool) {
        self.register_secret_values([value], allow_short);
    }

    fn is_public_value_around(&self, candidate: &str, secret: &str) -> bool {
        utf16_len(candidate) > utf16_len(secret) && candidate.contains(secret) && self.public.contains(candidate)
    }

    fn is_public_token(&self, token: &str, secret: &str) -> bool {
        if self.public.is_empty() {
            return false;
        }
        if self.is_public_value_around(token, secret) {
            return true;
        }
        token.ends_with('.') && self.is_public_value_around(token.trim_end_matches('.'), secret)
    }

    pub fn redact_text(&self, value: &str) -> String {
        self.redact(value, true, Unscanned::Drop)
    }

    pub fn redact_secrets(&self, value: &str) -> String {
        self.redact(value, false, Unscanned::KeepPastScanBound)
    }

    pub fn contains_secret(&self, value: &str) -> bool {
        self.redact(value, true, Unscanned::Keep) != value
    }

    pub fn redact_post_text(&self, value: &str) -> String {
        self.mask_whole_registered_secrets(&apply_key_format_rules(value))
    }

    /// `redactValue` / `toLogValue`.
    pub fn redact_value(&self, value: &Value) -> Value {
        self.convert_value(value, &mut Vec::new(), true, Unscanned::Drop, 0)
    }

    /// `toSecretSafeValue`.
    pub fn to_secret_safe_value(&self, value: &Value) -> Value {
        self.convert_value(value, &mut Vec::new(), false, Unscanned::Keep, 0)
    }

    fn redact(&self, value: &str, emails: bool, unscanned: Unscanned) -> String {
        let marked = self.mark_registered_secrets(value);
        let redacted = match self.redact_serialized_json(&marked, emails) {
            Some(r) => r,
            None => apply_text_rules(&self.redact_embedded_json(&marked, emails, unscanned), emails),
        };
        if marked == value { redacted } else { rules().markers.replace_all(&redacted, "[redacted]").into_owned() }
    }

    fn mark_registered_secrets(&self, value: &str) -> String {
        let Some(pattern) = &self.pattern else { return value.to_string() };
        let bytes = value.as_bytes();
        let token_char = is_token_byte;
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        let mut hosts: Option<Option<Vec<u8>>> = None;
        let mut from = 0;
        while let Some(m) = pattern.find_from_pos(value, from).ok().flatten() {
            let (mut start, mut end) = (m.start(), m.end());
            if utf16_len(m.as_str()) < MIN_REGISTERED_SECRET_LENGTH && !stands_alone(value, start, end) {
                from = start + value[start..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            from = end;
            let flags = hosts.get_or_insert_with(|| if value.contains("://") { Some(url_hosts(value)) } else { None });
            if let Some(f) = flags
                && f[start..end].iter().all(|x| *x == HOST) {
                    continue;
                }
            let flag_at = |i: usize| flags.as_ref().is_some_and(|f| f[i] != 0);
            let floor = ranges.last().map_or(0, |r| r.1);
            while start > floor && !flag_at(start - 1) && token_char(bytes[start - 1]) {
                start -= 1;
            }
            if ranges.last().is_some_and(|r| end <= r.1) {
                continue;
            }
            while end < bytes.len() && !flag_at(end) && token_char(bytes[end]) {
                end += 1;
            }
            if self.is_public_token(&value[start..end], m.as_str()) {
                continue;
            }
            match ranges.last_mut() {
                Some(prev) if start <= prev.1 => prev.1 = end,
                _ => ranges.push((start, end)),
            }
        }
        if ranges.is_empty() {
            return value.to_string();
        }
        let mut result = String::new();
        let mut copied = 0;
        for (start, end) in ranges {
            let token = &value[start..end];
            result.push_str(&value[copied..start]);
            result.push_str(if is_match(&rules().rule_word, token) { LABEL_MARKER } else { VALUE_MARKER });
            copied = end;
        }
        result.push_str(&value[copied..]);
        result
    }

    fn mask_whole_registered_secrets(&self, value: &str) -> String {
        let Some(pattern) = &self.pattern else { return value.to_string() };
        let mut out = String::new();
        let mut last = 0;
        for m in pattern.find_iter(value).flatten() {
            if is_whole_token(value, m.start(), m.end()) {
                out.push_str(&value[last..m.start()]);
                out.push_str("[redacted]");
                last = m.end();
            }
        }
        out.push_str(&value[last..]);
        out
    }

    fn redact_serialized_json(&self, value: &str, emails: bool) -> Option<String> {
        let trimmed = crate::js_text::js_trim(value);
        if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
            return None;
        }
        self.parse_redacted(trimmed, emails)
    }

    fn parse_redacted(&self, candidate: &str, emails: bool) -> Option<String> {
        let parsed: Value = serde_json::from_str(candidate).ok()?;
        let converted = self.convert_value(&parsed, &mut Vec::new(), emails, Unscanned::Drop, 0);
        if unchanged_key_count(&parsed, &converted) == written_key_count(candidate) as i64 {
            return Some(candidate.to_string());
        }
        serde_json::to_string(&converted).ok()
    }

    fn redact_embedded_json(&self, value: &str, emails: bool, unscanned: Unscanned) -> String {
        let mut result = String::new();
        let mut index = 0;
        let mut scans = 0;
        let bytes = value.as_bytes();
        while index < value.len() {
            let Some(start) = (index..bytes.len()).find(|&i| bytes[i] == b'{' || bytes[i] == b'[') else { break };
            if scans >= MAX_EMBEDDED_SCANS {
                return match unscanned {
                    Unscanned::KeepPastScanBound => result + &rules().named_value.replace_all(&value[index..], redact_assigned),
                    Unscanned::Keep => result + &value[index..start] + &kept_or_unscanned(&value[start..], emails, self),
                    Unscanned::Drop => format!("{}{}{UNSCANNED}", result, &value[index..start]),
                };
            }
            scans += 1;
            let end = find_balanced_end(bytes, start);
            if end.is_none() && starts_like_json(bytes, start) && (unscanned != Unscanned::Keep || self.hides_secret(&value[start..], emails)) {
                return format!("{}{}{UNSCANNED}", result, &value[index..start]);
            }
            let parsed = end.and_then(|e| self.parse_redacted(&value[start..e], emails));
            match parsed {
                None => {
                    if let Some(e) = end.filter(|_| starts_like_json(bytes, start)) {
                        result.push_str(&value[index..start]);
                        result.push_str(&if unscanned == Unscanned::Keep { kept_or_unscanned(&value[start..e], emails, self) } else { UNSCANNED.to_string() });
                        index = e;
                        continue;
                    }
                    let mut next = start + 1;
                    while next < bytes.len() && (bytes[next] == b'{' || bytes[next] == b'[') {
                        next += 1;
                    }
                    result.push_str(&value[index..next]);
                    index = next;
                }
                Some(p) => {
                    result.push_str(&value[index..start]);
                    result.push_str(&p);
                    index = end.unwrap_or(start);
                }
            }
        }
        result + &value[index.min(value.len())..]
    }

    fn hides_secret(&self, text: &str, emails: bool) -> bool {
        let decoded = json_unescaped(text);
        is_match(&rules().json_only_shape, &decoded) || (decoded != text && apply_text_rules(&decoded, emails) != decoded)
    }

    fn convert_value(&self, value: &Value, seen: &mut Vec<*const Value>, emails: bool, unscanned: Unscanned, depth: usize) -> Value {
        let text = |s: &str| self.redact(s, emails, unscanned);
        match value {
            Value::String(s) => Value::String(text(s)),
            Value::Array(list) => {
                if seen.contains(&(value as *const Value)) {
                    return Value::String("[circular]".into());
                }
                if depth >= MAX_CONVERSION_DEPTH {
                    return Value::String("[too deep]".into());
                }
                seen.push(value as *const Value);
                Value::Array(list.iter().map(|e| self.convert_value(e, seen, emails, unscanned, depth + 1)).collect())
            }
            Value::Object(o) => {
                if depth >= MAX_CONVERSION_DEPTH {
                    return Value::String("[too deep]".into());
                }
                seen.push(value as *const Value);
                let secret_pair = o.iter().any(|(k, v)| (k == "key" || k == "name") && v.as_str().is_some_and(|s| is_match(&rules().secret_key, s)));
                let mut out = Map::new();
                for (key, entry) in o {
                    let converted = if secret_pair && key == "value" { Value::String("[redacted]".into()) } else { self.convert_entry(key, entry, seen, emails, unscanned, depth) };
                    out.insert(text(key), converted);
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }

    fn convert_entry(&self, key: &str, entry: &Value, seen: &mut Vec<*const Value>, emails: bool, unscanned: Unscanned, depth: usize) -> Value {
        if is_match(&rules().secret_key, key) {
            return Value::String("[redacted]".into());
        }
        let converted = self.convert_value(entry, seen, emails, unscanned, depth + 1);
        if !is_match(&rules().header_key, key) || !(entry.is_object() || entry.is_array()) {
            return converted;
        }
        redact_header_strings(&converted)
    }
}

fn redact_header_strings(v: &Value) -> Value {
    match v {
        Value::String(_) => Value::String("[redacted]".into()),
        Value::Array(a) => Value::Array(a.iter().map(redact_header_strings).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, e)| (k.clone(), redact_header_strings(e))).collect()),
        other => other.clone(),
    }
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._~+/@%-".contains(&byte)
}

fn stands_alone(value: &str, start: usize, end: usize) -> bool {
    let bytes = value.as_bytes();
    let before = start.checked_sub(1).map(|index| bytes[index]);
    if bytes.get(end) == Some(&b'@') && matches!(before, Some(b':' | b'/')) {
        return true;
    }
    if before.is_some_and(is_token_byte) && !ends_with_percent_escape(value, start) {
        return false;
    }
    let after = value[end..].trim_start_matches('.');
    !after.bytes().next().is_some_and(is_token_byte)
}

fn is_whole_token(value: &str, start: usize, end: usize) -> bool {
    let r = rules();
    let before = value[..start].chars().next_back();
    if value[end..].starts_with('@') && value[..start].ends_with("://") {
        return true;
    }
    if let Some(c) = before
        && is_match(&r.post_token_char, &c.to_string()) && !ends_with_percent_escape(value, start) {
            return false;
        }
    let tail = r.post_token_tail.find(&value[end..]).ok().flatten().map_or("", |m| m.as_str());
    is_match(&r.sentence_dots, tail)
}

fn ends_with_percent_escape(value: &str, end: usize) -> bool {
    let bytes = value.as_bytes();
    end >= 3 && bytes[end - 3] == b'%' && bytes[end - 2].is_ascii_hexdigit() && bytes[end - 1].is_ascii_hexdigit()
}

fn url_hosts(value: &str) -> Vec<u8> {
    let mut flags = vec![0u8; value.len()];
    for caps in rules().url_host.captures_iter(value).flatten() {
        let prefix = caps.get(1).map_or("", |m| m.as_str());
        let host = caps.get(2);
        let start = caps.get(0).map_or(0, |m| m.start()) + prefix.len();
        let len = host.map_or(0, |m| m.as_str().len());
        for f in &mut flags[start..start + len] {
            *f = HOST;
        }
        if prefix.ends_with('@') {
            flags[start - 1] = HOST_SEPARATOR;
        }
    }
    flags
}

fn redact_key_formats_before_labels(value: &str) -> String {
    let r = rules();
    let v = replace_pem(value);
    let v = r.cookie.replace_all(&v, "${1}[redacted]").into_owned();
    let v = r.auth_header.replace_all(&v, "${1}[redacted]").into_owned();
    r.bearer.replace_all(&v, "[redacted]").into_owned()
}

/// `value.replace(PEM_PRIVATE_KEY, "[redacted]")`: a private key block with its END line within 16384 characters, or
/// (no END line) the header followed by 16+ base64 characters, up to the end of the text.
fn replace_pem(value: &str) -> String {
    let r = rules();
    let mut out = String::new();
    let mut copied = 0;
    let mut from = 0;
    while from <= value.len() {
        let Some(begin) = r.pem_begin.find_from_pos(value, from).ok().flatten() else { break };
        let body = begin.end();
        let rest = &value[body..];
        let ended = r.pem_end.find(rest).ok().flatten().filter(|m| rest[..m.start()].chars().count() <= 16384);
        let end = match ended {
            Some(m) => Some(body + m.end()),
            None => r.pem_tail.is_match(rest).unwrap_or(false).then_some(value.len()),
        };
        match end {
            Some(end) => {
                out.push_str(&value[copied..begin.start()]);
                out.push_str("[redacted]");
                copied = end;
                from = end.max(begin.start() + 1);
            }
            None => from = begin.start() + value[begin.start()..].chars().next().map_or(1, char::len_utf8),
        }
    }
    out.push_str(&value[copied..]);
    out
}

fn redact_key_formats_after_labels(value: &str) -> String {
    let r = rules();
    let v = r.url_password.replace_all(value, "${1}[redacted]").into_owned();
    let v = r.webhook.replace_all(&v, "${1}[redacted]").into_owned();
    let v = r.known_prefixes.replace_all(&v, "[redacted]").into_owned();
    r.jwt.replace_all(&v, "[redacted]").into_owned()
}

fn apply_key_format_rules(value: &str) -> String {
    redact_key_formats_after_labels(&redact_key_formats_before_labels(value))
}

fn redact_assigned(caps: &Captures) -> String {
    let label = caps.get(1).map_or("", |m| m.as_str());
    let value = caps.get(2).map_or("", |m| m.as_str());
    let quote = if value.starts_with('"') { "\"" } else if value.starts_with('\'') { "'" } else { "" };
    format!("{label}{quote}[redacted]{quote}")
}

fn apply_text_rules(value: &str, emails: bool) -> String {
    let r = rules();
    let v = redact_key_formats_before_labels(value);
    let v = r.credential.replace_all(&v, redact_assigned).into_owned();
    let v = r.json_bare_key.replace_all(&v, redact_assigned).into_owned();
    let v = r.query_secret.replace_all(&v, "${1}[redacted]").into_owned();
    let v = r.short_label.replace_all(&v, redact_assigned).into_owned();
    let v = r.secret_flag.replace_all(&v, redact_assigned).into_owned();
    let v = r.token_flag.replace_all(&v, redact_assigned).into_owned();
    let v = r.user_flag.replace_all(&v, "${1}[redacted]").into_owned();
    let redacted = redact_key_formats_after_labels(&v);
    if emails { r.email.replace_all(&redacted, "[redacted-email]").into_owned() } else { redacted }
}

fn json_unescaped(text: &str) -> String {
    rules()
        .json_escape
        .replace_all(text, |c: &Captures| match c.get(1) {
            Some(code) => char::from_u32(u32::from_str_radix(code.as_str(), 16).unwrap_or(0xFFFD)).unwrap_or('\u{FFFD}').to_string(),
            None => match c.get(2).map_or("", |m| m.as_str()) {
                "b" => "\u{8}".into(),
                "f" => "\u{c}".into(),
                "n" => "\n".into(),
                "r" => "\r".into(),
                "t" => "\t".into(),
                other => other.to_string(),
            },
        })
        .into_owned()
}

fn kept_or_unscanned(text: &str, emails: bool, redactor: &Redactor) -> String {
    if redactor.hides_secret(text, emails) { UNSCANNED.to_string() } else { text.to_string() }
}

fn starts_like_json(bytes: &[u8], start: usize) -> bool {
    for &c in &bytes[start + 1..] {
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'{' | b'[') {
            continue;
        }
        return c == b'"';
    }
    false
}

fn find_balanced_end(bytes: &[u8], start: usize) -> Option<usize> {
    let (mut depth, mut in_string, mut escaped) = (0i32, false, false);
    for (i, &c) in bytes.iter().enumerate().skip(start) {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                in_string = false;
            }
            continue;
        }
        match c {
            b'"' => in_string = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

fn unchanged_key_count(parsed: &Value, converted: &Value) -> i64 {
    match (parsed, converted) {
        (Value::Object(a), Value::Object(b)) => {
            if a.len() != b.len() {
                return -1;
            }
            let mut count = a.len() as i64;
            for ((ka, va), (kb, vb)) in a.iter().zip(b.iter()) {
                let inner = if ka == kb { unchanged_key_count(va, vb) } else { -1 };
                if inner < 0 {
                    return -1;
                }
                count += inner;
            }
            count
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return -1;
            }
            let mut count = 0;
            for (va, vb) in a.iter().zip(b.iter()) {
                let inner = unchanged_key_count(va, vb);
                if inner < 0 {
                    return -1;
                }
                count += inner;
            }
            count
        }
        (Value::Object(_) | Value::Array(_), _) | (_, Value::Object(_) | Value::Array(_)) => -1,
        (a, b) => -i64::from(a != b),
    }
}

fn written_key_count(text: &str) -> usize {
    let b = text.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        i += 1;
        while i < b.len() && b[i] != b'"' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        let mut next = i + 1;
        while next < b.len() && matches!(b[next], b' ' | b'\t' | b'\n' | b'\r') {
            next += 1;
        }
        if next < b.len() && b[next] == b':' {
            count += 1;
        }
        i += 1;
    }
    count
}

/// The registry of the process. The redactions hold its read lock and run no code of a caller; the registrations
/// read the caller's values before they take the write lock.
fn process_registry() -> &'static RwLock<Redactor> {
    static REGISTRY: OnceLock<RwLock<Redactor>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(Redactor::new()))
}

fn read_process_registry() -> RwLockReadGuard<'static, Redactor> {
    process_registry().read().unwrap_or_else(PoisonError::into_inner)
}

/// `registerPublicValues(values)` for the whole process: a public value that contains a registered secret is kept.
pub fn register_public_values<'a>(values: impl IntoIterator<Item = &'a str>) {
    let values: Vec<&str> = values.into_iter().collect();
    process_registry().write().unwrap_or_else(PoisonError::into_inner).register_public_values(values);
}

/// `registerSecretValues(values, { allowShort })` for the whole process. Without `allow_short`, a value shorter than
/// 8 UTF-16 units is not registered.
pub fn register_secret_values<'a>(values: impl IntoIterator<Item = &'a str>, allow_short: bool) {
    let values: Vec<&str> = values.into_iter().collect();
    process_registry().write().unwrap_or_else(PoisonError::into_inner).register_secret_values(values, allow_short);
}

/// `registerSecretValue(value, { allowShort })` for the whole process.
pub fn register_secret_value(value: &str, allow_short: bool) {
    register_secret_values([value], allow_short);
}

/// A copy of the registry of the process now, for code that takes a `&Redactor` (a later registration does not
/// reach the copy).
pub fn process_redactor() -> Redactor {
    read_process_registry().clone()
}

/// Gives `redactor` the secrets and public values registered in the process so far. TS has one registry
/// (`@codebot/logging`); an engine or service of this crate keeps its own `Redactor` (the values the TypeScript side
/// sends with `runtime:redaction.register*`), so in the Tauri app, where the app registers in the process registry, it
/// takes those too before it redacts.
pub fn absorb_process_registry(redactor: &mut Redactor) {
    redactor.absorb(&read_process_registry());
}

/// `redactText` with the secrets and public values of the process.
pub fn redact_text(value: &str) -> String {
    read_process_registry().redact_text(value)
}

/// `redactSecrets` with the secrets and public values of the process.
pub fn redact_secrets(value: &str) -> String {
    read_process_registry().redact_secrets(value)
}

/// `containsSecret` with the secrets and public values of the process.
pub fn contains_secret(value: &str) -> bool {
    read_process_registry().contains_secret(value)
}

/// `redactPostText` with the secrets of the process.
pub fn redact_post_text(value: &str) -> String {
    read_process_registry().redact_post_text(value)
}

/// `redactValue` / `toLogValue` with the secrets and public values of the process.
pub fn redact_value(value: &Value) -> Value {
    read_process_registry().redact_value(value)
}

/// `toSecretSafeValue` with the secrets and public values of the process.
pub fn to_secret_safe_value(value: &Value) -> Value {
    read_process_registry().to_secret_safe_value(value)
}

pub fn call(redactor: &mut Redactor, name: &str, p: &Value) -> Option<Result<Value, crate::service::ServiceError>> {
    let text = p.get("text").and_then(Value::as_str).unwrap_or("");
    Some(Ok(match name {
        "registerSecretValues" => {
            let values: Vec<String> = p.get("values").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
            redactor.register_secret_values(values.iter().map(String::as_str), p.get("allowShort").and_then(Value::as_bool).unwrap_or(false));
            Value::Null
        }
        "registerPublicValues" => {
            let values: Vec<String> = p.get("values").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
            redactor.register_public_values(values.iter().map(String::as_str));
            Value::Null
        }
        "redactText" => Value::String(redactor.redact_text(text)),
        "redactSecrets" => Value::String(redactor.redact_secrets(text)),
        "containsSecret" => Value::Bool(redactor.contains_secret(text)),
        "redactPostText" => Value::String(redactor.redact_post_text(text)),
        "redactValue" => redactor.redact_value(p.get("value").unwrap_or(&Value::Null)),
        "toSecretSafeValue" => redactor.to_secret_safe_value(p.get("value").unwrap_or(&Value::Null)),
        _ => return None,
    }))
}
