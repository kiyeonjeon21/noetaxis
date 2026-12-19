//! Shared support of the `noetaxis mcp` tests: a real `noetaxisd`, the
//! `noetaxis daemon` client to set up its workspaces and sources, and a
//! scripted rmcp client over the stdin and stdout of a `noetaxis mcp` child.
//!
//! The daemon is the `noetaxisd` binary next to the `noetaxis` binary under
//! test, which `cargo test --workspace` builds with it.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone, [`noetaxisd`]
//! prints a notice and the test returns without testing anything; with `CI`
//! set it fails instead, as tests/daemon_client.rs does.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR` ([`scratch`]), listening on a port the operating
//! system chose, with the owner-only file secret backend, so no test touches
//! an OS keyring.
//! [`Daemon`] keeps the daemon's stderr, its log, and also starts a daemon
//! with a remote listener.
//! No fixed sleep gates an assertion: every wait is for the readiness line,
//! an answer, an output line or an exit, with the deadline [`DEADLINE`]; the
//! only sleep is the pause of a poll loop bounded by it.
//!
//! The scripted client, [`Mcp`] with [`success`] and [`text`], is the
//! submodule tests/mcp_support/client.rs, which a test with its own daemon
//! can include alone; see it.
//! The fake Claude Code and the creation of an Agent block, for a server
//! bound to an Agent block with `--agent-block`, are tests/mcp_support/agents.rs,
//! which a test that needs them includes beside this module, or without it
//! as tests/daemon_agent.rs does; see it.
//!
//! Every test binary that includes this module uses all of it.

#[path = "../../../noetaxis-daemon/tests/scratch_support/mod.rs"]
mod scratch_support;

mod client;

use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;

use rmcp::model::CallToolResult;

pub use client::{DEADLINE, Mcp, noetaxis, success, text};
pub use scratch_support::Scratch;

/// The `noetaxisd` binary next to the `noetaxis` binary under test, or
/// `None` when it is absent outside CI; `suite` names the tests in the
/// notice.
pub fn noetaxisd(suite: &str) -> Option<PathBuf> {
    let path = noetaxis().with_file_name("noetaxisd");
    if path.is_file() {
        return Some(path);
    }
    if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
        panic!(
            "{} is not built, and CI is set, so the {suite} tests cannot be skipped; run them \
             with `cargo test --workspace`, which builds noetaxisd",
            path.display()
        );
    }
    // Written to the stderr handle rather than with eprintln!, which the test
    // harness captures, so the notice shows in a normal `cargo test` run.
    static NOTICE: Once = Once::new();
    NOTICE.call_once(|| {
        let notice = format!(
            "notice: {} is not built, so the {suite} tests are skipped; run them with `cargo \
             test --workspace`\n",
            path.display()
        );
        std::io::stderr().write_all(notice.as_bytes()).unwrap();
    });
    None
}

/// A fresh directory for the test `test` of the group `group`.
pub fn scratch(group: &str, test: &str) -> Scratch {
    let dir = scratch_support::scratch(group, test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// The repository's root directory, canonical.
pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The absolute path of the core's SQLite fixture, whose foreign keys are
/// `Orders."Customer ID"`, `OrderItems.order_id` and `OrderItems.sku`, with
/// the composite one of `Shipments` and its inferred relationship
/// `Shipments.order_id->Orders.id`.
pub fn sqlite_file() -> PathBuf {
    repository().join("crates/noetaxis-core/tests/fixtures/sample.db")
}

/// The absolute path of the CSV fixtures, whose known relationships are
/// `payments.user_id->users.id` and `events.user_id->users.id`.
pub fn csv_dir() -> PathBuf {
    repository().join("fixtures/data")
}

/// The lines of `reader`, read on a thread.
fn lines_of(reader: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    lines
}

/// A `noetaxisd run` child, killed and waited for when dropped.
pub struct Daemon {
    child: Child,
    /// The `noetaxisd` binary it runs, which also runs its administrative
    /// commands ([`Daemon::admin`]).
    binary: PathBuf,
    /// Every byte of its stderr, its log, once it has exited; `None` once
    /// [`Daemon::stop`] took it.
    log: Option<Receiver<Vec<u8>>>,
    /// Its readiness line, `noetaxisd ready listen=<HOST:PORT> ...`.
    pub readiness: String,
    /// Its state directory.
    pub state_dir: PathBuf,
}

impl Daemon {
    /// Starts `noetaxisd run` on `state_dir` with an ephemeral loopback port,
    /// the file secret backend and `extra` arguments of `run`, and waits for
    /// its readiness line.
    ///
    /// With `--remote-listen` among `extra`, the remote line that comes right
    /// before the readiness line is skipped; the remote address is in the
    /// state directory's `remote-address` file and the fingerprint in every
    /// enrollment payload.
    /// With `--log-level` among `extra`, the log is what [`Daemon::stop`]
    /// returns.
    pub fn start(binary: &Path, state_dir: &Path, extra: &[&str]) -> Self {
        let mut child = Command::new(binary)
            .arg("--state-dir")
            .arg(state_dir)
            .args(["run", "--listen", "127.0.0.1:0"])
            .args(extra)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_EVENT_RETENTION")
            .env_remove("NOETAXIS_EVENT_BUFFER")
            .env_remove("NOETAXIS_LOG_LEVEL")
            .env_remove("PGPASSWORD")
            .env("NOETAXIS_SECRET_BACKEND", "file")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (sender, log) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            let _ = sender.send(bytes);
        });
        let lines = lines_of(child.stdout.take().unwrap());
        let next = || match lines.recv_timeout(DEADLINE) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => panic!("no readiness line within {DEADLINE:?}"),
            Err(RecvTimeoutError::Disconnected) => panic!("noetaxisd exited before it was ready"),
        };
        let mut readiness = next();
        if readiness.starts_with("noetaxisd remote listen=") {
            readiness = next();
        }
        assert!(
            readiness.starts_with("noetaxisd ready listen="),
            "not a readiness line: {readiness}"
        );
        Self {
            child,
            binary: binary.to_path_buf(),
            log: Some(log),
            readiness,
            state_dir: state_dir.to_path_buf(),
        }
    }

    /// Kills the daemon and waits for it, as a crash would stop it, and
    /// returns its whole log, empty after the first call; its address and
    /// token files stay behind.
    pub fn stop(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let Some(log) = self.log.take() else {
            return String::new();
        };
        let bytes = log
            .recv_timeout(DEADLINE)
            .unwrap_or_else(|_| panic!("the stderr of noetaxisd did not end within {DEADLINE:?}"));
        String::from_utf8(bytes).unwrap()
    }

    /// The local token the daemon minted, which no output may show.
    pub fn token(&self) -> String {
        fs::read_to_string(self.state_dir.join("local-token"))
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// The administrative command `noetaxisd --state-dir <STATE_DIR> <args>`
    /// on the daemon's store, such as `workspace policy set` or `device
    /// token`, run to its end beside the running daemon.
    pub fn admin(&self, args: &[&str]) -> Output {
        Command::new(&self.binary)
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// `noetaxis daemon --state-dir <STATE_DIR> <args>`, run to its end.
    pub fn client(&self, args: &[&str]) -> Output {
        Command::new(noetaxis())
            .arg("daemon")
            .arg("--state-dir")
            .arg(&self.state_dir)
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    /// The ID of the `ok <ID> ...` line of `noetaxis daemon <args>`, which
    /// must succeed.
    pub fn create(&self, args: &[&str]) -> String {
        let output = self.client(args);
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("ok "))
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_else(|| panic!("no ok line for {args:?}"))
            .to_owned()
    }

    /// A new workspace named `name` and a new open session of it.
    pub fn workspace(&self, name: &str) -> (String, String) {
        let workspace_id = self.create(&["workspace", "create", name]);
        let session_id = self.create(&["session", "create", &workspace_id]);
        (workspace_id, session_id)
    }

    /// Registers the source `name` of `kind` at `location` in the workspace
    /// `workspace_id` and returns its ID.
    pub fn register(&self, workspace_id: &str, name: &str, kind: &str, location: &Path) -> String {
        self.create(&[
            "source",
            "register",
            workspace_id,
            name,
            location.to_str().unwrap(),
            "--kind",
            kind,
        ])
    }

    /// Discovers the source `source_id`, recording revision 1 of its graph.
    pub fn discover(&self, source_id: &str) {
        self.create(&["source", "discover", source_id]);
    }

    /// The graph file the daemon keeps for the source `source_id`.
    pub fn graph(&self, source_id: &str) -> PathBuf {
        self.state_dir
            .join("graphs")
            .join(format!("{source_id}.sqlite3"))
    }

    /// The arguments of `noetaxis mcp` bound to `workspace_id` and
    /// `session_id` of this daemon, as a local client.
    pub fn mcp_args(&self, workspace_id: &str, session_id: &str) -> Vec<OsString> {
        vec![
            "--state-dir".into(),
            self.state_dir.clone().into(),
            "--workspace".into(),
            workspace_id.into(),
            "--session".into(),
            session_id.into(),
        ]
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if thread::panicking() {
            // A test that failed already must not fail again here.
            let _ = self.child.kill();
            let _ = self.child.wait();
        } else {
            self.stop();
        }
    }
}

/// `noetaxis mcp <args>` with stdin closed, run to its end, for a server
/// that refuses to start.
pub fn mcp_output(args: &[OsString]) -> Output {
    Command::new(noetaxis())
        .arg("mcp")
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .env_remove("NOETAXIS_DEVICE")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The code and message of the failed tool result `result`, checked:
/// `isError` true, the one error object as structured content and as text,
/// and a message that is not empty.
pub fn failure(result: &CallToolResult) -> (String, String) {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let structured = result.structured_content.clone().unwrap();
    let object = structured.as_object().unwrap();
    assert_eq!(object.len(), 1, "{structured}");
    let error = structured["error"].as_object().unwrap();
    assert_eq!(error.len(), 2, "{structured}");
    let code = error["code"].as_str().unwrap().to_owned();
    let message = error["message"].as_str().unwrap().to_owned();
    assert!(!code.is_empty() && !message.is_empty(), "{structured}");
    assert_eq!(text(result), structured.to_string());
    (code, message)
}
