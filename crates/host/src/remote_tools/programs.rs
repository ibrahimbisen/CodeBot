use std::path::Path;

use portable_pty::MasterPty;

#[cfg(unix)]
pub use unix::{Program, any_left, end_now, hang_up, listed, still_there, works_in_front};
#[cfg(windows)]
pub use windows::{Program, any_left, end_now, hang_up, listed, still_there, works_in_front};

pub fn terminal_name(master: &dyn MasterPty) -> Option<String> {
    #[cfg(unix)]
    let name = master.tty_name();
    #[cfg(windows)]
    let name = {
        let _ = master;
        None::<std::path::PathBuf>
    };
    name.map(|path| short_name(&path))
}

fn short_name(path: &Path) -> String {
    path.strip_prefix("/dev").unwrap_or(path).to_string_lossy().into_owned()
}

#[cfg(unix)]
mod unix {
    use std::collections::HashSet;
    use std::process::{Command, Stdio};

    use codebot_bridge::process_tree::descendants;
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use portable_pty::MasterPty;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Program {
        pid: u32,
        group: u32,
    }

    struct Row {
        pid: u32,
        parent: u32,
        group: u32,
        terminal: String,
    }

    fn rows_of(table: &str) -> Vec<Row> {
        table
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let mut number = || parts.next()?.parse::<u32>().ok();
                let (pid, parent, group) = (number()?, number()?, number()?);
                Some(Row { pid, parent, group, terminal: parts.next().unwrap_or_default().to_owned() })
            })
            .collect()
    }

    fn table() -> Vec<Row> {
        let answer = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,pgid=,tty="])
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        answer.map(|output| rows_of(&String::from_utf8_lossy(&output.stdout))).unwrap_or_default()
    }

    fn programs_in(rows: &[Row], shell: Option<u32>, terminal: Option<&str>) -> Vec<Program> {
        let links: Vec<(u32, u32, u32)> = rows.iter().map(|row| (row.pid, row.parent, row.group)).collect();
        let on_terminal = rows.iter().filter(|row| terminal == Some(row.terminal.as_str())).map(|row| row.pid);
        let mut found: HashSet<u32> = HashSet::new();
        for root in shell.into_iter().chain(on_terminal) {
            if !found.contains(&root) {
                found.extend(descendants(root, &links));
            }
        }
        found.retain(|pid| *pid > 1 && *pid != std::process::id());
        let group = |pid: u32| rows.iter().find(|row| row.pid == pid).map_or(pid, |row| row.group);
        found.into_iter().map(|pid| Program { pid, group: group(pid) }).collect()
    }

    pub fn listed(shell: Option<u32>, terminal: Option<&str>) -> Vec<Program> {
        programs_in(&table(), shell, terminal)
    }

    pub fn still_there(before: &[Program], shell: Option<u32>, terminal: Option<&str>) -> Vec<Program> {
        let rows = table();
        let mut left = programs_in(&rows, shell, terminal);
        for program in before {
            let same = rows.iter().any(|row| row.pid == program.pid && row.group == program.group);
            if same && !left.contains(program) {
                left.push(*program);
            }
        }
        left
    }

    fn signal(programs: &[Program], signal: Option<Signal>) -> bool {
        let mut reached = false;
        for program in programs {
            if let Ok(pid) = i32::try_from(program.pid) {
                reached |= matches!(kill(Pid::from_raw(pid), signal), Ok(()) | Err(Errno::EPERM));
            }
        }
        reached
    }

    pub fn hang_up(programs: &[Program]) {
        signal(programs, Some(Signal::SIGHUP));
        signal(programs, Some(Signal::SIGCONT));
    }

    pub fn end_now(programs: &[Program]) {
        signal(programs, Some(Signal::SIGKILL));
    }

    pub fn any_left(programs: &[Program]) -> bool {
        signal(programs, None)
    }

    pub fn works_in_front(master: &dyn MasterPty, shell: Option<u32>) -> bool {
        match (master.process_group_leader().and_then(|front| u32::try_from(front).ok()), shell) {
            (Some(front), Some(shell)) => front != shell,
            _ => true,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_programs_of_a_terminal_are_the_shell_its_children_and_all_on_its_name() {
            let rows = rows_of(
                "  700     1   700 ??\n  900   700   900 ttys004\n  910   900   910 ttys004\n  911   910   910 ttys004\n  \
                 920     1   920 ttys004\n  921   920   921 ??\n  930   900   930 ??\n  940   700   940 ttys0041\n",
            );
            let numbers = |shell, terminal| {
                let mut pids: Vec<u32> = programs_in(&rows, shell, terminal).iter().map(|program| program.pid).collect();
                pids.sort_unstable();
                pids
            };
            assert_eq!(numbers(Some(900), Some("ttys004")), [900, 910, 911, 920, 921, 930]);
            assert_eq!(numbers(None, Some("ttys009")), [] as [u32; 0]);
            assert_eq!(numbers(Some(900), None), [900, 910, 911, 930]);
        }
    }
}

#[cfg(windows)]
mod windows {
    use codebot_bridge::process_tree::{running_tree, stop_now};
    use portable_pty::MasterPty;

    pub type Program = u32;

    pub fn listed(shell: Option<u32>, _terminal: Option<&str>) -> Vec<Program> {
        shell.map(running_tree).unwrap_or_default()
    }

    pub fn still_there(_before: &[Program], shell: Option<u32>, terminal: Option<&str>) -> Vec<Program> {
        listed(shell, terminal)
    }

    pub fn hang_up(programs: &[Program]) {
        end_now(programs);
    }

    pub fn end_now(programs: &[Program]) {
        if !programs.is_empty() {
            stop_now(programs);
        }
    }

    pub fn any_left(_programs: &[Program]) -> bool {
        false
    }

    pub fn works_in_front(_master: &dyn MasterPty, _shell: Option<u32>) -> bool {
        true
    }
}
