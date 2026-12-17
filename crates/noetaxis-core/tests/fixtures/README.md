# Test fixtures of noetaxis-core

`sample.sql` and `sample.db` are the SQLite fixture; AGENTS.md describes how they are kept in sync.

`orders.parquet` and `products.json` are the Parquet and JSON fixtures of the DuckDB connector (`tests/duckdb.rs`), and `warehouse.duckdb` is its DuckDB database fixture.
The CSV tests of that connector read `fixtures/data/users.csv`, `payments.csv` and `events.csv` at the repository root in place, because the output captured from the retired TypeScript implementation was made from them, so they must not change.

Tests never regenerate or write these files.
They compare each file's bytes before and after they query it.

## How the Parquet and JSON fixtures were produced

They were written once by the DuckDB engine this crate bundles: DuckDB v2.0.1 through the `duckdb` crate 1.20001.0 with the `parquet` and `json` features.
A throwaway Rust test opened `duckdb::Connection::open_in_memory()` and ran the SQL below with `execute_batch`, with the output paths pointing at this directory.

```sql
COPY (
  SELECT order_id::BIGINT AS order_id, customer::VARCHAR AS customer,
         amount::DOUBLE AS amount, ordered_on::DATE AS ordered_on,
         shipped::BOOLEAN AS shipped
  FROM (VALUES
    (1001, 'Alice', 42.5, DATE '2026-01-03', true),
    (1002, 'Bob', 18.0, DATE '2026-01-04', false),
    (1003, 'Carol', 99.99, DATE '2026-01-04', true),
    (1004, 'Dan', NULL, DATE '2026-01-05', false),
    (1005, 'Erin', 7.25, DATE '2026-01-06', true),
    (1006, 'Alice', 55.0, DATE '2026-01-07', true)
  ) AS t(order_id, customer, amount, ordered_on, shipped)
  ORDER BY order_id
) TO 'orders.parquet' (FORMAT parquet);

COPY (
  SELECT id::BIGINT AS id, name::VARCHAR AS name, price::DOUBLE AS price,
         category::VARCHAR AS category, stock::BIGINT AS stock
  FROM (VALUES
    (1, 'Keyboard', 49.9, 'hardware', 12),
    (2, 'Mouse', 19.5, 'hardware', 40),
    (3, 'Monitor', 189.0, 'hardware', 3),
    (4, 'Notebook', 4.25, NULL, 120),
    (5, 'Pen', 1.5, 'stationery', 500),
    (6, 'Desk Lamp', 32.0, 'furniture', 0)
  ) AS t(id, name, price, category, stock)
  ORDER BY id
) TO 'products.json' (FORMAT json);
```

`products.json` is newline-delimited JSON, one object per row.

| File | Rows | Columns (DuckDB type) | NULL |
| --- | --- | --- | --- |
| `orders.parquet` | 6 | `order_id` BIGINT, `customer` VARCHAR, `amount` DOUBLE, `ordered_on` DATE, `shipped` BOOLEAN | `amount` of order 1004 |
| `products.json` | 6 | `id` BIGINT, `name` VARCHAR, `price` DOUBLE, `category` VARCHAR, `stock` BIGINT | `category` of product 4 |

## How the DuckDB database fixture was produced

`warehouse.duckdb` was written once by the same bundled engine.
A throwaway Rust test changed its working directory to this directory, opened `duckdb::Connection::open_in_memory()` and ran the SQL below with `execute_batch`.
The block size of 16384 bytes keeps the file at 45056 bytes instead of about 0.5 MB with the default block size; DuckDB reads it without any setting.
Detaching the database checkpointed it, so no `.wal` file was left next to it.

```sql
ATTACH 'warehouse.duckdb' AS warehouse (BLOCK_SIZE 16384);
USE warehouse;
CREATE TABLE orders (
  order_id BIGINT NOT NULL,
  customer VARCHAR NOT NULL,
  amount DOUBLE,
  ordered_on DATE NOT NULL,
  shipped BOOLEAN NOT NULL
);
INSERT INTO orders VALUES
  (1001, 'Alice', 42.5, DATE '2026-01-03', true),
  (1002, 'Bob', 18.0, DATE '2026-01-04', false),
  (1003, 'Carol', 99.99, DATE '2026-01-04', true),
  (1004, 'Dan', NULL, DATE '2026-01-05', false),
  (1005, 'Erin', 7.25, DATE '2026-01-06', true),
  (1006, 'Alice', 55.0, DATE '2026-01-07', true);
CREATE VIEW shipped_orders AS
  SELECT order_id, customer, amount FROM orders WHERE shipped;
USE memory;
DETACH warehouse;
```

Both relations are in the schema `main`.

| Relation | Kind | Rows | Columns (DuckDB type, nullable) | NULL |
| --- | --- | --- | --- | --- |
| `orders` | table | 6 | `order_id` BIGINT NOT NULL, `customer` VARCHAR NOT NULL, `amount` DOUBLE NULL, `ordered_on` DATE NOT NULL, `shipped` BOOLEAN NOT NULL | `amount` of order 1004 |
| `shipped_orders` | view | 4 | `order_id` BIGINT NULL, `customer` VARCHAR NULL, `amount` DOUBLE NULL | none |

The tests open it read-only, in place or as a scratch copy, and also compare the listing of its directory before and after, so a sidecar such as a `.wal` file would be noticed.

To change a fixture, edit the SQL here, run it the same way, and update the expected values in `tests/duckdb.rs` and `tests/duckdb_containment.rs`.

## The PostgreSQL fixture

`postgres.sql` is the fixture of the PostgreSQL connector, which the integration tests gated on the `postgres` feature run against a real server.
The server is the pinned `postgres:18.7` image started by `scripts/postgres-fixture.sh` at the repository root, with TLS on and a test certificate authority generated inside the container; AGENTS.md describes the command and the variables.
No certificate, key or database file is committed: the script generates them, and the test setup builds the data from `postgres.sql`.

The script drops and recreates its own schemas, so it can run again on the same server.
It holds no `BEGIN` or `COMMIT`, because it is meant to run inside one transaction through the simple query protocol.
By hand, with the fixture server running, it loads with `docker exec -i noetaxis-postgres-fixture psql -U postgres -d noetaxis_test -v ON_ERROR_STOP=1 -1 -f - < crates/noetaxis-core/tests/fixtures/postgres.sql`.

The test setup loads it before the tests use the server.
It takes a PostgreSQL advisory lock, so concurrent tests and test binaries load it once at a time.
It compares a content marker of the file stored on the server with the file's current content, and skips loading when they match.
Otherwise it runs the whole file in one transaction and stores the new marker in that same transaction, so a failed load leaves the previous data and marker in place.
Tests never write this file, and they never write the fixture data: every query they run goes through the connector's read-only path.

| Relation | Kind | Rows | Columns (PostgreSQL type, nullable) | Constraints |
| --- | --- | --- | --- | --- |
| `shop.customers` | table | 4 | `id` integer NOT NULL, `email` character varying(40) NOT NULL, `name` text NOT NULL, `city` text NULL | `customers_pkey` primary key (`id`), `customers_email_key` unique (`email`) |
| `shop.products` | table | 3 | `id` integer NOT NULL, `sku` text NOT NULL, `title` text NOT NULL, `price` numeric(10,2) NOT NULL, `active` boolean NOT NULL, `description` text NULL | `products_pkey` primary key (`id`), `products_sku_key` unique (`sku`) |
| `shop.orders` | table | 4 | `id` bigint NOT NULL, `customer_id` integer NOT NULL, `status` text NOT NULL, `note` text NULL | `orders_pkey` primary key (`id`), `orders_customer_id_fkey` foreign key (`customer_id`) to `shop.customers` (`id`) |
| `shop."OrderItems"` | table | 5 | `order_id` bigint NOT NULL, `product_id` integer NOT NULL, `quantity` smallint NOT NULL, `"unitPrice"` numeric(10,2) NOT NULL | `OrderItems_pkey` primary key (`order_id`, `product_id`), `OrderItems_order_id_fkey` foreign key (`order_id`) to `shop.orders` (`id`), `OrderItems_product_id_fkey` foreign key (`product_id`) to `shop.products` (`id`) |
| `shop.audit_log` | table | 2 | `message` text NOT NULL | none |
| `shop.customer_orders` | view | 4 | `customer_id` integer NULL, `customer_name` text NULL, `order_id` bigint NULL, `status` text NULL | none |
| `analytics.events` | table | 2500 | `id` integer NOT NULL, `customer_id` integer NULL, `kind` text NOT NULL, `payload` text NULL | `events_pkey` primary key (`id`), `events_customer_id_fkey` foreign key (`customer_id`) to `shop.customers` (`id`) |
| `analytics.type_samples` | table | 5 | `id` integer NOT NULL, `flag` boolean NULL, `small` smallint NULL, `medium` integer NULL, `large` bigint NULL, `ratio` real NULL, `measure` double precision NULL, `price` numeric(10,2) NULL, `amount` numeric NULL, `wide` numeric(50,10) NULL, `label` text NULL, `code` character varying(8) NULL, `fixed` character(4) NULL, `payload` bytea NULL, `day` date NULL, `clock` time without time zone NULL, `moment` timestamp without time zone NULL, `instant` timestamp with time zone NULL, `span` interval NULL, `token` uuid NULL, `doc` json NULL, `docb` jsonb NULL, `status` shop.order_status NULL, `counts` integer[] NULL, `tags` text[] NULL | `type_samples_pkey` primary key (`id`) |
| `ledger.accounts` | table | 4 | `id` integer NOT NULL, `holder` text NOT NULL | `accounts_pkey` primary key (`id`) |
| `ledger.payroll` | table | 2 | `id` integer NOT NULL, `salary` bigint NOT NULL | `payroll_pkey` primary key (`id`) |
| `ledger.statements` | table | 4 | `id` integer NOT NULL, `account_id` integer NOT NULL, `period` date NOT NULL | `statements_pkey` primary key (`id`) |
| `ledger.transfers` | table | 5 | `id` integer NOT NULL, `payer` integer NOT NULL, `cents` bigint NOT NULL | `transfers_pkey` primary key (`id`), `transfers_payer_fkey` foreign key (`payer`) to `ledger.accounts` (`id`) |

The types are the canonical names PostgreSQL's `format_type` returns, which is how the server stores them.
PostgreSQL 18 also records each `NOT NULL` as a constraint of type `n` in `pg_constraint`, named such as `customers_id_not_null`; the table lists only primary, foreign and unique constraints.

The NULL values are the `city` of customer 2 (Bob), the `description` of product 2, the `note` of orders 1002 and 1003, the `customer_id` of every fifth event and the `payload` of every seventh event.
`shop."OrderItems"` and its column `"unitPrice"` are quoted mixed-case identifiers, so discovery must return them with that exact case.
`analytics.events` holds more rows than a small batch bound, for the batch size tests.
`analytics.type_samples` has one column per PostgreSQL type the connector maps, for the type tests.
Its row 1 holds ordinary values, including a text with a non-ASCII character, arrays with a NULL element and a numeric with more than 38 significant digits.
Row 2 is NULL in every column but `id`.
Row 3 holds edge values: NaN in `ratio`, `measure` and `amount`, empty texts, an empty `bytea`, the Unix epoch, an empty array and an array holding only NULL.
Rows 4 and 5 hold `Infinity` and `-Infinity` in `ratio`, `measure` and `amount`, and NULL in every other column but `id`.
Its column `status` has the enum type `shop.order_status`, with the labels `pending`, `shipped` and `cancelled`; an enum is a type, not a relation, so discovery does not list it.
The domain `shop.positive_price` over `numeric(10,2)` is not used by any table; the type tests cast to it.

The schema `ledger` holds the cases of the relationship and permission tests (`tests/postgres_relationships.rs` and `tests/postgres_profile.rs`).
Its table names occur in no other schema, since relationship keys name tables by their bare name, and its account ids 10 to 40 are values of no other key column.
`ledger.transfers.payer` declares a foreign key to `ledger.accounts.id` under a name that shares no token with `accounts` or `id`, so its name similarity is below the floor of inference and only the declaration reports it.
`ledger.statements.account_id` references `ledger.accounts.id` by name and by value, every value being an account id, but has no constraint, so only inference reports it.
`ledger.payroll` is the one table of the fixture that `noetaxis_reader` may not read.

Two objects exist for the server-side read-only tests and are not relations.
`shop.ticket_numbers` is a sequence, so `nextval('shop.ticket_numbers')` writes.
`shop.record_audit(message text)` is a SQL function that inserts a row into `shop.audit_log` and returns its row count, so `SELECT shop.record_audit('x')` passes as a single SELECT but writes on the server.
In a read-only transaction both fail with SQLSTATE 25006.

The script also creates or updates the login role `noetaxis_reader`, guarded in a `DO` block because roles belong to the whole server.
Its password is `reader@noetaxis/pw:42% safe`, a test-only value that holds an at sign, a slash, a colon, a percent sign and a space, so a URL must percent-encode it as `reader%40noetaxis%2Fpw%3A42%25%20safe`.
It has only `USAGE` on the schemas `shop`, `analytics` and `ledger`, `SELECT` on every table and view of `shop` and `analytics`, and `SELECT` on `ledger.accounts`, `ledger.statements` and `ledger.transfers`, granted table by table.
It has no privilege on `ledger.payroll`, and the script sets no default privileges, so reading that table fails with SQLSTATE 42501 while discovery still lists it.
Its default `TimeZone` is `Asia/Seoul` (`ALTER ROLE ... SET`), so the time zone tests show that the connector's own session time zone, UTC, wins over a role default.

To change the fixture, edit `postgres.sql` and the table above, and update the expected values in the PostgreSQL tests; the next test run reloads it because its content changed.
