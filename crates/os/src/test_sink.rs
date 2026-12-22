use std::io::Write;
use std::path::PathBuf;

const TEST_MODE_ENV: &str = "CODEBOT_SHELL_TEST";
const NOTIFICATIONS_FILE_ENV: &str = "CODEBOT_TEST_NOTIFICATIONS_FILE";
const IDLE_FILE_ENV: &str = "CODEBOT_TEST_IDLE_SECONDS_FILE";

pub fn test_mode() -> bool {
    std::env::var(TEST_MODE_ENV)
        .ok()
        .is_some_and(|value| ["1", "true", "on", "yes"].contains(&value.trim().to_ascii_lowercase().as_str()))
}

fn path_of(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

pub fn record_notification(title: &str, body: &str, silent: bool, opens: Option<&serde_json::Value>) {
    let Some(path) = path_of(NOTIFICATIONS_FILE_ENV) else { return };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64);
    let line = serde_json::json!({ "at": at, "title": title, "body": body, "silent": silent, "opens": opens });
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

pub fn idle_seconds() -> Option<u64> {
    let text = std::fs::read_to_string(path_of(IDLE_FILE_ENV)?).ok()?;
    text.trim().parse().ok()
}
