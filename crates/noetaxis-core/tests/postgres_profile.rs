//! Profiling and relationship discovery run natively on the PostgreSQL
//! connector against the fixture server: every table of the fixture is
//! profiled, exactly under the default budget, a column the server cannot
//! compare is an observation, a missing privilege is [`Error::PermissionDenied`]
//! and a table the role may not read an observation of the run, and a table
//! over a lowered budget is read through a native `TABLESAMPLE`.
//!
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::time::SystemTime;

use noetaxis_core::intelligence::sql::Sampling;
use noetaxis_core::intelligence::{
    ColumnExactness, ColumnKind, ColumnProfile, Exactness, ObservationKind, ProfileOptions,
    ProfileReport, Scalar, TableProfile, TopValue, discover_relationships, profile,
};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{
    CancelHandle, Capabilities, Connection, Connector, Error, QueryOptions, RecordBatchStream,
    Result, SourceMetadata, SqlDialect,
};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Config, NoTls};

use postgres_support::{READER_PASSWORD, Server, Url, server};

fn connect(url: &Url) -> PostgresConnection {
    PostgresConnector::from_url("fixture", &url.build())
        .unwrap()
        .connect()
        .unwrap()
}

/// A connection that records every statement it runs.
struct Recording {
    inner: PostgresConnection,
    executed: Vec<String>,
}

impl Connection for Recording {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn discover(&self) -> Result<SourceMetadata> {
        self.inner.discover()
    }

    fn execute(
        &mut self,
        sql: &str,
        options: &QueryOptions,
    ) -> Result<Box<dyn RecordBatchStream + '_>> {
        self.executed.push(sql.to_string());
        self.inner.execute(sql, options)
    }

    fn cancel_handle(&self) -> Result<CancelHandle> {
        self.inner.cancel_handle()
    }

    fn dialect(&self) -> SqlDialect {
        self.inner.dialect()
    }
}

/// Runs `ANALYZE` on `table` as the superuser with a raw driver client, so the
/// server's row estimate of the table is current whether or not autovacuum
/// has analyzed it yet; it changes no row.
fn analyze(server: &Server, table: &str) {
    let mut config = Config::new();
    config
        .host(&server.host)
        .port(server.port)
        .user(&server.user)
        .password(&server.password)
        .dbname(&server.dbname)
        .ssl_mode(SslMode::Disable);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (client, connection) = config.connect(NoTls).await.unwrap();
        let connection = tokio::spawn(connection);
        client
            .batch_execute(&format!("ANALYZE {table}"))
            .await
            .unwrap();
        drop(client);
        connection.await.unwrap().unwrap();
    });
}

/// The profile of `schema`.`name`.
fn table<'a>(report: &'a ProfileReport, schema: &str, name: &str) -> &'a TableProfile {
    report
        .profiles
        .iter()
        .find(|profile| profile.table.schema().name() == schema && profile.table.name() == name)
        .unwrap_or_else(|| panic!("no profile of {schema}.{name}: {report:?}"))
}

fn column<'a>(profile: &'a TableProfile, name: &str) -> &'a ColumnProfile {
    profile
        .columns
        .iter()
        .find(|column| column.name == name)
        .unwrap_or_else(|| panic!("no column {name}: {profile:?}"))
}

fn top(values: &[(&str, u64)]) -> Vec<TopValue> {
    values
        .iter()
        .map(|(value, count)| TopValue {
            value: (*value).to_string(),
            count: *count,
        })
        .collect()
}

#[test]
fn every_table_of_the_fixture_is_profiled_natively() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    assert_eq!(connection.dialect(), SqlDialect::Postgres);
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();

    for profile in &report.profiles {
        assert_eq!(profile.row_count_exactness, Exactness::Exact);
        assert_eq!((profile.sample_size, profile.sampling), (None, None));
        assert!(
            profile
                .columns
                .iter()
                .all(|column| column.exactness == ColumnExactness::all(Exactness::Exact))
        );
    }

    for (schema, name, rows, columns) in [
        ("shop", "customers", 4, 4),
        ("shop", "products", 3, 6),
        ("shop", "orders", 4, 4),
        ("shop", "OrderItems", 5, 4),
        ("shop", "audit_log", 2, 1),
        ("shop", "customer_orders", 4, 4),
        ("analytics", "events", 2500, 4),
        ("analytics", "type_samples", 5, 25),
        ("ledger", "accounts", 4, 2),
        ("ledger", "payroll", 2, 2),
        ("ledger", "statements", 4, 3),
        ("ledger", "transfers", 5, 3),
    ] {
        let profile = table(&report, schema, name);
        assert_eq!(
            (profile.row_count, profile.column_count),
            (rows, columns),
            "{schema}.{name}"
        );
    }

    let customers = table(&report, "shop", "customers");
    assert_eq!(customers.columns.len(), 4);
    let city = column(customers, "city");
    assert_eq!(city.kind, ColumnKind::Text);
    assert_eq!((city.null_count, city.distinct_count), (1, 2));
    assert_eq!(city.top_values, top(&[("Seoul", 2), ("Busan", 1)]));
    let id = column(customers, "id");
    assert_eq!(id.declared_type.as_deref(), Some("integer"));
    assert_eq!(id.min, Some(Scalar::Integer(1)));
    assert_eq!(id.max, Some(Scalar::Integer(4)));
    // AVG of an integer is numeric on the server, read as double precision.
    assert_eq!(id.avg, Some(2.5));

    // MIN and MAX of a decimal column are the server's text, at its scale.
    let price = column(table(&report, "shop", "products"), "price");
    assert_eq!(price.kind, ColumnKind::Numeric);
    assert_eq!(price.min, Some(Scalar::Text("19.50".into())));
    assert_eq!(price.max, Some(Scalar::Text("189.00".into())));
    assert!((price.avg.unwrap() - 86.133_333_333_333_33).abs() < 1e-9);

    // Top values by count descending, then by value byte by byte.
    let kind = column(table(&report, "analytics", "events"), "kind");
    assert_eq!(
        kind.top_values,
        top(&[("click", 834), ("purchase", 833), ("view", 833)])
    );
    let samples = table(&report, "analytics", "type_samples");
    assert_eq!(
        column(samples, "label").top_values,
        top(&[("", 1), ("café", 1)])
    );
    let day = column(samples, "day");
    assert_eq!(day.kind, ColumnKind::Date);
    assert_eq!(day.min, Some(Scalar::Text("1970-01-01".into())));
    assert_eq!(day.max, Some(Scalar::Text("2026-03-01".into())));
}

/// `json` has no equality operator, so `COUNT(DISTINCT doc)` fails on the
/// server: the column is left out with an observation carrying the server's
/// message, and the rest of the table and the run go on.
#[test]
fn a_json_column_is_an_observation_and_the_run_succeeds() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.admin());
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();

    let samples = table(&report, "analytics", "type_samples");
    assert_eq!(samples.column_count, 25);
    assert_eq!(samples.columns.len(), 24);
    assert!(samples.columns.iter().all(|column| column.name != "doc"));
    assert_eq!(column(samples, "docb").kind, ColumnKind::Text);

    let [observation] = report.observations.as_slice() else {
        panic!("{:?}", report.observations);
    };
    assert_eq!(observation.table, samples.table);
    assert_eq!(observation.column.as_deref(), Some("doc"));
    assert_eq!(observation.kind, ObservationKind::ColumnSkipped);
    assert!(
        observation.reason.contains("SQLSTATE 42883") && observation.reason.contains("json"),
        "{}",
        observation.reason
    );
    for leak in [
        server.password.as_str(),
        server.host.as_str(),
        "postgres://",
    ] {
        assert!(!observation.reason.contains(leak), "{}", observation.reason);
    }

    // The session stays usable after the failed statement.
    let metadata = connection.discover().unwrap();
    let relationships = discover_relationships(
        &mut connection,
        metadata.tables(),
        &report.profiles,
        &QueryOptions::default(),
        SystemTime::UNIX_EPOCH,
    )
    .unwrap()
    .relationships;
    let keys: Vec<String> = relationships.iter().map(|r| r.key()).collect();
    for key in [
        "orders.customer_id->customers.id",
        "events.customer_id->customers.id",
        "OrderItems.product_id->products.id",
    ] {
        assert!(keys.iter().any(|found| found == key), "{key}: {keys:?}");
    }
}

/// A missing privilege is [`Error::PermissionDenied`], which reads like a query
/// error and names the object and the SQLSTATE, and the session stays usable.
#[test]
fn a_missing_privilege_is_a_permission_error() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let error = connection
        .execute(
            "SELECT rolname FROM pg_catalog.pg_authid",
            &QueryOptions::default(),
        )
        .err()
        .unwrap();
    match &error {
        Error::PermissionDenied { message, .. } => {
            assert!(
                message.contains("pg_authid") && message.contains("SQLSTATE 42501"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }
    let text = error.to_string();
    assert!(
        text.starts_with("query failed: ") && text.contains("permission denied for table"),
        "{text}"
    );
    assert!(!text.contains(READER_PASSWORD), "{text}");

    let mut rows = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap();
    assert_eq!(rows.next().unwrap().unwrap().num_rows(), 1);
}

/// AC-6: as `noetaxis_reader`, which has no SELECT on `ledger.payroll`, that
/// table is one observation naming it and the missing permission, every other
/// table is profiled whole, and the session answers a later statement.
#[test]
fn an_unreadable_table_is_an_observation_and_the_rest_is_profiled() {
    let Some(server) = server() else { return };
    let mut connection = connect(&server.reader());
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();

    let tables: Vec<_> = report
        .observations
        .iter()
        .filter(|observation| observation.column.is_none())
        .collect();
    let [observation] = tables.as_slice() else {
        panic!("{:?}", report.observations);
    };
    assert_eq!(
        (observation.table.schema().name(), observation.table.name()),
        ("ledger", "payroll")
    );
    assert_eq!(observation.kind, ObservationKind::PermissionDenied);
    assert!(
        observation
            .reason
            .contains("permission denied for table payroll")
            && observation.reason.contains("SQLSTATE 42501"),
        "{}",
        observation.reason
    );
    assert!(
        !observation.reason.contains(READER_PASSWORD),
        "{}",
        observation.reason
    );
    assert!(
        report
            .profiles
            .iter()
            .all(|profile| profile.table != observation.table)
    );

    // Every other table of the source has a profile, read whole, with every
    // column but the `json` one, which is a column observation as for any role.
    let metadata = connection.discover().unwrap();
    let readable: Vec<_> = metadata
        .tables()
        .map(|table| &table.id)
        .filter(|table| **table != observation.table)
        .collect();
    let profiled: Vec<_> = report.profiles.iter().map(|p| &p.table).collect();
    assert_eq!(profiled, readable);
    for profile in &report.profiles {
        assert_eq!(profile.row_count_exactness, Exactness::Exact);
        assert!(
            profile
                .columns
                .iter()
                .all(|column| column.exactness == ColumnExactness::all(Exactness::Exact))
        );
        let skipped = usize::from(profile.table.name() == "type_samples");
        assert_eq!(
            profile.columns.len() + skipped,
            profile.column_count,
            "{profile:?}"
        );
    }
    let columns: Vec<_> = report
        .observations
        .iter()
        .filter_map(|observation| {
            observation
                .column
                .as_deref()
                .map(|column| (observation.table.name(), column, observation.kind))
        })
        .collect();
    assert_eq!(
        columns,
        [("type_samples", "doc", ObservationKind::ColumnSkipped)]
    );
    for (schema, name, rows) in [
        ("ledger", "accounts", 4),
        ("ledger", "transfers", 5),
        ("ledger", "statements", 4),
    ] {
        let profile = table(&report, schema, name);
        assert_eq!(profile.row_count, rows, "{schema}.{name}");
        assert_eq!(profile.columns.len(), profile.column_count);
    }

    // The failed statement left the session usable.
    let mut rows = connection
        .execute("SELECT 1 AS one", &QueryOptions::default())
        .unwrap();
    assert_eq!(rows.next().unwrap().unwrap().num_rows(), 1);
}

/// AC-4: with a budget of three rows, the analyzed `analytics.events` is read
/// through `TABLESAMPLE BERNOULLI` with the server's estimate as its row count,
/// the view `shop.customer_orders`, which has no estimate, through `LIMIT`, and
/// every statement that reads either is the bounded count or reads the sample.
#[test]
fn a_table_over_the_budget_is_profiled_on_a_native_sample() {
    let Some(server) = server() else { return };
    analyze(server, "analytics.events");
    let mut connection = Recording {
        inner: connect(&server.admin()),
        executed: Vec::new(),
    };
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions { row_budget: 3 },
    )
    .unwrap();

    let events = table(&report, "analytics", "events");
    assert_eq!(events.row_count_exactness, Exactness::Estimated);
    assert_eq!(events.row_count, 2500);
    assert!(events.sample_size.unwrap() <= 3, "{events:?}");
    assert_eq!(
        events.sampling,
        Some(Sampling::Bernoulli {
            percent: 0.12,
            rows: 3
        })
    );
    let view = table(&report, "shop", "customer_orders");
    assert_eq!(view.row_count_exactness, Exactness::Estimated);
    assert_eq!(view.row_count, 4);
    assert_eq!(view.sample_size, Some(3));
    assert_eq!(view.sampling, Some(Sampling::Limit { rows: 3 }));
    for profile in [events, view] {
        assert_eq!(profile.columns.len(), 4);
        for column in &profile.columns {
            assert_eq!(column.exactness, ColumnExactness::all(Exactness::Sampled));
            assert!(
                column.null_count <= 3 && column.distinct_count <= 3,
                "{column:?}"
            );
        }
    }
    // A table within the budget is still read whole.
    let products = table(&report, "shop", "products");
    assert_eq!(
        (products.row_count, products.row_count_exactness),
        (3, Exactness::Exact)
    );

    for (reference, clause) in [
        (
            "\"analytics\".\"events\"",
            "TABLESAMPLE BERNOULLI(0.12) REPEATABLE(1) LIMIT 3",
        ),
        ("\"shop\".\"customer_orders\"", "LIMIT 3"),
    ] {
        let mut reads = 0;
        for statement in &connection.executed {
            for (at, _) in statement.match_indices(reference) {
                let rest = &statement[at + reference.len()..];
                assert!(
                    rest.starts_with(" LIMIT 4) AS bounded")
                        || rest.starts_with(&format!(" {clause}) AS sampled")),
                    "{statement}"
                );
                reads += 1;
            }
        }
        assert!(reads > 2, "{reference}: {:?}", connection.executed);
    }
    assert!(
        connection
            .executed
            .iter()
            .any(|sql| sql.contains("pg_catalog.pg_class") && sql.contains("'events'"))
    );
}
