//! The watcher against a computer of the test: its clock, its processes and its signals.
use std::path::Path;
use std::time::Duration;

use codebot_restart_guard::app::{Heartbeat, save_heartbeat, watcher_lock};
use codebot_restart_guard::plan::{Reason, Unit, Working, restart_record, save_working};
use codebot_restart_guard::watch::{Config, End, Process, Signal, World, history, watch};

const APP: u32 = 100;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Works,
    /// Runs, but gives no heartbeat and does not act on a soft signal.
    Frozen,
    /// Stopped by a signal (SIGSTOP): a soft signal waits until it goes on.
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
    /// What happens at a time (seconds of the wall clock).
    events: Vec<(u64, Event)>,
    /// A launched app registers and works; else it dies before it shows itself.
    launch_works: bool,
    next_pid: u32,
    after_unclean: bool,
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
        // A test that does not end by itself.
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
                // A stopped app goes on and then acts on the waiting soft signal: it quits cleanly.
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
    Unit { agent_id: "a".into(), task_id: None, channel: false, waiting: false }
}

/// Runs until the event that quits the app at `until` seconds (or an earlier end of the watcher).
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
    // Child, grandchild and a foreign process with the same program.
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

/// The person force quits the frozen app and starts it again. The app lock names the new process.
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
    // A quit that hangs is the choice of the person, too.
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
    // A clock that stops in sleep, and a clock that does not.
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
        // 25 minutes after the wake: still in the grace time.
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
    // The app is gone; the person starts it again within the minute: its lock names it before it registers.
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
