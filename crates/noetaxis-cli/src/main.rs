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

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    Connection, Connector, QueryOptions, SourceConfig, SourceKind, SourceMetadata,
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
    /// Print every table of a SQLite database with its columns and constraints.
    ///
    /// The database is opened read-only and is never modified.
    Schema {
        /// Path of the SQLite database file.
        #[arg(value_name = "PATH")]
        path: PathBuf,
    },
    /// Run one read-only SQL query on a SQLite database and print its rows.
    ///
    /// The database is opened read-only and is never modified.
    /// Write statements, such as INSERT, UPDATE, DELETE or CREATE TABLE, are
    /// refused with an error, and so is SQL holding more than one statement.
    ///
    /// The output is a header line with the column names verbatim, then one line
    /// per row, with fields separated by a tab.
    /// NULL prints as a bare NULL, integers bare, reals with a fractional part
    /// (1.0) or an exponent (1e300, 1e-7) and infinities as 9.0e+999 and
    /// -9.0e+999, text as a single-quoted SQL string with embedded quotes doubled
    /// ('' is the empty string), and blobs as x'<lowercase hex>'.
    /// A column declared REAL, FLOAT, DOUBLE, DECIMAL or NUMERIC prints as reals,
    /// so an integral value stored as an integer prints as 12.0.
    /// A column whose values mix types fails with an error that suggests a CAST.
    /// Control characters in text, such as a tab or a newline, are written as
    /// SQLite char() calls joined with ||, so 'a'||char(10)||'b' is a, a newline
    /// and b, and no field ever holds a tab or a line break.
    /// In the header, a backslash, tab, newline or carriage return in a column name
    /// is shown as \\, \t, \n or \r, and any other control character as \u{hex}.
    /// Rows are printed as they are read, batch by batch.
    /// If the reader closes the output early, as `| head` does, the query stops
    /// and the command exits successfully.
    Query {
        /// Path of the SQLite database file.
        #[arg(value_name = "PATH")]
        path: PathBuf,
        /// The SQL query to run.
        #[arg(value_name = "SQL")]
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
        Command::Schema { path } => {
            let config = sqlite_config(&path)?;
            let metadata = discover::<SqliteConnector>(config)?;
            let mut stdout = io::stdout().lock();
            write!(stdout, "{}", render::render(&metadata))?;
            stdout.flush()?;
            Ok(())
        }
        Command::Query { path, sql } => {
            let config = sqlite_config(&path)?;
            print_query::<SqliteConnector>(config, &sql, &mut io::stdout().lock())
        }
    }
}

/// The configuration of a SQLite file, named and located by the path as given.
fn sqlite_config(path: &Path) -> noetaxis_core::Result<SourceConfig> {
    let location = path.to_str().ok_or_else(|| {
        noetaxis_core::Error::config(
            "location",
            format!("the path {} is not valid UTF-8", path.display()),
        )
    })?;
    SourceConfig::new(location, SourceKind::Sqlite, location)
}

/// Discovers the metadata of a source through the connector interface alone.
fn discover<C: Connector>(config: SourceConfig) -> noetaxis_core::Result<SourceMetadata> {
    C::from_config(config)?.connect()?.discover()
}

/// Runs `sql` on a source through the connector interface alone and writes its
/// result to `out`.
///
/// The header is written only once the query has started, so a refused or failing
/// query writes nothing; then each batch is written as the stream yields it.
fn print_query<C: Connector>(
    config: SourceConfig,
    sql: &str,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let mut connection = C::from_config(config)?.connect()?;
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

    #[test]
    fn schema_takes_a_path() {
        let cli = Cli::try_parse_from(["noetaxis", "schema", "data/Customer ID.db"]);
        match cli.map(|cli| cli.command) {
            Ok(Command::Schema { path }) => assert_eq!(path, Path::new("data/Customer ID.db")),
            Ok(other) => panic!("parsed as another command: {other:?}"),
            Err(error) => panic!("schema did not parse: {error}"),
        }
        assert!(Cli::try_parse_from(["noetaxis", "schema"]).is_err());
    }

    #[test]
    fn query_takes_a_path_and_sql() {
        let cli = Cli::try_parse_from([
            "noetaxis",
            "query",
            "data/Customer ID.db",
            "SELECT \"Customer ID\" FROM Customers",
        ]);
        match cli.map(|cli| cli.command) {
            Ok(Command::Query { path, sql }) => {
                assert_eq!(path, Path::new("data/Customer ID.db"));
                assert_eq!(sql, "SELECT \"Customer ID\" FROM Customers");
            }
            Ok(other) => panic!("parsed as another command: {other:?}"),
            Err(error) => panic!("query did not parse: {error}"),
        }
        assert!(Cli::try_parse_from(["noetaxis", "query", "data/shop.db"]).is_err());
        assert!(Cli::try_parse_from(["noetaxis", "query"]).is_err());
    }

    #[test]
    fn sqlite_config_keeps_the_path_verbatim() {
        let config = sqlite_config(Path::new("dir/My File.db"));
        let config = config.map(|config| (config.location().to_string(), config.kind()));
        assert_eq!(
            config.ok(),
            Some(("dir/My File.db".to_string(), SourceKind::Sqlite))
        );
    }
}
