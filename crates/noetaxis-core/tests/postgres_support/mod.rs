//! Shared setup of the PostgreSQL integration tests: the server they run
//! against, the fixture it holds, and URLs to reach it.
//!
//! `NOETAXIS_TEST_POSTGRES_URL` is a superuser URL of the fixture server, such
//! as the one `bash scripts/postgres-fixture.sh env` prints, and
//! `NOETAXIS_TEST_POSTGRES_CA` the path of the PEM certificate of the test
//! certificate authority that signed the server's certificate.
//!
//! - With the URL unset, a test fails when the `CI` variable is set (to anything
//!   but an empty value), naming the variable, and otherwise returns without
//!   testing anything, after printing a notice naming the variable on stderr
//!   once per test binary.
//! - With the URL set, a missing CA variable always fails the test.
//!
//! Before the first test of a process uses the server, `fixtures/postgres.sql`
//! is loaded with a raw driver client; the fixtures README describes how.
//!
//! Every test binary that includes this module uses all of it: [`server`],
//! [`Server::admin`], [`Server::reader`] and [`Url::build`].
//! A URL is varied with struct update syntax, such as
//! `Url { sslmode: Some("disable".into()), sslrootcert: None, ..server.reader() }`.

use std::io::Write;
use std::str::FromStr;
use std::sync::{Once, OnceLock};

use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::{Config, NoTls};

/// The variable holding the superuser URL of the fixture server.
pub const URL_VARIABLE: &str = "NOETAXIS_TEST_POSTGRES_URL";

/// The variable holding the path of the test certificate authority.
pub const CA_VARIABLE: &str = "NOETAXIS_TEST_POSTGRES_CA";

/// The committed fixture.
const FIXTURE: &str = include_str!("../fixtures/postgres.sql");

/// The advisory lock key under which the fixture is loaded.
const FIXTURE_LOCK: i64 = 0x6e6f_6574_6178_6973;

/// The role with only read privileges that the fixture creates.
pub const READER: &str = "noetaxis_reader";

/// Its password, which holds an at sign, a slash, a colon, a percent sign and a
/// space.
pub const READER_PASSWORD: &str = "reader@noetaxis/pw:42% safe";

/// The fixture server.
#[derive(Debug, Clone)]
pub struct Server {
    /// The superuser name.
    pub user: String,
    /// The superuser password.
    pub password: String,
    /// The host name, which the server certificate names.
    pub host: String,
    /// The port.
    pub port: u16,
    /// The fixture database.
    pub dbname: String,
    /// The path of the test certificate authority.
    pub ca: String,
}

/// The fixture server, with the fixture loaded, or `None` when the URL variable
/// is unset outside CI.
///
/// Panics, failing the test, when the URL variable is unset in CI, when the CA
/// variable is unset, or when the fixture cannot be loaded.
pub fn server() -> Option<&'static Server> {
    let Some(url) = std::env::var(URL_VARIABLE)
        .ok()
        .filter(|url| !url.is_empty())
    else {
        if std::env::var_os("CI").is_some_and(|value| !value.is_empty()) {
            panic!(
                "{URL_VARIABLE} is not set, and CI is set, so the PostgreSQL tests cannot be \
                 skipped; start the fixture server with `bash scripts/postgres-fixture.sh start` \
                 and export the variables `bash scripts/postgres-fixture.sh env` prints"
            );
        }
        // Written to the stderr handle rather than with eprintln!, which the test
        // harness captures, so the notice shows in a normal `cargo test` run.
        static NOTICE: Once = Once::new();
        NOTICE.call_once(|| {
            let notice = format!(
                "notice: {URL_VARIABLE} is not set, so the PostgreSQL tests of this binary are \
                 skipped; run them with `bash scripts/postgres-fixture.sh run cargo test -p \
                 noetaxis-core --no-default-features --features postgres`\n"
            );
            std::io::stderr().write_all(notice.as_bytes()).unwrap();
        });
        return None;
    };
    static SERVER: OnceLock<Server> = OnceLock::new();
    Some(SERVER.get_or_init(|| {
        let ca = std::env::var(CA_VARIABLE)
            .ok()
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "{URL_VARIABLE} is set but {CA_VARIABLE} is not; set it to the test \
                     certificate authority, as `bash scripts/postgres-fixture.sh env` prints"
                )
            });
        assert!(
            std::path::Path::new(&ca).is_file(),
            "{CA_VARIABLE} does not name a file: {ca}"
        );
        let config = Config::from_str(&url)
            .unwrap_or_else(|error| panic!("{URL_VARIABLE} is not a PostgreSQL URL: {error}"));
        let host = match config.get_hosts() {
            [Host::Tcp(host)] => host.clone(),
            hosts => panic!("{URL_VARIABLE} must name one TCP host, not {hosts:?}"),
        };
        let server = Server {
            user: config.get_user().unwrap_or("postgres").to_string(),
            password: config
                .get_password()
                .map(|password| String::from_utf8(password.to_vec()).unwrap())
                .unwrap_or_default(),
            host,
            port: config.get_ports().first().copied().unwrap_or(5432),
            dbname: config.get_dbname().unwrap_or("postgres").to_string(),
            ca,
        };
        load_fixture(&server);
        server
    }))
}

impl Server {
    /// The superuser URL, with `sslmode=verify-full` against the test certificate
    /// authority.
    pub fn admin(&self) -> Url {
        Url {
            user: Some(self.user.clone()),
            password: Some(self.password.clone()),
            host: self.host.clone(),
            port: self.port,
            dbname: self.dbname.clone(),
            sslmode: Some("verify-full".into()),
            sslrootcert: Some(self.ca.clone()),
        }
    }

    /// The URL of the read-only role, with `sslmode=verify-full` against the test
    /// certificate authority.
    pub fn reader(&self) -> Url {
        Url {
            user: Some(READER.into()),
            password: Some(READER_PASSWORD.into()),
            ..self.admin()
        }
    }
}

/// A URL of the fixture server, built from its parts.
#[derive(Debug, Clone)]
pub struct Url {
    pub user: Option<String>,
    pub password: Option<String>,
    pub host: String,
    pub port: u16,
    pub dbname: String,
    pub sslmode: Option<String>,
    pub sslrootcert: Option<String>,
}

impl Url {
    /// The URL text, with every part percent-encoded.
    pub fn build(&self) -> String {
        let mut url = String::from("postgres://");
        if let Some(user) = &self.user {
            url.push_str(&encode(user));
            if let Some(password) = &self.password {
                url.push(':');
                url.push_str(&encode(password));
            }
            url.push('@');
        }
        url.push_str(&format!(
            "{}:{}/{}",
            self.host,
            self.port,
            encode(&self.dbname)
        ));
        let parameters: Vec<String> = [
            ("sslmode", &self.sslmode),
            ("sslrootcert", &self.sslrootcert),
        ]
        .into_iter()
        .filter_map(|(key, value)| {
            value
                .as_ref()
                .map(|value| format!("{key}={}", encode(value)))
        })
        .collect();
        if !parameters.is_empty() {
            url.push('?');
            url.push_str(&parameters.join("&"));
        }
        url
    }
}

/// Percent-encodes everything but unreserved characters.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// A content marker of the fixture: the FNV-1a hash of its text.
fn fixture_marker() -> String {
    let hash = FIXTURE
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("noetaxis fixture fnv1a64 {hash:016x}")
}

/// Loads the fixture unless the server already holds this version of it.
///
/// The marker is the comment of the schema `shop`, which the fixture drops and
/// recreates, so it is stored in the same transaction as the data.
fn load_fixture(server: &Server) {
    let mut config = Config::new();
    config
        .host(&server.host)
        .port(server.port)
        .user(&server.user)
        .password(&server.password)
        .dbname(&server.dbname)
        .ssl_mode(SslMode::Disable);
    let marker = fixture_marker();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = config
            .connect(NoTls)
            .await
            .unwrap_or_else(|error| panic!("cannot connect to load the fixture: {error}"));
        let connection = tokio::spawn(connection);
        client
            .execute("SELECT pg_advisory_lock($1)", &[&FIXTURE_LOCK])
            .await
            .unwrap();
        let current: Option<String> = client
            .query_opt(
                "SELECT obj_description(oid, 'pg_namespace') FROM pg_namespace \
                 WHERE nspname = 'shop'",
                &[],
            )
            .await
            .unwrap()
            .and_then(|row| row.get(0));
        if current.as_deref() != Some(marker.as_str()) {
            client
                .batch_execute(&format!(
                    "BEGIN;\n{FIXTURE}\nCOMMENT ON SCHEMA shop IS '{marker}';\nCOMMIT;"
                ))
                .await
                .unwrap_or_else(|error| panic!("cannot load fixtures/postgres.sql: {error:?}"));
        }
        client
            .execute("SELECT pg_advisory_unlock($1)", &[&FIXTURE_LOCK])
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap().unwrap();
    });
}
