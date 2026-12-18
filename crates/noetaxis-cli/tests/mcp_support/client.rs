//! The scripted rmcp client of the `noetaxis mcp` tests, apart from the
//! daemon helpers of tests/mcp_support/mod.rs so a test with its own daemon,
//! such as the vertical slice (tests/daemon_slice.rs), can include it alone.
//!
//! [`Mcp`] spawns `noetaxis mcp` with piped stdin, stdout and stderr, gives
//! its stdout and stdin to rmcp's client as its transport, keeps every byte
//! of its stdout and of its stderr, and kills the child when it is dropped.
//! Every wait is bounded by [`DEADLINE`]; the only sleep is the pause of the
//! poll loop of [`Mcp::close`], bounded by it.
//!
//! Every test binary that includes this module uses all of it.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use rmcp::service::{RunningService, ServiceError};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::runtime::Runtime;

/// How long a test waits for a line, an answer or an exit before it fails.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// The `noetaxis` binary under test.
pub fn noetaxis() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_noetaxis"))
}

/// Waits for `child` to exit, polling until [`DEADLINE`].
fn wait_with_deadline(child: &mut Child, what: &str) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "{what} did not exit within {DEADLINE:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// A reader that keeps a copy of every byte it reads.
struct Recorded<R> {
    inner: R,
    record: Arc<Mutex<Vec<u8>>>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Recorded<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &polled {
            self.record
                .lock()
                .unwrap()
                .extend_from_slice(&buf.filled()[before..]);
        }
        polled
    }
}

/// A `noetaxis mcp` child and the rmcp client that completed the MCP
/// handshake with it over its stdin and stdout; the child is killed when
/// this is dropped.
pub struct Mcp {
    runtime: Runtime,
    client: Option<RunningService<RoleClient, ()>>,
    child: Child,
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Mcp {
    /// Spawns `noetaxis mcp <args>` and completes the MCP handshake with it.
    pub fn start(args: &[OsString]) -> Self {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut child = Command::new(noetaxis())
            .arg("mcp")
            .args(args)
            .env_remove("NOETAXIS_STATE_DIR")
            .env_remove("NOETAXIS_DEVICE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let mut child_stderr = child.stderr.take().unwrap();
        let kept = Arc::clone(&stderr);
        thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = child_stderr.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                kept.lock().unwrap().extend_from_slice(&buffer[..read]);
            }
        });
        let stdout = Arc::new(Mutex::new(Vec::new()));
        let stdin = child.stdin.take().unwrap();
        let child_stdout = child.stdout.take().unwrap();
        let record = Arc::clone(&stdout);
        let client = runtime.block_on(async move {
            let stdin = tokio::process::ChildStdin::from_std(stdin).unwrap();
            let child_stdout = tokio::process::ChildStdout::from_std(child_stdout).unwrap();
            let reader = Recorded {
                inner: child_stdout,
                record,
            };
            tokio::time::timeout(DEADLINE, ().serve((reader, stdin))).await
        });
        let client = match client {
            Ok(Ok(client)) => client,
            Ok(Err(error)) => panic!(
                "the MCP handshake failed: {error}; stderr: {}",
                String::from_utf8_lossy(&stderr.lock().unwrap())
            ),
            Err(_) => panic!("no MCP handshake within {DEADLINE:?}"),
        };
        Self {
            runtime,
            client: Some(client),
            child,
            stdout,
            stderr,
        }
    }

    fn client(&self) -> &RunningService<RoleClient, ()> {
        self.client.as_ref().unwrap()
    }

    /// The server's name and version from the handshake, whether it declared
    /// the tools capability, and the protocol revision negotiated.
    pub fn server(&self) -> (String, String, bool, String) {
        let info = self.client().peer_info().unwrap();
        let implementation = info.server_info.clone().unwrap();
        (
            implementation.name,
            implementation.version,
            info.capabilities.tools.is_some(),
            info.protocol_version.to_string(),
        )
    }

    /// Runs `future` on the client's runtime until [`DEADLINE`]; `what` names
    /// it when it does not end in time.
    fn wait<F: Future>(&self, what: &str, future: F) -> F::Output {
        self.runtime
            .block_on(async { tokio::time::timeout(DEADLINE, future).await })
            .unwrap_or_else(|_| panic!("no {what} within {DEADLINE:?}"))
    }

    /// Every tool the server lists.
    pub fn tools(&self) -> Vec<Tool> {
        self.wait("tools/list answer", self.client().list_all_tools())
            .unwrap()
    }

    /// Calls the tool `name` with `arguments`, a JSON object, and returns the
    /// JSON-RPC answer as the client received it.
    pub fn call_raw(&self, name: &str, arguments: Value) -> Result<CallToolResult, ServiceError> {
        let Value::Object(arguments) = arguments else {
            panic!("the arguments of {name} are not an object: {arguments}");
        };
        let params = CallToolRequestParams::new(name.to_owned()).with_arguments(arguments);
        self.wait(
            &format!("answer to {name}"),
            self.client().call_tool(params),
        )
    }

    /// Calls the tool `name` with `arguments` and returns its result, which
    /// must not be a JSON-RPC error.
    pub fn call(&self, name: &str, arguments: Value) -> CallToolResult {
        self.call_raw(name, arguments)
            .unwrap_or_else(|error| panic!("{name} answered a JSON-RPC error: {error}"))
    }

    /// Everything the server wrote on stdout so far.
    pub fn stdout(&self) -> String {
        String::from_utf8(self.stdout.lock().unwrap().clone()).unwrap()
    }

    /// Everything the server wrote on stderr so far.
    pub fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }

    /// Closes the client, so the server's stdin closes, and waits for the
    /// server to exit; returns its exit status.
    pub fn close(mut self) -> ExitStatus {
        if let Some(client) = self.client.take() {
            let _ = self.wait("closed client", client.cancel());
        }
        wait_with_deadline(&mut self.child, "noetaxis mcp")
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The structured content of the successful tool result `result`, checked:
/// `isError` false, an object with a boolean `truncated`, and a text
/// content that is the same compact JSON.
pub fn success(result: &CallToolResult) -> Value {
    assert_eq!(result.is_error, Some(false), "{result:?}");
    let structured = result.structured_content.clone().unwrap();
    assert!(
        structured.get("truncated").is_some_and(Value::is_boolean),
        "{structured}"
    );
    assert_eq!(text(result), structured.to_string());
    structured
}

/// The text of the one content block of `result`.
pub fn text(result: &CallToolResult) -> String {
    let [content] = result.content.as_slice() else {
        panic!("expected one content block: {result:?}");
    };
    content.as_text().unwrap().text.clone()
}
