//! `routineFeedIcs` (src/main/routine-feed-ics.ts): a routine calendar as an iCalendar document.
use crate::js;
use serde_json::Value;

/// `EVENT_DURATION`.
const EVENT_DURATION: &str = "PT15M";
/// `REFRESH_INTERVAL`.
const REFRESH_INTERVAL: &str = "PT15M";
/// `MAX_LINE_OCTETS`.
const MAX_LINE_OCTETS: usize = 75;

/// `RoutineFeedText`.
pub struct FeedText<'a> {
    pub calendar_name: String,
    pub description: &'a dyn Fn(&str) -> String,
}

/// `icsUtc(date)`: `20260501T093000Z`.
pub fn ics_utc(ms: i64) -> String {
    let iso = js::iso(ms);
    let trimmed = iso.strip_suffix('Z').and_then(|rest| rest.get(..rest.len().saturating_sub(4))).unwrap_or(&iso);
    format!("{}Z", trimmed.replace(['-', ':'], ""))
}

/// `icsText(value)`.
pub fn ics_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | ';' | ',') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped.replace("\r\n", "\\n").replace(['\r', '\n'], "\\n")
}

/// `foldLine(line)`: lines of at most 75 octets, the next ones start with a space.
pub fn fold_line(line: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut octets = 0;
    for character in line.chars() {
        let size = character.len_utf8();
        let limit = if parts.is_empty() { MAX_LINE_OCTETS } else { MAX_LINE_OCTETS - 1 };
        if octets + size > limit {
            parts.push(std::mem::take(&mut current));
            octets = 0;
        }
        current.push(character);
        octets += size;
    }
    parts.push(current);
    parts.join("\r\n ")
}

/// `routineFeedIcs(calendar, text, now)`. `calendar` is a `RoutineCalendar` (`{ routines, runs }`).
pub fn routine_feed_ics(calendar: &Value, text: &FeedText<'_>, now_ms: i64) -> String {
    let routines = calendar["routines"].as_array().cloned().unwrap_or_default();
    let name_of = |id: &str| -> Option<String> {
        routines
            .iter()
            .rev()
            .find(|routine| routine["id"] == id)
            .map(|routine| routine["name"].as_str().unwrap_or_default().to_owned())
    };
    let stamp = ics_utc(now_ms);
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//CodeBot//Routines//EN".to_owned(),
        "CALSCALE:GREGORIAN".to_owned(),
        "METHOD:PUBLISH".to_owned(),
        format!("NAME:{}", ics_text(&text.calendar_name)),
        format!("X-WR-CALNAME:{}", ics_text(&text.calendar_name)),
        format!("REFRESH-INTERVAL;VALUE=DURATION:{REFRESH_INTERVAL}"),
        format!("X-PUBLISHED-TTL:{REFRESH_INTERVAL}"),
    ];
    let mut runs: Vec<(i64, &Value)> = calendar["runs"]
        .as_array()
        .map(|runs| {
            runs.iter()
                .map(|run| (codebot_db::schema::parse_iso_millis(run["at"].as_str().unwrap_or_default()).unwrap_or(0), run))
                .collect()
        })
        .unwrap_or_default();
    runs.sort_by_key(|(at, _)| *at);
    for (at, run) in runs {
        let routine_id = run["routineId"].as_str().unwrap_or_default();
        let Some(name) = name_of(routine_id) else { continue };
        let start = ics_utc(at);
        lines.extend([
            "BEGIN:VEVENT".to_owned(),
            format!("UID:{}", ics_text(&format!("{routine_id}-{start}@routines.codebot.invalid"))),
            format!("DTSTAMP:{stamp}"),
            format!("DTSTART:{start}"),
            format!("DURATION:{EVENT_DURATION}"),
            format!("SUMMARY:{}", ics_text(&name)),
            format!("DESCRIPTION:{}", ics_text(&(text.description)(routine_id))),
            "TRANSP:TRANSPARENT".to_owned(),
            "END:VEVENT".to_owned(),
        ]);
    }
    lines.push("END:VCALENDAR".to_owned());
    let folded: Vec<String> = lines.iter().map(|line| fold_line(line)).collect();
    format!("{}\r\n", folded.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn times_texts_and_long_lines_follow_the_typescript_rules() {
        assert_eq!(ics_utc(codebot_db::schema::parse_iso_millis("2026-05-01T09:30:05.123Z").unwrap()), "20260501T093005Z");
        assert_eq!(ics_text("a\\b;c,d\r\ne\rf\ng"), "a\\\\b\\;c\\,d\\ne\\nf\\ng");
        let long = "x".repeat(160);
        let folded = fold_line(&long);
        let parts: Vec<&str> = folded.split("\r\n ").collect();
        assert_eq!(parts.iter().map(|part| part.len()).collect::<Vec<_>>(), vec![75, 74, 11]);
        let wide = "é".repeat(40);
        assert_eq!(fold_line(&wide).split("\r\n ").next().map(str::len), Some(74));
    }

    #[test]
    fn a_calendar_lists_the_runs_of_known_routines_in_time_order() {
        let calendar = json!({
            "routines": [{ "id": "r1", "name": "Daily, report" }],
            "runs": [
                { "id": "b", "routineId": "r1", "at": "2026-05-02T09:00:00.000Z", "status": "scheduled" },
                { "id": "a", "routineId": "r1", "at": "2026-05-01T09:00:00.000Z", "status": "succeeded" },
                { "id": "c", "routineId": "gone", "at": "2026-05-01T08:00:00.000Z", "status": "scheduled" },
            ],
        });
        let describe = |id: &str| format!("Agent: Ann\nTime zone: UTC ({id})");
        let text = FeedText { calendar_name: "CodeBot routines".to_owned(), description: &describe };
        let now = codebot_db::schema::parse_iso_millis("2026-05-01T00:00:00.000Z").unwrap();
        let document = routine_feed_ics(&calendar, &text, now);
        let expected = [
            "BEGIN:VCALENDAR",
            "VERSION:2.0",
            "PRODID:-//CodeBot//Routines//EN",
            "CALSCALE:GREGORIAN",
            "METHOD:PUBLISH",
            "NAME:CodeBot routines",
            "X-WR-CALNAME:CodeBot routines",
            "REFRESH-INTERVAL;VALUE=DURATION:PT15M",
            "X-PUBLISHED-TTL:PT15M",
            "BEGIN:VEVENT",
            "UID:r1-20260501T090000Z@routines.codebot.invalid",
            "DTSTAMP:20260501T000000Z",
            "DTSTART:20260501T090000Z",
            "DURATION:PT15M",
            "SUMMARY:Daily\\, report",
            "DESCRIPTION:Agent: Ann\\nTime zone: UTC (r1)",
            "TRANSP:TRANSPARENT",
            "END:VEVENT",
            "BEGIN:VEVENT",
            "UID:r1-20260502T090000Z@routines.codebot.invalid",
            "DTSTAMP:20260501T000000Z",
            "DTSTART:20260502T090000Z",
            "DURATION:PT15M",
            "SUMMARY:Daily\\, report",
            "DESCRIPTION:Agent: Ann\\nTime zone: UTC (r1)",
            "TRANSP:TRANSPARENT",
            "END:VEVENT",
            "END:VCALENDAR",
        ];
        assert_eq!(document, format!("{}\r\n", expected.join("\r\n")));
    }
}
