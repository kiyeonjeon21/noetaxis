-- PostgreSQL fixture of noetaxis-core; README.md in this directory describes it.
-- Idempotent: it drops and recreates its own objects, so it can run again on the same server.
-- Run it inside one transaction through the simple query protocol; it has no BEGIN or COMMIT.
-- Constraints are named explicitly, so the discovery tests can expect exact names.

-- Keeps the notices of the drops below out of the loader's output, for this transaction only.
SET LOCAL client_min_messages = warning;

DROP SCHEMA IF EXISTS shop CASCADE;
DROP SCHEMA IF EXISTS analytics CASCADE;
DROP SCHEMA IF EXISTS ledger CASCADE;

-- A login role with only USAGE and SELECT grants.
-- Its password holds URL-special characters: at sign, slash, colon, percent sign and space.
-- Its default time zone is not UTC, so the tests show that the connector's session option wins.
DO $role$
BEGIN
  IF EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = 'noetaxis_reader') THEN
    ALTER ROLE noetaxis_reader LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE
      PASSWORD 'reader@noetaxis/pw:42% safe';
  ELSE
    CREATE ROLE noetaxis_reader LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE
      PASSWORD 'reader@noetaxis/pw:42% safe';
  END IF;
  ALTER ROLE noetaxis_reader SET TimeZone = 'Asia/Seoul';
END
$role$;

CREATE SCHEMA shop;
CREATE SCHEMA analytics;
CREATE SCHEMA ledger;

CREATE TABLE shop.customers (
  id integer NOT NULL,
  email varchar(40) NOT NULL,
  name text NOT NULL,
  city text,
  CONSTRAINT customers_pkey PRIMARY KEY (id),
  CONSTRAINT customers_email_key UNIQUE (email)
);

INSERT INTO shop.customers (id, email, name, city) VALUES
  (1, 'alice@example.com', 'Alice', 'Seoul'),
  (2, 'bob@example.com', 'Bob', NULL),
  (3, 'carol@example.com', 'Carol', 'Busan'),
  (4, 'dan@example.com', 'Dan', 'Seoul');

CREATE TABLE shop.products (
  id integer NOT NULL,
  sku text NOT NULL,
  title text NOT NULL,
  price numeric(10,2) NOT NULL,
  active boolean NOT NULL,
  description text,
  CONSTRAINT products_pkey PRIMARY KEY (id),
  CONSTRAINT products_sku_key UNIQUE (sku)
);

INSERT INTO shop.products (id, sku, title, price, active, description) VALUES
  (1, 'KB-01', 'Keyboard', 49.90, true, 'Mechanical keyboard'),
  (2, 'MS-01', 'Mouse', 19.50, true, NULL),
  (3, 'MN-01', 'Monitor', 189.00, false, '27 inch monitor');

CREATE TABLE shop.orders (
  id bigint NOT NULL,
  customer_id integer NOT NULL,
  status text NOT NULL,
  note text,
  CONSTRAINT orders_pkey PRIMARY KEY (id),
  CONSTRAINT orders_customer_id_fkey FOREIGN KEY (customer_id)
    REFERENCES shop.customers (id)
);

INSERT INTO shop.orders (id, customer_id, status, note) VALUES
  (1001, 1, 'shipped', 'Leave at the door'),
  (1002, 2, 'pending', NULL),
  (1003, 1, 'shipped', NULL),
  (1004, 3, 'cancelled', 'Customer request');

-- A quoted mixed-case table with a quoted mixed-case column and a two-column primary key.
CREATE TABLE shop."OrderItems" (
  order_id bigint NOT NULL,
  product_id integer NOT NULL,
  quantity smallint NOT NULL,
  "unitPrice" numeric(10,2) NOT NULL,
  CONSTRAINT "OrderItems_pkey" PRIMARY KEY (order_id, product_id),
  CONSTRAINT "OrderItems_order_id_fkey" FOREIGN KEY (order_id)
    REFERENCES shop.orders (id),
  CONSTRAINT "OrderItems_product_id_fkey" FOREIGN KEY (product_id)
    REFERENCES shop.products (id)
);

INSERT INTO shop."OrderItems" (order_id, product_id, quantity, "unitPrice") VALUES
  (1001, 1, 1, 49.90),
  (1001, 2, 2, 19.50),
  (1002, 3, 1, 189.00),
  (1003, 2, 1, 19.50),
  (1004, 1, 1, 49.90);

-- The target of the server-side read-only tests: a function that writes here and a sequence.
CREATE TABLE shop.audit_log (
  message text NOT NULL
);

INSERT INTO shop.audit_log (message) VALUES
  ('fixture loaded'),
  ('second entry');

CREATE SEQUENCE shop.ticket_numbers;

CREATE FUNCTION shop.record_audit(message text) RETURNS bigint
LANGUAGE sql
AS $fn$
  INSERT INTO shop.audit_log (message) VALUES ($1);
  SELECT count(*) FROM shop.audit_log;
$fn$;

CREATE VIEW shop.customer_orders AS
  SELECT c.id AS customer_id, c.name AS customer_name, o.id AS order_id, o.status
  FROM shop.customers AS c
  JOIN shop.orders AS o ON o.customer_id = c.id;

-- More rows than a small batch bound, with a foreign key into the other schema.
CREATE TABLE analytics.events (
  id integer NOT NULL,
  customer_id integer,
  kind text NOT NULL,
  payload text,
  CONSTRAINT events_pkey PRIMARY KEY (id),
  CONSTRAINT events_customer_id_fkey FOREIGN KEY (customer_id)
    REFERENCES shop.customers (id)
);

INSERT INTO analytics.events (id, customer_id, kind, payload)
SELECT
  g,
  CASE WHEN g % 5 = 0 THEN NULL ELSE g % 4 + 1 END,
  (ARRAY['view', 'click', 'purchase'])[g % 3 + 1],
  CASE WHEN g % 7 = 0 THEN NULL ELSE 'event ' || g END
FROM generate_series(1, 2500) AS g;

-- An enum and a domain, for the type tests.
CREATE TYPE shop.order_status AS ENUM ('pending', 'shipped', 'cancelled');
CREATE DOMAIN shop.positive_price AS numeric(10,2) CHECK (VALUE > 0);

-- One column per PostgreSQL type the connector maps, for the type tests.
-- Row 1 holds ordinary values, row 2 only NULLs, row 3 edge values and NaN,
-- rows 4 and 5 the infinities of the floating-point and numeric columns.
CREATE TABLE analytics.type_samples (
  id integer NOT NULL,
  flag boolean,
  small smallint,
  medium integer,
  large bigint,
  ratio real,
  measure double precision,
  price numeric(10,2),
  amount numeric,
  wide numeric(50,10),
  label text,
  code varchar(8),
  fixed char(4),
  payload bytea,
  day date,
  clock time,
  moment timestamp,
  instant timestamptz,
  span interval,
  token uuid,
  doc json,
  docb jsonb,
  status shop.order_status,
  counts integer[],
  tags text[],
  CONSTRAINT type_samples_pkey PRIMARY KEY (id)
);

INSERT INTO analytics.type_samples VALUES
  (1, true, -32768, 2147483647, -9223372036854775808, 1.5, -2.25, 49.90, 123.4500,
   1234567890123456789012345678901234567890.0123456789,
   'café', 'AB-12', 'xy', '\x00ff10', '2026-03-01', '13:45:30.123456',
   '2026-03-01 09:30:00.123456', '2026-03-01 09:30:00.123456+09',
   '1 year 2 mons 3 days 04:05:06.789', 'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11',
   '{"b": 1,  "a": [true, null]}', '{"b": 1,  "a": [true, null]}', 'shipped',
   '{1,NULL,3}', '{"a",NULL,"c d"}'),
  (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
   NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
  (3, false, 0, -1, 0, 'NaN', 'NaN', -0.05, 'NaN', -0.0000000001, '', '', '', '',
   '1970-01-01', '00:00:00', '1970-01-01 00:00:00', '1999-12-31 23:59:59.999999+00',
   '-1 days -00:00:00.000001', '00000000-0000-0000-0000-000000000000', 'null', '[]',
   'pending', '{}', '{NULL}'),
  (4, NULL, NULL, NULL, NULL, 'Infinity', 'Infinity', NULL, 'Infinity', NULL, NULL, NULL,
   NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
  (5, NULL, NULL, NULL, NULL, '-Infinity', '-Infinity', NULL, '-Infinity', NULL, NULL,
   NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);

-- The relationship and permission tests: table names that no other schema uses, since
-- relationship keys name tables by their bare name, and account ids that no other key holds.
CREATE TABLE ledger.accounts (
  id integer NOT NULL,
  holder text NOT NULL,
  CONSTRAINT accounts_pkey PRIMARY KEY (id)
);

INSERT INTO ledger.accounts (id, holder) VALUES
  (10, 'Ada'),
  (20, 'Grace'),
  (30, 'Alan'),
  (40, 'Edsger');

-- A declared foreign key whose column shares no name token with its target,
-- so only the declaration can report it.
CREATE TABLE ledger.transfers (
  id integer NOT NULL,
  payer integer NOT NULL,
  cents bigint NOT NULL,
  CONSTRAINT transfers_pkey PRIMARY KEY (id),
  CONSTRAINT transfers_payer_fkey FOREIGN KEY (payer)
    REFERENCES ledger.accounts (id)
);

INSERT INTO ledger.transfers (id, payer, cents) VALUES
  (1, 10, 1500),
  (2, 20, 250),
  (3, 10, 9900),
  (4, 30, 120),
  (5, 40, 4000);

-- A referencing column with no constraint, named and valued like a key of accounts,
-- so only inference can report it.
CREATE TABLE ledger.statements (
  id integer NOT NULL,
  account_id integer NOT NULL,
  period date NOT NULL,
  CONSTRAINT statements_pkey PRIMARY KEY (id)
);

INSERT INTO ledger.statements (id, account_id, period) VALUES
  (1, 10, '2026-01-31'),
  (2, 20, '2026-01-31'),
  (3, 10, '2026-02-28'),
  (4, 30, '2026-02-28');

-- The one table noetaxis_reader may not read: the grants below leave it out.
CREATE TABLE ledger.payroll (
  id integer NOT NULL,
  salary bigint NOT NULL,
  CONSTRAINT payroll_pkey PRIMARY KEY (id)
);

INSERT INTO ledger.payroll (id, salary) VALUES
  (1, 520000),
  (2, 610000);

GRANT USAGE ON SCHEMA shop, analytics, ledger TO noetaxis_reader;
GRANT SELECT ON ALL TABLES IN SCHEMA shop, analytics TO noetaxis_reader;
-- Table by table, and without default privileges, so ledger.payroll stays unreadable.
GRANT SELECT ON ledger.accounts, ledger.transfers, ledger.statements TO noetaxis_reader;
