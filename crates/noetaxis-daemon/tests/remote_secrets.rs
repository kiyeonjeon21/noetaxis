//! The raw enrollment token and device secret against a real `noetaxisd run`
//! at the most verbose log level: after an enrollment and authenticated
//! requests over TLS, neither occurs in any file of the state directory (the
//! store, its WAL and the rest), the captured stdout and stderr, the events
//! of the workspace on either listener, a `backup`, an `export`, or a
//! refusal; a restored export lists the device without its secret.
//!
//! The WAL is checked first to be non-empty and to hold the new device's
//! ID, so its search cannot pass on a file that was checkpointed away, and
//! the log to hold the enrollment's record, so its search cannot pass on a
//! quiet log.
//!
//! The test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`; no fixed sleep gates an assertion.

mod daemon_support;
#[path = "daemon_support/remote.rs"]
mod remote_support;
mod scratch_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use noetaxis_daemon::store::DATABASE_FILE;
use noetaxis_protocol::local::{WORKSPACES_PATH, bearer, events_path, sessions_path};
use noetaxis_protocol::remote::DEVICES_PATH;
use noetaxis_protocol::{
    CreateWorkspaceResponse, EnrollResponse, ErrorCode, ListDevicesResponse, ListWorkspacesResponse,
};

use daemon_support::{Client, Daemon, websocket_handshake};
use remote_support::{Device, Follower, RemoteDaemon};
use scratch_support::Scratch;

/// A fresh directory for one test.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-remote-secrets", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd --state-dir <state_dir> <args>`, which must succeed.
fn admin(state_dir: &Path, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Every regular file under `path`, or `path` itself when it is one.
fn files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_path_buf()];
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(path).unwrap() {
        found.extend(files(&entry.unwrap().path()));
    }
    found
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn the_raw_device_secret_and_token_occur_nowhere_the_daemon_writes_or_answers() {
    let dir = scratch("secrets");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |command| {
        command.args(["--log-level", "trace"]);
    });

    let payload = remote.token("10m");
    let token = payload.token().to_owned();
    let (_, token_random) = token.split_once('.').unwrap();
    let enrolled: EnrollResponse = remote.enroll(&token, "keeper").json();
    let device = Device {
        id: enrolled.device_id,
        secret: enrolled.device_secret,
    };
    let bystander = remote.enrolled("bystander");
    let needles: [(&str, &str); 4] = [
        ("the device secret", &device.secret),
        ("the enrollment token", &token),
        ("the random part of the token", token_random),
        ("another device's secret", &bystander.secret),
    ];

    // Authenticated requests, one of each kind, and their answers.
    let mut answers = Vec::new();
    let mut client = remote.connect(Some(&device.authorization()));
    let created = client.post(WORKSPACES_PATH, Some("secrets-ws"), r#"{"name":"vault"}"#);
    let workspace = created.json::<CreateWorkspaceResponse>().workspace;
    answers.push(created.body);
    let session = client.post(&sessions_path(&workspace.id), Some("secrets-ses"), "{}");
    assert_eq!(session.status, 200, "{}", session.body);
    answers.push(session.body);
    let listed = client.get(WORKSPACES_PATH);
    assert_eq!(listed.json::<ListWorkspacesResponse>().workspaces.len(), 1);
    answers.push(listed.body);
    let events = events_path(&workspace.id);
    assert_eq!(
        remote
            .handshake(&events, Some(&device.authorization()))
            .status,
        101
    );
    let devices = remote.daemon.client().get(DEVICES_PATH);
    assert_eq!(devices.json::<ListDevicesResponse>().devices.len(), 2);
    answers.push(devices.body);

    // Refusals do not echo a credential.
    let mut local = Client::connect(remote.daemon.address(), Some(&device.authorization()));
    let refused = local.get(WORKSPACES_PATH);
    assert_eq!(refused.error(401).code, ErrorCode::Unauthenticated);
    answers.push(refused.body);
    let refused = local.post(WORKSPACES_PATH, Some("local-ws"), r#"{"name":"no"}"#);
    assert_eq!(refused.error(401).code, ErrorCode::Unauthenticated);
    answers.push(refused.body);
    let refused = local.upgrade(&events);
    assert_eq!(refused.error(401).code, ErrorCode::Unauthenticated);
    answers.push(refused.body);
    let refused = websocket_handshake(
        remote.daemon.address(),
        &events,
        Some(&device.authorization()),
    );
    assert_eq!(refused.status, 401);
    answers.push(refused.body);
    let local_token = bearer(remote.daemon.token());
    let refused = remote.connect(Some(&local_token)).get(WORKSPACES_PATH);
    assert_eq!(refused.error(401).code, ErrorCode::Unauthenticated);
    assert!(!refused.body.contains(remote.daemon.token()));
    answers.push(refused.body);
    let reused = remote.enroll(&token, "again");
    assert_eq!(reused.error(401).code, ErrorCode::EnrollmentTokenUsed);
    answers.push(reused.body);

    // The events of the workspace, on both listeners.
    let (mut follower, subscribed) = remote.follow(&device, &workspace.id, 0);
    let (mut local_follower, _) = Follower::local(&remote.daemon, &workspace.id, 0);
    assert!(subscribed.latest_seq >= 2);
    let mut events_text = String::new();
    for _ in 0..subscribed.latest_seq {
        let event = follower.event();
        assert_eq!(local_follower.event(), event);
        events_text.push_str(&serde_json::to_string(&event).unwrap());
    }

    // The WAL holds the enrollment, so its search below is not vacuous.
    let wal_path = state_dir.join(format!("{DATABASE_FILE}-wal"));
    let wal = fs::read(&wal_path).unwrap();
    assert!(!wal.is_empty(), "the WAL was checkpointed away");
    assert!(
        contains(&wal, device.id.as_bytes()),
        "the WAL does not hold the new device"
    );

    let backup = dir.join("backup.sqlite3");
    admin(&state_dir, &["backup", backup.to_str().unwrap()]);
    let export = dir.join("export");
    admin(&state_dir, &["export", export.to_str().unwrap()]);
    let mut written: Vec<(PathBuf, Vec<u8>)> = files(&state_dir)
        .into_iter()
        .chain(files(&backup))
        .chain(files(&export))
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert!(
        written
            .iter()
            .any(|(path, bytes)| *path == wal_path && contains(bytes, device.id.as_bytes())),
        "the WAL is among the searched files"
    );

    let stopped = remote.daemon.stop();
    assert!(
        stopped.stderr.contains("device enrolled") && stopped.stderr.contains(&device.id),
        "the log holds no enrollment record: {}",
        stopped.stderr
    );
    assert!(stopped.stderr.lines().count() > 3, "{}", stopped.stderr);
    written.push((PathBuf::from("stdout"), stopped.stdout.into_bytes()));
    written.push((PathBuf::from("stderr"), stopped.stderr.into_bytes()));
    written.push((PathBuf::from("events"), events_text.into_bytes()));
    for (index, answer) in answers.into_iter().enumerate() {
        written.push((
            PathBuf::from(format!("answer {index}")),
            answer.into_bytes(),
        ));
    }

    for (what, needle) in needles {
        for (path, bytes) in &written {
            assert!(
                !contains(bytes, needle.as_bytes()),
                "{what} is in {}",
                path.display()
            );
        }
    }

    // A restored export lists the device, without its secret.
    let restored = dir.join("restored");
    admin(&restored, &["restore", export.to_str().unwrap()]);
    let daemon = Daemon::start(&restored);
    assert!(daemon.readiness().ends_with(restored.to_str().unwrap()));
    let listed = daemon.client().get(DEVICES_PATH);
    let devices: ListDevicesResponse = listed.json();
    let ids: Vec<&str> = devices
        .devices
        .iter()
        .map(|listed| listed.id.as_str())
        .collect();
    assert_eq!(ids, [device.id.as_str(), bystander.id.as_str()]);
    assert!(!listed.body.contains(&device.secret));
    assert!(!listed.body.contains(&bystander.secret));
}
