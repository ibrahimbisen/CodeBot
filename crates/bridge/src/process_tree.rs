use std::collections::{HashMap, HashSet};

pub fn descendants(root: u32, rows: &[(u32, u32, u32)]) -> Vec<u32> {
    let mut tree: Vec<u32> = vec![root];
    let mut seen: HashSet<u32> = HashSet::from([root]);
    for (pid, _, group) in rows {
        if *group == root && seen.insert(*pid) {
            tree.push(*pid);
        }
    }
    let mut index = 0;
    while index < tree.len() {
        let parent = tree[index];
        for (pid, ppid, _) in rows {
            if *ppid == parent && seen.insert(*pid) {
                tree.push(*pid);
            }
        }
        index += 1;
    }
    tree
}

pub fn real_children(rows: &[(u32, u32, u64)]) -> Vec<(u32, u32, u32)> {
    let started: HashMap<u32, u64> = rows.iter().map(|(pid, _, start)| (*pid, *start)).collect();
    rows.iter()
        .filter(|(_, parent, start)| started.get(parent).is_some_and(|parent| start >= parent))
        .map(|(pid, parent, _)| (*pid, *parent, 0))
        .collect()
}

#[cfg(windows)]
pub fn running_tree(root: u32) -> Vec<u32> {
    let mut system = sysinfo::System::new();
    system.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
    let rows: Vec<(u32, u32, u64)> = system
        .processes()
        .iter()
        .filter_map(|(pid, process)| Some((pid.as_u32(), process.parent()?.as_u32(), process.start_time())))
        .collect();
    descendants(root, &real_children(&rows))
}

#[cfg(windows)]
pub fn stop_now(programs: &[u32]) {
    use std::process::{Command, Stdio};
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut command = Command::new(std::path::Path::new(&root).join("System32").join("taskkill.exe"));
    for program in programs {
        command.arg("/pid").arg(program.to_string());
    }
    command.arg("/F").stdout(Stdio::null()).stderr(Stdio::null());
    let _ = crate::process::hide_console(&mut command).status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_with_the_reused_number_of_its_parent_is_no_child() {
        let rows = [(40, 4, 900), (44, 40, 905), (48, 44, 905), (52, 40, 100), (56, 52, 950), (60, 44, 0)];
        assert_eq!(descendants(40, &real_children(&rows)), [40, 44, 48]);
    }
}
