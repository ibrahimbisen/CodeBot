//! The hidden reload of the main window (`hiddenReload` group), the part without windows: the policy
//! (`readHiddenReloadPolicy`), the watch (`followHiddenReload`) as a state machine over a [`Host`], and the check of
//! `hidden-reload:answer` (`hidden-reload-handlers.ts`, `isHiddenReloadAnswer`). Electron:
//! `src/main/main-window-hidden-reload.ts`. The Tauri shell drives it (`crates/tauri-shell/src/ws_groups/`): its
//! timers call [`Watch::check`] every `checkMs` and [`Watch::answer_timeout`] at [`Watch::answer_deadline`], its
//! window events call [`Watch::shown`], [`Watch::navigated`] and [`Watch::closed`].
//!
//! Times are milliseconds as `f64` (JavaScript's `Date.now()` arithmetic), counted from any fixed start.
//! Parity test: `tests/hidden_reload.rs` replays `crates/tauri-shell/src/ws_groups/fixtures/hidden-reload.json`,
//! recorded from the Electron code by `tools/record-hidden-reload.test.ts`.
use crate::inputs::is_js_space;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// `IPC_ENDPOINTS.hiddenReload.request.channel`: the event that asks the main page for its answer.
pub const REQUEST_EVENT: &str = "hidden-reload:request";
/// `IPC_ENDPOINTS.hiddenReload.answer.channel`.
pub const ANSWER_CHANNEL: &str = "hidden-reload:answer";
/// The error of an answer from another window (`hidden-reload-handlers.ts`).
pub const OUTSIDE_MAIN_WINDOW: &str = "Rejected hidden reload IPC request outside the main window.";
/// `parseHiddenReloadAnswer`'s error.
pub const INVALID_ANSWER: &str = "Hidden reload answer is invalid.";

const KEEPS_PAGE: &str = "The hidden main window keeps its page for now.";
const RELOADING: &str = "Reloading the hidden main window to free its memory.";
const RELOAD_FAILED: &str = "Could not reload the hidden main window.";

/// `HIDDEN_RELOAD_BLOCKERS` of `ipc-hidden-reload.ts`: the reasons the page may give to keep itself.
pub const PAGE_BLOCKERS: [&str; 15] = [
    "workspace",
    "page",
    "dialog",
    "input",
    "draft",
    "edit",
    "upload",
    "sending",
    "working",
    "voice",
    "scroll",
    "side-panel",
    "remote-desktop",
    "dock",
    "island",
];

/// `INPUT_LIMITS.identifier`: the longest request id, in UTF-16 units.
const IDENTIFIER_LIMIT: usize = 128;

const WORKING_BLOCKERS: [&str; 2] = ["working", "agents-working"];
const WORKING_LIMIT_FACTOR: f64 = 10.0 / 3.0;

const SECOND_MS: f64 = 1_000.0;
const MINUTE_MS: f64 = 60.0 * SECOND_MS;

/// `HiddenReloadPolicy`, in milliseconds (the memory limit in MB).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub hidden_ms: f64,
    pub limit_mb: f64,
    pub gap_ms: f64,
    pub check_ms: f64,
    pub ask_again_ms: f64,
    pub answer_ms: f64,
}

/// `HIDDEN_RELOAD_POLICY`: the policy of the packaged app.
pub const PACKAGED_POLICY: Policy = Policy {
    hidden_ms: 10.0 * MINUTE_MS,
    limit_mb: 900.0,
    gap_ms: 30.0 * MINUTE_MS,
    check_ms: MINUTE_MS,
    ask_again_ms: 5.0 * MINUTE_MS,
    answer_ms: 10.0 * SECOND_MS,
};

/// `readHiddenReloadPolicy(environment, isPackaged)`: `None` turns the hidden reload off. `environment` reads one
/// variable (`None` when it is not set).
pub fn read_policy(environment: impl Fn(&str) -> Option<String>, packaged: bool) -> Option<Policy> {
    if environment("CODEBOT_HIDDEN_RELOAD").as_deref() == Some("0") {
        return None;
    }
    if packaged {
        return Some(PACKAGED_POLICY);
    }
    let positive = |name: &str| {
        let value = environment(name).map_or(f64::NAN, |text| js_number(&text));
        (value.is_finite() && value > 0.0).then_some(value)
    };
    let hidden_seconds = positive("CODEBOT_DEV_HIDDEN_RELOAD_SECONDS");
    let limit_mb = positive("CODEBOT_DEV_HIDDEN_RELOAD_LIMIT_MB");
    let gap_seconds = positive("CODEBOT_DEV_HIDDEN_RELOAD_GAP_SECONDS");
    if hidden_seconds.is_none() && limit_mb.is_none() && gap_seconds.is_none() {
        return Some(PACKAGED_POLICY);
    }
    let hidden_ms = hidden_seconds.map_or(PACKAGED_POLICY.hidden_ms, |seconds| seconds * SECOND_MS);
    let gap_ms = gap_seconds.map_or(PACKAGED_POLICY.gap_ms, |seconds| seconds * SECOND_MS);
    let check_ms = PACKAGED_POLICY.check_ms.min(SECOND_MS.max(hidden_ms / 4.0));
    Some(Policy {
        hidden_ms,
        limit_mb: limit_mb.unwrap_or(PACKAGED_POLICY.limit_mb),
        gap_ms,
        check_ms,
        ask_again_ms: PACKAGED_POLICY.ask_again_ms.min(check_ms.max(hidden_ms)),
        answer_ms: PACKAGED_POLICY.answer_ms,
    })
}

/// `StrUnsignedDecimalLiteral` without `Infinity`: digits, an optional point with digits on either side (at least one
/// digit in all), an optional exponent with an optional sign.
fn is_decimal_literal(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    let digits = |index: &mut usize| {
        let start = *index;
        while *index < bytes.len() && bytes[*index].is_ascii_digit() {
            *index += 1;
        }
        *index - start
    };
    let mut mantissa = digits(&mut index);
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        mantissa += digits(&mut index);
    }
    if mantissa == 0 {
        return false;
    }
    if index < bytes.len() && (bytes[index] == b'e' || bytes[index] == b'E') {
        index += 1;
        if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
            index += 1;
        }
        if digits(&mut index) == 0 {
            return false;
        }
    }
    index == bytes.len()
}

/// The value of `0x`, `0o` or `0b` digits; NaN when a digit is wrong or there is none.
fn radix_value(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return f64::NAN;
    }
    // Exact (and rounded once, like JavaScript) while the value fits; a longer literal is summed in floating point.
    u128::from_str_radix(digits, radix).map_or_else(
        |_| digits.chars().fold(0.0, |value, c| value * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))),
        |value| value as f64,
    )
}

/// JavaScript's `Number(text)` for a string: trimmed, empty is 0, `Infinity` with a sign, `0x`/`0o`/`0b` without a
/// sign, else the decimal grammar (no `_`, no other digits than ASCII); anything else is NaN.
pub fn js_number(text: &str) -> f64 {
    let trimmed = text.trim_matches(is_js_space);
    if trimmed.is_empty() {
        return 0.0;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => Some(16),
            b'o' | b'O' => Some(8),
            b'b' | b'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            return radix_value(&trimmed[2..], radix);
        }
    }
    let unsigned = trimmed.strip_prefix(['+', '-']).unwrap_or(trimmed);
    if unsigned == "Infinity" {
        return if trimmed.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    if !is_decimal_literal(unsigned) {
        return f64::NAN;
    }
    trimmed.parse().unwrap_or(f64::NAN)
}

/// JavaScript's `Math.round`: halves go up.
pub fn js_round(value: f64) -> f64 {
    let floor = value.floor();
    if value - floor >= 0.5 { floor + 1.0 } else { floor }
}

/// A number as JavaScript prints it into JSON: an integer without a fraction.
pub fn js_number_value(value: f64) -> Value {
    const SAFE: f64 = 9_007_199_254_740_991.0;
    if value.fract() == 0.0 && value.abs() <= SAFE {
        // `-0` prints as `0` in JSON.
        #[allow(clippy::cast_possible_truncation)]
        return Value::from(value as i64);
    }
    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
}

/// `HiddenReloadAnswer`: what the main page answers to a request.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub request_id: String,
    pub blockers: Vec<String>,
    pub memory_mb: f64,
}

/// `isHiddenReloadAnswer`: an object (not an array) with a request id of 1 to 128 UTF-16 units, at most 15 known
/// blockers (repeats allowed) and a finite `memoryMb` of at least 0. Other keys are allowed.
pub fn parse_answer(input: &Value) -> Option<Answer> {
    let record = input.as_object()?;
    let request_id = record.get("requestId")?.as_str()?;
    let units = request_id.encode_utf16().count();
    if units == 0 || units > IDENTIFIER_LIMIT {
        return None;
    }
    let blockers = record.get("blockers")?.as_array()?;
    if blockers.len() > PAGE_BLOCKERS.len() {
        return None;
    }
    let blockers = blockers
        .iter()
        .map(|blocker| blocker.as_str().filter(|blocker| PAGE_BLOCKERS.contains(blocker)).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let memory_mb = record.get("memoryMb")?.as_f64()?;
    (memory_mb.is_finite() && memory_mb >= 0.0).then(|| Answer {
        request_id: request_id.to_owned(),
        blockers,
        memory_mb,
    })
}

/// The `hidden-reload:answer` handler: the caller must be the main window, then the answer is checked
/// (`authorizedHandler(fromMainWindow, parseHiddenReloadAnswer, ...)`). The handler's own answer is `null`.
pub fn answer_request(from_main_window: bool, input: &Value) -> Result<Answer, &'static str> {
    if !from_main_window {
        return Err(OUTSIDE_MAIN_WINDOW);
    }
    parse_answer(input).ok_or(INVALID_ANSWER)
}

/// A log line level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
        }
    }
}

/// The main window, the app and the effects, as the watch sees them (`followHiddenReload`'s window and
/// `HiddenReloadDependencies`).
pub trait Host {
    /// `dependencies.policy()`.
    fn policy(&self) -> Option<Policy>;
    /// `window.isDestroyed()`.
    fn window_destroyed(&self) -> bool;
    /// `!window.isVisible() || window.isMinimized()`.
    fn hidden(&self) -> bool;
    /// `contents.isDestroyed() || contents.isLoading() || contents.isCrashed()`.
    fn page_busy(&self) -> bool;
    /// `dependencies.canReload()`.
    fn can_reload(&self) -> bool;
    /// `dependencies.appBlockers()` (`agents-working`, `browser`, `computer-use`).
    fn app_blockers(&self) -> Vec<String>;
    /// `contents.isCurrentlyAudible()`.
    fn audible(&self) -> bool;
    /// `contents.isDevToolsOpened()`.
    fn devtools_open(&self) -> bool;
    /// `randomUUID()`.
    fn new_request_id(&mut self) -> String;
    /// `sendToRenderer(window, hiddenReload.request, { requestId })`: false when it was not delivered.
    fn send_request(&mut self, request_id: &str) -> bool;
    /// `dependencies.reload()` starts; the driver calls [`Watch::reload_settled`] when it ends.
    fn reload(&mut self);
    /// A line of the `main-window-hidden-reload` logger.
    fn log(&mut self, level: Level, message: &str, fields: Value);
}

#[derive(Clone, Debug)]
struct Asked {
    request_id: String,
    limit_mb: f64,
    deadline: f64,
}

/// `followHiddenReload`'s state.
#[derive(Debug)]
pub struct Watch {
    hidden_since: Option<f64>,
    page_loaded_at: f64,
    asked_at: f64,
    asked: Option<Asked>,
    reloading: bool,
    closed: bool,
}

impl Watch {
    /// The watch of a main window made at `now`.
    pub fn new(now: f64) -> Self {
        Self {
            hidden_since: None,
            page_loaded_at: now,
            asked_at: f64::NEG_INFINITY,
            asked: None,
            reloading: false,
            closed: false,
        }
    }

    /// The window closed: the driver stops its timers.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// When the open request's time limit ends (its `setTimeout`), if a request is open.
    pub fn answer_deadline(&self) -> Option<f64> {
        self.asked.as_ref().map(|asked| asked.deadline)
    }

    /// The id of the open request.
    pub fn open_request(&self) -> Option<&str> {
        self.asked.as_ref().map(|asked| asked.request_id.as_str())
    }

    /// A reload started by the watch has not ended yet.
    pub fn is_reloading(&self) -> bool {
        self.reloading
    }

    fn forget_asked(&mut self) {
        self.asked = None;
    }

    fn blockers(host: &dyn Host) -> Vec<String> {
        let mut found = host.app_blockers();
        if host.audible() {
            found.push("audio".to_owned());
        }
        if host.devtools_open() {
            found.push("devtools".to_owned());
        }
        found
    }

    /// The window's `show`, `restore` and `focus` events.
    pub fn shown(&mut self) {
        self.hidden_since = None;
        self.forget_asked();
    }

    /// The page's `did-navigate` at `now`.
    pub fn navigated(&mut self, now: f64) {
        self.page_loaded_at = now;
        self.forget_asked();
    }

    /// The window's `closed`: the interval stops and the open request is forgotten.
    pub fn closed(&mut self) {
        self.closed = true;
        self.forget_asked();
    }

    /// The open request's time limit ended (its timer fired at `now`).
    pub fn answer_timeout(&mut self, now: f64) {
        if self.asked.as_ref().is_some_and(|asked| asked.deadline <= now) {
            self.asked = None;
        }
    }

    /// One tick of the interval (`check`).
    pub fn check(&mut self, now: f64, host: &mut dyn Host) {
        if self.closed || host.window_destroyed() {
            return;
        }
        if !host.hidden() {
            self.hidden_since = None;
            return;
        }
        let hidden_since = *self.hidden_since.get_or_insert(now);
        let Some(policy) = host.policy() else { return };
        if self.asked.is_some() || self.reloading || host.page_busy() || !host.can_reload() {
            return;
        }
        if now - hidden_since < policy.hidden_ms
            || now - self.page_loaded_at < policy.gap_ms
            || now - self.asked_at < policy.ask_again_ms
        {
            return;
        }
        self.asked_at = now;
        let mut found = Self::blockers(host);
        if found.iter().all(|blocker| WORKING_BLOCKERS.contains(&blocker.as_str())) {
            found.clear();
        }
        if !found.is_empty() {
            host.log(Level::Info, KEEPS_PAGE, json!({ "blockers": found }));
            return;
        }
        let request_id = host.new_request_id();
        self.asked =
            Some(Asked { request_id: request_id.clone(), limit_mb: policy.limit_mb, deadline: now + policy.answer_ms });
        if !host.send_request(&request_id) {
            self.forget_asked();
        }
    }

    /// The main page's answer (`hidden-reload:answer`, already checked).
    pub fn answer(&mut self, reply: &Answer, host: &mut dyn Host) {
        let Some(request) = self.asked.as_ref().filter(|asked| asked.request_id == reply.request_id) else { return };
        let limit_mb = request.limit_mb;
        self.forget_asked();
        let memory_mb = js_round(reply.memory_mb);
        if memory_mb < limit_mb {
            return;
        }
        let mut found = reply.blockers.clone();
        found.extend(Self::blockers(host));
        if memory_mb >= limit_mb * WORKING_LIMIT_FACTOR {
            found.retain(|blocker| !WORKING_BLOCKERS.contains(&blocker.as_str()));
        }
        let mut fields = Map::new();
        fields.insert("memoryMb".to_owned(), js_number_value(memory_mb));
        if !found.is_empty() {
            fields.insert("blockers".to_owned(), json!(found));
            host.log(Level::Info, KEEPS_PAGE, Value::Object(fields));
            return;
        }
        if host.window_destroyed() || !host.hidden() || host.page_busy() || !host.can_reload() {
            return;
        }
        self.reloading = true;
        host.log(Level::Info, RELOADING, Value::Object(fields));
        host.reload();
    }

    /// The reload that [`Host::reload`] started ended (`Err` with the error's message when it failed).
    pub fn reload_settled(&mut self, result: Result<(), String>, host: &mut dyn Host) {
        if let Err(message) = result {
            host.log(Level::Warn, RELOAD_FAILED, json!({ "name": "Error", "message": message }));
        }
        self.reloading = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_follows_javascript() {
        assert_eq!(js_number(""), 0.0);
        assert_eq!(js_number(" \u{feff}\u{3000}"), 0.0);
        assert!(js_number("0x").is_nan());
        assert!(js_number("-0x10").is_nan());
        assert!(js_number("1_0").is_nan());
        assert!(js_number("infinity").is_nan());
        assert!(js_number("inf").is_nan());
        assert!(js_number("NaN").is_nan());
        assert!(js_number(".").is_nan());
        assert!(js_number("e5").is_nan());
        assert!(js_number("\u{85}5").is_nan());
        assert_eq!(js_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(js_number("0b101"), 5.0);
        assert_eq!(js_number("+.5e1"), 5.0);
        assert_eq!(js_number("5."), 5.0);
        assert_eq!(js_number("0x1fffffffffffff1"), 144_115_188_075_855_860.0);
    }

    #[test]
    fn round_follows_javascript() {
        assert_eq!(js_round(899.5), 900.0);
        assert_eq!(js_round(899.4), 899.0);
        assert_eq!(js_round(0.499_999_999_999_999_94), 0.0);
        assert_eq!(js_round(-2.5), -2.0);
        assert_eq!(js_number_value(950.0), json!(950));
        assert_eq!(js_number_value(-0.0), json!(0));
        assert_eq!(js_number_value(300.5), json!(300.5));
    }
}
