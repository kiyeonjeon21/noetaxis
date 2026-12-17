//! PostgreSQL sources of a workspace over protocol version 1 against a real
//! `noetaxisd run` over real sockets and the fixture server: registration by
//! secret reference with its `source.registered` event, refusals of a source
//! without a password the daemon can read and of a client without the local
//! token, an inline password moved to the secret backend and never stored
//! as given, the marker test that looks for the password on every surface
//! the daemon writes or sends, at the default log level and at the most
//! verbose one, and discovery of the fixture's `ledger` schema beside a CSV
//! source across a restart.
//!
//! `postgres_support` describes the server and when these tests skip or
//! fail: without `NOETAXIS_TEST_POSTGRES_URL` they skip with a notice, and
//! with `CI` set they fail naming it.
//! The marker is the real password of the fixture role `noetaxis_reader`,
//! [`READER_PASSWORD`], which holds an at sign, a slash, a colon, a percent
//! sign and a space; every scan looks for it plain and percent-encoded in
//! upper and lower case hexadecimal.
//! A password the daemon reads by reference is set on the spawned daemon
//! only, never on the test process, and a failing scan names the surface and
//! the form it found, never the text around it.
//!
//! Each test runs its own daemon on its own state directory under
//! `CARGO_TARGET_TMPDIR`, listening on a port the operating system chose,
//! with the file secret backend (see `daemon_support`); no fixed sleep gates
//! an assertion.

#[path = "../../noetaxis-core/tests/postgres_support/mod.rs"]
mod postgres_support;

mod daemon_support;

#[path = "daemon_support/capture.rs"]
mod capture_support;

mod scratch_support;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use noetaxis_core::graph::NodeKind;
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_daemon::id::SourceId;
use noetaxis_daemon::store::DATABASE_FILE;
use noetaxis_protocol::local::{self, WORKSPACES_PATH};
use noetaxis_protocol::{
    CreateWorkspaceResponse, CredentialRef, DiscoverSourceResponse, ErrorCode, Event, EventType,
    ListSourcesResponse, RegisterSourceResponse, ShowSourceResponse, ShowWorkspaceResponse, Source,
    SourceGraph,
};
use serde::Deserialize;
use serde_json::{Value, json};

use capture_support::{Capture, Direction};
use daemon_support::{Client, Daemon, Reply};
use postgres_support::{READER, READER_PASSWORD, Server, Url, server};
use scratch_support::Scratch;

/// The variable of the spawned daemon that holds the reader's password, which
/// an `env` credential names.
const PASSWORD_VAR: &str = "NOETAXIS_TEST_SOURCE_PASSWORD";

/// The variable of the spawned daemon that holds a wrong password.
const WRONG_PASSWORD_VAR: &str = "NOETAXIS_TEST_WRONG_SOURCE_PASSWORD";

/// A variable no spawned daemon has.
const UNSET_VAR: &str = "NOETAXIS_TEST_UNSET_SOURCE_PASSWORD";

/// A password the reader does not have.
const WRONG_PASSWORD: &str = "wrong@reader/pw:17% unsafe";

/// The hexadecimal digits of a percent-encoding, in upper and lower case.
const UPPER: &[u8; 16] = b"0123456789ABCDEF";
const LOWER: &[u8; 16] = b"0123456789abcdef";

/// The levels a log record may have.
const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

/// One log record, as the help of `noetaxisd run` documents it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    timestamp: String,
    level: String,
    target: String,
    message: String,
    fields: BTreeMap<String, Value>,
}

/// A fresh directory for one test; its state directory is `state` inside
/// it, which does not exist yet.
fn scratch(test: &str) -> Scratch {
    let dir = scratch_support::scratch("noetaxis-daemon-sources-postgres", test);
    fs::create_dir(&dir).unwrap();
    dir
}

/// `value` with every byte other than an ASCII letter, digit, `-`, `.`, `_`
/// or `~` written as `%` and two digits of `hex`.
fn percent_encoded(value: &str, hex: &[u8; 16]) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(hex[usize::from(byte >> 4)]));
            encoded.push(char::from(hex[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

/// The texts no surface may hold, each with a name a failure shows instead
/// of the text.
struct Secrets {
    needles: Vec<(String, Vec<u8>)>,
}

impl Secrets {
    /// The marker, the wrong password and the superuser's password of
    /// `server`, each plain and percent-encoded in either case.
    fn of(server: &Server) -> Self {
        let mut secrets = Self {
            needles: Vec::new(),
        };
        secrets.add_secret("the marker", READER_PASSWORD);
        secrets.add_secret("the wrong password", WRONG_PASSWORD);
        if !server.password.is_empty() {
            secrets.add_secret("the superuser's password", &server.password);
        }
        secrets
    }

    fn add_secret(&mut self, name: &str, value: &str) {
        self.add_text(&format!("{name}, plain"), value);
        self.add_text(
            &format!("{name}, percent-encoded"),
            &percent_encoded(value, UPPER),
        );
        self.add_text(
            &format!("{name}, percent-encoded in lower case"),
            &percent_encoded(value, LOWER),
        );
    }

    /// Adds `text`, such as a URL as a client gave it, under `name`.
    fn add_text(&mut self, name: &str, text: &str) {
        self.needles
            .push((name.to_owned(), text.as_bytes().to_vec()));
    }

    /// The name of the first text `bytes` holds, if any.
    fn find(&self, bytes: &[u8]) -> Option<&str> {
        self.needles
            .iter()
            .find(|(_, needle)| bytes.windows(needle.len()).any(|window| window == needle))
            .map(|(name, _)| name.as_str())
    }

    /// Fails, naming `surface` and the form found, when `bytes` holds one of
    /// the texts.
    fn assert_absent(&self, surface: &str, bytes: impl AsRef<[u8]>) {
        if let Some(found) = self.find(bytes.as_ref()) {
            panic!("{found} is in {surface}");
        }
    }

    /// Shows that the scan is not vacuous: it finds the marker planted in a
    /// scratch file of `dir` in each of its forms.
    fn prove_on_planted_files(&self, dir: &Path) {
        for (form, text) in [
            ("plain", READER_PASSWORD.to_owned()),
            ("percent-encoded", percent_encoded(READER_PASSWORD, UPPER)),
            (
                "percent-encoded in lower case",
                percent_encoded(READER_PASSWORD, LOWER),
            ),
        ] {
            let planted = dir.join(format!("planted-{}", form.replace(' ', "-")));
            fs::write(&planted, format!("before {text} after\n")).unwrap();
            assert_eq!(
                self.find(&fs::read(&planted).unwrap()),
                Some(format!("the marker, {form}").as_str()),
                "the scan misses the planted {form} marker"
            );
            fs::remove_file(&planted).unwrap();
        }
        assert_eq!(self.find(b"nothing secret here"), None);
    }
}

/// The reader's URL without a password.
fn without_password(server: &Server) -> Url {
    Url {
        password: None,
        ..server.reader()
    }
}

/// The location the daemon stores for the PostgreSQL URL `url`: the URL
/// without its password, as the core's URL parser writes it.
fn stored_location(url: &str) -> String {
    PostgresConnector::from_url_with_env("expected", url, |_| None)
        .unwrap()
        .config()
        .location()
        .to_owned()
}

/// Writes `content` to the new owner-only (0600) file `path`.
fn owner_only_file(path: &Path, content: &str) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(content.as_bytes()).unwrap();
}

/// Runs the one-shot `noetaxisd --state-dir <state_dir> <args>`.
fn one_shot(state_dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_noetaxisd"))
        .arg("--state-dir")
        .arg(state_dir)
        .args(args)
        .env_remove("NOETAXIS_STATE_DIR")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Every file under `dir`, recursively, except under `skipped`.
fn files_under(dir: &Path, skipped: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.starts_with(skipped) {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The names of the entries of `dir`, none when it does not exist.
fn entries(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = read
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The records of `stderr`, each line parsed as one record of the
/// documented structure.
fn records(stderr: &str) -> Vec<Record> {
    let records: Vec<Record> = stderr
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("a stderr line is not a log record: {error}"))
        })
        .collect();
    for record in &records {
        assert!(LEVELS.contains(&record.level.as_str()), "{record:?}");
        assert!(record.timestamp.ends_with('Z'), "{record:?}");
        assert!(!record.target.is_empty(), "{record:?}");
    }
    records
}

/// The log records of `records` whose message is `message`.
fn logged<'a>(records: &'a [Record], message: &str) -> Vec<&'a Record> {
    records
        .iter()
        .filter(|record| record.message == message)
        .collect()
}

/// A test client of one daemon whose every message is captured.
struct Session<'a> {
    daemon: &'a Daemon,
    client: Client,
    capture: Capture,
}

impl<'a> Session<'a> {
    fn new(daemon: &'a Daemon, capture: &Capture) -> Self {
        Self {
            daemon,
            client: daemon.client(),
            capture: capture.clone(),
        }
    }

    fn get(&mut self, path: &str) -> Reply {
        self.capture.get(&mut self.client, path)
    }

    fn post(&mut self, path: &str, key: &str, body: &Value) -> Reply {
        self.capture
            .post(&mut self.client, path, Some(key), &body.to_string())
    }

    fn create_workspace(&mut self, name: &str) -> String {
        let created: CreateWorkspaceResponse = self
            .post(WORKSPACES_PATH, "workspace", &json!({ "name": name }))
            .json();
        created.workspace.id
    }

    fn register(&mut self, workspace_id: &str, key: &str, body: &Value) -> Reply {
        self.post(&local::sources_path(workspace_id), key, body)
    }

    fn registered(&mut self, workspace_id: &str, key: &str, body: &Value) -> Source {
        let answer: RegisterSourceResponse = self.register(workspace_id, key, body).json();
        assert_eq!(answer.seq, self.last_seq(workspace_id));
        answer.source
    }

    fn discover(&mut self, source_id: &str, key: &str) -> Reply {
        self.post(&local::discover_source_path(source_id), key, &json!({}))
    }

    fn discovered(&mut self, source_id: &str, key: &str) -> DiscoverSourceResponse {
        self.discover(source_id, key).json()
    }

    fn list(&mut self, workspace_id: &str) -> Vec<Source> {
        let listed: ListSourcesResponse = self.get(&local::sources_path(workspace_id)).json();
        listed.sources
    }

    fn show(&mut self, source_id: &str) -> ShowSourceResponse {
        self.get(&local::source_path(source_id)).json()
    }

    /// The graph a show answers, which must exist.
    fn graph(&mut self, source_id: &str) -> SourceGraph {
        self.show(source_id)
            .graph
            .unwrap_or_else(|| panic!("source {source_id} has no graph"))
    }

    fn last_seq(&mut self, workspace_id: &str) -> u64 {
        let shown: ShowWorkspaceResponse = self.get(&local::workspace_path(workspace_id)).json();
        shown.workspace.last_seq
    }

    /// Every event of `workspace_id`, replayed from the start.
    fn replay(&self, workspace_id: &str) -> Vec<Event> {
        let (mut follower, subscribed) = self.capture.subscribe(self.daemon, workspace_id, 0);
        (0..subscribed.latest_seq)
            .map(|_| follower.event())
            .collect()
    }
}

fn table_names(graph: &SourceGraph) -> BTreeSet<(String, String)> {
    graph
        .tables
        .iter()
        .map(|table| (table.schema.clone(), table.name.clone()))
        .collect()
}

fn relationship_keys(graph: &SourceGraph) -> BTreeSet<String> {
    graph
        .relationships
        .iter()
        .map(|relationship| relationship.key.clone())
        .collect()
}

/// The absolute, canonical path of the CSV fixtures of the oracle:
/// `users.csv`, `payments.csv` and `events.csv`.
fn csv_dir() -> String {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/data"))
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned()
}

#[test]
fn a_postgres_source_registers_by_env_reference_with_one_event_on_the_stream_and_in_replay() {
    let Some(server) = server() else { return };
    let dir = scratch("register-by-env-reference");
    let state_dir = dir.join("state");
    let daemon = Daemon::start_with(&state_dir, |command| {
        command.env(PASSWORD_VAR, READER_PASSWORD);
    });
    let capture = Capture::default();
    let mut session = Session::new(&daemon, &capture);
    let workspace_id = session.create_workspace("ledger");
    let (mut follower, subscribed) = capture.subscribe(&daemon, &workspace_id, 1);
    assert_eq!(subscribed.latest_seq, 1);

    let location = without_password(server).build();
    let answer: RegisterSourceResponse = session
        .register(
            &workspace_id,
            "register",
            &json!({
                "name": "ledger",
                "kind": "postgres",
                "location": location,
                "credential": { "type": "env", "name": PASSWORD_VAR },
            }),
        )
        .json();
    let source = &answer.source;
    assert!(source.id.starts_with("src_"), "{}", source.id);
    SourceId::parse(&source.id).unwrap();
    assert_eq!(source.workspace_id, workspace_id);
    assert_eq!(source.name, "ledger");
    assert_eq!(source.kind, "postgres");
    assert_eq!(source.location, stored_location(&location));
    assert!(
        source.location.contains("sslrootcert="),
        "{}",
        source.location
    );
    assert_eq!(
        source.credential,
        Some(CredentialRef::Env {
            name: PASSWORD_VAR.to_owned()
        })
    );
    assert_eq!(answer.seq, 2);
    assert_eq!(session.last_seq(&workspace_id), 2);

    let event = follower.event();
    assert_eq!(event.seq, 2);
    assert_eq!(event.event_type, EventType::SourceRegistered);
    assert_eq!(event.subject_id, source.id);
    assert_eq!(
        event.payload,
        json!({ "name": "ledger", "kind": "postgres" })
    );
    drop(follower);

    let events = session.replay(&workspace_id);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1], event);
    assert_eq!(session.list(&workspace_id), vec![source.clone()]);
}

#[test]
fn a_postgres_source_without_a_password_it_can_read_is_refused_and_changes_nothing() {
    let Some(server) = server() else { return };
    let dir = scratch("refused-without-password");
    let state_dir = dir.join("state");
    let daemon = Daemon::start(&state_dir);
    let capture = Capture::default();
    let mut session = Session::new(&daemon, &capture);
    let workspace_id = session.create_workspace("refusals");
    let seq = session.last_seq(&workspace_id);
    let location = without_password(server).build();
    for (name, credential, code, named) in [
        // The server wants a password, and the daemon never takes its own
        // PGPASSWORD.
        (
            "no-credential",
            Value::Null,
            ErrorCode::SourceUnavailable,
            "no-credential",
        ),
        (
            "unset-env",
            json!({ "type": "env", "name": UNSET_VAR }),
            ErrorCode::SecretUnavailable,
            UNSET_VAR,
        ),
    ] {
        let mut body = json!({ "name": name, "kind": "postgres", "location": location });
        if !credential.is_null() {
            body["credential"] = credential;
        }
        let refused = session
            .register(&workspace_id, &format!("register-{name}"), &body)
            .error(422);
        assert_eq!(refused.code, code, "{name}: {}", refused.message);
        assert!(refused.message.contains(named), "{}", refused.message);
        assert_eq!(session.list(&workspace_id), Vec::<Source>::new(), "{name}");
        assert_eq!(session.last_seq(&workspace_id), seq, "{name}");
        assert_eq!(entries(&state_dir.join("secrets")), Vec::<String>::new());
    }

    // Neither the sources nor their events are open to a client without the
    // local token.
    let mut stranger = Client::connect(daemon.address(), None);
    let events = local::events_path(&workspace_id);
    for reply in [
        stranger.get(&local::sources_path(&workspace_id)),
        stranger.post(
            &local::sources_path(&workspace_id),
            Some("stranger"),
            &json!({ "name": "ledger", "kind": "postgres", "location": location }).to_string(),
        ),
        stranger.upgrade(&events),
        daemon_support::websocket_handshake(daemon.address(), &events, None),
    ] {
        assert_eq!(reply.error(401).code, ErrorCode::Unauthenticated);
    }
    assert_eq!(session.replay(&workspace_id).len() as u64, seq);
}

#[test]
fn an_inline_password_is_moved_to_the_secret_backend_and_never_stored_as_given() {
    let Some(server) = server() else { return };
    let dir = scratch("inline-password");
    let state_dir = dir.join("state");
    let bare = without_password(server).build();
    let userinfo = server.reader().build();
    let parameter = format!(
        "{bare}&password={}",
        percent_encoded(READER_PASSWORD, UPPER)
    );
    let wrong = Url {
        password: Some(WRONG_PASSWORD.to_owned()),
        ..server.reader()
    }
    .build();
    let mut secrets = Secrets::of(server);
    secrets.add_text("the URL with the password in its userinfo", &userinfo);
    secrets.add_text("the URL with a password parameter", &parameter);
    secrets.add_text("the URL with the wrong password", &wrong);
    secrets.prove_on_planted_files(&dir);

    let daemon = Daemon::start_with(&state_dir, |command| {
        command.args(["--log-level", "trace"]);
    });
    let capture = Capture::default();
    let mut session = Session::new(&daemon, &capture);
    let workspace_id = session.create_workspace("inline");
    let mut sources = Vec::new();
    for (name, url) in [("userinfo", &userinfo), ("parameter", &parameter)] {
        let source = session.registered(
            &workspace_id,
            &format!("register-{name}"),
            &json!({ "name": name, "kind": "postgres", "location": url }),
        );
        assert_eq!(source.location, stored_location(&bare), "{name}");
        assert_eq!(
            source.credential,
            Some(CredentialRef::Stored {
                backend: "file".to_owned()
            }),
            "{name}"
        );
        // The source connects with the password the backend now holds.
        let discovered = session.discovered(&source.id, &format!("discover-{name}"));
        assert_eq!(discovered.revision, 1, "{name}");
        assert!(discovered.tables > 0, "{name}: {discovered:?}");
        sources.push(source);
    }
    assert_eq!(entries(&state_dir.join("secrets")).len(), 2);

    let sources_before = session.list(&workspace_id);
    let seq_before = session.last_seq(&workspace_id);
    let secrets_before = entries(&state_dir.join("secrets"));
    let refused = session
        .register(
            &workspace_id,
            "register-wrong",
            &json!({ "name": "wrong", "kind": "postgres", "location": wrong }),
        )
        .error(422);
    assert_eq!(refused.code, ErrorCode::SourceUnavailable);
    secrets.assert_absent("the refusal's message", &refused.message);
    assert!(refused.message.contains("wrong"), "{}", refused.message);
    // The refusal names the source, never its connection string or user.
    assert!(!refused.message.contains("://"), "{}", refused.message);
    assert!(
        !refused.message.contains(&format!("{READER}@")),
        "{}",
        refused.message
    );
    assert_eq!(session.list(&workspace_id), sources_before);
    assert_eq!(session.last_seq(&workspace_id), seq_before);
    assert_eq!(entries(&state_dir.join("secrets")), secrets_before);
    drop(session);
    let stopped = daemon.stop();

    // The raw bytes of the store and its sidecars, idempotency_keys
    // included, hold no form of either password and neither URL as given.
    let store = state_dir.join(DATABASE_FILE);
    let wal = state_dir.join(format!("{DATABASE_FILE}-wal"));
    assert!(store.is_file());
    assert!(wal.is_file());
    for suffix in ["", "-wal", "-shm"] {
        let path = state_dir.join(format!("{DATABASE_FILE}{suffix}"));
        if path.is_file() {
            secrets.assert_absent(&path.display().to_string(), fs::read(&path).unwrap());
        }
    }

    // Each row holds the password-free location and a reference to the
    // item of the backend that holds the password.
    let connection = rusqlite::Connection::open(&store).unwrap();
    let mut statement = connection
        .prepare("SELECT id, name, location, credential FROM sources ORDER BY created_at, name")
        .unwrap();
    let rows: Vec<(String, String, String, Option<String>)> = statement
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (id, name, location, credential) in &rows {
        assert!(sources.iter().any(|source| &source.id == id), "{name}");
        assert_eq!(location, &stored_location(&bare), "{name}");
        let credential: Value = serde_json::from_str(credential.as_deref().unwrap()).unwrap();
        assert_eq!(credential["type"], "stored", "{name}: {credential}");
        assert_eq!(credential["backend"], "file", "{name}: {credential}");
        let item_id = credential["item_id"].as_str().unwrap();
        assert!(item_id.starts_with("pw_"), "{name}: {item_id}");
        let stored = fs::read_to_string(state_dir.join("secrets").join(item_id)).unwrap();
        assert!(
            stored == READER_PASSWORD,
            "{name}: the backend item is not the password"
        );
    }
    for name in ["userinfo", "parameter"] {
        let key = format!("register-{name}");
        let response: String = connection
            .query_row(
                "SELECT response FROM idempotency_keys WHERE key = ?1",
                [&key],
                |row| row.get(0),
            )
            .unwrap();
        let response: RegisterSourceResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(response.source.location, stored_location(&bare), "{key}");
    }
    let refused_key: i64 = connection
        .query_row(
            "SELECT count(*) FROM idempotency_keys WHERE key = 'register-wrong'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(refused_key, 0);

    // The log at the most verbose level, stdout and every message the daemon
    // sent hold no password; the client's own registration requests are the
    // only messages that do.
    assert!(!stopped.stderr.is_empty());
    let records = records(&stopped.stderr);
    assert_eq!(logged(&records, "source registered").len(), 2);
    assert_eq!(logged(&records, "source registration refused").len(), 1);
    secrets.assert_absent("the daemon's stderr", &stopped.stderr);
    secrets.assert_absent("the daemon's stdout", &stopped.stdout);
    let carrying: Vec<String> = capture
        .messages()
        .iter()
        .filter(|message| secrets.find(message.text.as_bytes()).is_some())
        .map(|message| {
            assert_eq!(message.direction, Direction::ToDaemon);
            let registration = format!("POST {}\n", local::sources_path(&workspace_id));
            assert!(message.text.starts_with(&registration));
            let body = message.text.split_once("\n\n").unwrap().1;
            let body: Value = serde_json::from_str(body).unwrap();
            body["name"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(carrying, ["userinfo", "parameter", "wrong"]);
}

/// The marker test on the path where the password is supplied by reference,
/// with an inline registration beside it; see the module documentation.
fn marker_reaches_no_surface(test: &str, log_level: Option<&'static str>) {
    let Some(server) = server() else { return };
    let dir = scratch(test);
    let state_dir = dir.join("state");
    let secrets = Secrets::of(server);
    secrets.prove_on_planted_files(&dir);
    let password_file = dir.join("reader-password");
    owner_only_file(&password_file, &format!("{READER_PASSWORD}\n"));
    let configure = |command: &mut Command| {
        command
            .env(PASSWORD_VAR, READER_PASSWORD)
            .env(WRONG_PASSWORD_VAR, WRONG_PASSWORD)
            .env_remove(UNSET_VAR);
        if let Some(level) = log_level {
            command.args(["--log-level", level]);
        }
    };
    let capture = Capture::default();

    // The first run: register, refuse, list, show, discover and back up.
    let daemon = Daemon::start_with(&state_dir, configure);
    let first_readiness = daemon.readiness().to_owned();
    let first_token = daemon.token().to_owned();
    let mut session = Session::new(&daemon, &capture);
    let workspace_id = session.create_workspace("marker");
    let (mut follower, subscribed) = capture.subscribe(&daemon, &workspace_id, 1);
    assert_eq!(subscribed.latest_seq, 1);

    let location = without_password(server).build();
    let registrations = [
        (
            "ledger-env",
            location.clone(),
            json!({ "type": "env", "name": PASSWORD_VAR }),
        ),
        (
            "ledger-file",
            location.clone(),
            json!({ "type": "file", "path": password_file }),
        ),
        ("ledger-inline", server.reader().build(), Value::Null),
    ];
    let mut sources = Vec::new();
    for (name, url, credential) in &registrations {
        let mut body = json!({ "name": name, "kind": "postgres", "location": url });
        if !credential.is_null() {
            body["credential"] = credential.clone();
        }
        let source = session.registered(&workspace_id, &format!("register-{name}"), &body);
        assert_eq!(source.location, stored_location(&location), "{name}");
        let event = follower.event();
        assert_eq!(event.event_type, EventType::SourceRegistered);
        assert_eq!(event.subject_id, source.id);
        sources.push(source);
    }
    assert_eq!(
        sources
            .iter()
            .map(|source| source.credential.clone().unwrap())
            .collect::<Vec<_>>(),
        [
            CredentialRef::Env {
                name: PASSWORD_VAR.to_owned()
            },
            CredentialRef::File {
                path: password_file.to_str().unwrap().to_owned()
            },
            CredentialRef::Stored {
                backend: "file".to_owned()
            },
        ]
    );

    // Registrations with a wrong secret, a missing one and the marker for a
    // role that does not exist are refused and change nothing.
    let seq = session.last_seq(&workspace_id);
    let refusals = [
        (
            "wrong-env",
            json!({
                "name": "wrong-env",
                "kind": "postgres",
                "location": location,
                "credential": { "type": "env", "name": WRONG_PASSWORD_VAR },
            }),
            ErrorCode::SourceUnavailable,
        ),
        (
            "unset-env",
            json!({
                "name": "unset-env",
                "kind": "postgres",
                "location": location,
                "credential": { "type": "env", "name": UNSET_VAR },
            }),
            ErrorCode::SecretUnavailable,
        ),
        (
            "wrong-user",
            json!({
                "name": "wrong-user",
                "kind": "postgres",
                "location": Url {
                    user: Some("noetaxis_nobody".to_owned()),
                    ..server.reader()
                }
                .build(),
            }),
            ErrorCode::SourceUnavailable,
        ),
    ];
    for (name, body, code) in refusals {
        let refused = session
            .register(&workspace_id, &format!("register-{name}"), &body)
            .error(422);
        assert_eq!(refused.code, code, "{name}: {}", refused.message);
        assert!(
            !refused.message.contains("://") && !refused.message.contains("noetaxis_nobody@"),
            "{name}: {}",
            refused.message
        );
        assert_eq!(session.list(&workspace_id), sources, "{name}");
        assert_eq!(session.last_seq(&workspace_id), seq, "{name}");
    }
    assert_eq!(entries(&state_dir.join("secrets")).len(), 1);

    for source in &sources {
        let shown = session.show(&source.id);
        assert_eq!(shown.source, *source);
        assert_eq!(shown.graph, None);
    }
    for source in &sources {
        let discovered = session.discovered(&source.id, &format!("discover-{}", source.name));
        assert_eq!(discovered.revision, 1, "{}", source.name);
        assert!(discovered.tables > 0, "{discovered:?}");
        let event = follower.event();
        assert_eq!(event.event_type, EventType::SourceDiscovered);
        assert_eq!(event.subject_id, source.id);
        let graph = session.graph(&source.id);
        assert!(
            table_names(&graph).contains(&("ledger".to_owned(), "transfers".to_owned())),
            "{graph:?}"
        );
    }
    drop(follower);

    let backup = dir.join("backup.sqlite3");
    let backed_up = one_shot(&state_dir, &["backup", backup.to_str().unwrap()]);
    assert!(backed_up.status.success(), "the backup failed");
    assert!(backup.is_file());
    drop(session);
    let first = daemon.stop();

    // The second run discovers every source again without being given any
    // password, and replays every event.
    let daemon = Daemon::start_with(&state_dir, configure);
    let second_readiness = daemon.readiness().to_owned();
    let second_token = daemon.token().to_owned();
    let mut session = Session::new(&daemon, &capture);
    assert_eq!(session.list(&workspace_id), sources);
    for source in &sources {
        assert_eq!(session.graph(&source.id).revision, 1);
        let discovered = session.discovered(&source.id, &format!("rediscover-{}", source.name));
        assert_eq!(discovered.revision, 2, "{}", source.name);
    }
    let events = session.replay(&workspace_id);
    assert!(!events.is_empty());
    let count = |event_type| {
        events
            .iter()
            .filter(|event| event.event_type == event_type)
            .count()
    };
    assert_eq!(count(EventType::SourceRegistered), 3);
    assert_eq!(count(EventType::SourceDiscovered), 6);
    drop(session);
    let shown_workspace = one_shot(&state_dir, &["workspace", "show", &workspace_id]);
    assert!(shown_workspace.status.success());
    let second = daemon.stop();

    // The store, its -wal and -shm files, every graph file and every other
    // file of the state directory but the file backend's own items.
    let store = state_dir.join(DATABASE_FILE);
    let state_files = files_under(&state_dir, &state_dir.join("secrets"));
    assert!(state_files.contains(&store));
    assert!(state_files.contains(&state_dir.join(format!("{DATABASE_FILE}-wal"))));
    let graphs: Vec<&PathBuf> = state_files
        .iter()
        .filter(|path| path.starts_with(state_dir.join("graphs")))
        .collect();
    assert!(graphs.len() >= sources.len(), "{graphs:?}");
    for file in &state_files {
        secrets.assert_absent(&file.display().to_string(), fs::read(file).unwrap());
    }

    // Every event of the workspace with its payload.
    for event in &events {
        secrets.assert_absent(
            &format!("event {}", event.seq),
            serde_json::to_vec(event).unwrap(),
        );
    }

    // The whole stdout and stderr of both runs and of the one-shot commands,
    // the event lines of `workspace show` among them, and the backup file.
    for (surface, text) in [
        ("the first run's stdout", &first.stdout),
        ("the first run's stderr", &first.stderr),
        ("the second run's stdout", &second.stdout),
        ("the second run's stderr", &second.stderr),
    ] {
        secrets.assert_absent(surface, text);
        assert!(!text.contains(&first_token), "{surface}");
        assert!(!text.contains(&second_token), "{surface}");
    }
    for (surface, output) in [("backup", &backed_up), ("workspace show", &shown_workspace)] {
        secrets.assert_absent(&format!("the stdout of {surface}"), &output.stdout);
        secrets.assert_absent(&format!("the stderr of {surface}"), &output.stderr);
    }
    secrets.assert_absent("the backup file", fs::read(&backup).unwrap());
    assert_eq!(first.stdout, format!("{first_readiness}\n"));
    assert_eq!(second.stdout, format!("{second_readiness}\n"));

    // Every protocol message both ways; the client's own registration
    // requests with the marker in the URL are the only ones that hold it.
    let messages = capture.messages();
    assert!(
        messages
            .iter()
            .any(|message| message.direction == Direction::ToDaemon)
    );
    assert!(
        messages
            .iter()
            .any(|message| message.direction == Direction::FromDaemon)
    );
    let registration = format!("POST {}\n", local::sources_path(&workspace_id));
    let mut inline_requests = Vec::new();
    for message in &messages {
        let inline = message.direction == Direction::ToDaemon
            && message.text.starts_with(&registration)
            && ["\"ledger-inline\"", "\"wrong-user\""]
                .iter()
                .any(|name| message.text.contains(name));
        if inline {
            assert!(secrets.find(message.text.as_bytes()).is_some());
            inline_requests.push(message);
        } else {
            let surface = match message.direction {
                Direction::ToDaemon => "a message to the daemon",
                Direction::FromDaemon => "a message from the daemon",
            };
            secrets.assert_absent(surface, message.text.as_bytes());
        }
    }
    assert_eq!(inline_requests.len(), 2);

    // The log: empty at the default level, every line a record at the most
    // verbose one, with the registrations, the refusals, the discoveries and
    // the backend selection.
    match log_level {
        None => {
            assert_eq!(first.stderr, "");
            assert_eq!(second.stderr, "");
        }
        Some(_) => {
            assert!(!first.stderr.is_empty());
            assert!(!second.stderr.is_empty());
            let first_records = records(&first.stderr);
            let second_records = records(&second.stderr);
            assert_eq!(logged(&first_records, "secret backend selected").len(), 1);
            assert_eq!(logged(&first_records, "source registered").len(), 3);
            assert_eq!(
                logged(&first_records, "source registration refused").len(),
                3
            );
            assert_eq!(logged(&first_records, "source discovered").len(), 3);
            assert_eq!(logged(&second_records, "source discovered").len(), 3);
            for record in logged(&first_records, "source registration refused") {
                assert!(record.fields.contains_key("code"), "{record:?}");
            }
        }
    }
}

#[test]
fn the_marker_reaches_no_surface_at_the_default_log_level() {
    marker_reaches_no_surface("marker-default-level", None);
}

#[test]
fn the_marker_reaches_no_surface_at_the_most_verbose_log_level() {
    marker_reaches_no_surface("marker-trace-level", Some("trace"));
}

#[test]
fn discovery_of_the_ledger_beside_a_csv_source_is_recorded_once_per_key_and_survives_a_restart() {
    let Some(server) = server() else { return };
    let dir = scratch("discovery");
    let state_dir = dir.join("state");
    let configure = |command: &mut Command| {
        command.env(PASSWORD_VAR, READER_PASSWORD);
    };
    let capture = Capture::default();
    let daemon = Daemon::start_with(&state_dir, configure);
    let mut session = Session::new(&daemon, &capture);
    let workspace_id = session.create_workspace("discovery");
    let ledger = session.registered(
        &workspace_id,
        "register-ledger",
        &json!({
            "name": "ledger",
            "kind": "postgres",
            "location": without_password(server).build(),
            "credential": { "type": "env", "name": PASSWORD_VAR },
        }),
    );
    let activity = session.registered(
        &workspace_id,
        "register-activity",
        &json!({ "name": "activity", "kind": "csv", "location": csv_dir() }),
    );

    let first_reply = session.discover(&ledger.id, "discover-ledger");
    let first: DiscoverSourceResponse = first_reply.json();
    assert_eq!(first.source_id, ledger.id);
    assert_eq!(first.revision, 1);
    let seq = session.last_seq(&workspace_id);
    assert_eq!(first.seq, seq);
    // A retried key answers the first response and records no revision.
    let retried = session.discover(&ledger.id, "discover-ledger");
    assert_eq!(retried, first_reply);
    assert_eq!(session.last_seq(&workspace_id), seq);
    let activity_first = session.discovered(&activity.id, "discover-activity");
    assert_eq!(activity_first.revision, 1);

    let ledger_graph = session.graph(&ledger.id);
    assert_eq!(ledger_graph.revision, 1);
    assert_eq!(ledger_graph.tables.len() as u64, first.tables);
    assert_eq!(ledger_graph.relationships.len() as u64, first.relationships);
    let tables = table_names(&ledger_graph);
    for table in ["accounts", "transfers", "statements"] {
        assert!(
            tables.contains(&("ledger".to_owned(), table.to_owned())),
            "ledger.{table} is not in {tables:?}"
        );
    }
    let payer = ledger_graph
        .relationships
        .iter()
        .find(|relationship| relationship.key == "transfers.payer->accounts.id")
        .unwrap_or_else(|| panic!("no transfers.payer->accounts.id in {ledger_graph:?}"));
    assert_eq!(payer.kind, "declared");
    assert_eq!(payer.status, "declared");
    assert_eq!(
        (
            payer.from.schema.as_str(),
            payer.from.table.as_str(),
            payer.from.column.as_str()
        ),
        ("ledger", "transfers", "payer")
    );
    assert_eq!(
        (
            payer.to.schema.as_str(),
            payer.to.table.as_str(),
            payer.to.column.as_str()
        ),
        ("ledger", "accounts", "id")
    );
    let statements = ledger_graph
        .relationships
        .iter()
        .find(|relationship| relationship.key == "statements.account_id->accounts.id")
        .unwrap_or_else(|| panic!("no statements.account_id->accounts.id in {ledger_graph:?}"));
    assert_eq!(statements.kind, "inferred");

    let activity_graph = session.graph(&activity.id);
    assert_eq!(activity_graph.revision, 1);
    let keys = relationship_keys(&activity_graph);
    for key in ["payments.user_id->users.id", "events.user_id->users.id"] {
        assert!(keys.contains(key), "{key} is not in {keys:?}");
    }
    assert!(
        table_names(&activity_graph)
            .iter()
            .all(|(_, name)| ["users", "payments", "events"].contains(&name.as_str())),
        "{activity_graph:?}"
    );
    drop(session);
    daemon.stop();

    // The graph file of the ledger is a normal graph file, whose declared
    // relationship carries the constraint's name.
    let graph_file = state_dir
        .join("graphs")
        .join(format!("{}.sqlite3", ledger.id));
    let view = GraphStore::open_existing(&graph_file)
        .unwrap()
        .view()
        .unwrap();
    let node = view
        .nodes
        .iter()
        .find(|node| {
            node.kind == NodeKind::Relationship
                && node.properties["key"] == "transfers.payer->accounts.id"
        })
        .unwrap();
    assert_eq!(
        node.properties["provenance"],
        json!({ "source": "constraint", "constraint": "transfers_payer_fkey" })
    );

    // After a restart both graphs read back unchanged, the retried key still
    // answers its first response, and the ledger is discovered again with
    // the password its reference names, as the next revision.
    let daemon = Daemon::start_with(&state_dir, configure);
    let mut session = Session::new(&daemon, &capture);
    assert_eq!(session.graph(&ledger.id), ledger_graph);
    assert_eq!(session.graph(&activity.id), activity_graph);
    assert_eq!(session.discover(&ledger.id, "discover-ledger"), first_reply);
    assert_eq!(session.graph(&ledger.id).revision, 1);
    let again = session.discovered(&ledger.id, "discover-ledger-after-restart");
    assert_eq!(again.revision, 2);
    let ledger_again = session.graph(&ledger.id);
    assert_eq!(ledger_again.revision, 2);
    assert_eq!(
        relationship_keys(&ledger_again),
        relationship_keys(&ledger_graph)
    );
    assert_eq!(table_names(&ledger_again), table_names(&ledger_graph));
}
