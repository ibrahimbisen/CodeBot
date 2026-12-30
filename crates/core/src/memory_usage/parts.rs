use codebot_agent_host::agent_processes::{AgentProcess, DevServerProcess};
use codebot_os::memory::ProcessMemory;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    App,
    Windows,
    Graphics,
    Browser,
    Agent(String),
    SharedAgents,
    DevServers,
    Servers,
    Other,
}

const AGENT_PREFIX: &str = "agent:";

impl Part {
    pub fn id(&self) -> String {
        match self {
            Part::Agent(agent) => format!("{AGENT_PREFIX}{agent}"),
            part => part.kind().to_string(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Part::App => "app",
            Part::Windows => "windows",
            Part::Graphics => "graphics",
            Part::Browser => "browser",
            Part::Agent(_) => "agent",
            Part::SharedAgents => "shared-agents",
            Part::DevServers => "dev-servers",
            Part::Servers => "servers",
            Part::Other => "other",
        }
    }

    pub fn follows_the_user(&self) -> bool {
        matches!(self, Part::App | Part::Windows | Part::Graphics | Part::Browser)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Main,
    Tools,
    DevServer,
}

impl Role {
    pub fn kind(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Tools => "tools",
            Role::DevServer => "dev-server",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebProcesses {
    pub pages: HashSet<u32>,
    pub graphics: Option<u32>,
    pub network: Option<u32>,
}

impl WebProcesses {
    pub fn all(&self) -> HashSet<u32> {
        self.pages.iter().copied().chain(self.graphics).chain(self.network).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub root: u32,
    pub web: Option<WebProcesses>,
    pub agents: Vec<AgentProcess>,
    pub dev_servers: Vec<DevServerProcess>,
}

pub type Place = (Part, Role);
pub type Places = HashMap<(u32, u64), Place>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Amount {
    pub bytes: u64,
    pub processes: u32,
}

impl Amount {
    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.processes += 1;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PartUsage {
    pub total: Amount,
    pub roles: BTreeMap<Role, Amount>,
    pub programs: BTreeMap<String, Amount>,
    pub agents: BTreeSet<String>,
    pub largest: u64,
    pub largest_role: Option<Role>,
}

impl PartUsage {
    pub fn own_bytes(&self) -> u64 {
        let started = [Role::Tools, Role::DevServer].iter().filter_map(|role| self.roles.get(role));
        self.total.bytes - started.map(|amount| amount.bytes).sum::<u64>()
    }
}

pub type Usage = BTreeMap<Part, PartUsage>;

const BROWSERS: [&str; 7] =
    ["google chrome", "brave browser", "chromium", "microsoft edge", "chrome", "msedge", "brave"];
const PROVIDERS: [&str; 14] = [
    "claude", "codex", "opencode", "grok", "gemini", "cursor-agent", "cline", "kimi", "devin", "copilot", "vibe",
    "hermes", "pi", "muse",
];

struct Splitter<'a> {
    processes: HashMap<u32, &'a ProcessMemory>,
    facts: &'a Facts,
    previous: &'a Places,
    own_name: String,
    agents: HashMap<u32, Place>,
    dev_servers: HashMap<u32, Place>,
    found: HashMap<u32, Place>,
}

fn program(name: &str) -> String {
    let name = name.to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

fn agent_place(process: &AgentProcess) -> Place {
    let mut agents = process.agents.iter();
    match (agents.next(), agents.next()) {
        (Some(agent), None) => (Part::Agent(agent.clone()), Role::Main),
        _ => (Part::SharedAgents, Role::Main),
    }
}

fn dev_server_place(process: &DevServerProcess) -> Place {
    match &process.agent {
        Some(agent) => (Part::Agent(agent.clone()), Role::DevServer),
        None => (Part::DevServers, Role::Main),
    }
}

impl Splitter<'_> {
    fn web_place(&self, process: &ProcessMemory) -> Option<Place> {
        let name = program(&process.name);
        if name == "mtlcompilerservice" {
            return Some((Part::Graphics, Role::Main));
        }
        let engine = name.strip_prefix("com.apple.").unwrap_or(&name);
        if !engine.starts_with("webkit") && engine != "msedgewebview2" {
            return None;
        }
        let by_name = if engine.contains("gpu") { Part::Graphics } else { Part::Windows };
        let part = match &self.facts.web {
            None => by_name,
            Some(web) if web.graphics == Some(process.pid) => Part::Graphics,
            Some(web) if web.network == Some(process.pid) || web.pages.contains(&process.pid) => Part::Windows,
            Some(_) => Part::Other,
        };
        Some((part, Role::Main))
    }

    fn own(&self, process: &ProcessMemory) -> Option<Place> {
        if process.pid == self.facts.root {
            return Some((Part::App, Role::Main));
        }
        if let Some(place) = self.agents.get(&process.pid).or_else(|| self.dev_servers.get(&process.pid)) {
            return Some(place.clone());
        }
        self.web_place(process)
    }

    fn child_of_the_app(&self, process: &ProcessMemory) -> Place {
        let name = program(&process.name);
        let part = if BROWSERS.contains(&name.as_str()) {
            Part::Browser
        } else if name == self.own_name {
            Part::Servers
        } else if PROVIDERS.contains(&name.as_str()) {
            Part::SharedAgents
        } else {
            Part::Other
        };
        (part, Role::Main)
    }

    fn place(&mut self, pid: u32) -> Place {
        let mut chain = Vec::new();
        let mut next = pid;
        let place = loop {
            if let Some(place) = self.found.get(&next) {
                break place.clone();
            }
            let Some(process) = self.processes.get(&next).copied().filter(|_| !chain.contains(&next)) else {
                break (Part::Other, Role::Main);
            };
            let direct = self.own(process).or_else(|| {
                if process.parent == self.facts.root {
                    Some(self.child_of_the_app(process))
                } else if self.processes.contains_key(&process.parent) {
                    None
                } else {
                    let before = self.previous.get(&(process.pid, process.started)).cloned();
                    Some(before.unwrap_or((Part::Other, Role::Main)))
                }
            });
            if let Some(place) = direct {
                self.found.insert(next, place.clone());
                break place;
            }
            chain.push(next);
            next = process.parent;
        };
        let inherited = match place {
            (part @ (Part::Agent(_) | Part::SharedAgents), Role::Main) if !chain.is_empty() => (part, Role::Tools),
            place => place,
        };
        for pid in chain {
            self.found.insert(pid, inherited.clone());
        }
        self.found.get(&pid).cloned().unwrap_or(inherited)
    }
}

pub fn split(processes: &[ProcessMemory], facts: &Facts, previous: &Places) -> (Usage, Places) {
    let by_pid: HashMap<u32, &ProcessMemory> = processes.iter().map(|process| (process.pid, process)).collect();
    let mut places = Splitter {
        own_name: by_pid.get(&facts.root).map(|process| program(&process.name)).unwrap_or_default(),
        processes: by_pid,
        facts,
        previous,
        agents: facts.agents.iter().map(|process| (process.pid, agent_place(process))).collect(),
        dev_servers: facts.dev_servers.iter().map(|process| (process.pid, dev_server_place(process))).collect(),
        found: HashMap::new(),
    };
    let mut usage = Usage::new();
    let mut now = Places::new();
    for process in processes {
        let (part, role) = places.place(process.pid);
        let entry = usage.entry(part.clone()).or_default();
        entry.total.add(process.bytes);
        if role != Role::Tools && process.bytes > entry.largest {
            (entry.largest, entry.largest_role) = (process.bytes, Some(role));
        }
        entry.roles.entry(role).or_default().add(process.bytes);
        entry.programs.entry(process.name.clone()).or_default().add(process.bytes);
        if let Some(agent) = facts.agents.iter().find(|agent| agent.pid == process.pid) {
            entry.agents.extend(agent.agents.iter().cloned());
        }
        if let Part::Agent(agent) = &part {
            entry.agents.insert(agent.clone());
        }
        now.insert((process.pid, process.started), (part, role));
    }
    (usage, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: u32 = 100;

    fn process(pid: u32, parent: u32, name: &str, bytes: u64) -> ProcessMemory {
        ProcessMemory { pid, parent, started: u64::from(pid), name: name.into(), bytes }
    }

    fn agent(pid: u32, agents: &[&str]) -> AgentProcess {
        AgentProcess { pid, provider: "claude".into(), agents: agents.iter().map(ToString::to_string).collect() }
    }

    fn part(usage: &Usage, part: Part) -> u64 {
        usage.get(&part).map_or(0, |part| part.total.bytes)
    }

    #[test]
    fn each_process_counts_once_in_the_part_that_started_it() {
        let processes = [
            process(APP, 1, "codebot-tauri-shell", 1),
            process(200, 1, "com.apple.WebKit.WebContent", 2),
            process(201, 1, "com.apple.WebKit.GPU", 4),
            process(202, 1, "com.apple.WebKit.Networking", 8),
            process(203, 1, "com.apple.WebKit.WebContent", 16),
            process(300, APP, "claude", 32),
            process(301, 300, "zsh", 64),
            process(302, 301, "cargo", 128),
            process(310, APP, "sh", 256),
            process(311, 310, "node", 512),
            process(320, APP, "Google Chrome", 1_024),
            process(321, 320, "Google Chrome Helper", 2_048),
            process(330, APP, "codebot-tauri-shell", 4_096),
            process(340, APP, "claude", 8_192),
            process(350, APP, "codex", 16_384),
            process(360, APP, "velmd", 32_768),
        ];
        let facts = Facts {
            root: APP,
            web: Some(WebProcesses { pages: HashSet::from([200]), graphics: Some(201), network: Some(202) }),
            agents: vec![agent(300, &["a"]), agent(350, &["a", "b"])],
            dev_servers: vec![DevServerProcess { pid: 310, agent: Some("a".into()) }],
        };
        let (usage, _) = split(&processes, &facts, &Places::new());
        assert_eq!(part(&usage, Part::App), 1);
        assert_eq!(part(&usage, Part::Windows), 2 + 8);
        assert_eq!(part(&usage, Part::Graphics), 4);
        assert_eq!(part(&usage, Part::Browser), 1_024 + 2_048);
        assert_eq!(part(&usage, Part::Servers), 4_096);
        assert_eq!(part(&usage, Part::SharedAgents), 8_192 + 16_384);
        assert_eq!(part(&usage, Part::Other), 16 + 32_768);
        let own = &usage[&Part::Agent("a".into())];
        assert_eq!(own.roles[&Role::Main].bytes, 32);
        assert_eq!(own.roles[&Role::Tools].bytes, 64 + 128);
        assert_eq!(own.roles[&Role::DevServer].bytes, 256 + 512);
        assert_eq!(own.own_bytes(), 32, "a dev server that grows is not the agent that grows");
        assert_eq!((own.largest, own.largest_role), (512, Some(Role::DevServer)));
        assert_eq!(usage[&Part::SharedAgents].agents.len(), 2);
        let total: u64 = usage.values().map(|part| part.total.bytes).sum();
        assert_eq!(total, processes.iter().map(|process| process.bytes).sum::<u64>());
    }

    #[test]
    fn a_process_that_outlives_its_parent_stays_with_its_agent() {
        let facts = Facts { root: APP, agents: vec![agent(300, &["a"])], ..Facts::default() };
        let before = [process(APP, 1, "app", 1), process(300, APP, "claude", 1), process(301, 300, "node", 10)];
        let (_, places) = split(&before, &facts, &Places::new());
        let after = [process(APP, 1, "app", 1), process(301, 1, "node", 10), process(302, 301, "esbuild", 5)];
        let (usage, _) = split(&after, &facts, &places);
        assert_eq!(usage[&Part::Agent("a".into())].roles[&Role::Tools].bytes, 15);
        let mut reused = after[1].clone();
        reused.started += 1;
        let (usage, _) = split(&[reused], &facts, &places);
        assert_eq!(part(&usage, Part::Other), 10);
    }

    #[test]
    fn a_loop_of_parents_ends() {
        let facts = Facts { root: APP, ..Facts::default() };
        let (usage, _) = split(&[process(5, 6, "a", 1), process(6, 5, "b", 1)], &facts, &Places::new());
        assert_eq!(part(&usage, Part::Other), 2);
    }
}
