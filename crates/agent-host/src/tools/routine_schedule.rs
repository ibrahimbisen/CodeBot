//! `routineScheduleProblem` of `routine-tools.ts`: what is wrong with the schedule that a routine tool got, in the
//! words of `routineScheduleZodSchema` (`routine-tool-schema.ts`).
use super::schema::{Z, int_range, one_of, text};
use codebot_runtime::js_text::{utf16_head, utf16_len};
use codebot_runtime::tools::zod::{Pattern, S, Seg};
use serde_json::{Value, json};

/// `INPUT_LIMITS.routineCron`.
const CRON: usize = 255;
const DETAIL: usize = 600;

const TIME: Pattern =
    Pattern { matches: codebot_workflows::schedule::is_routine_time, source: "/^([01]\\d|2[0-3]):[0-5]\\d$/" };
const DATE: Pattern = Pattern { matches: is_date_format, source: "/^\\d{4}-\\d{2}-\\d{2}$/" };

fn is_date_format(value: &str) -> bool {
    value.len() == 10
        && value.bytes().enumerate().all(|(index, byte)| if matches!(index, 4 | 7) { byte == b'-' } else { byte.is_ascii_digit() })
}

type Shape = Vec<(&'static str, Rule)>;

/// A discriminated union by `kind`.
struct Union {
    kinds: &'static [&'static str],
    shape_of: fn(&str) -> Option<Shape>,
}

enum Rule {
    Is(Z),
    Kind(Union),
}

const SCHEDULE: Union = Union {
    kinds: &["hourly", "daily", "weekdays", "weekly", "monthly", "interval", "advanced", "custom", "once"],
    shape_of: schedule_shape,
};
const DAYS: Union = Union { kinds: &["every-day", "days-of-week", "days-of-month"], shape_of: days_shape };
const TIMES: Union = Union { kinds: &["at-time", "every"], shape_of: time_shape };

fn time() -> Rule {
    Rule::Is(Z::S(S::pattern(TIME)))
}

fn whole(min: f64, max: f64) -> Rule {
    Rule::Is(int_range(min, max))
}

fn list(min: f64, max: f64) -> Rule {
    Rule::Is(Z::array(int_range(min, max), Some(1), None))
}

fn schedule_shape(kind: &str) -> Option<Shape> {
    Some(match kind {
        "hourly" => vec![("minute", whole(0.0, 59.0))],
        "daily" | "weekdays" => vec![("time", time())],
        "weekly" => vec![("weekday", whole(0.0, 6.0)), ("time", time())],
        "monthly" => vec![("day", whole(1.0, 31.0)), ("time", time())],
        "interval" => vec![
            ("amount", whole(1.0, 100_000.0)),
            ("unit", Rule::Is(one_of(&["minutes", "hours", "days"]))),
            ("anchorAt", Rule::Is(Z::S(S::string()))),
        ],
        "advanced" => vec![("months", list(1.0, 12.0)), ("days", Rule::Kind(DAYS)), ("time", Rule::Kind(TIMES))],
        "custom" => vec![("expression", Rule::Is(text(1, CRON)))],
        "once" => vec![("date", Rule::Is(Z::S(S::pattern(DATE)))), ("time", time())],
        _ => return None,
    })
}

fn days_shape(kind: &str) -> Option<Shape> {
    Some(match kind {
        "every-day" => Vec::new(),
        "days-of-week" => vec![("days", list(0.0, 6.0))],
        "days-of-month" => vec![("days", list(1.0, 31.0))],
        _ => return None,
    })
}

fn time_shape(kind: &str) -> Option<Shape> {
    Some(match kind {
        "at-time" => vec![("time", time())],
        "every" => vec![("amount", whole(1.0, 100_000.0)), ("unit", Rule::Is(one_of(&["minutes", "hours"])))],
        _ => return None,
    })
}

fn report(schema: &Z, value: Option<&Value>, path: &str, problems: &mut Vec<String>) {
    for issue in schema.safe_parse(value).err().into_iter().flatten() {
        let below: String = issue
            .path
            .iter()
            .map(|part| match part {
                Seg::Key(key) => format!(".{key}"),
                Seg::Idx(index) => format!(".{index}"),
            })
            .collect();
        problems.push(format!("{path}{below}: {}", issue.message));
    }
}

fn check(value: Option<&Value>, path: &str, union: &Union, problems: &mut Vec<String>) {
    let Some(object) = value.and_then(Value::as_object) else {
        return report(&Z::object(Vec::new()), value, path, problems);
    };
    let Some(shape) = object.get("kind").and_then(Value::as_str).and_then(union.shape_of) else {
        let kinds: Vec<String> = union.kinds.iter().map(|kind| format!("'{kind}'")).collect();
        return problems.push(format!("{path}.kind: Invalid discriminator value. Expected {}", kinds.join(" | ")));
    };
    for (key, rule) in &shape {
        let (member, path) = (object.get(*key), format!("{path}.{key}"));
        match rule {
            Rule::Is(schema) => report(schema, member, &path, problems),
            Rule::Kind(union) => check(member, &path, union, problems),
        }
    }
    let known = |key: &str| key == "kind" || shape.iter().any(|(name, _)| *name == key);
    let unknown: Vec<String> = object.keys().filter(|key| !known(key)).map(|key| json!(key).to_string()).collect();
    if !unknown.is_empty() {
        problems.push(format!("{path}: Unrecognized key{}: {}", if unknown.len() == 1 { "" } else { "s" }, unknown.join(", ")));
    }
}

/// What is wrong with a schedule that the store does not take (`None`: nothing that the schema can name).
pub(super) fn problem(value: Option<&Value>) -> Option<String> {
    let mut problems = Vec::new();
    check(value, "schedule", &SCHEDULE, &mut problems);
    if problems.is_empty() {
        match value.and_then(|value| value.get("kind")).and_then(Value::as_str) {
            Some("interval") => problems.push("schedule.anchorAt: Invalid date-time".into()),
            Some("once") => problems.push("schedule.date: Not a calendar date".into()),
            _ => return None,
        }
    }
    let detail = format!("{}.", problems.join("; "));
    Some(if utf16_len(&detail) > DETAIL { format!("{}...", utf16_head(&detail, DETAIL - 3)) } else { detail })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    #[test]
    fn a_step_that_does_not_fit_in_an_hour_or_a_day_is_refused() {
        let schedule = |amount: u32, unit: &str| {
            serde_json::json!({
                "kind": "advanced", "months": [1], "days": { "kind": "every-day" },
                "time": { "kind": "every", "amount": amount, "unit": unit },
            })
        };
        for (amount, unit, right) in [(59, "minutes", true), (90, "minutes", false), (23, "hours", true), (48, "hours", false)] {
            let answer = super::super::routines::tool_schedule(Some(&schedule(amount, unit)));
            assert_eq!(answer.is_ok(), right, "{amount} {unit}");
            if let Err(error) = answer {
                assert!(error.0.contains("interval kind"), "{}", error.0);
            }
        }
    }

    /// The TypeScript run: `crates/agent-host/tools/record-routine-schedule.ts`.
    #[test]
    fn a_wrong_schedule_is_told_as_in_typescript() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../../tests/fixtures/routine-schedule.json")).unwrap();
        for case in cases {
            let only_the_start = case["error"].as_str().is_some_and(|text| text.contains("invalid: schedule.anchorAt: "));
            match super::super::routines::tool_schedule(case.get("schedule")) {
                Ok(schedule) => {
                    assert_eq!(schedule, case["schedule"]);
                    assert!(case["error"].is_null() || only_the_start, "{schedule}");
                }
                Err(error) => assert_eq!(Value::String(error.0), case["error"], "{}", case["schedule"]),
            }
        }
    }
}
