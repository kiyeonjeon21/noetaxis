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

mod curation;
mod daemon_agent;
mod daemon_client;
mod daemon_remote;
mod daemon_terminal;
mod eval;
mod graph;
mod graph_import;
mod intelligence;
mod limits;
mod mcp;
mod query;
mod render;
mod semantic;
mod source;

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::SystemTime;

use clap::{Parser, Subcommand};
use curation::CurationFiles;
use limits::{Limits, RowBudget};
use noetaxis_core::duckdb::DuckDbConnector;
use noetaxis_core::graph::store::GraphStore;
use noetaxis_core::intelligence::{
    CompileResult, Discovery, MetricRequest, Prepared, ProfileOptions, ResolveOptions, Verdict,
    build_term_catalog, compile_metric, discover_relationships, prepare, profile_tables,
    resolve_terms,
};
use noetaxis_core::postgres::PostgresConnector;
use noetaxis_core::sqlite::SqliteConnector;
use noetaxis_core::{
    Connection, Connector, Engine, QueryOptions, RouteDecision, SourceConfig, SourceMetadata,
    TableMetadata,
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
    /// Profile every table of one or more sources and print the profiles as JSON.
    ///
    /// Each PATH is a source, as for `noetaxis query`: a SQLite database, a
    /// DuckDB database file, a CSV, Parquet or JSON file, or a PostgreSQL
    /// database URL, routed to the engine `query` would use.
    /// Several data files are read together in one embedded DuckDB session, each
    /// as a table named by its file stem, so data/users.csv is the table users.
    /// Every source is opened read-only and is never modified, and nothing is
    /// stored.
    ///
    /// The output is one JSON document followed by one newline, with keys in
    /// this order:
    /// {"tables":[{"tableName","rowCount","columnCount","columns":[{"name","type","kind","nullCount","nullPercent","distinctCount","min","max","avg","topValues":[{"value","count"}],"exactness":{"nullCount","distinctCount","min","max","avg","topValues"}}],"rowCountExactness","sampleSize"}],"observations":[{"schema","table","column","kind","reason"}]}.
    /// Tables of data files are in argument order, and columns in table order.
    /// tableName is the bare table name, type the declared type text, and kind
    /// one of numeric, date, boolean, text and other.
    /// Counts are JSON integers; nullPercent is nullCount / rowCount * 100, 0 for
    /// an empty table.
    /// A numeric column gets min, max and avg, a date column min and max, and a
    /// boolean, text or other column its five most frequent values as text, by
    /// count descending, then value ascending; every other statistic is null or
    /// [].
    ///
    /// A table of at most --row-budget rows is read whole: rowCountExactness and
    /// every exactness of its columns are exact, and sampleSize is null.
    /// A larger table is profiled on a sample of at most --row-budget rows:
    /// rowCountExactness is estimated, rowCount is the engine's estimate or else
    /// the budget plus one, a lower bound, every exactness of its columns is
    /// sampled, and sampleSize is the number of rows of the sample, which the
    /// column statistics and nullPercent describe unscaled.
    ///
    /// An observation is a table or column that could not be read, reported
    /// instead of failing the run: permission-denied for a table the connection
    /// may not read, which then has no profile, and column-skipped for a column
    /// whose statement the engine refused for the column's type, such as
    /// COUNT(DISTINCT ...) on a PostgreSQL json column, or returned a value
    /// that cannot be read, which is left out of columns but still counted in
    /// columnCount.
    /// schema is the schema of the table, table its bare name, column null for
    /// an observation about the whole table, and reason the engine's message.
    /// An observation never changes the exit status.
    /// The same sources in the same order always print the same bytes.
    ///
    /// The limits below apply to each statement profiling runs on its own.
    /// Any other failed statement or a limit that is hit, the DuckDB memory
    /// limit and a resource the database server runs out of included, ends the
    /// run with nothing on stdout and one error line on stderr, never with a
    /// statistic left out.
    #[command(after_long_help = INTELLIGENCE_EXIT_STATUS_HELP)]
    Profile {
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
    },
    /// Report the declared foreign keys and infer the relationships between the
    /// tables of one or more sources, and print them as JSON.
    ///
    /// Each PATH is a source, as for `noetaxis profile`, so a data file is a
    /// table named by its file stem.
    /// The tables are profiled first, within --row-budget, then the value
    /// overlap of every declared key and every candidate column pair is
    /// measured in the same session, on the sample of a table profiled on one.
    /// The sources are one source: a postgres:// URL together with a local
    /// file is refused, because cross-source discovery is out of scope until
    /// Phase 8.
    /// Every source is opened read-only and is never modified, and nothing is
    /// stored unless --graph names a graph file to record the run into.
    ///
    /// The output is one JSON document followed by one newline, with keys in
    /// this order:
    /// {"relationships":[{"key","from":{"table","column"},"to":{"table","column"},"confidence","cardinality","signals":{"valueOverlap","nameSimilarity","typeMatch","cardinalityShape"},"kind","provenance":{"source","constraint"},"observedAt"}],"observations":[{"schema","table","column","kind","reason"}]}.
    /// key is from_table.from_column->to_table.to_column, from the referencing
    /// column to the referenced key; confidence is a JSON integer from 50 to 100,
    /// cardinality is many-to-one or one-to-one, and each signal is a number from
    /// 0 to 1.
    /// kind is declared for a foreign key of one column the source declares
    /// between two profiled tables, with confidence 100, provenance source
    /// constraint and the constraint name, or null, in constraint; its signals
    /// are evidence only and it is never filtered or scored.
    /// kind is inferred for an edge inferred from the profiles and the overlap,
    /// with provenance source inference and constraint null; an inferred edge
    /// between the two columns of a declared key is not reported.
    /// observedAt is the time of the run in Unix milliseconds, the same for
    /// every relationship of a run.
    /// Relationships are ordered by confidence descending, then by key ascending,
    /// and a tie between two targets is broken by the order of the paths.
    ///
    /// An observation is what could not be read or reported, instead of failing
    /// the run: the observations of `noetaxis profile`, then
    /// composite-foreign-key for a declared key of more than one column,
    /// foreign-key-unprofiled for a declared key with an endpoint that has no
    /// profile, and ambiguous-table-name for a table whose bare name another
    /// profiled table has.
    /// An observation never changes the exit status.
    /// The same sources in the same order always print the same bytes, apart
    /// from observedAt.
    ///
    /// The limits below apply to each statement on its own.
    /// Any other failed statement or a limit that is hit, the DuckDB memory
    /// limit and a resource the database server runs out of included, ends the
    /// run with nothing on stdout and one error line on stderr, never with an
    /// overlap taken as 0.
    #[command(after_long_help = DISCOVER_EXIT_STATUS_HELP)]
    Discover {
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
        /// A graph file to record this run into, as one new revision.
        ///
        /// The file is created when it does not exist, and is opened and
        /// checked before any source is opened: a path inside a .datactx
        /// folder, a missing parent directory, a file of a newer schema
        /// version or a database that is not a graph file is an error, and
        /// nothing is created.
        /// The run is recorded with the same tables, limits, row budget and
        /// observation time as the document, which is printed on stdout with
        /// the same bytes as without --graph, apart from observedAt.
        /// A graph file holds one source, the one of its first recording, and
        /// a run over another source is refused.
        /// A relationship decided with `noetaxis graph accept` or
        /// `noetaxis graph reject` stays as decided, and its verdict shapes the
        /// entities the run records.
        /// For each decided relationship the run contradicts, one line
        /// conflict: <key>: <reason> is written to stderr and the relationship
        /// is marked stale; reason is endpoint-missing when an endpoint table
        /// or column is gone, and overlap-below-floor when the value overlap of
        /// an accepted relationship fell under 0.5.
        ///
        /// The exit statuses are those listed below: 0 once the document is
        /// printed and the run recorded, whatever its conflicts; 1 on an
        /// error, an error of the graph file included, with nothing recorded;
        /// 2 on a usage error; 3 and 4 when a limit is hit, with nothing
        /// recorded.
        #[arg(long, value_name = "FILE", help_heading = "Graph")]
        graph: Option<PathBuf>,
    },
    /// Build the semantic model of one or more sources and print it as JSON.
    ///
    /// Each PATH is a source, as for `noetaxis profile`, so a data file is a
    /// table named by its file stem.
    /// In one session the tables are profiled within --row-budget and their
    /// relationships discovered, as `noetaxis discover` does, the declared
    /// foreign keys among them; then the verdicts of --verdicts are applied
    /// to the relationships, the model is built, and the glossary of --glossary
    /// is merged into it, in that order.
    /// The curation files are read before any source is opened.
    /// Every source and file is opened read-only and is never modified, and
    /// nothing is stored.
    ///
    /// The model has one entity per table, named by the singular PascalCase of
    /// the table name, such as OrderItem for order_items.
    /// Its measures are <table>_count and a sum_<column> per numeric column that
    /// is neither a relationship key nor named like an id, prefixed with
    /// <table>_ when another table has a measure of the same name.
    /// Its dimensions are its date columns, its boolean columns and its text
    /// columns with few distinct values.
    /// A relationship from table A to table B makes A belong to B, and B have
    /// many A, or have one A when it is one-to-one.
    ///
    /// The output is one JSON document followed by one newline, with keys in
    /// this order:
    /// {"entities":[{"name","table","description","synonyms","dimensions":[{"name","column","kind","grain","values","description","synonyms"}],"measures":[{"name","agg","column","grain","description","synonyms"}],"belongsTo","hasMany","hasOne"}]}.
    /// A description or the synonyms of a dimension or measure come from the
    /// glossary, and each optional key is written only when it is set: the
    /// description of an entity, the grain, values, description and synonyms of
    /// a dimension, and the column, description and synonyms of a measure.
    /// Entities are in table order, the tables of data files in argument order.
    /// kind is categorical or time, the grain of a time dimension is day, agg is
    /// count or sum, and the grain of a measure is the table it counts once per
    /// row of.
    /// The same sources and files in the same order always print the same bytes.
    ///
    /// The limits below apply to each statement on its own.
    /// A failed statement or a limit that is hit ends the run with nothing on
    /// stdout and one error line on stderr.
    #[command(after_long_help = SEMANTIC_EXIT_STATUS_HELP)]
    Model {
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
        #[command(flatten)]
        curation: CurationFiles,
    },
    /// Resolve a business term to the entities, columns and measures of the
    /// semantic model it names, and print the matches as JSON.
    ///
    /// Each PATH is a source, as for `noetaxis profile`, so a data file is a
    /// table named by its file stem.
    /// The model is built as `noetaxis model` builds it, with the same
    /// --verdicts and --glossary.
    /// Every source and file is opened read-only and is never modified, and
    /// nothing is stored.
    /// Every entity name, entity synonym, dimension name, measure name and
    /// glossary synonym is a term of the catalog.
    /// A catalog term scores 1 when it equals TERM, ignoring case and the
    /// surrounding blanks, and otherwise the share of the singular lowercase
    /// words the two have in common (their Jaccard index).
    /// Matches are ranked by that score with Reciprocal Rank Fusion, so a match
    /// scores 1 / (60 + rank); terms that share no word are left out, ties keep
    /// catalog order, and at most five matches are printed.
    ///
    /// The output is one JSON document followed by one newline, with keys in
    /// this order:
    /// {"matches":[{"term","kind","target":{"entity","table","column","metric"},"resolvesTo","score"}]}.
    /// kind is entity, synonym, dimension or measure; column is written only
    /// for a dimension and metric only for a measure.
    /// resolvesTo is the metric when there is one, else table.column when there
    /// is a column, else the table, such as sum_amount, users.plan or users.
    /// A term that matches nothing prints {"matches":[]} and exits 0.
    /// The same sources, files and term always print the same bytes.
    ///
    /// The limits below apply to each statement on its own.
    /// A failed statement or a limit that is hit ends the run with nothing on
    /// stdout and one error line on stderr.
    #[command(after_long_help = SEMANTIC_EXIT_STATUS_HELP)]
    Resolve {
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        /// The business term to resolve, such as "order items" or revenue.
        #[arg(long, value_name = "TERM")]
        term: String,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
        #[command(flatten)]
        curation: CurationFiles,
    },
    /// Compile a measure of the semantic model, grouped by dimensions, to one
    /// SQL query and print it.
    ///
    /// Each PATH is a source, as for `noetaxis profile`, so a data file is a
    /// table named by its file stem.
    /// The model is built as `noetaxis model` builds it, with the same
    /// --verdicts and --glossary.
    /// Every source and file is opened read-only and is never modified, and
    /// nothing is stored.
    /// The table of the measure is the fact table; a dimension of another table
    /// is joined only when exactly one relationship goes from the fact table to
    /// it.
    /// A request that would fan the measure out, such as a dimension on the many
    /// side of the fact table, that could join a table through more than one
    /// key, or that names an unknown metric or dimension, is refused, never
    /// compiled.
    ///
    /// The output is the SQL on one line followed by one newline:
    /// SELECT "<table>"."<column>" AS "<dimension>", ..., COUNT(*) or
    /// SUM("<table>"."<column>") AS "<metric>" FROM "<table>" [JOIN "<table>" ON
    /// ...] [GROUP BY <dimensions> ORDER BY <dimensions>].
    /// It is a read-only query that `noetaxis query` runs on the same sources.
    /// A refusal prints nothing on stdout and its reason as one error line on
    /// stderr, and exits with status 1.
    ///
    /// The limits below apply to each statement on its own; the SQL itself is
    /// not run.
    /// A failed statement or a limit that is hit ends the run with nothing on
    /// stdout and one error line on stderr.
    #[command(after_long_help = METRIC_EXIT_STATUS_HELP)]
    Metric {
        /// Paths of the sources: one SQLite or DuckDB database, one or more
        /// CSV, Parquet or JSON files, or one postgres:// or postgresql:// URL.
        #[arg(value_name = "PATH", num_args = 1.., required = true)]
        sources: Vec<String>,
        /// The measure name, as `noetaxis model` prints it, such as
        /// customers_count.
        #[arg(long, value_name = "NAME")]
        metric: String,
        /// A dimension name to group by, as `noetaxis model` prints it; repeat
        /// the flag to group by several, in that order.
        #[arg(long = "dimension", value_name = "NAME")]
        dimensions: Vec<String>,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
        #[command(flatten)]
        curation: CurationFiles,
    },
    /// Run an evaluation suite and print its report.
    Eval {
        #[command(subcommand)]
        suite: EvalSuite,
    },
    /// Show a graph file that `noetaxis discover --graph` records into, accept
    /// or reject its relationships, import a .datactx folder into it, and
    /// export it to or import it from its portable form.
    Graph {
        #[command(subcommand)]
        action: GraphAction,
    },
    /// Talk to a running noetaxisd over its session protocol: list, show,
    /// create and rename workspaces, list, create and close sessions,
    /// register, list, show, remove and discover sources, create SQL blocks,
    /// run, show and cancel queries, show, page through and delete
    /// artifacts, list, show, watch, approve and deny approvals, create,
    /// attach to, send input to, resize, signal and show terminal blocks and
    /// print their screens, create Agent blocks that run Claude Code, send
    /// them messages, resume, show them and print or follow their
    /// transcripts, attach to a session, print a workspace snapshot and
    /// follow its events, and enroll this machine as a device of a daemon on
    /// another machine.
    ///
    /// The daemon's address and local token are read from its state
    /// directory, the same one `noetaxisd` uses. With --device, every command
    /// talks to the remote listener of the daemon in that credential file, as
    /// an enrolled device over TLS, trusting only the certificate whose
    /// fingerprint the file pins.
    /// Every failure is one error line on stderr, starting with the protocol
    /// error code when the daemon refused the request, and exit status 1.
    Daemon(daemon_client::DaemonArgs),
    /// Serve discovery, agent query and correction proposal tools of a
    /// running noetaxisd, and the permission tool of an Agent block, to an
    /// agent over the Model Context Protocol on stdin and stdout.
    ///
    /// An agent launches it as a stdio MCP server, bound to one workspace and
    /// one open session: --workspace <WORKSPACE_ID> --session <SESSION_ID>.
    /// It finds the daemon as `noetaxis daemon` does, through --state-dir,
    /// NOETAXIS_STATE_DIR or the default state directory with its local
    /// token, or, with --device or NOETAXIS_DEVICE, as an enrolled device
    /// over TLS pinned to the daemon's certificate.
    ///
    /// The discovery tools are list_sources, describe_schema, describe_table,
    /// list_relationships, get_semantic_model, resolve_term, list_metrics,
    /// validate_sql and get_verified_knowledge. They and inspect_artifact,
    /// which reads one bounded page of an artifact, read only: nothing they
    /// do runs a query or changes a workspace, a source or a graph.
    /// execute_query runs one read-only statement as workspace state: the
    /// daemon records an SQL block, a query, an artifact, a Table block and
    /// their events in the bound session, attributed to the agent, under
    /// the workspace's query policy, and never writes to a source.
    /// propose_semantic_correction proposes a verdict on a relationship of
    /// a source's graph and waits for a person to approve or deny it with
    /// `noetaxis daemon approval`, or for the workspace's approval timeout,
    /// which denies; only an approval records the verdict in the graph, and
    /// no tool of the server approves or denies anything. Each
    /// result is a JSON object with truncated true when --max-items or
    /// --max-bytes cut it, and execute_query also answers
    /// artifact_truncated true when the artifact itself was cut at its rows
    /// or bytes cap;
    /// each failure is a tool result with isError true and
    /// {"error":{"code","message"}}.
    ///
    /// With --agent-block <BLOCK_ID>, as the MCP configuration noetaxisd
    /// writes for an Agent block launches it, the server runs for that
    /// Agent block of the session: execute_query names the block as the
    /// origin of its artifact, and the server also offers
    /// permission_prompt, the tool Claude Code asks before it uses a tool.
    /// It answers {"behavior":"allow","updatedInput":...} only for a tool
    /// on the workspace's Claude Code allow list or one a person approved,
    /// and {"behavior":"deny","message":...} for a denial, the approval
    /// timeout and every error.
    ///
    /// stdout carries only MCP messages. A workspace that does not exist, a
    /// session that is not one of its open sessions, an Agent block that is
    /// not one of that session or a daemon that cannot be reached at startup
    /// is one error line on stderr and exit status 1; the server exits with
    /// status 0 when stdin closes.
    Mcp(mcp::McpArgs),
}

#[derive(Debug, Subcommand)]
enum GraphAction {
    /// Print the relationships and entities of a graph file, with their status
    /// and confidence, as JSON.
    ///
    /// The graph file is one that `noetaxis discover --graph` recorded into; a
    /// missing file is an error and nothing is created.
    /// A file of an older schema version is migrated to the current one, and
    /// a file of a newer version is refused with the version found and the
    /// one supported.
    /// No source is opened.
    ///
    /// The output is one JSON document followed by one newline, with keys in
    /// this order:
    /// {"schemaVersion","source","revision","observedAt","relationships":[{"key","from":{"table","column"},"to":{"table","column"},"status","decision","decidedBy","decidedAt","confidence","cardinality","kind","stale","conflicts":[{"reason","revision"}]}],"entities":[{"name","table","status","confidence","belongsTo","hasMany","hasOne"}]}.
    /// source is the source the graph holds, and revision and observedAt, in
    /// Unix milliseconds, those of the latest recording run; all three are
    /// null before the first one.
    /// The relationships are those of the latest run, and every relationship
    /// a user decided on, even one the latest run no longer found, ordered by
    /// confidence descending, then by key ascending.
    /// key is from_table.from_column->to_table.to_column, as `noetaxis
    /// discover` prints it.
    /// status is declared or inferred as discovery found it, or approved once
    /// a user accepted or rejected it; decision (accepted or rejected),
    /// decidedBy and decidedAt, in Unix milliseconds, are null unless it is
    /// approved, and an approved relationship shows the confidence,
    /// cardinality and kind it had when decided.
    /// confidence and cardinality are null for an approved relationship
    /// whose decision holds no facts, one known only by its key; it sorts
    /// after every scored relationship, then by key.
    /// stale is true when the latest run contradicted a decided relationship,
    /// and conflicts lists every conflict recorded for it, by revision, with
    /// reason endpoint-missing or overlap-below-floor.
    /// The entities are those of the semantic model the latest run recorded,
    /// in model order, with status inferred, confidence null and their
    /// associations, which a rejected relationship no longer gives.
    /// The same graph always prints the same bytes.
    #[command(after_long_help = GRAPH_SHOW_EXIT_STATUS_HELP)]
    Show {
        #[command(flatten)]
        graph: GraphFile,
    },
    /// Accept a relationship of a graph file by its key: it is real.
    ///
    /// The decision is recorded in the graph file, beside the recording runs,
    /// by cli and at the current time, with the confidence, cardinality and
    /// signals the relationship has now; a later decision on the same key
    /// replaces it and both are kept.
    /// The relationship then has status approved, and no later run of
    /// `noetaxis discover --graph` changes or removes it.
    /// No source is opened.
    ///
    /// The output is one JSON line followed by one newline:
    /// {"key","status","decision"}, with status approved and decision
    /// accepted.
    /// A KEY that names no relationship of the graph, or more than one, is an
    /// error naming the key, and the graph is unchanged.
    #[command(after_long_help = GRAPH_DECIDE_EXIT_STATUS_HELP)]
    Accept {
        /// The key of the relationship, from_table.from_column->to_table.to_column,
        /// as `noetaxis discover` and `noetaxis graph show` print it.
        #[arg(value_name = "KEY")]
        key: String,
        #[command(flatten)]
        graph: GraphFile,
    },
    /// Reject a relationship of a graph file by its key: it is wrong.
    ///
    /// The decision is recorded in the graph file, beside the recording runs,
    /// by cli and at the current time, with the confidence, cardinality and
    /// signals the relationship has now; a later decision on the same key
    /// replaces it and both are kept.
    /// The relationship then has status approved, and no later run of
    /// `noetaxis discover --graph` changes or removes it.
    /// From the next run on it gives no association to the recorded entities,
    /// and its columns are no longer keys.
    /// No source is opened.
    ///
    /// The output is one JSON line followed by one newline:
    /// {"key","status","decision"}, with status approved and decision
    /// rejected.
    /// A KEY that names no relationship of the graph, or more than one, is an
    /// error naming the key, and the graph is unchanged.
    #[command(after_long_help = GRAPH_DECIDE_EXIT_STATUS_HELP)]
    Reject {
        /// The key of the relationship, from_table.from_column->to_table.to_column,
        /// as `noetaxis discover` and `noetaxis graph show` print it.
        #[arg(value_name = "KEY")]
        key: String,
        #[command(flatten)]
        graph: GraphFile,
    },
    /// Import a .datactx folder that the retired TypeScript CLI's `inspect` wrote
    /// into a graph file, as one new revision with its decisions and glossary
    /// terms.
    ///
    /// DIR is the .datactx folder.
    /// Only five of its files are read: schema.json, relationships.json and
    /// semantic-model.json, which are required, and verdicts.json and
    /// glossary.json, read when they exist.
    /// Every other file or folder in it, such as term-embeddings.json,
    /// semantic-model.yaml, inspect-summary.md, okf/ and evals/, is derived
    /// from these and is never opened, and nothing is written into DIR.
    /// Every file is read, parsed and checked before the graph file is opened
    /// or created: a required file that is missing, or a file that is not
    /// valid JSON, has the wrong shape, declares a version (the format has
    /// none), refers to what another file does not hold or, outside
    /// verdicts.json, has an item claiming a status, a decision or a verdict,
    /// is an error naming the file and the JSON path at fault, and nothing is
    /// created or written.
    ///
    /// Tables and columns are recorded observed, relationships and the
    /// semantic model inferred, and glossary entries as glossary terms with
    /// status generated, whatever their source.
    /// Each verdict of verdicts.json becomes a decision, accepted or
    /// rejected, recorded by import:verdicts.json, and its relationship has
    /// status approved, even one relationships.json no longer lists; a
    /// relationship without a verdict stays inferred.
    /// Every imported item keeps the file it came from and that file's
    /// generatedAt as importedFrom, which `noetaxis graph export` prints.
    /// The revision and the decisions take schema.json's generatedAt as their
    /// time, so the same folder always gives the same graph.
    /// The graph file is created when it does not exist, and a graph bound to
    /// another source is an error.
    /// The import is one transaction, so a failed import leaves the graph
    /// unchanged.
    /// No source is opened.
    ///
    /// The output is one JSON line followed by one newline:
    /// {"source","revision","relationships","entities","decisions","glossaryTerms"},
    /// with the source the graph is bound to, the number of the new revision,
    /// the number of relationships and entities the revision holds, and the
    /// number of decisions recorded and glossary terms stored.
    #[command(after_long_help = GRAPH_IMPORT_DATACTX_EXIT_STATUS_HELP)]
    ImportDatactx {
        /// The .datactx folder to import.
        #[arg(value_name = "DIR")]
        dir: PathBuf,
        /// The source the graph is bound to; by default the name of the
        /// directory that holds DIR once resolved, such as shop for
        /// data/shop/.datactx.
        #[arg(
            long,
            value_name = "NAME",
            value_parser = clap::builder::NonEmptyStringValueParser::new()
        )]
        source: Option<String>,
        #[command(flatten)]
        graph: TargetGraphFile,
    },
    /// Print a graph file in its portable form: one versioned JSON document
    /// that `noetaxis graph import` reads back without loss.
    ///
    /// The graph file must exist; a missing file is an error and nothing is
    /// created.
    /// No source is opened.
    ///
    /// The output is one JSON document, pretty-printed with two-space
    /// indentation, followed by one newline, with keys in this order:
    /// {"format","formatVersion","graphSchemaVersion","source","revisions":[{"number","observedAt","nodes","edges","conflicts"}],"decisions":[{"key","relationship","verdict","recordedBy","decidedAt","facts","node"}],"items"}.
    /// format is noetaxis-graph, formatVersion the version of the document's
    /// shape and graphSchemaVersion the schema version of the graph file;
    /// docs/graph-export-format.md describes every field.
    /// It holds the source the graph is bound to, every revision with its
    /// nodes, edges and conflicts, the whole decision history with each
    /// relationship as decided, and the glossary terms and other items, each
    /// with every property, importedFrom included.
    /// The same graph always prints the same bytes.
    #[command(after_long_help = GRAPH_SHOW_EXIT_STATUS_HELP)]
    Export {
        #[command(flatten)]
        graph: GraphFile,
    },
    /// Import a document that `noetaxis graph export` printed into an empty
    /// graph file.
    ///
    /// FILE is read and the whole document checked before the graph file is
    /// opened or created: invalid JSON, a wrong shape, a format,
    /// formatVersion or graphSchemaVersion other than the ones this build
    /// writes, and status approved on a node, an edge or an item, outside the
    /// decision history, are errors naming FILE and the JSON path at fault,
    /// and for a version the one found and the one supported, and nothing is
    /// created.
    /// The graph file is created when it does not exist; a graph file that
    /// holds a source, a revision, a decision or an item is an error, since a
    /// document is never merged into another graph.
    /// The import is one transaction that writes every revision, every
    /// decision of the history with its recorded-by and time, and every item,
    /// so a failed import leaves the graph unchanged, and `noetaxis graph
    /// export` of the new graph prints the same bytes as the export FILE came
    /// from.
    /// No source is opened.
    ///
    /// The output is one JSON line followed by one newline:
    /// {"source","revisions","decisions","items"}, with the source the graph
    /// is bound to, or null, and the number of revisions, decisions and items
    /// written.
    #[command(after_long_help = GRAPH_IMPORT_EXIT_STATUS_HELP)]
    Import {
        /// The portable document to import, as `noetaxis graph export`
        /// printed it.
        #[arg(value_name = "FILE")]
        file: PathBuf,
        #[command(flatten)]
        graph: TargetGraphFile,
    },
}

/// The graph file of a `noetaxis graph` command.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
struct GraphFile {
    /// The graph file, one that `noetaxis discover --graph` recorded into.
    ///
    /// It must exist; a path inside a .datactx folder is refused.
    #[arg(long = "graph", value_name = "FILE")]
    path: PathBuf,
}

/// The graph file a `noetaxis graph` import writes into.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
struct TargetGraphFile {
    /// The graph file to import into, created when it does not exist.
    ///
    /// Its parent directory must exist; a path inside a .datactx folder is
    /// refused and nothing is created.
    #[arg(long = "graph", value_name = "FILE")]
    path: PathBuf,
}

#[derive(Debug, Subcommand)]
enum EvalSuite {
    /// Grade what the engine derives from a dataset directory against the
    /// deterministic cases of a case file, and print one line per case and a
    /// summary.
    ///
    /// The case file is a JSON array of cases, each with an id and a kind:
    /// relationship asserts an inferred edge, entity an entity of the semantic
    /// model, metric a metric request that compiles or is refused, and term a
    /// business term that resolves to a target; any other kind fails.
    /// The case file and the glossary of --glossary are read and parsed before
    /// anything else is opened.
    /// The data files of the dataset directory, its top-level .csv, .parquet and
    /// .json files in any case, are read together in one embedded DuckDB
    /// session in ascending file-name order, each as a table named by its file
    /// stem.
    /// They are profiled within --row-budget, their relationships inferred, the
    /// model built and the glossary merged, as `noetaxis model` does without
    /// --verdicts.
    /// Every file is opened read-only and is never modified, and nothing is
    /// stored or read from a cache.
    ///
    /// The output is one line per case, in case order:
    /// <id>, a tab, pass, fail or error, a tab and the first line of the detail,
    /// which is empty for a case that passes.
    /// Each detail of several lines then follows in full, after an empty line,
    /// as a line <id>: and the detail with every line indented by two spaces.
    /// The report ends with an empty line and the summary line
    /// engine: <passed>/<total> passed (<percent>%), followed by , <n> failed
    /// and , <n> errored when they are not zero.
    /// The report is printed in full whether or not every case passes.
    /// The same files always print the same bytes.
    ///
    /// The limits below apply to each statement on its own.
    /// A failed statement or a limit that is hit ends the run with nothing on
    /// stdout and one error line on stderr.
    #[command(after_long_help = EVAL_EXIT_STATUS_HELP)]
    Engine {
        /// The dataset directory whose data files are graded.
        #[arg(long, value_name = "DIR", default_value = "evals/dataset")]
        dataset: PathBuf,
        /// The case file, a JSON array of engine cases.
        #[arg(long, value_name = "FILE", default_value = "evals/cases/engine.json")]
        cases_file: PathBuf,
        /// A glossary file, in the form --glossary of `noetaxis model` takes,
        /// merged into the semantic model after it is built; by default there
        /// is none.
        #[arg(long, value_name = "FILE")]
        glossary: Option<PathBuf>,
        #[command(flatten)]
        limits: Limits,
        #[command(flatten)]
        budget: RowBudget,
    },
}

/// The exit statuses of `noetaxis eval engine`, as its long help lists them.
const EVAL_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  Every case passed: none failed and none could not be graded.
  1  A case failed or could not be graded, with the whole report on stdout; or
     an error, such as a case file or glossary file that cannot be read or
     parsed, a dataset directory that cannot be read or holds no data file, or
     a failed statement, with one error line on stderr and nothing on stdout.
  2  A usage error, such as an unknown flag or an invalid flag value; nothing is
     opened.
  3  A statement returned more rows than --max-rows allows; nothing is printed.
  4  A statement ran past --statement-timeout-ms and was stopped; nothing is
     printed.";

/// The exit statuses of `noetaxis profile`, as its long help lists them.
const INTELLIGENCE_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  Every statement ran and the document was printed, or the reader closed the
     output early.
  1  An error, such as a source that cannot be read or a failed statement; one
     error line is written to stderr and nothing to stdout.
  2  A usage error, such as an unknown flag, an invalid flag value or no PATH;
     nothing is opened.
  3  A statement returned more rows than --max-rows allows; nothing is printed.
  4  A statement ran past --statement-timeout-ms and was stopped; nothing is
     printed.";

/// The exit statuses of `noetaxis discover`, as its long help lists them.
const DISCOVER_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  Every statement ran and the document was printed, or the reader closed the
     output early; with --graph the run was also recorded, whatever its
     conflicts.
  1  An error, such as a source that cannot be read, a failed statement, or a
     graph file that cannot be created, opened or written; one error line is
     written to stderr, nothing to stdout, and nothing is recorded.
  2  A usage error, such as an unknown flag, an invalid flag value or no PATH;
     nothing is opened.
  3  A statement returned more rows than --max-rows allows; nothing is printed.
  4  A statement ran past --statement-timeout-ms and was stopped; nothing is
     printed.";

/// The exit statuses of `noetaxis graph show` and `noetaxis graph export`, as
/// their long help lists them.
const GRAPH_SHOW_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  The document was printed, or the reader closed the output early.
  1  An error, such as a missing graph file, a path inside a .datactx folder or
     a file of a newer schema version; one error line is written to stderr and
     nothing to stdout.
  2  A usage error, such as an unknown flag or no --graph; nothing is opened.";

/// The exit statuses of `noetaxis graph accept` and `noetaxis graph reject`,
/// as their long help lists them.
const GRAPH_DECIDE_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  The decision was recorded and printed, or the reader closed the output
     early.
  1  An error, such as a KEY that names no relationship of the graph or more
     than one, a missing graph file, a path inside a .datactx folder or a file
     of a newer schema version; one error line is written to stderr, nothing to
     stdout, and the graph is unchanged.
  2  A usage error, such as an unknown flag, no KEY or no --graph; nothing is
     opened.";

/// The exit statuses of `noetaxis graph import-datactx`, as its long help
/// lists them.
const GRAPH_IMPORT_DATACTX_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  The folder was imported and its line printed, or the reader closed the
     output early.
  1  An error, such as a folder missing a required file, a file that is not
     valid JSON, has the wrong shape, declares a version or claims a decision,
     a graph file bound to another source, a path inside a .datactx folder or
     a file of a newer schema version; one error line is written to stderr,
     naming the file at fault, nothing to stdout, and the graph is unchanged.
  2  A usage error, such as an unknown flag, no DIR or no --graph; nothing is
     opened.";

/// The exit statuses of `noetaxis graph import`, as its long help lists them.
const GRAPH_IMPORT_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  The document was imported and its line printed, or the reader closed the
     output early.
  1  An error, such as a FILE that cannot be read, is not valid JSON, has the
     wrong shape or an unsupported formatVersion or graphSchemaVersion, a
     graph file that is not empty, a path inside a .datactx folder or a file
     of a newer schema version; one error line is written to stderr, naming
     the file at fault, nothing to stdout, and the graph is unchanged.
  2  A usage error, such as an unknown flag, no FILE or no --graph; nothing is
     opened.";

/// The exit statuses of `noetaxis model` and `noetaxis resolve`, as their long
/// help lists them.
const SEMANTIC_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  Every statement ran and the document was printed, or the reader closed the
     output early.
  1  An error, such as a source that cannot be read, a verdicts or glossary file
     that cannot be read or parsed, or a failed statement; one error line is
     written to stderr and nothing to stdout.
  2  A usage error, such as an unknown flag, an invalid flag value or no PATH;
     nothing is opened.
  3  A statement returned more rows than --max-rows allows; nothing is printed.
  4  A statement ran past --statement-timeout-ms and was stopped; nothing is
     printed.";

/// The exit statuses of `noetaxis metric`, as its long help lists them.
const METRIC_EXIT_STATUS_HELP: &str = "\
Exit status:
  0  Every statement ran and the SQL was printed, or the reader closed the
     output early.
  1  The metric was refused, such as for a fan-out, an ambiguous join or an
     unknown metric or dimension, or another error, such as a source that
     cannot be read, a verdicts or glossary file that cannot be read or parsed,
     or a failed statement; one error line is written to stderr and nothing to
     stdout.
  2  A usage error, such as an unknown flag, an invalid flag value, no PATH or
     no --metric; nothing is opened.
  3  A statement returned more rows than --max-rows allows; nothing is printed.
  4  A statement ran past --statement-timeout-ms and was stopped; nothing is
     printed.";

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
    /// The metric compiler refused the request, for the reason given.
    Refused(String),
    /// A file or directory given on the command line, such as a verdicts,
    /// glossary or case file or a dataset directory, cannot be read or parsed.
    Input {
        /// The path as given on the command line.
        path: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The evaluation report is written, and a case failed or could not be
    /// graded.
    Unpassed,
    /// A `noetaxis daemon` command failed: the daemon refused the request,
    /// closed the event stream, or could not be found or reached.
    Daemon(daemon_client::ClientError),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => write!(f, "{error}"),
            Self::Output(error) => write!(f, "cannot write to stdout: {error}"),
            Self::Refused(reason) => write!(f, "{reason}"),
            Self::Input { path, reason } => write!(f, "{path}: {reason}"),
            Self::Unpassed => write!(f, "a case did not pass"),
            Self::Daemon(error) => write!(f, "{error}"),
        }
    }
}

impl Failure {
    /// The failure of the input at `path`, for `reason`.
    fn input(path: &Path, reason: impl Into<String>) -> Self {
        Self::Input {
            path: path.display().to_string(),
            reason: reason.into(),
        }
    }

    /// The failure of the input file at `path` that the core could not parse; a
    /// configuration error names the JSON path at fault.
    fn unparsable(path: &Path, error: noetaxis_core::Error) -> Self {
        let reason = match error {
            noetaxis_core::Error::Config { field, message } => format!("{field}: {message}"),
            other => other.to_string(),
        };
        Self::input(path, reason)
    }
}

/// The text of the input file at `path`.
fn read_input(path: &Path) -> Result<String, Failure> {
    fs::read_to_string(path)
        .map_err(|error| Failure::input(path, format!("cannot read the file: {error}")))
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
        // The report on stdout already says which cases did not pass.
        Err(Failure::Unpassed) => ExitCode::FAILURE,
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
        Command::Profile {
            sources,
            limits,
            budget,
        } => {
            let profile_options = budget.profile_options();
            let report = analyze(&sources, &limits, |connection, tables, options| {
                profile_tables(connection, tables, options, &profile_options)
            })?;
            intelligence::write_profile(&mut io::stdout().lock(), &report)?;
            Ok(())
        }
        Command::Discover {
            sources,
            limits,
            budget,
            graph: None,
        } => {
            let profile_options = budget.profile_options();
            // One observation time for every relationship of the run.
            let observed_at = SystemTime::now();
            let discovery = analyze(&sources, &limits, |connection, tables, options| {
                discover_tables(connection, &tables, options, &profile_options, observed_at)
            })?;
            intelligence::write_discovery(&mut io::stdout().lock(), &discovery)?;
            Ok(())
        }
        Command::Discover {
            sources,
            limits,
            budget,
            graph: Some(graph),
        } => {
            // The graph file is checked, and created, before any source is
            // opened.
            let mut store = GraphStore::create_or_open(&graph)?;
            let profile_options = budget.profile_options();
            // One observation time for every relationship of the run, printed
            // and recorded.
            let observed_at = SystemTime::now();
            let (discovery, recorded) =
                analyze(&sources, &limits, |connection, tables, options| {
                    let discovery = discover_tables(
                        connection,
                        &tables,
                        options,
                        &profile_options,
                        observed_at,
                    )?;
                    let recorded = store.record_discovery(
                        connection,
                        tables,
                        options,
                        &profile_options,
                        observed_at,
                    )?;
                    Ok::<_, noetaxis_core::Error>((discovery, recorded))
                })?;
            intelligence::write_discovery(&mut io::stdout().lock(), &discovery)?;
            let mut stderr = io::stderr().lock();
            for conflict in &recorded.conflicts {
                writeln!(stderr, "conflict: {}: {}", conflict.key, conflict.reason)?;
            }
            stderr.flush()?;
            Ok(())
        }
        Command::Graph {
            action: GraphAction::Show { graph },
        } => {
            let store = GraphStore::open_existing(&graph.path)?;
            graph::write_show(&mut io::stdout().lock(), &store)
        }
        Command::Graph {
            action: GraphAction::Accept { key, graph },
        } => decide(&graph, &key, Verdict::Accepted),
        Command::Graph {
            action: GraphAction::Reject { key, graph },
        } => decide(&graph, &key, Verdict::Rejected),
        Command::Graph {
            action: GraphAction::ImportDatactx { dir, source, graph },
        } => graph_import::import_datactx(&dir, source.as_deref(), &graph.path),
        Command::Graph {
            action: GraphAction::Export { graph },
        } => graph_import::export(&graph.path),
        Command::Graph {
            action: GraphAction::Import { file, graph },
        } => graph_import::import_portable(&file, &graph.path),
        Command::Model {
            sources,
            limits,
            budget,
            curation,
        } => {
            let prepared = prepare_sources(&sources, &limits, &budget, &curation)?;
            semantic::write_model(&mut io::stdout().lock(), &prepared.model)?;
            Ok(())
        }
        Command::Resolve {
            sources,
            term,
            limits,
            budget,
            curation,
        } => {
            let prepared = prepare_sources(&sources, &limits, &budget, &curation)?;
            let catalog = build_term_catalog(&prepared.model);
            let matches = resolve_terms(&catalog, &term, &ResolveOptions::default());
            semantic::write_matches(&mut io::stdout().lock(), &matches)?;
            Ok(())
        }
        Command::Metric {
            sources,
            metric,
            dimensions,
            limits,
            budget,
            curation,
        } => {
            let prepared = prepare_sources(&sources, &limits, &budget, &curation)?;
            let request = MetricRequest {
                metric,
                dimensions,
                filters: Vec::new(),
            };
            match compile_metric(&prepared.model, &prepared.relationships, &request) {
                CompileResult::Compiled { sql } => {
                    let mut stdout = io::stdout().lock();
                    writeln!(stdout, "{sql}")?;
                    stdout.flush()?;
                    Ok(())
                }
                CompileResult::Refused { reason } => Err(Failure::Refused(reason)),
            }
        }
        Command::Eval {
            suite:
                EvalSuite::Engine {
                    dataset,
                    cases_file,
                    glossary,
                    limits,
                    budget,
                },
        } => eval::run_engine(
            &dataset,
            &cases_file,
            glossary.as_deref(),
            &limits,
            &budget.profile_options(),
        ),
        Command::Daemon(args) => daemon_client::run(args),
        Command::Mcp(args) => mcp::run(args),
    }
}

/// Profiles `tables` with `profile_options` and discovers the relationships
/// between them, observed at `observed_at`, as `noetaxis discover` prints them:
/// the observations of profiling, then those of discovery.
fn discover_tables(
    connection: &mut dyn Connection,
    tables: &[&TableMetadata],
    options: &QueryOptions,
    profile_options: &ProfileOptions,
    observed_at: SystemTime,
) -> noetaxis_core::Result<Discovery> {
    let report = profile_tables(connection, tables.iter().copied(), options, profile_options)?;
    let discovery = discover_relationships(
        connection,
        tables.iter().copied(),
        &report.profiles,
        options,
        observed_at,
    )?;
    let mut observations = report.observations;
    observations.extend(discovery.observations);
    Ok(Discovery {
        relationships: discovery.relationships,
        observations,
    })
}

/// Records `verdict` on the relationship `key` of the existing graph file
/// `graph`, by `cli` at the current time, and prints the decision.
fn decide(graph: &GraphFile, key: &str, verdict: Verdict) -> Result<(), Failure> {
    let mut store = GraphStore::open_existing(&graph.path)?;
    let record = store.decide(key, verdict, "cli", SystemTime::now())?;
    graph::write_decision(&mut io::stdout().lock(), &record)?;
    Ok(())
}

/// Reads the curation `files`, then profiles `sources` within the row budget of
/// `budget`, discovers their relationships, applies the verdicts, builds the
/// semantic model and merges the glossary in one connection, as [`prepare`]
/// does.
///
/// The files are read and parsed before any source is opened, so a file that
/// cannot be read or parsed fails the run before any statement.
/// The overrides of the verdicts file are resolved to the tables of the source
/// once it is open and its tables discovered, before any table is profiled,
/// and one that names no table of the source fails the run with an error
/// naming the file.
/// Every relationship and override is observed at one time, taken once from
/// the system clock.
fn prepare_sources(
    sources: &[String],
    limits: &Limits,
    budget: &RowBudget,
    files: &CurationFiles,
) -> Result<Prepared, Failure> {
    let loaded = files.load()?;
    let profile_options = budget.profile_options();
    let observed_at = SystemTime::now();
    analyze(sources, limits, |connection, tables, options| {
        let curation = loaded.resolve(&tables, observed_at)?;
        Ok(prepare(
            connection,
            tables,
            options,
            &profile_options,
            &curation,
            observed_at,
        )?)
    })
}

/// Plans `sources`, builds the connector of the engine they route to, with the
/// DuckDB limits of `limits`, and runs `compute` in one connection with the
/// query options of `limits`.
///
/// A `--duckdb-*` flag is refused before any connector is built when the
/// sources do not run on embedded DuckDB.
/// The result of `compute` is returned only once every statement has finished,
/// so a command that prints it after a failed run writes nothing to stdout.
/// Every error of the core is returned as `E`, the error of `compute`.
fn analyze<T, E: From<noetaxis_core::Error>>(
    sources: &[String],
    limits: &Limits,
    compute: impl FnOnce(&mut dyn Connection, Vec<&TableMetadata>, &QueryOptions) -> Result<T, E>,
) -> Result<T, E> {
    let (decision, configs) = plan(sources)?;
    let engine = decision.engine();
    if let Some(flag) = limits.duckdb_flag()
        && engine != Engine::DuckDb
    {
        return Err(noetaxis_core::Error::config(
            flag,
            format!(
                "applies only to sources that run on embedded DuckDB, \
                 and these sources run on {engine}"
            ),
        )
        .into());
    }
    let stems = intelligence::file_stems(&configs);
    let options = limits.query_options();
    match engine {
        Engine::Sqlite => analyze_with(
            SqliteConnector::from_configs(configs)?,
            &stems,
            &options,
            compute,
        ),
        Engine::DuckDb => analyze_with(
            DuckDbConnector::from_configs(configs)?
                .with_limits(limits.duckdb_limits().unwrap_or_default()),
            &stems,
            &options,
            compute,
        ),
        Engine::Postgres => analyze_with(
            postgres_connector(sources, &configs)?,
            &stems,
            &options,
            compute,
        ),
    }
}

/// Runs `compute` through the connector interface alone, in one connection
/// that holds every source, on every table of the source: the tables of data
/// files in the order of `stems`, then any other table in discovery order.
fn analyze_with<C: Connector, T, E: From<noetaxis_core::Error>>(
    connector: C,
    stems: &[String],
    options: &QueryOptions,
    compute: impl FnOnce(&mut dyn Connection, Vec<&TableMetadata>, &QueryOptions) -> Result<T, E>,
) -> Result<T, E> {
    let mut connection = connector.connect()?;
    let metadata = connection.discover()?;
    let tables = intelligence::ordered_tables(&metadata, stems);
    compute(&mut connection, tables, options)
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
    use noetaxis_core::intelligence::ProfileOptions;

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
    fn help_lists_profile_and_discover() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("profile"), "{help}");
        assert!(help.contains("discover"), "{help}");
    }

    /// The sources, limits and row budget of a parsed `profile` or `discover`
    /// command.
    fn intelligence_args(args: &[&str]) -> (Vec<String>, Limits, RowBudget) {
        match parse(args) {
            Command::Profile {
                sources,
                limits,
                budget,
            }
            | Command::Discover {
                sources,
                limits,
                budget,
                ..
            } => (sources, limits, budget),
            other => panic!("parsed as another command: {other:?}"),
        }
    }

    #[test]
    fn profile_and_discover_take_one_or_more_paths_and_the_limit_flags() {
        for command in ["profile", "discover"] {
            let (sources, limits, budget) = intelligence_args(&["noetaxis", command, "a.csv"]);
            assert_eq!(sources, ["a.csv"]);
            assert_eq!(limits.query_options(), QueryOptions::default());
            assert_eq!(limits.duckdb_limits(), None);
            assert_eq!(budget.profile_options(), ProfileOptions::default());

            let (sources, limits, budget) = intelligence_args(&[
                "noetaxis",
                command,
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
                "--row-budget",
                "500",
                "a.csv",
                "data/b.csv",
                "c.parquet",
            ]);
            assert_eq!(sources, ["a.csv", "data/b.csv", "c.parquet"]);
            assert_eq!(budget.profile_options(), ProfileOptions { row_budget: 500 });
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

            let error = Cli::try_parse_from(["noetaxis", command]).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{command}");
            let error = Cli::try_parse_from(["noetaxis", command, "--statement-timeout-ms", "200"])
                .unwrap_err();
            assert_eq!(error.exit_code(), 2, "{command}");
            let error =
                Cli::try_parse_from(["noetaxis", command, "--max-rows", "0", "a.csv"]).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{command}");
            for budget in ["0", "many", "1.5"] {
                let error =
                    Cli::try_parse_from(["noetaxis", command, "--row-budget", budget, "a.csv"])
                        .unwrap_err();
                assert_eq!(error.exit_code(), 2, "{command} --row-budget {budget}");
            }
        }
        assert!(matches!(
            parse(&["noetaxis", "profile", "a.csv"]),
            Command::Profile { .. }
        ));
        assert!(matches!(
            parse(&["noetaxis", "discover", "a.csv"]),
            Command::Discover { graph: None, .. }
        ));
    }

    #[test]
    fn discover_takes_an_optional_graph_file() {
        match parse(&[
            "noetaxis",
            "discover",
            "a.csv",
            "b.csv",
            "--graph",
            "work/graph.db",
            "--row-budget",
            "500",
        ]) {
            Command::Discover {
                sources,
                budget,
                graph,
                ..
            } => {
                assert_eq!(sources, ["a.csv", "b.csv"]);
                assert_eq!(budget.profile_options(), ProfileOptions { row_budget: 500 });
                assert_eq!(graph, Some(PathBuf::from("work/graph.db")));
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        for args in [
            &["noetaxis", "discover", "a.csv", "--graph"][..],
            &["noetaxis", "discover", "--graph", "graph.db"],
            &[
                "noetaxis", "discover", "a.csv", "--graph", "a.db", "--graph", "b.db",
            ],
            &["noetaxis", "profile", "a.csv", "--graph", "graph.db"],
        ] {
            let error = Cli::try_parse_from(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn graph_commands_take_a_graph_file_and_a_key() {
        let graph = GraphFile {
            path: PathBuf::from("work/graph.db"),
        };
        match parse(&["noetaxis", "graph", "show", "--graph", "work/graph.db"]) {
            Command::Graph {
                action: GraphAction::Show { graph: parsed },
            } => assert_eq!(parsed, graph),
            other => panic!("parsed as another command: {other:?}"),
        }
        for (command, verdict) in [("accept", Verdict::Accepted), ("reject", Verdict::Rejected)] {
            let (key, parsed, parsed_verdict) = match parse(&[
                "noetaxis",
                "graph",
                command,
                "inv.acct_id->acct.id",
                "--graph",
                "work/graph.db",
            ]) {
                Command::Graph {
                    action: GraphAction::Accept { key, graph },
                } => (key, graph, Verdict::Accepted),
                Command::Graph {
                    action: GraphAction::Reject { key, graph },
                } => (key, graph, Verdict::Rejected),
                other => panic!("parsed as another command: {other:?}"),
            };
            assert_eq!(key, "inv.acct_id->acct.id");
            assert_eq!(parsed, graph);
            assert_eq!(parsed_verdict, verdict);
        }
        for args in [
            &["noetaxis", "graph"][..],
            &["noetaxis", "graph", "show"],
            &["noetaxis", "graph", "show", "a.csv", "--graph", "graph.db"],
            &["noetaxis", "graph", "accept", "a.b->c.d"],
            &["noetaxis", "graph", "accept", "--graph", "graph.db"],
            &[
                "noetaxis", "graph", "reject", "a.b->c.d", "e.f->g.h", "--graph", "graph.db",
            ],
            &["noetaxis", "graph", "drop", "--graph", "graph.db"],
        ] {
            let error = Cli::try_parse_from(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn graph_import_and_export_commands_take_their_input_and_a_graph_file() {
        let target = TargetGraphFile {
            path: PathBuf::from("work/graph.db"),
        };
        for (args, expected_source) in [
            (
                &[
                    "noetaxis",
                    "graph",
                    "import-datactx",
                    "data/shop/.datactx",
                    "--graph",
                    "work/graph.db",
                ][..],
                None,
            ),
            (
                &[
                    "noetaxis",
                    "graph",
                    "import-datactx",
                    "--source",
                    "shop",
                    "--graph",
                    "work/graph.db",
                    "data/shop/.datactx",
                ],
                Some("shop"),
            ),
        ] {
            match parse(args) {
                Command::Graph {
                    action: GraphAction::ImportDatactx { dir, source, graph },
                } => {
                    assert_eq!(dir, PathBuf::from("data/shop/.datactx"));
                    assert_eq!(source.as_deref(), expected_source);
                    assert_eq!(graph, target);
                }
                other => panic!("parsed as another command: {other:?}"),
            }
        }
        match parse(&["noetaxis", "graph", "export", "--graph", "work/graph.db"]) {
            Command::Graph {
                action: GraphAction::Export { graph },
            } => assert_eq!(graph.path, PathBuf::from("work/graph.db")),
            other => panic!("parsed as another command: {other:?}"),
        }
        match parse(&[
            "noetaxis",
            "graph",
            "import",
            "export.json",
            "--graph",
            "work/graph.db",
        ]) {
            Command::Graph {
                action: GraphAction::Import { file, graph },
            } => {
                assert_eq!(file, PathBuf::from("export.json"));
                assert_eq!(graph, target);
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        for args in [
            &["noetaxis", "graph", "import-datactx", "data/.datactx"][..],
            &["noetaxis", "graph", "import-datactx", "--graph", "graph.db"],
            &[
                "noetaxis",
                "graph",
                "import-datactx",
                "data/.datactx",
                "--graph",
                "graph.db",
                "--source",
                "",
            ],
            &[
                "noetaxis",
                "graph",
                "import-datactx",
                "data/.datactx",
                "--graph",
                "graph.db",
                "--source",
            ],
            &[
                "noetaxis",
                "graph",
                "import-datactx",
                "a/.datactx",
                "b/.datactx",
                "--graph",
                "graph.db",
            ],
            &["noetaxis", "graph", "export"],
            &["noetaxis", "graph", "export", "--graph"],
            &["noetaxis", "graph", "export", "graph.db"],
            &[
                "noetaxis", "graph", "export", "out.json", "--graph", "graph.db",
            ],
            &["noetaxis", "graph", "import", "export.json"],
            &["noetaxis", "graph", "import", "--graph", "graph.db"],
            &[
                "noetaxis", "graph", "import", "a.json", "b.json", "--graph", "graph.db",
            ],
            &[
                "noetaxis", "graph", "import", "a.json", "--graph", "graph.db", "--source", "shop",
            ],
        ] {
            let error = Cli::try_parse_from(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn help_documents_the_graph_import_and_export_commands() {
        let graph_help = Cli::command()
            .find_subcommand_mut("graph")
            .unwrap()
            .render_help()
            .to_string();
        for name in ["import-datactx", "export", "import"] {
            assert!(graph_help.contains(name), "{graph_help}");
        }
        let mut command = Cli::command();
        let mut long_help = |name: &str| {
            command
                .find_subcommand_mut("graph")
                .unwrap()
                .find_subcommand_mut(name)
                .unwrap()
                .render_long_help()
                .to_string()
        };
        let common = [
            "--graph <FILE>",
            "No source is opened",
            "JSON",
            "Exit status:",
            "1  An error",
            "2  A usage error",
        ];

        let import_datactx = long_help("import-datactx");
        for text in common.iter().chain(&[
            "<DIR>",
            "--source <NAME>",
            "schema.json, relationships.json and\nsemantic-model.json",
            "verdicts.json and\nglossary.json",
            "term-embeddings.json",
            "semantic-model.yaml",
            "inspect-summary.md",
            "nothing is written into DIR",
            "before the graph file is opened\nor created",
            "import:verdicts.json",
            "status generated",
            "importedFrom",
            "one transaction",
            "{\"source\",\"revision\",\"relationships\",\"entities\",\"decisions\",\"glossaryTerms\"}",
            "0  The folder was imported",
            "a path inside a .datactx folder",
            "no DIR or no --graph",
        ]) {
            let text = text.replace('\n', " ");
            let help = import_datactx.replace('\n', " ");
            assert!(
                help.contains(&text),
                "graph import-datactx help lacks {text:?}:\n{import_datactx}"
            );
        }

        let export = long_help("export");
        for text in common.iter().chain(&[
            "{\"format\",\"formatVersion\",\"graphSchemaVersion\",\"source\",",
            "\"revisions\":[{\"number\",\"observedAt\",\"nodes\",\"edges\",\"conflicts\"}]",
            "\"decisions\":[{\"key\",\"relationship\",\"verdict\",\"recordedBy\",\"decidedAt\",\"facts\",\"node\"}],\"items\"}",
            "docs/graph-export-format.md",
            "importedFrom",
            "same bytes",
            "0  The document was printed",
        ]) {
            assert!(
                export.contains(text),
                "graph export help lacks {text:?}:\n{export}"
            );
        }

        let import = long_help("import");
        for text in common.iter().chain(&[
            "<FILE>",
            "formatVersion",
            "graphSchemaVersion",
            "never merged",
            "one transaction",
            "{\"source\",\"revisions\",\"decisions\",\"items\"}",
            "0  The document was imported",
            "no FILE or no --graph",
        ]) {
            let text = text.replace('\n', " ");
            let help = import.replace('\n', " ");
            assert!(
                help.contains(&text),
                "graph import help lacks {text:?}:\n{import}"
            );
        }
    }

    #[test]
    fn help_documents_the_graph_commands() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("graph"), "{help}");
        let mut command = Cli::command();
        let common = [
            "--graph <FILE>",
            "No source is opened",
            "JSON",
            "Exit status:",
            "1  An error",
            "2  A usage error",
        ];
        let mut long_help = |name: &str| {
            command
                .find_subcommand_mut("graph")
                .unwrap()
                .find_subcommand_mut(name)
                .unwrap()
                .render_long_help()
                .to_string()
        };

        let show = long_help("show");
        for text in common.iter().chain(&[
            "{\"schemaVersion\",\"source\",\"revision\",\"observedAt\",",
            "\"relationships\":[{\"key\",\"from\":{\"table\",\"column\"},\"to\":{\"table\",\"column\"},",
            "\"status\",\"decision\",\"decidedBy\",\"decidedAt\",\"confidence\",\"cardinality\",\"kind\",\"stale\",",
            "\"conflicts\":[{\"reason\",\"revision\"}]}]",
            "\"entities\":[{\"name\",\"table\",\"status\",\"confidence\",\"belongsTo\",\"hasMany\",\"hasOne\"}]}",
            "confidence descending, then by key ascending",
            "confidence and cardinality are null for an approved relationship",
            "endpoint-missing or overlap-below-floor",
            "same bytes",
            "0  The document was printed",
        ]) {
            assert!(show.contains(text), "graph show help lacks {text:?}:\n{show}");
        }
        for (name, decision) in [("accept", "accepted"), ("reject", "rejected")] {
            let help = long_help(name);
            for text in common.iter().chain(&[
                "<KEY>",
                "from_table.from_column->to_table.to_column",
                "{\"key\",\"status\",\"decision\"}",
                "status approved",
                decision,
                "the graph is unchanged",
                "0  The decision was recorded",
            ]) {
                assert!(
                    help.contains(text),
                    "graph {name} help lacks {text:?}:\n{help}"
                );
            }
        }

        let discover = Cli::command()
            .find_subcommand_mut("discover")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in [
            "--graph <FILE>",
            "one new revision",
            ".datactx",
            "same bytes as without --graph",
            "conflict: <key>: <reason>",
            "endpoint-missing",
            "overlap-below-floor",
            "graph file that cannot be created, opened or written",
        ] {
            assert!(
                discover.contains(text),
                "discover help lacks {text:?}:\n{discover}"
            );
        }
    }

    #[test]
    fn help_documents_profile_and_discover() {
        let mut command = Cli::command();
        let common = [
            "<PATH>",
            "read-only",
            "CSV",
            "Parquet",
            "JSON",
            "file stem",
            "postgres://",
            "JSON document",
            "same bytes",
            "--max-batch-rows <N>",
            "--max-rows <N>",
            "--statement-timeout-ms <MS>",
            "--duckdb-memory-limit <SIZE>",
            "--duckdb-threads <N>",
            "--row-budget <ROWS>",
            "[default: 1000000]",
            "sampleSize is the",
            "observations",
            "never changes the exit status",
            "Exit status:",
            "0  Every statement ran",
            "1  An error",
            "2  A usage error",
            "3  A statement returned more rows than --max-rows allows",
            "4  A statement ran past --statement-timeout-ms",
        ];
        let profile = command
            .find_subcommand_mut("profile")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in common.iter().chain(&[
            "\"tableName\"",
            "\"rowCount\"",
            "\"columnCount\"",
            "\"name\",\"type\",\"kind\"",
            "\"nullCount\"",
            "\"nullPercent\"",
            "\"distinctCount\"",
            "\"min\",\"max\",\"avg\"",
            "\"topValues\":[{\"value\",\"count\"}]",
            "\"exactness\":{\"nullCount\",\"distinctCount\",\"min\",\"max\",\"avg\",\"topValues\"}",
            "\"rowCountExactness\",\"sampleSize\"}]",
            "\"observations\":[{\"schema\",\"table\",\"column\",\"kind\",\"reason\"}]}",
            "numeric, date, boolean, text and other",
            "argument order",
            "exact",
            "sampled",
            "estimated",
            "permission-denied",
            "column-skipped",
        ]) {
            assert!(
                profile.contains(text),
                "profile help lacks {text:?}:\n{profile}"
            );
        }
        let discover = command
            .find_subcommand_mut("discover")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in common.iter().chain(&[
            "\"key\"",
            "\"from\":{\"table\",\"column\"},\"to\":{\"table\",\"column\"}",
            "\"confidence\"",
            "\"cardinality\"",
            "{\"valueOverlap\",\"nameSimilarity\",\"typeMatch\",\"cardinalityShape\"}",
            "from_table.from_column->to_table.to_column",
            "many-to-one or one-to-one",
            "confidence descending, then by key ascending",
            "\"kind\",\"provenance\":{\"source\",\"constraint\"},\"observedAt\"}]",
            "\"observations\":[{\"schema\",\"table\",\"column\",\"kind\",\"reason\"}]}",
            "declared",
            "inferred",
            "Unix milliseconds",
            "apart from observedAt",
            "cross-source discovery is out of scope until Phase 8",
            "composite-foreign-key",
            "foreign-key-unprofiled",
            "ambiguous-table-name",
        ]) {
            assert!(
                discover.contains(text),
                "discover help lacks {text:?}:\n{discover}"
            );
        }
    }

    #[test]
    fn help_lists_model_resolve_and_metric() {
        let help = Cli::command().render_help().to_string();
        for command in ["model", "resolve", "metric"] {
            assert!(help.contains(command), "{command}: {help}");
        }
    }

    /// The sources, limits, row budget and curation files of a parsed `model`,
    /// `resolve` or `metric` command.
    fn semantic_args(args: &[&str]) -> (Vec<String>, Limits, RowBudget, CurationFiles) {
        match parse(args) {
            Command::Model {
                sources,
                limits,
                budget,
                curation,
            }
            | Command::Resolve {
                sources,
                limits,
                budget,
                curation,
                ..
            }
            | Command::Metric {
                sources,
                limits,
                budget,
                curation,
                ..
            } => (sources, limits, budget, curation),
            other => panic!("parsed as another command: {other:?}"),
        }
    }

    #[test]
    fn model_resolve_and_metric_take_paths_limits_and_curation_files() {
        let required: [(&str, &[&str]); 3] = [
            ("model", &[]),
            ("resolve", &["--term", "order items"]),
            ("metric", &["--metric", "customers_count"]),
        ];
        for (command, flags) in required {
            let mut args = vec!["noetaxis", command];
            args.extend_from_slice(flags);
            args.push("a.csv");
            let (sources, limits, budget, curation) = semantic_args(&args);
            assert_eq!(sources, ["a.csv"]);
            assert_eq!(limits.query_options(), QueryOptions::default());
            assert_eq!(limits.duckdb_limits(), None);
            assert_eq!(budget.profile_options(), ProfileOptions::default());
            assert_eq!(curation, CurationFiles::default());

            let mut args = vec![
                "noetaxis",
                command,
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
                "--row-budget",
                "500",
                "--verdicts",
                "curation/verdicts.json",
                "--glossary",
                "curation/glossary.json",
            ];
            args.extend_from_slice(flags);
            args.extend(["a.csv", "data/b.csv", "c.parquet"]);
            let (sources, limits, budget, curation) = semantic_args(&args);
            assert_eq!(sources, ["a.csv", "data/b.csv", "c.parquet"]);
            assert_eq!(budget.profile_options(), ProfileOptions { row_budget: 500 });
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
            assert_eq!(
                curation.verdicts.as_deref(),
                Some(std::path::Path::new("curation/verdicts.json"))
            );
            assert_eq!(
                curation.glossary.as_deref(),
                Some(std::path::Path::new("curation/glossary.json"))
            );

            // No PATH, an unknown flag, an invalid limit or a flag without its
            // value is a usage error.
            let mut usage_errors = vec![vec!["noetaxis", command]];
            let mut no_path = vec!["noetaxis", command];
            no_path.extend_from_slice(flags);
            usage_errors.push(no_path);
            for extra in [
                &["--max-rows", "0", "a.csv"][..],
                &["--row-budget", "0", "a.csv"],
                &["--no-such-flag", "a.csv"],
                &["a.csv", "--glossary"],
            ] {
                let mut args = vec!["noetaxis", command];
                args.extend_from_slice(flags);
                args.extend_from_slice(extra);
                usage_errors.push(args);
            }
            for args in usage_errors {
                let error = Cli::try_parse_from(&args).unwrap_err();
                assert_eq!(error.exit_code(), 2, "{args:?}");
            }
        }
    }

    #[test]
    fn resolve_takes_one_term() {
        match parse(&[
            "noetaxis",
            "resolve",
            "a.csv",
            "b.csv",
            "--term",
            "order items",
        ]) {
            Command::Resolve { sources, term, .. } => {
                assert_eq!(sources, ["a.csv", "b.csv"]);
                assert_eq!(term, "order items");
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        let error = Cli::try_parse_from(["noetaxis", "resolve", "a.csv"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error =
            Cli::try_parse_from(["noetaxis", "resolve", "--term", "a", "--term", "b", "a.csv"])
                .unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn metric_takes_one_metric_and_dimensions_in_order() {
        match parse(&[
            "noetaxis",
            "metric",
            "a.csv",
            "--metric",
            "sum_quantity",
            "--dimension",
            "plan",
            "--dimension",
            "region",
        ]) {
            Command::Metric {
                sources,
                metric,
                dimensions,
                ..
            } => {
                assert_eq!(sources, ["a.csv"]);
                assert_eq!(metric, "sum_quantity");
                assert_eq!(dimensions, ["plan", "region"]);
            }
            other => panic!("parsed as another command: {other:?}"),
        }
        match parse(&["noetaxis", "metric", "--metric", "customers_count", "a.csv"]) {
            Command::Metric { dimensions, .. } => assert!(dimensions.is_empty()),
            other => panic!("parsed as another command: {other:?}"),
        }
        let error = Cli::try_parse_from(["noetaxis", "metric", "a.csv"]).unwrap_err();
        assert_eq!(error.exit_code(), 2);
        let error = Cli::try_parse_from([
            "noetaxis",
            "metric",
            "--metric",
            "m",
            "a.csv",
            "--dimension",
        ])
        .unwrap_err();
        assert_eq!(error.exit_code(), 2);
    }

    #[test]
    fn help_documents_model_resolve_and_metric() {
        let mut command = Cli::command();
        let common = [
            "<PATH>",
            "read-only",
            "file stem",
            "--verdicts <FILE>",
            "--glossary <FILE>",
            "--max-batch-rows <N>",
            "--max-rows <N>",
            "--statement-timeout-ms <MS>",
            "--duckdb-memory-limit <SIZE>",
            "--duckdb-threads <N>",
            "--row-budget <ROWS>",
            "[default: 1000000]",
            "Exit status:",
            "2  A usage error",
            "3  A statement returned more rows than --max-rows allows",
            "4  A statement ran past --statement-timeout-ms",
        ];
        let mut long_help = |name: &str| {
            command
                .find_subcommand_mut(name)
                .unwrap()
                .render_long_help()
                .to_string()
        };

        let model = long_help("model");
        for text in common.iter().chain(&[
            "JSON document",
            "same bytes",
            "verdicts of --verdicts are applied",
            "glossary of --glossary",
            "{\"entities\":[{\"name\",\"table\",\"description\",\"synonyms\",",
            "\"dimensions\":[{\"name\",\"column\",\"kind\",\"grain\",\"values\",\"description\",\"synonyms\"}]",
            "\"measures\":[{\"name\",\"agg\",\"column\",\"grain\",\"description\",\"synonyms\"}]",
            "\"belongsTo\",\"hasMany\",\"hasOne\"}]}",
            "written only when it is set",
            "0  Every statement ran and the document was printed",
            "1  An error",
            "a verdicts or glossary file",
        ]) {
            assert!(model.contains(text), "model help lacks {text:?}:\n{model}");
        }

        let resolve = long_help("resolve");
        for text in common.iter().chain(&[
            "--term <TERM>",
            "JSON document",
            "{\"matches\":[{\"term\",\"kind\",\"target\":{\"entity\",\"table\",\"column\",\"metric\"},\"resolvesTo\",\"score\"}]}",
            "entity, synonym, dimension or measure",
            "prints {\"matches\":[]} and exits 0",
            "0  Every statement ran and the document was printed",
            "1  An error",
        ]) {
            assert!(
                resolve.contains(text),
                "resolve help lacks {text:?}:\n{resolve}"
            );
        }

        let metric = long_help("metric");
        for text in common.iter().chain(&[
            "--metric <NAME>",
            "--dimension <NAME>",
            "SQL on one line followed by one newline",
            "fan the measure out",
            "more than one key",
            "refused, never compiled",
            "0  Every statement ran and the SQL was printed",
            "1  The metric was refused",
            "one error line is written to stderr and nothing to\n     stdout",
        ]) {
            assert!(
                metric.contains(text),
                "metric help lacks {text:?}:\n{metric}"
            );
        }
    }

    /// The dataset, case file, glossary, limits and row budget of a parsed
    /// `eval engine` command.
    fn eval_engine_args(args: &[&str]) -> (PathBuf, PathBuf, Option<PathBuf>, Limits, RowBudget) {
        match parse(args) {
            Command::Eval {
                suite:
                    EvalSuite::Engine {
                        dataset,
                        cases_file,
                        glossary,
                        limits,
                        budget,
                    },
            } => (dataset, cases_file, glossary, limits, budget),
            other => panic!("parsed as another command: {other:?}"),
        }
    }

    #[test]
    fn eval_engine_defaults_to_the_committed_dataset_and_cases_without_a_glossary() {
        let (dataset, cases_file, glossary, limits, budget) =
            eval_engine_args(&["noetaxis", "eval", "engine"]);
        assert_eq!(dataset, PathBuf::from("evals/dataset"));
        assert_eq!(cases_file, PathBuf::from("evals/cases/engine.json"));
        assert_eq!(glossary, None);
        assert_eq!(limits.query_options(), QueryOptions::default());
        assert_eq!(limits.duckdb_limits(), None);
        assert_eq!(budget.profile_options(), ProfileOptions::default());
    }

    #[test]
    fn eval_engine_takes_a_dataset_a_case_file_a_glossary_and_the_limit_flags() {
        let (dataset, cases_file, glossary, limits, budget) = eval_engine_args(&[
            "noetaxis",
            "eval",
            "engine",
            "--dataset",
            "data/hard",
            "--cases-file",
            "cases/hard.json",
            "--glossary",
            "curation/glossary.json",
            "--max-rows",
            "3",
            "--statement-timeout-ms",
            "200",
            "--duckdb-threads",
            "2",
            "--row-budget",
            "500",
        ]);
        assert_eq!(budget.profile_options(), ProfileOptions { row_budget: 500 });
        assert_eq!(dataset, PathBuf::from("data/hard"));
        assert_eq!(cases_file, PathBuf::from("cases/hard.json"));
        assert_eq!(glossary, Some(PathBuf::from("curation/glossary.json")));
        let options = limits.query_options();
        assert_eq!(options.max_rows.map(std::num::NonZeroUsize::get), Some(3));
        assert_eq!(
            options.statement_timeout,
            Some(std::time::Duration::from_millis(200))
        );
        assert_eq!(limits.duckdb_limits().unwrap().threads.get(), 2);

        // A missing suite, an unknown suite, a positional PATH, an unknown flag,
        // an invalid limit or a flag without its value is a usage error.
        for args in [
            &["noetaxis", "eval"][..],
            &["noetaxis", "eval", "agent"],
            &["noetaxis", "eval", "engine", "a.csv"],
            &["noetaxis", "eval", "engine", "--no-such-flag"],
            &["noetaxis", "eval", "engine", "--max-rows", "0"],
            &["noetaxis", "eval", "engine", "--row-budget", "0"],
            &["noetaxis", "eval", "engine", "--dataset"],
            &["noetaxis", "eval", "engine", "--cases-file"],
            &["noetaxis", "eval", "engine", "--glossary"],
            &["noetaxis", "eval", "engine", "--verdicts", "v.json"],
        ] {
            let error = Cli::try_parse_from(args).unwrap_err();
            assert_eq!(error.exit_code(), 2, "{args:?}");
        }
    }

    #[test]
    fn help_documents_eval_engine() {
        let help = Cli::command().render_help().to_string();
        assert!(help.contains("eval"), "{help}");
        let mut command = Cli::command();
        let engine = command
            .find_subcommand_mut("eval")
            .unwrap()
            .find_subcommand_mut("engine")
            .unwrap()
            .render_long_help()
            .to_string();
        for text in [
            "--dataset <DIR>",
            "[default: evals/dataset]",
            "--cases-file <FILE>",
            "[default: evals/cases/engine.json]",
            "--glossary <FILE>",
            "--max-rows <N>",
            "--statement-timeout-ms <MS>",
            "--row-budget <ROWS>",
            "relationship",
            "entity",
            "metric",
            "term",
            "ascending file-name order",
            "read-only",
            "pass, fail or error",
            "first line of the detail",
            "indented by two spaces",
            "engine: <passed>/<total> passed (<percent>%)",
            "same bytes",
            "Exit status:",
            "0  Every case passed",
            "1  A case failed or could not be graded",
            "2  A usage error",
        ] {
            assert!(
                engine.contains(text),
                "eval engine help lacks {text:?}:\n{engine}"
            );
        }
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
