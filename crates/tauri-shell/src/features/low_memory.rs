use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use codebot_os::memory::ProcessMemory;
use serde_json::{Value, json};

use super::text;

const LOW_PERCENT: u64 = 7;
const TELL_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);

pub fn free_percent(available: u64, total: u64) -> Option<u64> {
    (total > 0).then(|| available.saturating_mul(100) / total)
}

#[derive(Default)]
pub struct Notice {
    told_at: Option<Instant>,
}

impl Notice {
    pub fn due(&mut self, free_percent: u64, now: Instant) -> bool {
        if free_percent >= LOW_PERCENT {
            return false;
        }
        if self.told_at.is_some_and(|told| now.saturating_duration_since(told) < TELL_AGAIN_AFTER) {
            return false;
        }
        self.told_at = Some(now);
        true
    }
}

fn program(name: &str) -> &str {
    name.strip_suffix(".exe").unwrap_or(name)
}

pub fn biggest(processes: &[ProcessMemory]) -> Option<(String, u64)> {
    let mut programs: HashMap<&str, u64> = HashMap::new();
    for process in processes {
        *programs.entry(program(&process.name)).or_default() += process.bytes;
    }
    programs.into_iter().max_by_key(|(_, bytes)| *bytes).map(|(name, bytes)| (name.to_owned(), bytes))
}

pub fn size(bytes: u64) -> String {
    let gigabytes = bytes as f64 / f64::from(1 << 30);
    if gigabytes < 10.0 { format!("{gigabytes:.1} GB") } else { format!("{gigabytes:.0} GB") }
}

fn is_window(name: &str) -> bool {
    name.contains("WebContent") || name.starts_with("msedgewebview2") || name.starts_with("WebKitWebProces")
}

fn window_bytes(processes: &[ProcessMemory], pages: Option<&HashSet<u32>>) -> u64 {
    let of_window = |process: &&ProcessMemory| match pages {
        Some(pages) => pages.contains(&process.pid),
        None => is_window(&process.name),
    };
    processes.iter().filter(of_window).map(|process| process.bytes).sum()
}

pub fn app_memory(pages: Option<&HashSet<u32>>) -> Value {
    let processes = codebot_os::memory::app_processes(std::process::id(), pages.unwrap_or(&HashSet::new()));
    let all: u64 = processes.iter().map(|process| process.bytes).sum();
    json!({ "appMb": all >> 20, "windowMb": window_bytes(&processes, pages) >> 20, "appProcesses": processes.len() })
}

pub fn show(program: &str, bytes: u64) {
    let request = codebot_os::notify::NotificationRequest {
        title: text::LOW_MEMORY_TITLE.to_owned(),
        body: text::low_memory_body(program, &size(bytes)),
        silent: false,
    };
    if let Err(error) = codebot_os::notify::show(&request) {
        tracing::warn!(%error, "The low memory notification was not shown.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(name: &str, bytes: u64) -> ProcessMemory {
        ProcessMemory { pid: 1, parent: 0, started: 0, name: name.to_owned(), bytes }
    }

    #[test]
    fn a_low_computer_is_told_once_an_hour() {
        let mut notice = Notice::default();
        let start = Instant::now();
        assert!(!notice.due(free_percent(50, 100).unwrap(), start));
        assert!(notice.due(free_percent(3, 100).unwrap(), start));
        assert!(!notice.due(3, start + Duration::from_secs(60)));
        assert!(notice.due(3, start + TELL_AGAIN_AFTER));
    }

    #[test]
    fn the_window_memory_has_only_the_pages_of_this_app() {
        let page = |pid, bytes| ProcessMemory { pid, ..process("com.apple.WebKit.WebContent", bytes) };
        let processes = [page(5, 100), page(6, 900), process("codebot", 40)];
        assert_eq!(window_bytes(&processes, Some(&HashSet::from([5]))), 100);
        assert_eq!(window_bytes(&processes, None), 1_000);
    }

    #[test]
    fn the_processes_of_one_program_count_together() {
        let found = biggest(&[process("blender.exe", 40 << 30), process("chrome", 30 << 30), process("chrome", 15 << 30)]);
        assert_eq!(found, Some(("chrome".to_owned(), 45 << 30)));
        assert_eq!(size(45 << 30), "45 GB");
        assert_eq!(size(3 << 29), "1.5 GB");
        assert_eq!(text::low_memory_body("blender", "40 GB"), "blender uses 40 GB. Close programs that you do not need.");
    }
}
