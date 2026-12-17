//! Revocation against a real `noetaxisd run` with a remote listener: a
//! device that holds an open event stream is revoked by `noetaxisd device
//! revoke` beside the daemon, or by the protocol operation on the local
//! listener; its stream is closed with the reason `device_revoked` within a
//! bounded time, its next request and upgrade are refused with
//! `device_revoked`, and another device's stream and a local stream stay
//! open and receive the next event.
//! A revocation made while the daemon has no remote listener holds once it
//! has one again.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`; no fixed sleep gates an assertion.

mod daemon_support;
#[path = "daemon_support/remote.rs"]
mod remote_support;
mod scratch_support;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use noetaxis_protocol::local::{WORKSPACES_PATH, bearer, events_path, sessions_path};
use noetaxis_protocol::remote::{DEVICES_PATH, revoke_device_path};
use noetaxis_protocol::{
    CreateSessionResponse, CreateWorkspaceResponse, DisconnectReason, ErrorCode, EventType,
    ListDevicesResponse, ListWorkspacesResponse, RevokeDeviceResponse,
};

use daemon_support::{Client, Daemon, websocket_handshake};
use remote_support::{Device, Follower, Received, RemoteDaemon};
use scratch_support::Scratch;

/// The longest a revoked device's open stream may stay open: the daemon
/// reads revocations made beside it every 250 ms, so this leaves ample room
/// on a loaded machine while still bounding the wait.
const REVOCATION_DEADLINE: Duration = Duration::from_secs(10);

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-remote-revocation", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `noetaxisd device revoke <device>` on `state_dir`, beside the daemon.
fn revoke_by_command(state_dir: &Path, device: &Device) {
    let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(["device", "revoke", &device.id])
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

/// The revoke operation of the local listener for `device`.
fn revoke_by_protocol(daemon: &Daemon, device: &Device) {
    let revoked: RevokeDeviceResponse = daemon
        .client()
        .post(&revoke_device_path(&device.id), None, "")
        .json();
    assert_eq!(revoked.device.id, device.id);
    assert!(revoked.device.revoked_at.is_some());
}

/// Holds an open stream of a device, another device's and a local one,
/// revokes the first device with `revoke` and checks what each sees.
fn a_revoked_device_loses_its_stream_and_its_requests(
    test: &str,
    revoke: impl FnOnce(&Path, &RemoteDaemon, &Device),
) {
    let dir = scratch(test);
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let revoked = remote.enrolled("to be revoked");
    let kept = remote.enrolled("kept");

    let mut client = remote.connect(Some(&revoked.authorization()));
    let workspace = client
        .post(WORKSPACES_PATH, Some("revocation"), r#"{"name":"shared"}"#)
        .json::<CreateWorkspaceResponse>();
    let after = workspace.seq;
    let workspace = workspace.workspace;
    let (mut doomed, _) = remote.follow(&revoked, &workspace.id, after);
    let (mut other, _) = remote.follow(&kept, &workspace.id, after);
    let (mut local, _) = Follower::local(&remote.daemon, &workspace.id, after);

    let started = Instant::now();
    revoke(&state_dir, &remote, &revoked);
    match doomed.receive() {
        Received::Closed(code, reason) => {
            assert_eq!(code, DisconnectReason::DeviceRevoked.close_code());
            assert_eq!(code, 4005);
            assert_eq!(reason, "device_revoked");
        }
        Received::Event(event) => panic!("expected the close, got {event:?}"),
    }
    let waited = started.elapsed();
    assert!(waited < REVOCATION_DEADLINE, "closed only after {waited:?}");

    // The next request and upgrade of the revoked device are refused.
    let refusal = client.get(WORKSPACES_PATH).error(401);
    assert_eq!(refusal.code, ErrorCode::DeviceRevoked);
    assert!(refusal.message.contains(&revoked.id), "{}", refusal.message);
    let mut fresh = remote.connect(Some(&revoked.authorization()));
    assert_eq!(
        fresh
            .post(&sessions_path(&workspace.id), Some("after-revoke"), "{}")
            .error(401)
            .code,
        ErrorCode::DeviceRevoked
    );
    let events = events_path(&workspace.id);
    let upgrade = remote.handshake(&events, Some(&revoked.authorization()));
    assert_eq!(upgrade.status, 401);
    assert!(upgrade.body.contains("device_revoked"), "{}", upgrade.body);
    // Nor does its credential reach the local listener.
    let mut through_local =
        Client::connect(remote.daemon.address(), Some(&revoked.authorization()));
    assert_eq!(
        through_local.upgrade(&events).error(401).code,
        ErrorCode::Unauthenticated
    );

    // The other device and the local client still follow the workspace.
    let created = remote
        .connect(Some(&kept.authorization()))
        .post(&sessions_path(&workspace.id), Some("kept-session"), "{}")
        .json::<CreateSessionResponse>();
    let event = other.event();
    assert_eq!(event.event_type, EventType::SessionCreated);
    assert_eq!(event.subject_id, created.session.id);
    assert_eq!(event.seq, created.seq);
    assert_eq!(local.event(), event);
    assert_eq!(
        websocket_handshake(
            remote.daemon.address(),
            &events,
            Some(&bearer(remote.daemon.token()))
        )
        .status,
        101
    );

    let listed: ListDevicesResponse = remote.daemon.client().get(DEVICES_PATH).json();
    let states: Vec<(&str, bool)> = listed
        .devices
        .iter()
        .map(|device| (device.id.as_str(), device.revoked_at.is_some()))
        .collect();
    assert_eq!(
        states,
        vec![(revoked.id.as_str(), true), (kept.id.as_str(), false)]
    );
}

/// Section 9 case: revoked device, also mid-connection.
/// Section 9 label: state recovery.
#[test]
fn a_device_revoked_by_the_administrative_command_loses_its_stream_and_its_requests() {
    a_revoked_device_loses_its_stream_and_its_requests("by-command", |state_dir, _, device| {
        revoke_by_command(state_dir, device);
    });
}

/// Section 9 case: revoked device, also mid-connection.
/// Section 9 label: state recovery.
#[test]
fn a_device_revoked_by_the_protocol_operation_loses_its_stream_and_its_requests() {
    a_revoked_device_loses_its_stream_and_its_requests("by-protocol", |_, remote, device| {
        revoke_by_protocol(&remote.daemon, device);
    });
}

#[test]
fn a_revocation_made_without_a_remote_listener_holds_once_it_is_back() {
    let dir = scratch("without-remote");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let device = remote.enrolled("away");
    let mut client = remote.connect(Some(&device.authorization()));
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert!(listed.workspaces.is_empty());
    remote.daemon.stop();

    let daemon = Daemon::start(&state_dir);
    revoke_by_protocol(&daemon, &device);
    let readiness = daemon.readiness().to_owned();
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout, format!("{readiness}\n"));
    assert!(stopped.stderr.is_empty(), "{}", stopped.stderr);

    let remote = RemoteDaemon::start_with(&state_dir, |_| {});
    let refusal = remote
        .connect(Some(&device.authorization()))
        .get(WORKSPACES_PATH)
        .error(401);
    assert_eq!(refusal.code, ErrorCode::DeviceRevoked);
}
