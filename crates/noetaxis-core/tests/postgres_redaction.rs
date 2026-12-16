//! The password of the read-only role never appears in an error, a `Debug`
//! output, a log record, or the observations, relationships and provenance of
//! profiling and relationship discovery, whether it comes from the URL, from an
//! injected environment lookup, or from the process's `PGPASSWORD`.
//!
//! The password, `reader@noetaxis/pw:42% safe`, is distinctive and holds URL
//! characters that must be percent-encoded, so both its plain and its encoded
//! form are looked for.
//! Every record the `log` facade receives in this test binary is captured, and
//! the logger is installed only after the fixture is loaded, because the
//! fixture's SQL sets that password.
//! The process-environment case runs in a child process of this test binary,
//! so `PGPASSWORD` is set without changing this process's environment.
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::error::Error as _;
use std::process::Command;
use std::sync::{Mutex, Once};
use std::time::SystemTime;

use noetaxis_core::arrow::array::{Array, StringArray};
use noetaxis_core::intelligence::{
    ObservationKind, ProfileOptions, Provenance, RelationshipKind, discover_relationships, profile,
    profile_table,
};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{Connection, Connector, Error, QueryOptions, Result, TableMetadata};

use postgres_support::{READER, READER_PASSWORD, Server, Url, server};

/// The password as it appears in a URL.
const ENCODED_PASSWORD: &str = "reader%40noetaxis%2Fpw%3A42%25%20safe";

/// Texts that must never appear: the password, its encoded form, and
/// distinctive pieces of it.
const LEAKS: [&str; 4] = [READER_PASSWORD, ENCODED_PASSWORD, "pw:42", "noetaxis/pw"];

/// Set in the child process that runs [`pgpassword_child`].
const CHILD_VARIABLE: &str = "NOETAXIS_TEST_PGPASSWORD_CHILD";

/// The line the child prints once it checked every case.
const CHILD_DONE: &str = "pgpassword child: every case checked";

/// A `log` facade logger that keeps every record of this test binary.
struct Capture {
    records: Mutex<Vec<String>>,
}

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        self.records.lock().unwrap().push(format!(
            "{} {}: {}",
            record.level(),
            record.target(),
            record.args()
        ));
    }

    fn flush(&self) {}
}

static LOGGER: Capture = Capture {
    records: Mutex::new(Vec::new()),
};

/// Installs [`LOGGER`] at the most verbose level, once per process.
fn capture_logs() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&LOGGER).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
}

fn assert_clean(what: &str, text: &str) {
    for leak in LEAKS {
        assert!(!text.contains(leak), "{what} holds the password: {text}");
    }
}

/// Checks the error's text, its `Debug` output and every source in its chain.
fn assert_error_clean(error: &Error) {
    assert_clean("to_string", &error.to_string());
    assert_clean("Debug", &format!("{error:?}"));
    assert_clean("pretty Debug", &format!("{error:#?}"));
    let mut source = error.source();
    while let Some(cause) = source {
        assert_clean("a source", &cause.to_string());
        assert_clean("a source's Debug", &format!("{cause:?}"));
        source = cause.source();
    }
}

fn assert_logs_clean() {
    let records = LOGGER.records.lock().unwrap();
    assert!(!records.is_empty(), "no log record was captured");
    for record in records.iter() {
        assert_clean("a log record", record);
    }
}

/// Profiles the fixture as the reader and discovers its relationships, checks
/// that the unreadable `ledger.payroll` is a permission observation and that
/// no observation, relationship or provenance holds the password, then fails a
/// profile of a missing table and checks its error.
fn profile_and_discover(connection: &mut PostgresConnection) {
    let report = profile(
        &mut *connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
    assert!(
        report.observations.iter().any(|observation| {
            observation.kind == ObservationKind::PermissionDenied
                && observation.table.name() == "payroll"
                && observation.reason.contains("permission denied")
        }),
        "{:?}",
        report.observations
    );
    for observation in &report.observations {
        assert_clean("an observation's reason", &observation.reason);
        assert_clean(
            "an observation's Debug",
            &format!("{observation:?} {observation:#?}"),
        );
    }
    assert_clean("the profile report's Debug", &format!("{report:?}"));

    let metadata = connection.discover().unwrap();
    let discovery = discover_relationships(
        &mut *connection,
        metadata.tables(),
        &report.profiles,
        &QueryOptions::default(),
        SystemTime::now(),
    )
    .unwrap();
    let payer = discovery
        .relationships
        .iter()
        .find(|relationship| relationship.key() == "transfers.payer->accounts.id")
        .unwrap();
    assert_eq!(payer.kind, RelationshipKind::Declared);
    assert_eq!(
        payer.provenance,
        Provenance::Constraint {
            name: Some("transfers_payer_fkey".into())
        }
    );
    for relationship in &discovery.relationships {
        assert_clean("a relationship's key", &relationship.key());
        assert_clean(
            "a provenance",
            &format!(
                "{} {:?}",
                relationship.provenance.as_str(),
                relationship.provenance
            ),
        );
        assert_clean(
            "a relationship's Debug",
            &format!("{relationship:?} {relationship:#?}"),
        );
    }
    for observation in &discovery.observations {
        assert_clean("a discovery observation's reason", &observation.reason);
    }
    assert_clean("the discovery's Debug", &format!("{discovery:?}"));

    // A failing profile: the table does not exist, so the bounded count fails
    // and the run ends with the server's error.
    let accounts = metadata
        .tables()
        .find(|table| table.id.name() == "accounts")
        .unwrap();
    let missing = TableMetadata {
        id: accounts.id.schema().table("no_such_table"),
        ..accounts.clone()
    };
    let error = profile_table(
        &mut *connection,
        &missing,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(error, Error::Query { ref message, .. } if message.contains("no_such_table")),
        "{error:?}"
    );
    assert_error_clean(&error);
}

/// A local port nothing listens on.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Triggers a successful connection, a query error, a wrong-password and an
/// unreachable-host connection error with connectors that `build` makes from
/// URLs, which hold the reader password only when `password_in_url` is set,
/// and checks that the password appears nowhere.
fn exercise(
    server: &Server,
    password_in_url: bool,
    build: impl Fn(&str) -> Result<PostgresConnector>,
) {
    capture_logs();
    let password = password_in_url.then(|| READER_PASSWORD.to_string());
    let reader = Url {
        password: password.clone(),
        ..server.reader()
    };

    // A successful connection proves the password was used.
    let connector = build(&reader.build()).unwrap();
    let config = connector.config();
    assert!(config.credential().is_some());
    assert_clean("the location", config.location());
    assert_clean(
        "the configuration's Debug",
        &format!("{config:?} {config:#?}"),
    );
    assert_clean(
        "the serialized configuration",
        &serde_json::to_string(config).unwrap(),
    );
    assert_clean(
        "the connector's Debug",
        &format!("{connector:?} {connector:#?}"),
    );
    let mut connection = connector.connect().unwrap();
    assert_clean(
        "the connection's Debug",
        &format!("{connection:?} {connection:#?}"),
    );
    let user: Vec<Option<String>> = connection
        .execute("SELECT current_user", &QueryOptions::default())
        .unwrap()
        .flat_map(|batch| {
            let batch = batch.unwrap();
            let column = batch
                .column(0)
                .as_any()
                .downcast_ref::<StringArray>()
                .unwrap();
            column
                .iter()
                .map(|value| value.map(str::to_string))
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(user, [Some(READER.to_string())]);

    // A query error.
    let error = connection
        .execute(
            "SELECT * FROM shop.customers WHERE",
            &QueryOptions::default(),
        )
        .err()
        .unwrap();
    assert!(
        matches!(error, Error::Query { ref message, .. } if message.contains("syntax error")),
        "{error:?}"
    );
    assert_error_clean(&error);

    // Profiling and discovery, with a permission observation, and a failing
    // profile.
    profile_and_discover(&mut connection);

    // A wrong password: the reader's password for the superuser.
    let wrong = Url {
        password,
        ..server.admin()
    };
    let error = build(&wrong.build()).unwrap().connect().err().unwrap();
    assert!(
        matches!(error, Error::Connection { ref message, .. }
            if message.contains("password authentication failed")),
        "{error:?}"
    );
    assert_error_clean(&error);

    // An unreachable host.
    let unreachable = Url {
        host: "127.0.0.1".into(),
        port: closed_port(),
        ..reader
    };
    let connector = build(&unreachable.build()).unwrap();
    assert_clean("the connector's Debug", &format!("{connector:?}"));
    let error = connector.connect().err().unwrap();
    assert!(matches!(error, Error::Connection { .. }), "{error:?}");
    assert_error_clean(&error);

    assert_logs_clean();
}

#[test]
fn a_password_in_the_url_never_appears() {
    let Some(server) = server() else { return };
    exercise(server, true, |url| {
        PostgresConnector::from_url_with_env("fixture", url, |_| Some("not-this-one".into()))
    });
}

#[test]
fn a_password_from_an_injected_pgpassword_lookup_never_appears() {
    let Some(server) = server() else { return };
    exercise(server, false, |url| {
        PostgresConnector::from_url_with_env("fixture", url, |name| {
            (name == "PGPASSWORD").then(|| READER_PASSWORD.to_string())
        })
    });
}

#[test]
fn a_password_from_the_process_pgpassword_is_used_and_never_appears() {
    let Some(_) = server() else { return };
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "pgpassword_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("PGPASSWORD", READER_PASSWORD)
        .env(CHILD_VARIABLE, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains(CHILD_DONE), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    assert_clean("the child's output", &format!("{stdout}\n{stderr}"));
}

/// The child of
/// [`a_password_from_the_process_pgpassword_is_used_and_never_appears`]: it
/// checks every case with `PGPASSWORD` set in its environment, and returns at
/// once in any other process.
#[test]
fn pgpassword_child() {
    let Some(server) = server() else { return };
    if std::env::var_os(CHILD_VARIABLE).is_none() {
        return;
    }
    assert_eq!(
        std::env::var("PGPASSWORD").ok().as_deref(),
        Some(READER_PASSWORD)
    );
    exercise(server, false, |url| {
        PostgresConnector::from_url("fixture", url)
    });
    println!("{CHILD_DONE}");
}
