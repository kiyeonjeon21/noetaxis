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

mod query;
mod render;
mod source;

use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use noetaxis_core::duckdb::DuckDbConnector;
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
    /// PATH is a SQLite database, a DuckDB database file, or a CSV, Parquet or
    /// JSON file.
    /// A database is recognized by its content whatever its extension, and a data
    /// file by its extension (.csv, .parquet or .json, in any case).
    /// SQLite databases run on SQLite; DuckDB database files and data files run on
    /// embedded DuckDB, where a data file is one view named by its file stem.
    ///
    /// The source is opened read-only and is never modified.
    Schema {
        /// Path of the source: a SQLite or DuckDB database, or a CSV, Parquet or
        /// JSON file.
        #[arg(value_name = "PATH")]
        source: String,
    },
    /// Run one read-only SQL query on one or more sources and print its rows.
    ///
    /// Each PATH is a source: a SQLite database, a DuckDB database file, or a
    /// CSV, Parquet or JSON file.
    /// A database is recognized by its content whatever its extension, and a data
    /// file by its extension (.csv, .parquet or .json, in any case).
    /// A SQLite database runs on SQLite, and a DuckDB database file or one or more
    /// data files run on embedded DuckDB.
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
    /// sources and why, and exits without running it.
    ///
    /// Every source is opened read-only and is never modified.
    /// Write statements, such as INSERT, UPDATE, DELETE or CREATE TABLE, are
    /// refused with an error, and so is SQL holding more than one statement.
    ///
    /// The output is a header line with the column names verbatim, then one line
    /// per row, with fields separated by a tab.
    /// NULL prints as a bare NULL, integers bare, reals with a fractional part
    /// (1.0) or an exponent (1e300, 1e-7) and infinities as 9.0e+999 and
    /// -9.0e+999, text as a single-quoted SQL string with embedded quotes doubled
    /// ('' is the empty string), and blobs as x'<lowercase hex>'.
    /// Booleans print as a bare true or false, and dates as a bare YYYY-MM-DD.
    /// A column declared REAL, FLOAT, DOUBLE, DECIMAL or NUMERIC prints as reals,
    /// so an integral value stored as an integer prints as 12.0.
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
    Query {
        /// Print the engine, the sources and the reason of the routing decision,
        /// without running the query.
        #[arg(long)]
        route: bool,
        /// Paths of the sources: one SQLite or DuckDB database, or one or more
        /// CSV, Parquet or JSON files.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        /// The SQL query to run.
        #[arg(value_name = "SQL", required = true)]
        sql: String,
    },
}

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
                Engine::Sqlite => discover::<SqliteConnector>(configs)?,
                Engine::DuckDb => discover::<DuckDbConnector>(configs)?,
                Engine::Postgres => return Err(no_postgres_connector(&decision).into()),
            };
            let mut stdout = io::stdout().lock();
            write!(stdout, "{}", render::render(&metadata))?;
            stdout.flush()?;
            Ok(())
        }
        Command::Query {
            route,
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
            match decision.engine() {
                Engine::Sqlite => print_query::<SqliteConnector>(configs, &sql, &mut stdout),
                Engine::DuckDb => print_query::<DuckDbConnector>(configs, &sql, &mut stdout),
                Engine::Postgres => Err(no_postgres_connector(&decision).into()),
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

/// The error for a decision naming PostgreSQL, which this build cannot connect to.
fn no_postgres_connector(decision: &RouteDecision) -> noetaxis_core::Error {
    noetaxis_core::Error::Connection {
        target: decision.sources().join(", "),
        message: "no PostgreSQL connector is available in this build".to_string(),
        source: None,
    }
}

/// Discovers the metadata of the sources through the connector interface alone.
fn discover<C: Connector>(configs: Vec<SourceConfig>) -> noetaxis_core::Result<SourceMetadata> {
    C::from_configs(configs)?.connect()?.discover()
}

/// Runs `sql` on the sources through the connector interface alone and writes
/// its result to `out`.
///
/// The header is written only once the query has started, so a refused or failing
/// query writes nothing; then each batch is written as the stream yields it.
fn print_query<C: Connector>(
    configs: Vec<SourceConfig>,
    sql: &str,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut connection = C::from_configs(configs)?.connect()?;
    let stream = connection.execute(sql, &QueryOptions::default())?;
    out.write_all(query::header(&stream.schema()).as_bytes())?;
    for batch in stream {
        out.write_all(query::rows(&batch?)?.as_bytes())?;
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
                sources,
                sql,
            } => {
                assert!(!route);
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
        ] {
            assert!(query.contains(text), "query help lacks {text:?}:\n{query}");
        }
        let schema = command
            .find_subcommand_mut("schema")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in ["<PATH>", "read-only", "DuckDB", "CSV", "Parquet", "JSON"] {
            assert!(
                schema.contains(text),
                "schema help lacks {text:?}:\n{schema}"
            );
        }
    }
}
