use crate::memory_usage::parts::{self, Facts, Part, Places, Role, WebProcesses};
use codebot_host::api_routes::machine_usage::UsedBy;
use codebot_os::memory::ProcessMemory;
use codebot_os::process_use::{Origin, ProcessUse};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub type Key = (u32, u64);

#[derive(Debug, Clone, Default)]
pub struct Workspaces(pub Vec<(String, PathBuf)>);

impl Workspaces {
    fn agent_of(&self, folder: &Path) -> Option<String> {
        self.0
            .iter()
            .filter(|(_, workspace)| !workspace.as_os_str().is_empty() && folder.starts_with(workspace))
            .max_by_key(|(_, workspace)| workspace.components().count())
            .map(|(agent, _)| agent.clone())
    }
}

#[derive(Default)]
pub struct Owners {
    places: Places,
    used_by: HashMap<Key, UsedBy>,
    checked: HashMap<Key, Option<String>>,
}

pub trait System {
    fn belongs_to_app(&self, pid: u32) -> bool;
    fn origins(&self, pids: &[u32]) -> HashMap<u32, Origin>;
}

fn program(name: &str) -> &str {
    name.strip_suffix(".exe").unwrap_or(name)
}

fn of_agent(places: &Places, key: Key) -> bool {
    matches!(places.get(&key), Some((Part::Agent(_) | Part::SharedAgents, _)))
}

fn takes_orphans(process: Option<&ProcessUse>) -> bool {
    process.is_none_or(|process| process.pid <= 1 || matches!(process.name.as_str(), "systemd" | "init" | "launchd"))
}

fn with_children(processes: &[ProcessUse], mut members: HashSet<u32>) -> HashSet<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in processes {
        children.entry(process.parent).or_default().push(process.pid);
    }
    let mut open: Vec<u32> = members.iter().copied().collect();
    while let Some(pid) = open.pop() {
        for child in children.get(&pid).into_iter().flatten() {
            if members.insert(*child) {
                open.push(*child);
            }
        }
    }
    members
}

impl Owners {
    pub fn assign(
        &mut self,
        processes: &[ProcessUse],
        facts: &Facts,
        earlier: Places,
        workspaces: impl FnOnce() -> Workspaces,
        system: &impl System,
    ) -> HashMap<u32, UsedBy> {
        let by_pid: HashMap<u32, &ProcessUse> = processes.iter().map(|process| (process.pid, process)).collect();
        let mut places = earlier;
        places.extend(self.places.drain());
        let own_name = by_pid.get(&facts.root).map(|process| program(&process.name));
        let web = facts.web.as_ref().map(WebProcesses::all).unwrap_or_default();
        let known = processes.iter().filter(|process| {
            process.pid == facts.root
                || web.contains(&process.pid)
                || places.contains_key(&process.key())
                || own_name == Some(program(&process.name))
                || facts.agents.iter().any(|agent| agent.pid == process.pid)
                || facts.dev_servers.iter().any(|server| server.pid == process.pid)
                || system.belongs_to_app(process.pid)
        });
        let mut members = with_children(processes, known.map(|process| process.pid).collect());

        let agents_of: HashMap<u32, &BTreeSet<String>> =
            facts.agents.iter().map(|agent| (agent.pid, &agent.agents)).collect();
        let shared = |pid: u32| agents_of.get(&pid).is_some_and(|agents| agents.len() > 1);
        let unknown: Vec<&ProcessUse> = processes
            .iter()
            .filter(|process| !self.checked.contains_key(&process.key()) && !agents_of.contains_key(&process.pid))
            .filter(|process| {
                if members.contains(&process.pid) {
                    let left_behind = process.pid != facts.root && !members.contains(&process.parent);
                    return shared(process.parent) || (left_behind && !of_agent(&places, process.key()));
                }
                process.pid > 1 && takes_orphans(by_pid.get(&process.parent).copied())
            })
            .collect();
        if !unknown.is_empty() {
            let origins = system.origins(&unknown.iter().map(|process| process.pid).collect::<Vec<_>>());
            let workspaces = workspaces();
            let mut left_behind = HashSet::new();
            for process in unknown {
                let origin = origins.get(&process.pid).cloned().unwrap_or_default();
                let of_app = members.contains(&process.pid);
                let agent =
                    origin.folder.filter(|_| of_app || origin.marked).and_then(|folder| workspaces.agent_of(&folder));
                if !shared(process.parent) {
                    let part = agent.clone().map(Part::Agent).or_else(|| origin.marked.then_some(Part::SharedAgents));
                    if let Some(part) = part {
                        places.insert(process.key(), (part, Role::Tools));
                        left_behind.insert(process.pid);
                    }
                }
                self.checked.insert(process.key(), agent);
            }
            members.extend(with_children(processes, left_behind));
        }

        let own: Vec<ProcessMemory> = processes
            .iter()
            .filter(|process| members.contains(&process.pid))
            .map(|process| ProcessMemory {
                pid: process.pid,
                parent: if process.parent == facts.root && of_agent(&places, process.key()) {
                    0
                } else {
                    process.parent
                },
                started: process.started,
                name: process.name.clone(),
                bytes: process.bytes,
            })
            .collect();
        let (_, places) = parts::split(&own, facts, &places);
        let own_by_pid: HashMap<u32, &ProcessMemory> = own.iter().map(|process| (process.pid, process)).collect();
        let found: HashMap<u32, UsedBy> = own
            .iter()
            .map(|process| {
                let used_by = match places.get(&(process.pid, process.started)) {
                    Some((Part::Agent(agent), _)) => UsedBy::Agent(agent.clone()),
                    Some((Part::SharedAgents, _)) => self.user_of_shared(process, facts.root, &own_by_pid, &agents_of),
                    _ => UsedBy::App,
                };
                (process.pid, used_by)
            })
            .collect();
        self.used_by =
            own.iter().map(|process| ((process.pid, process.started), found[&process.pid].clone())).collect();
        let living: HashSet<Key> = processes.iter().map(ProcessUse::key).collect();
        self.checked.retain(|key, _| living.contains(key));
        self.places = places;
        found
    }

    fn user_of_shared(
        &self,
        process: &ProcessMemory,
        root: u32,
        own: &HashMap<u32, &ProcessMemory>,
        agents_of: &HashMap<u32, &BTreeSet<String>>,
    ) -> UsedBy {
        let mut process = process;
        for _ in 0..own.len() {
            let key = (process.pid, process.started);
            if let Some(agents) = agents_of.get(&process.pid) {
                return if agents.is_empty() { UsedBy::App } else { UsedBy::Shared((*agents).clone()) };
            }
            if let Some(Some(agent)) = self.checked.get(&key) {
                return UsedBy::Agent(agent.clone());
            }
            match own.get(&process.parent).copied() {
                Some(parent) if parent.pid != root => process = parent,
                parent => {
                    let unknown = if parent.is_some() { UsedBy::App } else { UsedBy::Shared(BTreeSet::new()) };
                    return self.used_by.get(&key).cloned().unwrap_or(unknown);
                }
            }
        }
        UsedBy::Shared(BTreeSet::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_agent_host::agent_processes::{AgentProcess, DevServerProcess};
    use std::cell::RefCell;

    const APP: u32 = 100;

    #[derive(Default)]
    struct Computer {
        responsible: HashSet<u32>,
        origins: HashMap<u32, Origin>,
        asked: RefCell<Vec<u32>>,
    }

    impl System for Computer {
        fn belongs_to_app(&self, pid: u32) -> bool {
            self.responsible.contains(&pid)
        }
        fn origins(&self, pids: &[u32]) -> HashMap<u32, Origin> {
            self.asked.borrow_mut().extend(pids);
            pids.iter().filter_map(|pid| Some((*pid, self.origins.get(pid)?.clone()))).collect()
        }
    }

    fn process(pid: u32, parent: u32, name: &str) -> ProcessUse {
        ProcessUse {
            pid,
            parent,
            started: u64::from(pid),
            name: name.into(),
            cpu_nanos: 0,
            ended_children_nanos: 0,
            bytes: 1,
        }
    }

    fn origin(marked: bool, folder: &str) -> Origin {
        Origin { marked, folder: Some(folder.into()) }
    }

    fn facts(agents: &[(u32, &[&str])]) -> Facts {
        let agents = agents.iter().map(|(pid, agents)| AgentProcess {
            pid: *pid,
            provider: "claude".into(),
            agents: agents.iter().map(ToString::to_string).collect(),
        });
        Facts { root: APP, agents: agents.collect(), ..Facts::default() }
    }

    fn workspaces() -> Workspaces {
        Workspaces(vec![("a".into(), "/agents/a".into()), ("b".into(), "/agents/b".into())])
    }

    fn agent(id: &str) -> UsedBy {
        UsedBy::Agent(id.into())
    }

    fn shared(ids: &[&str]) -> UsedBy {
        UsedBy::Shared(ids.iter().map(ToString::to_string).collect())
    }

    fn assign(
        owners: &mut Owners,
        processes: &[ProcessUse],
        facts: &Facts,
        computer: &Computer,
    ) -> HashMap<u32, UsedBy> {
        owners.assign(processes, facts, Places::new(), workspaces, computer)
    }

    #[test]
    fn an_agent_owns_all_that_it_started_and_other_programs_have_no_owner() {
        let processes = [
            process(1, 0, "launchd"),
            process(APP, 1, "codebot"),
            process(200, APP, "claude"),
            process(201, 200, "zsh"),
            process(202, 201, "cargo"),
            process(203, 202, "rustc"),
            process(210, APP, "node"),
            process(211, 210, "esbuild"),
            process(220, APP, "velmd"),
            process(230, 1, "codebot"),
            process(300, 1, "Safari"),
            process(301, 300, "Safari Helper"),
        ];
        let mut facts = facts(&[(200, &["a"])]);
        facts.dev_servers = vec![DevServerProcess { pid: 210, agent: Some("b".into()) }];
        let found = assign(&mut Owners::default(), &processes, &facts, &Computer::default());
        for pid in [200, 201, 202, 203] {
            assert_eq!(found[&pid], agent("a"), "{pid}");
        }
        assert_eq!((&found[&210], &found[&211]), (&agent("b"), &agent("b")));
        for pid in [APP, 220, 230] {
            assert_eq!(found[&pid], UsedBy::App, "{pid}");
        }
        assert_eq!(found.len(), 9, "each process has one owner, the rest has none");
    }

    #[test]
    fn a_process_stays_with_its_agent_when_its_parent_ends() {
        let mut owners = Owners::default();
        let computer = Computer::default();
        let before = [process(APP, 1, "codebot"), process(200, APP, "claude"), process(201, 200, "node")];
        assign(&mut owners, &before, &facts(&[(200, &["a"])]), &computer);
        for parent in [1, APP] {
            let after = [process(APP, 1, "codebot"), process(201, parent, "node"), process(202, 201, "esbuild")];
            let found = assign(&mut owners, &after, &facts(&[]), &computer);
            assert_eq!((&found[&201], &found[&202]), (&agent("a"), &agent("a")), "{parent}");
        }
    }

    #[test]
    fn a_process_left_from_before_is_found_by_its_mark_and_folder_and_asked_once() {
        let mut owners = Owners::default();
        let computer = Computer {
            responsible: HashSet::from([204]),
            origins: HashMap::from([
                (201, origin(true, "/agents/a/site")),
                (202, origin(true, "/somewhere")),
                (203, origin(false, "/agents/a")),
                (204, origin(false, "/agents/b")),
            ]),
            ..Computer::default()
        };
        let processes = [
            process(1, 0, "systemd"),
            process(50, 1, "systemd"),
            process(APP, 1, "codebot"),
            process(201, 50, "node"),
            process(202, 1, "node"),
            process(203, 1, "nginx"),
            process(204, 1, "zsh"),
            process(205, 201, "esbuild"),
        ];
        for _ in 0..2 {
            let found = assign(&mut owners, &processes, &facts(&[]), &computer);
            assert_eq!((&found[&201], &found[&205]), (&agent("a"), &agent("a")));
            assert_eq!(found[&202], shared(&[]));
            assert_eq!(found.get(&203), None, "a program of the person in the same folder");
            assert_eq!(found[&204], agent("b"));
        }
        let mut asked = computer.asked.take();
        asked.sort_unstable();
        assert_eq!(asked, [50, 201, 202, 203, 204]);
    }

    #[test]
    fn a_program_that_agents_share_gives_each_agent_the_commands_in_its_folder() {
        let mut owners = Owners::default();
        let computer = Computer {
            origins: HashMap::from([(201, origin(true, "/agents/a")), (203, origin(true, "/work/project"))]),
            ..Computer::default()
        };
        let mut processes = vec![
            process(APP, 1, "codebot"),
            process(200, APP, "codex"),
            process(201, 200, "zsh"),
            process(202, 201, "cargo"),
            process(203, 200, "zsh"),
            process(210, APP, "codex"),
            process(220, APP, "claude"),
        ];
        let facts = facts(&[(200, &["a", "b"]), (210, &[])]);
        let found = assign(&mut owners, &processes, &facts, &computer);
        assert_eq!((&found[&200], &found[&203]), (&shared(&["a", "b"]), &shared(&["a", "b"])));
        assert_eq!((&found[&201], &found[&202]), (&agent("a"), &agent("a")));
        assert_eq!((&found[&210], &found[&220]), (&UsedBy::App, &UsedBy::App), "no agent uses these programs");
        processes.retain(|process| process.pid != 200);
        for process in processes.iter_mut().filter(|process| process.parent == 200) {
            process.parent = 1;
        }
        let found = assign(&mut owners, &processes, &self::facts(&[]), &computer);
        assert_eq!((&found[&201], &found[&202]), (&agent("a"), &agent("a")));
        assert_eq!(found[&203], shared(&["a", "b"]));
    }
}
