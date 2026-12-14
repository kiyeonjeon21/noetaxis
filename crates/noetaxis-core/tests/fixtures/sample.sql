-- The SQLite fixture for the read-only connector and `noetaxis schema`.
--
-- sample.db is generated from this file and both are committed:
--
--     sqlite3 sample.db < sample.sql
--
-- The database stays in the default rollback-journal mode; do not switch it to WAL.
-- A test rebuilds a database from this file and compares its discovered metadata
-- with sample.db, so edit this file and regenerate sample.db together.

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
    price DECIMAL(10,2) NOT NULL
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
