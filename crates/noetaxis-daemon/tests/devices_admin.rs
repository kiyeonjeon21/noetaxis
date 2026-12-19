//! The device commands of `noetaxisd` as real processes on real state
//! directories, and the TLS identity they create: `device token` prints one
//! enrollment payload line with the fingerprint of the certificate it
//! persisted, the same on every later call and for two processes that need
//! it first at once, with the key file owner-only; the remote address it
//! names, never a wildcard one; the token's lifetime;
//! `device list` and `device revoke` output and exit statuses; the terminal
//! input grant, granted and revoked with `device grant-terminal-input` and
//! `revoke-terminal-input` and shown by `device list`; and the `--help` of
//! each subcommand.
//!
//! Every state directory lives in its own directory under
//! `CARGO_TARGET_TMPDIR`; every child gets the state directory by flag with
//! the variable removed.

mod scratch_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use noetaxis_daemon::device_auth;
use noetaxis_daemon::id::DeviceId;
use noetaxis_daemon::store::{DATABASE_FILE, Store, StoreError};
use noetaxis_daemon::tls_identity::{
    self, CERTIFICATE_FILE, KEY_FILE, TlsIdentity, TlsIdentityError,
};
use noetaxis_protocol::remote::{EnrollmentPayload, REMOTE_ADDRESS_FILE};
use rusqlite::{Connection, OpenFlags};

use scratch_support::Scratch;

/// A fresh path for one test's state directory; nothing exists there yet.
fn scratch(test: &str) -> Scratch {
    scratch_support::scratch("noetaxis-daemon-devices-admin", test)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// `noetaxisd --state-dir <state_dir> <args>`, with the state directory
/// variable removed.
fn noetaxisd(state_dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noetaxisd"));
    command
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR");
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The stdout lines of a run that must succeed without writing to stderr.
fn succeeded(output: &Output, what: &str) -> Vec<String> {
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{what}: {stderr}");
    assert!(stderr.is_empty(), "{what}: {stderr}");
    let stdout = text(&output.stdout);
    assert!(
        stdout.is_empty() || stdout.ends_with('\n'),
        "{what}: {stdout:?}"
    );
    stdout.lines().map(str::to_owned).collect()
}

/// The stdout lines of the device command `args` on `state_dir`, which must
/// succeed.
fn admin(state_dir: &Path, args: &[&str]) -> Vec<String> {
    succeeded(
        &noetaxisd(state_dir, args).output().unwrap(),
        &format!("{args:?}"),
    )
}

/// The stderr of the command `args` on `state_dir`, which must fail with
/// exit status `code` and print nothing on stdout.
fn failed(state_dir: &Path, args: &[&str], code: i32) -> String {
    let output = noetaxisd(state_dir, args).output().unwrap();
    let stderr = text(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{args:?}: {stderr}");
    assert!(
        output.stdout.is_empty(),
        "{args:?}: {}",
        text(&output.stdout)
    );
    stderr
}

/// The one `error:` line of the command `args`, which must fail with exit
/// status 1 and print nothing on stdout.
fn admin_error(state_dir: &Path, args: &[&str]) -> String {
    let stderr = failed(state_dir, args, 1);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.ends_with('\n'), "{stderr}");
    stderr.trim_end().to_owned()
}

/// The one line `device token` prints with `args` after `device token`,
/// checked to be printable ASCII without spaces, and the payload it
/// parses as.
fn token(state_dir: &Path, args: &[&str]) -> (String, EnrollmentPayload) {
    let command: Vec<&str> = ["device", "token"].iter().chain(args).copied().collect();
    let lines = admin(state_dir, &command);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = lines.into_iter().next().unwrap();
    assert!(
        !line.is_empty() && line.bytes().all(|byte| byte.is_ascii_graphic()),
        "{line:?}"
    );
    let payload = EnrollmentPayload::parse(&line).unwrap();
    assert_eq!(payload.encode(), line);
    (line, payload)
}

/// The lifetime, in milliseconds, of every enrollment token the store of
/// `state_dir` recorded, in the order they were issued.
fn token_lifetimes(state_dir: &Path) -> Vec<i64> {
    let connection = Connection::open_with_flags(
        state_dir.join(DATABASE_FILE),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut statement = connection
        .prepare("SELECT expires_at - created_at FROM enrollment_tokens ORDER BY created_at, rowid")
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The parts of a `device <id> enrolled=<ms> revoked=<ms|->
/// terminal_input=<granted|none> name=<name>` line, the grant as whether it
/// is `granted`.
fn parse_device_line(line: &str) -> (String, i64, Option<i64>, bool, String) {
    let rest = line.strip_prefix("device ").unwrap();
    let (id, rest) = rest.split_once(' ').unwrap();
    let (enrolled, rest) = rest.split_once(' ').unwrap();
    let (revoked, rest) = rest.split_once(' ').unwrap();
    let (terminal_input, name) = rest.split_once(' ').unwrap();
    let enrolled = enrolled.strip_prefix("enrolled=").unwrap().parse().unwrap();
    let revoked = match revoked.strip_prefix("revoked=").unwrap() {
        "-" => None,
        at => Some(at.parse().unwrap()),
    };
    let granted = match terminal_input.strip_prefix("terminal_input=").unwrap() {
        "granted" => true,
        "none" => false,
        other => panic!("terminal_input is {other}: {line}"),
    };
    let name = name.strip_prefix("name=").unwrap();
    (id.to_owned(), enrolled, revoked, granted, name.to_owned())
}

#[test]
fn device_token_prints_one_payload_line_with_the_fingerprint_of_the_persisted_certificate() {
    let state_dir = scratch("payload");
    let (line, payload) = token(&state_dir, &[]);
    assert!(line.starts_with("noetaxis-enroll/1/"), "{line}");
    assert_eq!(payload.address(), None);

    let persisted = TlsIdentity::load_or_create(&state_dir).unwrap();
    assert_eq!(payload.fingerprint(), persisted.fingerprint());
    assert_eq!(
        payload.fingerprint(),
        tls_identity::fingerprint(persisted.certificate())
    );
    assert_eq!(mode(&state_dir.join(KEY_FILE)), 0o600);
    assert_eq!(mode(&state_dir.join(CERTIFICATE_FILE)), 0o600);
    assert_eq!(mode(&state_dir), 0o700);

    // The token is one the store issued, and it enrolls a device.
    let store = Store::open(&state_dir).unwrap();
    let enrolled = store.enroll_device(payload.token(), "laptop").unwrap();
    assert_eq!(enrolled.device.name, "laptop");
    // The store keeps a hash of the token, never the token.
    let database = fs::read(state_dir.join(DATABASE_FILE)).unwrap();
    let token = payload.token().as_bytes();
    assert!(!database.windows(token.len()).any(|window| window == token));
}

#[test]
fn a_second_device_token_shows_the_same_fingerprint_and_a_new_token() {
    let state_dir = scratch("second");
    let (_, first) = token(&state_dir, &[]);
    let key = fs::read(state_dir.join(KEY_FILE)).unwrap();
    let certificate = fs::read(state_dir.join(CERTIFICATE_FILE)).unwrap();
    let (_, second) = token(&state_dir, &[]);
    assert_eq!(second.fingerprint(), first.fingerprint());
    assert_ne!(second.token(), first.token());
    assert_eq!(fs::read(state_dir.join(KEY_FILE)).unwrap(), key);
    assert_eq!(
        fs::read(state_dir.join(CERTIFICATE_FILE)).unwrap(),
        certificate
    );
    assert_eq!(mode(&state_dir.join(KEY_FILE)), 0o600);
}

#[test]
fn two_device_token_processes_on_a_fresh_state_directory_print_the_same_fingerprint() {
    for round in 0..3 {
        let state_dir = scratch(&format!("race-{round}"));
        let children: Vec<_> = (0..2)
            .map(|_| {
                noetaxisd(&state_dir, &["device", "token"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let payloads: Vec<EnrollmentPayload> = children
            .into_iter()
            .map(|child| {
                let lines = succeeded(&child.wait_with_output().unwrap(), "device token");
                assert_eq!(lines.len(), 1, "{lines:?}");
                EnrollmentPayload::parse(&lines[0]).unwrap()
            })
            .collect();
        let persisted = TlsIdentity::load_or_create(&state_dir).unwrap();
        for payload in &payloads {
            assert_eq!(payload.fingerprint(), persisted.fingerprint());
        }
        assert_ne!(payloads[0].token(), payloads[1].token());
        assert_eq!(mode(&state_dir.join(KEY_FILE)), 0o600);
    }
}

#[test]
fn device_token_names_the_remote_address_when_its_file_exists() {
    let state_dir = scratch("address");
    token(&state_dir, &[]);
    for address in ["127.0.0.1:7443", "[::1]:7443"] {
        fs::write(state_dir.join(REMOTE_ADDRESS_FILE), format!("{address}\n")).unwrap();
        let (line, payload) = token(&state_dir, &[]);
        assert_eq!(payload.address(), Some(address));
        assert!(line.ends_with(&format!("/{address}")), "{line}");
    }
    fs::write(state_dir.join(REMOTE_ADDRESS_FILE), "nowhere\n").unwrap();
    let error = admin_error(&state_dir, &["device", "token"]);
    assert!(error.contains(REMOTE_ADDRESS_FILE), "{error}");
}

#[test]
fn device_token_leaves_out_a_wildcard_remote_address_with_a_note() {
    let state_dir = scratch("wildcard");
    token(&state_dir, &[]);
    // What a daemon started with --remote-listen 0.0.0.0:<PORT> or
    // [::]:<PORT> writes to its remote-address file.
    for (address, port) in [
        ("0.0.0.0:53567", "53567"),
        ("[::]:7443", "7443"),
        ("[::ffff:0.0.0.0]:7443", "7443"),
    ] {
        fs::write(state_dir.join(REMOTE_ADDRESS_FILE), format!("{address}\n")).unwrap();
        let output = noetaxisd(&state_dir, &["device", "token"])
            .output()
            .unwrap();
        let stderr = text(&output.stderr);
        assert_eq!(output.status.code(), Some(0), "{address}: {stderr}");
        let stdout = text(&output.stdout);
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(lines.len(), 1, "{address}: {stdout}");
        let payload = EnrollmentPayload::parse(lines[0]).unwrap();
        assert_eq!(payload.address(), None, "{address}: {stdout}");
        assert_eq!(payload.encode(), lines[0]);
        // With its colon, since the random token and the fingerprint are
        // hexadecimal and base32 and hold the bare digits now and then.
        assert!(
            !stdout.contains(&format!(":{port}")),
            "{address}: the payload names the port"
        );
        // One note says why and how the device gives the address.
        assert_eq!(stderr.lines().count(), 1, "{address}: {stderr}");
        assert!(stderr.starts_with("note: "), "{address}: {stderr}");
        assert!(
            stderr.contains(&format!("--address <HOST>:{port}")),
            "{address}: {stderr}"
        );
        // The token is issued all the same.
        let store = Store::open(&state_dir).unwrap();
        store.enroll_device(payload.token(), address).unwrap();
    }
    // A specific address is still named, without a note.
    fs::write(state_dir.join(REMOTE_ADDRESS_FILE), "192.0.2.10:7443\n").unwrap();
    let (_, payload) = token(&state_dir, &[]);
    assert_eq!(payload.address(), Some("192.0.2.10:7443"));
}

#[test]
fn device_token_issues_the_token_for_its_ttl_and_refuses_zero_or_too_long() {
    let state_dir = scratch("ttl");
    token(&state_dir, &[]);
    token(&state_dir, &["--ttl", "1"]);
    token(&state_dir, &["--ttl", "90s"]);
    token(&state_dir, &["--ttl", "2h"]);
    token(&state_dir, &["--ttl", "24h"]);
    assert_eq!(
        token_lifetimes(&state_dir),
        [600_000, 1_000, 90_000, 7_200_000, 86_400_000]
    );

    for ttl in ["0", "0s", "86401", "25h", "-1", "10x", ""] {
        let stderr = failed(&state_dir, &["device", "token", &format!("--ttl={ttl}")], 2);
        assert!(stderr.contains("--ttl"), "{ttl}: {stderr}");
    }
    assert!(failed(&state_dir, &["device", "token", "--ttl", "0"], 2).contains("above zero"));
    assert!(failed(&state_dir, &["device", "token", "--ttl", "25h"], 2).contains("24 hours"));
    // A refused lifetime issues nothing.
    assert_eq!(token_lifetimes(&state_dir).len(), 5);
}

#[test]
fn device_list_prints_one_line_per_device_without_a_secret_or_a_hash() {
    let state_dir = scratch("list");
    assert!(admin(&state_dir, &["device", "list"]).is_empty());

    let store = Store::open(&state_dir).unwrap();
    let mut enrolled = Vec::new();
    for name in ["Studio Mac", "back\\slash\nline"] {
        let (_, payload) = token(&state_dir, &[]);
        enrolled.push(store.enroll_device(payload.token(), name).unwrap());
    }
    let revoked = admin(
        &state_dir,
        &["device", "revoke", enrolled[1].device.id.as_str()],
    );
    assert_eq!(revoked, [format!("ok {}", enrolled[1].device.id)]);

    let lines = admin(&state_dir, &["device", "list"]);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let first = parse_device_line(&lines[0]);
    assert_eq!(first.0, enrolled[0].device.id.as_str());
    assert_eq!(first.1, enrolled[0].device.enrolled_at);
    assert_eq!(first.2, None);
    assert!(!first.3, "{lines:?}");
    assert_eq!(first.4, "Studio Mac");
    let second = parse_device_line(&lines[1]);
    assert_eq!(second.0, enrolled[1].device.id.as_str());
    assert!(second.2.is_some_and(|at| at >= second.1), "{lines:?}");
    assert!(!second.3, "{lines:?}");
    assert_eq!(second.4, "back\\\\slash\\nline");

    let output = lines.join("\n");
    for device in &enrolled {
        let secret = device.secret.as_str();
        assert!(!output.contains(secret), "{output}");
        assert!(
            !output.contains(&hex(&device_auth::hash(secret))),
            "{output}"
        );
    }
}

#[test]
fn device_revoke_prints_ok_keeps_the_first_time_and_refuses_an_unknown_device() {
    let state_dir = scratch("revoke");
    let store = Store::open(&state_dir).unwrap();
    let (_, payload) = token(&state_dir, &[]);
    let device = store
        .enroll_device(payload.token(), "phone")
        .unwrap()
        .device;
    let id = device.id.as_str();

    assert_eq!(
        admin(&state_dir, &["device", "revoke", id]),
        [format!("ok {id}")]
    );
    let first = parse_device_line(&admin(&state_dir, &["device", "list"])[0]);
    assert!(first.2.is_some());
    // Revoking again changes nothing and answers the same.
    assert_eq!(
        admin(&state_dir, &["device", "revoke", id]),
        [format!("ok {id}")]
    );
    let again = parse_device_line(&admin(&state_dir, &["device", "list"])[0]);
    assert_eq!(again, first);

    let unknown = DeviceId::mint().unwrap();
    let error = admin_error(&state_dir, &["device", "revoke", unknown.as_str()]);
    assert!(error.contains(unknown.as_str()), "{error}");
    let error = admin_error(&state_dir, &["device", "revoke", "ws_nope"]);
    assert!(error.contains("ws_nope"), "{error}");
    // The device revoke needs its argument.
    let usage = failed(&state_dir, &["device", "revoke"], 2);
    assert!(usage.contains("<DEVICE_ID>"), "{usage}");
    assert_eq!(admin(&state_dir, &["device", "list"]).len(), 1);
    assert!(matches!(
        store.revoke_device(&unknown),
        Err(StoreError::UnknownDevice { .. })
    ));
}

#[test]
fn the_terminal_input_grant_is_granted_revoked_and_listed() {
    let state_dir = scratch("terminal-input");
    let store = Store::open(&state_dir).unwrap();
    let mut devices = Vec::new();
    for name in ["laptop", "phone"] {
        let (_, payload) = token(&state_dir, &[]);
        devices.push(store.enroll_device(payload.token(), name).unwrap().device);
    }
    let (laptop, phone) = (devices[0].id.as_str(), devices[1].id.as_str());
    // The grant of each device, as `device list` shows it.
    let grants = || -> Vec<(String, bool)> {
        admin(&state_dir, &["device", "list"])
            .iter()
            .map(|line| {
                let (id, _, _, granted, _) = parse_device_line(line);
                (id, granted)
            })
            .collect()
    };
    let expect = |laptop_granted: bool, phone_granted: bool| {
        vec![
            (laptop.to_owned(), laptop_granted),
            (phone.to_owned(), phone_granted),
        ]
    };
    // No device holds the grant until an administrator grants it.
    assert_eq!(grants(), expect(false, false));
    let lines = admin(&state_dir, &["device", "list"]);
    assert!(
        lines[0].contains(" revoked=- terminal_input=none name=laptop"),
        "{lines:?}"
    );

    assert_eq!(
        admin(&state_dir, &["device", "grant-terminal-input", laptop]),
        [format!("ok {laptop}")]
    );
    assert_eq!(grants(), expect(true, false));
    let lines = admin(&state_dir, &["device", "list"]);
    assert!(
        lines[0].contains(" revoked=- terminal_input=granted name=laptop"),
        "{lines:?}"
    );
    // Granting again keeps the grant and answers the same.
    assert_eq!(
        admin(&state_dir, &["device", "grant-terminal-input", laptop]),
        [format!("ok {laptop}")]
    );
    assert_eq!(grants(), expect(true, false));

    assert_eq!(
        admin(&state_dir, &["device", "revoke-terminal-input", laptop]),
        [format!("ok {laptop}")]
    );
    assert_eq!(grants(), expect(false, false));
    // Revoking a grant the device does not hold changes nothing.
    assert_eq!(
        admin(&state_dir, &["device", "revoke-terminal-input", phone]),
        [format!("ok {phone}")]
    );
    assert_eq!(grants(), expect(false, false));

    // A revoked device shows no grant, whatever was granted.
    admin(&state_dir, &["device", "grant-terminal-input", phone]);
    assert_eq!(grants(), expect(false, true));
    admin(&state_dir, &["device", "revoke", phone]);
    assert_eq!(grants(), expect(false, false));
    let phone_line = parse_device_line(&admin(&state_dir, &["device", "list"])[1]);
    assert!(phone_line.2.is_some(), "{phone_line:?}");
    assert!(
        store.devices().unwrap()[1]
            .terminal_input_granted_at
            .is_some()
    );
}

#[test]
fn granting_terminal_input_to_an_unknown_device_is_refused() {
    let state_dir = scratch("terminal-input-unknown");
    let store = Store::open(&state_dir).unwrap();
    let (_, payload) = token(&state_dir, &[]);
    let device = store
        .enroll_device(payload.token(), "laptop")
        .unwrap()
        .device;
    let before = admin(&state_dir, &["device", "list"]);

    let unknown = DeviceId::mint().unwrap();
    for command in ["grant-terminal-input", "revoke-terminal-input"] {
        let error = admin_error(&state_dir, &["device", command, unknown.as_str()]);
        assert_eq!(error, format!("error: no device has the ID {unknown}"));
        let error = admin_error(&state_dir, &["device", command, "ws_nope"]);
        assert!(error.contains("ws_nope"), "{error}");
        let usage = failed(&state_dir, &["device", command], 2);
        assert!(usage.contains("<DEVICE_ID>"), "{usage}");
    }
    // Nothing changed for the enrolled device.
    assert_eq!(admin(&state_dir, &["device", "list"]), before);
    assert_eq!(store.devices().unwrap(), [device]);
    assert!(matches!(
        store.grant_terminal_input(&unknown),
        Err(StoreError::UnknownDevice { .. })
    ));
}

#[test]
fn device_subcommands_describe_themselves_in_help() {
    let state_dir = scratch("help");
    let help = |args: &[&str]| {
        let lines = admin(&state_dir, args);
        lines.join("\n")
    };
    let group = help(&["device", "--help"]);
    for command in [
        "token",
        "list",
        "revoke",
        "grant-terminal-input",
        "revoke-terminal-input",
    ] {
        assert!(
            group
                .lines()
                .any(|line| line.trim_start().starts_with(&format!("{command} "))),
            "{command}: {group}"
        );
    }
    let top = help(&["--help"]);
    assert!(
        top.lines()
            .any(|line| line.trim_start().starts_with("device ")),
        "{top}"
    );

    let token = help(&["device", "token", "--help"]);
    for documented in [
        "--ttl <DURATION>",
        "[default: 10m]",
        "24h",
        "noetaxis-enroll/1/<TOKEN>/<FINGERPRINT>[/<HOST:PORT>]",
        "fingerprint",
        "0600",
    ] {
        assert!(token.contains(documented), "{documented}: {token}");
    }
    let list = help(&["device", "list", "--help"]);
    assert!(
        list.contains(
            "device <ID> enrolled=<MS> revoked=<MS|-> terminal_input=<granted|none> name=<NAME>"
        ),
        "{list}"
    );
    assert!(list.contains("once the device is revoked"), "{list}");
    assert!(list.contains("No secret and no hash"), "{list}");
    let revoke = help(&["device", "revoke", "--help"]);
    assert!(revoke.contains("<DEVICE_ID>"), "{revoke}");
    assert!(revoke.contains("ok <DEVICE_ID>"), "{revoke}");
    for command in ["grant-terminal-input", "revoke-terminal-input"] {
        let text = help(&["device", command, "--help"]);
        assert!(text.contains("<DEVICE_ID>"), "{text}");
        assert!(text.contains("ok <DEVICE_ID>"), "{text}");
        assert!(text.contains("terminal input"), "{text}");
    }
    // Help starts nothing and creates no state directory.
    assert!(!state_dir.exists());
}

#[test]
fn a_certificate_without_its_key_is_an_error_and_a_lone_key_is_replaced() {
    let state_dir = scratch("missing-key");
    let first = TlsIdentity::load_or_create(&state_dir).unwrap();
    fs::remove_file(state_dir.join(KEY_FILE)).unwrap();
    let error = TlsIdentity::load_or_create(&state_dir).unwrap_err();
    assert!(
        matches!(error, TlsIdentityError::MissingKey { .. }),
        "{error}"
    );
    let line = admin_error(&state_dir, &["device", "token"]);
    assert!(line.contains(KEY_FILE), "{line}");
    // No token was issued for a payload that could not be printed.
    assert!(!state_dir.join(DATABASE_FILE).exists());

    // A creation cut short before the certificate was written starts again.
    fs::remove_file(state_dir.join(CERTIFICATE_FILE)).unwrap();
    fs::write(state_dir.join(KEY_FILE), "half").unwrap();
    let second = TlsIdentity::load_or_create(&state_dir).unwrap();
    assert_ne!(second.fingerprint(), first.fingerprint());
    assert_eq!(mode(&state_dir.join(KEY_FILE)), 0o600);
}

#[test]
fn an_invalid_key_file_is_refused_without_quoting_it() {
    let state_dir = scratch("invalid-key");
    TlsIdentity::load_or_create(&state_dir).unwrap();
    let garbage = "-----BEGIN PRIVATE KEY-----\nc2VjcmV0LWJ5dGVz!!\n-----END PRIVATE KEY-----\n";
    fs::write(state_dir.join(KEY_FILE), garbage).unwrap();
    let error = TlsIdentity::load_or_create(&state_dir)
        .unwrap_err()
        .to_string();
    assert!(error.contains(KEY_FILE), "{error}");
    assert!(!error.contains("c2VjcmV0"), "{error}");
    let line = admin_error(&state_dir, &["device", "token"]);
    assert!(!line.contains("c2VjcmV0"), "{line}");
}

#[test]
fn the_identity_debug_form_shows_the_fingerprint_and_never_the_key() {
    let state_dir = scratch("debug");
    let identity = TlsIdentity::load_or_create(&state_dir).unwrap();
    let shown = format!("{identity:?} {:?}", identity.key());
    assert!(shown.contains(identity.fingerprint()), "{shown}");
    let pem = fs::read_to_string(state_dir.join(KEY_FILE)).unwrap();
    assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----"), "key file");
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let (chunks, _) = body.as_bytes().as_chunks::<12>();
    for chunk in chunks {
        let chunk = std::str::from_utf8(chunk).unwrap();
        assert!(!shown.contains(chunk), "{shown}");
    }
    let key = identity.key();
    assert!(
        !shown.contains(&hex(key.secret_der())),
        "the DER of the key is shown"
    );
}
