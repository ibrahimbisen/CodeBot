//! Wire trace in the golden format: one `{"d":"in"|"out"|"args","l":"<line>"}` per line.
use std::{io::Write, path::Path, sync::Mutex};

pub struct TraceSink(Mutex<std::fs::File>);

impl TraceSink {
    /// Empties the file. Each line then goes to its end, because a process that ends can still record a line when the
    /// next one already writes to the same file.
    pub fn create(path: &Path) -> std::io::Result<Self> {
        std::fs::File::create(path)?;
        Self::append(path)
    }
    pub fn append(path: &Path) -> std::io::Result<Self> {
        Ok(Self(Mutex::new(std::fs::OpenOptions::new().create(true).append(true).open(path)?)))
    }
    pub fn record(&self, dir: &str, line: &str) {
        let line = format!("{}\n", serde_json::json!({"d": dir, "l": line}));
        if let Ok(mut f) = self.0.lock() {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_line_of_the_first_process_keeps_the_lines_of_the_next_one() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("trace.jsonl");
        std::fs::write(&path, "an old trace").unwrap();
        let first = TraceSink::create(&path).unwrap();
        first.record("args", "1");
        let second = TraceSink::append(&path).unwrap();
        second.record("args", "2");
        first.record("out", "late");
        second.record("in", "3");
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let lines: Vec<&str> = lines.iter().map(|line| line["l"].as_str().unwrap()).collect();
        assert_eq!(lines, ["1", "2", "late", "3"]);
    }

    #[test]
    fn two_processes_that_write_at_the_same_time_keep_every_line() {
        const LINES: usize = 2_000;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("trace.jsonl");
        let first = TraceSink::create(&path).unwrap();
        let second = TraceSink::append(&path).unwrap();
        std::thread::scope(|scope| {
            for sink in [&first, &second] {
                scope.spawn(move || (0..LINES).for_each(|_| sink.record("out", r#"{"type":"result"}"#)));
            }
        });
        let text = std::fs::read_to_string(&path).unwrap();
        let whole = text.lines().filter(|line| serde_json::from_str::<serde_json::Value>(line).is_ok()).count();
        assert_eq!(whole, LINES * 2);
    }
}
