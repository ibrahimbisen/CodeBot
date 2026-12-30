use std::collections::{BTreeSet, HashSet};
use std::path::Path;

pub const PROC: &str = "/proc";
const LISTENS: &str = "0A";

pub fn ports_of(proc: &Path, pid: u32) -> BTreeSet<u16> {
    let process = proc.join(pid.to_string());
    let sockets: HashSet<u64> = std::fs::read_dir(process.join("fd"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter_map(|target| socket_inode(&target.to_string_lossy()))
        .collect();
    if sockets.is_empty() {
        return BTreeSet::new();
    }
    ["tcp", "tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(process.join("net").join(table)).ok())
        .flat_map(|table| listening(&table))
        .filter(|(inode, _)| sockets.contains(inode))
        .map(|(_, port)| port)
        .collect()
}

pub fn members_besides_leaders(proc: &Path, leaders: &[u32]) -> Vec<u32> {
    std::fs::read_dir(proc)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| !leaders.contains(pid))
        .filter(|pid| group_of(proc, *pid).is_some_and(|group| leaders.contains(&group)))
        .collect()
}

fn group_of(proc: &Path, pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(2)?.parse().ok()
}

fn socket_inode(target: &str) -> Option<u64> {
    target.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
}

fn listening(table: &str) -> Vec<(u64, u16)> {
    table
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if *fields.get(3)? != LISTENS {
                return None;
            }
            let port = u16::from_str_radix(fields[1].rsplit(':').next()?, 16).ok()?;
            Some((fields.get(9)?.parse().ok()?, port))
        })
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const TABLE: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   \
        0: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 501 1 0 100 0 0 10 0\n   \
        1: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 502 1 0 20 4 30 10 -1\n   \
        2: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 503 1 0 100 0 0 10 0\n";

    #[test]
    fn only_the_listening_sockets_of_the_process_count() {
        let folder = tempfile::tempdir().unwrap();
        let process = |pid: u32, group: u32, inodes: &[u32]| {
            let process = folder.path().join(pid.to_string());
            std::fs::create_dir_all(process.join("fd")).unwrap();
            std::fs::create_dir_all(process.join("net")).unwrap();
            std::fs::write(process.join("stat"), format!("{pid} (a (b) c) S 1 {group} {group} 0")).unwrap();
            std::fs::write(process.join("net/tcp"), TABLE).unwrap();
            for inode in inodes {
                std::os::unix::fs::symlink(format!("socket:[{inode}]"), process.join("fd").join(inode.to_string())).unwrap();
            }
        };
        process(10, 10, &[503]);
        process(11, 10, &[501, 502]);
        process(12, 12, &[502]);
        assert_eq!(ports_of(folder.path(), 11), BTreeSet::from([5173]));
        assert!(ports_of(folder.path(), 12).is_empty());
        assert!(ports_of(folder.path(), 99).is_empty());
        assert_eq!(members_besides_leaders(folder.path(), &[10]), vec![11]);
        assert!(members_besides_leaders(folder.path(), &[12]).is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_listener_is_found() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(ports_of(Path::new(PROC), std::process::id()).contains(&port));
    }
}
