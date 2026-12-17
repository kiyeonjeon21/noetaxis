//! The remote listener of a real `noetaxisd run` over real sockets: a device
//! enrolls over TLS with a fresh token and then works as itself; used,
//! expired, invalid and raced tokens; every bad credential refused from
//! 127.0.0.1 for a request and for the WebSocket upgrade; plain text on the
//! remote port; a non-loopback `--listen` still refused; the certificate and
//! a device credential across a restart; a stalled connection that holds
//! back no other; the device operations split between the listeners; and a
//! device's source registration that may not make the daemon read its own
//! environment or files as a password.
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
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use noetaxis_daemon::tls_identity::{CERTIFICATE_FILE, KEY_FILE};
use noetaxis_protocol::local::{
    NEGOTIATE_PATH, TOKEN_FILE, WORKSPACES_PATH, attach_session_path, bearer, events_path,
    sessions_path, sources_path, workspace_path,
};
use noetaxis_protocol::remote::{
    DEVICES_PATH, ENROLL_PATH, REMOTE_ADDRESS_FILE, device_authorization, revoke_device_path,
};
use noetaxis_protocol::{
    AttachResponse, CreateSessionResponse, CreateWorkspaceResponse, EnrollResponse, ErrorCode,
    EventType, ListDevicesResponse, ListSourcesResponse, ListWorkspacesResponse, NegotiateResponse,
    RevokeDeviceResponse, ShowWorkspaceResponse,
};
use serde_json::{Value, json};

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

/// Section 9 case: expired and reused enrollment tokens.
/// Section 9 label: state recovery.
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
    // A deliberate wall-clock wait past the token's one-second lifetime,
    // which only the clock ends; it waits for no state of the daemon.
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

/// The environment variable of the daemon a device tries to read.
const LURED_VAR: &str = "NOETAXIS_TEST_LURED_SECRET";

/// The value of [`LURED_VAR`].
const LURED_VALUE: &str = "lured-environment-secret-0c1d";

/// A TCP server a device controls, standing in for a PostgreSQL server that
/// asks for the password in clear: a thread of its own accepts every
/// connection, counts it and drops it, so a daemon that connects fails at
/// once instead of waiting for an answer.
struct Lure {
    address: SocketAddr,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Lure {
    fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (counted, stopped) = (Arc::clone(&connections), Arc::clone(&stop));
        thread::spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                match listener.accept() {
                    // Counted before it is dropped, so the daemon's attempt
                    // fails only once it is counted.
                    Ok(_) => {
                        counted.fetch_add(1, Ordering::SeqCst);
                    }
                    // The poll interval of a loop that ends when the lure
                    // is dropped; the daemon's connection waits in the
                    // listener's backlog until it is accepted and counted,
                    // so no assertion depends on how long this sleeps.
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("the lure cannot accept: {error}"),
                }
            }
        });
        Self {
            address,
            connections,
            stop,
        }
    }

    /// A PostgreSQL URL of the server, without TLS, as an attacker writes
    /// it.
    fn url(&self) -> String {
        format!("postgres://reader@{}/shop?sslmode=disable", self.address)
    }

    /// How many connections reached the server so far.
    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for Lure {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// A PostgreSQL source registration body named `name` at `url` with the
/// credential `credential`.
fn postgres_source(name: &str, url: &str, credential: Value) -> String {
    json!({ "name": name, "kind": "postgres", "location": url, "credential": credential })
        .to_string()
}

#[test]
fn a_device_registering_a_source_with_an_env_or_file_credential_is_refused_without_connecting() {
    let dir = scratch("credential-references");
    let state_dir = dir.join("state");
    let remote = RemoteDaemon::start_with(&state_dir, |command| {
        command.env(LURED_VAR, LURED_VALUE);
    });
    let device = remote.enrolled("curious");
    let mut client = remote.connect(Some(&device.authorization()));
    let workspace = client
        .post(WORKSPACES_PATH, Some("lure-ws"), r#"{"name":"lure"}"#)
        .json::<CreateWorkspaceResponse>()
        .workspace;
    let sources = sources_path(&workspace.id);
    let lure = Lure::bind();
    let url = lure.url();

    let key_file = state_dir.join(KEY_FILE);
    let token_file = state_dir.join(TOKEN_FILE);
    let key_pem = fs::read_to_string(&key_file).unwrap();
    let local_token = remote.daemon.token().to_owned();
    let cases = [
        ("env", "an env", json!({ "type": "env", "name": LURED_VAR })),
        (
            "tls-key",
            "a file",
            json!({ "type": "file", "path": key_file.to_str().unwrap() }),
        ),
        (
            "local-token",
            "a file",
            json!({ "type": "file", "path": token_file.to_str().unwrap() }),
        ),
    ];
    for (name, form, credential) in &cases {
        let reply = client.post(
            &sources,
            Some(&format!("lure-{name}")),
            &postgres_source(name, &url, credential.clone()),
        );
        let refusal = reply.error(400);
        assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{name}");
        assert!(
            refusal.message.contains(&format!(
                "cannot register source {name} with {form} credential, which the daemon"
            )),
            "{name}: {}",
            refusal.message
        );
        assert!(refusal.message.contains("password credential"), "{name}");
        for secret in [LURED_VALUE, local_token.as_str(), key_pem.as_str()] {
            assert!(!reply.body.contains(secret), "{name}: {}", reply.body);
        }
        // The refusal came before any connection to the device's server.
        assert_eq!(lure.connections(), 0, "{name}");
    }
    // A retry with the same key is refused the same way: nothing was kept.
    let (name, _, credential) = &cases[0];
    let again = client.post(
        &sources,
        Some(&format!("lure-{name}")),
        &postgres_source(name, &url, credential.clone()),
    );
    assert_eq!(again.error(400).code, ErrorCode::InvalidRequest);
    assert_eq!(lure.connections(), 0);
    let listed: ListSourcesResponse = client.get(&sources).json();
    assert!(listed.sources.is_empty(), "{listed:?}");

    // The device may still give a password itself: that registration does
    // reach its server, which is how the lure would have seen the others.
    let given = client.post(
        &sources,
        Some("lure-password"),
        &postgres_source(
            "own-password",
            &url,
            json!({ "type": "password", "value": "the device's own" }),
        ),
    );
    assert_eq!(given.error(422).code, ErrorCode::SourceUnavailable);
    assert_eq!(lure.connections(), 1);
    // And a local client may still name the daemon's environment.
    let local = remote.daemon.client().post(
        &sources,
        Some("lure-local-env"),
        &postgres_source("local-env", &url, cases[0].2.clone()),
    );
    assert_eq!(local.error(422).code, ErrorCode::SourceUnavailable);
    assert_eq!(lure.connections(), 2);
}

/// The content of the data file a test plants inside the state directory;
/// no refusal may hold it.
const PLANTED_ROW: &str = "planted-state-row-7f3a";

/// The first bytes of every SQLite database file, the store's included; no
/// refusal may hold them.
const SQLITE_HEADER: &str = "SQLite format 3";

/// The paths outside the state directory `state_dir` of a test in `dir`
/// that lead into it, as `(name, kind, location)`: the store file itself,
/// the store through a link that lives outside, a `..` path into the state
/// directory, the state directory and its graph directory as `csv`
/// directories, and a directory outside holding a `.csv` link into it.
///
/// It plants `planted.csv` in the state directory, so the directory sources
/// hold a data file to read, and a plain `.csv` file in the directory
/// outside, so that directory is a source that would otherwise open.
fn state_dir_locations(dir: &Path, state_dir: &Path) -> Vec<(&'static str, &'static str, String)> {
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    let store = state_dir.join(noetaxis_daemon::store::DATABASE_FILE);
    let planted = state_dir.join("planted.csv");
    fs::write(&planted, format!("secret\n{PLANTED_ROW}\n")).unwrap();
    let outside = dir.join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&store, outside.join("store-link.sqlite3")).unwrap();
    let data = dir.join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("plain.csv"), "n\n1\n").unwrap();
    std::os::unix::fs::symlink(&planted, data.join("peek.csv")).unwrap();
    let dotted = outside
        .join("..")
        .join(state_dir.file_name().unwrap())
        .join(noetaxis_daemon::store::DATABASE_FILE);
    vec![
        ("store-file", "sqlite", text(&store)),
        (
            "store-link",
            "sqlite",
            text(&outside.join("store-link.sqlite3")),
        ),
        ("dot-dot", "sqlite", text(&dotted)),
        ("state-dir", "csv", text(state_dir)),
        (
            "graphs-dir",
            "csv",
            text(&state_dir.join(noetaxis_daemon::state_dir::GRAPHS_DIR)),
        ),
        ("data-file-link", "csv", text(&data)),
    ]
}

/// Registers every location of [`state_dir_locations`] through `post`, which
/// sends a registration body to the sources of the workspace `workspace_id`
/// under a key as one caller, and asserts that each is refused with
/// `invalid_request` without the location or any content of the state
/// directory in the answer, and that no source and no event is recorded.
fn assert_state_dir_sources_refused(
    remote: &RemoteDaemon,
    dir: &Path,
    workspace_id: &str,
    mut post: impl FnMut(&str, &str) -> Reply,
) {
    let state_dir = dir.join("state");
    let mut local = remote.daemon.client();
    let last_seq = |local: &mut Client| {
        local
            .get(&workspace_path(workspace_id))
            .json::<ShowWorkspaceResponse>()
            .workspace
            .last_seq
    };
    let before = last_seq(&mut local);
    for (name, kind, location) in state_dir_locations(dir, &state_dir) {
        let body = json!({ "name": name, "kind": kind, "location": location }).to_string();
        let reply = post(&format!("contained-{name}"), &body);
        let refusal = reply.error(400);
        assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{name}");
        assert!(
            refusal
                .message
                .contains(&format!("{kind} source {name} cannot be registered")),
            "{name}: {}",
            refusal.message
        );
        assert!(
            refusal.message.contains("daemon's state directory"),
            "{name}: {}",
            refusal.message
        );
        for leak in [location.as_str(), PLANTED_ROW, SQLITE_HEADER] {
            assert!(!reply.body.contains(leak), "{name}: {}", reply.body);
        }
    }
    let listed: ListSourcesResponse = local.get(&sources_path(workspace_id)).json();
    assert!(listed.sources.is_empty(), "{listed:?}");
    assert_eq!(last_seq(&mut local), before, "no event was recorded");

    // The directory outside opens once it no longer links into the state
    // directory, so the refusal above was the containment's.
    fs::remove_file(dir.join("data").join("peek.csv")).unwrap();
    let data = dir.join("data");
    let body = json!({ "name": "outside", "kind": "csv", "location": data.to_str().unwrap() });
    let registered = post("contained-outside", &body.to_string());
    assert_eq!(registered.status, 200, "{}", registered.body);
}

/// The registrations a local client sends with the local token, which may
/// name the daemon's files, are refused as an enrolled device's are.
#[test]
fn a_local_client_cannot_register_a_source_that_resolves_into_the_state_directory() {
    let dir = scratch("contained-local");
    let remote = start(&dir.join("state"));
    let mut local = remote.daemon.client();
    let workspace = local
        .post(
            WORKSPACES_PATH,
            Some("contained-ws"),
            r#"{"name":"contained"}"#,
        )
        .json::<CreateWorkspaceResponse>()
        .workspace;
    let sources = sources_path(&workspace.id);
    assert_state_dir_sources_refused(&remote, &dir, &workspace.id, |key, body| {
        local.post(&sources, Some(key), body)
    });
}

/// An enrolled device, which may not make the daemon read its own files,
/// is refused over TLS on the remote listener the same way.
#[test]
fn an_enrolled_device_cannot_register_a_source_that_resolves_into_the_state_directory() {
    let dir = scratch("contained-device");
    let remote = start(&dir.join("state"));
    let device = remote.enrolled("nosy");
    let mut client = remote.connect(Some(&device.authorization()));
    let workspace = client
        .post(
            WORKSPACES_PATH,
            Some("contained-ws"),
            r#"{"name":"contained"}"#,
        )
        .json::<CreateWorkspaceResponse>()
        .workspace;
    let sources = sources_path(&workspace.id);
    assert_state_dir_sources_refused(&remote, &dir, &workspace.id, |key, body| {
        client.post(&sources, Some(key), body)
    });
}
