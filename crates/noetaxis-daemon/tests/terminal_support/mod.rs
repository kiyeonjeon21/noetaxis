//! Children for the PTY host tests, and reading their output up to a marker.
//!
//! Every child is a `/bin/sh -c` script, and every script that prints starts
//! with `read go`: the child prints nothing until the test subscribed to its
//! output and wrote a line, so no output comes before a reader exists.
//! [`read_until`] waits for a marker in the output and [`exit`] for the
//! child to end, each with a deadline of [`DEADLINE`]; no fixed sleep gates
//! an assertion.
//!
//! Every test binary that includes this module uses all of it.

use std::time::Duration;

use noetaxis_daemon::terminal::pty::{Exit, PtyCommand};
use noetaxis_daemon::terminal::{Chunk, Size, TerminalHost};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::timeout;

/// How long a test waits for output or an exit before it fails.
pub const DEADLINE: Duration = Duration::from_secs(60);

/// The size the tests' PTYs start with.
pub const SIZE: Size = Size { rows: 24, cols: 80 };

/// `/bin/sh -c script` on a PTY of `size`.
pub fn sh(script: &str, size: Size) -> PtyCommand {
    PtyCommand::new("/bin/sh", size).args(["-c", script])
}

/// Reads `output` until what it read holds `marker`, and returns all of it.
pub async fn read_until(output: &mut Receiver<Chunk>, marker: &[u8]) -> Vec<u8> {
    let mut seen = Vec::new();
    let reading = async {
        loop {
            match output.recv().await {
                Ok(chunk) => {
                    seen.extend_from_slice(&chunk);
                    if seen.windows(marker.len()).any(|window| window == marker) {
                        return;
                    }
                }
                Err(RecvError::Lagged(lost)) => panic!("the reader lost {lost} chunks"),
                Err(RecvError::Closed) => panic!(
                    "the output ended before {:?}; it was {:?}",
                    String::from_utf8_lossy(marker),
                    String::from_utf8_lossy(&seen)
                ),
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
