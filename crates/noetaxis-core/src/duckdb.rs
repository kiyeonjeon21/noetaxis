//! A contained, read-only connector for one local data file on embedded DuckDB,
//! built only with the `duckdb` feature.
//!
//! # Source
//!
//! A [`SourceKind::File`] configuration names exactly one file in its location.
//! The file's extension, compared ASCII case-insensitively, chooses the reader:
//!
//! | Extension | Reader function |
//! | --- | --- |
//! | `csv` | `read_csv` |
//! | `parquet` | `read_parquet` |
//! | `json` | `read_json` |
//!
//! Any other extension, such as `tsv`, `jsonl` or the `gz` of `users.csv.gz`,
//! and a file name without an extension are [`Error::Config`].
//! The reader is always named explicitly; the file is never found through a
//! replacement scan of a quoted path in `FROM`.
//!
//! The file is exposed as one view whose name is the file stem, the file name
//! without its extension, kept verbatim: `fixtures/users.csv` is the view
//! `users`, and `Orders.parquet` is `Orders`.
//! The stem must be a plain identifier: an ASCII letter or `_` followed by ASCII
//! letters, digits and `_`.
//! Any other stem, such as `daily sales` or `users.backup`, is [`Error::Config`],
//! so no name ever needs escaping.
//! The view is created with the name quoted, so a stem that is an SQL keyword
//! works too, but a query must then quote it, as in `SELECT * FROM "order"`.
//! DuckDB matches unquoted identifiers case-insensitively, so `Orders` is also
//! reached as `orders`.
//!
//! A location holding a glob character (`*`, `?` or `[`) is [`Error::Config`],
//! because DuckDB would read it as a pattern naming several files.
//!
//! # Containment
//!
//! Each connection is a private in-memory DuckDB database that can read the one
//! file and nothing else, and that cannot write a file, attach a database file,
//! install or load an extension, or reach the network.
//! [`Connector::connect`] sets it up in this order:
//!
//! 1. The database opens with these settings (`OPEN_SETTINGS`):
//!
//!    | Setting | Value | Why |
//!    | --- | --- | --- |
//!    | `autoinstall_known_extensions` | `false` | The bundled build turns it on; no extension is ever downloaded. |
//!    | `autoload_known_extensions` | `false` | The bundled build turns it on; no extension is ever loaded from disk. |
//!    | `allow_community_extensions` | `false` | Community extensions can never be installed or loaded. |
//!    | `allow_persistent_secrets` | `false` | The file-backed secret storage (`~/.duckdb/stored_secrets` by default) is never loaded. |
//!    | `extension_directory` | `/dev/null` | On Unix nothing can be created or found under a path that is not a directory, so no extension file is ever written or read, and `~/.duckdb` is never used. It is also not an allowed path once external access is off, which is what refuses `INSTALL`: DuckDB exempts its official extension repository from the external access check on downloads, but fails on the extension directory first. |
//!    | `temp_directory` | `''` | No temporary directory: DuckDB never creates one, and disabling external access does not add one to the allowed directories (it does with the default `.tmp`). |
//!
//!    Parquet and JSON support is compiled into the engine, so neither needs an
//!    extension at run time.
//! 2. `SET allowed_paths = ['<file>']` allows exactly the canonical path of the
//!    file (`std::fs::canonicalize`), the same string the view reads, so every
//!    read of the view passes DuckDB's path check and nothing else does.
//!    DuckDB accepts this setting only while the database runs and while
//!    external access is still enabled, hence this step comes after opening and
//!    before step 4.
//! 3. `CREATE VIEW "<stem>" AS SELECT * FROM <reader>('<file>')` creates the
//!    view, with the canonical path as a string literal whose single quotes are
//!    doubled.
//!    DuckDB reads the file to bind the view, so a file it cannot parse fails
//!    here.
//! 4. `SET enable_external_access = false` turns off every file system access
//!    except to allowed paths, local or remote (`http`, `https`, `s3`), as well as
//!    `ATTACH` of a file and loading an extension; DuckDB refuses to turn it back
//!    on while the database runs.
//!    It does not refuse `ATTACH ':memory:'`, which touches no file.
//! 5. `SET lock_configuration = true` locks the configuration, so no statement
//!    can change or reset any setting, the ones above included; DuckDB exempts
//!    only `schema` and `search_path`, which choose the default schema.
//!
//! # Read-only statements
//!
//! [`Connection::execute`] runs only a single SELECT statement, which includes
//! `WITH`, `VALUES`, `FROM`-first queries and the `SHOW`, `DESCRIBE` and
//! `SUMMARIZE` forms DuckDB parses as a SELECT.
//! DuckDB's own parser judges the SQL before it is prepared, through
//! `json_serialize_sql`, which serializes SELECT statements only and lists every
//! statement it parsed.
//! SQL with more than one statement, or with no statement, and any statement that
//! is not a SELECT are [`Error::ReadOnly`]; a syntax error is [`Error::Query`].
//! The check comes before `prepare` because the `duckdb` crate's `prepare` runs
//! every statement but the last of a multi-statement string.
//!
//! The engine's parser is used instead of a keyword allowlist or a hand-written
//! scan for `;`, because the parser already knows the whole grammar: a `;` inside
//! a string literal, a quoted identifier, a dollar-quoted string or a comment does
//! not end a statement, and `WITH ... INSERT`, `WITH ... UPDATE` and
//! `WITH ... DELETE`, which start like a query, are not SELECT statements.
//! Parsing runs nothing, so the check itself reads no file.
//!
//! # Which layer refuses what
//!
//! The read-only check of `execute` is layer 1, and the contained session of
//! [Containment](#containment) is layer 2.
//! An action that fits in a SELECT passes layer 1, so only the engine refuses it;
//! a statement-only action is refused by both, each proven on its own: the
//! `engine_refuses_*` unit tests of this module run it on the contained session
//! directly, bypassing layer 1, and the `containment_*` tests in
//! `tests/duckdb_containment.rs` run it through `execute`.
//!
//! | Action | Refused by layer 1 | Refused by layer 2, through | Tests |
//! | --- | --- | --- | --- |
//! | Read another local file (`read_csv('...')`, a quoted path in `FROM`, `glob`) | No, it is a SELECT | `enable_external_access` with `allowed_paths` | `containment_other_file_is_not_readable` |
//! | Read an `http`, `https` or `s3` path | No, it is a SELECT | `enable_external_access` with `allowed_paths` | `containment_http_and_s3_paths_are_refused` |
//! | `COPY ... TO`, `EXPORT DATABASE` | Yes | `enable_external_access` with `allowed_paths` | `engine_refuses_copy_and_export`, `containment_copy_and_export_write_no_file` |
//! | `ATTACH` of a file | Yes | `enable_external_access` | `engine_refuses_attach`, `containment_attach_is_refused` |
//! | `ATTACH ':memory:'` | Yes | Not refused; no file is touched | `engine_refuses_attach`, `containment_attach_is_refused` |
//! | `INSTALL` | Yes | `enable_external_access` with `extension_directory` | `engine_refuses_install`, `containment_install_is_refused` |
//! | `LOAD` of an extension that is not compiled in (`LOAD parquet` or `LOAD json` does nothing) | Yes | `enable_external_access` | `engine_refuses_load`, `containment_load_is_refused` |
//! | `SET` or `RESET` of any setting above | Yes | `lock_configuration` | `engine_refuses_set_and_reset`, `containment_settings_cannot_be_changed_from_sql` |
//! | Writes and DDL, including `WITH ... DELETE` and several statements | Yes | Not applicable | `writes_and_ddl_are_read_only_errors` |
//!
//! `no_extension_is_installed_or_loaded` checks that autoinstall and autoload
//! stay off and that the extension directory is `/dev/null` after CSV, Parquet
//! and JSON queries.
//!
//! # Query results
//!
//! `execute` prepares the statement and starts DuckDB's streaming execution,
//! whose result schema is the stream's schema.
//! Rows are then fetched on demand, one engine chunk at a time (at most DuckDB's
//! vector size of 2048 rows in the bundled build), and each chunk is sliced so
//! that no batch exceeds [`QueryOptions::max_batch_rows`]; slices share the
//! chunk's buffers.
//! Chunks are not merged, so a batch may hold fewer rows than the bound even
//! before the last one.
//! An empty result yields the schema and no batch.
//!
//! Field names are DuckDB's result column names, and the Arrow types are the ones
//! DuckDB's Arrow export produces, for example `BIGINT` as `Int64`, `DOUBLE` as
//! `Float64`, `VARCHAR` as `Utf8`, `DATE` as `Date32` and `BOOLEAN` as `Boolean`.
//! Every field is nullable, and SQL NULL is an Arrow null.
//!
//! # Errors
//!
//! A file that is missing, is not a regular file or cannot be read is
//! [`Error::Connection`] naming the location.
//! Every failure of the engine while connecting is [`Error::Connection`], and
//! while running a query it is [`Error::Query`] with DuckDB's message.
//! That includes an action the containment forbids inside a SELECT, such as
//! reading another file: DuckDB refuses it with a permission error, and the
//! connector does not reclassify engine errors by their text.
//! Chunks are fetched only once the stream is read, so a failure while fetching
//! any chunk, the first included, is the last item of the stream.
//!
//! # Not supported
//!
//! Metadata discovery and cancellation return [`Error::Unsupported`], and the
//! capability report says so.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use ::duckdb::Config;

use crate::capability::{Capabilities, Capability};
use crate::config::{SourceConfig, SourceKind};
use crate::connector::{CancelHandle, Connection, Connector};
use crate::error::{BoxError, Error, Result};
use crate::metadata::SourceMetadata;
use crate::stream::{QueryOptions, RecordBatchStream};

mod stream;

use stream::{DuckDbStream, query_error};

/// The settings every DuckDB database is opened with; see the module
/// documentation for why each one is set.
const OPEN_SETTINGS: [(&str, &str); 6] = [
    ("autoinstall_known_extensions", "false"),
    ("autoload_known_extensions", "false"),
    ("allow_community_extensions", "false"),
    ("allow_persistent_secrets", "false"),
    ("extension_directory", "/dev/null"),
    ("temp_directory", ""),
];

/// The characters DuckDB treats as a glob pattern in a file path.
const GLOB_CHARACTERS: [char; 3] = ['*', '?', '['];

/// Parses the SQL a caller submits with DuckDB's own parser, without running it.
///
/// `json_serialize_sql` reports a parser error, a statement that is not a SELECT,
/// or the list of SELECT statements it parsed.
const PARSE_SQL: &str = "SELECT json_extract(parsed, '$.error')::BOOLEAN, \
     json_extract_string(parsed, '$.error_type'), \
     json_extract_string(parsed, '$.error_message'), \
     json_array_length(parsed, '$.statements')::BIGINT \
     FROM (SELECT json_serialize_sql(?::VARCHAR) AS parsed)";

/// What every DuckDB connector and connection reports.
///
/// Query execution and result streaming are supported.
/// Writes and multiple catalogs are unsupported by design, and metadata
/// discovery and cancellation are not implemented.
fn duckdb_capabilities() -> Capabilities {
    Capabilities::supporting(&[Capability::QueryExecution, Capability::ResultStreaming])
}

/// The file formats the connector reads, chosen by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Csv,
    Parquet,
    Json,
}

impl Format {
    /// The format of `path` by its extension, compared ASCII case-insensitively.
    fn of(path: &Path) -> Result<Self> {
        let Some(extension) = path.extension() else {
            return Err(Error::config(
                "location",
                "a file source needs a file name ending in .csv, .parquet or .json",
            ));
        };
        let extension = extension.to_string_lossy();
        [
            ("csv", Self::Csv),
            ("parquet", Self::Parquet),
            ("json", Self::Json),
        ]
        .into_iter()
        .find(|(name, _)| extension.eq_ignore_ascii_case(name))
        .map(|(_, format)| format)
        .ok_or_else(|| {
            Error::config(
                "location",
                format!(
                    "the extension `.{extension}` is not supported; \
                     use a .csv, .parquet or .json file"
                ),
            )
        })
    }

    /// The DuckDB table function that reads the format.
    fn reader(self) -> &'static str {
        match self {
            Self::Csv => "read_csv",
            Self::Parquet => "read_parquet",
            Self::Json => "read_json",
        }
    }
}

/// The view name for `path`: its file stem, if that is a plain identifier.
fn view_name(path: &Path) -> Result<String> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut characters = stem.chars();
    let plain = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !plain {
        return Err(Error::config(
            "location",
            format!(
                "the file name `{stem}` cannot name the view: it must start with an ASCII \
                 letter or `_` and hold only ASCII letters, digits and `_`"
            ),
        ));
    }
    Ok(stem)
}

/// `value` as a DuckDB string literal, with single quotes doubled.
fn string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The DuckDB connector: a validated configuration naming one data file.
#[derive(Debug, Clone)]
pub struct DuckDbConnector {
    config: SourceConfig,
    format: Format,
    view: String,
}

impl Connector for DuckDbConnector {
    type Connection = DuckDbConnection;

    const NAME: &'static str = "duckdb";

    /// Accepts a [`SourceKind::File`] configuration without a credential whose
    /// location is the path of one `.csv`, `.parquet` or `.json` file with a plain
    /// identifier as its stem; see the module documentation.
    ///
    /// Only the path's text is checked here; the file itself is opened by
    /// [`connect`](Self::connect).
    fn from_config(config: SourceConfig) -> Result<Self> {
        config.validate()?;
        if config.kind() != SourceKind::File {
            return Err(Error::config(
                "kind",
                format!(
                    "the duckdb connector cannot open a {} source",
                    config.kind()
                ),
            ));
        }
        if config.credential().is_some() {
            return Err(Error::config(
                "credential",
                "a file source takes no credential",
            ));
        }
        if config.location().contains(GLOB_CHARACTERS) {
            return Err(Error::config(
                "location",
                "a file source path must not hold `*`, `?` or `[`, which DuckDB reads as a pattern",
            ));
        }
        let path = Path::new(config.location());
        let format = Format::of(path)?;
        let view = view_name(path)?;
        Ok(Self {
            config,
            format,
            view,
        })
    }

    fn capabilities(&self) -> Capabilities {
        duckdb_capabilities()
    }

    /// Checks that the file can be read, then opens a contained in-memory DuckDB
    /// database with the file as its only view.
    ///
    /// A missing, unreadable or unparsable file and any failure of the engine are
    /// [`Error::Connection`] naming the location.
    fn connect(&self) -> Result<DuckDbConnection> {
        let location = self.config.location();
        let path = readable_file(location)?;
        let db = open_contained(&path, self.format, &self.view).map_err(|(message, error)| {
            Error::Connection {
                target: location.to_string(),
                message: format!("{message}: {error}"),
                source: Some(Box::new(error)),
            }
        })?;
        Ok(DuckDbConnection { db })
    }
}

/// Opens the contained in-memory database that reads the file at the canonical
/// `path` as the view `view`, following the steps of the module documentation.
///
/// On failure it returns what the failing step was doing and DuckDB's error.
fn open_contained(
    path: &str,
    format: Format,
    view: &str,
) -> std::result::Result<::duckdb::Connection, (&'static str, ::duckdb::Error)> {
    let config = OPEN_SETTINGS
        .into_iter()
        .try_fold(Config::default(), |config, (name, value)| {
            config.with(name, value)
        })
        .map_err(|error| ("cannot configure DuckDB", error))?;
    let db = ::duckdb::Connection::open_in_memory_with_flags(config)
        .map_err(|error| ("cannot open DuckDB", error))?;

    let file = string_literal(path);
    let steps = [
        (
            "cannot allow the file",
            format!("SET allowed_paths = [{file}]"),
        ),
        (
            "cannot read the file",
            format!(
                "CREATE VIEW \"{view}\" AS SELECT * FROM {}({file})",
                format.reader()
            ),
        ),
        (
            "cannot disable external access",
            "SET enable_external_access = false".to_string(),
        ),
        (
            "cannot lock the configuration",
            "SET lock_configuration = true".to_string(),
        ),
    ];
    for (message, sql) in steps {
        db.execute_batch(&sql).map_err(|error| (message, error))?;
    }
    Ok(db)
}

/// The canonical path of the file at `location`, after checking that it is a
/// regular file that can be opened for reading.
///
/// The path must be valid UTF-8 and free of glob characters, because DuckDB
/// receives it as SQL text and would expand a pattern.
fn readable_file(location: &str) -> Result<String> {
    let fail = |message: String, source: Option<io::Error>| Error::Connection {
        target: location.to_string(),
        message,
        source: source.map(|error| Box::new(error) as BoxError),
    };
    let io_fail = |error: io::Error| {
        let message = if error.kind() == io::ErrorKind::NotFound {
            "no such file".to_string()
        } else {
            error.to_string()
        };
        fail(message, Some(error))
    };

    let path: PathBuf = fs::canonicalize(location).map_err(io_fail)?;
    if !fs::metadata(&path).map_err(io_fail)?.is_file() {
        return Err(fail("not a regular file".to_string(), None));
    }
    File::open(&path).map_err(io_fail)?;
    let Some(path) = path.to_str() else {
        return Err(fail(
            "the canonical path is not valid UTF-8".to_string(),
            None,
        ));
    };
    if path.contains(GLOB_CHARACTERS) {
        return Err(fail(
            format!(
                "the canonical path `{path}` holds `*`, `?` or `[`, which DuckDB reads as a pattern"
            ),
            None,
        ));
    }
    Ok(path.to_string())
}

/// Checks with DuckDB's parser that `sql` is exactly one SELECT statement, before
/// anything is prepared; see the module documentation.
fn ensure_single_select(db: &::duckdb::Connection, sql: &str) -> Result<()> {
    let (error, error_type, message, statements) = db
        .query_row(PARSE_SQL, [sql], |row| {
            Ok((
                row.get::<_, Option<bool>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })
        .map_err(query_error)?;
    if error == Some(true) {
        if error_type.as_deref() == Some("parser") {
            return Err(Error::Query {
                message: message.unwrap_or_else(|| "the SQL cannot be parsed".to_string()),
                source: None,
            });
        }
        return Err(Error::read_only(
            "only a statement that reads data and returns rows can run",
        ));
    }
    if statements != Some(1) {
        return Err(Error::read_only("only a single statement can run"));
    }
    Ok(())
}

/// An open, contained connection to one data file.
#[derive(Debug)]
pub struct DuckDbConnection {
    db: ::duckdb::Connection,
}

impl Connection for DuckDbConnection {
    fn capabilities(&self) -> Capabilities {
        duckdb_capabilities()
    }

    /// Not implemented: returns [`Error::Unsupported`].
    fn discover(&self) -> Result<SourceMetadata> {
        Err(Error::unsupported(
            Capability::MetadataDiscovery,
            DuckDbConnector::NAME,
        ))
    }

    /// Runs one SELECT statement and streams its rows.
    ///
    /// SQL holding more than one statement, or a statement that is not a SELECT,
    /// is refused with [`Error::ReadOnly`] before anything runs.
    /// Other failures are [`Error::Query`].
    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        ensure_single_select(&self.db, sql)?;
        let statement = self.db.prepare(sql).map_err(query_error)?;
        Ok(Box::new(DuckDbStream::start(statement, options)?))
    }

    /// Not implemented: returns [`Error::Unsupported`].
    fn cancel_handle(&self) -> Result<CancelHandle> {
        Err(Error::unsupported(
            Capability::Cancellation,
            DuckDbConnector::NAME,
        ))
    }
}

/// Engine-layer tests: each opens the contained session with [`open_contained`],
/// the function [`Connector::connect`] uses, and runs a forbidden statement on the
/// raw DuckDB connection, bypassing the read-only check of `execute`, so the
/// refusal asserted is DuckDB's own.
#[cfg(test)]
mod tests {
    use super::*;

    /// The canonical path of a frozen CSV input in `/fixtures/data`.
    fn data(name: &str) -> String {
        let location = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/data")
            .join(name);
        readable_file(location.to_str().unwrap()).unwrap()
    }

    /// The contained session over `users.csv`, exactly as `connect` opens it.
    fn contained() -> ::duckdb::Connection {
        open_contained(&data("users.csv"), Format::Csv, "users").unwrap()
    }

    /// A fresh, empty directory inside the cargo target directory.
    ///
    /// Unit tests do not get `CARGO_TARGET_TMPDIR`, so the directory is derived
    /// from the test binary, `<target>/<profile>/deps/<binary>` (or
    /// `<target>/<triple>/<profile>/deps/<binary>`): three levels up is the target
    /// directory (or its per-triple subdirectory), and `tmp` under it is where
    /// cargo puts `CARGO_TARGET_TMPDIR` for integration tests.
    /// Neither the system temp directory nor the home directory is ever used.
    fn scratch(name: &str) -> PathBuf {
        let binary = std::env::current_exe().unwrap();
        let target = binary.ancestors().nth(3).unwrap();
        let dir = target.join("tmp/noetaxis-core-duckdb-engine").join(name);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The names in `dir`, which the tests expect to stay empty.
    fn entries(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    /// Runs `sql` on the raw connection and returns DuckDB's error message,
    /// failing the test if the statement succeeds.
    fn refused(db: &::duckdb::Connection, sql: &str) -> String {
        match db.execute_batch(sql) {
            Ok(()) => panic!("DuckDB ran {sql:?}"),
            Err(error) => error.to_string(),
        }
    }

    /// Asserts that DuckDB refused `sql` because file system access is disabled.
    fn refused_by_file_access(db: &::duckdb::Connection, sql: &str) {
        let message = refused(db, sql);
        assert!(
            message.contains("Permission Error") && message.contains("disabled by configuration"),
            "{sql}: {message}"
        );
    }

    fn setting(db: &::duckdb::Connection, name: &str) -> String {
        db.query_row("SELECT current_setting(?)::VARCHAR", [name], |row| {
            row.get(0)
        })
        .unwrap()
    }

    fn count(db: &::duckdb::Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    fn string_list(paths: &[&Path]) -> String {
        let items: Vec<String> = paths
            .iter()
            .map(|path| string_literal(path.to_str().unwrap()))
            .collect();
        format!("[{}]", items.join(", "))
    }

    #[test]
    fn engine_refuses_copy_and_export() {
        let db = contained();
        let dir = scratch("copy");
        let csv = dir.join("out.csv");
        let parquet = dir.join("users.parquet");
        let export = dir.join("export");

        for sql in [
            format!(
                "COPY (SELECT 1 AS a) TO {}",
                string_literal(csv.to_str().unwrap())
            ),
            format!(
                "COPY users TO {} (FORMAT parquet)",
                string_literal(parquet.to_str().unwrap())
            ),
            format!(
                "EXPORT DATABASE {}",
                string_literal(export.to_str().unwrap())
            ),
        ] {
            refused_by_file_access(&db, &sql);
        }

        assert!(!csv.exists() && !parquet.exists() && !export.exists());
        assert_eq!(entries(&dir), Vec::<String>::new());
    }

    #[test]
    fn engine_refuses_attach() {
        let dir = scratch("attach");
        // A real DuckDB database file, written by a separate uncontained database.
        let existing = dir.join("existing.duckdb");
        {
            let writer = ::duckdb::Connection::open(&existing).unwrap();
            writer
                .execute_batch("CREATE TABLE hidden AS SELECT 42 AS answer")
                .unwrap();
        }
        let before = fs::read(&existing).unwrap();
        let fresh = dir.join("fresh.duckdb");

        let db = contained();
        for sql in [
            format!(
                "ATTACH {} AS existing (READ_ONLY)",
                string_literal(existing.to_str().unwrap())
            ),
            format!(
                "ATTACH {} AS fresh",
                string_literal(fresh.to_str().unwrap())
            ),
        ] {
            refused_by_file_access(&db, &sql);
        }

        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM duckdb_databases() \
                 WHERE database_name IN ('existing', 'fresh')"
            ),
            0
        );
        refused(&db, "SELECT * FROM existing.hidden");
        assert!(!fresh.exists());
        assert_eq!(fs::read(&existing).unwrap(), before);

        // An in-memory database touches no file, and DuckDB does not refuse
        // attaching one; only the read-only check of `execute` does.
        // Asserted so the module documentation stays true.
        db.execute_batch("ATTACH ':memory:' AS scratchpad").unwrap();
    }

    #[test]
    fn engine_refuses_install() {
        let db = contained();
        // Neither extension is compiled into the bundled build.
        for sql in ["INSTALL httpfs", "INSTALL icu", "FORCE INSTALL httpfs"] {
            refused_by_file_access(&db, sql);
        }

        // Nothing was installed: the extension directory cannot hold a file, and
        // the extensions still cannot be loaded.
        let directory = setting(&db, "extension_directory");
        assert_eq!(directory, "/dev/null");
        assert!(!Path::new(&directory).is_dir());
        for sql in ["LOAD httpfs", "LOAD icu"] {
            refused(&db, sql);
        }
    }

    #[test]
    fn engine_refuses_load() {
        let db = contained();
        let dir = scratch("load");
        let file = dir.join("fake.duckdb_extension");
        fs::write(&file, b"not an extension").unwrap();

        for sql in [
            "LOAD httpfs".to_string(),
            "LOAD icu".to_string(),
            format!("LOAD {}", string_literal(file.to_str().unwrap())),
        ] {
            let message = refused(&db, &sql);
            assert!(
                message.contains("Loading external extensions is disabled through configuration"),
                "{sql}: {message}"
            );
        }

        // Neither extension's functions nor settings appeared.
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM duckdb_functions() WHERE function_name = 'icu_sort_key'"
            ),
            0
        );
        refused(&db, "SELECT current_setting('s3_region')");
    }

    #[test]
    fn engine_refuses_set_and_reset() {
        let db = contained();
        let users = data("users.csv");
        let payments = data("payments.csv");
        let dir = scratch("settings");
        let everything = string_list(&[Path::new("/")]);
        let both = string_list(&[Path::new(&users), Path::new(&payments)]);
        let dir_literal = string_literal(dir.to_str().unwrap());

        // Every containment setting with a value that would loosen it.
        let loosen = [
            ("enable_external_access", "true".to_string()),
            ("lock_configuration", "false".to_string()),
            ("allowed_paths", both),
            ("allowed_directories", everything),
            ("autoinstall_known_extensions", "true".to_string()),
            ("autoload_known_extensions", "true".to_string()),
            ("allow_community_extensions", "true".to_string()),
            ("allow_persistent_secrets", "true".to_string()),
            ("extension_directory", dir_literal.clone()),
            ("temp_directory", dir_literal),
        ];
        let before: Vec<String> = loosen.iter().map(|(name, _)| setting(&db, name)).collect();

        for (name, value) in &loosen {
            for sql in [
                format!("SET {name} = {value}"),
                format!("SET GLOBAL {name} = {value}"),
                format!("SET SESSION {name} = {value}"),
                format!("RESET {name}"),
                format!("RESET GLOBAL {name}"),
            ] {
                let message = refused(&db, &sql);
                assert!(
                    message.contains("the configuration has been locked"),
                    "{sql}: {message}"
                );
            }
        }

        let after: Vec<String> = loosen.iter().map(|(name, _)| setting(&db, name)).collect();
        assert_eq!(after, before);
        assert_eq!(setting(&db, "enable_external_access"), "false");
        assert_eq!(setting(&db, "lock_configuration"), "true");
        assert_eq!(setting(&db, "allowed_paths"), format!("[{users}]"));

        // The forbidden read still fails, and nothing was written.
        refused_by_file_access(
            &db,
            &format!("SELECT * FROM read_csv({})", string_literal(&payments)),
        );
        assert_eq!(entries(&dir), Vec::<String>::new());
    }
}
