use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessUse {
    pub pid: u32,
    pub parent: u32,
    pub started: u64,
    pub name: String,
    pub cpu_nanos: u64,
    pub ended_children_nanos: u64,
    pub bytes: u64,
}

impl ProcessUse {
    pub fn key(&self) -> (u32, u64) {
        (self.pid, self.started)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub marked: bool,
    pub folder: Option<PathBuf>,
}

#[derive(Default)]
pub struct ProcessReader(system::Reader);

impl ProcessReader {
    pub fn read(&mut self) -> Vec<ProcessUse> {
        without_reused_parents(self.0.read())
    }
}

fn without_reused_parents(mut processes: Vec<ProcessUse>) -> Vec<ProcessUse> {
    let started: HashMap<u32, u64> = processes.iter().map(|process| (process.pid, process.started)).collect();
    for process in &mut processes {
        if started.get(&process.parent).is_some_and(|parent| *parent > process.started) {
            process.parent = 0;
        }
    }
    processes
}

pub fn origins(pids: &[u32], marker: &str) -> HashMap<u32, Origin> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    if pids.is_empty() {
        return HashMap::new();
    }
    let wanted: Vec<Pid> = pids.iter().map(|pid| Pid::from_u32(*pid)).collect();
    let kind =
        ProcessRefreshKind::nothing().with_environ(UpdateKind::Always).with_cwd(UpdateKind::Always).without_tasks();
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&wanted), false, kind);
    wanted
        .iter()
        .filter_map(|pid| {
            let process = system.process(*pid)?;
            let marked = process.environ().iter().any(|entry| entry.to_str() == Some(marker));
            let folder = process.cwd().filter(|folder| !folder.as_os_str().is_empty()).map(PathBuf::from);
            Some((pid.as_u32(), Origin { marked, folder }))
        })
        .collect()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod system {
    use super::ProcessUse;
    use crate::memory::system::{describe, pids, resources};
    use std::sync::OnceLock;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    fn nanos(ticks: u64) -> u64 {
        static TIMEBASE: OnceLock<Timebase> = OnceLock::new();
        let timebase = TIMEBASE.get_or_init(|| {
            let mut found = Timebase { numer: 0, denom: 0 };
            let failed = unsafe { mach_timebase_info(&raw mut found) } != 0;
            if failed || found.numer == 0 || found.denom == 0 { Timebase { numer: 1, denom: 1 } } else { found }
        });
        let nanos = u128::from(ticks) * u128::from(timebase.numer) / u128::from(timebase.denom);
        u64::try_from(nanos).unwrap_or(u64::MAX)
    }

    #[derive(Default)]
    pub struct Reader;

    impl Reader {
        pub fn read(&mut self) -> Vec<ProcessUse> {
            pids()
                .into_iter()
                .filter_map(|pid| {
                    let process = describe(pid)?;
                    let used = resources(process.pid)?;
                    Some(ProcessUse {
                        pid: process.pid,
                        parent: process.parent,
                        started: process.started,
                        name: process.name,
                        cpu_nanos: nanos(used.ri_user_time.saturating_add(used.ri_system_time)),
                        ended_children_nanos: nanos(used.ri_child_user_time.saturating_add(used.ri_child_system_time)),
                        bytes: used.ri_phys_footprint,
                    })
                })
                .collect()
        }
    }
}

#[cfg(any(target_os = "linux", test))]
mod proc_files {
    use super::ProcessUse;

    #[derive(Debug, Clone, Copy)]
    pub struct Units {
        pub ticks_per_second: u64,
        pub page_bytes: u64,
        pub boot_seconds: u64,
    }

    pub fn boot_seconds(stat: &str) -> Option<u64> {
        stat.lines().find_map(|line| line.strip_prefix("btime "))?.trim().parse().ok()
    }

    pub fn process(pid: u32, stat: &str, statm: &str, units: Units) -> Option<ProcessUse> {
        let name = stat.get(stat.find('(')? + 1..stat.rfind(')')?)?.to_owned();
        let fields: Vec<&str> = stat.get(stat.rfind(')')? + 1..)?.split_whitespace().collect();
        let field = |number: usize| fields.get(number - 3)?.parse::<u64>().ok();
        let nanos = |ticks: u64| ticks.saturating_mul(1_000_000_000 / units.ticks_per_second.max(1));
        let mut pages = statm.split_whitespace().skip(1).map_while(|pages| pages.parse::<u64>().ok());
        let (resident, shared) = (pages.next().unwrap_or(0), pages.next().unwrap_or(0));
        Some(ProcessUse {
            pid,
            parent: u32::try_from(field(4)?).ok()?,
            started: (units.boot_seconds + field(22)? / units.ticks_per_second.max(1)) * 1_000,
            name,
            cpu_nanos: nanos(field(14)?.saturating_add(field(15)?)),
            ended_children_nanos: nanos(field(16)?.saturating_add(field(17)?)),
            bytes: resident.saturating_sub(shared).saturating_mul(units.page_bytes),
        })
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod system {
    use super::ProcessUse;
    use super::proc_files::{Units, boot_seconds, process};
    use std::fs::{read_dir, read_to_string};
    use std::path::Path;

    #[derive(Default)]
    pub struct Reader(Option<Units>);

    fn units() -> Option<Units> {
        let positive = |value: libc::c_long| u64::try_from(value).ok().filter(|value| *value > 0);
        Some(Units {
            ticks_per_second: positive(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })?,
            page_bytes: positive(unsafe { libc::sysconf(libc::_SC_PAGESIZE) })?,
            boot_seconds: boot_seconds(&read_to_string("/proc/stat").ok()?)?,
        })
    }

    fn one(folder: &Path, pid: u32, units: Units) -> Option<ProcessUse> {
        let stat = String::from_utf8_lossy(&std::fs::read(folder.join("stat")).ok()?).into_owned();
        let statm = read_to_string(folder.join("statm")).unwrap_or_default();
        process(pid, &stat, &statm, units)
    }

    impl Reader {
        pub fn read(&mut self) -> Vec<ProcessUse> {
            self.0 = self.0.or_else(units);
            let (Some(units), Ok(folders)) = (self.0, read_dir("/proc")) else { return Vec::new() };
            folders
                .flatten()
                .filter_map(|folder| {
                    let pid = folder.file_name().to_str()?.parse().ok()?;
                    one(&folder.path(), pid, units)
                })
                .collect()
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    use super::ProcessUse;
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

    #[derive(Default)]
    pub struct Reader(System);

    impl Reader {
        pub fn read(&mut self) -> Vec<ProcessUse> {
            let kind = ProcessRefreshKind::nothing().with_cpu().with_memory().without_tasks();
            self.0.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
            self.0
                .processes()
                .values()
                .filter(|process| process.pid().as_u32() != 0)
                .map(|process| ProcessUse {
                    pid: process.pid().as_u32(),
                    parent: process.parent().map_or(0, |pid| pid.as_u32()),
                    started: process.start_time() * 1_000,
                    name: process.name().to_string_lossy().into_owned(),
                    cpu_nanos: process.accumulated_cpu_time().saturating_mul(1_000_000),
                    ended_children_nanos: 0,
                    bytes: process.memory().min(process.virtual_memory()),
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::proc_files::{Units, boot_seconds, process};
    use super::*;

    const UNITS: Units = Units { ticks_per_second: 100, page_bytes: 4_096, boot_seconds: 1_000 };

    #[test]
    fn a_line_of_proc_gives_the_times_of_the_process_and_of_its_ended_children() {
        let stat = "42 (a (b) c) S 7 42 42 0 -1 4194304 10 20 0 0 150 50 300 100 20 0 9 0 2500 123 456 789";
        assert_eq!(
            process(42, stat, "900 300 100 5 0 80 0", UNITS),
            Some(ProcessUse {
                pid: 42,
                parent: 7,
                started: 1_025_000,
                name: "a (b) c".into(),
                cpu_nanos: 2_000_000_000,
                ended_children_nanos: 4_000_000_000,
                bytes: 200 * 4_096,
            })
        );
        assert_eq!(process(42, "42 (a) S 7", "", UNITS), None);
        assert_eq!(boot_seconds("cpu 1 2\nbtime 1700000000\nprocesses 5"), Some(1_700_000_000));
    }

    #[test]
    fn a_parent_that_started_later_is_another_process() {
        let one = |pid: u32, parent: u32, started: u64| ProcessUse {
            pid,
            parent,
            started,
            name: "p".into(),
            cpu_nanos: 0,
            ended_children_nanos: 0,
            bytes: 0,
        };
        let read = without_reused_parents(vec![one(10, 1, 500), one(11, 10, 400), one(12, 10, 500)]);
        assert_eq!(read.iter().map(|process| process.parent).collect::<Vec<_>>(), [1, 0, 10]);
    }

    #[test]
    fn this_process_uses_processor_time_and_memory() {
        let mut reader = ProcessReader::default();
        let own = |processes: Vec<ProcessUse>| {
            processes.into_iter().find(|process| process.pid == std::process::id()).expect("this process")
        };
        let before = own(reader.read());
        let end = std::time::Instant::now() + std::time::Duration::from_millis(400);
        let mut value = 0_u64;
        while std::time::Instant::now() < end {
            value = std::hint::black_box(value.wrapping_mul(31).wrapping_add(7));
        }
        let after = own(reader.read());
        let used = after.cpu_nanos - before.cpu_nanos;
        assert!(after.bytes > 0);
        assert!((50_000_000..20_000_000_000).contains(&used), "{used}");
    }

    #[test]
    #[cfg(unix)]
    fn a_child_that_ended_adds_its_time_to_its_parent() {
        let mut reader = ProcessReader::default();
        let own = |processes: Vec<ProcessUse>| {
            processes.into_iter().find(|process| process.pid == std::process::id()).expect("this process")
        };
        let before = own(reader.read()).ended_children_nanos;
        let script = "i=0; while [ $i -lt 200000 ]; do i=$((i+1)); done";
        assert!(std::process::Command::new("sh").args(["-c", script]).status().unwrap().success());
        assert!(own(reader.read()).ended_children_nanos > before + 5_000_000);
    }

    #[test]
    fn the_origin_of_a_process_has_its_folder_and_its_mark() {
        let folder = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(if cfg!(windows) { "ping" } else { "sleep" })
            .args(if cfg!(windows) { &["-n", "30", "127.0.0.1"][..] } else { &["30"][..] })
            .stdout(std::process::Stdio::null())
            .current_dir(folder.path())
            .env("CODEBOT_AGENT_PROCESS", "1")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let found = origins(&[child.id()], "CODEBOT_AGENT_PROCESS=1");
        child.kill().unwrap();
        child.wait().unwrap();
        let origin = found.get(&child.id()).expect("the child");
        let expected = folder.path().canonicalize().unwrap();
        assert_eq!(origin.folder.as_ref().and_then(|folder| folder.canonicalize().ok()), Some(expected));
        assert!(origin.marked || cfg!(target_os = "macos"), "macOS hides the environment of its own programs");
        assert!(origins(&[], "x").is_empty());
    }
}
