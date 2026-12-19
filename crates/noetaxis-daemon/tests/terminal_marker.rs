//! The secret marker test of terminal blocks against a real `noetaxisd run
//! --remote-listen` at the most verbose log level: with a source password
//! the daemon reads from its environment, a source password stored in the
//! file secret backend, an enrolled device's secret and the local token all
//! in play, a full-screen terminal created and driven by that device and
//! followed by the device and the local owner shows none of them on any
//! surface of the terminal ([ADR 0021], [ADR 0025], [ADR 0040]).
//!
//! The scanned surfaces are:
//!
//! - the creation's answer, the terminal's status and the workspace's
//!   snapshot, as both listeners serve them;
//! - the terminal's snapshot message, while the program runs and after it
//!   ended, with its scrollback, from both listeners, and from a daemon
//!   restarted on the same state directory, which serves it from the
//!   persisted screen;
//! - the output stream of each listener: every byte and every message;
//! - the refusals of the output stream for a missing or misplaced
//!   credential;
//! - the persisted screen file, as bytes and as the screen and scrollback
//!   it decodes to, and every other file of the state directory, of which
//!   only the token file holds the local token and only the backend's item
//!   holds the stored password;
//! - the workspace's events, in the store with their payloads and on the
//!   event stream of each listener;
//! - the daemon's stdout and its log at `trace`, and those of the restarted
//!   daemon.
//!
//! A snapshot's screen is a grid of cells, one JSON object each, so its body
//! does not hold a printed text as contiguous bytes, and the screen file
//! holds libghostty-vt's binary snapshot, whose layout libghostty-vt does
//! not document: the scan rebuilds the text of every row of the screen and
//! of the scrollback, from the message and from the decoded file, and
//! searches it beside the raw bytes, with the rows joined both by line
//! breaks and without them, so a value a row wrapped is still found.
//! The scan is shown not to be vacuous: it finds each secret in a text that
//! holds it, finds the stored password in the backend's item and the token
//! in the token file, and finds a planted marker, which a second terminal
//! of the device is given as a variable and prints, in that terminal's
//! output stream, in its snapshot messages and in its decoded screen file.
//! The program of the scanned terminal prints its whole environment at its
//! end, so a secret the daemon passed to the process would be on screen.
//!
//! The test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on ports the operating system chose; every wait is
//! for a message, a response or a status, never for a fixed time.
//! A failing scan names the surface and the secret it found, never the text
//! around it.
//!
//! [ADR 0021]: ../../../docs/decisions/0021-credentials-and-secret-storage.md
//! [ADR 0025]: ../../../docs/decisions/0025-remote-transport-and-device-authentication.md
//! [ADR 0040]: ../../../docs/decisions/0040-persistent-terminal-blocks.md

mod daemon_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

#[path = "daemon_support/terminals.rs"]
mod terminal_support;

mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use noetaxis_core::Secret;
use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::secret::SecretBackend;
use noetaxis_daemon::secret::file::FileBackend;
use noetaxis_daemon::service::ITEM_PREFIX;
use noetaxis_daemon::service::terminals::{SCREEN_FILE, ScreenMeta};
use noetaxis_daemon::store::{NewSource, SourceKind, Store};
use noetaxis_daemon::terminal::snapshot::{Screen, Snapshot};
use noetaxis_protocol::local::{self, TOKEN_FILE, bearer};
use noetaxis_protocol::{
    CreateSessionResponse, CreateTerminalResponse, CreateWorkspaceResponse, ErrorCode,
    TerminalExitStatus, TerminalInputRequest, TerminalServerMessage, TerminalSnapshotResponse,
    TerminalState,
};
use serde_json::json;

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use remote_support::{Device, Follower, RemoteDaemon, TlsClient, tls_stream};
use scratch_support::Scratch;
use terminal_support::{
    ALTERNATE_SCREEN, Output, PARKED, Requests, create, expected_alternate_screen, key,
    screen_rows, sh, snapshot, status, wait_for_state, wait_persisted,
};

impl Requests for TlsClient {
    fn get(&mut self, path: &str) -> Reply {
        TlsClient::get(self, path)
    }

    fn post(&mut self, path: &str, key: Option<&str>, body: &str) -> Reply {
        TlsClient::post(self, path, key, body)
    }
}

/// The variable a registered source reads its password from, set in the
/// daemon's environment to a secret.
const PASSWORD_VARIABLE: &str = "NOETAXIS_TERMINAL_MARKER_PASSWORD";

/// The variable the planted terminal is given its marker in.
const PLANTED_VARIABLE: &str = "NOETAXIS_TERMINAL_MARKER_PLANTED";

/// How many rows of scrollback a snapshot asks for: more than any terminal
/// of this test prints.
const SCROLLBACK_ROWS: u64 = 1000;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its terminals start in `work`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-terminal-marker", test);
    fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// Whether `haystack` holds `needle`.
fn holds(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The secrets no terminal surface may show, each with the name a failing
/// scan reports instead of the value.
struct Secrets {
    named: Vec<(&'static str, String)>,
}

impl Secrets {
    /// The names of the secrets `haystack` holds.
    fn found(&self, haystack: &[u8]) -> Vec<&'static str> {
        self.named
            .iter()
            .filter(|(_, value)| holds(haystack, value))
            .map(|(name, _)| *name)
            .collect()
    }

    /// Fails, naming `surface` and the secrets, when `haystack` holds one.
    fn assert_absent(&self, surface: &str, haystack: &[u8]) {
        let found = self.found(haystack);
        assert!(found.is_empty(), "{surface} holds {}", found.join(", "));
    }
}

/// The text a person reads in `rows`, from the top: the rows joined by
/// line breaks, then joined without them, so a value that wrapped from one
/// row to the next is found in the second.
fn readable(rows: &[String]) -> Vec<u8> {
    format!("{}\n{}", rows.join("\n"), rows.join("")).into_bytes()
}

/// The text of the snapshot message `reply`, raw and as the scrollback and
/// screen rows it holds, which must be a success.
fn snapshot_text(reply: &Reply) -> (TerminalSnapshotResponse, Vec<u8>) {
    let taken: TerminalSnapshotResponse = reply.json();
    let mut rows = taken.scrollback.clone().unwrap_or_default();
    rows.extend(screen_rows(&taken.screen));
    let mut text = reply.body.clone().into_bytes();
    text.extend(readable(&rows));
    (taken, text)
}

/// The text of the rows of a decoded screen, as [`screen_rows`] reads a
/// snapshot's.
fn decoded_rows(screen: &Screen) -> Vec<String> {
    screen
        .cells
        .iter()
        .map(|row| {
            let text: String = row
                .iter()
                .map(|cell| {
                    if cell.text.is_empty() {
                        " "
                    } else {
                        cell.text.as_str()
                    }
                })
                .collect();
            text.trim_end().to_owned()
        })
        .collect()
}

/// The screen file of the terminal `id`, as its bytes followed by the text
/// of the scrollback and the screen it decodes to.
fn screen_file_text(state_dir: &Path, id: &str) -> Vec<u8> {
    let path = state_dir.join("terminals").join(id).join(SCREEN_FILE);
    let bytes = fs::read(&path).unwrap();
    let mut lines = bytes.splitn(3, |byte| *byte == b'\n');
    assert_eq!(lines.next(), Some(&b"noetaxis-terminal-screen 1"[..]));
    let meta: ScreenMeta = serde_json::from_slice(lines.next().unwrap()).unwrap();
    let encoded = lines.next().unwrap().to_vec();
    assert_eq!(meta.snapshot_bytes, encoded.len() as u64);
    let (screen, scrollback) = Snapshot::from_bytes(encoded)
        .restore_with_scrollback(usize::try_from(SCROLLBACK_ROWS).unwrap())
        .unwrap();
    let mut rows = scrollback.text;
    rows.extend(decoded_rows(&screen));
    let mut text = bytes;
    text.extend(readable(&rows));
    text
}

/// Every regular file under `root`.
fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).unwrap() {
                pending.push(entry.unwrap().path());
            }
        } else if metadata.is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// `noetaxisd device <command> <device>` on `state_dir`, beside the daemon.
fn device_command(state_dir: &Path, command: &str, device: &Device) {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["device", command, &device.id])
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Sends `bytes` to the terminal `id` as input under a fresh key.
fn input(client: &mut impl Requests, id: &str, bytes: &[u8]) {
    let body = serde_json::to_string(&TerminalInputRequest::from_bytes(bytes)).unwrap();
    let reply = client.post(&local::terminal_input_path(id), Some(&key("input")), &body);
    assert_eq!(reply.status, 200, "{}", reply.body);
}

/// The output stream of the terminal `id` on the remote listener of
/// `remote`, followed as `device` from `from`.
fn follow_remote(
    remote: &RemoteDaemon,
    device: &Device,
    id: &str,
    from: u64,
) -> (Output, TerminalServerMessage) {
    let url = format!(
        "wss://{}{}",
        remote.address,
        local::terminal_output_path(id)
    );
    Output::follow(
        &url,
        tls_stream(remote.address, &remote.fingerprint),
        &device.authorization(),
        from,
    )
}

/// Everything an output stream carried to its close: the first message,
/// the bytes read before, and the bytes, the messages and the close after.
fn stream_text(
    first: &TerminalServerMessage,
    read: &[u8],
    rest: &(Vec<u8>, Vec<TerminalServerMessage>, (u16, String)),
) -> Vec<u8> {
    let (bytes, messages, (code, reason)) = rest;
    let mut text = serde_json::to_vec(first).unwrap();
    text.extend_from_slice(read);
    text.extend_from_slice(bytes);
    for message in messages {
        text.extend(serde_json::to_vec(message).unwrap());
    }
    text.extend(format!("{code} {reason}").into_bytes());
    text
}

/// Credential theft and remote command execution: the source passwords,
/// the device secret and the local token on the surfaces of a terminal.
///
/// A daemon that holds a source password in its environment and one in its
/// secret backend, with an enrolled device granted terminal input, runs a
/// full-screen program the device created and drives; the program prints
/// its environment at its end.
/// No answer, snapshot, output stream, event, file or log line of either
/// listener holds any of the four secrets, and the persisted screen, as
/// bytes and decoded, holds none of them either; each scan is first shown
/// to find what it looks for.
#[test]
fn the_passwords_the_device_secret_and_the_local_token_reach_no_terminal_surface() {
    let dir = scratch("marker");
    let state_dir = dir.join("state");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unique = format!("{}-{nanos}", std::process::id());
    let reference_password = format!("reference-password-{unique}");
    let stored_password = format!("stored-password-{unique}");
    let planted = format!("planted-marker-{unique}");

    let remote = RemoteDaemon::start_with(&state_dir, |command| {
        command
            .args(["--log-level", "trace"])
            .env(PASSWORD_VARIABLE, &reference_password);
    });
    let token = remote.daemon.token().to_owned();
    let device = remote.enrolled("tablet");
    device_command(&state_dir, "grant-terminal-input", &device);
    let secrets = Secrets {
        named: vec![
            ("the password read by reference", reference_password.clone()),
            ("the stored password", stored_password.clone()),
            ("the device secret", device.secret.clone()),
            ("the local token", token.clone()),
        ],
    };
    for (name, value) in &secrets.named {
        assert_eq!(
            secrets.found(format!("before {value} after").as_bytes()),
            [*name]
        );
    }
    assert!(secrets.found(b"nothing secret").is_empty());

    // A workspace with a source of each kind of password.
    let mut owner = remote.daemon.client();
    let workspace: CreateWorkspaceResponse = owner
        .post(
            local::WORKSPACES_PATH,
            Some(&key("workspace")),
            &json!({ "name": "marker" }).to_string(),
        )
        .json();
    let workspace_id = workspace.workspace.id;
    let session: CreateSessionResponse = owner
        .post(
            &local::sessions_path(&workspace_id),
            Some(&key("session")),
            "{}",
        )
        .json();
    let session_id = session.session.id;
    let item_id = format!("{ITEM_PREFIX}terminal_marker");
    let reference = FileBackend::open(&state_dir)
        .unwrap()
        .store(&item_id, &Secret::new(stored_password.as_str()))
        .unwrap();
    let store = Store::open(&state_dir).unwrap();
    for (name, credential) in [
        (
            "by-reference",
            json!({ "type": "env", "name": PASSWORD_VARIABLE }),
        ),
        ("stored", serde_json::to_value(&reference).unwrap()),
    ] {
        store
            .register_source(
                &WorkspaceId::parse(&workspace_id).unwrap(),
                &NewSource {
                    name: name.to_owned(),
                    kind: SourceKind::Postgres,
                    location: format!("postgres://reader@127.0.0.1:1/{name}"),
                    credential: Some(credential),
                },
            )
            .unwrap();
    }
    drop(store);

    // The device creates the full-screen terminal; its program prints its
    // whole environment once it left the alternate screen.
    let mut tablet = remote.connect(Some(&device.authorization()));
    let created = tablet.post(
        &local::terminals_path(&session_id),
        Some(&key("terminal")),
        &sh(
            &format!("{ALTERNATE_SCREEN}; env"),
            &dir.join("work"),
            10,
            40,
        )
        .to_string(),
    );
    secrets.assert_absent("the creation's answer", created.body.as_bytes());
    let terminal = created.json::<CreateTerminalResponse>().terminal;
    let id = terminal.id;

    // The output stream refuses a missing credential and a device
    // credential on the local listener, and takes the local token there.
    let output_path = local::terminal_output_path(&id);
    let missing = remote.handshake(&output_path, None);
    assert_eq!(missing.status, 401);
    secrets.assert_absent("the refusal of no credential", missing.body.as_bytes());
    let misplaced = Client::connect(remote.daemon.address(), Some(&device.authorization()))
        .upgrade(&output_path);
    assert_eq!(misplaced.error(401).code, ErrorCode::Unauthenticated);
    secrets.assert_absent(
        "the refusal of a device credential on the local listener",
        misplaced.body.as_bytes(),
    );
    let accepted =
        websocket_handshake(remote.daemon.address(), &output_path, Some(&bearer(&token)));
    assert_eq!(accepted.status, 101);

    let (mut local_output, local_first) = Output::local(&remote.daemon, &id, 0);
    let (mut device_output, device_first) = follow_remote(&remote, &device, &id, 0);
    input(&mut tablet, &id, b"go\n");
    let local_read = local_output.read_until(PARKED);
    let device_read = device_output.read_until(PARKED);

    // While the program runs, both listeners serve its exact screen.
    for (surface, client) in [
        ("local", &mut owner as &mut dyn Requests),
        ("device", &mut tablet as &mut dyn Requests),
    ] {
        let (taken, text) = snapshot_text(&client.get(&local::terminal_snapshot_path(&id)));
        assert_eq!(taken.state, TerminalState::Running);
        assert_eq!(taken.screen, expected_alternate_screen());
        secrets.assert_absent(&format!("the running snapshot ({surface})"), &text);
        let shown = client.get(&local::terminal_path(&id));
        assert_eq!(shown.status, 200);
        secrets.assert_absent(&format!("the status ({surface})"), shown.body.as_bytes());
    }

    input(&mut owner, &id, b"q\n");
    let local_rest = local_output.rest();
    let device_rest = device_output.rest();
    for (surface, first, read, rest) in [
        ("local", &local_first, &local_read, &local_rest),
        ("device", &device_first, &device_read, &device_rest),
    ] {
        assert_eq!(rest.2, (4007, "terminal_ended".to_owned()), "{surface}");
        let text = stream_text(first, read, rest);
        assert!(holds(&text, "bye"), "{surface}");
        assert!(holds(&text, "PATH=/usr/bin:/bin"), "{surface}");
        secrets.assert_absent(&format!("the output stream ({surface})"), &text);
    }
    let ended = wait_for_state(&mut tablet, &id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 0 })
    );
    let ended = wait_persisted(&mut tablet, &id, ended.output_offset);
    // Both streams carried every byte the program wrote.
    assert_eq!(local_output.offset(), ended.output_offset);
    assert_eq!(device_output.offset(), ended.output_offset);
    let snapshot_uri = local::terminal_snapshot_uri(&id, SCROLLBACK_ROWS);
    for (surface, client) in [
        ("local", &mut owner as &mut dyn Requests),
        ("device", &mut tablet as &mut dyn Requests),
    ] {
        let (taken, text) = snapshot_text(&client.get(&snapshot_uri));
        assert_eq!(taken.output_offset, ended.output_offset);
        assert!(holds(&text, "PATH=/usr/bin:/bin"), "{surface}");
        secrets.assert_absent(&format!("the final snapshot ({surface})"), &text);
        let workspace = client.get(&local::snapshot_path(&workspace_id));
        assert_eq!(workspace.status, 200);
        secrets.assert_absent(
            &format!("the workspace snapshot ({surface})"),
            workspace.body.as_bytes(),
        );
    }
    let screen_file = screen_file_text(&state_dir, &id);
    assert!(holds(&screen_file, "PATH=/usr/bin:/bin"));
    secrets.assert_absent("the screen file", &screen_file);

    // The planted terminal: the scans of a terminal's surfaces find what
    // its process printed.
    let mut planted_body = sh(
        &format!("read go; printf '%s\\n' \"${PLANTED_VARIABLE}\""),
        &dir.join("work"),
        24,
        120,
    );
    planted_body["env"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "name": PLANTED_VARIABLE, "value": planted }));
    let planted_terminal = create(&mut tablet, &session_id, &planted_body);
    let (mut planted_output, planted_first) =
        follow_remote(&remote, &device, &planted_terminal.id, 0);
    input(&mut tablet, &planted_terminal.id, b"go\n");
    let planted_rest = planted_output.rest();
    assert!(holds(
        &stream_text(&planted_first, &[], &planted_rest),
        &planted
    ));
    let planted_end = wait_for_state(&mut tablet, &planted_terminal.id, TerminalState::Exited);
    wait_persisted(&mut tablet, &planted_terminal.id, planted_end.output_offset);
    let planted_snapshot = snapshot(&mut tablet, &planted_terminal.id, Some(SCROLLBACK_ROWS));
    assert!(screen_rows(&planted_snapshot.screen).contains(&planted));
    let (_, text) = snapshot_text(&tablet.get(&local::terminal_snapshot_uri(
        &planted_terminal.id,
        SCROLLBACK_ROWS,
    )));
    assert!(holds(&text, &planted));
    assert!(holds(
        &screen_file_text(&state_dir, &planted_terminal.id),
        &planted
    ));
    assert_eq!(
        status(&mut owner, &planted_terminal.id).env_names,
        ["PATH", PLANTED_VARIABLE]
    );

    // The events, in the store with their payloads and on both listeners.
    let recorded = Store::open(&state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(&workspace_id).unwrap())
        .unwrap();
    let kinds: Vec<&str> = recorded.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| **kind == "terminal.exited")
            .count(),
        2,
        "{kinds:?}"
    );
    for event in &recorded {
        secrets.assert_absent(
            &format!("the stored event {}", event.kind.as_str()),
            event.payload.to_string().as_bytes(),
        );
    }
    let (mut local_events, _) = Follower::local(&remote.daemon, &workspace_id, 0);
    let (mut device_events, _) = remote.follow(&device, &workspace_id, 0);
    for (surface, follower) in [("local", &mut local_events), ("device", &mut device_events)] {
        for _ in &recorded {
            let event = follower.event();
            secrets.assert_absent(
                &format!("the event {} on the stream ({surface})", event.seq),
                &serde_json::to_vec(&event).unwrap(),
            );
        }
    }
    drop((local_events, device_events, tablet, owner));

    // The log at trace.
    let readiness = remote.daemon.readiness().to_owned();
    let stopped = remote.daemon.stop();
    assert!(stopped.stdout.ends_with(&format!("{readiness}\n")));
    assert!(
        stopped.stderr.contains("terminal created"),
        "the log at trace was written"
    );
    secrets.assert_absent("the daemon's stdout", stopped.stdout.as_bytes());
    secrets.assert_absent("the daemon's log", stopped.stderr.as_bytes());

    // Every file of the state directory, each screen file decoded: the
    // stored password only in the backend's item, the token only in the
    // token file, and the other secrets nowhere.
    let item = state_dir.join("secrets").join(&item_id);
    let token_file = state_dir.join(TOKEN_FILE);
    let state_files = files(&state_dir);
    for path in [&item, &token_file] {
        assert!(state_files.contains(path), "{}", path.display());
    }
    for path in &state_files {
        let bytes = if path.file_name().and_then(|name| name.to_str()) == Some(SCREEN_FILE) {
            let id = path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap();
            screen_file_text(&state_dir, id)
        } else {
            fs::read(path).unwrap()
        };
        let expected: &[&str] = if *path == item {
            &["the stored password"]
        } else if *path == token_file {
            &["the local token"]
        } else {
            &[]
        };
        assert_eq!(secrets.found(&bytes), expected, "{}", path.display());
    }

    // A restarted daemon serves the final screen from its file.
    let restarted = Daemon::start(&state_dir);
    let mut client = restarted.client();
    let (taken, text) = snapshot_text(&client.get(&snapshot_uri));
    assert_eq!(taken.state, TerminalState::Exited);
    assert_eq!(taken.output_offset, ended.output_offset);
    assert!(holds(&text, "PATH=/usr/bin:/bin"));
    secrets.assert_absent("the restarted daemon's snapshot", &text);
    drop(client);
    let stopped = restarted.stop();
    secrets.assert_absent("the restarted daemon's stdout", stopped.stdout.as_bytes());
    secrets.assert_absent("the restarted daemon's log", stopped.stderr.as_bytes());
}
