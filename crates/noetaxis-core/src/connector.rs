//! The connector interface every data source implements.
//!
//! The interface is synchronous and covers seven concerns:
//!
//! | Concern | Item |
//! | --- | --- |
//! | configuration | [`Connector::from_config`], and [`Connector::from_configs`] for a connector that opens several sources in one session |
//! | connect | [`Connector::connect`] |
//! | metadata discovery | [`Connection::discover`] |
//! | query execution | [`Connection::execute`], and [`Connection::check_statement`], which checks a statement without running it |
//! | result streaming | the [`RecordBatchStream`] that `execute` returns, bounded by [`QueryOptions`] |
//! | cancellation | [`Connection::cancel_handle`] and [`CancelHandle`] |
//! | capability reporting | [`Connector::capabilities`] and [`Connection::capabilities`] |
//!
//! An operation a connector does not implement returns
//! [`Error::Unsupported`](crate::Error::Unsupported), and the capability report
//! says so before anyone calls it.

use std::fmt;
use std::sync::Arc;

use crate::capability::Capabilities;
use crate::config::SourceConfig;
use crate::error::Result;
use crate::metadata::SourceMetadata;
use crate::stream::{QueryOptions, RecordBatchStream};

/// A kind of data source: validates configuration and opens connections.
pub trait Connector: Sized {
    /// The connection type this connector opens.
    type Connection: Connection;

    /// A short name of the connector, such as `sqlite`, used in errors.
    const NAME: &'static str;

    /// Builds a connector from a configuration, rejecting one it cannot use with
    /// [`Error::Config`](crate::Error::Config).
    fn from_config(config: SourceConfig) -> Result<Self>;

    /// Builds a connector that opens all of `configs` in one session.
    ///
    /// The default accepts exactly one configuration and delegates to
    /// [`from_config`](Self::from_config); any other number is
    /// [`Error::Config`](crate::Error::Config) on the `sources` field.
    /// A connector that can query several sources together overrides it.
    fn from_configs(configs: Vec<SourceConfig>) -> Result<Self> {
        let count = configs.len();
        let mut configs = configs.into_iter();
        match (configs.next(), configs.next()) {
            (Some(config), None) => Self::from_config(config),
            _ => Err(crate::Error::config(
                "sources",
                format!(
                    "the {} connector opens exactly one source, but {count} were given",
                    Self::NAME
                ),
            )),
        }
    }

    /// What connections from this connector can do.
    fn capabilities(&self) -> Capabilities;

    /// Opens a connection to the configured source.
    fn connect(&self) -> Result<Self::Connection>;
}

/// An open connection to one source.
pub trait Connection {
    /// What this connection can do.
    fn capabilities(&self) -> Capabilities;

    /// Reads the source's schemas, tables, columns and constraints as declared.
    fn discover(&self) -> Result<SourceMetadata>;

    /// Runs `sql` and returns its rows as a bounded record batch stream.
    ///
    /// The stream borrows the connection, so the connection stays open until the
    /// stream is dropped.
    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>>;

    /// Checks `sql` without running it: it fails with the error
    /// [`execute`](Self::execute) refuses `sql` with before anything runs, such
    /// as [`Error::ReadOnly`](crate::Error::ReadOnly) for a statement that
    /// could write or for several statements, and succeeds when `execute`
    /// would start it.
    ///
    /// `execute` makes the same check itself, so calling this first is
    /// optional; it lets a caller tell a statement refused before it ran from
    /// one that failed while it ran.
    /// A success does not promise that the statement then runs without error:
    /// the engine can still refuse it, or fail, once it executes.
    ///
    /// The default accepts every statement, for a connection whose `execute`
    /// refuses nothing before it runs.
    fn check_statement(&self, _sql: &str) -> Result<()> {
        Ok(())
    }

    /// A handle that interrupts a running query from another thread.
    fn cancel_handle(&self) -> Result<CancelHandle>;

    /// The version of the server this connection talks to, as the server reports
    /// it, such as `18.1`.
    ///
    /// The default is `None`, for a source that is not a separate server, such
    /// as an embedded engine reading a local file.
    fn server_version(&self) -> Option<String> {
        None
    }

    /// The SQL dialect this connection speaks, so code that generates SQL for
    /// any connection, such as the [`intelligence`](crate::intelligence)
    /// engine, can write statements the engine accepts.
    ///
    /// The default is [`SqlDialect::Generic`].
    fn dialect(&self) -> SqlDialect {
        SqlDialect::Generic
    }
}

/// The SQL dialect of a connection, as [`Connection::dialect`] reports it.
///
/// It names no engine crate: it only tells code that writes SQL which spelling
/// the connection accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SqlDialect {
    /// Standard SQL as DuckDB accepts it, for a connection that names no
    /// dialect.
    #[default]
    Generic,
    /// SQLite.
    Sqlite,
    /// DuckDB.
    DuckDb,
    /// PostgreSQL.
    Postgres,
}

/// A cloneable, thread-safe handle that cancels work on a connection.
///
/// It wraps whatever interrupt mechanism the engine offers, so the signature does
/// not change between connectors.
#[derive(Clone)]
pub struct CancelHandle {
    cancel: Arc<dyn Fn() + Send + Sync>,
}

impl CancelHandle {
    /// A handle that calls `cancel` each time [`cancel`](Self::cancel) is invoked.
    pub fn new(cancel: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            cancel: Arc::new(cancel),
        }
    }

    /// Requests cancellation of the work currently running on the connection.
    ///
    /// Cancelling when nothing is running has no effect beyond what the engine
    /// defines for an idle interrupt.
    pub fn cancel(&self) {
        (self.cancel)();
    }
}

impl fmt::Debug for CancelHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelHandle").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::{Capability, Support};
    use crate::config::SourceKind;
    use crate::error::Error;
    use crate::ident::SourceId;
    use crate::stream::MemoryStream;
    use arrow_array::{Int64Array, RecordBatch};
    use arrow_schema::{DataType, Field, Schema};
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An in-memory connector that proves the traits are implementable without
    /// any database engine.
    struct MemoryConnector {
        config: SourceConfig,
    }

    struct MemoryConnection {
        source: SourceId,
        cancelled: Arc<AtomicUsize>,
    }

    impl Connector for MemoryConnector {
        type Connection = MemoryConnection;
        const NAME: &'static str = "memory";

        fn from_config(config: SourceConfig) -> Result<Self> {
            config.validate()?;
            Ok(Self { config })
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities::supporting(&[
                Capability::MetadataDiscovery,
                Capability::QueryExecution,
                Capability::ResultStreaming,
                Capability::Cancellation,
            ])
        }

        fn connect(&self) -> Result<MemoryConnection> {
            Ok(MemoryConnection {
                source: SourceId::new(self.config.name()),
                cancelled: Arc::new(AtomicUsize::new(0)),
            })
        }
    }

    impl Connection for MemoryConnection {
        fn capabilities(&self) -> Capabilities {
            Capabilities::supporting(&[
                Capability::MetadataDiscovery,
                Capability::QueryExecution,
                Capability::ResultStreaming,
                Capability::Cancellation,
            ])
        }

        fn discover(&self) -> Result<SourceMetadata> {
            Ok(SourceMetadata {
                source: self.source.clone(),
                schemas: Vec::new(),
            })
        }

        fn execute(
            &mut self,
            sql: &str,
            options: &QueryOptions,
        ) -> Result<Box<dyn RecordBatchStream + '_>> {
            if sql.contains("INSERT") {
                return Err(Error::unsupported(
                    Capability::Writes,
                    MemoryConnector::NAME,
                ));
            }
            let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
            let batch = RecordBatch::try_new(
                schema.clone(),
                vec![Arc::new(Int64Array::from_iter_values(0..10))],
            )
            .map_err(|error| Error::Query {
                message: "cannot build batch".into(),
                source: Some(Box::new(error)),
            })?;
            Ok(Box::new(MemoryStream::new(schema, vec![batch], options)?))
        }

        fn cancel_handle(&self) -> Result<CancelHandle> {
            let cancelled = self.cancelled.clone();
            Ok(CancelHandle::new(move || {
                cancelled.fetch_add(1, Ordering::SeqCst);
            }))
        }
    }

    fn connector() -> MemoryConnector {
        let config = SourceConfig::new("OrderItems", SourceKind::Sqlite, "memory").unwrap();
        MemoryConnector::from_config(config).unwrap()
    }

    #[test]
    fn traits_cover_every_concern_without_an_engine() {
        let connector = connector();
        assert!(
            connector
                .capabilities()
                .is_supported(Capability::QueryExecution)
        );
        assert_eq!(
            connector.capabilities().get(Capability::Writes),
            Support::Unsupported
        );

        let mut connection = connector.connect().unwrap();
        assert_eq!(connection.capabilities(), connector.capabilities());
        assert_eq!(connection.server_version(), None);
        assert_eq!(connection.dialect(), SqlDialect::Generic);
        assert_eq!(connection.discover().unwrap().source.as_str(), "OrderItems");
        // The default check accepts every statement; this connection refuses
        // a write only once it executes it.
        assert!(connection.check_statement("SELECT n").is_ok());
        assert!(
            connection
                .check_statement("INSERT INTO t VALUES (1)")
                .is_ok()
        );

        let options = QueryOptions::with_max_batch_rows(NonZeroUsize::new(4).unwrap());
        let stream = connection.execute("SELECT n", &options).unwrap();
        let sizes: Vec<usize> = stream.map(|batch| batch.unwrap().num_rows()).collect();
        assert_eq!(sizes, [4, 4, 2]);

        let write = connection.execute("INSERT INTO t VALUES (1)", &options);
        assert!(matches!(
            write.err(),
            Some(Error::Unsupported {
                capability: Capability::Writes,
                ..
            })
        ));
    }

    #[test]
    fn from_configs_default_opens_exactly_one_source() {
        let config = |name: &str| SourceConfig::new(name, SourceKind::Sqlite, "memory").unwrap();

        let one = MemoryConnector::from_configs(vec![config("OrderItems")]).unwrap();
        assert_eq!(one.config.name(), "OrderItems");

        for configs in [Vec::new(), vec![config("a"), config("b")]] {
            let count = configs.len();
            let error = MemoryConnector::from_configs(configs).err();
            assert!(
                matches!(
                    error,
                    Some(Error::Config { ref field, ref message })
                        if field == "sources"
                            && message.contains("memory connector opens exactly one source")
                            && message.contains(&count.to_string())
                ),
                "{error:?}"
            );
        }
    }

    #[test]
    fn cancel_handle_is_cloneable_and_crosses_threads() {
        let connection = connector().connect().unwrap();
        let handle = connection.cancel_handle().unwrap();
        let clone = handle.clone();

        std::thread::spawn(move || clone.cancel()).join().unwrap();
        handle.cancel();

        assert_eq!(connection.cancelled.load(Ordering::SeqCst), 2);
        assert_eq!(format!("{handle:?}"), "CancelHandle { .. }");
    }
}
