//! QA (QA-WT): routine schedules (`schedule.rs`) against the TypeScript original
//! (`packages/team-client/src/routine-schedule.ts` + `isRoutineSchedule`), which runs on V8 with ICU's tz data.
//!
//! Expected values come from the TypeScript code run under node 24.24 (V8 13.6, ICU 78.3, tzdata 2026e); see
//! `src/main/rust-bridge/qa-workflows-schedule.test.ts`, which runs both sides on the same inputs through the real
//! `workflows-probe`. `qa/tz-offsets.json` is recorded by `qa/record-tz-offsets.cjs`.
//! QA bugs #1-#3 were fixed during the QA run (the schedule now uses `zone.rs`, jiff on the system time zone database);
//! the tests stay as regression tests. See 69bec9a41:docs/rust-migration/status/qa-workflows-team-services.md.
use codebot_workflows::schedule::{
    collapse_missed, next_occurrence, once_instant, parse_js_date, to_iso, validate_schedule, validate_stored_schedule,
};
use codebot_workflows::zone::Zone;
use serde_json::{Value, json};

fn ms(text: &str) -> i64 {
    parse_js_date(text).expect("test instant")
}

fn next(schedule: &Value, zone: &str, after: &str) -> Result<String, String> {
    next_occurrence(schedule, zone, ms(after)).map(to_iso).map_err(|e| e.message())
}

/// Every UTC offset change between 2025 and 2031 that V8/ICU (tzdata 2026e) reports, replayed through the zone rules
/// of the schedule (`zone.rs`), plus a weekly sample of V8's offset (rebuilt from the recorded changes) so changes only
/// the Rust side has show up too. QA bug #1 was this check on chrono-tz 0.10.4 (tzdata 2025b): Africa/Casablanca and
/// Africa/El_Aaiun (+00 all year from 2026-09-20), America/Vancouver, Edmonton, Inuvik and Winnipeg (no fall-back on
/// 2026-11-01), Europe/Chisinau (V8 changes at 01:00 UTC, chrono-tz at 00:00 UTC).
///
/// The schedule reads the system database (macOS here: tzdata 2026f) or jiff-tzdb 1.0.0 (2026f, Windows); the table and
/// the app's Electron 45.3 have 2026e. `NEWER_THAN_THE_TABLE` lists the zones 2026f changed (QA finding #11): they are
/// pinned by `havana_daily_routine_follows_current_tz_data` instead. On Linux the result follows the distribution's tzdata.
#[test]
fn schedule_zone_offsets_match_v8_2025_to_2031() {
    const NEWER_THAN_THE_TABLE: &[&str] = &["America/Havana"];
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/qa/tz-offsets.json")).unwrap();
    let table: Value = serde_json::from_str(&text).unwrap();
    let (start, end) = (ms("2025-01-01T00:00:00Z"), ms("2031-01-01T00:00:00Z"));
    let mut wrong = Vec::new();
    for (zone, entry) in table["zones"].as_object().unwrap() {
        if NEWER_THAN_THE_TABLE.contains(&zone.as_str()) {
            continue;
        }
        let Some(tz) = Zone::resolve(zone) else {
            wrong.push(format!("{zone}: unknown to the schedule"));
            continue;
        };
        let offset_minutes = |at: i64| i64::from(tz.offset_seconds(at)) / 60;
        let changes: Vec<(i64, i64, i64)> = entry["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c[0].as_i64().unwrap(), c[1].as_i64().unwrap(), c[2].as_i64().unwrap()))
            .collect();
        let v8_offset = |at: i64| {
            changes.iter().take_while(|(when, _, _)| *when <= at).last().map_or(entry["start"].as_i64().unwrap(), |c| c.2)
        };
        let mut probes: Vec<i64> = (0..).map(|week| start + week * 7 * 86_400_000).take_while(|t| *t < end).collect();
        for (when, _, _) in &changes {
            probes.extend([when - 60_000, *when]);
        }
        probes.sort_unstable();
        let mismatches: Vec<String> = probes
            .iter()
            .filter(|at| offset_minutes(**at) != v8_offset(**at))
            .map(|at| format!("{} v8 {} rust {}", to_iso(*at), v8_offset(*at), offset_minutes(*at)))
            .collect();
        if let Some(first) = mismatches.first() {
            wrong.push(format!("{zone}: {} instants differ, first {first}", mismatches.len()));
        }
    }
    assert!(wrong.is_empty(), "{} zones differ:\n{}", wrong.len(), wrong.join("\n"));
}

/// QA finding #11: tzdata 2026f keeps Cuba on daylight time (-04) from 2026-03-08 to 2027-11-07; Electron 45.3 (ICU
/// 78.2, tzdata 2026e) and Node 24.24 fall back to -05 on 2026-11-01 and ran a daily 09:00 routine in Havana at 14:00Z,
/// one hour late. The schedule now uses the newest data on every platform (the system copy, or the copy bundled with
/// the app when the system copy is older), so 09:00 in Havana is 13:00Z.
#[test]
fn havana_daily_routine_follows_current_tz_data() {
    let daily = json!({"kind": "daily", "time": "09:00"});
    assert_eq!(next(&daily, "America/Havana", "2026-12-09T10:07:00.000Z"), Ok("2026-12-09T13:00:00.000Z".into()));
    assert_eq!(next(&daily, "America/Havana", "2027-12-09T10:07:00.000Z"), Ok("2027-12-09T14:00:00.000Z".into()));
}

/// QA bug #1 as the user saw it (2026-12-09): a daily 09:00 routine in Casablanca. TS: 09:00Z (Morocco is +00 since
/// 2026-09-20 in tzdata 2026e); Rust on chrono-tz gave 08:00Z, one hour early. Vancouver (stays on -07 in tzdata
/// 2026e): TS 16:00Z, chrono-tz 17:00Z.
#[test]
fn casablanca_daily_routine_runs_at_the_local_time_of_current_tz_data() {
    let daily = json!({"kind": "daily", "time": "09:00"});
    assert_eq!(next(&daily, "America/Vancouver", "2026-12-09T00:00:00.000Z"), Ok("2026-12-09T16:00:00.000Z".into()));
    assert_eq!(next(&daily, "Africa/Casablanca", "2026-12-09T00:00:00.000Z"), Ok("2026-12-09T09:00:00.000Z".into()));
    assert_eq!(next(&daily, "Africa/Casablanca", "2026-09-25T00:00:00.000Z"), Ok("2026-09-25T09:00:00.000Z".into()));
    assert_eq!(
        once_instant("2027-01-15", "09:00", "Africa/Casablanca").map(to_iso),
        Ok("2027-01-15T09:00:00.000Z".into())
    );
}

/// Before 2026-09-20 both tz data versions agree (Ramadan 2026 ran at +00 from Feb 15 to Mar 22).
#[test]
fn casablanca_before_the_2026_change_matches() {
    let daily = json!({"kind": "daily", "time": "09:00"});
    assert_eq!(next(&daily, "Africa/Casablanca", "2026-02-10T00:00:00.000Z"), Ok("2026-02-10T08:00:00.000Z".into()));
    assert_eq!(next(&daily, "Africa/Casablanca", "2026-03-01T00:00:00.000Z"), Ok("2026-03-01T09:00:00.000Z".into()));
    assert_eq!(next(&daily, "Africa/Casablanca", "2026-06-01T00:00:00.000Z"), Ok("2026-06-01T08:00:00.000Z".into()));
}

/// `new Intl.DateTimeFormat("en-US", { timeZone })` (the TS `validateTimezone`) accepts any letter case, UTC offsets
/// (V8 >= 12) and the `SystemV/` names ICU still knows. QA bug #2: the chrono-tz `parse_timezone` refused all of them
/// with "The routine timezone is invalid."
#[test]
fn time_zone_names_that_v8_accepts() {
    let daily = json!({"kind": "daily", "time": "09:00"});
    let after = "2026-12-09T10:07:00.000Z";
    let cases = [
        ("america/new_york", "2026-12-09T14:00:00.000Z"),
        ("AMERICA/NEW_YORK", "2026-12-09T14:00:00.000Z"),
        ("utc", "2026-12-10T09:00:00.000Z"),
        ("+01:00", "2026-12-10T08:00:00.000Z"),
        ("+0100", "2026-12-10T08:00:00.000Z"),
        ("+01", "2026-12-10T08:00:00.000Z"),
        ("-05:30", "2026-12-09T14:30:00.000Z"),
        ("-00:00", "2026-12-10T09:00:00.000Z"),
        ("SystemV/EST5", "2026-12-09T14:00:00.000Z"),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(zone, want)| {
            let got = next(&daily, zone, after);
            (got != Ok((*want).to_owned())).then(|| format!("{zone}: ts {want}, rust {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Names both sides refuse, with the same text.
#[test]
fn time_zone_names_both_refuse() {
    let daily = json!({"kind": "daily", "time": "09:00"});
    for zone in ["", "Factory", "Local", "+24:00", "Mars/Base", "America/", " UTC"] {
        assert_eq!(
            next(&daily, zone, "2026-12-09T10:07:00.000Z"),
            Err("The routine timezone is invalid.".into()),
            "{zone:?}"
        );
    }
}

/// `isRoutineSchedule` reads `anchorAt` with `Date.parse`, which (V8) accepts day 30 of February (it rolls over),
/// RFC 2822 dates, `MM/DD/YYYY`, expanded years, and refuses leading white space. QA bug #3: `parse_js_date` read only
/// ISO shapes, checked the calendar day and trimmed, so the schedule was valid in one and "invalid" in the other.
#[test]
fn interval_anchors_read_like_date_parse() {
    let after = "2026-12-09T10:07:00.000Z";
    let interval = |anchor: &str| json!({"kind": "interval", "amount": 5, "unit": "minutes", "anchorAt": anchor});
    let cases = [
        ("2026-02-30T00:00:00Z", Ok("2026-12-09T10:10:00.000Z".to_owned())),
        ("2026-02-30", Ok("2026-12-09T10:10:00.000Z".to_owned())),
        ("Tue, 08 Dec 2026 10:00:00 GMT", Ok("2026-12-09T10:10:00.000Z".to_owned())),
        ("+002026-12-08T10:00:00Z", Ok("2026-12-09T10:10:00.000Z".to_owned())),
        ("12/08/2026", Ok("2026-12-09T10:10:00.000Z".to_owned())),
        (" 2026-12-08T10:00:00Z", Err("The routine schedule is invalid.".to_owned())),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(anchor, want)| {
            let got = next(&interval(anchor), "UTC", after);
            (&got != want).then(|| format!("{anchor:?}: ts {want:?}, rust {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Daylight saving cases that match the TS code (values from the TS run).
#[test]
fn dst_edges_match_the_ts_values() {
    let cases: &[(Value, &str, &str, &str)] = &[
        // Lord Howe moves 30 minutes: 02:00..02:30 does not exist on 2026-10-04, 01:30..02:00 repeats on 2026-04-05.
        (json!({"kind":"daily","time":"02:15"}), "Australia/Lord_Howe", "2026-10-03T12:00:00.000Z", "2026-10-04T15:15:00.000Z"),
        (json!({"kind":"daily","time":"01:45"}), "Australia/Lord_Howe", "2026-04-04T12:00:00.000Z", "2026-04-04T14:45:00.000Z"),
        (json!({"kind":"daily","time":"01:45"}), "Australia/Lord_Howe", "2026-04-04T14:45:00.000Z", "2026-04-04T15:15:00.000Z"),
        // Chatham +12:45 -> +13:45 at 02:45 local on 2026-09-27: that 02:45 does not exist, the next is on the 28th.
        (json!({"kind":"daily","time":"02:45"}), "Pacific/Chatham", "2026-09-26T00:00:00.000Z", "2026-09-27T13:00:00.000Z"),
        // Santiago changes at 24:00: 2026-09-06 00:00 does not exist.
        (json!({"kind":"daily","time":"00:00"}), "America/Santiago", "2026-09-05T12:00:00.000Z", "2026-09-07T03:00:00.000Z"),
        // New York repeated hour runs twice, like the TS search.
        (json!({"kind":"hourly","minute":30}), "America/New_York", "2026-11-01T05:00:00.000Z", "2026-11-01T05:30:00.000Z"),
        (json!({"kind":"hourly","minute":30}), "America/New_York", "2026-11-01T05:30:00.000Z", "2026-11-01T06:30:00.000Z"),
    ];
    for (schedule, zone, after, want) in cases {
        assert_eq!(next(schedule, zone, after), Ok((*want).to_owned()), "{schedule} {zone} after {after}");
    }
    assert_eq!(once_instant("2026-03-08", "02:30", "America/New_York").map(to_iso), Ok("2026-03-08T07:00:00.000Z".into()));
    assert_eq!(once_instant("2026-11-01", "01:30", "America/New_York").map(to_iso), Ok("2026-11-01T05:30:00.000Z".into()));
    let (missed, upcoming) =
        collapse_missed(&json!({"kind":"daily","time":"02:30"}), "America/New_York", ms("2026-03-01T00:00:00Z"), ms("2026-03-20T00:00:00Z"))
            .unwrap();
    assert_eq!((to_iso(missed), to_iso(upcoming)), ("2026-03-19T06:30:00.000Z".into(), "2026-03-20T06:30:00.000Z".into()));
}

/// Cron syntax: the texts of the TS parser (same in both).
#[test]
fn cron_error_texts_match() {
    let check = |expression: &str| validate_schedule(&json!({"kind":"custom","expression": expression}), "UTC").map_err(|e| e.message());
    let stored = |expression: &str| {
        validate_stored_schedule(&json!({"kind":"custom","expression": expression}), "UTC").map_err(|e| e.message())
    };
    assert_eq!(check("*/0 * * * *"), Err("The cron minute step is invalid.".into()));
    assert_eq!(check("1-2-3 * * * *"), Err("The cron minute range is invalid.".into()));
    assert_eq!(check("0 0 * * 8"), Err("The cron weekday value is invalid.".into()));
    assert_eq!(check("0 0 30 2 *"), Err("The schedule has no occurrence within the next five years.".into()));
    assert_eq!(check("0 0 * * *\u{85}"), Err("The cron weekday value is invalid.".into()));
    assert_eq!(check("0\u{a0}0 * * *"), Ok(()));
    assert_eq!(check("0x1F * * * *"), Err("The cron minute value is invalid.".into()));
    assert_eq!(stored("0x1F 0 * * *"), Ok(()));
    assert_eq!(check("0 0 * * 0-7"), Ok(()));
    assert_eq!(check(""), Err("The routine schedule is invalid.".into()));
    assert_eq!(check("   "), Err("Custom schedules must use five cron fields.".into()));
}
