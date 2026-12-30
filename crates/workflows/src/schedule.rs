//! Routine schedules. Port of `packages/team-client/src/routine-schedule.ts` (+ `isRoutineSchedule` in
//! `packages/contracts/src/ipc-routines.ts`). Instants are epoch milliseconds (`i64`), like `Date.getTime()`.
//!
//! The TS code asks `Intl.DateTimeFormat` for the local calendar parts of an instant; here `zone::Zone` does that (the
//! names the app's ICU accepts, the rules of the system time zone database through jiff, so they stay current; the
//! chrono-tz rules used before were compiled in and went stale). The search itself (day by day, candidates for repeated
//! and skipped local times) is a line-by-line port, so daylight saving behaves the same: a skipped local time never
//! runs (daily 02:30 on a spring-forward day is skipped), a repeated local time returns both of its instants (TS
//! behaviour, kept for parity). Interval anchors are read with `Date.parse` (`jsdate`, local time when the text names
//! no zone), and an instant outside the JS `Date` range fails with "Invalid time value" where the TS `Intl` call throws.
use crate::zone::{MAX_DATE_MS, Zone};
use serde_json::Value;
use std::collections::BTreeSet;

pub const MINIMUM_INTERVAL_MINUTES: i64 = 3;
const MINIMUM_INTERVAL_MS: i64 = MINIMUM_INTERVAL_MINUTES * 60_000;
const MAX_SEARCH_DAYS: i64 = 366 * 5;
const MAX_GAP_MINUTES: i64 = 3 * 60;
const CRON_LIMIT: usize = 255; // INPUT_LIMITS.routineCron
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, PartialEq)]
pub enum ScheduleError {
    Invalid,
    IntervalTooShort,
    IntervalTooShortFixed,
    CronTooOften,
    AnchorInvalid,
    NoOccurrence,
    OncePassed,
    TimezoneInvalid,
    CronFields,
    CronValueInvalid(String),
    CronFieldEmpty(String),
    /// Messages the TS code writes inline, not through the i18n table.
    Literal(String),
}

impl ScheduleError {
    /// The English text of the `error.backend.routine*` strings.
    pub fn message(&self) -> String {
        let m = MINIMUM_INTERVAL_MINUTES;
        match self {
            Self::Invalid => "The routine schedule is invalid.".into(),
            Self::IntervalTooShort => format!(
                "Routine intervals must be at least {m} minutes. Use {m} minutes or more, or a daily, weekly, or cron schedule."
            ),
            Self::IntervalTooShortFixed => format!(
                "Routine intervals must be at least {m} minutes. Use {m} minutes or more, or a fixed time."
            ),
            Self::CronTooOften => format!("Custom schedules must run no more often than every {m} minutes."),
            Self::AnchorInvalid => "The routine interval anchor is invalid.".into(),
            Self::NoOccurrence => "The schedule has no occurrence within the next five years.".into(),
            Self::OncePassed => "The time of this one-time routine is in the past. Choose a later date or time.".into(),
            Self::TimezoneInvalid => "The routine timezone is invalid.".into(),
            Self::CronFields => "Custom schedules must use five cron fields.".into(),
            Self::CronValueInvalid(field) => format!("The cron {field} value is invalid."),
            Self::CronFieldEmpty(field) => format!("The cron {field} field is empty."),
            Self::Literal(text) => text.clone(),
        }
    }
}

impl std::fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}
impl std::error::Error for ScheduleError {}

type Result<T> = std::result::Result<T, ScheduleError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntervalUnit {
    Minutes,
    Hours,
    Days,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DaySelection {
    EveryDay,
    DaysOfWeek(Vec<i64>),
    DaysOfMonth(Vec<i64>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimeSelection {
    AtTime(String),
    Every { amount: i64, unit: IntervalUnit },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Schedule {
    Hourly { minute: i64 },
    Daily { time: String },
    Weekdays { time: String },
    Weekly { weekday: i64, time: String },
    Monthly { day: i64, time: String },
    Interval { amount: i64, unit: IntervalUnit, anchor_at: String },
    Advanced { months: Vec<i64>, days: DaySelection, time: TimeSelection },
    Custom { expression: String },
    Once { date: String, time: String },
}

// ---------------------------------------------------------------------------------------------------------------
// Reading a schedule from JSON: `isRoutineSchedule`.

fn int_in(value: Option<&Value>, min: i64, max: i64) -> Option<i64> {
    let n = value?.as_f64()?;
    if !n.is_finite() || n.fract() != 0.0 || n < min as f64 || n > max as f64 {
        return None;
    }
    Some(n as i64)
}

/// `/^([01]\d|2[0-3]):[0-5]\d$/` on an ASCII string.
pub fn is_routine_time(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && ((b[0] <= b'1') || (b[0] == b'2' && b[1] <= b'3'))
        && b[3] <= b'5'
}

/// `isRoutineDate`: `YYYY-MM-DD` that is a real calendar day.
pub fn is_routine_date(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let digits = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(digits(0..4) && digits(5..7) && digits(8..10)) {
        return false;
    }
    let num = |r: std::ops::Range<usize>| value[r].parse::<i64>().unwrap_or(0);
    let (y, m, d) = (num(0..4), num(5..7), num(8..10));
    // Date.UTC maps years 0..99 to 1900..1999, and the check compares the year back, so those years never match.
    if y < 100 {
        return false;
    }
    if !(1..=12).contains(&m) {
        return false;
    }
    let (ry, rm, rd) = civil_from_days(days_from_civil(y, m, d));
    ry == y && rm == m && rd == d
}

fn text_field<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)?.as_str()
}

fn time_field(map: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let t = text_field(map, key)?;
    is_routine_time(t).then(|| t.to_owned())
}

fn int_list(value: Option<&Value>, min: i64, max: i64, non_empty: bool) -> Option<Vec<i64>> {
    let items = value?.as_array()?;
    if non_empty && items.is_empty() {
        return None;
    }
    items.iter().map(|item| int_in(Some(item), min, max)).collect()
}

fn unit_of(value: Option<&Value>, allow_days: bool) -> Option<IntervalUnit> {
    match value?.as_str()? {
        "minutes" => Some(IntervalUnit::Minutes),
        "hours" => Some(IntervalUnit::Hours),
        "days" if allow_days => Some(IntervalUnit::Days),
        _ => None,
    }
}

impl Schedule {
    /// `isRoutineSchedule`: `None` when the value is not a valid schedule.
    pub fn from_value(value: &Value) -> Option<Schedule> {
        let map = value.as_object()?;
        let kind = map.get("kind")?.as_str()?;
        Some(match kind {
            "hourly" => Schedule::Hourly { minute: int_in(map.get("minute"), 0, 59)? },
            "daily" => Schedule::Daily { time: time_field(map, "time")? },
            "weekdays" => Schedule::Weekdays { time: time_field(map, "time")? },
            "weekly" => Schedule::Weekly { weekday: int_in(map.get("weekday"), 0, 6)?, time: time_field(map, "time")? },
            "monthly" => Schedule::Monthly { day: int_in(map.get("day"), 1, 31)?, time: time_field(map, "time")? },
            "interval" => {
                let anchor = text_field(map, "anchorAt")?;
                parse_js_date(anchor)?;
                Schedule::Interval {
                    amount: int_in(map.get("amount"), 1, 100_000)?,
                    unit: unit_of(map.get("unit"), true)?,
                    anchor_at: anchor.to_owned(),
                }
            }
            "advanced" => {
                let months = int_list(map.get("months"), 1, 12, true)?;
                let days = day_selection(map.get("days")?)?;
                let time = time_selection(map.get("time")?)?;
                Schedule::Advanced { months, days, time }
            }
            "custom" => {
                let expression = text_field(map, "expression")?;
                if expression.is_empty() || crate::js_len(expression) > CRON_LIMIT {
                    return None;
                }
                Schedule::Custom { expression: expression.to_owned() }
            }
            "once" => {
                let date = text_field(map, "date")?;
                if !is_routine_date(date) {
                    return None;
                }
                Schedule::Once { date: date.to_owned(), time: time_field(map, "time")? }
            }
            _ => return None,
        })
    }
}

fn day_selection(value: &Value) -> Option<DaySelection> {
    let map = value.as_object()?;
    match map.get("kind")?.as_str()? {
        "every-day" => Some(DaySelection::EveryDay),
        "days-of-week" => Some(DaySelection::DaysOfWeek(int_list(map.get("days"), 0, 6, true)?)),
        "days-of-month" => Some(DaySelection::DaysOfMonth(int_list(map.get("days"), 1, 31, true)?)),
        _ => None,
    }
}

fn time_selection(value: &Value) -> Option<TimeSelection> {
    let map = value.as_object()?;
    match map.get("kind")?.as_str()? {
        "at-time" => Some(TimeSelection::AtTime(time_field(map, "time")?)),
        "every" => Some(TimeSelection::Every {
            amount: int_in(map.get("amount"), 1, 100_000)?,
            unit: unit_of(map.get("unit"), false)?,
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------------------------
// JavaScript number and date quirks the TS code relies on.

/// `Number(text)` for the strings the cron parser sees (no surrounding white space after the field split).
pub fn js_number(text: &str) -> f64 {
    let t = text.trim_matches(is_js_space);
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(rest) = t.strip_prefix(prefix) {
            // Only the digits of the radix: `Number("0x+1")` is NaN, while `from_str_radix` takes a sign.
            if rest.is_empty() || !rest.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            // Past 128 bits the value is summed in f64 (JS rounds the exact value once; this can differ in the last
            // bit for such long literals).
            return u128::from_str_radix(rest, radix).map_or_else(
                |_| rest.chars().fold(0.0, |sum, c| sum * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0))),
                |v| v as f64,
            );
        }
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if !t.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E')) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS `\s` and the characters `trim` removes: WhiteSpace and LineTerminator. Not U+0085, which Rust's
/// `char::is_whitespace` counts.
pub(crate) fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\u{b}'
            | '\u{c}'
            | '\r'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

fn is_integer(value: f64) -> bool {
    value.is_finite() && value.fract() == 0.0
}

/// `Date.parse(text)` (V8): the ISO form, then the legacy forms (`Tue, 08 Dec 2026 10:00:00 GMT`, `12/08/2026`, ...);
/// a text that names no zone is local time of this computer, like in the app's main process. `None` is NaN.
pub fn parse_js_date(text: &str) -> Option<i64> {
    crate::jsdate::parse_local(text)
}

/// `Date.prototype.toISOString` (years outside 0..=9999 as a sign and six digits: `+010000-01-01T...`).
pub fn to_iso(ms: i64) -> String {
    let days = ms.div_euclid(DAY_MS);
    let rest = ms.rem_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    let year = if (0..=9999).contains(&y) { format!("{y:04}") } else { format!("{}{:06}", if y < 0 { '-' } else { '+' }, y.abs()) };
    format!(
        "{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1000 % 60,
        rest % 1000
    )
}

// ---------------------------------------------------------------------------------------------------------------
// Calendar helpers (proleptic Gregorian, like `Date.UTC`).

pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn weekday_of_days(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// `Date.UTC(year, month - 1, day, hour, minute)`; the TS code passes only valid values, except two-digit years.
fn utc_ms(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    let year = if (0..100).contains(&year) { 1900 + year } else { year };
    days_from_civil(year, month, day) * DAY_MS + hour * 3_600_000 + minute * 60_000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parts {
    year: i64,
    month: i64,
    day: i64,
    weekday: i64,
    hour: i64,
    minute: i64,
}

/// `validateTimezone`: the zone `new Intl.DateTimeFormat("en-US", { timeZone })` accepts.
pub(crate) fn parse_timezone(timezone: &str) -> Result<Zone> {
    Zone::resolve(timezone).ok_or(ScheduleError::TimezoneInvalid)
}

pub fn validate_timezone(timezone: &str) -> Result<()> {
    parse_timezone(timezone).map(|_| ())
}

/// `formatToParts` of an `Intl.DateTimeFormat` in the zone; an instant outside the `Date` range throws there.
fn zoned_parts(ms: i64, tz: &Zone) -> Result<Parts> {
    if ms.abs() > MAX_DATE_MS {
        return Err(ScheduleError::Literal("Invalid time value".into()));
    }
    let local = tz.local_ms(ms);
    let days = local.div_euclid(DAY_MS);
    let rest = local.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    Ok(Parts { year, month, day, weekday: weekday_of_days(days), hour: rest / 3_600_000, minute: rest / 60_000 % 60 })
}

/// Every instant whose local time in `tz` has these parts, ascending (0 when skipped, 2 when repeated).
fn zoned_candidates(parts: &Parts, tz: &Zone) -> Result<Vec<i64>> {
    let approximate = utc_ms(parts.year, parts.month, parts.day, parts.hour, parts.minute);
    let mut offsets: Vec<i64> = Vec::new();
    for hours in [-18, 0, 18] {
        let instant = approximate + hours * 3_600_000;
        let local = zoned_parts(instant, tz)?;
        let offset = utc_ms(local.year, local.month, local.day, local.hour, local.minute) - instant;
        if !offsets.contains(&offset) {
            offsets.push(offset);
        }
    }
    let mut result = Vec::new();
    for offset in offsets {
        let candidate = approximate - offset;
        let value = zoned_parts(candidate, tz)?;
        if value.year == parts.year
            && value.month == parts.month
            && value.day == parts.day
            && value.hour == parts.hour
            && value.minute == parts.minute
        {
            result.push(candidate);
        }
    }
    result.sort_unstable();
    Ok(result)
}

// ---------------------------------------------------------------------------------------------------------------
// Cron.

#[derive(Debug, Clone)]
struct CronField {
    values: Vec<i64>,
    wildcard: bool,
}

#[derive(Debug, Clone)]
struct CronSpec {
    minute: CronField,
    hour: CronField,
    day: CronField,
    month: CronField,
    weekday: CronField,
    exact_times: Option<BTreeSet<(i64, i64)>>,
}

fn field(values: &[i64]) -> CronField {
    let set: BTreeSet<i64> = values.iter().copied().collect();
    CronField { values: set.into_iter().collect(), wildcard: false }
}

fn wildcard_field(min: i64, max: i64) -> CronField {
    CronField { values: stepped(min, max, 1), wildcard: true }
}

fn stepped(min: i64, max: i64, step: i64) -> Vec<i64> {
    let mut out = Vec::new();
    let mut v = min;
    while v <= max {
        out.push(v);
        v += step;
    }
    out
}

fn cron_spec(minute: CronField, hour: CronField, day: CronField, month: CronField, weekday: CronField) -> CronSpec {
    CronSpec { minute, hour, day, month, weekday, exact_times: None }
}

/// `/\s+/` split of the trimmed expression.
fn cron_words(expression: &str) -> Vec<&str> {
    let trimmed = expression.trim_matches(is_js_space);
    if trimmed.is_empty() {
        return vec![""];
    }
    trimmed.split(is_js_space).filter(|part| !part.is_empty()).collect()
}

fn parse_cron(expression: &str) -> Result<CronSpec> {
    let v = cron_words(expression);
    if v.len() != 5 {
        return Err(ScheduleError::CronFields);
    }
    Ok(cron_spec(
        parse_cron_field(v[0], 0, 59, "minute", false)?,
        parse_cron_field(v[1], 0, 23, "hour", false)?,
        parse_cron_field(v[2], 1, 31, "day", false)?,
        parse_cron_field(v[3], 1, 12, "month", false)?,
        parse_cron_field(v[4], 0, 6, "weekday", true)?,
    ))
}

fn parse_cron_field(source: &str, minimum: i64, maximum: i64, label: &str, sunday_alias: bool) -> Result<CronField> {
    let value_invalid = || ScheduleError::CronValueInvalid(label.to_owned());
    let wildcard = source == "*";
    let mut result = BTreeSet::new();
    for segment in source.split(',') {
        let mut parts = segment.split('/');
        let range_source = parts.next().unwrap_or("");
        let step = parts.next().map_or(1.0, js_number);
        if !is_integer(step) || step < 1.0 {
            return Err(ScheduleError::Literal(format!("The cron {label} step is invalid.")));
        }
        let (start, end) = if range_source == "*" {
            (minimum as f64, maximum as f64)
        } else if range_source.contains('-') {
            let nums: Vec<f64> = range_source.split('-').map(js_number).collect();
            if nums.len() > 2 {
                return Err(ScheduleError::Literal(format!("The cron {label} range is invalid.")));
            }
            (nums[0], nums[1])
        } else {
            let n = js_number(range_source);
            (n, n)
        };
        let allowed_max = if sunday_alias { 7 } else { maximum } as f64;
        if !is_integer(start) || !is_integer(end) || start < minimum as f64 || end > allowed_max || end < start {
            return Err(value_invalid());
        }
        let (start, end, step) = (start as i64, end as i64, step.min(1e15) as i64);
        let mut value = start;
        while value <= end {
            result.insert(if sunday_alias && value == 7 { 0 } else { value });
            value += step;
        }
    }
    if result.is_empty() {
        return Err(ScheduleError::CronFieldEmpty(label.to_owned()));
    }
    Ok(CronField { values: result.into_iter().collect(), wildcard })
}

fn validate_cron_save_syntax(expression: &str) -> Result<()> {
    let v = cron_words(expression);
    if v.len() != 5 {
        return Err(ScheduleError::CronFields);
    }
    for (source, label) in v.iter().zip(["minute", "hour", "day", "month", "weekday"]) {
        for segment in source.split(',') {
            let mut parts = segment.split('/');
            let range_source = parts.next().unwrap_or("");
            let step_source = parts.next();
            let extra = parts.next().is_some();
            let bounds: Vec<&str> = if range_source == "*" { vec![] } else { range_source.split('-').collect() };
            let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            if extra || !bounds.iter().all(|s| decimal(s)) || !step_source.is_none_or(decimal) {
                return Err(ScheduleError::CronValueInvalid(label.to_owned()));
            }
        }
    }
    Ok(())
}

fn parse_time(value: &str) -> (i64, i64) {
    let mut it = value.split(':').map(|p| p.parse::<i64>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

fn interval_ms(amount: i64, unit: IntervalUnit) -> i64 {
    amount
        * match unit {
            IntervalUnit::Minutes => 60_000,
            IntervalUnit::Hours => 3_600_000,
            IntervalUnit::Days => DAY_MS,
        }
}

fn schedule_cron_spec(schedule: &Schedule) -> Result<CronSpec> {
    let all_months = || wildcard_field(1, 12);
    let any_day = || wildcard_field(1, 31);
    let any_weekday = || wildcard_field(0, 6);
    Ok(match schedule {
        Schedule::Hourly { minute } => cron_spec(field(&[*minute]), wildcard_field(0, 23), any_day(), all_months(), any_weekday()),
        Schedule::Daily { time } => {
            let (h, m) = parse_time(time);
            cron_spec(field(&[m]), field(&[h]), any_day(), all_months(), any_weekday())
        }
        Schedule::Weekdays { time } => {
            let (h, m) = parse_time(time);
            cron_spec(field(&[m]), field(&[h]), any_day(), all_months(), field(&[1, 2, 3, 4, 5]))
        }
        Schedule::Weekly { weekday, time } => {
            let (h, m) = parse_time(time);
            cron_spec(field(&[m]), field(&[h]), any_day(), all_months(), field(&[*weekday]))
        }
        Schedule::Monthly { day, time } => {
            let (h, m) = parse_time(time);
            cron_spec(field(&[m]), field(&[h]), field(&[*day]), all_months(), any_weekday())
        }
        Schedule::Advanced { months, days, time } => {
            let day = match days {
                DaySelection::DaysOfMonth(d) => field(d),
                _ => any_day(),
            };
            let weekday = match days {
                DaySelection::DaysOfWeek(d) => field(d),
                _ => any_weekday(),
            };
            match time {
                TimeSelection::Every { amount, unit } => {
                    let minutes = if *unit == IntervalUnit::Minutes { stepped(0, 59, *amount) } else { vec![0] };
                    let hours = if *unit == IntervalUnit::Hours { stepped(0, 23, *amount) } else { stepped(0, 23, 1) };
                    cron_spec(field(&minutes), field(&hours), day, field(months), weekday)
                }
                TimeSelection::AtTime(t) => {
                    let (h, m) = parse_time(t);
                    let mut spec = cron_spec(field(&[m]), field(&[h]), day, field(months), weekday);
                    spec.exact_times = Some(BTreeSet::from([(h, m)]));
                    spec
                }
            }
        }
        Schedule::Custom { expression } => parse_cron(expression)?,
        Schedule::Interval { .. } | Schedule::Once { .. } => return Err(ScheduleError::Invalid),
    })
}

fn next_cron_occurrence(spec: &CronSpec, tz: &Zone, after: i64) -> Result<i64> {
    let start = zoned_parts(after, tz)?;
    let calendar = days_from_civil(start.year, start.month, start.day);
    let repeated_start = zoned_candidates(&start, tz)?.len() > 1;
    for offset in 0..=MAX_SEARCH_DAYS {
        let days = calendar + offset;
        // `new Date(calendar + offset * day)` past the range is an Invalid Date: its month is NaN and matches nothing.
        if (days * DAY_MS).abs() > MAX_DATE_MS {
            continue;
        }
        let (year, month, day) = civil_from_days(days);
        let weekday = weekday_of_days(days);
        if !spec.month.values.contains(&month) {
            continue;
        }
        let day_matches = spec.day.values.contains(&day);
        let weekday_matches = spec.weekday.values.contains(&weekday);
        let calendar_matches = if spec.day.wildcard && spec.weekday.wildcard {
            true
        } else if spec.day.wildcard {
            weekday_matches
        } else if spec.weekday.wildcard {
            day_matches
        } else {
            day_matches || weekday_matches
        };
        if !calendar_matches {
            continue;
        }
        let mut repeated: Option<i64> = None;
        for &hour in &spec.hour.values {
            for &minute in &spec.minute.values {
                if spec.exact_times.as_ref().is_some_and(|set| !set.contains(&(hour, minute))) {
                    continue;
                }
                if offset == 0 && (hour < start.hour || (hour == start.hour && minute < start.minute)) && !repeated_start {
                    continue;
                }
                let parts = Parts { year, month, day, weekday, hour, minute };
                for (index, candidate) in zoned_candidates(&parts, tz)?.into_iter().enumerate() {
                    if candidate <= after {
                        continue;
                    }
                    if index == 0 {
                        return Ok(match repeated {
                            Some(r) if r < candidate => r,
                            _ => candidate,
                        });
                    }
                    if repeated.is_none_or(|r| candidate < r) {
                        repeated = Some(candidate);
                    }
                }
            }
        }
        if let Some(r) = repeated {
            return Ok(r);
        }
    }
    Err(ScheduleError::NoOccurrence)
}

fn has_runs_too_close(spec: &CronSpec, tz: &Zone) -> Result<bool> {
    let reference = 1_767_225_600_000; // 2026-01-01T00:00:00.000Z
    let mut previous = next_cron_occurrence(spec, tz, reference)?;
    for _ in 0..200 {
        let next = match next_cron_occurrence(spec, tz, previous) {
            Err(ScheduleError::NoOccurrence) => return Ok(false),
            next => next?,
        };
        if next - previous < MINIMUM_INTERVAL_MS {
            return Ok(true);
        }
        previous = next;
    }
    Ok(false)
}

// ---------------------------------------------------------------------------------------------------------------
// Public API (same names as the TS exports).

/// `validateStoredRoutineSchedule`.
pub fn validate_stored_schedule(schedule: &Value, timezone: &str) -> Result<()> {
    let schedule = Schedule::from_value(schedule).ok_or(ScheduleError::Invalid)?;
    validate_stored(&schedule, timezone)
}

fn validate_stored(schedule: &Schedule, timezone: &str) -> Result<()> {
    let tz = parse_timezone(timezone)?;
    match schedule {
        Schedule::Interval { amount, unit, .. } => {
            if interval_ms(*amount, *unit) < MINIMUM_INTERVAL_MS {
                return Err(ScheduleError::IntervalTooShort);
            }
            Ok(())
        }
        Schedule::Advanced { time: TimeSelection::Every { amount, unit }, .. } => {
            if interval_ms(*amount, *unit) < MINIMUM_INTERVAL_MS {
                return Err(ScheduleError::IntervalTooShortFixed);
            }
            Ok(())
        }
        Schedule::Custom { expression } => {
            if has_runs_too_close(&parse_cron(expression)?, &tz)? {
                return Err(ScheduleError::CronTooOften);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `validateRoutineSchedule` (the check when a user saves a schedule).
pub fn validate_schedule(schedule: &Value, timezone: &str) -> Result<()> {
    let parsed = Schedule::from_value(schedule).ok_or(ScheduleError::Invalid)?;
    validate_stored(&parsed, timezone)?;
    if let Schedule::Custom { expression } = &parsed {
        validate_cron_save_syntax(expression)?;
    }
    if let Schedule::Advanced { time: TimeSelection::Every { .. }, .. } = &parsed {
        let tz = parse_timezone(timezone)?;
        if has_runs_too_close(&schedule_cron_spec(&parsed)?, &tz)? {
            return Err(ScheduleError::IntervalTooShortFixed);
        }
    }
    Ok(())
}

/// `nextRoutineOccurrence`: validates, then finds the first run after `after_ms`.
pub fn next_occurrence(schedule: &Value, timezone: &str, after_ms: i64) -> Result<i64> {
    let parsed = Schedule::from_value(schedule).ok_or(ScheduleError::Invalid)?;
    validate_stored(&parsed, timezone)?;
    next_valid_occurrence(&parsed, timezone, after_ms)
}

/// `nextValidRoutineOccurrence`: the same without validation (the caller validated the schedule).
pub fn next_valid_occurrence(schedule: &Schedule, timezone: &str, after_ms: i64) -> Result<i64> {
    match schedule {
        Schedule::Once { date, time } => {
            let due = once_instant(date, time, timezone)?;
            if after_ms < due { Ok(due) } else { Err(ScheduleError::OncePassed) }
        }
        Schedule::Interval { amount, unit, anchor_at } => {
            let duration = interval_ms(*amount, *unit);
            let anchor = parse_js_date(anchor_at).ok_or(ScheduleError::AnchorInvalid)?;
            if after_ms < anchor {
                return Ok(anchor);
            }
            let elapsed = after_ms - anchor;
            Ok(anchor + (elapsed.div_euclid(duration) + 1) * duration)
        }
        _ => next_cron_occurrence(&schedule_cron_spec(schedule)?, &parse_timezone(timezone)?, after_ms),
    }
}

/// `routineOnceInstant`: the instant of a one-time routine. A local time inside a spring-forward gap moves to the
/// first later minute that exists.
pub fn once_instant(date: &str, time: &str, timezone: &str) -> Result<i64> {
    let tz = parse_timezone(timezone)?;
    let mut it = date.split('-').map(|p| p.parse::<i64>().unwrap_or(0));
    let (year, month, day) = (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0));
    let (hour, minute) = parse_time(time);
    let start = utc_ms(year, month, day, hour, minute);
    for step in 0..=MAX_GAP_MINUTES {
        let local = start + step * 60_000;
        let days = local.div_euclid(DAY_MS);
        let rest = local.rem_euclid(DAY_MS);
        let (y, m, d) = civil_from_days(days);
        let parts = Parts { year: y, month: m, day: d, weekday: weekday_of_days(days), hour: rest / 3_600_000, minute: rest / 60_000 % 60 };
        if let Some(first) = zoned_candidates(&parts, &tz)?.first() {
            return Ok(*first);
        }
    }
    Err(ScheduleError::NoOccurrence)
}

/// `normalizeRoutineSchedule`: an interval with an unreadable anchor gets `now` as its anchor.
pub fn normalize_schedule(schedule: &Value, now_ms: i64) -> Value {
    let mut copy = schedule.clone();
    if copy.get("kind").and_then(Value::as_str) == Some("interval") {
        let anchor_ok = copy.get("anchorAt").and_then(Value::as_str).and_then(parse_js_date).is_some();
        if !anchor_ok {
            copy["anchorAt"] = Value::String(to_iso(now_ms));
        }
    }
    copy
}

/// `collapseMissedOccurrences`: skips every run that is already past; returns the last missed one and the next future one.
pub fn collapse_missed(schedule: &Value, timezone: &str, from_ms: i64, now_ms: i64) -> Result<(i64, i64)> {
    let mut scheduled_for = from_ms;
    let parsed = Schedule::from_value(schedule).ok_or(ScheduleError::Invalid)?;
    validate_stored(&parsed, timezone)?;
    let mut next_run_at = next_valid_occurrence(&parsed, timezone, scheduled_for)?;
    while next_run_at <= now_ms {
        scheduled_for = next_run_at;
        next_run_at = next_valid_occurrence(&parsed, timezone, scheduled_for)?;
    }
    Ok((scheduled_for, next_run_at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn js_number_reads_radix_literals_like_number() {
        // Number(...) in JS.
        assert_eq!(js_number(" 0x1F "), 31.0);
        assert_eq!(js_number("0b101"), 5.0);
        assert_eq!(js_number("0o17"), 15.0);
        for nan in ["0x", "0x+1", "0x-1", "0b2", "0o8", "0x1_0", "0xg"] {
            assert!(js_number(nan).is_nan(), "{nan}");
        }
        // 2^132: past u128, still the exact power of two.
        assert_eq!(js_number(&format!("0x1{}", "0".repeat(33))), 2f64.powi(132));
    }

    #[test]
    fn calendar_round_trip() {
        for days in [-800_000, -1, 0, 1, 11_016, 20_000, 2_932_896] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(to_iso(1_767_225_600_000), "2026-01-01T00:00:00.000Z");
        assert_eq!(parse_js_date("2026-01-01T00:00:00.000Z"), Some(1_767_225_600_000));
        // `Date.parse` rolls day 30 of February over to March 2.
        assert_eq!(parse_js_date("2026-02-30"), Some(1_772_409_600_000));
        assert_eq!(to_iso(253_402_300_800_000), "+010000-01-01T00:00:00.000Z");
        assert_eq!(to_iso(-62_198_755_200_000), "-000001-01-01T00:00:00.000Z");
        assert_eq!(to_iso(8_640_000_000_000_000), "+275760-09-13T00:00:00.000Z");
    }

    #[test]
    fn a_leap_day_schedule_is_accepted() {
        let schedule = json!({"kind":"custom","expression":"0 9 29 2 *"});
        assert_eq!(validate_schedule(&schedule, "UTC"), Ok(()));
        let after = parse_js_date("2026-12-09T00:00:00Z").unwrap();
        assert_eq!(to_iso(next_occurrence(&schedule, "UTC", after).unwrap()), "2028-02-29T09:00:00.000Z");
    }

    #[test]
    fn daily_skips_missing_local_time_on_spring_forward() {
        // America/New_York, 2026-03-08: 02:30 does not exist.
        let schedule = json!({"kind":"daily","time":"02:30"});
        let after = parse_js_date("2026-03-07T12:00:00Z").unwrap();
        let next = next_occurrence(&schedule, "America/New_York", after).unwrap();
        assert_eq!(to_iso(next), "2026-03-09T06:30:00.000Z");
    }

    #[test]
    fn repeated_hour_runs_twice_like_the_ts_code() {
        // 2026-11-01 01:30 happens twice in New York (05:30Z and 06:30Z).
        let schedule = json!({"kind":"daily","time":"01:30"});
        let after = parse_js_date("2026-10-31T12:00:00Z").unwrap();
        let first = next_occurrence(&schedule, "America/New_York", after).unwrap();
        assert_eq!(to_iso(first), "2026-11-01T05:30:00.000Z");
        // The TS search also returns the second pass of the repeated hour (06:30Z); kept for parity.
        let second = next_occurrence(&schedule, "America/New_York", first).unwrap();
        assert_eq!(to_iso(second), "2026-11-01T06:30:00.000Z");
        let third = next_occurrence(&schedule, "America/New_York", second).unwrap();
        assert_eq!(to_iso(third), "2026-11-02T06:30:00.000Z");
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(validate_schedule(&json!({"kind":"custom","expression":"* * * *"}), "UTC"), Err(ScheduleError::CronFields));
        assert_eq!(validate_schedule(&json!({"kind":"custom","expression":"* * * * *"}), "UTC"), Err(ScheduleError::CronTooOften));
        assert_eq!(validate_schedule(&json!({"kind":"daily","time":"25:00"}), "UTC"), Err(ScheduleError::Invalid));
        assert_eq!(validate_schedule(&json!({"kind":"daily","time":"09:00"}), "Mars/Base"), Err(ScheduleError::TimezoneInvalid));
        assert!(validate_schedule(&json!({"kind":"custom","expression":"*/5 * * * 1-5"}), "UTC").is_ok());
    }
}
