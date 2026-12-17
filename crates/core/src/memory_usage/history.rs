use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

pub const FILE: &str = "memory-history.ndjson";
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const COMPACT_FILE_BYTES: usize = MAX_FILE_BYTES / 4 * 3;
pub const KEPT_SECONDS: i64 = 7 * 86_400;
const FINE_SECONDS: i64 = 86_400;
const COARSE_STEP_SECONDS: i64 = 15 * 60;
const THIN_EVERY: usize = 60;
const MAX_POINTS: usize = 240;

type Sizes = Vec<(u16, u32)>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sample {
    at: i64,
    sizes: Sizes,
}

impl Sample {
    fn total(&self) -> u64 {
        self.sizes.iter().map(|(_, kib)| u64::from(*kib)).sum()
    }
}

#[derive(Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    names: Vec<String>,
    samples: VecDeque<Sample>,
    file_bytes: usize,
    since_thin: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Chart {
    pub at: Vec<i64>,
    pub parts: BTreeMap<String, Vec<Option<u32>>>,
}

impl History {
    pub fn open(path: PathBuf, now: i64) -> Self {
        let mut history = Self { path: Some(path), ..Self::default() };
        let file = history.path.as_ref().and_then(|path| std::fs::File::open(path).ok());
        let lines = file.into_iter().flat_map(|file| BufReader::new(file).lines().map_while(Result::ok));
        for line in lines {
            if let Some((at, sizes)) = read_line(&line).filter(|(at, _)| *at <= now) {
                history.push(at, &sizes);
            }
        }
        history.samples.make_contiguous().sort_by_key(|sample| sample.at);
        history.thin(now);
        history.rewrite();
        history
    }

    fn name(&mut self, part: &str) -> Option<u16> {
        let at = self.names.iter().position(|name| name == part).unwrap_or_else(|| {
            self.names.push(part.to_string());
            self.names.len() - 1
        });
        u16::try_from(at).ok()
    }

    fn push(&mut self, at: i64, sizes: &[(String, u32)]) {
        let sizes = sizes.iter().filter_map(|(part, kib)| Some((self.name(part)?, *kib))).collect();
        self.samples.push_back(Sample { at, sizes });
    }

    pub fn add(&mut self, at: i64, sizes: &[(String, u32)]) {
        self.samples.retain(|sample| sample.at < at);
        self.push(at, sizes);
        self.since_thin += 1;
        if self.since_thin >= THIN_EVERY {
            self.thin(at);
        }
        let Some(line) = self.samples.back().map(|sample| self.line(sample)) else { return };
        if self.file_bytes + line.len() > MAX_FILE_BYTES {
            self.rewrite();
        } else if let Some(path) = &self.path {
            match append(path, &line) {
                Ok(()) => self.file_bytes += line.len(),
                Err(error) => tracing::debug!(%error, "The memory history was not saved."),
            }
        }
    }

    fn thin(&mut self, now: i64) {
        self.since_thin = 0;
        let mut last_slot = None;
        self.samples.retain(|sample| {
            let age = now - sample.at;
            let slot = Some(sample.at.div_euclid(COARSE_STEP_SECONDS));
            age <= KEPT_SECONDS && (age <= FINE_SECONDS || std::mem::replace(&mut last_slot, slot) != slot)
        });
    }

    fn line(&self, sample: &Sample) -> String {
        let parts: Map<String, Value> =
            sample.sizes.iter().map(|(name, kib)| (self.names[usize::from(*name)].clone(), json!(kib))).collect();
        format!("{}\n", json!({ "at": sample.at, "kib": parts }))
    }

    fn rewrite(&mut self) {
        let mut lines = Vec::new();
        let mut bytes = 0;
        for sample in self.samples.iter().rev() {
            let line = self.line(sample);
            if bytes + line.len() > COMPACT_FILE_BYTES {
                break;
            }
            bytes += line.len();
            lines.push(line);
        }
        self.samples.drain(..self.samples.len() - lines.len());
        lines.reverse();
        let Some(path) = &self.path else { return };
        match replace(path, lines.concat().as_bytes()) {
            Ok(()) => self.file_bytes = bytes,
            Err(error) => tracing::debug!(%error, "The memory history was not saved."),
        }
    }

    pub fn chart(&self, from: i64) -> Chart {
        let start = self.samples.partition_point(|sample| sample.at < from);
        let samples: Vec<&Sample> = self.samples.range(start..).collect();
        let step = samples.len().div_ceil(MAX_POINTS).max(1);
        let shown: Vec<&Sample> =
            samples.chunks(step).filter_map(|chunk| chunk.iter().copied().max_by_key(|sample| sample.total())).collect();
        let mut chart = Chart { at: shown.iter().map(|sample| sample.at).collect(), ..Chart::default() };
        for (index, sample) in shown.iter().enumerate() {
            for (name, kib) in &sample.sizes {
                let values = chart.parts.entry(self.names[usize::from(*name)].clone());
                values.or_insert_with(|| vec![None; shown.len()])[index] = Some(*kib);
            }
        }
        chart
    }

    pub fn size_at(&self, part: &str, at: i64, tolerance: i64) -> Option<u32> {
        let sample = self.samples.iter().rev().find(|sample| sample.at <= at)?;
        if at - sample.at > tolerance {
            return None;
        }
        self.size_in(sample, part)
    }

    pub fn highest(&self, part: &str) -> Option<u32> {
        self.samples.iter().filter_map(|sample| self.size_in(sample, part)).max()
    }

    pub fn highest_total(&self) -> Option<u64> {
        self.samples.iter().map(Sample::total).max()
    }

    fn size_in(&self, sample: &Sample, part: &str) -> Option<u32> {
        sample.sizes.iter().find(|(name, _)| self.names[usize::from(*name)] == part).map(|(_, kib)| *kib)
    }
}

fn read_line(line: &str) -> Option<(i64, Vec<(String, u32)>)> {
    let value: Value = serde_json::from_str(line).ok()?;
    let parts = value.get("kib")?.as_object()?;
    let sizes = parts.iter().filter_map(|(part, kib)| Some((part.clone(), u32::try_from(kib.as_u64()?).ok()?)));
    Some((value.get("at")?.as_i64()?, sizes.collect()))
}

fn private(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

fn append(path: &Path, line: &str) -> std::io::Result<()> {
    private(std::fs::OpenOptions::new().create(true).append(true)).open(path)?.write_all(line.as_bytes())
}

fn replace(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let next = path.with_extension("ndjson.tmp");
    private(std::fs::OpenOptions::new().create(true).write(true).truncate(true)).open(&next)?.write_all(content)?;
    std::fs::rename(&next, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(app: u32) -> Vec<(String, u32)> {
        vec![("app".into(), app), ("agent:a".into(), 5)]
    }

    #[test]
    fn the_history_survives_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        let mut history = History::open(path.clone(), 0);
        history.add(60, &sizes(10));
        history.add(120, &sizes(20));
        std::fs::OpenOptions::new().append(true).open(&path).unwrap().write_all(b"{\"at\": 180, \"ki").unwrap();
        let again = History::open(path.clone(), 200);
        let chart = again.chart(0);
        assert_eq!(chart.at, [60, 120]);
        assert_eq!(chart.parts["app"], [Some(10), Some(20)]);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
        assert_eq!(again.size_at("app", 130, 60), Some(20));
        assert_eq!(again.size_at("app", 1_000, 60), None);
        assert_eq!(again.highest("app"), Some(20));
    }

    #[test]
    fn two_weeks_of_samples_stay_small_and_keep_the_newest() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(FILE);
        let mut history = History { path: Some(path.clone()), ..History::default() };
        let minutes = 14 * 24 * 60;
        let many: Vec<(String, u32)> = (0..8).map(|part| (format!("agent:{part:036}"), 1_000_000)).collect();
        for minute in 0..minutes {
            history.add(minute * 60, &many);
            if minute % 997 == 0 {
                assert!(std::fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES as u64);
            }
        }
        let now = (minutes - 1) * 60;
        assert!(std::fs::metadata(&path).unwrap().len() <= MAX_FILE_BYTES as u64);
        assert!(history.samples.len() <= 24 * 60 + 60 + 6 * 24 * 4 + 1);
        assert_eq!(history.samples.back().unwrap().at, now);
        assert!(history.chart(0).at.len() <= MAX_POINTS);
        assert!(now - History::open(path, now).samples.front().unwrap().at <= KEPT_SECONDS);
    }

    #[test]
    fn a_clock_that_goes_back_drops_the_samples_of_the_future() {
        let mut history = History::default();
        history.add(1_000, &sizes(1));
        history.add(500, &sizes(2));
        assert_eq!(history.chart(0).at, [500]);
    }

    #[test]
    fn a_long_chart_keeps_the_highest_sample_of_each_step() {
        let mut history = History::default();
        (0..1_000).for_each(|at| history.add(at, &sizes(if at == 501 { 900 } else { 1 })));
        assert!(history.chart(0).parts["app"].contains(&Some(900)));
    }
}
