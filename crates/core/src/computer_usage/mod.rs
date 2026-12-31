mod divide;
mod owners;

use crate::channels::Context;
use crate::memory_usage::MemoryUsage;
use crate::memory_usage::parts::{Facts, Places};
use codebot_agent_host::AgentHost;
use codebot_agent_host::background_processes::{ProcessAgent, agent_process_marker};
use codebot_app_services::AgentService;
use codebot_host::api_routes::machine_usage::{ComputerUse, Division, TeamMachineUsage, UsedBy, Viewer, usage_for};
use codebot_host::ports::BoxFuture;
use codebot_os::machine::{CpuShare, MachineSampler, MemoryReading, read_memory};
use codebot_os::process_use::{Origin, ProcessReader, ProcessUse, origins};
use divide::{Shares, TooMuch, divide, share_of_all_cores, smooth, spent_nanos, without_traces};
use owners::{Owners, System, Workspaces};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SAME_ANSWER: Duration = Duration::from_secs(2);
const FIRST_SPAN: Duration = Duration::from_millis(1_050);
const LONGEST_SPAN: Duration = Duration::from_secs(30);
const WHOLE_COMPUTER: f64 = 0.99;

struct Read {
    at: Instant,
    at_ms: u64,
    processes: Vec<ProcessUse>,
}

#[derive(Default)]
struct Tracker {
    reader: ProcessReader,
    owners: Owners,
    last: Option<Read>,
    shown: Option<ComputerUse>,
}

struct Machine {
    cpu: CpuShare,
    memory: Option<MemoryReading>,
    computer_bytes: u64,
}

struct ThisComputer {
    root: u32,
}

impl System for ThisComputer {
    fn belongs_to_app(&self, pid: u32) -> bool {
        codebot_os::memory::belongs_to(pid, self.root)
    }

    fn origins(&self, pids: &[u32]) -> HashMap<u32, Origin> {
        let (name, value) = agent_process_marker();
        origins(pids, &format!("{name}={value}"))
    }
}

pub struct ComputerUsage {
    host: Arc<AgentHost>,
    memory: Arc<MemoryUsage>,
    machine: MachineSampler,
    tracker: Arc<Mutex<Tracker>>,
    answer: tokio::sync::Mutex<Option<(Instant, Arc<ComputerUse>)>>,
}

pub fn shared(context: &Context) -> Arc<ComputerUsage> {
    context.shared(|context| ComputerUsage {
        host: crate::channels::agent::host(context),
        memory: crate::memory_usage::shared(context),
        machine: MachineSampler::new(context.user_data.clone()),
        tracker: Arc::default(),
        answer: tokio::sync::Mutex::default(),
    })
}

fn read(reader: &mut ProcessReader) -> Read {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let at_ms = u64::try_from(since.as_millis()).unwrap_or(u64::MAX);
    Read { at: Instant::now(), at_ms, processes: reader.read() }
}

fn grouped(
    processes: &[ProcessUse],
    owners: &HashMap<u32, UsedBy>,
    share: impl Fn(&ProcessUse) -> f64,
) -> (Shares, BTreeMap<String, f64>) {
    let (mut known, mut programs) = (Shares::new(), BTreeMap::new());
    for process in processes {
        let share = share(process);
        match owners.get(&process.pid) {
            Some(owner) => *known.entry(owner.clone()).or_default() += share,
            None => *programs.entry(program_name(&process.name)).or_default() += share,
        }
    }
    (known, programs)
}

fn program_name(name: &str) -> String {
    let name = name.strip_suffix(".exe").unwrap_or(name);
    name.split(" Helper").next().filter(|name| !name.is_empty()).unwrap_or(name).to_owned()
}

fn division(known: Shares, programs: BTreeMap<String, f64>, used: f64, too_much: TooMuch, limited: bool) -> Division {
    let others = if limited { 0.0 } else { programs.values().sum::<f64>() };
    let parts = divide(known, others, used, too_much);
    let rest = parts.get(&UsedBy::Rest).copied().unwrap_or(0.0);
    let fit = if others > rest { rest / others } else { 1.0 };
    let programs =
        if limited { BTreeMap::new() } else { programs.into_iter().map(|(name, share)| (name, share * fit)).collect() };
    Division { parts, programs }
}

fn smoothed(last: Option<&Division>, now: Division, elapsed: Duration) -> Division {
    let Some(last) = last else { return now };
    let mut programs = smooth(&last.programs, &now.programs, elapsed);
    programs.retain(|_, share| *share > 0.000_1);
    Division { parts: without_traces(smooth(&last.parts, &now.parts, elapsed)), programs }
}

impl Tracker {
    fn start(&mut self) {
        self.last = Some(read(&mut self.reader));
        self.shown = None;
    }

    fn sample(
        &mut self,
        machine: &Machine,
        facts: &Facts,
        earlier: Places,
        workspaces: impl FnOnce() -> Workspaces,
        system: &impl System,
    ) -> ComputerUse {
        let now = read(&mut self.reader);
        self.add(now, machine, facts, earlier, workspaces, system)
    }

    fn add(
        &mut self,
        now: Read,
        machine: &Machine,
        facts: &Facts,
        earlier: Places,
        workspaces: impl FnOnce() -> Workspaces,
        system: &impl System,
    ) -> ComputerUse {
        let owners = self.owners.assign(&now.processes, facts, earlier, workspaces, system);
        let shown = self.shown.take();
        let elapsed = self.last.as_ref().map(|last| now.at.duration_since(last.at)).unwrap_or_default();
        let cpu = self.last.as_ref().zip(machine.cpu.share).map(|(last, used)| {
            let spent = spent_nanos(&last.processes, last.at_ms, &now.processes);
            let (known, programs) = grouped(&now.processes, &owners, |process| {
                share_of_all_cores(spent.get(&process.pid).copied().unwrap_or(0), elapsed, machine.cpu.cores)
            });
            division(known, programs, used, TooMuch::RaisesUsed, machine.cpu.limited)
        });
        let memory = machine.memory.filter(|memory| memory.total_bytes > 0).map(|memory| {
            let total = memory.total_bytes as f64;
            let limited = total < machine.computer_bytes as f64 * WHOLE_COMPUTER;
            let (known, programs) = grouped(&now.processes, &owners, |process| process.bytes as f64 / total);
            let used = 1.0 - memory.available_bytes as f64 / total;
            division(known, programs, used, TooMuch::Shrinks, limited)
        });
        let shown_cpu = shown.as_ref().and_then(|shown| shown.cpu.as_ref());
        let shown_memory = shown.as_ref().and_then(|shown| shown.memory.as_ref());
        let usage = ComputerUse {
            cpu: cpu.map(|cpu| smoothed(shown_cpu, cpu, elapsed)),
            memory: memory.map(|memory| smoothed(shown_memory, memory, elapsed)),
            memory_total_bytes: machine.memory.map(|memory| memory.total_bytes),
        };
        self.last = Some(now);
        self.shown = Some(usage.clone());
        usage
    }
}

impl ComputerUsage {
    async fn with_tracker<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Tracker) -> T + Send + 'static,
    ) -> Option<T> {
        let tracker = Arc::clone(&self.tracker);
        let done = tokio::task::spawn_blocking(move || {
            let mut tracker = tracker.lock().unwrap_or_else(PoisonError::into_inner);
            work(&mut tracker)
        });
        done.await.inspect_err(|error| tracing::debug!(%error, "A sample of the computer use failed.")).ok()
    }

    async fn agents(&self) -> Vec<Value> {
        AgentService::list_agents(self.host.as_ref()).await.unwrap_or_default()
    }

    pub async fn read(&self) -> Option<Arc<ComputerUse>> {
        let mut answer = self.answer.lock().await;
        if let Some((at, usage)) = answer.as_ref()
            && at.elapsed() < SAME_ANSWER
        {
            return Some(Arc::clone(usage));
        }
        if answer.take().is_none_or(|(at, _)| at.elapsed() > LONGEST_SPAN) {
            self.machine.start_cpu_share().await;
            self.with_tracker(Tracker::start).await?;
            tokio::time::sleep(FIRST_SPAN).await;
        }
        let facts = self.memory.facts().await;
        let earlier = self.memory.places();
        let agents: Vec<ProcessAgent> = self.agents().await.iter().filter_map(ProcessAgent::from_summary).collect();
        let (cpu, memory) = tokio::join!(self.machine.cpu_share(), read_memory());
        let usage = self
            .with_tracker(move |tracker| {
                let machine =
                    Machine { cpu, memory, computer_bytes: codebot_os::resource::system_memory().total_bytes };
                let workspaces = || Workspaces(agents.into_iter().map(real_workspace).collect());
                tracker.sample(&machine, &facts, earlier, workspaces, &ThisComputer { root: facts.root })
            })
            .await?;
        let usage = Arc::new(usage);
        *answer = Some((Instant::now(), Arc::clone(&usage)));
        Some(usage)
    }

    pub async fn read_for_owner(&self) -> Value {
        let Some(usage) = self.read().await else { return Value::Null };
        let agents = self.agents().await;
        usage_for(&usage, &Viewer { admin: true, agents: agents.iter().collect() })
    }
}

fn real_workspace(agent: ProcessAgent) -> (String, PathBuf) {
    let folder = PathBuf::from(&agent.workspace_path);
    (agent.id, folder.canonicalize().unwrap_or(folder))
}

impl TeamMachineUsage for ComputerUsage {
    fn usage(&self) -> BoxFuture<'_, Option<Arc<ComputerUse>>> {
        Box::pin(self.read())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_agent_host::agent_processes::AgentProcess;

    const APP: u32 = 100;
    const SECOND: u64 = 1_000_000_000;

    struct Nothing;

    impl System for Nothing {
        fn belongs_to_app(&self, _: u32) -> bool {
            false
        }
        fn origins(&self, _: &[u32]) -> HashMap<u32, Origin> {
            HashMap::new()
        }
    }

    fn process(pid: u32, parent: u32, name: &str, seconds: u64, bytes: u64) -> ProcessUse {
        ProcessUse {
            pid,
            parent,
            started: 1_000,
            name: name.into(),
            cpu_nanos: seconds * SECOND,
            ended_children_nanos: 0,
            bytes,
        }
    }

    fn machine(share: f64, cores: f64) -> Machine {
        Machine {
            cpu: CpuShare { share: Some(share), cores, limited: false },
            memory: Some(MemoryReading { available_bytes: 40, total_bytes: 100 }),
            computer_bytes: 100,
        }
    }

    fn facts() -> Facts {
        let agent = |pid: u32, id: &str| AgentProcess {
            pid,
            provider: "claude".into(),
            agents: std::iter::once(id.to_string()).collect(),
        };
        Facts { root: APP, agents: vec![agent(200, "a"), agent(300, "b")], ..Facts::default() }
    }

    fn close(share: Option<&f64>, expected: f64) -> bool {
        share.is_some_and(|share| (share - expected).abs() < 1e-6)
    }

    fn sampled(tracker: &mut Tracker, at: Instant, processes: Vec<ProcessUse>, machine: &Machine) -> ComputerUse {
        let now = Read { at, at_ms: 100_000, processes };
        tracker.add(now, machine, &facts(), Places::new(), Workspaces::default, &Nothing)
    }

    #[test]
    fn two_reads_give_the_parts_of_the_whole_computer() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        let first = vec![
            process(APP, 1, "codebot", 50, 5),
            process(200, APP, "claude", 10, 10),
            process(201, 200, "cargo", 0, 10),
            process(300, APP, "claude", 90, 5),
            process(400, 1, "Safari", 900, 10),
            process(401, 400, "Safari Helper (GPU)", 9, 5),
        ];
        let waiting = sampled(&mut tracker, start, first, &machine(0.5, 8.0));
        assert_eq!(waiting.cpu, None, "one read has no use of the processor yet");
        let mut second = vec![
            process(APP, 1, "codebot", 52, 5),
            process(200, APP, "claude", 11, 10),
            process(300, APP, "claude", 90, 5),
            process(400, 1, "Safari", 904, 10),
            process(401, 400, "Safari Helper (GPU)", 13, 5),
        ];
        second[1].ended_children_nanos = 15 * SECOND;
        let usage = sampled(&mut tracker, start + Duration::from_secs(5), second, &machine(0.8, 8.0));
        let cpu = usage.cpu.expect("the processor");
        assert!(close(cpu.parts.get(&UsedBy::Agent("a".into())), 0.4), "{cpu:?}");
        assert!(close(cpu.parts.get(&UsedBy::App), 0.05));
        assert!(close(cpu.parts.get(&UsedBy::Rest), 0.35));
        assert!(close(cpu.parts.get(&UsedBy::Free), 0.2));
        assert!(close(cpu.programs.get("Safari"), 0.2), "{:?}", cpu.programs);
        assert!((cpu.parts.values().sum::<f64>() - 1.0).abs() < 1e-9);
        let memory = usage.memory.expect("the memory");
        assert!((memory.parts.values().sum::<f64>() - 1.0).abs() < 1e-9);
        assert!(close(memory.parts.get(&UsedBy::Agent("b".into())), 0.05));
        assert!(close(memory.parts.get(&UsedBy::Free), 0.4));
    }

    #[test]
    fn a_unit_with_a_limit_names_no_program_of_the_computer() {
        let start = Instant::now();
        let mut tracker = Tracker::default();
        let mut limited = machine(0.9, 2.0);
        limited.cpu.limited = true;
        limited.computer_bytes = 1_000;
        let read = |seconds| vec![process(APP, 1, "codebot", seconds, 5), process(400, 1, "database", seconds * 9, 90)];
        sampled(&mut tracker, start, read(0), &limited);
        let usage = sampled(&mut tracker, start + Duration::from_secs(5), read(5), &limited);
        for division in [usage.cpu.expect("the processor"), usage.memory.expect("the memory")] {
            assert!(division.programs.is_empty());
            assert!((division.parts.values().sum::<f64>() - 1.0).abs() < 1e-9);
        }
    }

    #[test]
    fn the_name_of_a_helper_is_the_name_of_its_program() {
        assert_eq!(program_name("Google Chrome Helper (Renderer)"), "Google Chrome");
        assert_eq!(program_name("chrome.exe"), "chrome");
        assert_eq!(program_name("node"), "node");
        assert_eq!(program_name(" Helper"), " Helper");
    }
}
