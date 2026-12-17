//! The remote listener of a real `noetaxisd run` over real sockets: a device
//! enrolls over TLS with a fresh token and then works as itself; used,
//! expired, invalid and raced tokens; every bad credential refused from
//! 127.0.0.1 for a request and for the WebSocket upgrade; plain text on the
//! remote port; a non-loopback `--listen` still refused; the certificate and
//! a device credential across a restart; a stalled connection that holds
//! back no other; and the device operations split between the listeners.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, with both listeners on ports the operating system
//! chose; every TLS client pins the daemon's certificate by the fingerprint
//! the daemon prints (see `daemon_support/remote.rs`).
//! No fixed sleep gates an assertion, except the wait past the one-second
//! lifetime of the token that has to expire.

mod daemon_support;
#[path = "daemon_support/remote.rs"]
mod remote_support;
mod scratch_support;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_daemon::tls_identity::{CERTIFICATE_FILE, KEY_FILE};
use noetaxis_protocol::local::{
    NEGOTIATE_PATH, WORKSPACES_PATH, attach_session_path, bearer, events_path, sessions_path,
};
use noetaxis_protocol::remote::{
    DEVICES_PATH, ENROLL_PATH, REMOTE_ADDRESS_FILE, device_authorization, revoke_device_path,
};
use noetaxis_protocol::{
    AttachResponse, CreateSessionResponse, CreateWorkspaceResponse, EnrollResponse, ErrorCode,
    EventType, ListDevicesResponse, ListWorkspacesResponse, NegotiateResponse,
    RevokeDeviceResponse,
};
use serde_json::json;

use daemon_support::{Client, Daemon, Reply, websocket_handshake};
use remote_support::{Device, Follower, RemoteDaemon, TlsClient};
use scratch_support::Scratch;

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-remote", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// A daemon with a remote listener on `state_dir`.
fn start(state_dir: &Path) -> RemoteDaemon {
    RemoteDaemon::start_with(state_dir, |_| {})
}

/// The devices the daemon lists on its local listener.
fn devices(remote: &RemoteDaemon) -> ListDevicesResponse {
    remote.daemon.client().get(DEVICES_PATH).json()
}

/// The error code of a refused enrollment, which must be 401 and differ
/// from `internal`.
fn refused_enrollment(reply: &Reply) -> ErrorCode {
    let refusal = reply.error(401);
    assert_ne!(refusal.code, ErrorCode::Internal, "{}", reply.body);
    refusal.code
}

#[test]
fn a_device_enrolls_over_tls_and_then_lists_attaches_and_follows_as_itself() {
    let dir = scratch("enroll-and-follow");
    let remote = start(&dir.join("state"));

    // The negotiation needs no credential on the remote listener.
    let negotiated: NegotiateResponse = remote
        .connect(None)
        .post(NEGOTIATE_PATH, None, r#"{"versions":[1]}"#)
        .json();
    assert_eq!(negotiated.version, 1);

    let payload = remote.token("10m");
    let enrolled: EnrollResponse = remote.enroll(payload.token(), "studio laptop").json();
    assert!(enrolled.device_id.starts_with("dev_"));
    assert_eq!(enrolled.device_secret.len(), 64);
    let device = Device {
        id: enrolled.device_id.clone(),
        secret: enrolled.device_secret,
    };
    let listed = devices(&remote).devices;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, device.id);
    assert_eq!(listed[0].name, "studio laptop");
    assert_eq!(listed[0].revoked_at, None);

    let mut client = remote.connect(Some(&device.authorization()));
    let workspace = client
        .post(WORKSPACES_PATH, Some("remote-ws"), r#"{"name":"remote"}"#)
        .json::<CreateWorkspaceResponse>()
        .workspace;
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert_eq!(listed.workspaces.len(), 1);
    assert_eq!(listed.workspaces[0].id, workspace.id);
    // The workspace is the same one the local listener serves.
    let local: ListWorkspacesResponse = remote.daemon.client().get(WORKSPACES_PATH).json();
    assert_eq!(local.workspaces, listed.workspaces);

    let session = client
        .post(&sessions_path(&workspace.id), Some("remote-ses"), "{}")
        .json::<CreateSessionResponse>()
        .session;
    let attached: AttachResponse = client
        .post(&attach_session_path(&session.id), None, "")
        .json();
    assert_eq!(attached.session.id, session.id);
    assert_eq!(attached.snapshot.workspace.id, workspace.id);

    let (mut follower, subscribed) = remote.follow(&device, &workspace.id, 0);
    let (mut local_follower, _) = Follower::local(&remote.daemon, &workspace.id, 0);
    for seq in 1..=subscribed.latest_seq {
        assert_eq!(follower.event(), local_follower.event(), "event {seq}");
    }
    let second = client
        .post(&sessions_path(&workspace.id), Some("remote-ses-2"), "{}")
        .json::<CreateSessionResponse>();
    let live = follower.event();
    assert_eq!(live.event_type, EventType::SessionCreated);
    assert_eq!(live.subject_id, second.session.id);
    assert_eq!(live.seq, second.seq);
    assert_eq!(local_follower.event(), live);
}

#[test]
fn a_used_an_expired_or_an_invalid_token_is_refused_with_its_code_and_enrolls_nothing() {
    let dir = scratch("refused-tokens");
    let remote = start(&dir.join("state"));

    let payload = remote.token("10m");
    let first: EnrollResponse = remote.enroll(payload.token(), "first").json();
    let again = remote.enroll(payload.token(), "second");
    assert_eq!(
        refused_enrollment(&again),
        ErrorCode::EnrollmentTokenUsed,
        "{}",
        again.body
    );
    assert!(!again.body.contains(payload.token()), "{}", again.body);

    let short = remote.token("1");
    // The one fixed wait: past the token's one-second lifetime.
    thread::sleep(Duration::from_millis(1500));
    let expired = remote.enroll(short.token(), "late");
    assert_eq!(
        refused_enrollment(&expired),
        ErrorCode::EnrollmentTokenExpired,
        "{}",
        expired.body
    );

    let unused = remote.token("10m");
    let (id, _) = unused.token().split_once('.').unwrap();
    for invalid in [
        "garbage".to_owned(),
        String::new(),
        format!("{id}.{}", "0".repeat(64)),
        format!("{id}."),
        "enr_00000000000000000000000000.00".to_owned(),
    ] {
        let reply = remote.enroll(&invalid, "forged");
        assert_eq!(
            refused_enrollment(&reply),
            ErrorCode::EnrollmentTokenInvalid,
            "{invalid}: {}",
            reply.body
        );
    }
    let blank = remote.enroll(unused.token(), "  ");
    assert_eq!(blank.error(400).code, ErrorCode::InvalidRequest);

    let listed = devices(&remote).devices;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].id, first.device_id);
    // The token refused for a blank name is still unused.
    let late: EnrollResponse = remote.enroll(unused.token(), "late but valid").json();
    assert_eq!(devices(&remote).devices.len(), 2);
    assert_ne!(late.device_id, first.device_id);
}

#[test]
fn two_concurrent_enrollments_with_one_token_enroll_exactly_one_device() {
    let dir = scratch("enroll-race");
    let remote = start(&dir.join("state"));
    for round in 1..=5 {
        let token = remote.token("10m").token().to_owned();
        let barrier = Arc::new(Barrier::new(2));
        let racers: Vec<_> = (0..2)
            .map(|racer| {
                let (address, fingerprint) = (remote.address, remote.fingerprint.clone());
                let (barrier, token) = (Arc::clone(&barrier), token.clone());
                thread::spawn(move || {
                    // Connected first, so both requests leave together.
                    let mut client = TlsClient::connect(address, &fingerprint, None);
                    barrier.wait();
                    client.post(
                        ENROLL_PATH,
                        None,
                        &json!({ "token": token, "name": format!("racer {racer}") }).to_string(),
                    )
                })
            })
            .collect();
        let replies: Vec<Reply> = racers
            .into_iter()
            .map(|racer| racer.join().unwrap())
            .collect();
        let enrolled = replies.iter().filter(|reply| reply.status == 200).count();
        assert_eq!(enrolled, 1, "round {round}: {replies:?}");
        let refused = replies.iter().find(|reply| reply.status != 200).unwrap();
        assert_eq!(
            refused_enrollment(refused),
            ErrorCode::EnrollmentTokenUsed,
            "round {round}"
        );
        assert_eq!(devices(&remote).devices.len(), round);
    }
}

#[test]
fn every_bad_credential_is_refused_from_loopback_for_a_request_and_for_the_upgrade() {
    let dir = scratch("bad-credentials");
    let remote = start(&dir.join("state"));
    let device = remote.enrolled("good");
    let revoked = remote.enrolled("revoked");
    let workspace = remote
        .connect(Some(&device.authorization()))
        .post(WORKSPACES_PATH, Some("bad-credentials"), r#"{"name":"w"}"#)
        .json::<CreateWorkspaceResponse>()
        .workspace;
    let events = events_path(&workspace.id);
    let revoked_reply = remote
        .daemon
        .client()
        .post(&revoke_device_path(&revoked.id), None, "");
    assert!(
        revoked_reply
            .json::<RevokeDeviceResponse>()
            .device
            .revoked_at
            .is_some()
    );

    let local_token = remote.daemon.token().to_owned();
    let unknown = format!("dev_{}", "0".repeat(26));
    let cases: Vec<(&str, Option<String>, ErrorCode)> = vec![
        ("no credential", None, ErrorCode::Unauthenticated),
        (
            "the local token",
            Some(bearer(&local_token)),
            ErrorCode::Unauthenticated,
        ),
        (
            "the local token as a device",
            Some(format!("Device {local_token}")),
            ErrorCode::Unauthenticated,
        ),
        (
            "an unknown device",
            Some(device_authorization(&unknown, &device.secret)),
            ErrorCode::Unauthenticated,
        ),
        (
            "a wrong secret",
            Some(device_authorization(&device.id, &"0".repeat(64))),
            ErrorCode::Unauthenticated,
        ),
        (
            "another device's secret",
            Some(device_authorization(&device.id, &revoked.secret)),
            ErrorCode::Unauthenticated,
        ),
        (
            "a revoked device",
            Some(revoked.authorization()),
            ErrorCode::DeviceRevoked,
        ),
    ];
    for (what, authorization, code) in cases {
        let mut client = remote.connect(authorization.as_deref());
        for path in [WORKSPACES_PATH, events.as_str(), DEVICES_PATH, "/elsewhere"] {
            let refusal = client.get(path).error(401);
            assert_eq!(refusal.code, code, "{what} {path}");
            assert!(!refusal.message.contains(&device.secret), "{what}");
        }
        let created = client.post(WORKSPACES_PATH, Some(what), r#"{"name":"x"}"#);
        assert_eq!(created.error(401).code, code, "{what}");
        let handshake = remote.handshake(&events, authorization.as_deref());
        assert_eq!(handshake.status, 401, "{what}: no WebSocket opens");
        let refusal: noetaxis_protocol::ErrorBody = serde_json::from_str(&handshake.body)
            .unwrap_or_else(|error| panic!("{what}: {error}: {}", handshake.body));
        assert_eq!(refusal.code, code, "{what}");
    }
    let listed: ListWorkspacesResponse = remote.daemon.client().get(WORKSPACES_PATH).json();
    assert_eq!(listed.workspaces.len(), 1, "no refused request created one");

    // The good credential opens the stream, and is no credential on the
    // local listener.
    assert_eq!(
        remote
            .handshake(&events, Some(&device.authorization()))
            .status,
        101
    );
    let mut local = Client::connect(remote.daemon.address(), Some(&device.authorization()));
    assert_eq!(
        local.get(WORKSPACES_PATH).error(401).code,
        ErrorCode::Unauthenticated
    );
    assert_eq!(
        local.upgrade(&events).error(401).code,
        ErrorCode::Unauthenticated
    );
    let handshake = websocket_handshake(
        remote.daemon.address(),
        &events,
        Some(&device.authorization()),
    );
    assert_eq!(handshake.status, 401);
}

#[test]
fn plain_http_with_a_valid_credential_on_the_remote_port_gets_no_http_answer_and_changes_nothing() {
    let dir = scratch("plain-text");
    let remote = start(&dir.join("state"));
    let device = remote.enrolled("plain");
    let body = r#"{"name":"in the clear"}"#;
    let request = format!(
        "POST {WORKSPACES_PATH} HTTP/1.1\r\nhost: {}\r\nauthorization: {}\r\n\
         idempotency-key: plain\r\ncontent-type: application/json\r\n\
         content-length: {}\r\n\r\n{body}",
        remote.address,
        device.authorization(),
        body.len()
    );
    let mut socket = TcpStream::connect(remote.address).unwrap();
    socket
        .set_read_timeout(Some(daemon_support::DEADLINE))
        .unwrap();
    socket.write_all(request.as_bytes()).unwrap();
    let mut answer = Vec::new();
    match socket.read_to_end(&mut answer) {
        Ok(_) => {}
        // The daemon may reset the connection after its alert.
        Err(error) if error.kind() == ErrorKind::ConnectionReset => {}
        Err(error) => panic!("the daemon did not end the connection: {error}"),
    }
    assert!(
        !answer.windows(5).any(|window| window == b"HTTP/"),
        "{}",
        String::from_utf8_lossy(&answer)
    );
    // Whatever came back is a TLS record, not an HTTP response.
    if let Some(first) = answer.first() {
        assert_eq!(*first, 0x15, "a TLS alert record: {answer:?}");
    }
    let listed: ListWorkspacesResponse = remote.daemon.client().get(WORKSPACES_PATH).json();
    assert!(listed.workspaces.is_empty(), "{listed:?}");
    // The device itself is still served over TLS.
    let mut client = remote.connect(Some(&device.authorization()));
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert!(listed.workspaces.is_empty());
}

#[test]
fn a_non_loopback_local_listen_is_refused_before_start_even_with_a_remote_listener() {
    let dir = scratch("non-loopback");
    let state_dir = dir.join("state");
    for address in ["0.0.0.0:0", "[::]:0", "192.0.2.10:7443"] {
        let output = Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
            .arg("--state-dir")
            .arg(&state_dir)
            .args(["run", "--listen", address, "--remote-listen", "127.0.0.1:0"])
            .env_remove("NOETAXIS_STATE_DIR")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(output.stdout.is_empty());
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(stderr.contains("loopback"), "{stderr}");
        assert!(!state_dir.exists());
    }
}

#[test]
fn a_daemon_without_a_remote_listener_prints_no_remote_line_and_removes_a_stale_address_file() {
    let dir = scratch("no-remote");
    let state_dir = dir.join("state");
    fs::create_dir(&state_dir).unwrap();
    fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(state_dir.join(REMOTE_ADDRESS_FILE), "127.0.0.1:9\n").unwrap();
    let daemon = Daemon::start(&state_dir);
    assert!(daemon.readiness().starts_with("noetaxisd ready listen="));
    assert!(!state_dir.join(REMOTE_ADDRESS_FILE).exists());
    assert!(!state_dir.join(KEY_FILE).exists());
    let stopped = daemon.stop();
    assert_eq!(stopped.stdout.lines().count(), 1, "{}", stopped.stdout);
    assert!(stopped.stdout.starts_with("noetaxisd ready listen="));
    assert!(stopped.stderr.is_empty(), "{}", stopped.stderr);
}

#[test]
fn the_fingerprint_and_a_device_credential_survive_a_restart_with_the_key_owner_only() {
    let dir = scratch("restart");
    let state_dir = dir.join("state");
    let remote = start(&state_dir);
    let device = remote.enrolled("keeps its pin");
    let fingerprint = remote.fingerprint.clone();
    let created = remote
        .connect(Some(&device.authorization()))
        .post(WORKSPACES_PATH, Some("before"), r#"{"name":"before"}"#)
        .json::<CreateWorkspaceResponse>();
    let certificate = fs::read(state_dir.join(CERTIFICATE_FILE)).unwrap();
    remote.daemon.stop();

    let key_mode = fs::metadata(state_dir.join(KEY_FILE))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(key_mode, 0o600);

    let restarted = start(&state_dir);
    assert_eq!(restarted.fingerprint, fingerprint);
    assert_eq!(
        fs::read(state_dir.join(CERTIFICATE_FILE)).unwrap(),
        certificate
    );
    // The client keeps its pin and its credential; the port is new.
    let mut client = TlsClient::connect(
        restarted.address,
        &fingerprint,
        Some(&device.authorization()),
    );
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert_eq!(listed.workspaces.len(), 1);
    assert_eq!(listed.workspaces[0].id, created.workspace.id);
}

#[test]
fn stalled_connections_that_never_start_tls_hold_back_no_other_client() {
    let dir = scratch("stalled");
    let remote = start(&dir.join("state"));
    let device = remote.enrolled("patient");
    // Connections that never send a byte, and one that stops halfway
    // through a TLS record header.
    let mut stalled: Vec<TcpStream> = (0..4)
        .map(|_| TcpStream::connect(remote.address).unwrap())
        .collect();
    stalled[0].write_all(&[0x16, 0x03, 0x01]).unwrap();
    let started = Instant::now();
    let mut client = remote.connect(Some(&device.authorization()));
    let listed: ListWorkspacesResponse = client.get(WORKSPACES_PATH).json();
    assert!(listed.workspaces.is_empty());
    assert!(
        started.elapsed() < transport_handshake_timeout(),
        "served only after {:?}",
        started.elapsed()
    );
    // A second device enrolls meanwhile too.
    remote.enrolled("also patient");
    drop(stalled);
}

/// The time a stalled handshake may hold its own connection; another
/// client must be served well before it passes.
fn transport_handshake_timeout() -> Duration {
    noetaxis_daemon::transport::HANDSHAKE_TIMEOUT
}

#[test]
fn device_operations_are_split_between_the_listeners() {
    let dir = scratch("split-operations");
    let remote = start(&dir.join("state"));
    let device = remote.enrolled("split");
    let mut client = remote.connect(Some(&device.authorization()));
    // A device can neither list nor revoke devices.
    assert_eq!(
        client.get(DEVICES_PATH).error(404).code,
        ErrorCode::NotFound
    );
    assert_eq!(
        client
            .post(&revoke_device_path(&device.id), None, "")
            .error(404)
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(client.get(ENROLL_PATH).error(404).code, ErrorCode::NotFound);
    assert_eq!(devices(&remote).devices[0].revoked_at, None);

    // The local listener does not enroll, and revokes only a known device.
    let mut local = remote.daemon.client();
    let payload = remote.token("10m");
    let enroll = local.post(
        ENROLL_PATH,
        None,
        &json!({ "token": payload.token(), "name": "local" }).to_string(),
    );
    assert_eq!(enroll.error(404).code, ErrorCode::NotFound);
    for unknown in ["dev_00000000000000000000000000", "ws_nope", "nope"] {
        let reply = local.post(&revoke_device_path(unknown), None, "");
        assert_eq!(reply.error(404).code, ErrorCode::UnknownDevice, "{unknown}");
    }
    assert_eq!(
        Client::connect(remote.daemon.address(), None)
            .get(DEVICES_PATH)
            .error(401)
            .code,
        ErrorCode::Unauthenticated
    );
    // Revoking twice keeps the first time.
    let first: RevokeDeviceResponse = local.post(&revoke_device_path(&device.id), None, "").json();
    let second: RevokeDeviceResponse = local.post(&revoke_device_path(&device.id), None, "").json();
    assert!(first.device.revoked_at.is_some());
    assert_eq!(first, second);
    assert_eq!(devices(&remote).devices, vec![first.device]);
    let refused = remote
        .connect(Some(&device.authorization()))
        .get(WORKSPACES_PATH);
    assert_eq!(refused.error(401).code, ErrorCode::DeviceRevoked);
}
