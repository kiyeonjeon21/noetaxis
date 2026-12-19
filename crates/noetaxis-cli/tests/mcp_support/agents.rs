//! Agent blocks for the tests of `noetaxis mcp` bound to one: the fake
//! Claude Code of the daemon's tests as the Claude Code a real `noetaxisd`
//! runs, and the protocol request that creates an Agent block.
//!
//! The fake is the example `fake_claude` of `noetaxis-daemon`
//! (crates/noetaxis-daemon/examples/fake_claude.rs, whose documentation is
//! its specification): `cargo test --workspace` builds it at
//! `target/<profile>/examples/fake_claude`, beside the directory of the
//! `noetaxis` binary under test.
//! When it is absent, as in `cargo test -p noetaxis-cli` alone,
//! [`FakeClaude::install`] prints a notice and answers `None`, so the test
//! returns, unless `CI` is set, where it fails, as the support module's
//! `noetaxisd` does.
//!
//! [`FakeClaude::install`] links the fake as `claude` in a directory of the
//! test's own, which a daemon started with `--claude-code`
//! ([`FakeClaude::path`]) runs for every turn of an Agent block;
//! [`FakeClaude::play`] writes the turns it plays, one per start, and
//! [`FakeClaude::tell`] lets a turn waiting on a `wait` step go on.
//! In its MCP client mode the fake launches the `noetaxis mcp` the daemon's
//! run-local MCP configuration names and calls its tools, recording each
//! call in [`FakeClaude::file`] `.mcp`.
//!
//! [`request`] sends one protocol request to the local listener with the
//! local token, as one plain HTTP/1.1 request on its own connection, and
//! [`create_agent`] creates an Agent block with it.
//!
//! It is not part of tests/mcp_support/mod.rs, which every `noetaxis mcp`
//! test includes and uses whole: a test binary of Agent blocks includes it
//! with `#[path = "mcp_support/agents.rs"] mod agent_support;` and uses all
//! of it.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

/// How long a request waits for its answer.
const ANSWER_DEADLINE: Duration = Duration::from_secs(120);

/// The fake Claude Code of one test.
pub struct FakeClaude {
    /// The path the daemon starts: a symbolic link to the built fake.
    path: PathBuf,
}

impl FakeClaude {
    /// Links the built fake as `<dir>/claude`, creating `dir`; `None`, after
    /// a notice naming `suite`, when the fake is not built outside CI.
    pub fn install(dir: &Path, suite: &str) -> Option<Self> {
        let built = Path::new(env!("CARGO_BIN_EXE_noetaxis"))
            .with_file_name("examples")
            .join("fake_claude");
        if !built.is_file() {
            assert!(
                std::env::var_os("CI").is_none_or(|value| value.is_empty()),
                "{} is not built, and CI is set, so the {suite} tests cannot be skipped; run \
                 them with `cargo test --workspace`, which builds it",
                built.display()
            );
            // Written to the stderr handle rather than with eprintln!, which
            // the test harness captures.
            static NOTICE: Once = Once::new();
            NOTICE.call_once(|| {
                let notice = format!(
                    "notice: the fake Claude Code {} is not built, so the {suite} tests are \
                     skipped; run them with `cargo test --workspace`\n",
                    built.display()
                );
                std::io::stderr().write_all(notice.as_bytes()).unwrap();
            });
            return None;
        }
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("claude");
        symlink(&built, &path).unwrap();
        Some(Self { path })
    }

    /// The executable to give `noetaxisd run --claude-code`.
    pub fn path(&self) -> &str {
        self.path.to_str().unwrap()
    }

    /// The file beside the fake with the suffix `suffix`, such as `.mcp`.
    pub fn file(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(suffix);
        PathBuf::from(name)
    }

    /// Writes the turns `turns` the fake plays, the n-th start the n-th turn;
    /// each start reads them when it starts.
    pub fn play(&self, turns: &[Value]) {
        fs::write(
            self.file(".scenario"),
            json!({ "turns": turns }).to_string(),
        )
        .unwrap();
    }

    /// Lets a turn waiting on the step `{"wait": name}` go on.
    pub fn tell(&self, name: &str) {
        fs::write(self.file(&format!(".{name}")), "").unwrap();
    }
}

/// Sends `method path` to the local listener at `address` with the local
/// token `token`, the idempotency key `key` and the JSON body `body` when
/// given, as one HTTP/1.1 request on its own connection; the status and the
/// JSON body of the answer.
pub fn request(
    address: &str,
    token: &str,
    method: &str,
    path: &str,
    key: Option<&str>,
    body: Option<&Value>,
) -> (u16, Value) {
    let body = body.map(Value::to_string).unwrap_or_default();
    let key = key
        .map(|key| format!("Idempotency-Key: {key}\r\n"))
        .unwrap_or_default();
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(ANSWER_DEADLINE)).unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
         {key}Content-Type: application/json\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let (head, body) = answer
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("not an HTTP answer: {answer}"));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("no status in {head}"));
    (status, serde_json::from_str(body).unwrap())
}

/// Creates an Agent block in the session `session_id` of the daemon at
/// `address` with the first message `message`, under a fresh idempotency
/// key, which must succeed, and answers its ID.
pub fn create_agent(address: &str, token: &str, session_id: &str, message: &str) -> String {
    static KEYS: AtomicU64 = AtomicU64::new(0);
    let (status, created) = request(
        address,
        token,
        "POST",
        &format!("/v1/sessions/{session_id}/agent-blocks"),
        Some(&format!("agent-{}", KEYS.fetch_add(1, Ordering::Relaxed))),
        Some(&json!({ "message": message })),
    );
    assert_eq!(status, 200, "{created}");
    assert_eq!(created["agent"]["state"], "running", "{created}");
    created["agent"]["id"].as_str().unwrap().to_owned()
}
