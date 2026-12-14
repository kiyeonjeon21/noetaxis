-- The SQLite fixture for the read-only connector, `noetaxis schema` and
-- `noetaxis query`.
--
-- sample.db is generated from this file and both are committed:
--
--     rm sample.db && sqlite3 sample.db < sample.sql
--
-- The database stays in the default rollback-journal mode; do not switch it to WAL.
-- A test rebuilds a database from this file and compares its discovered metadata
-- and its table data with sample.db, so edit this file and regenerate sample.db
-- together.
--
-- The rows cover every SQLite storage class and the values that must stay
-- distinct: INTEGER, REAL, TEXT and BLOB values, NULL next to an empty string and
-- next to 0, and one column (Customers.notes) that mixes storage classes.
-- DECIMAL columns have NUMERIC affinity, which stores an integral value such as
-- 12.0 as INTEGER, so their non-NULL values here all have a fractional part.

-- Mixed-case table name, a quoted identifier with a space as a rowid-alias
-- INTEGER PRIMARY KEY, an inline UNIQUE constraint, several declared types and one
-- untyped column.
CREATE TABLE Customers (
    "Customer ID" INTEGER PRIMARY KEY,
    email VARCHAR(40) NOT NULL UNIQUE,
    "Display Name" TEXT,
    is_active BOOLEAN NOT NULL DEFAULT 1,
    created_at TIMESTAMP,
    notes
);

-- A table-level single-column primary key, a foreign key to the spaced column and a
-- named multi-column UNIQUE constraint.
CREATE TABLE Orders (
    id INTEGER NOT NULL,
    "Customer ID" INTEGER NOT NULL REFERENCES Customers ("Customer ID"),
    region TEXT NOT NULL,
    order_number INTEGER NOT NULL,
    placed_at TIMESTAMP NOT NULL,
    total DECIMAL(10,2),
    PRIMARY KEY (id),
    CONSTRAINT uq_orders_region_number UNIQUE (region, order_number)
);

-- A plain index is not a constraint and must not be reported as one.
CREATE INDEX idx_orders_placed_at ON Orders (placed_at);

-- A WITHOUT ROWID table with a text primary key.
CREATE TABLE Products (
    sku TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    price DECIMAL(10,2) NOT NULL,
    thumbnail BLOB
) WITHOUT ROWID;

-- A composite primary key, a foreign key that names no referenced column (so it
-- references the primary key of Products) and a table-level foreign key.
CREATE TABLE OrderItems (
    order_id INTEGER NOT NULL,
    line_no INTEGER NOT NULL,
    sku TEXT NOT NULL REFERENCES Products,
    quantity INTEGER NOT NULL,
    unit_price DECIMAL(10,2),
    PRIMARY KEY (order_id, line_no),
    FOREIGN KEY (order_id) REFERENCES Orders (id)
);

-- A composite foreign key referencing the composite primary key of OrderItems.
CREATE TABLE Shipments (
    id INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL,
    line_no INTEGER NOT NULL,
    shipped_at TIMESTAMP,
    FOREIGN KEY (order_id, line_no) REFERENCES OrderItems (order_id, line_no)
);

-- Customer 2 has a NULL display name and customer 3 an empty one; customer 3 is
-- inactive (0).
-- In "Customer ID" order, notes holds NULL, TEXT, INTEGER and REAL.
INSERT INTO Customers ("Customer ID", email, "Display Name", is_active, created_at, notes) VALUES
    (1, 'ada@example.com', 'Ada Lovelace', 1, '2024-01-05 09:00:00', NULL),
    (2, 'grace@example.com', NULL, 1, '2024-02-11 14:30:00', 'prefers email'),
    (3, 'alan@example.com', '', 0, NULL, 42),
    (4, 'edsger@example.com', 'Edsger Dijkstra', 1, '2024-03-20 08:15:00', 3.5);

-- Order 3 has no total yet.
INSERT INTO Orders (id, "Customer ID", region, order_number, placed_at, total) VALUES
    (1, 1, 'EU', 1001, '2024-03-01 10:00:00', 48.95),
    (2, 1, 'US', 1001, '2024-03-02 11:00:00', 12.5),
    (3, 2, 'EU', 1002, '2024-03-05 16:45:00', NULL),
    (4, 4, 'APAC', 1001, '2024-04-01 07:30:00', 43.7);

-- Two products have a thumbnail and one has none.
INSERT INTO Products (sku, name, price, thumbnail) VALUES
    ('SKU-1', 'Notebook', 4.5, x'89504E470D0A1A0A'),
    ('SKU-2', 'Pen', 1.25, NULL),
    ('SKU-3', 'Backpack', 39.95, x'00FF10');

INSERT INTO OrderItems (order_id, line_no, sku, quantity, unit_price) VALUES
    (1, 1, 'SKU-1', 2, 4.5),
    (1, 2, 'SKU-3', 1, 39.95),
    (2, 1, 'SKU-2', 10, 1.25),
    (3, 1, 'SKU-2', 4, NULL),
    (4, 1, 'SKU-2', 3, 1.25),
    (4, 2, 'SKU-3', 1, 39.95);

-- Shipment 2 has not left yet.
INSERT INTO Shipments (id, order_id, line_no, shipped_at) VALUES
    (1, 1, 1, '2024-03-02 09:00:00'),
    (2, 1, 2, NULL),
    (3, 4, 1, '2024-04-02 12:00:00');
