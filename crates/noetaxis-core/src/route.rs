//! Execution routing: which engine runs a query over a set of sources.
//!
//! [`route`] takes the sources a query names and returns a [`RouteDecision`]: the
//! [`Engine`] that executes the query, the sources it reads and the reason for the
//! choice.
//! A target no single engine can execute is refused with
//! [`Error::Routing`] instead.
//!
//! The router reads only the name and the [`SourceKind`] of each source.
//! It never reads a location, touches the file system or opens a connection, so
//! deciding is free of side effects and a refusal happens before any work starts.
//! Messages name sources only by their source name, never by location or
//! credential.
//!
//! # Rules
//!
//! The rules are checked from top to bottom, and the first one that matches wins.
//!
//! | Target | Outcome |
//! | --- | --- |
//! | no source | refused: there is nothing to query |
//! | a PostgreSQL source with any SQLite, DuckDB database or local file source | refused: cross-source execution is out of scope until Phase 8 |
//! | more than one database source (SQLite, DuckDB database or PostgreSQL) | refused: one query reads one database |
//! | a SQLite database with local files | refused: a SQLite database is not queried together with local files |
//! | a DuckDB database file with local files | refused: a DuckDB database file is not queried together with local files |
//! | one SQLite database | [`Engine::Sqlite`] |
//! | one or more local files (CSV, Parquet, JSON) | [`Engine::DuckDb`] |
//! | one DuckDB database file | [`Engine::DuckDb`] |
//! | one PostgreSQL source | [`Engine::Postgres`] |
//!
//! A decision only says which engine is responsible; whether a connector for that
//! engine is available is up to the caller.

use std::fmt;

use crate::config::{SourceConfig, SourceKind};
use crate::error::{Error, Result};

/// An engine that executes a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    /// The SQLite engine, running on the database file itself.
    Sqlite,
    /// The DuckDB engine embedded in the process.
    DuckDb,
    /// The PostgreSQL server that holds the data.
    Postgres,
}

impl fmt::Display for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sqlite => "native SQLite",
            Self::DuckDb => "embedded DuckDB",
            Self::Postgres => "native PostgreSQL",
        })
    }
}

/// Where a query runs: the engine, the sources it reads and why.
///
/// Its `Display` form is three lines, `engine: <engine>`, then `source: <name>`
/// or `sources: <name>, <name>`, then `reason: <sentence>`, without a trailing
/// newline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteDecision {
    engine: Engine,
    sources: Vec<String>,
    reason: String,
}

impl RouteDecision {
    /// The engine that executes the query.
    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// The source names, as given and in the order given.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// Why this engine was chosen, as one sentence.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for RouteDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "engine: {}", self.engine)?;
        let label = if self.sources.len() == 1 {
            "source"
        } else {
            "sources"
        };
        writeln!(f, "{label}: {}", self.sources.join(", "))?;
        write!(f, "reason: {}", self.reason)
    }
}

/// Decides which engine executes a query over `sources`, following the rules in
/// the [module documentation](self).
///
/// Only [`SourceConfig::name`] and [`SourceConfig::kind`] are read.
pub fn route(sources: &[SourceConfig]) -> Result<RouteDecision> {
    let of_kind = |kind: SourceKind| -> Vec<&str> {
        sources
            .iter()
            .filter(|source| source.kind() == kind)
            .map(SourceConfig::name)
            .collect()
    };
    let sqlite = of_kind(SourceKind::Sqlite);
    let files = of_kind(SourceKind::File);
    let duckdb = of_kind(SourceKind::DuckDb);
    let postgres = of_kind(SourceKind::Postgres);
    let local: Vec<&str> = sources
        .iter()
        .filter(|source| source.kind() != SourceKind::Postgres)
        .map(SourceConfig::name)
        .collect();

    if sources.is_empty() {
        return Err(Error::routing("no source was given"));
    }
    if !postgres.is_empty() && !local.is_empty() {
        return Err(Error::routing(format!(
            "cross-source execution is out of scope until Phase 8: \
             PostgreSQL source {} cannot be queried together with local source {}",
            names(&postgres),
            names(&local),
        )));
    }
    let databases = sqlite.len() + duckdb.len() + postgres.len();
    if databases > 1 {
        let all: Vec<&str> = sources
            .iter()
            .filter(|source| source.kind() != SourceKind::File)
            .map(SourceConfig::name)
            .collect();
        return Err(Error::routing(format!(
            "one query reads one database, but {} are databases",
            names(&all),
        )));
    }
    if !sqlite.is_empty() && !files.is_empty() {
        return Err(Error::routing(format!(
            "SQLite database {} cannot be queried together with local file {}",
            names(&sqlite),
            names(&files),
        )));
    }
    if !duckdb.is_empty() && !files.is_empty() {
        return Err(Error::routing(format!(
            "DuckDB database file {} cannot be queried together with local file {}",
            names(&duckdb),
            names(&files),
        )));
    }

    let (engine, reason) = if let [name] = sqlite.as_slice() {
        (
            Engine::Sqlite,
            format!("`{name}` is a SQLite database, which SQLite executes natively"),
        )
    } else if let [name] = duckdb.as_slice() {
        (
            Engine::DuckDb,
            format!("`{name}` is a DuckDB database file, which embedded DuckDB opens read-only"),
        )
    } else if let [name] = postgres.as_slice() {
        (
            Engine::Postgres,
            format!("`{name}` is a PostgreSQL server, which executes the query itself"),
        )
    } else if let [name] = files.as_slice() {
        (
            Engine::DuckDb,
            format!("`{name}` is a local data file, which embedded DuckDB reads read-only"),
        )
    } else {
        (
            Engine::DuckDb,
            "local data files are read together by embedded DuckDB in one read-only session"
                .to_string(),
        )
    };

    Ok(RouteDecision {
        engine,
        sources: sources
            .iter()
            .map(|source| source.name().to_string())
            .collect(),
        reason,
    })
}

/// Source names as a comma-separated list of backquoted names.
fn names(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str, kind: SourceKind, location: &str) -> SourceConfig {
        SourceConfig::new(name, kind, location).unwrap()
    }

    fn refusal(sources: &[SourceConfig]) -> String {
        match route(sources) {
            Err(Error::Routing { message }) => message,
            other => panic!("expected a routing refusal, got {other:?}"),
        }
    }

    #[test]
    fn route_single_sqlite_source_runs_natively() {
        let decision = route(&[source("sample", SourceKind::Sqlite, "sample.db")]).unwrap();
        assert_eq!(decision.engine(), Engine::Sqlite);
        assert_eq!(decision.sources(), ["sample"]);
        assert!(decision.reason().contains("SQLite"));
    }

    #[test]
    fn route_one_file_runs_on_embedded_duckdb() {
        let decision = route(&[source("users", SourceKind::File, "users.csv")]).unwrap();
        assert_eq!(decision.engine(), Engine::DuckDb);
        assert_eq!(decision.sources(), ["users"]);
        assert!(decision.reason().contains("`users`"));
    }

    #[test]
    fn route_several_files_run_together_on_embedded_duckdb() {
        let decision = route(&[
            source("users", SourceKind::File, "users.csv"),
            source("payments", SourceKind::File, "payments.csv"),
            source("orders", SourceKind::File, "orders.parquet"),
        ])
        .unwrap();
        assert_eq!(decision.engine(), Engine::DuckDb);
        assert_eq!(decision.sources(), ["users", "payments", "orders"]);
        assert!(decision.reason().contains("together"));
    }

    #[test]
    fn route_duckdb_database_file_runs_on_embedded_duckdb() {
        let decision =
            route(&[source("warehouse", SourceKind::DuckDb, "warehouse.duckdb")]).unwrap();
        assert_eq!(decision.engine(), Engine::DuckDb);
        assert_eq!(decision.sources(), ["warehouse"]);
        assert!(decision.reason().contains("DuckDB database file"));
    }

    #[test]
    fn route_lone_postgres_source_runs_natively() {
        let decision = route(&[source("db", SourceKind::Postgres, "postgres://host/db")]).unwrap();
        assert_eq!(decision.engine(), Engine::Postgres);
        assert_eq!(decision.sources(), ["db"]);
        assert_eq!(decision.engine().to_string(), "native PostgreSQL");
    }

    #[test]
    fn route_refuses_postgres_with_a_file_as_cross_source() {
        let message = refusal(&[
            source("db", SourceKind::Postgres, "postgres://127.0.0.1:1/db"),
            source("users", SourceKind::File, "users.csv"),
        ]);
        assert!(message.contains("cross-source execution is out of scope"));
        assert!(message.contains("Phase 8"));
        assert!(message.contains("`db`") && message.contains("`users`"));

        for kind in [SourceKind::Sqlite, SourceKind::DuckDb] {
            let message = refusal(&[
                source("local", kind, "local.db"),
                source("db", SourceKind::Postgres, "postgres://127.0.0.1:1/db"),
            ]);
            assert!(message.contains("out of scope"), "{kind}: {message}");
            assert!(message.contains("Phase 8"), "{kind}: {message}");
        }
    }

    #[test]
    fn route_refuses_sqlite_with_a_file() {
        let message = refusal(&[
            source("sample", SourceKind::Sqlite, "sample.db"),
            source("users", SourceKind::File, "users.csv"),
        ]);
        assert!(message.contains("SQLite database `sample`"));
        assert!(message.contains("`users`"));
        assert!(!message.contains("Phase 8"));
    }

    #[test]
    fn route_refuses_two_databases() {
        let message = refusal(&[
            source("sample", SourceKind::Sqlite, "sample.db"),
            source("warehouse", SourceKind::DuckDb, "warehouse.duckdb"),
        ]);
        assert!(message.contains("one database"));
        assert!(message.contains("`sample`") && message.contains("`warehouse`"));

        let message = refusal(&[
            source("a", SourceKind::Sqlite, "a.db"),
            source("b", SourceKind::Sqlite, "b.db"),
        ]);
        assert!(message.contains("`a`, `b`"));

        let message = refusal(&[
            source("a", SourceKind::Postgres, "postgres://a/db"),
            source("b", SourceKind::Postgres, "postgres://b/db"),
        ]);
        assert!(message.contains("one database"));
    }

    #[test]
    fn route_refuses_database_file_with_a_file() {
        let message = refusal(&[
            source("warehouse", SourceKind::DuckDb, "warehouse.duckdb"),
            source("users", SourceKind::File, "users.csv"),
        ]);
        assert!(message.contains("DuckDB database file `warehouse`"));
        assert!(message.contains("`users`"));
    }

    #[test]
    fn route_refuses_an_empty_target() {
        let message = refusal(&[]);
        assert_eq!(message, "no source was given");
        assert_eq!(
            Error::routing(message).to_string(),
            "cannot route the query: no source was given"
        );
    }

    #[test]
    fn route_decision_prints_three_lines() {
        let one = route(&[source("sample", SourceKind::Sqlite, "sample.db")]).unwrap();
        assert_eq!(
            one.to_string(),
            "engine: native SQLite\n\
             source: sample\n\
             reason: `sample` is a SQLite database, which SQLite executes natively"
        );

        let two = route(&[
            source("users", SourceKind::File, "users.csv"),
            source("payments", SourceKind::File, "payments.csv"),
        ])
        .unwrap();
        assert_eq!(
            two.to_string(),
            "engine: embedded DuckDB\n\
             sources: users, payments\n\
             reason: local data files are read together by embedded DuckDB in one read-only session"
        );
        assert_eq!(two.to_string().lines().count(), 3);
    }

    #[test]
    fn route_refusal_names_sources_but_not_locations() {
        let cases = [
            vec![
                source("db", SourceKind::Postgres, "postgres://secret-host-one/db"),
                source(
                    "users",
                    SourceKind::File,
                    "/private/secret-dir-two/users.csv",
                ),
            ],
            vec![
                source(
                    "sample",
                    SourceKind::Sqlite,
                    "/private/secret-dir-one/sample.db",
                ),
                source(
                    "users",
                    SourceKind::File,
                    "/private/secret-dir-two/users.csv",
                ),
            ],
            vec![
                source(
                    "sample",
                    SourceKind::Sqlite,
                    "/private/secret-dir-one/sample.db",
                ),
                source(
                    "other",
                    SourceKind::Sqlite,
                    "/private/secret-dir-two/other.db",
                ),
            ],
            vec![
                source(
                    "warehouse",
                    SourceKind::DuckDb,
                    "/private/secret-dir-one/w.duckdb",
                ),
                source(
                    "users",
                    SourceKind::File,
                    "/private/secret-dir-two/users.csv",
                ),
            ],
        ];
        for sources in cases {
            let message = Error::routing(refusal(&sources)).to_string();
            assert!(!message.contains("secret"), "{message}");
            assert!(!message.contains('\n'), "{message}");
            for config in &sources {
                assert!(message.contains(config.name()), "{message}");
            }
        }
    }
}
