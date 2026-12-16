//! The `sslmode` values of the PostgreSQL connector against the TLS-enabled
//! fixture server, whose certificate names only `localhost` and is signed by the
//! test certificate authority.
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use noetaxis_core::arrow::array::{Array, BooleanArray};
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::{Connection, Connector, Error, QueryOptions, RecordBatch};

use postgres_support::{READER_PASSWORD, Url, server};

/// Whether the session of the connection `url` opens is encrypted, as the
/// server reports it.
fn encrypted(url: &Url) -> bool {
    let mut connection = PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap();
    let batches: Vec<RecordBatch> = connection
        .execute(
            "SELECT ssl FROM pg_catalog.pg_stat_ssl WHERE pid = pg_backend_pid()",
            &QueryOptions::default(),
        )
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(batches.len(), 1);
    let column = batches[0]
        .column(0)
        .as_any()
        .downcast_ref::<BooleanArray>()
        .unwrap();
    assert_eq!(column.len(), 1);
    column.value(0)
}

/// The connection error of `url`, checked to hold no password.
fn connection_error(url: &Url) -> (String, String) {
    let connector = PostgresConnector::from_url("fixture", &url.build()).unwrap();
    match connector.connect() {
        Err(error @ Error::Connection { .. }) => {
            let text = format!("{error} {error:?}");
            assert!(!text.contains(READER_PASSWORD), "{text}");
            assert!(!text.contains("pw:42"), "{text}");
            let Error::Connection {
                target, message, ..
            } = error
            else {
                unreachable!()
            };
            (target, message)
        }
        Err(other) => panic!("not a connection error: {other:?}"),
        Ok(connection) => panic!("connected: {connection:?}"),
    }
}

#[test]
fn disable_connects_without_encryption() {
    let Some(server) = server() else { return };
    let url = Url {
        sslmode: Some("disable".into()),
        sslrootcert: None,
        ..server.reader()
    };
    assert!(!encrypted(&url));
}

#[test]
fn require_connects_encrypted_without_verifying_the_certificate() {
    let Some(server) = server() else { return };
    let url = Url {
        sslmode: Some("require".into()),
        sslrootcert: None,
        ..server.reader()
    };
    assert!(encrypted(&url));

    // The certificate names only localhost, and require does not check it.
    let by_address = Url {
        host: "127.0.0.1".into(),
        ..url
    };
    assert!(encrypted(&by_address));
}

#[test]
fn verify_full_connects_encrypted_with_the_test_authority() {
    let Some(server) = server() else { return };
    assert!(encrypted(&server.reader()));
    assert!(encrypted(&server.admin()));

    // verify-full is the default.
    let default_mode = Url {
        sslmode: None,
        ..server.reader()
    };
    assert!(encrypted(&default_mode));
}

#[test]
fn verify_full_refuses_a_host_name_the_certificate_does_not_name() {
    let Some(server) = server() else { return };
    let url = Url {
        host: "127.0.0.1".into(),
        ..server.reader()
    };
    let (target, message) = connection_error(&url);
    assert_eq!(
        target,
        format!("127.0.0.1:{}/{}", server.port, server.dbname)
    );
    assert!(message.contains("TLS handshake"), "{message}");
    assert!(message.contains("not valid for name"), "{message}");
}

#[test]
fn verify_full_refuses_a_certificate_from_an_untrusted_authority() {
    let Some(server) = server() else { return };
    // Without sslrootcert, only the webpki-roots authorities are trusted.
    let url = Url {
        sslrootcert: None,
        ..server.reader()
    };
    let (target, message) = connection_error(&url);
    assert_eq!(
        target,
        format!("{}:{}/{}", server.host, server.port, server.dbname)
    );
    assert!(message.contains("TLS handshake"), "{message}");
    assert!(message.contains("UnknownIssuer"), "{message}");
}
