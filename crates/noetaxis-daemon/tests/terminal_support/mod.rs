//! Children for the PTY host tests, and reading their output up to a marker.
//!
//! Every child of [`sh`] is a `/bin/sh -c` script with `PATH` as its only
//! variable, and every script whose output a test follows live starts with
//! `read go`: the child prints nothing until the test subscribed to its
//! output and wrote a line, so no output comes before a reader exists.
//! [`read_until`] waits for a marker in the output and [`exit`] for the
//! child to end, each with a deadline of [`DEADLINE`]; no fixed sleep gates
//! an assertion.
//! Every chunk [`read_until`] reads must start at the offset right after the
//! one before, so a gap or a duplicate in a subscription fails the test.
//!
//! Every test binary that includes this module uses all of it.

use std::time::Duration;

use noetaxis_daemon::terminal::emulator::Subscription;
use noetaxis_daemon::terminal::pty::{Exit, PtyCommand};
use noetaxis_daemon::terminal::{HostOptions, Size, TerminalHost};
use tokio::time::timeout;

/// How long a test waits for output or an exit before it fails.
pub const DEADLINE: Duration = Duration::from_secs(60);

/// The size the tests' PTYs start with.
pub const SIZE: Size = Size { rows: 24, cols: 80 };

/// The `PATH` of every child of [`sh`]: the directories `stty`, `dd` and
/// the other tools the scripts run are in on macOS and Linux.
pub const PATH: &str = "/usr/bin:/bin";

/// `/bin/sh -c script` on a PTY of `size`, with `PATH` as its only
/// variable.
pub fn sh(script: &str, size: Size) -> PtyCommand {
    PtyCommand::new("/bin/sh", size)
        .args(["-c", script])
        .env("PATH", PATH)
}

/// Spawns `command` on a host with the default options.
pub async fn spawn(command: PtyCommand) -> TerminalHost {
    TerminalHost::spawn(command, HostOptions::default())
        .await
        .unwrap()
}

/// Reads `output` until what it read holds `marker`, and returns all of it.
pub async fn read_until(output: &mut Subscription, marker: &[u8]) -> Vec<u8> {
    let mut seen = Vec::new();
    let reading = async {
        loop {
            let expected = output.offset();
            match output.recv().await {
                Ok(Some(chunk)) => {
                    assert_eq!(chunk.offset, expected, "a chunk out of sequence");
                    assert!(!chunk.bytes.is_empty(), "an empty chunk");
                    // Only the new bytes and the end of the old ones can
                    // complete the marker.
                    let from = seen.len().saturating_sub(marker.len());
                    seen.extend_from_slice(&chunk.bytes);
                    if seen[from..]
                        .windows(marker.len())
                        .any(|window| window == marker)
                    {
                        return;
                    }
                }
                Ok(None) => panic!(
                    "the output ended before {:?}; it was {:?}",
                    String::from_utf8_lossy(marker),
                    String::from_utf8_lossy(&seen)
                ),
                Err(error) => panic!("the reader failed: {error}"),
            }
        }
    };
    if timeout(DEADLINE, reading).await.is_err() {
        panic!(
            "no {:?} in the output within {DEADLINE:?}; it was {:?}",
            String::from_utf8_lossy(marker),
            String::from_utf8_lossy(&seen)
        );
    }
    seen
}

/// Waits for the host's child to end, reaps it and returns how it ended.
pub async fn exit(host: &mut TerminalHost) -> Exit {
    match timeout(DEADLINE, host.wait()).await {
        Ok(exit) => exit.unwrap(),
        Err(_) => panic!("the child did not end within {DEADLINE:?}"),
    }
}
