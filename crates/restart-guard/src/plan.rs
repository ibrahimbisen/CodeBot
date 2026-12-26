//! Which agents worked, and which of them still wait for the "continue" message.
//!
//! - `working.json`: written by the agent host while the app runs.
//! - `restart.json`: written by the watcher before it ends or starts the app; it keeps the list of that moment.
//! - `resume.json`: written by the next start after an unclean end. An item goes away when its message is in the
//!   mailbox, so a second crash during the sending does not lose or double one.
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{file, read, write};

/// An agent that works now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unit {
    pub agent_id: String,
    /// The side thread that worked; `None` for the main chat.
    pub task_id: Option<String>,
    /// The work was for a group chat.
    pub channel: bool,
    /// The agent waits for an answer or a permission of the person.
    pub waiting: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Working {
    pub units: Vec<Unit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Froze,
    Crashed,
}

/// What the watcher did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restart {
    pub reason: Reason,
    /// The last heartbeat of the app (Unix time, ms).
    pub last_alive_at: u64,
    pub units: Vec<Unit>,
}

/// One message to send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub unit: Unit,
    pub ended_at: u64,
    pub started_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Resume {
    pub items: Vec<Item>,
    /// Set by the start after an unclean end, until the agent host has added the turns that the database still shows as
    /// running (work that began after the last write of the list): `(ended_at, started_at)`.
    pub open_end: Option<(u64, u64)>,
    /// Agents that waited for the person at that end.
    pub waiting: Vec<String>,
}

pub fn working(data: &Path) -> Working {
    read(&file(data, "working.json")).unwrap_or_default()
}

pub fn save_working(data: &Path, working: &Working) -> std::io::Result<()> {
    write(&file(data, "working.json"), working)
}

pub fn restart_record(data: &Path) -> Option<Restart> {
    read(&file(data, "restart.json"))
}

pub fn resume(data: &Path) -> Resume {
    read(&file(data, "resume.json")).unwrap_or_default()
}

pub fn save_resume(data: &Path, resume: &Resume) -> std::io::Result<()> {
    write(&file(data, "resume.json"), resume)
}

impl Resume {
    /// Adds a unit of the end `(ended_at, started_at)`: one item for each agent. A newer end replaces an older item; in
    /// one end, the main chat wins over a side thread, and both over work for a group chat. An agent that waits for the person gets none.
    pub fn add(&mut self, unit: Unit, (ended_at, started_at): (u64, u64)) {
        if unit.waiting {
            if !self.waiting.contains(&unit.agent_id) {
                self.waiting.push(unit.agent_id.clone());
            }
        }
        if self.waiting.contains(&unit.agent_id) {
            self.items.retain(|item| item.unit.agent_id != unit.agent_id);
            return;
        }
        let item = Item { unit, ended_at, started_at };
        match self.items.iter_mut().find(|known| known.unit.agent_id == item.unit.agent_id) {
            None => self.items.push(item),
            Some(known) if known.ended_at < ended_at || rank(&item.unit) < rank(&known.unit) => {
                *known = item;
            }
            Some(_) => {}
        }
    }
}

fn rank(unit: &Unit) -> (bool, bool) {
    (unit.channel, unit.task_id.is_some())
}

/// What the start of the app found about the end of the last run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The watcher restarted the app.
    pub restarted: Option<Reason>,
    /// The number of agents that go on.
    pub agents: usize,
}

/// Called once at the start of the app, before the agent host runs. `unclean`: the run marker says that the last run
/// stopped while it ran (the time of its last sign of life). The record of the watcher counts too: a frozen app that the
/// watcher ended softly can have quit cleanly.
pub fn at_start(data: &Path, unclean: Option<u64>, now: u64) -> Found {
    let record = restart_record(data);
    let working = working(data);
    let mut found = Found { restarted: record.as_ref().map(|record| record.reason), agents: 0 };
    let ended_at = record.as_ref().map(|record| record.last_alive_at).or(unclean);
    if crate::enabled(data) {
        if let Some(ended_at) = ended_at {
            let mut resume = resume(data);
            // Waiting agents belong to one end.
            resume.waiting.clear();
            let end = (ended_at, now);
            let units = record.into_iter().flat_map(|record| record.units).chain(working.units);
            for unit in units {
                resume.add(unit, end);
            }
            resume.open_end = Some(end);
            found.agents = resume.items.len();
            let _ = save_resume(data, &resume);
        }
    } else {
        let _ = save_resume(data, &Resume::default());
    }
    let _ = std::fs::remove_file(file(data, "restart.json"));
    let _ = save_working(data, &Working::default());
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(agent: &str, task: Option<&str>) -> Unit {
        Unit { agent_id: agent.into(), task_id: task.map(str::to_string), channel: false, waiting: false }
    }

    fn agents(data: &Path) -> Vec<(String, u64)> {
        resume(data).items.into_iter().map(|item| (item.unit.agent_id, item.ended_at)).collect()
    }

    #[test]
    fn only_an_unclean_end_makes_messages_and_waiting_agents_get_none() {
        let data = tempfile::tempdir().unwrap();
        let waiting = Unit { waiting: true, ..unit("asks", None) };
        let list = Working { units: vec![unit("a", Some("side")), unit("a", None), waiting, unit("asks", Some("t"))] };
        save_working(data.path(), &list).unwrap();
        assert_eq!(at_start(data.path(), None, 9), Found { restarted: None, agents: 0 });
        assert_eq!(agents(data.path()), []);
        save_working(data.path(), &list).unwrap();
        assert_eq!(at_start(data.path(), Some(5), 9).agents, 1);
        let resume = resume(data.path());
        assert_eq!(resume.items[0].unit, unit("a", None), "the main chat wins");
        assert_eq!((resume.items[0].ended_at, resume.items[0].started_at, resume.open_end), (5, 9, Some((5, 9))));
        assert!(working(data.path()).units.is_empty());
    }

    #[test]
    fn a_second_crash_during_the_sending_keeps_one_item_for_each_agent() {
        let data = tempfile::tempdir().unwrap();
        save_working(data.path(), &Working { units: vec![unit("a", None), unit("b", None)] }).unwrap();
        at_start(data.path(), Some(100), 110);
        // "a" was told and works again; "b" was not sent; then the app crashes again.
        let mut pending = resume(data.path());
        pending.items.retain(|item| item.unit.agent_id == "b");
        save_resume(data.path(), &pending).unwrap();
        save_working(data.path(), &Working { units: vec![unit("a", None)] }).unwrap();
        assert_eq!(at_start(data.path(), Some(200), 210).agents, 2);
        assert_eq!(agents(data.path()), [("b".into(), 100), ("a".into(), 200)]);
        // A clean quit keeps what was not sent.
        at_start(data.path(), None, 300);
        assert_eq!(agents(data.path()).len(), 2);
    }

    #[test]
    fn the_record_of_the_watcher_counts_when_the_app_still_quit_cleanly() {
        let data = tempfile::tempdir().unwrap();
        let record = Restart { reason: Reason::Froze, last_alive_at: 50, units: vec![unit("a", None)] };
        write(&file(data.path(), "restart.json"), &record).unwrap();
        assert_eq!(at_start(data.path(), None, 90), Found { restarted: Some(Reason::Froze), agents: 1 });
        assert_eq!(restart_record(data.path()), None);
    }

    #[test]
    fn the_switch_off_sends_nothing() {
        let data = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join(crate::SETTINGS_FILE), r#"{"version":1,"restartAfterCrash":false}"#).unwrap();
        save_working(data.path(), &Working { units: vec![unit("a", None)] }).unwrap();
        assert_eq!(at_start(data.path(), Some(5), 9).agents, 0);
        assert_eq!(agents(data.path()), []);
    }
}
