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
//!    | `extension_directory` | `/dev/null` | On Unix nothing can be created or found under a path that is not a directory, so no extension file is ever written or read, and `~/.duckdb` is never used. |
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
//!    except to allowed paths, as well as `ATTACH` of a file and loading an
//!    extension; DuckDB refuses to turn it back on while the database runs.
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
        let fail = |message: &str, error: ::duckdb::Error| Error::Connection {
            target: location.to_string(),
            message: format!("{message}: {error}"),
            source: Some(Box::new(error)),
        };

        let config = OPEN_SETTINGS
            .into_iter()
            .try_fold(Config::default(), |config, (name, value)| {
                config.with(name, value)
            })
            .map_err(|error| fail("cannot configure DuckDB", error))?;
        let db = ::duckdb::Connection::open_in_memory_with_flags(config)
            .map_err(|error| fail("cannot open DuckDB", error))?;

        let file = string_literal(&path);
        let steps = [
            (
                "cannot allow the file",
                format!("SET allowed_paths = [{file}]"),
            ),
            (
                "cannot read the file",
                format!(
                    "CREATE VIEW \"{}\" AS SELECT * FROM {}({file})",
                    self.view,
                    self.format.reader()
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
            db.execute_batch(&sql)
                .map_err(|error| fail(message, error))?;
        }

        Ok(DuckDbConnection { db })
    }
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
