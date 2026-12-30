const SHARED_HEAPS: i32 = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Returned {
    pub before_kib: u64,
    pub after_kib: u64,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
mod system {
    use std::ffi::c_int;

    const M_ARENA_MAX: c_int = -8;

    unsafe extern "C" {
        fn mallopt(parameter: c_int, value: c_int) -> c_int;
        fn malloc_trim(kept: usize) -> c_int;
    }

    pub fn share_heaps(count: i32) -> bool {
        unsafe { mallopt(M_ARENA_MAX, count) == 1 }
    }

    pub fn return_unused() {
        unsafe { malloc_trim(0) };
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
mod system {
    pub fn share_heaps(_count: i32) -> bool {
        false
    }

    pub fn return_unused() {}
}

pub fn share_heaps_between_threads() -> bool {
    std::env::var_os("MALLOC_ARENA_MAX").is_none() && system::share_heaps(SHARED_HEAPS)
}

pub fn return_unused_memory() -> Option<Returned> {
    let before_kib = resident_kib(&std::fs::read_to_string("/proc/self/status").ok()?)?;
    system::return_unused();
    let after_kib = resident_kib(&std::fs::read_to_string("/proc/self/status").ok()?)?;
    Some(Returned { before_kib, after_kib })
}

fn resident_kib(status: &str) -> Option<u64> {
    status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_resident_size_is_read_from_the_process_status() {
        assert_eq!(resident_kib("Name:\tcodebot\nVmHWM:\t 4404019 kB\nVmRSS:\t 2306867 kB\nThreads:\t90\n"), Some(2_306_867));
        assert_eq!(resident_kib("Name:\tcodebot\n"), None);
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn freed_memory_between_kept_memory_goes_back_to_the_system() {
        let mut blocks: Vec<Vec<u8>> = (0..100_000).map(|_| vec![1; 2_000]).collect();
        let mut index = 0;
        blocks.retain(|_| {
            index += 1;
            index % 100 == 0
        });
        let returned = return_unused_memory().unwrap();
        assert_eq!(blocks.len(), 1_000);
        assert!(returned.before_kib > returned.after_kib + 100_000, "{returned:?}");
    }
}
