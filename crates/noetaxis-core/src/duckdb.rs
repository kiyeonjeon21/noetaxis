//! A contained, read-only connector on embedded DuckDB for local data files and
//! DuckDB database files, built only with the `duckdb` feature.
//!
//! # Source
//!
//! A session is either one or more local data files queried together, or exactly
//! one DuckDB database file.
//! [`Connector::from_configs`] takes one [`SourceKind::File`] configuration per
//! data file, or one [`SourceKind::DuckDb`] configuration, and
//! [`Connector::from_config`] is the same with a single configuration.
//! No configuration, a database file together with any other configuration and
//! a configuration of any other kind are [`Error::Config`]; two database files
//! are therefore refused as well.
//! No configuration takes a credential.
//! A location holding a glob character (`*`, `?` or `[`) is [`Error::Config`],
//! because DuckDB would read it as a pattern naming several files.
//!
//! The source name of a session, the one [`Connection::discover`] reports, is
//! the name of its first configuration.
//!
//! ## Data files
//!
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
//! Each file is exposed as one view whose name is the file stem, the file name
//! without its extension, kept verbatim: `fixtures/users.csv` is the view
//! `users`, and `Orders.parquet` is `Orders`.
//! The stem must be a plain identifier: an ASCII letter or `_` followed by ASCII
//! letters, digits and `_`.
//! Any other stem, such as `daily sales`, `2024` or `users.backup`, is
//! [`Error::Config`] on `location` naming the stem, so no name ever needs
//! escaping and no other name is ever derived.
//! The view is created with the name quoted, so a stem that is an SQL keyword
//! works too, but a query must then quote it, as in `SELECT * FROM "order"`.
//! DuckDB matches unquoted identifiers case-insensitively, so `Orders` is also
//! reached as `orders`.
//!
//! Because of that, two files whose stems are equal compared ASCII
//! case-insensitively, such as `a/users.csv` and `b/users.parquet`, or
//! `Users.csv` and `users.csv` in different directories, are [`Error::Config`] on
//! `location` naming both locations and the view name: one view never replaces
//! another, and no file is renamed.
//! The same file given twice is the same collision.
//! Names are compared on the configured path text, before any file is opened.
//!
//! ## Database files
//!
//! A DuckDB database file is opened as it is, whatever its extension, so a copy
//! of a database named `warehouse.db` or `warehouse.csv` opens the same way.
//! Its tables and views answer under their stored names in their stored schemas,
//! `main` unless the database says otherwise, and nothing is created in it.
//!
//! # Containment
//!
//! Each connection is a private DuckDB session that can read the given files
//! and nothing else, and that cannot write a file, attach another database file,
//! install or load an extension, or reach the network.
//! [`Connector::connect`] first resolves every location to its canonical path
//! (`std::fs::canonicalize`), then sets the session up in this order:
//!
//! 1. The database opens with these settings (`OPEN_SETTINGS`, then the two
//!    limits of the connector's [`DuckDbLimits`]):
//!
//!    | Setting | Value | Why |
//!    | --- | --- | --- |
//!    | `autoinstall_known_extensions` | `false` | The bundled build turns it on; no extension is ever downloaded. |
//!    | `autoload_known_extensions` | `false` | The bundled build turns it on; no extension is ever loaded from disk. |
//!    | `allow_community_extensions` | `false` | Community extensions can never be installed or loaded. |
//!    | `allow_persistent_secrets` | `false` | The file-backed secret storage (`~/.duckdb/stored_secrets` by default) is never loaded. |
//!    | `extension_directory` | `/dev/null` | On Unix nothing can be created or found under a path that is not a directory, so no extension file is ever written or read, and `~/.duckdb` is never used. It is also not an allowed path once external access is off, which is what refuses `INSTALL`: DuckDB exempts its official extension repository from the external access check on downloads, but fails on the extension directory first. |
//!    | `temp_directory` | `''` | No temporary directory: DuckDB never creates one, and disabling external access does not add one to the allowed directories (it does with the default `.tmp`). |
//!    | `memory_limit` | [`DuckDbLimits::memory_limit_bytes`] as `'<n> bytes'`, 4 GiB by default ([`DuckDbLimits::DEFAULT_MEMORY_LIMIT_BYTES`]) | DuckDB's own default is 80% of the machine's memory; an explicit limit bounds what one session may hold whatever the machine. DuckDB parses an integer count of bytes exactly. Without a temporary directory nothing can spill to disk, so a query that needs more fails with DuckDB's out-of-memory error, hence the generous default. |
//!    | `threads` | [`DuckDbLimits::threads`], 4 by default ([`DuckDbLimits::DEFAULT_THREADS`]) | DuckDB's own default is one thread per core; an explicit count bounds the load one query puts on the machine whatever its core count. |
//!
//!    For data files the database is a new in-memory database.
//!    A database file is opened itself with `access_mode` set to `READ_ONLY` as
//!    well, so DuckDB refuses every write to it and leaves the file and its
//!    directory as they were.
//!    Parquet and JSON support is compiled into the engine, so neither needs an
//!    extension at run time.
//! 2. `SET allowed_paths = [...]` allows exactly the canonical paths of the
//!    given files, the same strings the views read, so every read of a view
//!    passes DuckDB's path check and nothing else does.
//!    DuckDB accepts this setting only while the database runs and while
//!    external access is still enabled, hence this step comes after opening and
//!    before step 4.
//! 3. For data files, `CREATE VIEW "<stem>" AS SELECT * FROM <reader>('<file>')`
//!    creates one view per file in the order given, with the canonical path as
//!    a string literal whose single quotes are doubled.
//!    DuckDB reads the file to bind the view, so a file it cannot parse fails
//!    here.
//!    A database file needs no view.
//! 4. `SET enable_external_access = false` turns off every file system access
//!    except to allowed paths, local or remote (`http`, `https`, `s3`), as well as
//!    `ATTACH` of a file and loading an extension; DuckDB refuses to turn it back
//!    on while the database runs.
//!    It does not refuse `ATTACH ':memory:'` in a data file session, which
//!    touches no file; a read-only database file session refuses it.
//!    For a database file, DuckDB itself adds the file's own write-ahead log
//!    names, the path with `.wal`, `.wal.checkpoint` and `.wal.recovery`
//!    appended, to the allowed paths, as it does for every attached database.
//!    The session never writes them, and `COPY` refuses to write to any file
//!    that belongs to an attached database.
//! 5. `SET lock_configuration = true` locks the configuration, so no statement
//!    can change or reset any setting, the ones above included, `memory_limit`
//!    and `threads` as well; DuckDB exempts only `schema` and `search_path`,
//!    which choose the default schema.
//!
//! A stored view of a database file that reads another file, such as
//! `CREATE VIEW v AS SELECT * FROM read_csv('<other file>')`, is refused like
//! any other read of that file when it is queried.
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
//! [`Connection::check_statement`] makes the same check on its own, without
//! preparing or running anything.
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
//! The `containment_each_session_*` tests run every action on a session over
//! several data files and on a session over a database file.
//!
//! | Action | Refused by layer 1 | Refused by layer 2, through | Tests |
//! | --- | --- | --- | --- |
//! | Read another local file (`read_csv('...')`, a quoted path in `FROM`, `glob`) | No, it is a SELECT | `enable_external_access` with `allowed_paths` | `containment_other_file_is_not_readable`, `containment_each_session_reads_no_other_file` |
//! | Query a stored view of a database file that reads another file | No, it is a SELECT | `enable_external_access` with `allowed_paths` | `containment_database_view_reading_another_file_is_refused` |
//! | Read an `http`, `https` or `s3` path | No, it is a SELECT | `enable_external_access` with `allowed_paths` | `containment_http_and_s3_paths_are_refused`, `containment_each_session_refuses_http_and_s3_paths` |
//! | `COPY ... TO`, `EXPORT DATABASE` | Yes | `enable_external_access` with `allowed_paths`; for a database file, DuckDB refuses to copy over the file or its log names | `engine_refuses_copy_and_export`, `engine_refuses_copy_and_export_on_a_database`, `containment_copy_and_export_write_no_file`, `containment_each_session_copy_and_export_write_no_file` |
//! | `COPY ... TO` a given data file with `USE_TMP_FILE false` | Yes | Not refused: the file is an allowed path | `engine_does_not_refuse_copy_over_a_given_file`, `containment_each_session_copy_and_export_write_no_file` |
//! | `ATTACH` of a file | Yes | `enable_external_access` | `engine_refuses_attach`, `engine_refuses_attach_on_a_database`, `containment_attach_is_refused`, `containment_each_session_refuses_attach` |
//! | `ATTACH ':memory:'` | Yes | Not refused for data files, where no file is touched; refused by read-only mode for a database file | `engine_refuses_attach`, `engine_refuses_attach_on_a_database`, `containment_attach_is_refused` |
//! | `INSTALL` | Yes | `enable_external_access` with `extension_directory` | `engine_refuses_install`, `engine_refuses_install_and_load_on_a_database`, `containment_install_is_refused`, `containment_each_session_refuses_install_and_load` |
//! | `LOAD` of an extension that is not compiled in (`LOAD parquet` or `LOAD json` does nothing) | Yes | `enable_external_access` | `engine_refuses_load`, `engine_refuses_install_and_load_on_a_database`, `containment_load_is_refused`, `containment_each_session_refuses_install_and_load` |
//! | `SET` or `RESET` of any setting above, `memory_limit` and `threads` included | Yes | `lock_configuration` | `engine_refuses_set_and_reset`, `engine_refuses_set_and_reset_on_a_database`, `containment_settings_cannot_be_changed_from_sql`, `containment_each_session_settings_cannot_be_changed_from_sql` |
//! | Writes and DDL, including `WITH ... DELETE` and several statements | Yes | For a database file, `access_mode = READ_ONLY` refuses every write to it (temporary objects live in memory); not applicable to data files, whose views are in memory | `writes_and_ddl_are_read_only_errors`, `engine_refuses_writes_on_a_database`, `containment_each_session_writes_and_ddl_are_read_only_errors` |
//!
//! Only layer 1 refuses a `COPY` over a given data file: the engine writes an
//! allowed path in place when told not to use a temporary file.
//! `containment_each_session_allows_exactly_its_paths` checks the allowed paths
//! of each session, and `no_extension_is_installed_or_loaded` checks that
//! autoinstall and autoload stay off and that the extension directory is
//! `/dev/null` after CSV, Parquet and JSON queries.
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
//! # Discovery
//!
//! [`Connection::discover`] reads the engine catalog, `duckdb_columns()`,
//! keeping the relations that are not internal and belong to the session's own
//! database, so DuckDB's built-in catalog views and the `system` and `temp`
//! databases are never listed.
//! For data files that is one view per file; for a database file it is every
//! stored table and view.
//! Schemas, the relations of each schema and their columns are ordered by
//! schema name, relation name and column position, so the output is
//! deterministic; a schema without any relation is not listed.
//! Each column has its name, its DuckDB type text as `declared_type` (such as
//! `BIGINT`, `VARCHAR`, `DOUBLE`, `DATE` or `BOOLEAN`), whether the catalog
//! says it accepts NULL, and its 0-based position as `ordinal`.
//! The column of a view over a data file always accepts NULL.
//! Constraints are not read, so every relation's constraint list is empty.
//!
//! # Cancellation
//!
//! [`Connection::cancel_handle`] returns a handle that marks the connection's
//! cancellation as requested and then interrupts DuckDB through the `duckdb`
//! crate's `interrupt_handle()`, which fails the running query.
//! `execute` and `check_statement` clear the request before they start, and an
//! engine failure seen
//! while the request is set, from the read-only check to the last chunk of the
//! stream, is [`Error::Cancelled`]; the verdict of the read-only check itself,
//! [`Error::ReadOnly`], is never replaced.
//! A request that arrives between two engine calls of a query is seen before
//! the next one, which then is not started, and the stream fetches no chunk once
//! a request is set.
//! DuckDB interrupts only a query that runs: an interrupt that arrives while
//! nothing runs does not cancel the next query, and the connection answers the
//! next query normally after a cancelled one.
//!
//! # Limits
//!
//! [`QueryOptions::max_rows`], when set, bounds the rows of the whole result:
//! `execute` wraps the stream in a [`RowLimitStream`], which yields exactly that
//! many rows and then a final [`Error::RowLimit`] when the result has more.
//! Cutting the result off drops the DuckDB stream and with it the statement and
//! its pending result, which stops the query, even inside an engine chunk.
//! A result with at most that many rows ends cleanly.
//!
//! [`QueryOptions::statement_timeout`], when set, bounds how long a query may
//! run, through the same DuckDB interrupt as cancellation.
//! `execute` starts a timer thread before the read-only check, and the stream
//! owns it; when the timeout expires, the timer records that it fired and
//! interrupts the connection.
//! An engine failure seen once it fired, from the read-only check to the last
//! chunk, is [`Error::Timeout`] carrying the configured timeout, from `execute`
//! or as the last item of the stream; a cancellation through
//! [`Connection::cancel_handle`] wins and is still [`Error::Cancelled`].
//! As with cancellation, an interrupt that arrives between two chunks is seen
//! before the next fetch, which then is not started; the rows of a chunk already
//! fetched are still yielded, so with a [`QueryOptions::max_batch_rows`] below
//! the chunk size a few more batches can arrive first.
//! The timeout is wall-clock time from `execute` until the stream ends or is
//! dropped, so it includes the time the consumer spends between batches.
//! The timer is stopped and its thread joined as soon as the stream ends, fails or
//! is dropped, so it never interrupts a later query.
//!
//! The memory limit and the thread count of [`DuckDbLimits`] belong to the
//! session, not to a query: they are set when it opens, see
//! [Containment](#containment), and [`DuckDbConnector::with_limits`] chooses
//! them.
//!
//! # Errors
//!
//! A file that is missing, is not a regular file or cannot be read is
//! [`Error::Connection`] naming its location as configured.
//! A data file DuckDB cannot read while creating its view is
//! [`Error::Connection`] naming that file's location, and every other failure of
//! the engine while connecting is [`Error::Connection`] naming every location,
//! such as a database file DuckDB cannot open.
//! A failure while reading the catalog is [`Error::Metadata`].
//! A cancelled query is [`Error::Cancelled`], a query past its statement timeout
//! is [`Error::Timeout`], and every other failure while running a query is
//! [`Error::Query`] with DuckDB's message, including running out of the memory
//! limit.
//! That includes an action the containment forbids inside a SELECT, such as
//! reading another file: DuckDB refuses it with a permission error, and the
//! connector does not reclassify engine errors by their text.
//! Chunks are fetched only once the stream is read, so a failure while fetching
//! any chunk, the first included, is the last item of the stream.

use std::fs::{self, File};
use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ::duckdb::Config;

use crate::capability::{Capabilities, Capability};
use crate::config::{SourceConfig, SourceKind};
use crate::connector::{CancelHandle, Connection, Connector, SqlDialect};
use crate::error::{BoxError, Error, Result};
use crate::ident::SourceId;
use crate::metadata::SourceMetadata;
use crate::stream::{QueryOptions, RecordBatchStream, RowLimitStream};
use crate::watchdog::Watchdog;

mod discover;
mod stream;

use stream::{DuckDbStream, Interrupts, StatementTimer, query_error};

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

/// The memory and thread limits of a DuckDB session.
///
/// Both are set when the database opens, together with the containment settings,
/// and locked with them, so no SQL can change them; see the module documentation.
/// [`Default`] gives [`DEFAULT_MEMORY_LIMIT_BYTES`](Self::DEFAULT_MEMORY_LIMIT_BYTES)
/// and [`DEFAULT_THREADS`](Self::DEFAULT_THREADS).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuckDbLimits {
    /// The most memory DuckDB's buffer manager may hold, in bytes (DuckDB's
    /// `memory_limit`).
    ///
    /// The session has no temporary directory, so DuckDB cannot spill to disk: a
    /// query that needs more memory than this fails with DuckDB's out-of-memory
    /// error, an [`Error::Query`].
    /// DuckDB reads [`u64::MAX`] bytes as no limit at all.
    pub memory_limit_bytes: NonZeroU64,

    /// The most threads DuckDB runs a query on (DuckDB's `threads`).
    pub threads: NonZeroUsize,
}

impl DuckDbLimits {
    /// The default memory limit: 4 GiB, generous because the session cannot spill
    /// to disk, yet fixed so the limit does not depend on the machine (DuckDB's own
    /// default is 80% of the physical memory).
    pub const DEFAULT_MEMORY_LIMIT_BYTES: NonZeroU64 = match NonZeroU64::new(4 << 30) {
        Some(bytes) => bytes,
        None => NonZeroU64::MIN,
    };

    /// The default thread count: 4, fixed so the load a query puts on the machine
    /// does not depend on its core count (DuckDB's own default is one thread per
    /// core).
    pub const DEFAULT_THREADS: NonZeroUsize = match NonZeroUsize::new(4) {
        Some(threads) => threads,
        None => NonZeroUsize::MIN,
    };

    /// The DuckDB settings that apply these limits, as `(name, value)`.
    ///
    /// The memory limit is given in bytes, which DuckDB parses exactly.
    fn settings(self) -> [(&'static str, String); 2] {
        [
            ("memory_limit", format!("{} bytes", self.memory_limit_bytes)),
            ("threads", self.threads.to_string()),
        ]
    }
}

impl Default for DuckDbLimits {
    fn default() -> Self {
        Self {
            memory_limit_bytes: Self::DEFAULT_MEMORY_LIMIT_BYTES,
            threads: Self::DEFAULT_THREADS,
        }
    }
}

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
/// Metadata discovery, query execution, result streaming and cancellation are
/// supported.
/// Writes and multiple catalogs are unsupported by design.
fn duckdb_capabilities() -> Capabilities {
    Capabilities::supporting(&[
        Capability::MetadataDiscovery,
        Capability::QueryExecution,
        Capability::ResultStreaming,
        Capability::Cancellation,
    ])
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

/// Checks what every configuration of a session needs, whatever its kind: a
/// file or DuckDB database kind, no credential and no glob character.
fn check_config(config: &SourceConfig) -> Result<()> {
    config.validate()?;
    let kind = config.kind();
    if !matches!(kind, SourceKind::File | SourceKind::DuckDb) {
        return Err(Error::config(
            "kind",
            format!("the duckdb connector cannot open a {kind} source"),
        ));
    }
    if config.credential().is_some() {
        return Err(Error::config(
            "credential",
            format!("a {kind} source takes no credential"),
        ));
    }
    if config.location().contains(GLOB_CHARACTERS) {
        return Err(Error::config(
            "location",
            format!(
                "a {kind} source path must not hold `*`, `?` or `[`, which DuckDB reads as a pattern"
            ),
        ));
    }
    Ok(())
}

/// One data file of a session, as configured.
#[derive(Debug, Clone)]
struct DataFile {
    /// The location exactly as configured.
    location: String,
    format: Format,
    view: String,
}

/// What a connector opens, before any file is touched.
#[derive(Debug, Clone)]
enum Sources {
    /// One or more data files, in the order given.
    Files(Vec<DataFile>),
    /// The location of one DuckDB database file.
    Database(String),
}

impl Sources {
    /// The locations as configured, separated by `, `, for errors that concern
    /// the whole session.
    fn target(&self) -> String {
        match self {
            Self::Files(files) => files
                .iter()
                .map(|file| file.location.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            Self::Database(location) => location.clone(),
        }
    }
}

/// The DuckDB connector: validated configurations naming one or more data files,
/// or one DuckDB database file, and the limits of the session.
#[derive(Debug, Clone)]
pub struct DuckDbConnector {
    /// The source name of the session: the name of its first configuration.
    source: SourceId,
    sources: Sources,
    limits: DuckDbLimits,
}

impl DuckDbConnector {
    /// This connector with the session opened under `limits` instead of
    /// [`DuckDbLimits::default`].
    #[must_use]
    pub fn with_limits(mut self, limits: DuckDbLimits) -> Self {
        self.limits = limits;
        self
    }

    /// The memory and thread limits every session of this connector opens with.
    pub fn limits(&self) -> DuckDbLimits {
        self.limits
    }
}

impl Connector for DuckDbConnector {
    type Connection = DuckDbConnection;

    const NAME: &'static str = "duckdb";

    /// Accepts one [`SourceKind::File`] or [`SourceKind::DuckDb`] configuration;
    /// the same as [`from_configs`](Self::from_configs) with that one
    /// configuration.
    fn from_config(config: SourceConfig) -> Result<Self> {
        Self::from_configs(vec![config])
    }

    /// Accepts one or more [`SourceKind::File`] configurations, each the path of
    /// a `.csv`, `.parquet` or `.json` file with a plain identifier as its stem
    /// and no two with the same view name, or exactly one [`SourceKind::DuckDb`]
    /// configuration; none takes a credential.
    /// The session opens with [`DuckDbLimits::default`]; use
    /// [`with_limits`](Self::with_limits) to choose others.
    /// See the module documentation.
    ///
    /// Only the paths' text is checked here; the files themselves are opened by
    /// [`connect`](Self::connect).
    fn from_configs(configs: Vec<SourceConfig>) -> Result<Self> {
        let Some(first) = configs.first() else {
            return Err(Error::config(
                "sources",
                "the duckdb connector needs at least one source",
            ));
        };
        let source = SourceId::new(first.name());
        for config in &configs {
            check_config(config)?;
        }

        if configs
            .iter()
            .any(|config| config.kind() == SourceKind::DuckDb)
        {
            if configs.len() > 1 {
                return Err(Error::config(
                    "sources",
                    format!(
                        "a DuckDB database file is opened alone, but {} sources were given",
                        configs.len()
                    ),
                ));
            }
            return Ok(Self {
                source,
                sources: Sources::Database(first.location().to_string()),
                limits: DuckDbLimits::default(),
            });
        }

        let mut files: Vec<DataFile> = Vec::with_capacity(configs.len());
        for config in &configs {
            let location = config.location();
            let path = Path::new(location);
            let format = Format::of(path)?;
            let view = view_name(path)?;
            if let Some(other) = files
                .iter()
                .find(|other| other.view.eq_ignore_ascii_case(&view))
            {
                let name = if other.view == view {
                    format!("the view `{view}`")
                } else {
                    format!(
                        "the views `{}` and `{view}`, which DuckDB treats as one name",
                        other.view
                    )
                };
                return Err(Error::config(
                    "location",
                    format!(
                        "the files `{}` and `{location}` would both be {name}; \
                         rename one of them",
                        other.location
                    ),
                ));
            }
            files.push(DataFile {
                location: location.to_string(),
                format,
                view,
            });
        }
        Ok(Self {
            source,
            sources: Sources::Files(files),
            limits: DuckDbLimits::default(),
        })
    }

    fn capabilities(&self) -> Capabilities {
        duckdb_capabilities()
    }

    /// Checks that every file can be read, then opens the contained DuckDB
    /// session over them.
    ///
    /// A missing, unreadable or unparsable file is [`Error::Connection`] naming
    /// its location as configured; any other failure of the engine is
    /// [`Error::Connection`] naming every location.
    fn connect(&self) -> Result<DuckDbConnection> {
        let session = match &self.sources {
            Sources::Files(files) => Session::Files(
                files
                    .iter()
                    .map(|file| {
                        Ok((
                            readable_file(&file.location)?,
                            file.format,
                            file.view.clone(),
                        ))
                    })
                    .collect::<Result<_>>()?,
            ),
            Sources::Database(location) => Session::Database(readable_file(location)?),
        };
        let target = self.sources.target();
        let db = open_contained(&session, self.limits).map_err(|failure| {
            let failed = match (&self.sources, failure.file) {
                (Sources::Files(files), Some(index)) => {
                    files.get(index).map(|file| file.location.clone())
                }
                _ => None,
            };
            Error::Connection {
                target: failed.unwrap_or_else(|| target.clone()),
                message: format!("{}: {}", failure.step, failure.error),
                source: Some(Box::new(failure.error)),
            }
        })?;
        Ok(DuckDbConnection {
            db,
            source: self.source.clone(),
            target,
            cancel_requested: Arc::new(AtomicBool::new(false)),
        })
    }
}

/// What a contained session opens, with every path already canonical.
#[derive(Debug)]
enum Session {
    /// Data files as `(canonical path, format, view name)`, in the order given.
    Files(Vec<(String, Format, String)>),
    /// The canonical path of one DuckDB database file.
    Database(String),
}

/// The step of [`open_contained`] that failed.
#[derive(Debug)]
struct OpenFailure {
    /// The index of the data file the step was reading, if it read one.
    file: Option<usize>,
    /// What the step was doing.
    step: &'static str,
    /// DuckDB's error.
    error: ::duckdb::Error,
}

/// Opens the contained DuckDB session of `session` under `limits`, following the
/// steps of the module documentation.
fn open_contained(
    session: &Session,
    limits: DuckDbLimits,
) -> std::result::Result<::duckdb::Connection, OpenFailure> {
    let fail = |step: &'static str| {
        move |error: ::duckdb::Error| OpenFailure {
            file: None,
            step,
            error,
        }
    };
    let config = OPEN_SETTINGS
        .into_iter()
        .try_fold(Config::default(), |config, (name, value)| {
            config.with(name, value)
        })
        .and_then(|config| {
            limits
                .settings()
                .into_iter()
                .try_fold(config, |config, (name, value)| config.with(name, value))
        })
        .map_err(fail("cannot configure DuckDB"))?;

    let (db, allowed) = match session {
        Session::Files(files) => {
            let db = ::duckdb::Connection::open_in_memory_with_flags(config)
                .map_err(fail("cannot open DuckDB"))?;
            (db, files.iter().map(|(path, _, _)| path.as_str()).collect())
        }
        Session::Database(path) => {
            let config = config
                .access_mode(::duckdb::AccessMode::ReadOnly)
                .map_err(fail("cannot configure DuckDB"))?;
            let db = ::duckdb::Connection::open_with_flags(path, config)
                .map_err(fail("cannot open the database file"))?;
            (db, vec![path.as_str()])
        }
    };

    let allowed: Vec<String> = allowed.into_iter().map(string_literal).collect();
    db.execute_batch(&format!("SET allowed_paths = [{}]", allowed.join(", ")))
        .map_err(fail("cannot allow the files"))?;
    if let Session::Files(files) = session {
        for (index, (path, format, view)) in files.iter().enumerate() {
            let sql = format!(
                "CREATE VIEW \"{view}\" AS SELECT * FROM {}({})",
                format.reader(),
                string_literal(path)
            );
            db.execute_batch(&sql).map_err(|error| OpenFailure {
                file: Some(index),
                step: "cannot read the file",
                error,
            })?;
        }
    }
    for (step, sql) in [
        (
            "cannot disable external access",
            "SET enable_external_access = false",
        ),
        (
            "cannot lock the configuration",
            "SET lock_configuration = true",
        ),
    ] {
        db.execute_batch(sql).map_err(fail(step))?;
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

/// An open, contained DuckDB session over data files or a database file.
#[derive(Debug)]
pub struct DuckDbConnection {
    db: ::duckdb::Connection,
    source: SourceId,
    /// Every location as configured, for metadata errors.
    target: String,
    /// Set by the cancel handle, cleared when `execute` starts a query.
    cancel_requested: Arc<AtomicBool>,
}

impl Connection for DuckDbConnection {
    fn capabilities(&self) -> Capabilities {
        duckdb_capabilities()
    }

    /// Lists the user tables and views of the session with their columns and
    /// DuckDB types; see the module documentation.
    ///
    /// Failures are [`Error::Metadata`].
    fn discover(&self) -> Result<SourceMetadata> {
        discover::discover(&self.db, &self.source, &self.target)
    }

    /// Runs one SELECT statement and streams its rows.
    ///
    /// SQL holding more than one statement, or a statement that is not a SELECT,
    /// is refused with [`Error::ReadOnly`] before anything runs.
    /// A query cancelled through [`cancel_handle`](Self::cancel_handle) is
    /// [`Error::Cancelled`], a query that runs past
    /// [`QueryOptions::statement_timeout`] is [`Error::Timeout`], and other
    /// failures are [`Error::Query`].
    /// A result cut off by [`QueryOptions::max_rows`] ends with
    /// [`Error::RowLimit`]; see the module documentation on limits.
    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        self.cancel_requested.store(false, Ordering::SeqCst);
        let timer = options
            .statement_timeout
            .map(|timeout| {
                let interrupt = self.db.interrupt_handle();
                Watchdog::arm(timeout, move || interrupt.interrupt())
                    .map(|watchdog| StatementTimer::new(watchdog, timeout))
            })
            .transpose()?;
        let interrupts = Interrupts::new(Arc::clone(&self.cancel_requested), timer);
        ensure_single_select(&self.db, sql).map_err(|error| interrupts.explain(error))?;
        interrupts.check()?;
        let statement = self
            .db
            .prepare(sql)
            .map_err(|error| interrupts.running_error(error))?;
        interrupts.check()?;
        let stream = DuckDbStream::start(statement, options, interrupts)?;
        Ok(match options.max_rows {
            Some(max_rows) => Box::new(RowLimitStream::new(stream, max_rows)),
            None => Box::new(stream),
        })
    }

    /// Judges `sql` with DuckDB's parser as [`execute`](Self::execute) does
    /// before anything is prepared: more than one statement, no statement or
    /// a statement that is not a SELECT is [`Error::ReadOnly`], and a syntax
    /// error is [`Error::Query`].
    /// Nothing is prepared or run, and no file is read.
    /// A parse interrupted by the cancel handle is [`Error::Cancelled`].
    fn check_statement(&self, sql: &str) -> Result<()> {
        self.cancel_requested.store(false, Ordering::SeqCst);
        let interrupts = Interrupts::new(Arc::clone(&self.cancel_requested), None);
        ensure_single_select(&self.db, sql).map_err(|error| interrupts.explain(error))
    }

    /// A handle that requests cancellation and interrupts the query DuckDB is
    /// running on this connection; see the module documentation.
    fn cancel_handle(&self) -> Result<CancelHandle> {
        let requested = Arc::clone(&self.cancel_requested);
        let interrupt = self.db.interrupt_handle();
        Ok(CancelHandle::new(move || {
            requested.store(true, Ordering::SeqCst);
            interrupt.interrupt();
        }))
    }

    /// [`SqlDialect::DuckDb`].
    fn dialect(&self) -> SqlDialect {
        SqlDialect::DuckDb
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
        open_contained(
            &Session::Files(vec![(data("users.csv"), Format::Csv, "users".to_string())]),
            DuckDbLimits::default(),
        )
        .unwrap()
    }

    /// A scratch copy of the DuckDB database fixture in `dir`, and the contained
    /// session over it, exactly as `connect` opens it.
    fn database(dir: &Path) -> (String, ::duckdb::Connection) {
        let copy = dir.join("warehouse.duckdb");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/warehouse.duckdb"),
            &copy,
        )
        .unwrap();
        let path = readable_file(copy.to_str().unwrap()).unwrap();
        let db = open_contained(&Session::Database(path.clone()), DuckDbLimits::default()).unwrap();
        (path, db)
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

    /// The names in `dir`, sorted.
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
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

    /// Asserts that DuckDB refused `sql` with a message containing `expected`.
    fn refused_with(db: &::duckdb::Connection, sql: &str, expected: &str) {
        let message = refused(db, sql);
        assert!(message.contains(expected), "{sql}: {message}");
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

    /// Every containment setting and session limit with a value that would
    /// loosen it.
    fn loosening_settings(allowed: &[&Path], dir: &Path) -> Vec<(&'static str, String)> {
        let dir_literal = string_literal(dir.to_str().unwrap());
        vec![
            ("enable_external_access", "true".to_string()),
            ("lock_configuration", "false".to_string()),
            ("allowed_paths", string_list(allowed)),
            ("allowed_directories", string_list(&[Path::new("/")])),
            ("autoinstall_known_extensions", "true".to_string()),
            ("autoload_known_extensions", "true".to_string()),
            ("allow_community_extensions", "true".to_string()),
            ("allow_persistent_secrets", "true".to_string()),
            ("extension_directory", dir_literal.clone()),
            ("temp_directory", dir_literal),
            ("memory_limit", "'1TB'".to_string()),
            ("threads", "64".to_string()),
        ]
    }

    /// Asserts that DuckDB refuses to set or reset every setting of `loosen`
    /// because the configuration is locked, and that none changed.
    fn assert_settings_locked(db: &::duckdb::Connection, loosen: &[(&str, String)]) {
        let before: Vec<String> = loosen.iter().map(|(name, _)| setting(db, name)).collect();
        for (name, value) in loosen {
            for sql in [
                format!("SET {name} = {value}"),
                format!("SET GLOBAL {name} = {value}"),
                format!("SET SESSION {name} = {value}"),
                format!("RESET {name}"),
                format!("RESET GLOBAL {name}"),
            ] {
                refused_with(db, &sql, "the configuration has been locked");
            }
        }
        let after: Vec<String> = loosen.iter().map(|(name, _)| setting(db, name)).collect();
        assert_eq!(after, before);
        assert_eq!(setting(db, "enable_external_access"), "false");
        assert_eq!(setting(db, "lock_configuration"), "true");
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

    /// The engine alone does not stop a `COPY` over a given data file when no
    /// temporary file is used, because the file is an allowed path; only the
    /// read-only check of `execute` does.
    /// Asserted on a scratch copy so the module documentation stays true.
    #[test]
    fn engine_does_not_refuse_copy_over_a_given_file() {
        let dir = scratch("copy-over");
        let copy = dir.join("users.csv");
        fs::copy(data("users.csv"), &copy).unwrap();
        let path = readable_file(copy.to_str().unwrap()).unwrap();
        let before = fs::read(&copy).unwrap();
        let db = open_contained(
            &Session::Files(vec![(path.clone(), Format::Csv, "users".to_string())]),
            DuckDbLimits::default(),
        )
        .unwrap();

        // With DuckDB's default temporary file, the write is refused.
        refused_by_file_access(
            &db,
            &format!("COPY (SELECT 1 AS a) TO {}", string_literal(&path)),
        );
        assert_eq!(fs::read(&copy).unwrap(), before);

        db.execute_batch(&format!(
            "COPY (SELECT 1 AS a) TO {} (USE_TMP_FILE false)",
            string_literal(&path)
        ))
        .unwrap();
        assert_ne!(fs::read(&copy).unwrap(), before);
    }

    #[test]
    fn engine_refuses_copy_and_export_on_a_database() {
        let dir = scratch("database-copy");
        let (path, db) = database(&dir);
        let before = fs::read(&path).unwrap();
        let csv = dir.join("out.csv");
        let parquet = dir.join("orders.parquet");
        let export = dir.join("export");

        for sql in [
            format!(
                "COPY (SELECT 1 AS a) TO {}",
                string_literal(csv.to_str().unwrap())
            ),
            format!(
                "COPY orders TO {} (FORMAT parquet)",
                string_literal(parquet.to_str().unwrap())
            ),
            format!(
                "EXPORT DATABASE {}",
                string_literal(export.to_str().unwrap())
            ),
        ] {
            refused_by_file_access(&db, &sql);
        }
        // The database file and its log names are allowed paths, but DuckDB
        // refuses to copy over a file of an attached database.
        for target in [
            path.clone(),
            format!("{path}.wal"),
            format!("{path}.wal.checkpoint"),
            format!("{path}.wal.recovery"),
        ] {
            for options in ["", " (USE_TMP_FILE false)"] {
                refused_with(
                    &db,
                    &format!(
                        "COPY (SELECT 1 AS a) TO {}{options}",
                        string_literal(&target)
                    ),
                    "the file belongs to an attached database",
                );
            }
        }

        drop(db);
        assert_eq!(entries(&dir), ["warehouse.duckdb"]);
        assert_eq!(fs::read(&path).unwrap(), before);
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
    fn engine_refuses_attach_on_a_database() {
        let dir = scratch("database-attach");
        let other = dir.join("other.duckdb");
        {
            let writer = ::duckdb::Connection::open(&other).unwrap();
            writer
                .execute_batch("CREATE TABLE hidden AS SELECT 42 AS answer")
                .unwrap();
        }
        let other_before = fs::read(&other).unwrap();
        let fresh = dir.join("fresh.duckdb");
        let (path, db) = database(&dir);
        let before = fs::read(&path).unwrap();

        for sql in [
            format!(
                "ATTACH {} AS other (READ_ONLY)",
                string_literal(other.to_str().unwrap())
            ),
            format!(
                "ATTACH {} AS fresh",
                string_literal(fresh.to_str().unwrap())
            ),
        ] {
            refused_by_file_access(&db, &sql);
        }
        // A read-only database refuses even an in-memory one.
        refused_with(&db, "ATTACH ':memory:' AS scratchpad", "read-only mode");

        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM duckdb_databases() WHERE NOT internal"
            ),
            1
        );
        drop(db);
        assert_eq!(fs::read(&other).unwrap(), other_before);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(entries(&dir), ["other.duckdb", "warehouse.duckdb"]);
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
    fn engine_refuses_install_and_load_on_a_database() {
        let dir = scratch("database-extensions");
        let fake = dir.join("fake.duckdb_extension");
        fs::write(&fake, b"not an extension").unwrap();
        let (path, db) = database(&dir);
        let before = fs::read(&path).unwrap();

        for sql in ["INSTALL httpfs", "INSTALL icu", "FORCE INSTALL httpfs"] {
            refused_by_file_access(&db, sql);
        }
        for sql in [
            "LOAD httpfs".to_string(),
            "LOAD icu".to_string(),
            format!("LOAD {}", string_literal(fake.to_str().unwrap())),
        ] {
            refused_with(
                &db,
                &sql,
                "Loading external extensions is disabled through configuration",
            );
        }

        assert_eq!(setting(&db, "extension_directory"), "/dev/null");
        assert_eq!(
            count(
                &db,
                "SELECT count(*) FROM duckdb_functions() WHERE function_name = 'icu_sort_key'"
            ),
            0
        );
        refused(&db, "SELECT current_setting('s3_region')");
        drop(db);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(entries(&dir), ["fake.duckdb_extension", "warehouse.duckdb"]);
    }

    #[test]
    fn engine_refuses_set_and_reset() {
        let db = contained();
        let users = data("users.csv");
        let payments = data("payments.csv");
        let dir = scratch("settings");

        assert_settings_locked(
            &db,
            &loosening_settings(&[Path::new(&users), Path::new(&payments)], &dir),
        );
        assert_eq!(setting(&db, "allowed_paths"), format!("[{users}]"));

        // The forbidden read still fails, and nothing was written.
        refused_by_file_access(
            &db,
            &format!("SELECT * FROM read_csv({})", string_literal(&payments)),
        );
        assert_eq!(entries(&dir), Vec::<String>::new());
    }

    #[test]
    fn engine_refuses_set_and_reset_on_a_database() {
        let dir = scratch("database-settings");
        let neighbour = dir.join("payments.csv");
        fs::copy(data("payments.csv"), &neighbour).unwrap();
        let (path, db) = database(&dir);
        let before = fs::read(&path).unwrap();

        assert_settings_locked(
            &db,
            &loosening_settings(&[Path::new(&path), &neighbour], &dir),
        );
        assert_eq!(setting(&db, "access_mode"), "read_only");
        refused_with(
            &db,
            "SET access_mode = 'read_write'",
            "the configuration has been locked",
        );

        refused_by_file_access(
            &db,
            &format!(
                "SELECT * FROM read_csv({})",
                string_literal(neighbour.to_str().unwrap())
            ),
        );
        drop(db);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(entries(&dir), ["payments.csv", "warehouse.duckdb"]);
    }

    /// The limits reach the engine exactly as configured, before the lock.
    #[test]
    fn engine_applies_the_limits_exactly() {
        let dir = scratch("database-limits");
        let copy = dir.join("warehouse.duckdb");
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/warehouse.duckdb"),
            &copy,
        )
        .unwrap();
        let path = readable_file(copy.to_str().unwrap()).unwrap();
        // 1000 bytes is no multiple of a binary unit, so DuckDB prints it as it
        // is: the value reached the engine to the byte.
        // A database file needs no view, so such a small limit still opens it,
        // but no query fits in it, so the limit is read from DuckDB's
        // out-of-memory error, which names it.
        let limits = DuckDbLimits {
            memory_limit_bytes: NonZeroU64::new(1000).unwrap(),
            threads: NonZeroUsize::new(3).unwrap(),
        };
        assert_eq!(limits.settings()[0].1, "1000 bytes");
        let db = open_contained(&Session::Database(path), limits).unwrap();
        let message = refused(&db, "SELECT current_setting('memory_limit')");
        assert!(
            message.contains("Out of Memory Error") && message.contains("/1000 bytes used)"),
            "{message}"
        );

        // 1.5 GiB in bytes, which DuckDB prints exactly, on data files.
        let limits = DuckDbLimits {
            memory_limit_bytes: NonZeroU64::new(1_610_612_736).unwrap(),
            threads: NonZeroUsize::new(5).unwrap(),
        };
        assert_eq!(limits.settings()[0].1, "1610612736 bytes");
        let db = open_contained(
            &Session::Files(vec![(data("users.csv"), Format::Csv, "users".to_string())]),
            limits,
        )
        .unwrap();
        assert_eq!(setting(&db, "memory_limit"), "1.5 GiB");
        assert_eq!(setting(&db, "threads"), "5");
        assert_eq!(setting(&db, "lock_configuration"), "true");
    }

    #[test]
    fn engine_refuses_writes_on_a_database() {
        let dir = scratch("database-writes");
        let (path, db) = database(&dir);
        let before = fs::read(&path).unwrap();

        for sql in [
            "CREATE TABLE probe (a INTEGER)",
            "CREATE TABLE probe AS SELECT * FROM orders",
            "CREATE VIEW probe AS SELECT 1 AS a",
            "CREATE SCHEMA probe",
            "INSERT INTO orders VALUES (1, 'Mallory', 1.0, DATE '2026-01-01', true)",
            "UPDATE orders SET customer = 'Mallory'",
            "DELETE FROM orders",
            "DROP VIEW shipped_orders",
            "DROP TABLE orders",
            "ALTER TABLE orders ADD COLUMN probe INTEGER",
        ] {
            refused_with(&db, sql, "read-only mode");
        }
        // Checkpointing a read-only database writes nothing.
        db.execute_batch("CHECKPOINT").unwrap();

        assert_eq!(count(&db, "SELECT count(*) FROM orders"), 6);
        assert_eq!(count(&db, "SELECT count(*) FROM shipped_orders"), 4);
        drop(db);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(entries(&dir), ["warehouse.duckdb"]);
    }
}
