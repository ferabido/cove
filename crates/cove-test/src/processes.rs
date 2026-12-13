//! Child processes of the test process, and the registry of the ones the harness started itself.
//!
//! The server runs inside the test process, so a program it started would be a child of the test process.
//! The harness starts client programs too ([`crate::clients`]); every such spawn is recorded here, under
//! the same lock that [`unexpected_child_processes`] holds while it reads the process table. So a client
//! started by another test running at the same time in the same binary is never mistaken for a process of
//! the server, and what is left is what the server (or a test bypassing the harness) started.
//!
//! Linux only: the list comes from `/proc/self/task/*/children` (or, without that file, from the parent
//! pid in `/proc/*/stat`). On other systems the lists are empty; CI runs on Linux.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Pids of the running processes the harness started and has not yet waited for.
static HARNESS_PIDS: Mutex<BTreeSet<u32>> = Mutex::new(BTreeSet::new());

fn harness_pids() -> MutexGuard<'static, BTreeSet<u32>> {
    // A panicking test must not take the registry down with it.
    HARNESS_PIDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A child process of the test process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildProcess {
    /// Its process id.
    pub pid: u32,
    /// Its command line, or `[name]` when that is not available (for example for a zombie).
    pub command: String,
}

impl fmt::Display for ChildProcess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pid {}: {}", self.pid, self.command)
    }
}

/// Spawns `command` and records the child as started by the harness. The only way the harness starts a
/// program.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    let mut pids = harness_pids();
    let child = command.spawn()?;
    pids.insert(child.id());
    Ok(child)
}

/// Removes a harness child from the registry after it has been waited for (its pid may be reused).
pub(crate) fn forget(pid: u32) {
    harness_pids().remove(&pid);
}

/// Every child process of the test process, the harness's clients included.
pub fn all_child_processes() -> Vec<ChildProcess> {
    list_children()
}

/// The child processes of the test process that the harness did not start: the processes started by the
/// server (or by a test that bypassed the harness). Empty while the server keeps the no-process rule.
pub fn unexpected_child_processes() -> Vec<ChildProcess> {
    let pids = harness_pids();
    list_children()
        .into_iter()
        .filter(|child| !pids.contains(&child.pid))
        .collect()
}

/// Panics with the list of [`unexpected_child_processes`] when there are any.
#[track_caller]
pub fn assert_no_child_processes() {
    let found = unexpected_child_processes();
    if !found.is_empty() {
        let list: Vec<String> = found.iter().map(ChildProcess::to_string).collect();
        panic!(
            "the server started {} process(es); it must start none (CLAUDE.md):\n  {}",
            found.len(),
            list.join("\n  ")
        );
    }
}

#[cfg(target_os = "linux")]
fn list_children() -> Vec<ChildProcess> {
    let mut pids = BTreeSet::new();
    let mut have_children_files = false;
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            // A thread may end between listing and reading; skip it.
            if let Ok(text) = std::fs::read_to_string(task.path().join("children")) {
                have_children_files = true;
                pids.extend(parse_pid_list(&text));
            }
        }
    }
    if !have_children_files {
        // Kernels without CONFIG_PROC_CHILDREN: look for processes whose parent is this process.
        let me = std::process::id();
        if let Ok(entries) = std::fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
                if parse_stat_ppid(&stat) == Some(me) {
                    pids.insert(pid);
                }
            }
        }
    }
    pids.into_iter()
        .map(|pid| ChildProcess {
            pid,
            command: command_line(pid),
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn list_children() -> Vec<ChildProcess> {
    Vec::new()
}

/// The pids of a `/proc/<pid>/task/<tid>/children` file: numbers separated by spaces.
fn parse_pid_list(text: &str) -> impl Iterator<Item = u32> + '_ {
    text.split_ascii_whitespace().filter_map(|p| p.parse().ok())
}

/// The parent pid of a `/proc/<pid>/stat` line: `pid (comm) state ppid ...`; `comm` may hold spaces and
/// parentheses, so the fields are counted after the last `)`.
fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_ascii_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "linux")]
fn command_line(pid: u32) -> String {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let args: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    if args.is_empty() {
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        format!("[{}]", comm.trim())
    } else {
        args.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_lists_and_stat_lines_are_parsed() {
        assert_eq!(parse_pid_list("12 345 6 ").collect::<Vec<_>>(), [12, 345, 6]);
        assert_eq!(parse_pid_list("").count(), 0);
        assert_eq!(parse_stat_ppid("4242 (git) S 17 4242 17 0 -1"), Some(17));
        assert_eq!(parse_stat_ppid("4242 (a b) c)) R 99 1 1"), Some(99));
        assert_eq!(parse_stat_ppid("garbage"), None);
    }

    #[test]
    fn the_test_process_itself_is_never_listed() {
        let me = std::process::id();
        assert!(all_child_processes().iter().all(|c| c.pid != me));
    }
}
