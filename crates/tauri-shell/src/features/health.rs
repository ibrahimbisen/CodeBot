//! A small record of the app's resources, one line every five minutes in `logs/main/health.ndjson`: numbers only. At
//! one megabyte the file starts again and the old one stays as `health.ndjson.1`.
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};

pub const FILE: &str = "health.ndjson";
const LARGEST: u64 = 1 << 20;
#[cfg(unix)]
const WANTED_FILES: u64 = 10_240;

/// macOS starts an app with room for 256 open files. Many agents need more.
#[allow(unsafe_code)]
pub fn raise_file_limit() {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        unsafe {
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
                let wanted = (WANTED_FILES as libc::rlim_t).min(limit.rlim_max);
                if limit.rlim_cur < wanted {
                    limit.rlim_cur = wanted;
                    libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
            }
        }
    }
}

#[allow(unsafe_code)]
fn file_limit() -> Option<u64> {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } == 0).then_some(limit.rlim_cur as u64)
    }
    #[cfg(not(unix))]
    None
}

#[allow(unsafe_code)]
fn open_files() -> Option<usize> {
    #[cfg(unix)]
    {
        std::fs::read_dir(if cfg!(target_os = "linux") { "/proc/self/fd" } else { "/dev/fd" }).ok().map(Iterator::count)
    }
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut count = 0;
        unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) }.ok().map(|()| count as usize)
    }
}

#[allow(unsafe_code)]
fn threads_and_memory() -> (Option<u64>, Option<u64>) {
    #[cfg(target_os = "macos")]
    {
        unsafe {
            let mut info: libc::proc_taskinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
            let pid = std::process::id() as libc::c_int;
            if libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) == size {
                return (Some(info.pti_threadnum as u64), Some(info.pti_resident_size >> 20));
            }
        }
        (None, None)
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let number = |name: &str| {
            status.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().next()?.parse::<u64>().ok())
        };
        (number("Threads:"), number("VmRSS:").map(|kib| kib >> 10))
    }
    #[cfg(windows)]
    {
        (windows_threads(), windows_memory_mb())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    (None, None)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_memory_mb() -> Option<u64> {
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }
        .as_bool()
        .then_some(counters.WorkingSetSize as u64 >> 20)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_threads() -> Option<u64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let own = std::process::id();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut read = Process32FirstW(snapshot, &mut entry);
        let mut threads = None;
        while read.is_ok() && threads.is_none() {
            threads = (entry.th32ProcessID == own).then_some(u64::from(entry.cntThreads));
            read = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
        threads
    }
}

#[allow(unsafe_code)]
pub fn swap_used_mb() -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        let mut usage: libc::xsw_usage = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::xsw_usage>();
        let read = unsafe {
            libc::sysctlbyname(c"vm.swapusage".as_ptr(), (&raw mut usage).cast(), &mut size, std::ptr::null_mut(), 0)
        };
        (read == 0).then_some(usage.xsu_used >> 20)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

pub fn swaps_heavily(total_bytes: u64) -> bool {
    swap_used_mb().is_some_and(|used| used > (total_bytes >> 20) / 2)
}

pub fn sample(working_agents: usize, core_answer_ms: u64, longest_hook_ms: u64) -> Value {
    let (threads, memory_mb) = threads_and_memory();
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_secs());
    json!({
        "at": at,
        "openFiles": open_files(),
        "fileLimit": file_limit(),
        "threads": threads,
        "memoryMb": memory_mb,
        "workingAgents": working_agents,
        "coreAnswerMs": core_answer_ms,
        "longestHookMs": longest_hook_ms,
        "swapMb": swap_used_mb(),
    })
}

pub fn write(folder: &Path, line: &Value) -> std::io::Result<()> {
    let file = folder.join(FILE);
    if std::fs::metadata(&file).is_ok_and(|found| found.len() >= LARGEST) {
        std::fs::rename(&file, folder.join(format!("{FILE}.1")))?;
    }
    std::fs::create_dir_all(folder)?;
    writeln!(std::fs::OpenOptions::new().create(true).append(true).open(file)?, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_has_numbers_and_the_file_has_a_limit() {
        raise_file_limit();
        let line = sample(2, 3, 4);
        if cfg!(target_os = "macos") {
            assert!(line["openFiles"].as_u64() > Some(0) && line["threads"].as_u64() > Some(0));
            assert!(line["fileLimit"].as_u64() > Some(256));
            assert!(line["swapMb"].is_u64());
        }
        if cfg!(windows) {
            for key in ["openFiles", "threads", "memoryMb"] {
                assert!(line[key].as_u64() > Some(0), "{key}: {line}");
            }
        }
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(FILE), vec![b'x'; LARGEST as usize]).unwrap();
        write(folder.path(), &line).unwrap();
        assert!(folder.path().join(format!("{FILE}.1")).exists());
        assert_eq!(std::fs::read_to_string(folder.path().join(FILE)).unwrap(), format!("{line}\n"));
    }
}
