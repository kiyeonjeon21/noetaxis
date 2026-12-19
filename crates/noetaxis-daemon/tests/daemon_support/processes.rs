//! The processes of a real `noetaxisd run` and of its terminals, measured
//! from outside the daemon, for the leak tests of terminal blocks.
//!
//! [`descriptors`] counts the open file descriptors of a process: the
//! entries of `/proc/<PID>/fd` where the system has that directory (Linux),
//! else the numeric descriptors `lsof -p <PID>` lists (macOS), so the count
//! is read by the system, never by the daemon.
//! A test takes its baseline with [`settled_descriptors`] once every client
//! connection it opened is dropped, after a first terminal was created and
//! ended so the descriptors the daemon opens once, on first use, are in it;
//! [`wait_descriptors_at_most`] then polls until the count is back at most
//! at that baseline, every [`POLL_INTERVAL`] until [`DEADLINE`], since the
//! daemon closes a connection only once it reads the client's end.
//! [`state`] reads a process's state with `ps`, `None` once no process has
//! the ID, not even a zombie; [`parent`] its parent's ID; [`children`] the
//! processes whose parent a process is; and [`wait_gone`] waits until no
//! process has an ID.
//! No fixed sleep gates an assertion: every wait is for a count or a state
//! the system reports.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary that measures processes
//! includes it with `#[path = "daemon_support/processes.rs"] mod
//! process_support;` beside `mod daemon_support;` at its root, and uses all
//! of it.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::daemon_support::DEADLINE;

/// How long a poll pauses before it reads again.
pub const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How many reads in a row [`settled_descriptors`] needs to agree.
const SETTLED_READS: usize = 3;

/// How many file descriptors the process `pid` has open.
pub fn descriptors(pid: u32) -> usize {
    let proc_fd = format!("/proc/{pid}/fd");
    if Path::new("/proc/self/fd").is_dir() {
        return fs::read_dir(&proc_fd)
            .unwrap_or_else(|error| panic!("cannot read {proc_fd}: {error}"))
            .count();
    }
    let output = Command::new("lsof")
        .args(["-n", "-P", "-F", "f", "-p", &pid.to_string()])
        .output()
        .unwrap_or_else(|error| panic!("cannot run lsof: {error}"));
    let listed = String::from_utf8(output.stdout).unwrap();
    let count = listed
        .lines()
        .filter_map(|line| line.strip_prefix('f'))
        .filter(|descriptor| descriptor.parse::<u32>().is_ok())
        .count();
    assert!(count > 0, "lsof listed no descriptor of {pid}: {listed}");
    count
}

/// The descriptor count of the process `pid` once [`SETTLED_READS`] reads
/// in a row agree.
pub fn settled_descriptors(pid: u32) -> usize {
    let started = Instant::now();
    let mut last = descriptors(pid);
    let mut agreeing = 1;
    while agreeing < SETTLED_READS {
        assert!(
            started.elapsed() < DEADLINE,
            "the descriptors of {pid} did not settle within {DEADLINE:?}, last {last}"
        );
        thread::sleep(POLL_INTERVAL);
        let count = descriptors(pid);
        if count == last {
            agreeing += 1;
        } else {
            last = count;
            agreeing = 1;
        }
    }
    last
}

/// Waits until the process `pid` has at most `baseline` descriptors open;
/// `what` names the moment in the failure.
pub fn wait_descriptors_at_most(pid: u32, baseline: usize, what: &str) {
    let started = Instant::now();
    loop {
        let count = descriptors(pid);
        if count <= baseline {
            return;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "{what}: noetaxisd ({pid}) still has {count} descriptors open after \
             {DEADLINE:?}, not its baseline {baseline}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}

/// The state `ps` reports for the process `pid`, such as `S` or `Z` for a
/// zombie, or `None` when no process has the ID.
pub fn state(pid: u32) -> Option<String> {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap_or_else(|error| panic!("cannot run ps: {error}"));
    let state = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    (!state.is_empty()).then_some(state)
}

/// The ID of the parent of the process `pid`, which must exist.
pub fn parent(pid: u32) -> u32 {
    let output = Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .unwrap_or_else(|error| panic!("cannot run ps: {error}"));
    let text = String::from_utf8(output.stdout).unwrap();
    text.trim()
        .parse()
        .unwrap_or_else(|error| panic!("no parent of {pid} in {text:?}: {error}"))
}

/// The IDs of the processes whose parent is `pid`, zombies included.
pub fn children(pid: u32) -> Vec<u32> {
    let output = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid="])
        .output()
        .unwrap_or_else(|error| panic!("cannot run ps: {error}"));
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let child: u32 = fields.next()?.parse().ok()?;
            let parent: u32 = fields.next()?.parse().ok()?;
            (parent == pid).then_some(child)
        })
        .collect()
}

/// Waits until no process has the ID `pid`, not even a zombie.
pub fn wait_gone(pid: u32) {
    let started = Instant::now();
    while let Some(state) = state(pid) {
        assert!(
            started.elapsed() < DEADLINE,
            "process {pid} is still there after {DEADLINE:?}, in the state {state}"
        );
        thread::sleep(POLL_INTERVAL);
    }
}
