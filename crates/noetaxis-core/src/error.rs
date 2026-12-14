//! The structured error type of the core.
//!
//! Every variant carries its context as owned strings, so an error can outlive the
//! connection that produced it.
//! No credential may ever be formatted into an error: callers pass a location or a
//! source name as `target`, never a connection string or a [`Secret`](crate::Secret).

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
}

impl Error {
    /// An invalid configuration field.
    pub fn config(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Config {
            field: field.into(),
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
    }

    #[test]
    fn errors_cross_threads() {
        fn assert_send_sync<T: Send + Sync + 'static>() {}
        assert_send_sync::<Error>();
    }
}
