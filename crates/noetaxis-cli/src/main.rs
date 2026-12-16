//! The `noetaxis` command-line interface.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

mod limits;
mod query;
mod render;
mod source;

use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use limits::Limits;
use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    Connection, Connector, Engine, QueryOptions, RouteDecision, SourceConfig, SourceMetadata,
};

/// Understand a dataset before querying it.
#[derive(Debug, Parser)]
#[command(name = "noetaxis", version, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print every table and view of a source with its columns and constraints.
    ///
    /// PATH is a SQLite database, a DuckDB database file, a CSV, Parquet or JSON
    /// file, or a PostgreSQL database URL.
    /// A database is recognized by its content whatever its extension, and a data
    /// file by its extension (.csv, .parquet or .json, in any case).
    /// SQLite databases run on SQLite; DuckDB database files and data files run on
    /// embedded DuckDB, where a data file is one view named by its file stem.
    ///
    /// A postgres:// or postgresql:// URL, such as
    /// postgres://reader@db.example.com:5432/shop?sslmode=verify-full, runs natively
    /// on that PostgreSQL server and lists every schema but the system ones.
    /// sslmode is disable, require or verify-full (the default), and sslrootcert
    /// is the PEM file of the certificate authorities trusted in verify-full.
    /// The password comes from the URL, percent-encoded in its userinfo or in its
    /// password parameter, or else from the PGPASSWORD environment variable, and is
    /// never printed: output and messages name the source by its host, port and
    /// database only.
    ///
    /// The source is opened read-only and is never modified.
    Schema {
        /// Path of the source: a SQLite or DuckDB database, or a CSV, Parquet or
        /// JSON file; or a postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH")]
        source: String,
    },
    /// Run one read-only SQL query on one or more sources and print its rows.
    ///
    /// Each PATH is a source: a SQLite database, a DuckDB database file, a CSV,
    /// Parquet or JSON file, or a PostgreSQL database URL.
    /// A database is recognized by its content whatever its extension, and a data
    /// file by its extension (.csv, .parquet or .json, in any case).
    /// A SQLite database runs on SQLite, a DuckDB database file or one or more
    /// data files run on embedded DuckDB, and a postgres:// or postgresql:// URL
    /// runs natively on that PostgreSQL server.
    /// Several data files are queried together, each as a view named by its file
    /// stem, so data/users.csv and data/payments.csv are the views users and
    /// payments.
    /// A stem must start with an ASCII letter or _ and hold only ASCII letters,
    /// digits and _, and two files whose stems differ only in case are refused.
    /// A database is queried alone: a database together with any other source,
    /// such as a SQLite database with a CSV file, is refused, and so is a
    /// postgres:// URL together with a local file, because cross-source execution
    /// is out of scope until Phase 8.
    /// With --route, the command prints which engine would run the query, on which
    /// sources and why, and exits without running it, so it never connects to a
    /// PostgreSQL server.
    ///
    /// A PostgreSQL URL, such as
    /// postgres://reader@db.example.com:5432/shop?sslmode=verify-full, takes
    /// sslmode disable, require or verify-full (the default), and sslrootcert, the
    /// PEM file of the certificate authorities trusted in verify-full.
    /// The password comes from the URL, percent-encoded in its userinfo or in its
    /// password parameter, or else from the PGPASSWORD environment variable, and is
    /// never printed: output and messages name the source by its host, port and
    /// database only.
    ///
    /// Every source is opened read-only and is never modified.
    /// Write statements, such as INSERT, UPDATE, DELETE or CREATE TABLE, are
    /// refused with an error, and so is SQL holding more than one statement.
    /// On PostgreSQL every query also runs in a read-only transaction, so a write
    /// the server performs for it, such as through a function, is refused too.
    ///
    /// The output is a header line with the column names verbatim, then one line
    /// per row, with fields separated by a tab.
    /// NULL prints as a bare NULL, integers bare, reals with a fractional part
    /// (1.0) or an exponent (1e300, 1e-7) and infinities as 9.0e+999 and
    /// -9.0e+999, text as a single-quoted SQL string with embedded quotes doubled
    /// ('' is the empty string), and blobs as x'<lowercase hex>'.
    /// Booleans print as a bare true or false, and dates as a bare YYYY-MM-DD.
    /// A SQLite column declared REAL, FLOAT, DOUBLE, DECIMAL or NUMERIC prints as
    /// reals, so an integral value stored as an integer prints as 12.0.
    /// A PostgreSQL numeric prints bare with every digit of its scale (49.90), or
    /// NaN, Infinity or -Infinity; a real NaN prints as NaN.
    /// Times print as HH:MM:SS, with .ffffff when the microseconds are not zero,
    /// timestamps as YYYY-MM-DDTHH:MM:SS[.ffffff], with a final Z for a
    /// timestamptz, which prints the instant in UTC, and intervals in ISO 8601
    /// form as PostgreSQL's iso_8601 style writes them, such as P1Y2M3DT4H5M6.789S.
    /// A uuid, json, jsonb or enum value prints as text, and an array as
    /// [a, b, ...] with each element printed by these same rules.
    /// A column whose values mix types fails with an error that suggests a CAST,
    /// and a column of any other type fails with an error naming the column.
    /// Control characters in text, such as a tab or a newline, are written as
    /// SQLite char() calls joined with ||, so 'a'||char(10)||'b' is a, a newline
    /// and b, and no field ever holds a tab or a line break.
    /// In the header, a backslash, tab, newline or carriage return in a column name
    /// is shown as \\, \t, \n or \r, and any other control character as \u{hex}.
    /// Rows are printed as they are read, batch by batch.
    /// If the reader closes the output early, as `| head` does, the query stops
    /// and the command exits successfully.
    ///
    /// The limits below bound the rows, the time and, on embedded DuckDB, the
    /// memory and threads of the query.
    /// A limit that is hit is never silent: the rows printed before it stay on
    /// stdout, the limit is reported on stderr, and the command exits with its own
    /// status, listed below.
    /// The DuckDB limits are refused for a query that runs on SQLite or
    /// PostgreSQL; with --route every limit is accepted and ignored.
    #[command(after_long_help = EXIT_STATUS_HELP)]
    Query {
        /// Print the engine, the sources and the reason of the routing decision,
        /// without running the query.
        #[arg(long)]
        route: bool,
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        /// The SQL query to run.
        #[arg(value_name = "SQL", required = true)]
        sql: String,
        #[command(flatten)]
        limits: Limits,
    },
}

/// The exit statuses of `noetaxis query`, as its long help lists them.
const EXIT_STATUS_HELP: &str = "\
Exit status:
  0  The query ran and printed every row of its result, or --route printed the
     routing decision, or the reader closed the output early.
  1  An error, such as a source that cannot be read, a refused statement or a
     failed query; one error line is written to stderr.
  2  A usage error, such as an unknown flag or an invalid flag value; nothing is
     opened.
  3  The row limit of --max-rows was reached: stdout holds the header and exactly
     that many rows, and the result was cut off.
  4  The statement timeout of --statement-timeout-ms was exceeded and the query
     was stopped.";

/// The exit status of a query cut off by its row limit.
const EXIT_ROW_LIMIT: u8 = 3;

/// The exit status of a query stopped by its statement timeout.
const EXIT_TIMEOUT: u8 = 4;

/// Why a command failed.
#[derive(Debug)]
enum Failure {
    /// The core reported an error, such as a missing or non-SQLite file.
    Core(noetaxis_core::Error),
    /// The output could not be written, such as a closed pipe.
    Output(io::Error),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => write!(f, "{error}"),
            Self::Output(error) => write!(f, "cannot write to stdout: {error}"),
        }
    }
}

impl From<noetaxis_core::Error> for Failure {
    fn from(error: noetaxis_core::Error) -> Self {
        Self::Core(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

fn main() -> ExitCode {
    // `parse` handles `--help` and `--version` itself and exits on invalid arguments.
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader closed stdout, as `noetaxis query ... | head` does once it has
        // its lines. That is the reader being done, not a failure: the query has
        // already stopped, because returning dropped its stream.
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        // The rows the limit allows are already on stdout; the notice says they
        // are not the whole result.
        Err(Failure::Core(error @ noetaxis_core::Error::RowLimit { .. })) => {
            let _ = writeln!(
                io::stderr().lock(),
                "error: {error}\nhint: raise --max-rows or leave it out to print every row"
            );
            ExitCode::from(EXIT_ROW_LIMIT)
        }
        Err(Failure::Core(error @ noetaxis_core::Error::Timeout { .. })) => {
            let _ = writeln!(io::stderr().lock(), "error: {error}");
            ExitCode::from(EXIT_TIMEOUT)
        }
        Err(failure) => {
            // Nothing is left to report to if stderr itself is gone.
            let _ = writeln!(io::stderr().lock(), "error: {failure}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Failure> {
    match command {
        Command::Schema { source } => {
            let (decision, configs) = plan(std::slice::from_ref(&source))?;
            let metadata = match decision.engine() {
                Engine::Sqlite => discover(SqliteConnector::from_configs(configs)?)?,
                Engine::DuckDb => discover(DuckDbConnector::from_configs(configs)?)?,
                Engine::Postgres => {
                    discover(postgres_connector(std::slice::from_ref(&source), &configs)?)?
                }
            };
            let mut stdout = io::stdout().lock();
            write!(stdout, "{}", render::render(&metadata))?;
            stdout.flush()?;
            Ok(())
        }
        Command::Query {
            route,
            limits,
            sources,
            sql,
        } => {
            let (decision, configs) = plan(&sources)?;
            let mut stdout = io::stdout().lock();
            if route {
                writeln!(stdout, "{decision}")?;
                stdout.flush()?;
                return Ok(());
            }
            let engine = decision.engine();
            if let Some(flag) = limits.duckdb_flag()
                && engine != Engine::DuckDb
            {
                return Err(noetaxis_core::Error::config(
                    flag,
                    format!(
                        "applies only to sources that run on embedded DuckDB, \
                         and this query runs on {engine}"
                    ),
                )
                .into());
            }
            let options = limits.query_options();
            match engine {
                Engine::Sqlite => print_query(
                    SqliteConnector::from_configs(configs)?,
                    &sql,
                    &options,
                    &mut stdout,
                ),
                Engine::DuckDb => print_query(
                    DuckDbConnector::from_configs(configs)?
                        .with_limits(limits.duckdb_limits().unwrap_or_default()),
                    &sql,
                    &options,
                    &mut stdout,
                ),
                Engine::Postgres => print_query(
                    postgres_connector(&sources, &configs)?,
                    &sql,
                    &options,
                    &mut stdout,
                ),
            }
        }
    }
}

/// Detects the kind of every source and decides which engine reads them.
///
/// A source that cannot be detected and a target the router refuses are errors,
/// returned before any connector is built.
fn plan(sources: &[String]) -> noetaxis_core::Result<(RouteDecision, Vec<SourceConfig>)> {
    let configs = sources
        .iter()
        .map(|source| source::detect(source))
        .collect::<noetaxis_core::Result<Vec<_>>>()?;
    let decision = noetaxis_core::route(&configs)?;
    Ok((decision, configs))
}

/// The PostgreSQL connector of the one source the router sends to PostgreSQL.
///
/// It is named by the detected configuration, which keeps only the scheme, the
/// host and the path of the URL, and it connects with the URL exactly as given,
/// so the password of its userinfo or its `password` parameter, or else
/// `PGPASSWORD`, is used without ever being part of a name or a message.
fn postgres_connector(
    sources: &[String],
    configs: &[SourceConfig],
) -> noetaxis_core::Result<PostgresConnector> {
    match (sources, configs) {
        ([url], [config]) => PostgresConnector::from_url(config.name(), url),
        _ => Err(noetaxis_core::Error::config(
            "sources",
            "PostgreSQL reads exactly one source, a postgres:// or postgresql:// URL",
        )),
    }
}

/// Discovers the metadata of the source through the connector interface alone.
fn discover<C: Connector>(connector: C) -> noetaxis_core::Result<SourceMetadata> {
    connector.connect()?.discover()
}

/// Runs `sql` with `options` through the connector interface alone and writes
/// its result to `out`.
///
/// The header is written only once the query has started, so a refused or failing
/// query writes nothing; then each batch is written as the stream yields it.
/// When the stream ends with the row limit or the statement timeout, the rows
/// already written are flushed before the error is returned, so they reach the
/// reader ahead of the notice on stderr; a failed flush, such as a closed pipe,
/// does not hide the limit.
fn print_query<C: Connector>(
    connector: C,
    sql: &str,
    options: &QueryOptions,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut connection = connector.connect()?;
    let stream = connection.execute(sql, options)?;
    out.write_all(query::header(&stream.schema()).as_bytes())?;
    for batch in stream {
        let batch = match batch {
            Ok(batch) => batch,
            Err(
                error @ (noetaxis_core::Error::RowLimit { .. }
                | noetaxis_core::Error::Timeout { .. }),
            ) => {
                let _ = out.flush();
                return Err(error.into());
            }
            Err(error) => return Err(error.into()),
        };
        out.write_all(query::rows(&batch)?.as_bytes())?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn help_names_the_binary_and_both_commands() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("noetaxis"));
        assert!(help.contains("--version"));
        assert!(help.contains("schema"));
        assert!(help.contains("query"));
    }

    fn parse(args: &[&str]) -> Command {
        match Cli::try_parse_from(args) {
            Ok(cli) => cli.command,
            Err(error) => panic!("{args:?} did not parse: {error}"),
        }
    }

    #[test]
    fn schema_takes_a_path() {
        match parse(&["noetaxis", "schema", "data/Customer ID.db"]) {
            Command::Schema { source } => assert_eq!(source, "data/Customer ID.db"),
            other => panic!("parsed as another command: {other:?}"),
        }
        assert!(Cli::try_parse_from(["noetaxis", "schema"]).is_err());
        assert!(Cli::try_parse_from(["noetaxis", "schema", "a.csv", "b.csv"]).is_err());
    }

    #[test]
    fn query_takes_a_path_and_sql() {
        match parse(&[
            "noetaxis",
            "query",
            "data/Customer ID.db",
            "SELECT \"Customer ID\" FROM Customers",
        ]) {
            Command::Query {
                route,
                limits,
                sources,
                sql,
            } => {
                assert!(!route);
                assert_eq!(limits.query_options(), QueryOptions::default());
                assert_eq!(limits.duckdb_limits(), None);
                assert_eq!(sources, ["data/Customer ID.db"]);
                assert_eq!(sql, "SELECT \"Customer ID\" FROM Customers");
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        assert!(Cli::try_parse_from(["noetaxis", "query", "data/shop.db"]).is_err());
        assert!(Cli::try_parse_from(["noetaxis", "query"]).is_err());
    }

    #[test]
    fn query_takes_several_paths_before_the_sql() {
        match parse(&["noetaxis", "query", "a.csv", "b.csv", "SELECT 1"]) {
            Command::Query {
                route,
                limits: _,
                sources,
                sql,
            } => {
                assert!(!route);
                assert_eq!(sources, ["a.csv", "b.csv"]);
                assert_eq!(sql, "SELECT 1");
            }
            other => panic!("parsed as another command: {other:?}"),
        }
    }

    #[test]
    fn query_route_is_a_flag() {
        match parse(&["noetaxis", "query", "--route", "a.csv", "b.csv", "SELECT 1"]) {
            Command::Query {
                route,
                limits: _,
                sources,
                sql,
            } => {
                assert!(route);
                assert_eq!(sources, ["a.csv", "b.csv"]);
                assert_eq!(sql, "SELECT 1");
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        assert!(Cli::try_parse_from(["noetaxis", "query", "--route", "a.csv"]).is_err());
    }

    #[test]
    fn query_takes_the_limit_flags_before_the_paths() {
        match parse(&[
            "noetaxis",
            "query",
            "--max-batch-rows",
            "2",
            "--max-rows",
            "3",
            "--statement-timeout-ms",
            "200",
            "--duckdb-memory-limit",
            "512MiB",
            "--duckdb-threads",
            "2",
            "a.csv",
            "b.csv",
            "SELECT 1",
        ]) {
            Command::Query {
                route,
                limits,
                sources,
                sql,
            } => {
                assert!(!route);
                let options = limits.query_options();
                assert_eq!(options.max_batch_rows.get(), 2);
                assert_eq!(options.max_rows.map(std::num::NonZeroUsize::get), Some(3));
                assert_eq!(
                    options.statement_timeout,
                    Some(std::time::Duration::from_millis(200))
                );
                let duckdb = limits.duckdb_limits().unwrap();
                assert_eq!(duckdb.memory_limit_bytes.get(), 512 << 20);
                assert_eq!(duckdb.threads.get(), 2);
                assert_eq!(sources, ["a.csv", "b.csv"]);
                assert_eq!(sql, "SELECT 1");
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        let error =
            Cli::try_parse_from(["noetaxis", "query", "--max-rows", "0", "a.csv", "SELECT 1"])
                .unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn help_describes_sources_names_and_route() {
        let mut command = Cli::command();
        let query = command
            .find_subcommand_mut("query")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in [
            "<PATH>",
            "<SQL>",
            "read-only",
            "--route",
            "DuckDB",
            "CSV",
            "Parquet",
            "JSON",
            "file stem",
            "Phase 8",
            "postgres://",
            "postgresql://",
            "sslmode",
            "sslrootcert",
            "PGPASSWORD",
            "never printed",
            "--max-batch-rows <N>",
            "[default: 8192]",
            "a query that succeeds prints the same rows at any N",
            "On SQLite, though, a column's type comes from the first batch",
            "--max-rows <N>",
            "--statement-timeout-ms <MS>",
            "milliseconds",
            "On SQLite and DuckDB the time counts from the start of the query",
            "On PostgreSQL the server times each fetch of --max-batch-rows rows on its own",
            "--duckdb-memory-limit <SIZE>",
            "4GiB by default",
            "--duckdb-threads <N>",
            "4 by default",
            "Refused for SQLite and PostgreSQL sources",
            "Exit status:",
            "0  The query ran",
            "1  An error",
            "2  A usage error",
            "3  The row limit of --max-rows was reached",
            "4  The statement timeout of --statement-timeout-ms was exceeded",
        ] {
            assert!(query.contains(text), "query help lacks {text:?}:\n{query}");
        }
        let schema = command
            .find_subcommand_mut("schema")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in [
            "<PATH>",
            "read-only",
            "DuckDB",
            "CSV",
            "Parquet",
            "JSON",
            "postgres://",
            "postgresql://",
            "sslmode",
            "sslrootcert",
            "PGPASSWORD",
            "never printed",
        ] {
            assert!(
                schema.contains(text),
                "schema help lacks {text:?}:\n{schema}"
            );
        }
    }
}
