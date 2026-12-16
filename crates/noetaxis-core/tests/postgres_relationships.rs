//! Relationship discovery on the PostgreSQL connector against the fixture
//! server: the foreign keys the fixture declares are reported as declared,
//! with their constraint names, apart from the edges inference finds, and
//! discovery over two sources is refused.
//!
//! The schema `ledger` of `fixtures/postgres.sql` holds the cases:
//! `transfers.payer` declares a foreign key to `accounts.id` under a name that
//! shares no token with its target, and `statements.account_id` references
//! `accounts.id` without any constraint.
//! `postgres_support` describes the server and when these tests skip or fail.

#![cfg(feature = "postgres")]

mod postgres_support;

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use noetaxis_core::intelligence::signals::NAME_SIMILARITY_FLOOR;
use noetaxis_core::intelligence::{
    CONFIDENCE_FLOOR, CROSS_SOURCE_REFUSAL, Cardinality, DECLARED_CONFIDENCE, ProfileOptions,
    Provenance, Relationship, RelationshipKind, TableProfile, discover_relationships, profile,
    profile_tables,
};
use noetaxis_core::postgres::{PostgresConnection, PostgresConnector};
use noetaxis_core::{
    CancelHandle, Capabilities, Connection, Connector, Error, QueryOptions, RecordBatchStream,
    Result, SourceMetadata, SqlDialect, TableMetadata,
};

use postgres_support::{Url, server};

fn connect(source: &str, url: &Url) -> PostgresConnection {
    PostgresConnector::from_url(source, &url.build())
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

fn relationship<'a>(relationships: &'a [Relationship], key: &str) -> &'a Relationship {
    relationships
        .iter()
        .find(|relationship| relationship.key() == key)
        .unwrap_or_else(|| {
            let keys: Vec<String> = relationships.iter().map(Relationship::key).collect();
            panic!("no relationship {key}: {keys:?}")
        })
}

/// The tables of `schema` in `metadata`.
fn tables_of<'a>(metadata: &'a SourceMetadata, schema: &str) -> Vec<&'a TableMetadata> {
    metadata
        .tables()
        .filter(|table| table.id.schema().name() == schema)
        .collect()
}

/// AC-2: the declared foreign keys of the fixture are declared with their
/// constraint names, the undeclared `statements.account_id` is inferred, no
/// key is reported under both kinds, and `transfers.payer`, whose name
/// similarity is below the floor inference prunes at, is present with the
/// declared confidence rather than a weighted sum.
#[test]
fn declared_foreign_keys_are_declared_and_the_undeclared_one_is_inferred() {
    let Some(server) = server() else { return };
    let mut connection = connect("fixture", &server.admin());
    let report = profile(
        &mut connection,
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap();
    let metadata = connection.discover().unwrap();
    let observed_at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_765_000_000_000);
    let discovery = discover_relationships(
        &mut connection,
        metadata.tables(),
        &report.profiles,
        &QueryOptions::default(),
        observed_at,
    )
    .unwrap();
    assert!(
        discovery.observations.is_empty(),
        "{:?}",
        discovery.observations
    );
    let relationships = &discovery.relationships;
    assert!(relationships.iter().all(|r| r.observed_at == observed_at));

    for (key, constraint) in [
        ("transfers.payer->accounts.id", "transfers_payer_fkey"),
        (
            "orders.customer_id->customers.id",
            "orders_customer_id_fkey",
        ),
        (
            "events.customer_id->customers.id",
            "events_customer_id_fkey",
        ),
        ("OrderItems.order_id->orders.id", "OrderItems_order_id_fkey"),
        (
            "OrderItems.product_id->products.id",
            "OrderItems_product_id_fkey",
        ),
    ] {
        let declared = relationship(relationships, key);
        assert_eq!(declared.kind, RelationshipKind::Declared, "{key}");
        assert_eq!(
            declared.provenance,
            Provenance::Constraint {
                name: Some(constraint.into())
            },
            "{key}"
        );
        assert_eq!(declared.confidence, DECLARED_CONFIDENCE, "{key}");
        assert_eq!(declared.cardinality, Cardinality::ManyToOne, "{key}");
        assert_eq!(declared.signals.value_overlap, 1.0, "{key}");
    }

    // Only the declaration reports `payer`: its name similarity to
    // `accounts.id` is below the floor under which inference never even
    // measures a pair, and its confidence is not the weighted sum.
    let payer = relationship(relationships, "transfers.payer->accounts.id");
    assert!(
        payer.signals.name_similarity < NAME_SIMILARITY_FLOOR,
        "{payer:?}"
    );
    assert_eq!(payer.signals.name_similarity, 0.0);

    let account = relationship(relationships, "statements.account_id->accounts.id");
    assert_eq!(account.kind, RelationshipKind::Inferred);
    assert_eq!(account.provenance, Provenance::Inference);
    assert_eq!(account.cardinality, Cardinality::ManyToOne);
    assert!(account.confidence >= CONFIDENCE_FLOOR, "{account:?}");
    assert_eq!(account.signals.value_overlap, 1.0);

    // No column pair is reported twice: not under both kinds, and not in both
    // directions.
    let declared: BTreeSet<String> = relationships
        .iter()
        .filter(|r| r.kind == RelationshipKind::Declared)
        .map(Relationship::key)
        .collect();
    for inferred in relationships
        .iter()
        .filter(|r| r.kind == RelationshipKind::Inferred)
    {
        assert_eq!(inferred.provenance, Provenance::Inference);
        let mirrored = format!("{}->{}", inferred.to, inferred.from);
        assert!(
            !declared.contains(&inferred.key()) && !declared.contains(&mirrored),
            "{} is declared and inferred",
            inferred.key()
        );
    }
    let keys: Vec<String> = relationships.iter().map(Relationship::key).collect();
    let unique: BTreeSet<&String> = keys.iter().collect();
    assert_eq!(unique.len(), keys.len(), "{keys:?}");
}

/// AC-7: profiles of two sources are refused before any statement, with an
/// error that names cross-source discovery and Phase 8.
#[test]
fn discovery_over_two_sources_is_refused() {
    let Some(server) = server() else { return };
    let mut first = Recording {
        inner: connect("first", &server.admin()),
        executed: Vec::new(),
    };
    let mut second = connect("second", &server.reader());
    let first_metadata = first.discover().unwrap();
    let second_metadata = second.discover().unwrap();
    let mut profiles: Vec<TableProfile> = profile_tables(
        &mut first,
        tables_of(&first_metadata, "ledger"),
        &QueryOptions::default(),
        &ProfileOptions::default(),
    )
    .unwrap()
    .profiles;
    profiles.extend(
        profile_tables(
            &mut second,
            tables_of(&second_metadata, "ledger"),
            &QueryOptions::default(),
            &ProfileOptions::default(),
        )
        .unwrap()
        .profiles,
    );
    let sources: BTreeSet<&str> = profiles
        .iter()
        .map(|profile| profile.table.schema().source().as_str())
        .collect();
    assert_eq!(sources, BTreeSet::from(["first", "second"]));

    first.executed.clear();
    let error = discover_relationships(
        &mut first,
        first_metadata.tables(),
        &profiles,
        &QueryOptions::default(),
        SystemTime::UNIX_EPOCH,
    )
    .unwrap_err();
    let Error::Routing { .. } = &error else {
        panic!("{error:?}");
    };
    let message = error.to_string();
    assert!(
        message.contains(CROSS_SOURCE_REFUSAL)
            && message.contains("cross-source")
            && message.contains("Phase 8"),
        "{message}"
    );
    assert!(first.executed.is_empty(), "{:?}", first.executed);

    // Tables of one source and profiles of another are refused as well.
    let error = discover_relationships(
        &mut first,
        second_metadata.tables(),
        &profiles[..3],
        &QueryOptions::default(),
        SystemTime::UNIX_EPOCH,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("cross-source") && error.to_string().contains("Phase 8"),
        "{error}"
    );
    assert!(first.executed.is_empty(), "{:?}", first.executed);
}
