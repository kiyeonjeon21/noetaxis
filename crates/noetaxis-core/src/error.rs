//! The structured error type of the core.
//!
//! Every variant carries its context as owned strings, so an error can outlive the
//! connection that produced it.
//! No credential may ever be formatted into an error: callers pass a location or a
//! source name as `target`, never a connection string or a [`Secret`](crate::Secret).

use std::time::Duration;

use crate::capability::Capability;

/// A boxed underlying cause, kept as the [`source`](std::error::Error::source) of an [`Error`].
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// The result type of every fallible core operation.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Everything that can go wrong in the core and its connectors.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A configuration value is missing or invalid.
    #[error("invalid configuration `{field}`: {message}")]
    Config {
        /// The configuration field at fault.
        field: String,
        /// What is wrong with it.
        message: String,
    },

    /// The source could not be opened.
    #[error("cannot connect to {target}: {message}")]
    Connection {
        /// The location or source name that failed, never including a credential.
        target: String,
        /// What went wrong.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// The source was opened but its metadata could not be read.
    #[error("cannot read metadata from {target}: {message}")]
    Metadata {
        /// The location or source name that failed, never including a credential.
        target: String,
        /// What went wrong.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// The connector does not support the requested capability.
    #[error("the {connector} connector does not support {capability}")]
    Unsupported {
        /// The capability that was requested.
        capability: Capability,
        /// The name of the connector that lacks it.
        connector: String,
    },

    /// A query failed to run or to produce its results.
    #[error("query failed: {message}")]
    Query {
        /// What went wrong.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// A query was refused because the connection's role lacks a privilege it
    /// needs, such as `SELECT` on a table.
    ///
    /// It reads like [`Error::Query`], so a surface that prints it shows the
    /// same text; code that can work around a missing privilege, such as
    /// profiling, which reports the table instead of failing, matches it.
    #[error("query failed: {message}")]
    PermissionDenied {
        /// The engine's message, which names the object and the privilege.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// A query was refused because an operation does not apply to the type of
    /// a value, such as `COUNT(DISTINCT ...)` on a type that has no equality
    /// operator.
    ///
    /// It reads like [`Error::Query`], so a surface that prints it shows the
    /// same text; code that can work around a column it cannot aggregate, such
    /// as profiling, which leaves the column out instead of failing, matches it.
    /// A failure for want of a resource, such as running out of memory, is
    /// never this variant.
    #[error("query failed: {message}")]
    TypeMismatch {
        /// The engine's message, which names the operation and the type.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// A running query was cancelled through its connection's
    /// [`CancelHandle`](crate::CancelHandle).
    #[error("query cancelled")]
    Cancelled,

    /// A result was cut off because it has more rows than
    /// [`QueryOptions::max_rows`](crate::QueryOptions::max_rows) allows.
    ///
    /// It is the final item of a stream that already yielded exactly `max_rows`
    /// rows; see [`RowLimitStream`](crate::RowLimitStream).
    #[error("row limit of {max_rows} reached: the result was cut off")]
    RowLimit {
        /// The row bound that was reached.
        max_rows: usize,
    },

    /// A statement ran longer than
    /// [`QueryOptions::statement_timeout`](crate::QueryOptions::statement_timeout)
    /// allows and was stopped.
    ///
    /// It is distinct from [`Error::Cancelled`], which only a
    /// [`CancelHandle`](crate::CancelHandle) causes.
    #[error("statement timeout of {} ms exceeded", .timeout.as_millis())]
    Timeout {
        /// The statement timeout that was exceeded.
        timeout: Duration,
    },

    /// A statement was refused because it could write to the source or change the
    /// connection, which every connector opens read-only.
    #[error("read-only source: {message}")]
    ReadOnly {
        /// Why the statement was refused.
        message: String,
    },

    /// A query target was refused because no single engine can execute it.
    #[error("cannot route the query: {message}")]
    Routing {
        /// Why the target was refused, naming sources only by their source name,
        /// never by a location or a credential.
        message: String,
    },

    /// A result value cannot be represented in the Arrow type of its column.
    #[error("cannot convert column `{column}`: {message}")]
    Conversion {
        /// The result column, named exactly as the query names it.
        column: String,
        /// The expected and the found kind of value, and how to resolve the mismatch.
        message: String,
    },

    /// A graph file could not be opened, read or written.
    #[error("graph file {path}: {message}")]
    GraphStore {
        /// The path of the graph file, as given.
        path: String,
        /// What went wrong.
        message: String,
        /// The underlying cause, when there is one.
        #[source]
        source: Option<BoxError>,
    },

    /// A graph file was written by a newer build, with a schema version above
    /// the highest this build supports; the file is left unchanged.
    #[error(
        "graph file {path} has schema version {found}, but this build supports at most version {supported}"
    )]
    GraphSchemaVersion {
        /// The path of the graph file, as given.
        path: String,
        /// The schema version the file holds.
        found: u32,
        /// The highest schema version this build supports.
        supported: u32,
    },

    /// An item, a source or a decision key was refused by the graph before
    /// anything was written.
    #[error("refused graph input {item}: {message}")]
    GraphInput {
        /// The relationship key, node or edge identifier, or source at fault.
        item: String,
        /// Why it was refused.
        message: String,
    },
}

impl Error {
    /// An invalid configuration field.
    pub fn config(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            field: field.into(),
            message: message.into(),
        }
    }

    /// A statement refused because it is not read-only.
    pub fn read_only(message: impl Into<String>) -> Self {
        Self::ReadOnly {
            message: message.into(),
        }
    }

    /// A query target refused by the router.
    pub fn routing(message: impl Into<String>) -> Self {
        Self::Routing {
            message: message.into(),
        }
    }

    /// A value of result column `column` that its Arrow type cannot hold.
    pub fn conversion(column: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Conversion {
            column: column.into(),
            message: message.into(),
        }
    }

    /// A capability the named connector does not support.
    pub fn unsupported(capability: Capability, connector: impl Into<String>) -> Self {
        Self::Unsupported {
            capability,
            connector: connector.into(),
        }
    }

    /// A graph input `item` refused for `message`.
    pub fn graph_input(item: impl Into<String>, message: impl Into<String>) -> Self {
        Self::GraphInput {
            item: item.into(),
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn display_names_the_context() {
        let config = Error::config("location", "must not be empty");
        assert_eq!(
            config.to_string(),
            "invalid configuration `location`: must not be empty"
        );

        let unsupported = Error::unsupported(Capability::QueryExecution, "sqlite");
        assert_eq!(
            unsupported.to_string(),
            "the sqlite connector does not support query execution"
        );

        assert_eq!(Error::Cancelled.to_string(), "query cancelled");

        let row_limit = Error::RowLimit { max_rows: 3 };
        assert_eq!(
            row_limit.to_string(),
            "row limit of 3 reached: the result was cut off"
        );

        let timeout = Error::Timeout {
            timeout: Duration::from_millis(200),
        };
        assert_eq!(timeout.to_string(), "statement timeout of 200 ms exceeded");
        let whole = Error::Timeout {
            timeout: Duration::from_micros(1_500_900),
        };
        assert_eq!(whole.to_string(), "statement timeout of 1500 ms exceeded");

        let read_only = Error::read_only("only statements that return rows can run");
        assert_eq!(
            read_only.to_string(),
            "read-only source: only statements that return rows can run"
        );

        let routing = Error::routing("no source was given");
        assert_eq!(
            routing.to_string(),
            "cannot route the query: no source was given"
        );

        let conversion = Error::conversion("Display Name", "expected TEXT, found INTEGER");
        assert_eq!(
            conversion.to_string(),
            "cannot convert column `Display Name`: expected TEXT, found INTEGER"
        );
    }

    #[test]
    fn variants_are_distinct_and_matchable() {
        let unsupported = Error::unsupported(Capability::Cancellation, "sqlite");
        assert!(matches!(
            unsupported,
            Error::Unsupported {
                capability: Capability::Cancellation,
                ref connector,
            } if connector == "sqlite"
        ));
        assert!(matches!(
            Error::config("name", "empty"),
            Error::Config { .. }
        ));
        assert!(matches!(Error::Cancelled, Error::Cancelled));
        assert!(matches!(
            Error::read_only("writes"),
            Error::ReadOnly { ref message } if message == "writes"
        ));
        assert!(matches!(
            Error::conversion("notes", "mixed"),
            Error::Conversion { ref column, ref message } if column == "notes" && message == "mixed"
        ));
        assert!(matches!(
            Error::routing("mixed"),
            Error::Routing { ref message } if message == "mixed"
        ));
        assert!(!matches!(Error::read_only("writes"), Error::Query { .. }));

        let row_limit = Error::RowLimit { max_rows: 7 };
        assert!(matches!(row_limit, Error::RowLimit { max_rows: 7 }));
        assert!(!matches!(row_limit, Error::Cancelled));
        assert!(!matches!(row_limit, Error::Query { .. }));
        assert!(!matches!(row_limit, Error::Timeout { .. }));

        let timeout = Error::Timeout {
            timeout: Duration::from_secs(2),
        };
        assert!(matches!(
            timeout,
            Error::Timeout { timeout } if timeout == Duration::from_secs(2)
        ));
        assert!(!matches!(timeout, Error::Cancelled));
        assert!(!matches!(timeout, Error::Query { .. }));
        assert!(!matches!(timeout, Error::RowLimit { .. }));
        assert!(timeout.source().is_none());
        assert!(row_limit.source().is_none());
    }

    #[test]
    fn the_underlying_cause_is_kept_as_source() {
        let cause = std::io::Error::new(std::io::ErrorKind::NotFound, "no such file");
        let error = Error::Connection {
            target: "data/shop.db".into(),
            message: "unable to open database file".into(),
            source: Some(Box::new(cause)),
        };

        assert_eq!(
            error.to_string(),
            "cannot connect to data/shop.db: unable to open database file"
        );
        assert_eq!(
            error.source().map(ToString::to_string),
            Some("no such file".to_string())
        );

        let without = Error::Metadata {
            target: "shop".into(),
            message: "not a database".into(),
            source: None,
        };
        assert!(without.source().is_none());
        assert!(matches!(without, Error::Metadata { .. }));

        let query = Error::Query {
            message: "syntax error".into(),
            source: None,
        };
        assert_eq!(query.to_string(), "query failed: syntax error");

        let denied = Error::PermissionDenied {
            message: "permission denied for table secrets (SQLSTATE 42501)".into(),
            source: Some(Box::new(std::io::Error::other("denied"))),
        };
        assert_eq!(
            denied.to_string(),
            "query failed: permission denied for table secrets (SQLSTATE 42501)"
        );
        assert!(denied.source().is_some());
        assert!(!matches!(denied, Error::Query { .. }));

        let mismatch = Error::TypeMismatch {
            message: "could not identify an equality operator for type json (SQLSTATE 42883)"
                .into(),
            source: Some(Box::new(std::io::Error::other("mismatch"))),
        };
        assert_eq!(
            mismatch.to_string(),
            "query failed: could not identify an equality operator for type json (SQLSTATE 42883)"
        );
        assert!(mismatch.source().is_some());
        assert!(!matches!(mismatch, Error::Query { .. }));
    }

    #[test]
    fn graph_errors_name_the_path_the_versions_and_the_item() {
        let store = Error::GraphStore {
            path: "work/graph.db".into(),
            message: "cannot open the file".into(),
            source: Some(Box::new(std::io::Error::other("busy"))),
        };
        assert_eq!(
            store.to_string(),
            "graph file work/graph.db: cannot open the file"
        );
        assert!(store.source().is_some());

        let version = Error::GraphSchemaVersion {
            path: "work/graph.db".into(),
            found: 9,
            supported: 2,
        };
        assert_eq!(
            version.to_string(),
            "graph file work/graph.db has schema version 9, but this build supports at most version 2"
        );

        let input = Error::graph_input("no.such->thing.here", "no relationship has this key");
        assert_eq!(
            input.to_string(),
            "refused graph input no.such->thing.here: no relationship has this key"
        );
        assert!(
            matches!(input, Error::GraphInput { ref item, .. } if item == "no.such->thing.here")
        );
    }

    #[test]
    fn errors_cross_threads() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Error>();

        let errors = [
            Error::Cancelled,
            Error::read_only("writes"),
            Error::conversion("notes", "mixed"),
            Error::RowLimit { max_rows: 1 },
            Error::Timeout {
                timeout: Duration::from_millis(1),
            },
        ];
        let crossed = std::thread::spawn(move || errors.len()).join().unwrap();
        assert_eq!(crossed, 5);
    }
}
