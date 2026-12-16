//! Engine-independent core of noetaxis.
//!
//! This crate defines what every data source has in common, without linking any
//! database engine in its default build:
//!
//! - [`ident`]: source-qualified identifiers that keep the original spelling and case.
//! - [`metadata`]: sources, schemas, tables, columns and constraints as declared.
//! - [`error`]: the structured [`Error`] type every fallible function returns.
//! - [`config`]: source configuration, with credentials held in a redacting [`Secret`].
//! - [`capability`]: the explicit [`Capabilities`] report of a connector.
//! - [`stream`]: bounded Arrow [`RecordBatch`] streams, the result type of a query,
//!   and the [`QueryOptions`] limits on batch size, result rows and statement time.
//! - [`connector`]: the [`Connector`] and [`Connection`] traits that tie the above together.
//! - [`intelligence`]: column profiling, relationship discovery, the semantic
//!   model and its curation by verdicts and a glossary, written against the
//!   [`Connection`] trait and Arrow only.
//! - [`graph`]: the Data Context Graph, typed nodes and edges with an explicit
//!   status, recorded run after run as revisions beside the user's decisions;
//!   its SQLite persistence, `graph::store`, is compiled only with the
//!   off-by-default `graph-store` feature.
//! - [`route`](mod@route): the execution router that picks the [`Engine`] for a set of sources,
//!   or refuses a target no single engine can run.
//! - `sqlite`: a read-only SQLite connector, compiled only with the off-by-default
//!   `sqlite` feature so the default build links no database engine.
//! - `duckdb`: a contained, read-only connector on embedded DuckDB for one or more
//!   CSV, Parquet or JSON files queried together, or one DuckDB database file,
//!   with discovery and cancellation, compiled only with the off-by-default
//!   `duckdb` feature.
//! - `postgres`: a read-only connector to a PostgreSQL server over TCP, with
//!   TLS, read-only enforcement on the client and the server, and plain-type
//!   query execution, compiled only with the off-by-default `postgres` feature.
//!
//! Arrow types are re-exported here so connectors and surfaces use the same Arrow
//! major as the core; see [`arrow`].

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

pub mod capability;
pub mod config;
pub mod connector;
#[cfg(feature = "duckdb")]
pub mod duckdb;
pub mod error;
pub mod graph;
pub mod ident;
pub mod intelligence;
pub mod metadata;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod route;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod stream;
// The statement timeout timer of the embedded engines, which both arm.
#[cfg(any(feature = "sqlite", feature = "duckdb"))]
mod watchdog;

/// The Arrow crates the core is built on, re-exported so every crate in the
/// workspace uses the same Arrow major through one dependency.
pub mod arrow {
    pub use arrow_array as array;
    pub use arrow_schema as schema;
}

pub use arrow_array::RecordBatch;
pub use arrow_schema::{ArrowError, DataType, Field, Schema, SchemaRef};

pub use capability::{Capabilities, Capability, Support};
pub use config::{Secret, SourceConfig, SourceKind};
pub use connector::{CancelHandle, Connection, Connector, SqlDialect};
pub use error::{Error, Result};
pub use ident::{ColumnId, SchemaId, SourceId, TableId};
pub use metadata::{ColumnMetadata, Constraint, SchemaMetadata, SourceMetadata, TableMetadata};
pub use route::{Engine, RouteDecision, route};
pub use stream::{MemoryStream, QueryOptions, RecordBatchStream, RowLimitStream};
