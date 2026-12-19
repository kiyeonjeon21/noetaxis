//! Terminal blocks of a real `noetaxisd run --remote-listen`, driven by the
//! local owner and by enrolled devices over TLS: a device that attaches
//! after the first client disconnected restores the exact screen of a
//! full-screen program and follows its output to its end; terminal input,
//! resizes, creations and signals of a device follow its terminal input
//! grant, given and taken by `noetaxisd device grant-terminal-input` and
//! `revoke-terminal-input` beside the daemon, while it reads every terminal
//! without one and the local owner drives them throughout; and a terminal's
//! process has only the variables it was given and `TERM`, never the
//! daemon's own, a variable a source reads its password from, or the local
//! token, none of which reaches a terminal file, an event or a log line.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, on ports the operating system chose; every wait
//! is for a message, a response or a status, never for a fixed time.

mod daemon_support;

#[path = "daemon_support/remote.rs"]
mod remote_support;

#[path = "daemon_support/terminals.rs"]
mod terminal_support;

mod scratch_support;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use noetaxis_daemon::id::WorkspaceId;
use noetaxis_daemon::store::{NewSource, SourceKind, Store};
use noetaxis_protocol::local::{self, bearer};
use noetaxis_protocol::{
    CreateSessionResponse, CreateWorkspaceResponse, ErrorCode, EventType, ResizeTerminalResponse,
    Snapshot, TerminalExitStatus, TerminalInputRequest, TerminalServerMessage, TerminalState,
};
use serde_json::json;

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use remote_support::{Device, Follower, Received, RemoteDaemon, TlsClient, tls_stream};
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

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet, and its terminals start in `work`.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-terminals-remote", test);
    fs::create_dir_all(dir.join("work")).unwrap();
    dir
}

/// A local client of `daemon` with a new workspace and an open session,
/// answering the client, the workspace's ID and the session's ID.
fn desk(daemon: &Daemon, name: &str) -> (Client, String, String) {
    let mut client = daemon.client();
    let workspace: CreateWorkspaceResponse = client
        .post(
            local::WORKSPACES_PATH,
            Some(&key("workspace")),
            &json!({ "name": name }).to_string(),
        )
        .json();
    let workspace_id = workspace.workspace.id;
    let session: CreateSessionResponse = client
        .post(
            &local::sessions_path(&workspace_id),
            Some(&key("session")),
            "{}",
        )
        .json();
    (client, workspace_id, session.session.id)
}

/// The body of an input request of `bytes`.
fn input_body(bytes: &[u8]) -> String {
    serde_json::to_string(&TerminalInputRequest::from_bytes(bytes)).unwrap()
}

/// Sends `bytes` to the terminal `id` as input under a fresh key.
fn input(client: &mut impl Requests, id: &str, bytes: &[u8]) -> Reply {
    client.post(
        &local::terminal_input_path(id),
        Some(&key("input")),
        &input_body(bytes),
    )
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
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("ok {}\n", device.id)
    );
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

/// The `(type, subject_id)` of every event of the workspace `workspace_id`,
/// read from the store beside the daemon.
fn events(state_dir: &Path, workspace_id: &str) -> Vec<(String, String)> {
    Store::open(state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(workspace_id).unwrap())
        .unwrap()
        .into_iter()
        .map(|event| (event.kind.as_str().to_owned(), event.subject_id))
        .collect()
}

/// Cross-device case: exact screen after disconnect, on an enrolled device over TLS.
/// Section 9 label: state recovery.
///
/// A full-screen program draws a styled screen while a local client follows
/// it; once that client disconnected, an enrolled device attaches over TLS,
/// and the snapshot it takes is the program's screen cell for cell, with
/// every style, the cursor and the alternate screen flag, while the process
/// still runs; the device then follows the output from the snapshot's offset
/// to the program's end, and a restarted daemon still serves the final
/// screen.
#[test]
fn a_device_restores_the_exact_screen_after_the_first_client_disconnected() {
    let dir = scratch("exact-screen");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let device = remote.enrolled("tablet");
    let (mut first, workspace_id, session_id) = desk(&remote.daemon, "exact");
    let (mut local_events, _) = Follower::local(&remote.daemon, &workspace_id, 2);
    let (mut device_events, subscribed) = remote.follow(&device, &workspace_id, 2);
    assert_eq!(subscribed.latest_seq, 2);

    let terminal = create(
        &mut first,
        &session_id,
        &sh(ALTERNATE_SCREEN, &dir.join("work"), 10, 40),
    );
    let output_path = local::terminal_output_path(&terminal.id);
    // The output stream takes a device credential on the remote listener
    // only, and the local token on the local listener only.
    assert_eq!(remote.handshake(&output_path, None).status, 401);
    assert_eq!(
        Client::connect(remote.daemon.address(), Some(&device.authorization()))
            .upgrade(&output_path)
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        websocket_handshake(
            remote.daemon.address(),
            &output_path,
            Some(&bearer(remote.daemon.token()))
        )
        .status,
        101
    );

    let (mut output, _) = Output::local(&remote.daemon, &terminal.id, 0);
    assert_eq!(input(&mut first, &terminal.id, b"go\n").status, 200);
    output.read_until(PARKED);
    let reached = output.offset();
    drop(output);
    drop(first);

    let mut tablet = remote.connect(Some(&device.authorization()));
    let attached = tablet.post(&local::attach_session_path(&session_id), None, "");
    assert_eq!(attached.status, 200, "{}", attached.body);
    let restored = snapshot(&mut tablet, &terminal.id, None);
    assert_eq!(restored.state, TerminalState::Running);
    assert_eq!(restored.output_offset, reached);
    assert_eq!(restored.screen, expected_alternate_screen());
    assert_eq!(status(&mut tablet, &terminal.id).output_offset, reached);

    // The device follows from the snapshot's offset to the program's end,
    // which the local owner's line releases.
    let (mut followed, following) = follow_remote(&remote, &device, &terminal.id, reached);
    assert!(
        matches!(following, TerminalServerMessage::Following(ref answer) if answer.from == reached),
        "{following:?}"
    );
    let mut owner = remote.daemon.client();
    assert_eq!(input(&mut owner, &terminal.id, b"q\n").status, 200);
    let (bytes, messages, close) = followed.rest();
    assert!(String::from_utf8_lossy(&bytes).contains("bye"));
    match messages.as_slice() {
        [TerminalServerMessage::Ended(ended)] => {
            assert_eq!(
                ended.exit_status,
                Some(TerminalExitStatus::Code { code: 0 })
            );
            assert_eq!(ended.output_offset, followed.offset());
        }
        other => panic!("expected ended, got {other:?}"),
    }
    assert_eq!(close, (4007, "terminal_ended".to_owned()));

    // Both event streams carry the terminal's creation and end.
    for follower in [&mut local_events, &mut device_events] {
        let created = follower.event();
        assert_eq!(created.event_type, EventType::BlockCreated);
        assert_eq!(created.subject_id, terminal.id);
        assert_eq!(created.payload["block_type"], "terminal");
        let exited = match follower.receive() {
            Received::Event(event) => event,
            Received::Closed(code, reason) => panic!("the stream closed: {code} {reason}"),
        };
        assert_eq!(exited.event_type, EventType::TerminalExited);
        assert_eq!(exited.subject_id, terminal.id);
    }

    // A restarted daemon serves the final screen from its file.
    let ended = wait_for_state(&mut tablet, &terminal.id, TerminalState::Exited);
    let readiness = remote.daemon.readiness().to_owned();
    drop(tablet);
    let stopped = remote.daemon.stop();
    assert!(stopped.stdout.ends_with(&format!("{readiness}\n")));
    let daemon = Daemon::start(&state_dir);
    let mut client = daemon.client();
    let last = snapshot(&mut client, &terminal.id, None);
    assert_eq!(last.state, TerminalState::Exited);
    assert_eq!(last.output_offset, ended.output_offset);
    assert!(!last.screen.alternate);
    assert_eq!(screen_rows(&last.screen)[..2], ["go", "bye"]);
}

/// Cross-device case: remote input grant.
/// Section 9 label: continuation of running work.
///
/// An enrolled device without the terminal input grant reads, snapshots and
/// follows a terminal but cannot write to it, resize it, signal it or create
/// one, each refused with `policy_denied` and nothing reaching the process
/// or the store; with the grant from `noetaxisd device grant-terminal-input`
/// its input reaches the process and it may resize and create; after
/// `revoke-terminal-input` it is refused again; the local owner's input is
/// accepted throughout; and the output stream of the device closes once the
/// device is revoked.
#[test]
fn terminal_input_from_a_device_follows_its_grant() {
    let dir = scratch("grant");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let device = remote.enrolled("phone");
    let (mut owner, workspace_id, session_id) = desk(&remote.daemon, "grant");
    let script = "stty -echo; read go; printf 'ready\\n'; \
                  while read line; do printf 'got[%s]\\n' \"$line\"; done";
    let terminal = create(
        &mut owner,
        &session_id,
        &sh(script, &dir.join("work"), 24, 80),
    );
    let (mut output, _) = Output::local(&remote.daemon, &terminal.id, 0);
    assert_eq!(input(&mut owner, &terminal.id, b"go\n").status, 200);
    output.read_until(b"ready\r\n");
    let mut phone = remote.connect(Some(&device.authorization()));
    let resize_body = |rows: u16| json!({ "size": { "rows": rows, "cols": 80 } }).to_string();
    let creation = sh("exit 3", &dir.join("work"), 24, 80).to_string();

    // Without the grant: reading is allowed, driving is not.
    assert_eq!(
        status(&mut phone, &terminal.id).state,
        TerminalState::Running
    );
    let taken = snapshot(&mut phone, &terminal.id, None);
    let (follower, following) = follow_remote(&remote, &device, &terminal.id, taken.output_offset);
    assert!(
        matches!(following, TerminalServerMessage::Following(_)),
        "{following:?}"
    );
    drop(follower);
    let denied = |reply: Reply| {
        let refusal = reply.error(403);
        assert_eq!(refusal.code, ErrorCode::PolicyDenied);
        assert!(refusal.message.contains(&device.id), "{}", refusal.message);
    };
    denied(input(&mut phone, &terminal.id, b"denied\n"));
    denied(phone.post(
        &local::terminal_resize_path(&terminal.id),
        None,
        &resize_body(30),
    ));
    denied(phone.post(
        &local::terminal_signal_path(&terminal.id),
        Some(&key("signal")),
        &json!({ "signal": "kill" }).to_string(),
    ));
    denied(phone.post(
        &local::terminals_path(&session_id),
        Some(&key("create")),
        &creation,
    ));
    assert_eq!(
        input(&mut owner, &terminal.id, b"owner-first\n").status,
        200
    );
    let seen = output.read_until(b"got[owner-first]");
    assert!(!String::from_utf8_lossy(&seen).contains("denied"));
    let workspace: Snapshot = owner.get(&local::snapshot_path(&workspace_id)).json();
    assert_eq!(workspace.blocks.len(), 1);
    assert_eq!(status(&mut owner, &terminal.id).size.rows, 24);

    // With the grant: input, a resize and a creation of the device's own.
    device_command(&state_dir, "grant-terminal-input", &device);
    assert_eq!(input(&mut phone, &terminal.id, b"granted\n").status, 200);
    output.read_until(b"got[granted]");
    let resized: ResizeTerminalResponse = phone
        .post(
            &local::terminal_resize_path(&terminal.id),
            None,
            &resize_body(30),
        )
        .json();
    assert_eq!(resized.terminal.size.rows, 30);
    let own = create(
        &mut phone,
        &session_id,
        &sh("exit 3", &dir.join("work"), 24, 80),
    );
    let ended = wait_for_state(&mut phone, &own.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 3 })
    );

    // Revoked: refused again, the owner still accepted.
    device_command(&state_dir, "revoke-terminal-input", &device);
    denied(input(&mut phone, &terminal.id, b"revoked\n"));
    denied(phone.post(
        &local::terminal_signal_path(&terminal.id),
        Some(&key("signal")),
        &json!({ "signal": "kill" }).to_string(),
    ));
    assert_eq!(input(&mut owner, &terminal.id, b"owner-last\n").status, 200);
    let seen = output.read_until(b"got[owner-last]");
    assert!(!String::from_utf8_lossy(&seen).contains("revoked"));
    assert_eq!(
        status(&mut owner, &terminal.id).state,
        TerminalState::Running
    );

    // A revoked device's output stream closes, as its event stream does.
    let taken = snapshot(&mut phone, &terminal.id, None);
    let (mut follower, _) = follow_remote(&remote, &device, &terminal.id, taken.output_offset);
    device_command(&state_dir, "revoke", &device);
    let (_, messages, close) = follower.rest();
    assert!(messages.is_empty(), "{messages:?}");
    assert_eq!(close, (4005, "device_revoked".to_owned()));
    assert_eq!(
        phone
            .get(&local::terminal_path(&terminal.id))
            .error(401)
            .code,
        ErrorCode::DeviceRevoked
    );

    // Only what was allowed made events.
    let recorded: Vec<(String, String)> = events(&state_dir, &workspace_id)
        .into_iter()
        .skip(2)
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("block.created".to_owned(), terminal.id.clone()),
            ("terminal.resized".to_owned(), terminal.id.clone()),
            ("block.created".to_owned(), own.id.clone()),
            ("terminal.exited".to_owned(), own.id.clone()),
        ]
    );
}

/// Every file under `root` whose bytes hold `needle`.
fn files_holding(root: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).unwrap() {
                pending.push(entry.unwrap().path());
            }
        } else if metadata.is_file() {
            let bytes = fs::read(&path).unwrap();
            if bytes.windows(needle.len()).any(|window| window == needle) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// The lines of `text` that hold `needle`.
fn lines_holding<'a>(text: &'a str, needle: &str) -> Vec<&'a str> {
    text.lines().filter(|line| line.contains(needle)).collect()
}

/// The variable a registered source reads its password from, set in the
/// daemon's environment to the marker.
const SOURCE_VARIABLE: &str = "NOETAXIS_TERMINAL_TEST_PASSWORD";

/// A variable of the daemon's environment a terminal may be given by name.
const VISIBLE_VARIABLE: &str = "NOETAXIS_TERMINAL_TEST_VISIBLE";

/// Cross-device case: environment allowlist.
/// Section 9 label: continuation of running work.
///
/// A daemon whose environment holds a marker in a variable a registered
/// source reads its password from starts a terminal, created by a granted
/// device, whose process prints its whole environment: it holds only the
/// variables the creation named and `TERM`, a creation naming the source's
/// variable is refused, and neither the marker nor the local token appears
/// in the process's output, in any file of the state directory, the
/// terminal's files included, in any event or in any line of the daemon's
/// log at `trace`; each scan is first shown to find a planted marker.
#[test]
fn a_terminals_environment_holds_only_the_named_variables_and_no_secret() {
    let dir = scratch("environment");
    let state_dir = dir.join("state");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = format!("terminal-marker-{}-{nanos}", std::process::id());

    // The scans find a planted marker.
    let planted = dir.join("planted");
    fs::create_dir_all(planted.join("terminals/blk_planted")).unwrap();
    fs::write(
        planted.join("terminals/blk_planted/screen"),
        format!("header\n{marker}\n").as_bytes(),
    )
    .unwrap();
    assert_eq!(
        files_holding(&planted, marker.as_bytes()),
        vec![planted.join("terminals/blk_planted/screen")]
    );
    let planted_log = format!("{{\"message\":\"x\"}}\n{{\"fields\":{{\"value\":\"{marker}\"}}}}\n");
    assert_eq!(lines_holding(&planted_log, &marker).len(), 1);

    let remote = RemoteDaemon::start_with(&state_dir, |command| {
        command
            .args(["--log-level", "trace"])
            .env(SOURCE_VARIABLE, &marker)
            .env(VISIBLE_VARIABLE, "visible-value");
    });
    let token = remote.daemon.token().to_owned();
    let device = remote.enrolled("laptop");
    device_command(&state_dir, "grant-terminal-input", &device);
    let (_owner, workspace_id, session_id) = desk(&remote.daemon, "environment");
    Store::open(&state_dir)
        .unwrap()
        .register_source(
            &WorkspaceId::parse(&workspace_id).unwrap(),
            &NewSource {
                name: "ledger".to_owned(),
                kind: SourceKind::Postgres,
                location: "postgres://reader@127.0.0.1:1/ledger".to_owned(),
                credential: Some(json!({ "type": "env", "name": SOURCE_VARIABLE })),
            },
        )
        .unwrap();
    let mut laptop = remote.connect(Some(&device.authorization()));

    // A creation that names the source's variable is refused, with or
    // without a value.
    for variable in [
        json!({ "name": SOURCE_VARIABLE }),
        json!({ "name": SOURCE_VARIABLE, "value": "x" }),
    ] {
        let body = json!({
            "command": "/usr/bin/env",
            "working_directory": dir.join("work").display().to_string(),
            "env": [variable],
        });
        let refusal = laptop
            .post(
                &local::terminals_path(&session_id),
                Some(&key("refused")),
                &body.to_string(),
            )
            .error(400);
        assert_eq!(refusal.code, ErrorCode::InvalidRequest);
        assert!(!refusal.message.contains(&marker));
    }

    let body = json!({
        "command": "/usr/bin/env",
        "working_directory": dir.join("work").display().to_string(),
        "env": [
            { "name": "GIVEN", "value": "given-value" },
            { "name": VISIBLE_VARIABLE },
            { "name": "NOETAXIS_TERMINAL_TEST_ABSENT" },
        ],
        "size": { "rows": 24, "cols": 120 },
    });
    let terminal = create(&mut laptop, &session_id, &body);
    assert_eq!(terminal.env_names, ["GIVEN", VISIBLE_VARIABLE]);
    let ended = wait_for_state(&mut laptop, &terminal.id, TerminalState::Exited);
    assert_eq!(
        ended.exit_status,
        Some(TerminalExitStatus::Code { code: 0 })
    );
    let ended = wait_persisted(&mut laptop, &terminal.id, ended.output_offset);
    let screen = snapshot(&mut laptop, &terminal.id, Some(100));
    assert_eq!(screen.output_offset, ended.output_offset);
    assert_eq!(screen.scrollback, Some(Vec::new()));
    let printed: BTreeSet<String> = screen_rows(&screen.screen)
        .into_iter()
        .filter(|row| !row.is_empty())
        .collect();
    assert_eq!(
        printed,
        BTreeSet::from([
            "GIVEN=given-value".to_owned(),
            format!("{VISIBLE_VARIABLE}=visible-value"),
            "TERM=xterm-256color".to_owned(),
        ]),
        "the process's whole environment"
    );
    let shown = serde_json::to_string(&screen).unwrap();
    assert!(!shown.contains(&marker) && !shown.contains(&token));

    // Nothing the daemon stored holds the marker, and only the token file
    // holds the token.
    let terminal_files = state_dir.join("terminals").join(&terminal.id);
    assert!(terminal_files.join("screen").is_file());
    assert_eq!(
        files_holding(&state_dir, marker.as_bytes()),
        Vec::<PathBuf>::new()
    );
    assert_eq!(
        files_holding(&state_dir, token.as_bytes()),
        vec![state_dir.join(local::TOKEN_FILE)]
    );
    let recorded = Store::open(&state_dir)
        .unwrap()
        .events(&WorkspaceId::parse(&workspace_id).unwrap())
        .unwrap();
    assert!(
        recorded
            .iter()
            .any(|event| event.kind.as_str() == "terminal.exited")
    );
    for event in &recorded {
        let text = event.payload.to_string();
        assert!(!text.contains(&marker) && !text.contains(&token), "{text}");
    }
    assert_eq!(
        events(&state_dir, &workspace_id).len(),
        recorded.len(),
        "the events read twice are the same"
    );

    let stopped = remote.daemon.stop();
    assert!(
        stopped.stderr.contains("terminal created"),
        "the log at trace was written: {}",
        stopped.stderr
    );
    assert_eq!(lines_holding(&stopped.stderr, &marker), Vec::<&str>::new());
    assert_eq!(lines_holding(&stopped.stderr, &token), Vec::<&str>::new());
    assert!(!stopped.stdout.contains(&marker) && !stopped.stdout.contains(&token));
    assert_eq!(
        files_holding(&state_dir, marker.as_bytes()),
        Vec::<PathBuf>::new()
    );
}
