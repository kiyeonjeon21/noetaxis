//! Source detection: what kind of source each command-line argument names.
//!
//! [`detect`] turns one argument into a [`SourceConfig`], applying these rules
//! from top to bottom; the first one that matches wins.
//!
//! 1. An argument starting with `postgres://` or `postgresql://`, compared ASCII
//!    case-insensitively, is a [`SourceKind::Postgres`] source.
//!    Nothing is opened or resolved.
//!    Its name and location keep only the scheme, the host and the path: the
//!    text after the last `@` of the URL, up to the first `?` or `#` after that
//!    `@`, so the userinfo, the whole query string and the fragment are dropped.
//!    `postgres://user:secret@host:5432/db?password=secret` becomes
//!    `postgres://host:5432/db`.
//!    Taking the last `@` of the whole URL means a password holding an unescaped
//!    `/` or `@` is still removed.
//!    When a `?` or `#` comes before that last `@`, the `@` may belong to the
//!    userinfo or to the query string or fragment, and either way the text
//!    after it may hold a password, so only the scheme is kept:
//!    `postgres://host/db?user=a@b&password=secret` becomes `postgres://`.
//!    A password is a URL's userinfo or a query parameter, so neither the
//!    configuration nor any output holds one.
//! 2. Any other argument is the path of a local file, which is opened and whose
//!    first bytes decide its kind by content, whatever its extension:
//!    - the SQLite header `SQLite format 3` followed by a zero byte at offset 0
//!      is a [`SourceKind::Sqlite`] database;
//!    - DuckDB's magic bytes `DUCK` at offset 8 are a [`SourceKind::DuckDb`]
//!      database file.
//! 3. Otherwise the extension, compared ASCII case-insensitively, decides:
//!    `csv`, `parquet` and `json` are a [`SourceKind::File`].
//! 4. Otherwise an empty file is a [`SourceKind::Sqlite`] database, because SQLite
//!    treats a zero-byte file as an empty database; its schema has no table.
//! 5. Anything else is [`Error::Connection`] naming the path as given, and so is
//!    a path that is missing, is not a regular file or cannot be read.
//!
//! Detection only reads; it never creates or changes a file.
//! The name and the location of a local source are the path exactly as given.
//!
//! [`protocol_kind`] applies the same rules to name the kind of a source
//! registered with `noetaxis daemon source register`, in the words of the
//! session protocol: `postgres`, `sqlite`, `duckdb`, or the extension `csv`,
//! `parquet` or `json` of a data file.
//! A missing path with one of those extensions is a data file of that kind,
//! for the daemon to refuse, and a directory has no kind it can detect.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use noetaxis_core::{Error, Result, SourceConfig, SourceKind};

/// The URL schemes of a PostgreSQL source, matched ASCII case-insensitively.
const POSTGRES_SCHEMES: [&str; 2] = ["postgres://", "postgresql://"];

/// The first 16 bytes of every SQLite database file.
const SQLITE_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// DuckDB's magic bytes and their offset in a DuckDB database file.
const DUCKDB_MAGIC: &[u8; 4] = b"DUCK";
const DUCKDB_MAGIC_OFFSET: usize = 8;

/// How many leading bytes detection reads.
const HEADER_LENGTH: usize = 16;

/// The extensions of the local data files, compared ASCII case-insensitively.
const DATA_EXTENSIONS: [&str; 3] = ["csv", "parquet", "json"];

/// The configuration of the source `arg` names, following the rules of the
/// [module documentation](self).
pub fn detect(arg: &str) -> Result<SourceConfig> {
    if let Some((prefix, rest)) = postgres_url(arg) {
        let url = format!("{prefix}{}", host_and_path(rest));
        return SourceConfig::new(url.clone(), SourceKind::Postgres, url);
    }

    let header = header(arg)?;
    let kind = if let Some(kind) = database_kind(&header) {
        kind
    } else if data_extension(arg).is_some() {
        SourceKind::File
    } else if header.is_empty() {
        SourceKind::Sqlite
    } else {
        return Err(unknown_kind(arg));
    };
    SourceConfig::new(arg, kind, arg)
}

/// The protocol kind of the source `arg` names, following the rules of the
/// [module documentation](self).
pub fn protocol_kind(arg: &str) -> Result<&'static str> {
    if postgres_url(arg).is_some() {
        return Ok("postgres");
    }
    if Path::new(arg).is_dir() {
        return Err(connection_error(arg, "a directory".to_string(), None));
    }
    let header = match header(arg) {
        Ok(header) => header,
        Err(error) => {
            return match data_extension(arg) {
                Some(extension) if !Path::new(arg).exists() => Ok(extension),
                _ => Err(error),
            };
        }
    };
    Ok(match database_kind(&header) {
        Some(SourceKind::DuckDb) => "duckdb",
        Some(_) => "sqlite",
        None => match data_extension(arg) {
            Some(extension) => extension,
            None if header.is_empty() => "sqlite",
            None => return Err(unknown_kind(arg)),
        },
    })
}

/// Whether `arg` starts with a PostgreSQL URL scheme, following rule 1 of the
/// [module documentation](self).
pub fn is_postgres_url(arg: &str) -> bool {
    postgres_url(arg).is_some()
}

/// The scheme of the PostgreSQL URL `arg`, as written, and the rest of it,
/// or `None` when `arg` is not one.
fn postgres_url(arg: &str) -> Option<(&str, &str)> {
    POSTGRES_SCHEMES.iter().find_map(|scheme| {
        let (prefix, rest) = (arg.get(..scheme.len())?, arg.get(scheme.len()..)?);
        prefix
            .eq_ignore_ascii_case(scheme)
            .then_some((prefix, rest))
    })
}

/// The database kind the leading bytes `header` show, if any.
fn database_kind(header: &[u8]) -> Option<SourceKind> {
    if header.starts_with(SQLITE_HEADER) {
        Some(SourceKind::Sqlite)
    } else if header.get(DUCKDB_MAGIC_OFFSET..DUCKDB_MAGIC_OFFSET + DUCKDB_MAGIC.len())
        == Some(DUCKDB_MAGIC.as_slice())
    {
        Some(SourceKind::DuckDb)
    } else {
        None
    }
}

/// The error of a file that is none of the kinds detection knows.
fn unknown_kind(arg: &str) -> Error {
    connection_error(
        arg,
        "not a SQLite or DuckDB database, and not a .csv, .parquet or .json file".to_string(),
        None,
    )
}

/// The host and path of the part of a URL after its scheme: the text after its
/// last `@` up to the first `?` or `#`, or nothing when a `?` or `#` comes
/// before that `@`, following the rules of the [module documentation](self).
fn host_and_path(rest: &str) -> &str {
    let (before, after) = rest.rsplit_once('@').unwrap_or(("", rest));
    if before.contains(['?', '#']) {
        return "";
    }
    after.split_once(['?', '#']).map_or(after, |(head, _)| head)
}

/// The one of [`DATA_EXTENSIONS`] that is the extension of `path`, if any.
fn data_extension(path: &str) -> Option<&'static str> {
    let extension = Path::new(path).extension()?.to_string_lossy();
    DATA_EXTENSIONS
        .into_iter()
        .find(|known| extension.eq_ignore_ascii_case(known))
}

/// Up to the first [`HEADER_LENGTH`] bytes of the regular file at `path`.
fn header(path: &str) -> Result<Vec<u8>> {
    let io_fail = |error: io::Error| {
        let message = if error.kind() == io::ErrorKind::NotFound {
            "no such file".to_string()
        } else {
            error.to_string()
        };
        connection_error(path, message, Some(error))
    };
    let file = File::open(path).map_err(io_fail)?;
    if !file.metadata().map_err(io_fail)?.is_file() {
        return Err(connection_error(
            path,
            "not a regular file".to_string(),
            None,
        ));
    }
    let mut header = Vec::with_capacity(HEADER_LENGTH);
    file.take(HEADER_LENGTH as u64)
        .read_to_end(&mut header)
        .map_err(io_fail)?;
    Ok(header)
}

fn connection_error(path: &str, message: String, source: Option<io::Error>) -> Error {
    Error::Connection {
        target: path.to_string(),
        message,
        source: source.map(|error| Box::new(error) as noetaxis_core::error::BoxError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const FIXTURES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../noetaxis-core/tests/fixtures"
    );
    const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/data");

    fn fixture(name: &str) -> String {
        format!("{FIXTURES}/{name}")
    }

    /// A fresh scratch directory under target/tmp.
    fn scratch(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp/noetaxis-cli-source")
            .join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn kind(arg: &str) -> SourceKind {
        detect(arg).unwrap().kind()
    }

    fn connection_message(arg: &str) -> String {
        match detect(arg) {
            Err(Error::Connection {
                target, message, ..
            }) => {
                assert_eq!(target, arg);
                message
            }
            other => panic!("expected a connection error, got {other:?}"),
        }
    }

    #[test]
    fn duckdb_magic_matches_the_committed_fixture() {
        let bytes = fs::read(fixture("warehouse.duckdb")).unwrap();
        assert_eq!(
            &bytes[DUCKDB_MAGIC_OFFSET..DUCKDB_MAGIC_OFFSET + DUCKDB_MAGIC.len()],
            DUCKDB_MAGIC
        );
        assert_eq!(
            &fs::read(fixture("sample.db")).unwrap()[..SQLITE_HEADER.len()],
            SQLITE_HEADER
        );
    }

    #[test]
    fn databases_are_detected_by_content() {
        let sample = fixture("sample.db");
        let warehouse = fixture("warehouse.duckdb");
        assert_eq!(kind(&sample), SourceKind::Sqlite);
        assert_eq!(kind(&warehouse), SourceKind::DuckDb);

        let dir = scratch("misleading");
        for (from, name, expected) in [
            (&sample, "sample.csv", SourceKind::Sqlite),
            (&sample, "sample.duckdb", SourceKind::Sqlite),
            (&warehouse, "renamed.db", SourceKind::DuckDb),
            (&warehouse, "renamed.json", SourceKind::DuckDb),
        ] {
            let copy = dir.join(name);
            fs::copy(from, &copy).unwrap();
            assert_eq!(kind(copy.to_str().unwrap()), expected, "{name}");
        }
    }

    #[test]
    fn data_files_are_detected_by_extension_ignoring_case() {
        assert_eq!(kind(&format!("{DATA}/users.csv")), SourceKind::File);
        assert_eq!(kind(&fixture("orders.parquet")), SourceKind::File);
        assert_eq!(kind(&fixture("products.json")), SourceKind::File);

        let dir = scratch("extensions");
        for name in ["UPPER.CSV", "Mixed.Parquet", "empty.json"] {
            let path = dir.join(name);
            fs::write(&path, "").unwrap();
            assert_eq!(kind(path.to_str().unwrap()), SourceKind::File, "{name}");
        }
    }

    #[test]
    fn an_empty_file_without_a_data_extension_is_sqlite() {
        let dir = scratch("empty");
        let path = dir.join("empty.db");
        fs::write(&path, "").unwrap();
        assert_eq!(kind(path.to_str().unwrap()), SourceKind::Sqlite);
    }

    #[test]
    fn a_local_source_is_named_and_located_by_the_path_as_given() {
        let path = format!("{DATA}/../data/users.csv");
        let config = detect(&path).unwrap();
        assert_eq!(config.name(), path);
        assert_eq!(config.location(), path);
    }

    #[test]
    fn other_files_and_missing_paths_are_connection_errors() {
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(connection_message(manifest).contains("not a SQLite or DuckDB database"));

        let dir = scratch("missing");
        let missing = dir.join("missing.csv");
        let missing = missing.to_str().unwrap();
        assert_eq!(connection_message(missing), "no such file");
        assert!(!Path::new(missing).exists());

        assert_eq!(
            connection_message(dir.to_str().unwrap()),
            "not a regular file"
        );
    }

    #[test]
    fn protocol_kinds_follow_the_same_rules_and_name_the_data_extension() {
        for (arg, expected) in [
            (fixture("sample.db"), "sqlite"),
            (fixture("warehouse.duckdb"), "duckdb"),
            (format!("{DATA}/users.csv"), "csv"),
            (fixture("orders.parquet"), "parquet"),
            (fixture("products.json"), "json"),
            ("postgres://u:s3cret@127.0.0.1:1/db".to_string(), "postgres"),
            ("PostgreSQL://host/db".to_string(), "postgres"),
        ] {
            assert_eq!(protocol_kind(&arg).unwrap(), expected, "{arg}");
        }

        let dir = scratch("protocol-kinds");
        let renamed = dir.join("renamed.csv");
        fs::copy(fixture("sample.db"), &renamed).unwrap();
        let upper = dir.join("UPPER.PARQUET");
        fs::write(&upper, "").unwrap();
        let empty = dir.join("empty.db");
        fs::write(&empty, "").unwrap();
        for (path, expected) in [
            (&renamed, "sqlite"),
            (&upper, "parquet"),
            (&empty, "sqlite"),
        ] {
            assert_eq!(protocol_kind(path.to_str().unwrap()).unwrap(), expected);
        }

        // A missing data file keeps the kind of its extension; the daemon
        // decides whether it can be opened.
        let missing = dir.join("missing.json");
        assert_eq!(protocol_kind(missing.to_str().unwrap()).unwrap(), "json");
        assert!(!missing.exists());
        let missing_db = dir.join("missing.db");
        assert!(protocol_kind(missing_db.to_str().unwrap()).is_err());
        let error = protocol_kind(dir.to_str().unwrap()).unwrap_err();
        assert!(error.to_string().contains("a directory"), "{error}");
        let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        assert!(protocol_kind(manifest).is_err());
    }

    #[test]
    fn a_postgres_url_loses_its_userinfo_without_touching_the_file_system() {
        for (url, expected) in [
            (
                "postgres://user:s3cret@127.0.0.1:1/db",
                "postgres://127.0.0.1:1/db",
            ),
            (
                "postgresql://user:s3cret@host/db?sslmode=disable",
                "postgresql://host/db",
            ),
            ("POSTGRES://u:s3cret@host/db", "POSTGRES://host/db"),
            ("postgres://u:p/a@s3cret@host/db", "postgres://host/db"),
            ("postgres://host/db", "postgres://host/db"),
            (
                "postgres://127.0.0.1:1/db?password=s3cret",
                "postgres://127.0.0.1:1/db",
            ),
            (
                "postgresql://127.0.0.1:1/db?user=u&password=s3cret",
                "postgresql://127.0.0.1:1/db",
            ),
            (
                "postgres://u@host/db?sslmode=disable&PassWord=s3cret",
                "postgres://host/db",
            ),
            ("postgres://host/db?pass%77ord=s3cret", "postgres://host/db"),
            ("postgres://host/db#s3cret", "postgres://host/db"),
            ("postgres://u:p/a?s#s3cret@host/db", "postgres://"),
            ("postgres://host/db?user=a@b&password=s3cret", "postgres://"),
            ("postgres://host/db?password=s3c@ret", "postgres://"),
        ] {
            let config = detect(url).unwrap();
            assert_eq!(config.kind(), SourceKind::Postgres, "{url}");
            assert_eq!(config.name(), expected, "{url}");
            assert_eq!(config.location(), expected, "{url}");
            assert!(config.credential().is_none());
            for leak in ["s3cret", "s3c", "ret"] {
                assert!(!format!("{config:?}").contains(leak), "{url}");
            }
        }
    }
}
