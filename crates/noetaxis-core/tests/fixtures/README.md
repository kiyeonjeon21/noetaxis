# Test fixtures of noetaxis-core

`sample.sql` and `sample.db` are the SQLite fixture; AGENTS.md describes how they are kept in sync.

`orders.parquet` and `products.json` are the Parquet and JSON fixtures of the DuckDB connector (`tests/duckdb.rs`), and `warehouse.duckdb` is its DuckDB database fixture.
The CSV tests of that connector read `fixtures/data/users.csv`, `payments.csv` and `events.csv` at the repository root in place, because those files are frozen inputs of the TypeScript oracle.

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
