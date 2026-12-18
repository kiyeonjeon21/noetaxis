//! No zombie and no leaked file descriptor once a PTY host is done with its
//! child: after the child exited and was reaped, and after the host was shut
//! down or dropped while the child still ran, each case a test of its own.
//!
//! This is a test binary of its own, so that no other test binary opens or
//! closes descriptors in the process while they are counted.
//! Its tests are plain `#[test]` functions that run through [`alone`]: each
//! takes [`COUNTING`] first, and only then builds its own multi-thread
//! runtime, counts and drops the runtime before it releases the lock, so no
//! other test's runtime (the driver's kqueue on macOS, epoll and eventfd on
//! Linux) opens or closes a descriptor while one test counts.
//! The baseline is taken after one warm-up child was spawned, reaped and
//! shut down on the test's runtime, because tokio's process driver and its
//! signal pipe open descriptors on the first child; the count must come back
//! to it after the case.
//!
//! A child's process ID is gone once `kill(pid, 0)` fails with `ESRCH`: the
//! call succeeds on a zombie, so a defunct child counts as present.
//! Both conditions are polled every [`POLL`] until [`DEADLINE`]; no fixed
//! sleep gates an assertion.

mod terminal_support;

use std::fs;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use noetaxis_daemon::terminal::TerminalHost;
use noetaxis_daemon::terminal::pty::{Exit, Signal};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use tokio::runtime::Builder;
use tokio::time::{Instant, sleep};

use terminal_support::{DEADLINE, SIZE, exit, read_until, sh};

/// Held by each test from before its runtime is built until after it is
/// dropped.
static COUNTING: Mutex<()> = Mutex::new(());

/// How long a test pauses between two checks of a condition it waits for.
const POLL: Duration = Duration::from_millis(10);

/// A child that waits for a line, prints `ready` and waits on `read` until
/// it is killed.
const RUNNING: &str = "read go; printf 'ready\\n'; while :; do read line; done";

/// The open file descriptors of this process.
fn descriptors() -> usize {
    fs::read_dir("/dev/fd").unwrap().count()
}

/// Whether a process with this ID exists, running or defunct.
fn present(pid: u32) -> bool {
    let pid = Pid::from_raw(i32::try_from(pid).unwrap()).unwrap();
    test_kill_process(pid) != Err(Errno::SRCH)
}

/// Waits until `condition` holds, or fails with `what`.
async fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < DEADLINE, "{what} within {DEADLINE:?}");
        sleep(POLL).await;
    }
}

/// Spawns, reaps and shuts down one child, so the descriptors tokio keeps
/// after its first child are open before the baseline is taken.
async fn warm_up() {
    let mut host = TerminalHost::spawn(sh("exit 0", SIZE)).await.unwrap();
    assert_eq!(exit(&mut host).await, Exit::Code(0));
    host.shutdown().await.unwrap();
}

/// A running child that printed `ready`, and its process ID.
async fn running() -> (TerminalHost, u32) {
    let mut host = TerminalHost::spawn(sh(RUNNING, SIZE)).await.unwrap();
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"ready").await;
    let pid = host.pid();
    assert!(present(pid), "the child {pid} runs");
    (host, pid)
}

/// Waits until neither the child nor a descriptor beyond `baseline` is
/// left.
async fn nothing_left(pid: u32, baseline: usize) {
    eventually(&format!("the child {pid} is gone"), || !present(pid)).await;
    eventually(&format!("the descriptors are back to {baseline}"), || {
        descriptors() == baseline
    })
    .await;
}

/// A child that exits on its own and is reaped.
async fn exited_and_reaped(baseline: usize) {
    let mut host = TerminalHost::spawn(sh("read go; printf 'done\\n'; exit 3", SIZE))
        .await
        .unwrap();
    let pid = host.pid();
    assert!(descriptors() > baseline, "the PTY is open");
    let mut output = host.subscribe().unwrap();
    host.write(b"go\n").await.unwrap();
    read_until(&mut output, b"done").await;
    drop(output);
    assert_eq!(exit(&mut host).await, Exit::Code(3));
    assert!(!present(pid), "the reaped child {pid} is gone");
    assert_eq!(host.shutdown().await.unwrap(), Exit::Code(3));

    nothing_left(pid, baseline).await;
}

/// A host shut down while its child runs.
async fn shut_down_while_running(baseline: usize) {
    let (host, pid) = running().await;
    assert_eq!(
        host.shutdown().await.unwrap(),
        Exit::Signal(Signal::Kill.number())
    );
    assert!(!present(pid), "the child {pid} was reaped by the shutdown");
    nothing_left(pid, baseline).await;
}

/// A host dropped while its child runs.
async fn dropped_while_running(baseline: usize) {
    let (host, pid) = running().await;
    drop(host);
    nothing_left(pid, baseline).await;
}

/// Runs `case` with the descriptor baseline, alone in the process: under
/// [`COUNTING`], on a runtime of its own that is built after the lock is
/// taken and dropped before it is released.
/// A test that failed leaves the lock poisoned; the next one takes it
/// anyway, since the runtime of the failed test is dropped by then.
fn alone<Case: Future<Output = ()>>(case: impl FnOnce(usize) -> Case) {
    let _counting = COUNTING.lock().unwrap_or_else(PoisonError::into_inner);
    let runtime = Builder::new_multi_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        warm_up().await;
        let baseline = descriptors();
        case(baseline).await;
    });
    drop(runtime);
}

#[test]
fn no_zombie_and_no_descriptor_after_the_child_exited_and_was_reaped() {
    alone(exited_and_reaped);
}

#[test]
fn no_zombie_and_no_descriptor_after_shutdown_while_the_child_ran() {
    alone(shut_down_while_running);
}

#[test]
fn no_zombie_and_no_descriptor_after_drop_while_the_child_ran() {
    alone(dropped_while_running);
}
