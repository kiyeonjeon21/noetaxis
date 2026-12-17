//! A read-only PostgreSQL connector, built only with the `postgres` feature.
//!
//! The connector implements the synchronous [`Connector`] and [`Connection`]
//! traits on the asynchronous `tokio-postgres` driver, with TLS from rustls.
//!
//! # Configuration
//!
//! A source is a `postgres://` or `postgresql://` URL (the scheme is compared
//! ASCII case-insensitively):
//!
//! ```text
//! postgres://[user[:password]@]host[:port][/dbname][?key=value&...]
//! ```
//!
//! - Every component may be percent-encoded, and a password holding `@`, `/`,
//!   `:`, `%`, `?`, `#` or a space must be: `p@ss` is `p%40ss`.
//!   A `+` stays a `+`, as in libpq.
//! - As in libpq, the userinfo ends at the first `@` that comes before any `/`.
//! - The host is a name, an IPv4 address or an IPv6 address in brackets, such as
//!   `[::1]`; it is required.
//!   Unix-domain sockets, several hosts and a URL fragment (`#...`) are refused.
//!   A host name that resolves to several addresses, such as `localhost` to
//!   `127.0.0.1` and `::1`, is tried address by address until one connects;
//!   when none does, the [`Error::Connection`] names each address with its own
//!   failure, so a refused certificate or password is never hidden behind
//!   another address's refused TCP connection.
//! - The port defaults to 5432.
//! - Without a user name, the driver uses the operating-system user name, as
//!   libpq does; without a database name, the server uses the user name.
//! - The query parameters read are `user`, `password`, `sslmode` and
//!   `sslrootcert`, each at most once and never both in the userinfo and as a
//!   parameter.
//!   Any other parameter is [`Error::Config`] naming it.
//!
//! [`PostgresConnector::from_url`] parses such a URL.
//! It moves the password into the [`Secret`] credential of the [`SourceConfig`]
//! and stores as the location the same URL without any password, with the port
//! and `sslmode` written out, such as
//! `postgres://reader@db.example.com:5432/shop?sslmode=verify-full`.
//! [`Connector::from_config`] takes such a configuration directly; a location
//! that still holds a password is [`Error::Config`] on `location`.
//!
//! ## Password sources
//!
//! The password comes from, in order of precedence:
//!
//! 1. the URL, in its userinfo or its `password` parameter, or the credential of
//!    a configuration given to `from_config`;
//! 2. the environment variable `PGPASSWORD`, read once when the connector is
//!    built, only when the URL or the configuration has none.
//!
//! An empty password counts as none.
//! `.pgpass` files and service files are not read.
//! [`PostgresConnector::from_url_with_env`] takes the environment lookup as a
//! function, so a caller or a test can supply `PGPASSWORD` without changing the
//! process environment.
//!
//! The password lives only in a [`Secret`] and is handed to the driver's
//! configuration builder (never parsed from a string) when a connection opens.
//! No error, `Debug` output or log line of this module holds it: errors name the
//! target as `host:port/database`, and every refusal of a URL names the field at
//! fault without echoing its value or the URL.
//!
//! # TLS
//!
//! `sslmode` selects how the connection uses TLS.
//! Three values are implemented; any other value, including libpq's `prefer`,
//! `allow` and `verify-ca` and any misspelling, is [`Error::Config`] on
//! `sslmode` and never falls back to a weaker mode.
//!
//! | `sslmode` | Encrypted | Server certificate |
//! | --- | --- | --- |
//! | `disable` | no | not used |
//! | `require` | yes, or the connection fails | not verified: any certificate is accepted, as libpq does in this mode, though the server must hold its private key |
//! | `verify-full` (the default) | yes, or the connection fails | its chain must lead to a trusted certificate authority and it must name the host of the URL |
//!
//! Without `sslmode`, the mode is `verify-full`, so a URL without it never
//! connects without encryption or to a server it cannot verify.
//! In `verify-full`, `sslrootcert` is the path of a PEM file of the trusted
//! certificate authorities; without it, the Mozilla root certificates of the
//! `webpki-roots` crate are trusted.
//! A file that cannot be read or holds no certificate is [`Error::Connection`].
//! `sslrootcert` with `disable` or `require` is [`Error::Config`], because libpq
//! would then verify the certificate authority, which is `verify-ca`.
//! A certificate that does not verify, such as one for another host name or one
//! signed by an untrusted authority, makes [`Connector::connect`] fail with
//! [`Error::Connection`].
//! Client certificates are not supported.
//!
//! # Read-only access
//!
//! Writes are refused in two independent layers.
//!
//! 1. **The client-side check** runs in [`Connection::execute`] before anything is
//!    sent to the server, and on its own in [`Connection::check_statement`].
//!    A small lexer reads the SQL as PostgreSQL does with
//!    `standard_conforming_strings` on: it skips whitespace, `--` comments and
//!    nested `/* */` comments, and reads `'...'` strings (where `''` is a quote
//!    and a backslash is an ordinary character), `E'...'` strings (where a
//!    backslash escapes the next character), `"quoted identifiers"`,
//!    dollar-quoted strings (`$$...$$`, `$tag$...$tag$`) and parameters such as
//!    `$1` as single pieces, so nothing inside them counts.
//!    A `--` comment ends at a `\n` or a `\r`.
//!    A string continued on a later line (two segments separated only by
//!    whitespace and `--` comments holding at least one newline, such as
//!    `E'a'` and `'b'` on the next line) is one string, and its later segments
//!    are read in the mode of the first, so a continued `E'...'` string keeps its
//!    escapes, as in PostgreSQL.
//!    The SQL must then hold exactly one statement, which
//!    - starts, after any opening parentheses, with `SELECT`, `WITH`, `VALUES`,
//!      `TABLE`, `SHOW` or `EXPLAIN`;
//!    - holds none of the unquoted keywords `INSERT`, `UPDATE`, `DELETE`, `MERGE`
//!      or `INTO` anywhere, which refuses a data-modifying `WITH`,
//!      `SELECT ... INTO` and `SELECT ... FOR UPDATE`; a column or table really
//!      named so must be written in double quotes, such as `"update"`;
//!    - if it starts with `EXPLAIN`, holds no unquoted `ANALYZE` or `ANALYSE`,
//!      because `EXPLAIN ANALYZE` runs the statement;
//!    - if it starts with `EXPLAIN`, holds no quoted identifier in its
//!      parenthesized option list, because PostgreSQL reads `("analyze")` and
//!      `(U&"analyze")` as the `ANALYZE` option;
//!    - if it starts with `EXPLAIN`, explains a query: after the optional
//!      parenthesized option list and the legacy words `ANALYZE`, `ANALYSE` and
//!      `VERBOSE`, the explained statement starts with `SELECT`, `WITH`,
//!      `VALUES`, `TABLE` or an opening parenthesis.
//!      This refuses `EXPLAIN` of `CREATE TABLE ... AS`,
//!      `CREATE MATERIALIZED VIEW`, `REFRESH MATERIALIZED VIEW`, `EXECUTE` and
//!      `DECLARE` whatever the options are.
//!
//!    So `INSERT`, `UPDATE`, `DELETE`, `MERGE`, every DDL statement (`CREATE`,
//!    `ALTER`, `DROP`, `TRUNCATE`, `GRANT`, ...), `COPY` in either direction,
//!    `SET` and `RESET`, transaction control, `CALL`, `DO`, `LOCK`, `PREPARE`,
//!    `EXPLAIN` of anything but a query and any second statement are refused
//!    with [`Error::ReadOnly`], as is SQL with
//!    an unterminated string, quoted identifier or comment, whose end cannot be
//!    known.
//!
//!    A trailing `;` is accepted, as are whitespace, comments and further `;`
//!    after it; only the statement before the first `;` is sent to the server.
//!    SQL without any statement is [`Error::Query`].
//! 2. **The server-side layer.**
//!    Every session starts with the options
//!    `-c default_transaction_read_only=on -c standard_conforming_strings=on`
//!    (and `-c TimeZone=UTC`, see [the session time zone](#the-session-time-zone)),
//!    and [`Connector::connect`] fails with [`Error::Connection`] when the server
//!    does not report both as `on` (a proxy that drops startup options would
//!    otherwise leave the session writable).
//!    Every statement then runs in its own `START TRANSACTION READ ONLY`, through
//!    the extended query protocol, which itself refuses more than one statement,
//!    and the transaction is always rolled back, also after an error or when the
//!    stream is dropped early.
//!    A write that passes the client-side check, such as a `SELECT` calling a
//!    function that inserts rows or `nextval` on a sequence, is refused by the
//!    server with SQLSTATE 25006 (`read_only_sql_transaction`), which surfaces as
//!    [`Error::ReadOnly`] carrying that SQLSTATE and the server's message.
//!
//! Session state changed by a function inside a query does not outlive the
//! query.
//! `SELECT set_config('default_transaction_read_only', 'off', false)` passes the
//! client-side check and runs, but its change is undone by the rollback that
//! ends the query's transaction, so the next query sees `on` again; and that
//! next query runs in its own read-only transaction regardless.
//!
//! ## What a read-only transaction does not stop
//!
//! PostgreSQL's read-only transaction refuses writes to tables and sequences of
//! the database, but not everything with an effect:
//!
//! - functions with side effects outside the transaction, such as `dblink` or a
//!   foreign data wrapper writing to another server, an untrusted procedural
//!   language, or file and program access of a privileged role;
//! - `EXPLAIN ANALYZE` of `CREATE TABLE ... AS`: PostgreSQL creates and fills
//!   the table inside a read-only transaction, and only the rollback removes it,
//!   which is why the client-side check lets `EXPLAIN` explain only a query;
//! - advisory locks (`pg_advisory_lock`), which a session-level lock keeps after
//!   the rollback, and the locks a query takes while it runs;
//! - session settings changed by a function call, within the query that changes
//!   them (the rollback undoes them afterwards);
//! - resource consumption: a query can read much, sort on disk or hold back
//!   vacuum; only its rows and its statement time can be bounded, see
//!   [Limits](#limits).
//!
//! Use a role that has only read privileges (`USAGE` on the schemas and
//! `SELECT` on the tables it should see), so that the database's own permission
//! checks are a third layer the connector cannot bypass.
//!
//! # Query results
//!
//! Rows are fetched through a portal of the prepared statement, at most
//! [`QueryOptions::max_batch_rows`] rows per round trip, and each fetch becomes
//! one record batch.
//! [`Connection::execute`] returns once the first batch was fetched and
//! converted, so anything that fails up to then, including the server's
//! read-only refusal and a value of the first batch without an exact Arrow
//! value, is returned by `execute`; a failure in a later batch is the last item
//! of the stream, and the connection stays usable after it.
//! The worker fetches the next batch only after the stream handed out the
//! previous one, so at most one batch waits besides the one being read.
//! An empty result yields the schema and no batch.
//!
//! Field names are the server's result column names verbatim, and every field
//! is nullable, with SQL NULL as an Arrow null.
//! The type of each result column is fixed by the prepared statement, from the
//! column's PostgreSQL type and type modifier, before any row is fetched.
//! Values arrive in PostgreSQL's binary format and are converted exactly or
//! refused, never rounded, truncated or shifted.
//! Where the Arrow type does not tell the PostgreSQL type, the field metadata
//! holds it under the key `noetaxis.postgres.type`
//! ([`POSTGRES_TYPE_METADATA_KEY`]).
//!
//! | PostgreSQL type | Arrow type | Field metadata | Refused values |
//! | --- | --- | --- | --- |
//! | `boolean` | `Boolean` | none | none |
//! | `smallint` (`int2`) | `Int16` | none | none |
//! | `integer` (`int4`) | `Int32` | none | none |
//! | `bigint` (`int8`) | `Int64` | none | none |
//! | `real` (`float4`) | `Float32`; `NaN`, `Infinity` and `-Infinity` are the IEEE 754 values | none | none |
//! | `double precision` (`float8`) | `Float64`; `NaN`, `Infinity` and `-Infinity` are the IEEE 754 values | none | none |
//! | `numeric(p, s)` with 1 <= p <= 38 and 0 <= s <= p | `Decimal128(p, s)` | none | `NaN` |
//! | `numeric` without a type modifier, or with p > 38, a negative scale or s > p | `Utf8`: the server's text, with exactly the value's display scale (`12.50`), or `NaN`, `Infinity`, `-Infinity` | `numeric` | none |
//! | `text`, `character varying`, `character` (`bpchar`, padding kept), `name` | `Utf8` | none | none |
//! | `bytea` | `Binary` | none | none |
//! | `date` | `Date32`, days since 1970-01-01 | none | `infinity`, `-infinity` |
//! | `time` (without time zone) | `Time64(Microsecond)` | none | `24:00:00` |
//! | `timestamp` (without time zone) | `Timestamp(Microsecond, None)`: the wall clock | none | `infinity`, `-infinity`, values after 294247-01-10 04:00:54.775807 |
//! | `timestamptz` (`timestamp with time zone`) | `Timestamp(Microsecond, Some("UTC"))`: the instant | none | `infinity`, `-infinity`, values after 294247-01-10 04:00:54.775807 UTC |
//! | `interval` | `Interval(MonthDayNano)`: the months, the days, and the microseconds times 1000 | none | `infinity`, `-infinity`, a time part beyond about 2562047 hours either way, whose nanoseconds overflow 64 bits |
//! | `uuid` | `Utf8`, lowercase and hyphenated | `uuid` | none |
//! | `json` | `Utf8`, the text as stored | `json` | none |
//! | `jsonb` | `Utf8`, the server's normalized text | `jsonb` | none |
//! | an enum type | `Utf8`, the label | the type's name, such as `order_status` | none |
//! | a one-dimensional array of a type above, such as `integer[]` | `List` of a nullable field named `item` with the element's Arrow type and metadata; a NULL array is a null list, a NULL element a null item | none on the list field, the element's on `item` | more than one dimension, a lower bound other than 1, and any element its type refuses |
//!
//! The timestamps after year 294247 are those whose microseconds since
//! 1970-01-01 do not fit in 64 bits, though PostgreSQL holds them.
//!
//! A refused value is [`Error::Conversion`] whose `column` is the result
//! column's name and whose message names the PostgreSQL type, the Arrow type,
//! why the value has no exact Arrow value, and the cast that reads the column as
//! text, `CAST(<column> AS text)`.
//! The column name in the cast is written as is when it is a plain lowercase
//! identifier and in double quotes otherwise, such as `CAST("unitPrice" AS text)`;
//! the cast applies to the column's expression in the query, or around the
//! query, such as `SELECT CAST(day AS text) FROM (<query>) AS q`.
//!
//! A column of a domain type is read as the domain's base type, with the type
//! modifier of the domain's definition: a domain over `numeric(10,2)` is
//! `Decimal128(10, 2)`.
//! The domain's name is not reported.
//!
//! A result column of any other type is [`Error::Conversion`] naming the column
//! and its PostgreSQL type, returned by `execute` before any row is fetched,
//! with the same advice to cast the column to text.
//! This covers, among others, `timetz`, `money`, the geometric types, `inet`,
//! `cidr` and the other network types, `xml`, bit strings, ranges and
//! multiranges, composite types and records, `oid` and the other system types,
//! and arrays of any of them, whose message names the array type and its element
//! type, such as `` `_point` (an array of `point`) ``.
//!
//! ## The session time zone
//!
//! Every session starts with the option `-c TimeZone=UTC`, and
//! [`Connector::connect`] fails with [`Error::Connection`] when the server does
//! not then report `TimeZone` as `UTC`.
//! A startup option takes precedence over a default of the role or the database
//! (`ALTER ROLE ... SET TimeZone`, `ALTER DATABASE ... SET TimeZone`), so the
//! session is in UTC whatever those defaults are.
//! The zone changes no Arrow value: a `timestamptz` is the instant and a
//! `timestamp` the wall clock, as the server sends them.
//! It fixes what depends on the session zone on the server: the text of a
//! `timestamptz` cast to text (such as the cast a refusal advises), and the
//! instant of a `timestamp` or a text without an offset converted to
//! `timestamptz` in the query.
//! A query that changes the zone with `set_config('TimeZone', ..., true)`
//! changes it for itself only; the rollback that ends its transaction restores
//! UTC.
//!
//! # Discovery
//!
//! [`Connection::discover`] reads `pg_catalog` of the connection's database on
//! the worker thread, in its own read-only, repeatable-read transaction (so all
//! of it comes from one snapshot), which is always rolled back.
//!
//! - **Schemas**: every schema but the system ones, including an empty schema
//!   such as `public`.
//!   `information_schema` and every schema whose name starts with `pg_` are left
//!   out, which covers `pg_catalog`, `pg_toast` and the temporary schemas.
//! - **Tables**: ordinary tables, partitioned tables (and their partitions),
//!   views and materialized views; sequences, indexes, composite types and
//!   foreign tables are not listed.
//!   The catalog lists every relation, whether or not the connection's role may
//!   read it.
//! - **Columns**: in `attnum` order, leaving out system columns and dropped
//!   columns, with a zero-based ordinal over the columns that remain.
//!   The declared type is `format_type(atttypid, atttypmod)`, PostgreSQL's
//!   canonical text for the type, not the text the table was created with:
//!   `varchar(40)` reads `character varying(40)` and `int4` reads `integer`.
//!   A column is nullable unless it is `NOT NULL` (`attnotnull`); a view's
//!   columns are always nullable.
//! - **Constraints**: from `pg_constraint`, primary keys, unique constraints and
//!   foreign keys, each with its name and its columns in key order; a foreign
//!   key names the referenced table with its schema, and its referenced columns
//!   are paired by position with its columns.
//!   Check, exclusion and not-null constraints, and unique indexes that are not
//!   constraints, are not reported.
//!
//! Schemas are sorted by name, tables by name within their schema, and the
//! constraints of a table come in the order primary key, unique constraints,
//! foreign keys, each kind sorted by name; every name is compared byte by byte
//! (`COLLATE "C"`), so the order does not depend on the database's collation.
//! Identifiers are returned exactly as stored, so a table created as
//! `"OrderItems"` is `OrderItems` and one created as `Orders` unquoted is
//! `orders`.
//! A failure is [`Error::Metadata`] naming `host:port/database`.
//!
//! # Threads and async callers
//!
//! The driver is asynchronous, the traits are not.
//! Each [`PostgresConnection`] owns one dedicated thread, which builds its own
//! current-thread tokio runtime and drives the driver's client and connection
//! on it.
//! The trait methods only send a request to that thread over a standard channel
//! and wait on a standard channel for the answer, so the calling thread never
//! enters a runtime: calling them from a thread of another async runtime does
//! not panic, though it blocks that thread while it waits, as any synchronous
//! call does, so async code should call them from a blocking task.
//! Dropping the connection ends the session and waits for the thread to exit.
//! A thread that is gone is reported as [`Error::Query`] (or
//! [`Error::Connection`] while connecting), never a panic.
//!
//! # Cancellation
//!
//! [`Connection::cancel_handle`] returns a [`CancelHandle`] that may be cloned
//! and used from any thread, also while the connection is busy on another.
//! [`CancelHandle::cancel`] sends PostgreSQL's cancel request: it opens a new
//! connection to the address the session connected to, with the session's TLS
//! mode and certificate checks (`sslmode=disable` sends it in plain text,
//! `require` and `verify-full` over TLS), and sends the cancel token the server
//! gave the session (its process id and secret key, never the password).
//! It does so on a short-lived thread with its own runtime, never through the
//! connection's worker thread, which is busy with the query to cancel, and
//! returns only once the server closed that connection, as libpq's `PQcancel`
//! waits, so the server has handled the request by then; a request that cannot
//! connect or takes longer than 10 seconds is given up.
//! Its outcome is not reported: the server never says whether a request had an
//! effect.
//!
//! The statement the request interrupts fails with SQLSTATE 57014
//! (`query_canceled`), which is [`Error::Cancelled`]: from
//! [`Connection::execute`] while the first batch is fetched, or as the last item
//! of the stream while a later batch is.
//! The server reports a statement timeout with the same SQLSTATE;
//! [Limits](#limits) tells how the two are told apart.
//! The query's transaction is rolled back as after any other error, and the
//! connection stays usable.
//! [`Connection::discover`] interrupted the same way fails with
//! [`Error::Metadata`] carrying SQLSTATE 57014.
//!
//! Cancellation races with the work it targets, as in PostgreSQL itself:
//!
//! - A request that arrives after the query finished has no effect on it.
//! - A request sent while the session runs nothing is ignored by the server, and
//!   because `cancel` waits for the server to close the request's connection, it
//!   does not interrupt the session's next query (the test
//!   `idle_cancels_do_not_reach_the_next_query` sends hundreds in a row; without
//!   the wait, about one in fifty interrupted the next query).
//! - A request that arrives as a query ends can interrupt the rollback that ends
//!   its transaction, which would leave the transaction open in its failed state;
//!   the worker then rolls back again, up to three more times, so the next query
//!   starts afresh.
//!   A query whose rows were all delivered still ends normally.
//!
//! # Limits
//!
//! [`QueryOptions::max_rows`], when set, bounds the rows of the whole result:
//! the stream yields exactly that many rows and then a final [`Error::RowLimit`]
//! when the result has more.
//! The worker applies the limit itself rather than through a
//! [`RowLimitStream`](crate::RowLimitStream), so it never fetches or converts
//! rows past it: no fetch asks the portal for more rows than the limit leaves,
//! and after the last allowed row one more fetch of a single row only checks
//! whether the result goes on, without converting it.
//! A value past the limit that has no exact Arrow value therefore never fails a
//! query whose allowed rows convert.
//! The worker then rolls the query's transaction back, and the connection runs
//! its next query as usual.
//! A result with at most that many rows ends cleanly.
//!
//! [`QueryOptions::statement_timeout`], when set, is the server's
//! `statement_timeout`: the worker sends `SET LOCAL statement_timeout = <ms>`,
//! in whole milliseconds (at least 1, at most 2147483647), inside the query's
//! read-only transaction before the statement is prepared.
//! The setting ends with the rollback that ends the transaction, so it never
//! stays on the session; the session's own `statement_timeout` applies to the
//! next query again.
//! A query without a timeout sends no `SET` and runs as before.
//!
//! The server times each fetch of [`QueryOptions::max_batch_rows`] rows through
//! the portal on its own, as the test
//! `the_timeout_bounds_each_fetch_of_the_portal_not_the_whole_result` shows: the
//! timeout bounds the server's time for one batch, not for the whole result, and
//! neither the sum over several fetches nor the time the consumer spends between
//! batches counts.
//! A smaller batch bound therefore also lets a slow result run longer in total.
//!
//! The statement that runs past the timeout fails with [`Error::Timeout`]
//! carrying the configured timeout: from [`Connection::execute`] while the
//! first batch is fetched, or as the last item of the stream while a later batch
//! is.
//! The query's transaction is rolled back as after any other error (the
//! rollback is retried as after a cancel request), and the connection stays
//! usable.
//!
//! The server reports both a statement timeout and a cancel request with
//! SQLSTATE 57014.
//! For a query with a timeout, the server's message tells them apart:
//! `canceling statement due to statement timeout` is [`Error::Timeout`] and
//! `canceling statement due to user request` is [`Error::Cancelled`].
//! A message in another language, with the server's `lc_messages` set so, is
//! [`Error::Cancelled`] when [`CancelHandle::cancel`] was called on this
//! connection while the query ran, and [`Error::Timeout`] otherwise.
//! For a query without a timeout, SQLSTATE 57014 is always [`Error::Cancelled`].
//!
//! # Capabilities
//!
//! Metadata discovery, query execution, result streaming and cancellation are
//! reported supported.
//! Writes are unsupported by design, and a connection exposes one database, so
//! multiple catalogs are unsupported.

use std::fmt;

use crate::capability::{Capabilities, Capability};
use crate::config::{Secret, SourceConfig, SourceKind};
use crate::connector::{CancelHandle, Connection, Connector, SqlDialect};
use crate::error::{Error, Result};
use crate::ident::SourceId;
use crate::metadata::SourceMetadata;
use crate::stream::{QueryOptions, RecordBatchStream};

mod decode;
mod discover;
mod readonly;
mod stream;
mod tls;
mod url;
mod worker;

use url::{Settings, SslMode};
use worker::{Canceller, Worker};

/// The startup options of every session; see the module documentation.
const SESSION_OPTIONS: &str =
    "-c default_transaction_read_only=on -c standard_conforming_strings=on -c TimeZone=UTC";

/// The field metadata key naming the PostgreSQL type of a result column whose
/// Arrow type does not tell it, such as `uuid` for a `Utf8` field; see the
/// module documentation.
pub const POSTGRES_TYPE_METADATA_KEY: &str = "noetaxis.postgres.type";

/// What every PostgreSQL connector and connection reports.
fn postgres_capabilities() -> Capabilities {
    Capabilities::supporting(&[
        Capability::MetadataDiscovery,
        Capability::QueryExecution,
        Capability::ResultStreaming,
        Capability::Cancellation,
    ])
}

/// Reads an environment variable of the process.
fn process_environment(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The PostgreSQL connector: a validated configuration and the connection
/// settings read from its location.
///
/// Its `Debug` output holds no password: the configuration's credential is a
/// redacted [`Secret`], and the settings hold none.
#[derive(Debug, Clone)]
pub struct PostgresConnector {
    config: SourceConfig,
    settings: Settings,
}

impl PostgresConnector {
    /// Builds a connector named `name` from a `postgres://` or `postgresql://`
    /// URL, taking a missing password from `PGPASSWORD`.
    ///
    /// See the module documentation for the URL, the password sources and the
    /// errors.
    pub fn from_url(name: impl Into<String>, url: &str) -> Result<Self> {
        Self::from_url_with_env(name, url, process_environment)
    }

    /// [`from_url`](Self::from_url) with `lookup` standing in for the process
    /// environment: it is asked for `PGPASSWORD` only when the URL holds no
    /// password.
    pub fn from_url_with_env(
        name: impl Into<String>,
        url: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let parsed = url::parse(url)?;
        let mut config = SourceConfig::new(name, SourceKind::Postgres, parsed.settings.location())?;
        if let Some(password) = parsed
            .password
            .or_else(|| url::password_from_environment(&lookup))
        {
            config = config.with_credential(password);
        }
        Ok(Self {
            config,
            settings: parsed.settings,
        })
    }

    /// [`from_config`](Connector::from_config) with `lookup` standing in for the
    /// process environment, asked for `PGPASSWORD` only when `config` has no
    /// credential.
    pub fn from_config_with_env(
        config: SourceConfig,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        config.validate()?;
        if config.kind() != SourceKind::Postgres {
            return Err(Error::config(
                "kind",
                format!(
                    "the postgres connector cannot open a {} source",
                    config.kind()
                ),
            ));
        }
        let parsed = url::parse(config.location())?;
        if parsed.password.is_some() {
            return Err(Error::config(
                "location",
                "the location must not hold a password; pass it as the credential",
            ));
        }
        let config = match config.credential() {
            Some(_) => config,
            None => match url::password_from_environment(&lookup) {
                Some(password) => config.with_credential(password),
                None => config,
            },
        };
        Ok(Self {
            config,
            settings: parsed.settings,
        })
    }

    /// The configuration: the source name, the location without a password and
    /// the redacted credential.
    pub fn config(&self) -> &SourceConfig {
        &self.config
    }

    /// The driver configuration of these settings, with the password if any.
    fn driver_config(&self) -> tokio_postgres::Config {
        let mut config = tokio_postgres::Config::new();
        config
            .host(&self.settings.host)
            .port(self.settings.port)
            .options(SESSION_OPTIONS)
            .ssl_mode(match self.settings.ssl_mode {
                SslMode::Disable => tokio_postgres::config::SslMode::Disable,
                SslMode::Require | SslMode::VerifyFull => tokio_postgres::config::SslMode::Require,
            });
        if let Some(user) = &self.settings.user {
            config.user(user);
        }
        if let Some(dbname) = &self.settings.dbname {
            config.dbname(dbname);
        }
        if let Some(password) = self.config.credential().map(Secret::expose) {
            config.password(password);
        }
        config
    }
}

impl Connector for PostgresConnector {
    type Connection = PostgresConnection;

    const NAME: &'static str = "postgres";

    /// Accepts a [`SourceKind::Postgres`] configuration whose location is a URL
    /// without a password; the password is its credential, or else
    /// `PGPASSWORD`.
    fn from_config(config: SourceConfig) -> Result<Self> {
        Self::from_config_with_env(config, process_environment)
    }

    fn capabilities(&self) -> Capabilities {
        postgres_capabilities()
    }

    /// Opens a session on a new worker thread and checks its read-only settings.
    ///
    /// Any failure, such as an unreachable host, a refused password, a
    /// certificate that does not verify or a session whose settings are not in
    /// effect, is [`Error::Connection`] naming `host:port/database`.
    fn connect(&self) -> Result<PostgresConnection> {
        let target = self.settings.target();
        let tls = tls::configure(
            self.settings.ssl_mode,
            self.settings.ssl_root_cert.as_deref(),
            &target,
        )?;
        let (worker, server, canceller) = Worker::start(self.driver_config(), tls, &target)?;
        Ok(PostgresConnection {
            worker,
            canceller,
            source: SourceId::new(self.config.name()),
            target,
            server_version: server.version,
            server_version_num: server.version_num,
        })
    }
}

/// An open, read-only session on a PostgreSQL server, driven by its own thread.
pub struct PostgresConnection {
    worker: Worker,
    canceller: Canceller,
    source: SourceId,
    target: String,
    server_version: String,
    server_version_num: u32,
}

impl PostgresConnection {
    /// The server's `server_version_num`, such as `180001` for 18.1, read when
    /// the connection opened.
    pub fn server_version_num(&self) -> u32 {
        self.server_version_num
    }
}

impl fmt::Debug for PostgresConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresConnection")
            .field("source", &self.source)
            .field("target", &self.target)
            .field("server_version", &self.server_version)
            .finish_non_exhaustive()
    }
}

impl Connection for PostgresConnection {
    fn capabilities(&self) -> Capabilities {
        postgres_capabilities()
    }

    /// Reads the schemas, tables, views, columns and constraints of the
    /// database; see the module documentation.
    fn discover(&self) -> Result<SourceMetadata> {
        self.worker.discover(&self.source, &self.target)
    }

    /// Runs one read-only statement and streams its rows.
    ///
    /// The client-side check runs first and refuses with [`Error::ReadOnly`]
    /// before anything is sent; the server's read-only refusal is also
    /// [`Error::ReadOnly`]; a missing privilege, such as `SELECT` on a table
    /// the role may not read (SQLSTATE 42501), is [`Error::PermissionDenied`];
    /// an operation that does not apply to a type, such as `COUNT(DISTINCT ...)`
    /// on `json` (SQLSTATE 42883, 42804 or 42846), is [`Error::TypeMismatch`];
    /// other failures are [`Error::Query`], and a result column of an unmapped
    /// type is [`Error::Conversion`].
    /// A statement that runs past [`QueryOptions::statement_timeout`] is
    /// [`Error::Timeout`], and a result cut off by [`QueryOptions::max_rows`]
    /// ends with [`Error::RowLimit`]; see the module documentation.
    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        let statement = readonly::check(sql)?;
        let stream = self.worker.query(
            statement,
            options.max_batch_rows.get(),
            options.max_rows,
            options.statement_timeout,
        )?;
        Ok(Box::new(stream))
    }

    /// Runs the client-side check of [`execute`](Self::execute) on `sql`,
    /// without sending anything to the server: a statement that could write,
    /// or more than one statement, is [`Error::ReadOnly`], and SQL that holds
    /// no statement is [`Error::Query`].
    /// A statement it accepts can still be refused by the server's read-only
    /// transaction once it runs.
    fn check_statement(&self, sql: &str) -> Result<()> {
        readonly::check(sql).map(drop)
    }

    /// A handle whose [`cancel`](CancelHandle::cancel) sends the server a cancel
    /// request for the statement the session is running, on a new connection
    /// with the session's TLS mode, and returns once the server closed that
    /// connection.
    ///
    /// The interrupted query fails with [`Error::Cancelled`] and the connection
    /// stays usable; see the module documentation for the races.
    fn cancel_handle(&self) -> Result<CancelHandle> {
        let canceller = self.canceller.clone();
        Ok(CancelHandle::new(move || canceller.cancel()))
    }

    /// The server's `server_version`, such as `18.1`, read when the connection
    /// opened.
    fn server_version(&self) -> Option<String> {
        Some(self.server_version.clone())
    }

    /// [`SqlDialect::Postgres`].
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Postgres
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::REDACTED;

    const SECRET: &str = "s3cret@pw/42%";
    const ENCODED_SECRET: &str = "s3cret%40pw%2F42%25";

    fn assert_no_secret(text: &str) {
        for leak in [SECRET, ENCODED_SECRET, "s3cret"] {
            assert!(!text.contains(leak), "{text}");
        }
    }

    #[test]
    fn from_url_moves_the_password_into_a_redacted_credential() {
        let url = format!("postgres://reader:{ENCODED_SECRET}@db:6543/shop?sslmode=require");
        let connector = PostgresConnector::from_url_with_env("Shop DB", &url, |_| None).unwrap();
        let config = connector.config();
        assert_eq!(config.name(), "Shop DB");
        assert_eq!(config.kind(), SourceKind::Postgres);
        assert_eq!(
            config.location(),
            "postgres://reader@db:6543/shop?sslmode=require"
        );
        assert_eq!(config.credential().map(Secret::expose), Some(SECRET));

        let debug = format!("{connector:?} {connector:#?} {config:?}");
        assert_no_secret(&debug);
        assert!(debug.contains(REDACTED), "{debug}");
        assert_no_secret(&format!("{:?}", connector.driver_config()));
    }

    #[test]
    fn the_url_password_takes_precedence_over_pgpassword() {
        let url = format!("postgres://reader:{ENCODED_SECRET}@db/shop");
        let connector =
            PostgresConnector::from_url_with_env("shop", &url, |_| Some("from-env".into()))
                .unwrap();
        assert_eq!(
            connector.config().credential().map(Secret::expose),
            Some(SECRET)
        );

        let connector =
            PostgresConnector::from_url_with_env("shop", "postgres://reader@db/shop", |name| {
                (name == "PGPASSWORD").then(|| SECRET.to_string())
            })
            .unwrap();
        assert_eq!(
            connector.config().credential().map(Secret::expose),
            Some(SECRET)
        );
        assert_no_secret(&format!("{connector:?}"));

        let connector =
            PostgresConnector::from_url_with_env("shop", "postgres://reader@db/shop", |_| None)
                .unwrap();
        assert!(connector.config().credential().is_none());
    }

    #[test]
    fn from_config_takes_a_location_without_a_password() {
        let config = SourceConfig::new(
            "shop",
            SourceKind::Postgres,
            "postgres://reader@db/shop?sslmode=disable",
        )
        .unwrap()
        .with_credential(Secret::new(SECRET));
        let connector =
            PostgresConnector::from_config_with_env(config, |_| Some("from-env".into())).unwrap();
        assert_eq!(
            connector.config().credential().map(Secret::expose),
            Some(SECRET)
        );

        let config =
            SourceConfig::new("shop", SourceKind::Postgres, "postgres://reader@db/shop").unwrap();
        let connector =
            PostgresConnector::from_config_with_env(config, |_| Some(SECRET.into())).unwrap();
        assert_eq!(
            connector.config().credential().map(Secret::expose),
            Some(SECRET)
        );

        let with_password = SourceConfig::new(
            "shop",
            SourceKind::Postgres,
            format!("postgres://reader:{ENCODED_SECRET}@db/shop"),
        )
        .unwrap();
        let error = PostgresConnector::from_config(with_password).err();
        assert!(
            matches!(error, Some(Error::Config { ref field, ref message })
                if field == "location" && message.contains("credential")),
            "{error:?}"
        );
        assert_no_secret(&format!("{error:?}"));

        let wrong_kind = SourceConfig::new("shop", SourceKind::Sqlite, "shop.db").unwrap();
        let error = PostgresConnector::from_config(wrong_kind).err();
        assert!(
            matches!(error, Some(Error::Config { ref field, .. }) if field == "kind"),
            "{error:?}"
        );
    }

    #[test]
    fn an_unimplemented_sslmode_is_refused_by_the_connector() {
        let url = format!("postgresql://reader:{ENCODED_SECRET}@db/shop?sslmode=prefer");
        let error = PostgresConnector::from_url_with_env("shop", &url, |_| None).err();
        assert!(
            matches!(error, Some(Error::Config { ref field, .. }) if field == "sslmode"),
            "{error:?}"
        );
        let error = error.map(|error| error.to_string()).unwrap_or_default();
        assert!(error.contains("sslmode"), "{error}");
        assert_no_secret(&error);
    }

    #[test]
    fn the_connector_reports_its_capabilities_without_connecting() {
        let connector =
            PostgresConnector::from_url_with_env("shop", "postgres://db/shop", |_| None).unwrap();
        assert_eq!(connector.capabilities(), postgres_capabilities());
        assert_eq!(PostgresConnector::NAME, "postgres");
    }
}
