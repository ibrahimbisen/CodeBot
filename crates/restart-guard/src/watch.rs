use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::{Heartbeat, heartbeat};
use crate::plan::{self, Reason, Restart};
use crate::{file, read, write};

const LONG_STEP: Duration = Duration::from_secs(5 * 60);
const LOW_MEMORY_PERCENT: u64 = 8;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub tick: Duration,
    pub frozen_after: Duration,
    pub frozen_after_background: Duration,
    pub frozen_after_low_memory: Duration,
    pub crash_wait: Duration,
    pub start_wait: Duration,
    pub soft_wait: Duration,
    pub max_restarts: usize,
    pub window: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(10),
            frozen_after: Duration::from_secs(30 * 60),
            frozen_after_background: Duration::from_secs(5 * 60),
            frozen_after_low_memory: Duration::from_secs(15 * 60),
            crash_wait: Duration::from_secs(60),
            start_wait: Duration::from_secs(5 * 60),
            soft_wait: Duration::from_secs(20),
            max_restarts: 3,
            window: Duration::from_secs(2 * 60 * 60),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Terminate,
    Continue,
    Kill,
}

pub trait World {
    fn awake(&self) -> Duration;
    fn wall_ms(&self) -> u64;
    fn sleep(&mut self, time: Duration) -> bool;
    fn own_pid(&self) -> u32;
    fn processes(&mut self) -> Vec<Process>;
    fn signal(&mut self, pid: u32, signal: Signal);
    fn launch(&mut self);
    fn free_memory_percent(&mut self) -> Option<u64>;
    fn log(&mut self, line: &str);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    CleanQuit,
    Disabled,
    GaveUp,
    Stopped,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct History {
    pub restarts: Vec<u64>,
    pub gave_up: bool,
}

pub fn history(data: &Path) -> History {
    read(&file(data, "history.json")).unwrap_or_default()
}

pub fn save_history(data: &Path, history: &History) {
    let _ = write(&file(data, "history.json"), history);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Marker {
    state: String,
    os_shutdown: bool,
}

fn marker_runs(data: &Path) -> Option<bool> {
    let marker: Marker = read(&data.join(crate::RUN_MARKER_FILE))?;
    Some(marker.state == "running" && !marker.os_shutdown)
}

fn lock_holder(data: &Path) -> Option<(u32, u64)> {
    let path = data.join("migration").join("app.lock");
    let written = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
    let written = written.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let pid = std::fs::read_to_string(&path).ok()?.lines().next()?.trim().parse().ok()?;
    Some((pid, written))
}

struct Watch<'a, W> {
    data: PathBuf,
    config: Config,
    world: &'a mut W,
    app: Option<(u32, u64)>,
    beat: u64,
    last_alive_at: u64,
    silent: Duration,
    gone: Duration,
    counts: bool,
    beaten: bool,
    children: HashMap<u32, Child>,
}

#[derive(Clone, Copy)]
struct Child {
    started: u64,
    app: u32,
}

impl<W: World> Watch<'_, W> {
    fn follow(&mut self, heartbeat: Heartbeat) {
        if self.app != Some((heartbeat.pid, heartbeat.process_started)) {
            self.app = Some((heartbeat.pid, heartbeat.process_started));
            self.beat = heartbeat.beat;
            self.beaten = heartbeat.beat > 0;
            self.silent = Duration::ZERO;
            self.gone = Duration::ZERO;
        } else if self.beat != heartbeat.beat && heartbeat.beat > 0 {
            self.beat = heartbeat.beat;
            self.silent = Duration::ZERO;
            self.counts = true;
            self.beaten = true;
        }
        self.last_alive_at = heartbeat.at;
    }

    fn registered(&mut self, heartbeat: &Heartbeat) -> bool {
        self.world.processes().iter().any(|p| p.pid == heartbeat.pid && p.started == heartbeat.process_started)
    }

    fn look(&mut self) -> bool {
        let processes = self.world.processes();
        let own = self.world.own_pid();
        let alive = self.app.is_some_and(|(pid, started)| processes.iter().any(|p| p.pid == pid && p.started == started));
        self.children.retain(|pid, child| processes.iter().any(|p| p.pid == *pid && p.started == child.started));
        let mut parents: Vec<(u32, u32)> = self.children.iter().map(|(pid, child)| (*pid, child.app)).collect();
        parents.extend(self.app.filter(|_| alive).map(|(pid, _)| (pid, pid)));
        while let Some((parent, app)) = parents.pop() {
            for process in processes.iter().filter(|p| p.parent == parent && p.pid != own && parent > 1) {
                if Some((process.pid, process.started)) != self.app && !self.children.contains_key(&process.pid) {
                    self.children.insert(process.pid, Child { started: process.started, app });
                    parents.push((process.pid, app));
                }
            }
        }
        alive
    }

    fn end_children(&mut self, pick: impl Fn(u32) -> bool) {
        self.end_all(|watch| {
            watch.children.iter().filter(|(_, child)| pick(child.app)).map(|(pid, child)| (*pid, child.started)).collect()
        });
        self.children.retain(|_, child| !pick(child.app));
    }

    fn other_start(&mut self) -> Option<Process> {
        let (holder, written) = lock_holder(&self.data)?;
        let old = self.app.map(|(pid, _)| pid);
        self.world.processes().into_iter().find(|p| p.pid == holder && Some(p.pid) != old && p.started <= written)
    }

    fn end_all(&mut self, pick: impl Fn(&Self) -> Vec<(u32, u64)>) {
        let mut left = pick(self);
        for signal in [Signal::Terminate, Signal::Kill] {
            let processes = self.world.processes();
            left.retain(|(pid, started)| processes.iter().any(|p| p.pid == *pid && p.started == *started));
            if left.is_empty() {
                return;
            }
            for (pid, _) in &left {
                self.world.signal(*pid, signal);
                if signal == Signal::Terminate {
                    self.world.signal(*pid, Signal::Continue);
                }
            }
            if signal == Signal::Terminate {
                let start = self.world.awake();
                while self.world.awake().saturating_sub(start) < self.config.soft_wait {
                    if !self.world.sleep(Duration::from_millis(500).min(self.config.soft_wait)) {
                        break;
                    }
                    let processes = self.world.processes();
                    if !left.iter().any(|(pid, started)| processes.iter().any(|p| p.pid == *pid && p.started == *started)) {
                        return;
                    }
                }
            }
        }
    }

    fn restart(&mut self, reason: Reason) -> Option<End> {
        let now = self.world.wall_ms();
        let window = u64::try_from(self.config.window.as_millis()).unwrap_or(u64::MAX);
        let mut history = history(&self.data);
        history.restarts.retain(|at| now.saturating_sub(*at) < window);
        if history.restarts.len() >= self.config.max_restarts {
            history.gave_up = true;
            save_history(&self.data, &history);
            self.world.log("too many restarts; no more automatic restart");
            return Some(End::GaveUp);
        }
        self.world.log(match reason {
            Reason::Froze => "the app gives no heartbeat: it starts again",
            Reason::Crashed => "the app is gone without a quit: it starts again",
        });
        let record = Restart { reason, last_alive_at: self.last_alive_at, units: plan::working(&self.data).units };
        let _ = write(&file(&self.data, "restart.json"), &record);
        self.look();
        self.end_all(|watch| watch.app.into_iter().collect());
        self.look();
        self.end_children(|_| true);
        let started = self.other_start();
        history.restarts.push(now);
        history.gave_up = false;
        save_history(&self.data, &history);
        self.app = None;
        self.children.clear();
        self.silent = Duration::ZERO;
        self.gone = Duration::ZERO;
        self.counts = true;
        self.beaten = false;
        match started {
            Some(found) => self.app = Some((found.pid, found.started)),
            None => self.world.launch(),
        }
        None
    }

    fn frozen(&mut self) -> bool {
        let short = self.beaten && crate::background_enabled(&self.data);
        let limit = if short { self.config.frozen_after_background } else { self.config.frozen_after };
        if !self.counts || self.silent < limit {
            return false;
        }
        !short
            || self.silent >= self.config.frozen_after_low_memory
            || self.world.free_memory_percent().is_none_or(|free| free >= LOW_MEMORY_PERCENT)
    }

    fn run(&mut self) -> End {
        let mut awake = self.world.awake();
        let mut wall = self.world.wall_ms();
        loop {
            if !self.world.sleep(self.config.tick) {
                return End::Stopped;
            }
            let (now_awake, now_wall) = (self.world.awake(), self.world.wall_ms());
            let step = now_awake.saturating_sub(awake);
            let slept = step > LONG_STEP || Duration::from_millis(now_wall.saturating_sub(wall)) > step + Duration::from_secs(60);
            (awake, wall) = (now_awake, now_wall);
            let step = step.min(self.config.tick * 2);
            if !self.data.is_dir() || !crate::enabled(&self.data) {
                return End::Disabled;
            }
            let heartbeat = heartbeat(&self.data);
            if let Some(heartbeat) = heartbeat
                && (self.app.is_some() || self.registered(&heartbeat))
            {
                self.follow(heartbeat);
            }
            let mut alive = self.look();
            if let (Some((pid, _)), Some(heartbeat)) = (self.app, heartbeat)
                && heartbeat.pid == pid
                && self.children.values().any(|child| child.app != pid)
            {
                if heartbeat.after_unclean {
                    self.end_children(|app| app != pid);
                } else {
                    self.children.retain(|_, child| child.app == pid);
                }
            }
            if !alive && let Some(found) = self.other_start() {
                self.app = Some((found.pid, found.started));
                self.beat = u64::MAX;
                self.beaten = false;
                self.gone = Duration::ZERO;
                alive = true;
            }
            let runs = marker_runs(&self.data);
            if !alive {
                if runs != Some(true) {
                    return End::CleanQuit;
                }
                self.end_children(|_| true);
                self.gone += step;
                let wait = if self.app.is_some() { self.config.crash_wait } else { self.config.start_wait };
                if self.gone >= wait
                    && let Some(end) = self.restart(Reason::Crashed)
                {
                    return end;
                }
                continue;
            }
            self.gone = Duration::ZERO;
            if slept || runs == Some(false) {
                self.silent = Duration::ZERO;
                continue;
            }
            self.silent += step;
            if !self.frozen() {
                continue;
            }
            if write(&file(&self.data, "probe.json"), &now_wall).is_err() {
                self.world.log("no file can be saved, so a missing heartbeat tells nothing");
                self.silent = Duration::ZERO;
                continue;
            }
            if let Some(end) = self.restart(Reason::Froze) {
                return end;
            }
        }
    }
}

pub fn watch(data: &Path, config: Config, world: &mut impl World) -> End {
    let mut watch = Watch {
        data: data.to_path_buf(),
        config,
        world,
        app: None,
        beat: 0,
        last_alive_at: crate::now_ms(),
        silent: Duration::ZERO,
        gone: Duration::ZERO,
        counts: false,
        beaten: false,
        children: HashMap::new(),
    };
    if let Some(heartbeat) = heartbeat(data) {
        watch.counts = heartbeat.beat > 0;
        watch.follow(heartbeat);
    }
    watch.run()
}
