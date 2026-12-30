use super::history::History;
use super::leak::{LeakWatch, SAMPLE_SECONDS};
use super::parts::{Part, PartUsage};
use super::{HOUR, MEASURE, Reading, bytes, computer_bytes};
use codebot_os::memory::Measure;
use std::fmt::Write;
use std::time::{Duration, UNIX_EPOCH};

const KNOWN_PROVIDERS: [&str; 14] = [
    "claude", "codex", "opencode", "grok", "antigravity", "cursor", "cline", "kimi", "devin", "copilot", "mistral",
    "hermes", "pi", "muse",
];

pub struct App {
    pub version: Option<String>,
    pub started_at: i64,
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes / (1_024 * 1_024))
}

fn column(bytes: Option<u64>) -> String {
    bytes.map_or_else(|| "-".to_string(), megabytes)
}

pub fn reported_provider<'a>(reading: &'a Reading, agent: &str) -> Option<&'a str> {
    let provider = reading.providers.get(agent).map(String::as_str);
    provider.map(|id| if KNOWN_PROVIDERS.contains(&id) { id } else { "custom" })
}

fn part_name(part: &Part, number: usize, reading: &Reading) -> String {
    match part {
        Part::App => "Main app and server".into(),
        Part::Windows => "Windows (web views)".into(),
        Part::Graphics => "Graphics".into(),
        Part::Browser => "Browser".into(),
        Part::Agent(agent) => {
            let provider = reported_provider(reading, agent);
            format!("Agent {number} ({})", provider.unwrap_or("no chat process"))
        }
        Part::SharedAgents => "Shared and unassigned agent processes".into(),
        Part::DevServers => "Dev servers without an agent".into(),
        Part::Servers => "Local servers".into(),
        Part::Other => "Other helper processes".into(),
    }
}

pub fn write(app: &App, reading: &Reading, history: Option<&History>, leaks: &LeakWatch) -> String {
    let mut parts: Vec<(&Part, &PartUsage)> = reading.usage.iter().collect();
    parts.sort_by_key(|(_, usage)| std::cmp::Reverse(usage.total.bytes));
    let total: u64 = parts.iter().map(|(_, usage)| usage.total.bytes).sum();
    let processes: u32 = parts.iter().map(|(_, usage)| usage.total.processes).sum();
    let at = |seconds: i64| UNIX_EPOCH + Duration::from_secs(seconds.max(0).unsigned_abs());
    let measure = match MEASURE {
        Measure::Footprint => "memory footprint, as in Activity Monitor",
        Measure::Resident => "resident memory; shared memory counts more than once",
    };
    let mut text = String::new();
    let mut line = |row: String| {
        let _ = writeln!(text, "{row}");
    };
    line("CodeBot memory report".into());
    line(format!(
        "CodeBot {}, {} {}, {} of memory",
        app.version.as_deref().unwrap_or("unknown"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        megabytes(computer_bytes())
    ));
    line(format!("Time: {}", codebot_os::machine::iso_time(at(reading.at))));
    line(format!("The app has run for {} min.", (reading.at - app.started_at).max(0) / 60));
    line(format!("Measure: {measure}. One sample each {SAMPLE_SECONDS} s."));
    let highest = column(history.and_then(History::highest_total).map(|kib| kib * 1_024));
    line(format!("Total now: {} in {processes} processes. Highest in 7 days: {highest}.", megabytes(total)));
    line(String::new());
    line("Now | 1 h ago | 24 h ago | Highest in 7 days | Processes | Part".into());
    let mut number = 0;
    let mut marks = Vec::new();
    for (part, usage) in parts {
        if matches!(part, Part::Agent(_)) {
            number += 1;
        }
        let name = part_name(part, number, reading);
        let before = |hours: i64| {
            let found = history.and_then(|history| history.size_at(&part.id(), reading.at - hours * HOUR, 20 * 60));
            column(found.map(bytes))
        };
        let highest = column(history.and_then(|history| history.highest(&part.id())).map(bytes));
        let (hour, day, count) = (before(1), before(24), usage.total.processes);
        line(format!("{} | {hour} | {day} | {highest} | {count} | {name}", megabytes(usage.total.bytes)));
        if usage.roles.len() > 1 {
            for (role, amount) in &usage.roles {
                line(format!("    {}: {} in {} processes", role.kind(), megabytes(amount.bytes), amount.processes));
            }
        }
        if let Some(leak) = leaks.leak(part) {
            marks.push(format!(
                "Possible leak: {name} grew {} in {} {}.",
                megabytes(bytes(leak.growth_kib)),
                leak.minutes,
                if leak.while_idle { "idle minutes" } else { "minutes, during work too" }
            ));
        }
    }
    line(String::new());
    if marks.is_empty() {
        line("No possible leak found since the app started.".into());
    }
    marks.into_iter().for_each(&mut line);
    text
}

#[cfg(test)]
mod tests {
    use super::super::leak::{Activity, Sizes};
    use super::super::parts::{Amount, Role};
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashSet};

    const PRIVATE: [&str; 4] = ["agent-11111111", "secret-tool", "/Users/", "sk-custom-endpoint"];

    fn usage(megabytes: u64, program: &str) -> PartUsage {
        let amount = Amount { bytes: megabytes * 1_024 * 1_024, processes: 2 };
        PartUsage {
            total: amount.clone(),
            roles: BTreeMap::from([(Role::Main, amount.clone()), (Role::Tools, Amount::default())]),
            programs: BTreeMap::from([(program.to_string(), amount)]),
            agents: BTreeSet::new(),
            largest: megabytes * 1_024 * 1_024,
            largest_role: Some(Role::Main),
        }
    }

    #[test]
    fn the_report_has_sizes_and_marks_but_no_names_paths_or_ids() {
        let agent = Part::Agent(PRIVATE[0].into());
        let reading = Reading {
            at: 90_000,
            usage: BTreeMap::from([
                (agent.clone(), usage(300, PRIVATE[1])),
                (Part::App, usage(120, "/Users/me/CodeBot")),
            ]),
            providers: BTreeMap::from([(PRIVATE[0].to_string(), PRIVATE[3].to_string())]),
        };
        let mut history = History::default();
        history.add(reading.at - HOUR, &[(agent.id(), 100 * 1_024)]);
        let mut leaks = LeakWatch::default();
        let working = HashSet::new();
        for minute in 0..60 {
            let size = u32::try_from(100 * 1_024 + minute * 4 * 1_024).unwrap();
            let size = Sizes { kib: size, largest_process_kib: size };
            leaks.observe(minute * 60, &[(agent.clone(), size)], Activity { working_agents: &working, user_away: false });
        }
        let text = write(&App { version: Some("1.2.3".into()), started_at: 0 }, &reading, Some(&history), &leaks);
        assert!(text.contains("300 MB | 100 MB | - | 100 MB | 2 | Agent 1 (custom)"), "{text}");
        assert!(text.contains("120 MB | - | - | - | 2 | Main app and server"), "{text}");
        assert!(text.contains("Possible leak: Agent 1 (custom) grew"), "{text}");
        for private in PRIVATE {
            assert!(!text.contains(private), "{private} is in the report");
        }
    }
}
