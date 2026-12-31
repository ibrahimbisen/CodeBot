use std::path::Path;
use std::time::Duration;

use codebot_restart_guard::app::{Heartbeat, save_heartbeat, watcher_lock};
use codebot_restart_guard::plan::{Reason, Unit, Working, restart_record, save_working};
use codebot_restart_guard::watch::{Config, End, Process, Signal, World, history, watch};

const APP: u32 = 100;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Works,
    Frozen,
    Stopped,
}

type Event = Box<dyn FnMut(&mut Fake)>;

struct Fake {
    data: std::path::PathBuf,
    awake: Duration,
    wall: u64,
    processes: Vec<Process>,
    state: State,
    beat: u64,
    signals: Vec<(u32, Signal)>,
    launches: Vec<Duration>,
    events: Vec<(u64, Event)>,
    launch_works: bool,
    next_pid: u32,
    after_unclean: bool,
    free_memory: Option<u64>,
    wall_at_launch: Vec<u64>,
}

fn process(pid: u32, parent: u32) -> Process {
    Process { pid, parent, started: u64::from(pid) }
}

impl Fake {
    fn new(data: &Path) -> Self {
        marker(data, "running", false);
        let mut fake = Self {
            data: data.to_path_buf(),
            awake: Duration::ZERO,
            wall: 1_000_000,
            processes: vec![process(1, 0), process(APP, 1), process(7, 1)],
            state: State::Works,
            beat: 0,
            signals: Vec::new(),
            launches: Vec::new(),
            events: Vec::new(),
            launch_works: true,
            next_pid: 1000,
            after_unclean: false,
            free_memory: Some(50),
            wall_at_launch: Vec::new(),
        };
        fake.heartbeat(APP);
        fake
    }

    fn heartbeat(&mut self, pid: u32) {
        let beat = Heartbeat { pid, process_started: u64::from(pid), beat: self.beat, at: self.wall, after_unclean: self.after_unclean };
        save_heartbeat(&self.data, &beat).unwrap();
    }

    fn at(&mut self, seconds: u64, event: impl FnMut(&mut Fake) + 'static) {
        self.events.push((seconds, Box::new(event)));
    }

    fn running(&self, pid: u32) -> bool {
        self.processes.iter().any(|p| p.pid == pid)
    }

    fn app_pid(&self) -> u32 {
        if self.launches.is_empty() { APP } else { self.next_pid }
    }

    fn end(&mut self, pid: u32) {
        self.processes.retain(|p| p.pid != pid);
        for p in &mut self.processes {
            if p.parent == pid {
                p.parent = 1;
            }
        }
    }

    fn elapsed(&self) -> u64 {
        (self.wall - 1_000_000) / 1000
    }
}

impl World for Fake {
    fn awake(&self) -> Duration {
        self.awake
    }
    fn wall_ms(&self) -> u64 {
        self.wall
    }
    fn sleep(&mut self, time: Duration) -> bool {
        self.awake += time;
        self.wall += u64::try_from(time.as_millis()).unwrap();
        let now = self.elapsed();
        let mut events = std::mem::take(&mut self.events);
        events.retain_mut(|(at, event)| {
            let due = *at <= now;
            if due {
                event(self);
            }
            !due
        });
        self.events.append(&mut events);
        let pid = self.app_pid();
        if self.state == State::Works && self.running(pid) {
            self.beat += 1;
            self.heartbeat(pid);
        }
        now < 100_000
    }
    fn own_pid(&self) -> u32 {
        7
    }
    fn processes(&mut self) -> Vec<Process> {
        self.processes.clone()
    }
    fn signal(&mut self, pid: u32, signal: Signal) {
        self.signals.push((pid, signal));
        let app = pid == self.app_pid();
        match signal {
            Signal::Kill => self.end(pid),
            Signal::Terminate if !app || self.state == State::Works => self.end(pid),
            Signal::Terminate => {}
            Signal::Continue => {
                if app && self.state == State::Stopped {
                    marker(&self.data, "clean", false);
                    save_working(&self.data, &Working::default()).unwrap();
                    self.end(pid);
                }
            }
        }
    }
    fn launch(&mut self) {
        self.launches.push(self.awake);
        self.wall_at_launch.push(self.wall);
        if self.launch_works {
            self.next_pid += 1;
            let pid = self.next_pid;
            self.processes.push(process(pid, 1));
            self.state = State::Works;
            marker(&self.data, "running", false);
            self.beat = 0;
            self.after_unclean = true;
            self.heartbeat(pid);
        }
    }
    fn free_memory_percent(&mut self) -> Option<u64> {
        self.free_memory
    }
    fn log(&mut self, _line: &str) {}
}

fn marker(data: &Path, state: &str, os_shutdown: bool) {
    let marker = serde_json::json!({ "state": state, "osShutdown": os_shutdown });
    std::fs::write(data.join("codebot-run-marker-v1.json"), marker.to_string()).unwrap();
}

fn config() -> Config {
    Config::default()
}

fn unit() -> Unit {
    Unit { agent_id: "a".into(), task_id: None, channel: false, waiting: false, people: None }
}

fn run(fake: &mut Fake, until: u64) -> End {
    fake.at(until, |fake| {
        marker(&fake.data, "clean", false);
        let pid = fake.app_pid();
        fake.end(pid);
    });
    let data = fake.data.clone();
    watch(&data, config(), fake)
}

#[test]
fn a_working_app_is_never_restarted() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    assert_eq!(run(&mut fake, 5 * 3600), End::CleanQuit);
    assert!(fake.launches.is_empty() && fake.signals.is_empty());
}

#[test]
fn a_frozen_app_is_ended_and_restarted_after_thirty_minutes_with_its_children_only() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.processes.extend([process(200, APP), process(201, 200), process(300, 1), process(301, 300)]);
    save_working(data.path(), &Working { units: vec![unit()] }).unwrap();
    fake.at(100, |fake| fake.state = State::Frozen);
    assert_eq!(run(&mut fake, 3000), End::CleanQuit);
    assert_eq!(fake.launches.len(), 1);
    let launched = fake.launches[0].as_secs();
    assert!((1890..1950).contains(&launched), "{launched}");
    let signalled: std::collections::BTreeSet<u32> = fake.signals.iter().map(|(pid, _)| *pid).collect();
    assert_eq!(signalled.into_iter().collect::<Vec<_>>(), [APP, 200, 201]);
    assert!(fake.signals.contains(&(APP, Signal::Kill)), "the soft way did nothing");
    assert!(fake.running(300) && fake.running(301) && fake.running(7));
    let record = restart_record(data.path()).unwrap();
    assert_eq!((record.reason, record.units), (Reason::Froze, vec![unit()]));
}

#[test]
fn a_stopped_app_goes_on_to_quit_and_the_list_is_still_kept() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    save_working(data.path(), &Working { units: vec![unit()] }).unwrap();
    fake.at(100, |fake| fake.state = State::Stopped);
    assert_eq!(run(&mut fake, 3000), End::CleanQuit);
    assert_eq!(fake.launches.len(), 1);
    assert!(!fake.signals.contains(&(APP, Signal::Kill)));
    assert_eq!(restart_record(data.path()).unwrap().units, [unit()]);
}

#[test]
fn a_crashed_app_starts_again_after_a_minute_and_its_orphans_end() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.processes.push(process(200, APP));
    fake.at(100, |fake| fake.processes.push(process(201, 200)));
    fake.at(200, |fake| fake.end(APP));
    assert_eq!(run(&mut fake, 900), End::CleanQuit);
    assert_eq!(fake.launches.len(), 1);
    let at = fake.launches[0].as_secs();
    assert!((250..300).contains(&at), "{at} {:?}", fake.signals);
    assert!(!fake.running(200) && !fake.running(201));
    assert_eq!(restart_record(data.path()).unwrap().reason, Reason::Crashed);
}

fn start_by_the_person(fake: &mut Fake, pid: u32) {
    fake.end(APP);
    fake.processes.push(process(pid, 1));
    std::fs::create_dir_all(fake.data.join("migration")).unwrap();
    std::fs::write(fake.data.join("migration/app.lock"), format!("{pid}\n")).unwrap();
    fake.launches.push(Duration::ZERO);
    fake.next_pid = pid;
    fake.state = State::Works;
    fake.after_unclean = true;
    fake.beat = 0;
    fake.heartbeat(pid);
}

#[test]
fn a_force_quit_and_a_start_by_the_person_get_no_second_copy_and_the_old_children_end() {
    for wait in [0, 30] {
        let data = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(data.path());
        fake.processes.extend([process(200, APP), process(300, 1)]);
        fake.at(100, |fake| fake.state = State::Frozen);
        fake.at(600, |fake| fake.end(APP));
        fake.at(600 + wait, |fake| start_by_the_person(fake, 500));
        assert_eq!(run(&mut fake, 4000), End::CleanQuit);
        assert_eq!(fake.launches.len(), 1, "only the start of the person: {wait}");
        assert!(!fake.running(200) && fake.running(300), "{wait}");
    }
}

#[test]
fn a_number_that_another_process_got_is_not_ended() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.processes.push(process(200, APP));
    fake.at(100, |fake| {
        fake.end(APP);
        fake.end(200);
        fake.processes.push(Process { pid: 200, parent: 1, started: 9999 });
    });
    run(&mut fake, 900);
    assert!(fake.running(200) && fake.signals.is_empty());
}

#[test]
fn a_quit_an_update_and_a_shut_down_are_not_restarted() {
    for (state, os_shutdown) in [("clean", false), ("quitting", false), ("quit_timeout", false), ("running", true)] {
        let data = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(data.path());
        fake.at(100, move |fake| {
            marker(&fake.data, state, os_shutdown);
            fake.end(APP);
        });
        let dir = data.path().to_path_buf();
        assert_eq!(watch(&dir, config(), &mut fake), End::CleanQuit, "{state}");
        assert!(fake.launches.is_empty(), "{state}");
    }
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.at(100, |fake| {
        marker(&fake.data, "quitting", false);
        fake.state = State::Frozen;
    });
    assert_eq!(run(&mut fake, 4000), End::CleanQuit);
    assert!(fake.launches.is_empty());
}

#[test]
fn sleep_is_not_a_freeze() {
    for clock_moves in [false, true] {
        let data = tempfile::tempdir().unwrap();
        let mut fake = Fake::new(data.path());
        fake.at(100, |fake| fake.state = State::Frozen);
        fake.at(1800, move |fake| {
            fake.wall += 8 * 3600 * 1000;
            if clock_moves {
                fake.awake += Duration::from_secs(8 * 3600);
            }
        });
        fake.at(1800 + 8 * 3600 + 25 * 60, |fake| {
            assert!(fake.launches.is_empty(), "no restart before 30 awake minutes after the wake: {:?} {}", fake.launches, fake.elapsed());
        });
        run(&mut fake, 1800 + 8 * 3600 + 40 * 60);
        assert_eq!(fake.launches.len(), 1);
    }
}

#[test]
fn three_restarts_in_two_hours_then_it_stops() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.launch_works = false;
    fake.at(100, |fake| fake.end(APP));
    let dir = data.path().to_path_buf();
    assert_eq!(watch(&dir, config(), &mut fake), End::GaveUp);
    assert_eq!(fake.launches.len(), 3);
    assert!(history(data.path()).gave_up);
}

#[test]
fn a_new_start_by_the_person_is_followed_and_the_switch_off_ends_the_watcher() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.at(100, |fake| fake.end(APP));
    fake.at(130, |fake| {
        fake.processes.push(process(500, 1));
        std::fs::create_dir_all(fake.data.join("migration")).unwrap();
        std::fs::write(fake.data.join("migration/app.lock"), "500\n/socket\n").unwrap();
    });
    fake.at(400, |fake| {
        std::fs::write(fake.data.join("codebot-app-behavior-preference-v1.json"), r#"{"restartAfterCrash":false}"#).unwrap();
    });
    let dir = data.path().to_path_buf();
    assert_eq!(watch(&dir, config(), &mut fake), End::Disabled);
    assert!(fake.launches.is_empty());
}

#[test]
fn there_is_one_watcher_for_a_data_folder() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let first = watcher_lock(one.path()).expect("the first");
    assert!(watcher_lock(one.path()).is_none());
    assert!(watcher_lock(two.path()).is_some(), "another data folder has its own watcher");
    drop(first);
    assert!(watcher_lock(one.path()).is_some(), "a watcher that is gone can start again");
}

#[test]
fn an_app_that_cannot_save_its_heartbeat_is_not_ended() {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    let probe = data.path().join("restart-guard").join("probe.json");
    std::fs::create_dir_all(&probe).unwrap();
    fake.at(100, |fake| fake.state = State::Frozen);
    assert_eq!(run(&mut fake, 5000), End::CleanQuit);
    assert!(fake.launches.is_empty() && fake.signals.is_empty());
}

fn background(data: &Path, on: bool) {
    let settings = serde_json::json!({ "version": 1, "backgroundEngine": on });
    std::fs::write(data.join("codebot-app-behavior-preference-v1.json"), settings.to_string()).unwrap();
}

fn restarted_after(prepare: impl FnOnce(&mut Fake)) -> u64 {
    let data = tempfile::tempdir().unwrap();
    let mut fake = Fake::new(data.path());
    fake.at(100, |fake| fake.state = State::Frozen);
    prepare(&mut fake);
    run(&mut fake, 4000);
    fake.launches.first().expect("a restart").as_secs()
}

#[test]
fn with_the_background_switch_a_frozen_app_starts_again_after_five_minutes() {
    let off = restarted_after(|_| {});
    assert!((1890..1950).contains(&off), "off: {off}");
    let on = restarted_after(|fake| background(&fake.data, true));
    assert!((390..450).contains(&on), "on: {on}");
}

#[test]
fn a_change_of_the_switch_counts_while_the_app_runs() {
    let on = restarted_after(|fake| fake.at(300, |fake| background(&fake.data, true)));
    assert!((390..450).contains(&on), "turned on: {on}");
    let off = restarted_after(|fake| {
        background(&fake.data, true);
        fake.at(300, |fake| background(&fake.data, false));
    });
    assert!((1890..1950).contains(&off), "turned off: {off}");
}

#[test]
fn with_little_free_memory_the_limit_is_fifteen_minutes() {
    let short = restarted_after(|fake| {
        background(&fake.data, true);
        fake.free_memory = Some(7);
    });
    assert!((990..1050).contains(&short), "{short}");
    let unknown = restarted_after(|fake| {
        background(&fake.data, true);
        fake.free_memory = None;
    });
    assert!((390..450).contains(&unknown), "{unknown}");
}

#[test]
fn a_new_process_has_the_long_limit_until_its_first_heartbeat() {
    let data = tempfile::tempdir().unwrap();
    background(data.path(), true);
    let mut fake = Fake::new(data.path());
    fake.at(100, |fake| fake.state = State::Frozen);
    fake.at(150, |fake| start_by_the_person(fake, 500));
    fake.at(150, |fake| fake.state = State::Frozen);
    assert_eq!(run(&mut fake, 4000), End::CleanQuit);
    let restarted = fake.launches[1].as_secs();
    assert!(restarted >= 1900, "a slow start is not ended after five minutes: {restarted}");
}

#[test]
fn sleep_does_not_count_for_the_short_limit() {
    let data = tempfile::tempdir().unwrap();
    background(data.path(), true);
    let mut fake = Fake::new(data.path());
    fake.at(100, |fake| fake.state = State::Frozen);
    fake.at(300, |fake| fake.wall += 8 * 3600 * 1000);
    run(&mut fake, 10 * 3600);
    let restarted = (fake.wall_at_launch.first().expect("a restart") - 1_000_000) / 1000;
    assert!(restarted >= 8 * 3600 + 590, "the count starts again after sleep: {restarted}");
}
