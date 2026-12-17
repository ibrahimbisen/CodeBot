use super::parts::Part;
use std::collections::{HashMap, HashSet, VecDeque};

pub const SAMPLE_SECONDS: i64 = 60;
const LONGEST_GAP_SECONDS: i64 = 3 * SAMPLE_SECONDS;
const SETTLE_SAMPLES: u8 = 5;
const WINDOWS: [usize; 2] = [30, 240];
const BUCKETS: usize = 6;
const RISING_STEPS: usize = 4;
const STEP_KIB: i64 = 1_024;
const GROWTH_KIB: i64 = 50 * 1_024;
const GROWTH_SHARE: i64 = 10;
const HELD_GROWTH_KIB: i64 = 512 * 1_024;
const HELD_STEP_SHARE: i64 = 20;
pub const USER_AWAY_SECONDS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leak {
    pub growth_kib: u32,
    pub minutes: u32,
    pub while_idle: bool,
    from_kib: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct Sizes {
    pub kib: u32,
    pub largest_process_kib: u32,
}

#[derive(Debug, Clone, Copy)]
struct Held {
    from: i64,
    samples: i64,
    growth: i64,
    growth_samples: i64,
}

#[derive(Debug, Default)]
struct HeldSeries {
    sizes: VecDeque<i64>,
    held: Option<Held>,
}

#[derive(Debug, Clone, Copy)]
struct Point {
    grown: i64,
    size: i64,
}

#[derive(Debug, Default)]
struct Series {
    points: VecDeque<Point>,
    last_idle: Option<i64>,
    settle: u8,
    leak: Option<Leak>,
    held: HeldSeries,
}

#[derive(Debug, Default)]
pub struct LeakWatch {
    series: HashMap<Part, Series>,
    last_at: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub struct Activity<'a> {
    pub working_agents: &'a HashSet<String>,
    pub user_away: bool,
}

impl Activity<'_> {
    pub fn idle(&self, part: &Part) -> bool {
        match part {
            Part::Agent(agent) => !self.working_agents.contains(agent),
            part => self.working_agents.is_empty() && (self.user_away || !part.follows_the_user()),
        }
    }
}

impl HeldSeries {
    fn observe(&mut self, size: i64) {
        self.sizes.push_back(size);
        if self.sizes.len() > WINDOWS[WINDOWS.len() - 1] {
            self.sizes.pop_front();
        }
        let Some(held) = &mut self.held else {
            self.held = WINDOWS.iter().find_map(|window| self.held_in(*window, size));
            return;
        };
        held.samples += 1;
        let growth = size - held.from;
        if growth > held.growth {
            (held.growth, held.growth_samples) = (growth, held.samples);
        } else if growth < held.growth / 2 {
            self.held = None;
            self.sizes.clear();
        }
    }

    fn held_in(&self, window: usize, size: i64) -> Option<Held> {
        let start = self.sizes.len().checked_sub(window)?;
        let sizes: Vec<i64> = self.sizes.range(start..).copied().collect();
        let floors: Vec<i64> = sizes.chunks(window / BUCKETS).filter_map(|bucket| bucket.iter().min().copied()).collect();
        let (first, last) = (*floors.first()?, *floors.last()?);
        let growth = last - first;
        let steps = || floors.windows(2).map(|pair| pair[1] - pair[0]);
        let step = growth / HELD_STEP_SHARE;
        let rises = steps().filter(|rise| *rise >= step).count() >= RISING_STEPS;
        let falls = steps().any(|rise| rise < -step);
        let samples = i64::try_from(window).ok()?;
        (growth >= HELD_GROWTH_KIB.max(first / 2) && rises && !falls).then_some(Held {
            from: first,
            samples,
            growth: size - first,
            growth_samples: samples,
        })
    }

    fn leak(&self) -> Option<Leak> {
        self.held.map(|held| Leak {
            growth_kib: u32::try_from(held.growth).unwrap_or(u32::MAX),
            minutes: u32::try_from(held.growth_samples).unwrap_or(u32::MAX),
            while_idle: false,
            from_kib: held.from,
        })
    }
}

impl Series {
    fn interrupt(&mut self) {
        self.last_idle = None;
        self.settle = SETTLE_SAMPLES;
    }

    fn observe(&mut self, size: i64, idle: bool) {
        if self.leak.is_some_and(|leak| size < leak.from_kib + GROWTH_KIB / 2) {
            self.leak = None;
            self.points.clear();
        }
        if !idle {
            self.interrupt();
            return;
        }
        if self.settle > 0 {
            self.settle -= 1;
            self.last_idle = Some(size);
            return;
        }
        let before = self.points.back().map_or(0, |point| point.grown);
        let grown = before + self.last_idle.map_or(0, |last| size - last);
        self.last_idle = Some(size);
        self.points.push_back(Point { grown, size });
        if self.points.len() > WINDOWS[WINDOWS.len() - 1] {
            self.points.pop_front();
        }
        self.leak = WINDOWS.iter().rev().find_map(|window| self.leak_in(*window));
    }

    fn leak_in(&self, window: usize) -> Option<Leak> {
        let start = self.points.len().checked_sub(window)?;
        let points: Vec<Point> = self.points.range(start..).copied().collect();
        let levels: Vec<i64> = points.chunks(window / BUCKETS).map(median_growth).collect();
        let steps = || levels.windows(2).map(|pair| pair[1] - pair[0]);
        let (first, last) = (points.first()?, points.last()?);
        let growth = levels.last()? - levels.first()?;
        let rises = steps().filter(|step| *step >= STEP_KIB).count() >= RISING_STEPS;
        let falls = steps().any(|step| step < -STEP_KIB);
        let large = growth >= GROWTH_KIB.max(first.size / GROWTH_SHARE);
        let kept = last.size - first.size >= growth / 2;
        (rises && !falls && large && kept).then(|| Leak {
            growth_kib: u32::try_from(growth).unwrap_or(u32::MAX),
            minutes: u32::try_from(window).unwrap_or(u32::MAX),
            while_idle: true,
            from_kib: first.size,
        })
    }
}

fn median_growth(points: &[Point]) -> i64 {
    let mut grown: Vec<i64> = points.iter().map(|point| point.grown).collect();
    grown.sort_unstable();
    grown[grown.len() / 2]
}

impl LeakWatch {
    pub fn observe(&mut self, at: i64, sizes: &[(Part, Sizes)], activity: Activity<'_>) {
        let gap = self.last_at.is_none_or(|last| at < last || at - last > LONGEST_GAP_SECONDS);
        self.last_at = Some(at);
        self.series.retain(|part, _| sizes.iter().any(|(known, _)| known == part));
        for (part, size) in sizes {
            let series = self.series.entry(part.clone()).or_insert_with(|| {
                let mut series = Series::default();
                series.interrupt();
                series
            });
            if gap {
                series.interrupt();
            }
            series.held.observe(i64::from(size.largest_process_kib));
            series.observe(i64::from(size.kib), activity.idle(part));
        }
    }

    pub fn leak(&self, part: &Part) -> Option<Leak> {
        let series = self.series.get(part)?;
        series.held.leak().or(series.leak)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: i64 = 1_024;

    struct Run {
        watch: LeakWatch,
        at: i64,
        part: Part,
        process_limit: u32,
    }

    impl Run {
        fn new(part: Part) -> Self {
            Self { watch: LeakWatch::default(), at: 0, part, process_limit: u32::MAX }
        }

        fn step(&mut self, mib: i64, working: &[&str], user_away: bool) {
            self.at += SAMPLE_SECONDS;
            let working = working.iter().map(ToString::to_string).collect();
            let kib = u32::try_from(mib * MIB).unwrap();
            let sizes = [(self.part.clone(), Sizes { kib, largest_process_kib: kib.min(self.process_limit) })];
            self.watch.observe(self.at, &sizes, Activity { working_agents: &working, user_away });
        }

        fn idle(&mut self, minutes: i64, size: impl Fn(i64) -> i64) {
            (0..minutes).for_each(|minute| self.step(size(minute), &[], true));
        }

        fn leaks(&self) -> bool {
            self.watch.leak(&self.part).is_some()
        }
    }

    #[test]
    fn steady_growth_while_idle_is_a_possible_leak_after_half_an_hour() {
        let mut run = Run::new(Part::Windows);
        run.idle(34, |minute| 400 + minute * 3);
        assert!(!run.leaks());
        run.idle(1, |_| 400 + 34 * 3);
        let leak = run.watch.leak(&Part::Windows).unwrap();
        assert_eq!(leak.minutes, 30);
        assert!((50 * 1_024..100 * 1_024).contains(&leak.growth_kib), "{leak:?}");
    }

    #[test]
    fn slow_growth_is_found_over_hours() {
        let mut run = Run::new(Part::App);
        run.idle(120, |minute| 200 + minute / 3);
        assert!(!run.leaks());
        run.idle(125, |minute| 240 + minute / 3);
        assert_eq!(run.watch.leak(&Part::App).unwrap().minutes, 240);
    }

    #[test]
    fn one_jump_a_flat_line_noise_and_small_growth_are_not_leaks() {
        let mut jump = Run::new(Part::App);
        jump.idle(300, |minute| if minute < 20 { 200 } else { 600 });
        assert!(!jump.leaks());
        let mut noise = Run::new(Part::App);
        noise.idle(300, |minute| 300 + (minute * 37) % 90);
        assert!(!noise.leaks());
        let mut small = Run::new(Part::App);
        small.idle(300, |minute| 300 + minute / 10);
        assert!(!small.leaks());
        let mut large = Run::new(Part::App);
        large.idle(36, |minute| 4_000 + minute * 3);
        assert!(!large.leaks(), "less than a tenth of the size");
    }

    #[test]
    fn small_growth_during_work_or_use_is_not_a_leak() {
        let agent = Part::Agent("a".into());
        let mut working = Run::new(agent.clone());
        (0..300).for_each(|minute| working.step(200 + minute, &["a"], true));
        assert!(!working.leaks());
        let mut used = Run::new(Part::Windows);
        (0..300).for_each(|minute| used.step(200 + minute, &[], false));
        assert!(!used.leaks());
        let mut turns = Run::new(agent);
        for turn in 0..40 {
            (0..4).for_each(|_| turns.step(200 + turn * 10, &["a"], true));
            (0..12).for_each(|_| turns.step(210 + turn * 10, &[], true));
        }
        assert!(!turns.leaks(), "the growth of the turns themselves does not count");
    }

    #[test]
    fn a_main_process_that_grows_to_gigabytes_while_agents_work_is_a_possible_leak() {
        let mut run = Run::new(Part::App);
        let size = |minute: i64| 264 + minute * 37 + (minute % 4) * 40;
        (0..29).for_each(|minute| run.step(size(minute), &["a", "b"], false));
        assert!(!run.leaks());
        run.step(size(29), &["a", "b"], false);
        assert!(run.leaks());
        (30..180).for_each(|minute| run.step(size(minute), &["a", "b"], false));
        let leak = run.watch.leak(&Part::App).unwrap();
        assert!(!leak.while_idle);
        assert!(leak.growth_kib > 6_000 * 1_024 && leak.minutes >= 175, "{leak:?}");
        (0..300).for_each(|_| run.step(6_900, &["a"], false));
        assert!(run.leaks(), "memory that stays is still marked");
        run.step(400, &["a"], false);
        assert!(!run.leaks());
    }

    #[test]
    fn work_that_gives_memory_back_jumps_or_starts_more_processes_is_not_a_leak() {
        let mut returns = Run::new(Part::App);
        (0..300).for_each(|minute| returns.step(300 + (minute % 12) * 200, &["a"], false));
        assert!(!returns.leaks());
        let mut jump = Run::new(Part::Windows);
        (0..300).for_each(|minute| jump.step(if minute < 60 { 400 } else { 1_600 + minute % 7 }, &["a"], false));
        assert!(!jump.leaks());
        let mut tabs = Run::new(Part::Browser);
        tabs.process_limit = 300 * 1_024;
        (0..300).for_each(|minute| tabs.step(300 + minute * 20, &["a"], false));
        assert!(!tabs.leaks());
    }

    #[test]
    fn idle_growth_between_turns_adds_up_and_another_agent_does_not_hide_it() {
        let mut run = Run::new(Part::Agent("a".into()));
        let mut size = 200;
        for _ in 0..6 {
            (0..3).for_each(|_| run.step(size, &["a"], false));
            for _ in 0..15 {
                size += 4;
                run.step(size, &["b"], false);
            }
        }
        assert!(run.leaks());
    }

    #[test]
    fn the_mark_goes_when_the_memory_comes_back_or_the_part_ends() {
        let mut run = Run::new(Part::Other);
        run.idle(60, |minute| 300 + minute * 4);
        assert!(run.leaks());
        run.step(540, &["a"], false);
        assert!(run.leaks(), "work does not clear it");
        run.step(310, &["a"], false);
        assert!(!run.leaks());
        run.idle(60, |minute| 300 + minute * 4);
        assert!(run.leaks());
        run.at += SAMPLE_SECONDS;
        run.watch.observe(run.at, &[], Activity { working_agents: &HashSet::new(), user_away: true });
        assert!(!run.leaks());
    }

    #[test]
    fn the_time_that_the_computer_slept_does_not_count() {
        let mut run = Run::new(Part::App);
        for night in 0..40 {
            run.idle(6, |_| 200 + night * 10);
            run.at += 8 * 3_600;
        }
        assert!(!run.leaks());
    }
}
