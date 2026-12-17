//! Signals to a real `noetaxisd run` and its exit status, for the tests of
//! recovery and graceful shutdown.
//!
//! [`send`] runs the system's `kill -s <SIGNAL> <PID>` with
//! [`std::process::Command`], so no test needs unsafe code to signal a
//! process, and [`exit`] waits, polling every [`EXIT_POLL`] until
//! [`DEADLINE`], for the daemon to end and returns its exit status with
//! what it wrote; no fixed sleep gates an assertion, only the exit the
//! operating system reports.
//!
//! It is not part of `daemon_support/mod.rs`, which every daemon protocol
//! test includes and uses whole: a test binary that signals a daemon
//! includes it with `#[path = "daemon_support/signals.rs"] mod
//! signal_support;` beside `mod daemon_support;` at its root, and uses all
//! of it.

use std::process::{Command, ExitStatus};
use std::sync::mpsc::RecvTimeoutError;
use std::thread;
use std::time::{Duration, Instant};

use crate::daemon_support::{DEADLINE, Daemon};

/// How long [`exit`] pauses between two checks of the daemon's process.
pub const EXIT_POLL: Duration = Duration::from_millis(20);

/// How a daemon ended.
pub struct Exited {
    /// Its exit status.
    pub status: ExitStatus,
    /// Its whole stdout, the readiness line included.
    pub stdout: String,
    /// Its whole stderr.
    pub stderr: String,
}

/// Sends the signal `name`, such as `TERM`, `INT` or `KILL`, to the
/// daemon's process.
pub fn send(daemon: &Daemon, name: &str) {
    let status = Command::new("kill")
        .args(["-s", name, &daemon.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -s {name} failed: {status:?}");
}

/// Waits for the daemon's process to end and returns its exit status and
/// what it wrote.
pub fn exit(mut daemon: Daemon) -> Exited {
    let started = Instant::now();
    let status = loop {
        if let Some(status) = daemon.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            started.elapsed() < DEADLINE,
            "noetaxisd did not exit within {DEADLINE:?}"
        );
        thread::sleep(EXIT_POLL);
    };
    let mut stdout = format!("{}\n", daemon.readiness);
    loop {
        match daemon.stdout.recv_timeout(DEADLINE) {
            Ok(line) => {
                stdout.push_str(&line);
                stdout.push('\n');
            }
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                panic!("the stdout of noetaxisd did not end within {DEADLINE:?}")
            }
        }
    }
    let stderr = daemon.stderr.recv_timeout(DEADLINE).unwrap();
    Exited {
        status,
        stdout,
        stderr,
    }
}
