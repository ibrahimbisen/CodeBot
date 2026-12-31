use serde::Serialize;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Measure {
    Footprint,
    Resident,
}

pub const MEASURE: Measure = if cfg!(target_os = "macos") { Measure::Footprint } else { Measure::Resident };

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessMemory {
    pub pid: u32,
    pub parent: u32,
    pub started: u64,
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) parent: u32,
    pub(crate) started: u64,
    pub(crate) name: String,
}

pub fn app_processes(root: u32, known: &HashSet<u32>) -> Vec<ProcessMemory> {
    let (all, bytes_of) = system::read();
    let members = members(&all, root, |pid, root| known.contains(&pid) || system::belongs_to(pid, root));
    all.into_iter()
        .zip(members)
        .filter(|(_, member)| *member)
        .filter_map(|(process, _)| {
            let bytes = bytes_of(process.pid)?;
            Some(ProcessMemory {
                pid: process.pid,
                parent: process.parent,
                started: process.started,
                name: process.name,
                bytes,
            })
        })
        .collect()
}

pub fn all_processes() -> Vec<ProcessMemory> {
    let (all, bytes_of) = system::read();
    all.into_iter()
        .filter_map(|process| {
            let bytes = bytes_of(process.pid)?;
            Some(ProcessMemory { pid: process.pid, parent: process.parent, started: process.started, name: process.name, bytes })
        })
        .collect()
}

fn members(all: &[Process], root: u32, belongs: impl Fn(u32, u32) -> bool) -> Vec<bool> {
    let mut members: Vec<bool> = all.iter().map(|process| process.pid == root || belongs(process.pid, root)).collect();
    let mut known: HashSet<u32> =
        all.iter().zip(&members).filter(|(_, member)| **member).map(|(process, _)| process.pid).collect();
    loop {
        let mut grew = false;
        for (process, member) in all.iter().zip(members.iter_mut()) {
            if !*member && known.contains(&process.parent) {
                *member = true;
                known.insert(process.pid);
                grew = true;
            }
        }
        if !grew {
            return members;
        }
    }
}

pub fn belongs_to(pid: u32, root: u32) -> bool {
    system::belongs_to(pid, root)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) mod system {
    use super::Process;
    use std::ffi::{CStr, c_char, c_void};
    use std::mem::size_of;
    use std::sync::OnceLock;

    type Responsible = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;

    fn responsible() -> Option<Responsible> {
        static FOUND: OnceLock<Option<Responsible>> = OnceLock::new();
        *FOUND.get_or_init(|| {
            let symbol =
                unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_get_pid_responsible_for_pid".as_ptr()) };
            (!symbol.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, Responsible>(symbol) })
        })
    }

    pub fn belongs_to(pid: u32, root: u32) -> bool {
        let Some(responsible) = responsible() else { return false };
        u32::try_from(unsafe { responsible(pid.cast_signed()) }).is_ok_and(|owner| owner == root)
    }

    fn text(field: &[c_char]) -> String {
        let bytes: Vec<u8> = field.iter().map(|byte| byte.cast_unsigned()).chain([0]).collect();
        CStr::from_bytes_until_nul(&bytes).map(|text| text.to_string_lossy().into_owned()).unwrap_or_default()
    }

    pub(crate) fn describe(pid: i32) -> Option<Process> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
        let read =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast::<c_void>(), size) };
        if read != size {
            return None;
        }
        let name = Some(text(&info.pbi_name)).filter(|name| !name.is_empty()).unwrap_or_else(|| text(&info.pbi_comm));
        let started = info.pbi_start_tvsec * 1_000 + info.pbi_start_tvusec / 1_000;
        Some(Process { pid: pid.cast_unsigned(), parent: info.pbi_ppid, started, name })
    }

    pub(crate) fn pids() -> Vec<i32> {
        let wanted = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let mut pids = vec![0_i32; usize::try_from(wanted).unwrap_or(0) + 64];
        let size = i32::try_from(pids.len() * size_of::<i32>()).unwrap_or(0);
        let found = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast::<c_void>(), size) };
        pids.truncate(usize::try_from(found).unwrap_or(0));
        pids.retain(|pid| *pid > 0);
        pids
    }

    pub fn read() -> (Vec<Process>, impl Fn(u32) -> Option<u64>) {
        let footprint = |pid| resources(pid).map(|used| used.ri_phys_footprint);
        (pids().into_iter().filter_map(describe).collect(), footprint)
    }

    pub(crate) fn resources(pid: u32) -> Option<libc::rusage_info_v2> {
        let mut info: libc::rusage_info_v2 = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::proc_pid_rusage(
                pid.cast_signed(),
                libc::RUSAGE_INFO_V2,
                (&raw mut info).cast::<libc::rusage_info_t>(),
            )
        };
        (result == 0).then_some(info)
    }
}

#[cfg(not(target_os = "macos"))]
mod system {
    use super::Process;
    use std::collections::HashMap;

    pub fn belongs_to(_pid: u32, _root: u32) -> bool {
        false
    }

    pub fn read() -> (Vec<Process>, impl Fn(u32) -> Option<u64>) {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
        let mut system = System::new();
        let kind = ProcessRefreshKind::nothing().with_memory().without_tasks();
        system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let bytes: HashMap<u32, u64> =
            system.processes().values().map(|process| (process.pid().as_u32(), process.memory())).collect();
        let all = system
            .processes()
            .values()
            .map(|process| Process {
                pid: process.pid().as_u32(),
                parent: process.parent().map_or(0, |pid| pid.as_u32()),
                started: process.start_time() * 1_000,
                name: process.name().to_string_lossy().into_owned(),
            })
            .collect();
        (all, move |pid| bytes.get(&pid).copied())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent: u32) -> Process {
        Process { pid, parent, started: 1, name: format!("p{pid}") }
    }

    #[test]
    fn the_tree_and_the_processes_the_system_assigns_to_the_app_belong_to_it() {
        let all = [process(4, 3), process(3, 2), process(2, 1), process(9, 1), process(8, 9), process(7, 1)];
        let found = members(&all, 2, |pid, _| pid == 9);
        assert_eq!(found, [true, true, true, true, true, false]);
    }

    #[test]
    fn a_child_is_found_with_its_memory() {
        let mut child = std::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" })
            .args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"][..] })
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let processes = app_processes(std::process::id(), &HashSet::new());
        let from_child = app_processes(child.id(), &HashSet::from([std::process::id()]));
        child.kill().unwrap();
        child.wait().unwrap();
        let own = processes.iter().find(|process| process.pid == std::process::id()).unwrap();
        let started = processes.iter().find(|process| process.pid == child.id()).unwrap();
        assert!(own.bytes > 0 && started.bytes > 0);
        assert_eq!(started.parent, std::process::id());
        assert!(started.started >= own.started);
        assert!(from_child.iter().any(|process| process.pid == std::process::id()), "a known process counts");
    }
}
