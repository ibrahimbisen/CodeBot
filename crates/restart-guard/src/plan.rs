use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{file, read, write};

const STOPPED_TURNS_KEPT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Unit {
    pub agent_id: String,
    pub task_id: Option<String>,
    pub channel: bool,
    pub waiting: bool,
    #[serde(default)]
    pub people: Option<Vec<String>>,
}

impl Unit {
    pub fn same_chat(&self, other: &Unit) -> bool {
        (&self.agent_id, self.channel, &self.task_id) == (&other.agent_id, other.channel, &other.task_id)
    }

    pub fn also_for(&mut self, people: Option<Vec<String>>) {
        self.people = match (self.people.take(), people) {
            (Some(mut known), Some(more)) => {
                known.extend(more);
                known.sort();
                known.dedup();
                Some(known)
            }
            _ => None,
        };
    }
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restart {
    pub reason: Reason,
    pub last_alive_at: u64,
    pub units: Vec<Unit>,
}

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
    pub open_end: Option<(u64, u64)>,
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

pub fn stopped_turns(data: &Path) -> Vec<String> {
    read(&file(data, "stopped.json")).unwrap_or_default()
}

pub fn note_stopped_turn(data: &Path, turn_id: &str) -> std::io::Result<()> {
    let mut turns = stopped_turns(data);
    turns.retain(|known| known != turn_id);
    turns.push(turn_id.to_string());
    let surplus = turns.len().saturating_sub(STOPPED_TURNS_KEPT);
    turns.drain(..surplus);
    write(&file(data, "stopped.json"), &turns)
}

impl Resume {
    pub fn add(&mut self, unit: Unit, (ended_at, started_at): (u64, u64)) {
        if unit.waiting && !self.waiting.contains(&unit.agent_id) {
            self.waiting.push(unit.agent_id.clone());
        }
        if self.waiting.contains(&unit.agent_id) {
            self.items.retain(|item| item.unit.agent_id != unit.agent_id);
            return;
        }
        let item = Item { unit, ended_at, started_at };
        match self.items.iter_mut().find(|known| known.unit.agent_id == item.unit.agent_id) {
            None => self.items.push(item),
            Some(known) if known.ended_at == ended_at && known.unit.same_chat(&item.unit) => {
                known.unit.also_for(item.unit.people);
            }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub restarted: Option<Reason>,
    pub agents: usize,
}

pub fn at_start(data: &Path, unclean: Option<u64>, now: u64) -> Found {
    let record = restart_record(data);
    let working = working(data);
    let mut found = Found { restarted: record.as_ref().map(|record| record.reason), agents: 0 };
    let ended_at = record.as_ref().map(|record| record.last_alive_at).or(unclean);
    if crate::enabled(data) {
        if let Some(ended_at) = ended_at {
            let mut resume = resume(data);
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
        Unit { agent_id: agent.into(), task_id: task.map(str::to_string), channel: false, waiting: false, people: Some(Vec::new()) }
    }

    fn agents(data: &Path) -> Vec<(String, u64)> {
        resume(data).items.into_iter().map(|item| (item.unit.agent_id, item.ended_at)).collect()
    }

    #[test]
    fn the_people_of_one_chat_stay_together_and_a_list_without_people_is_not_known() {
        let data = tempfile::tempdir().unwrap();
        let of = |people: Option<Vec<&str>>| Unit {
            people: people.map(|people| people.into_iter().map(str::to_string).collect()),
            ..unit("a", None)
        };
        let mut resume = Resume::default();
        resume.add(of(Some(vec!["owner"])), (5, 9));
        resume.add(of(Some(vec!["member"])), (5, 9));
        assert_eq!(resume.items[0].unit.people, Some(vec!["member".to_string(), "owner".to_string()]));
        resume.add(of(None), (5, 9));
        assert_eq!((resume.items.len(), resume.items[0].unit.people.clone()), (1, None));
        let old = r#"{"units":[{"agentId":"a","taskId":null,"channel":false,"waiting":false}]}"#;
        assert_eq!(serde_json::from_str::<Working>(old).unwrap().units[0].people, None);
        save_working(data.path(), &serde_json::from_str(old).unwrap()).unwrap();
        assert_eq!(at_start(data.path(), Some(5), 9).agents, 1);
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
        let mut pending = resume(data.path());
        pending.items.retain(|item| item.unit.agent_id == "b");
        save_resume(data.path(), &pending).unwrap();
        save_working(data.path(), &Working { units: vec![unit("a", None)] }).unwrap();
        assert_eq!(at_start(data.path(), Some(200), 210).agents, 2);
        assert_eq!(agents(data.path()), [("b".into(), 100), ("a".into(), 200)]);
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
    fn the_newest_stopped_turns_are_on_the_disk() {
        let data = tempfile::tempdir().unwrap();
        assert!(stopped_turns(data.path()).is_empty());
        for turn in 0..=STOPPED_TURNS_KEPT {
            note_stopped_turn(data.path(), &format!("turn-{turn}")).unwrap();
        }
        note_stopped_turn(data.path(), "turn-1").unwrap();
        let kept = stopped_turns(data.path());
        assert_eq!(kept.len(), STOPPED_TURNS_KEPT);
        assert_eq!((kept[0].as_str(), kept.last().map(String::as_str)), ("turn-2", Some("turn-1")));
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
